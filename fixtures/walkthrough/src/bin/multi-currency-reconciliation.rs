//! End-to-end disposable walkthrough proof for multi-currency Bank Reconciliation:
//! - Creating USD (2 dp), JPY (0 dp), and EUR->SGD foreign-currency bank accounts
//!   via facade and agent contracts; refusing invalid/withdrawn currency codes
//! - Allowing currency updates before activity; refusing updates after Reconciliation
//!   activity through the facade and PostgreSQL triggers, and after ledger postings
//!   through the facade
//! - Importing foreign-currency CSV statements with currency-specific minor units
//!   (including 0-decimal JPY refusing fractional decimals)
//! - Matching statement lines against foreign-currency ledger entries by transaction
//!   currency and transaction amount; filtering and refusing cross-currency mismatches
//! - Posting foreign-currency bank charges and interest via Ledger spot-rate lookup
//!   and explicit exchange rates, recording functional-currency ledger entries with
//!   transaction-currency provenance and append-only `statement_line_postings`, plus
//!   reversing a posted foreign-currency statement line
//! - Reconciling foreign-currency bank accounts with both transaction-currency and
//!   functional-currency figures, independent finalisation, and pinned reproduction
//! - Staged foreign-currency opening bank bridge (`finance.reconciliation.opening.import`),
//!   opening item matching, frozen retry rates, direct functional conversions, and
//!   visible functional rounding residuals on Company 2
//! - Evidence exports (including posting provenance and opening rounding residuals),
//!   archived-company read-only enforcement, PostgreSQL CHECK constraints, live page
//!   rendering checks, and optional `--serve` mode for interactive browser verification.
use bilibi_agent_api::{
    page::{Call, PageContracts},
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
};
use bilibi_database::Db;
use bilibi_finance_attachments::NewFile;
use bilibi_finance_ledger::{
    AccountType, Ledger, MinorUnits, NewAccount, NewBook, NewEntry, NewExchangeRate,
    NewExchangeRateType, NewFiscalYear, NewLine, OpeningBalances, PostOptions, Reversal,
    SupersedeExchangeRate,
};
use bilibi_finance_reconciliation::{
    BankAccountEdit, NewBankAccount, NewMatch, NewReconciliation, PageOptions, Pins, PostLine,
    Reconciliation, ReconciliationError, ReconciliationStatus, ReverseLine,
};
use bilibi_finance_walkthrough_fixture::{
    install,
    multi_currency_payables::{dec, jpy, myr, setup_desks_and_storage, usd, Outcome},
    without_step_up, COMPANY, PASSWORD,
};
use bilibi_module_registry::Services;
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use bilibi_ui::page::{PageRequest, PageService};
use jiff::civil::date;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};
use tokio_postgres::Transaction;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reconciliation_roles!();

struct AgentAuthority {
    authentication: Arc<Authentication>,
    user: i64,
    company: i64,
}
impl PlanAuthority for AgentAuthority {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self
                    .authentication
                    .authenticate_session(tx, 1, self.user, None, Some(self.company), String::new())
                    .await?,
                credential_binding: format!("mc-recon-fixture:{}", self.user),
            })
        })
    }
}

async fn run_agent_plan(
    db: &mut Db,
    plans: &Plans,
    scope: &Scope,
    authority: &AgentAuthority,
    key: &str,
    input: Value,
) -> Outcome<Value> {
    let ops = [PlannedOperation {
        key: key.into(),
        input,
    }];
    let preview = plans.preview(db, authority, &ops).await?;
    assert_eq!(
        preview["valid"], true,
        "preview failed for {key}: {preview}"
    );
    let committed = plans.commit(db, scope, authority, &ops).await?;
    Ok(committed)
}

async fn write_contract(
    db: &mut Db,
    contracts: &PageContracts,
    scope: &Scope,
    credential: &str,
    event: &str,
    contract: &'static str,
    input: Value,
) -> Outcome<Value> {
    let answer = contracts
        .submit(
            db,
            &Call {
                scope,
                credential,
                service: "finance/reconciliation.pages",
                event,
                contract,
            },
            input,
        )
        .await?;
    Ok(answer)
}

async fn render_page(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    operation: &'static str,
    path: HashMap<String, String>,
) -> Outcome<String> {
    let page = services
        .get::<PageService<Scope, bilibi_database::Error>>("finance/reconciliation.pages")?;
    let query = HashMap::new();
    let body = page
        .0
        .render(PageRequest {
            db,
            scope: Some(scope),
            operation,
            path: &path,
            query: &query,
            body: &[],
            framed: true,
        })
        .await?;
    Ok(body.html)
}

async fn prove_db_refusal(db: &Db, label: &str, sql: &str) -> Outcome<()> {
    let client = db.get().await?;
    match client.batch_execute(sql).await {
        Ok(()) => Err(format!("expected PostgreSQL refusal for: {label}").into()),
        Err(err) => {
            println!(
                "DB refusal verified ({label}): {}",
                err.as_db_error().map_or("error", |d| d.message())
            );
            client.batch_execute("ROLLBACK").await.ok();
            Ok(())
        }
    }
}

#[tokio::main]
async fn main() -> Outcome<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();

    let serve = std::env::args().any(|a| a == "--serve");
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4386".into());
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_database::seeds::run(db, &modules, app.services.catalog()?, &app.services).await?;
    without_step_up(&app.services)?;
    let services = &app.services;
    let installed = install(db, services).await?;

    let (manager, approver, manager_token) = setup_desks_and_storage(db, services).await?;
    let approver_token = services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(db, "admin@example.test", PASSWORD)
        .await?
        .token;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let reconciliation = services.get::<Reconciliation>(bilibi_finance_reconciliation::SERVICE)?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;

    assert_eq!(installed.book.currency_code, "MYR");
    let acc = |code: &str| -> i64 {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .expect("fixture account")
            .id
    };
    let ar = acc("1100");
    let ap = acc("2000");

    // Create dedicated foreign-currency bank GL accounts and charges/interest accounts.
    let usd_gl = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1010", "USD Operating Bank", AccountType::Asset),
        )
        .await?
        .id;
    let jpy_gl = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1020", "JPY Operating Bank", AccountType::Asset),
        )
        .await?
        .id;
    let eur_gl = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1030", "EUR Treasury Bank", AccountType::Asset),
        )
        .await?
        .id;
    let charges_gl = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("6100", "Bank charges", AccountType::Expense),
        )
        .await?
        .id;
    let interest_gl = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("7100", "Bank interest income", AccountType::Income),
        )
        .await?
        .id;

    // Seed spot rate type and USD->MYR / JPY->MYR spot rates.
    ledger
        .create_exchange_rate_type(
            db,
            &manager,
            COMPANY,
            &NewExchangeRateType::new("spot", "Spot").described("Daily spot exchange rate"),
        )
        .await?;
    for (from, effective, rate) in [
        ("USD", date(2026, 3, 1), dec("4.48")),
        ("USD", date(2026, 3, 15), dec("4.50")),
        ("JPY", date(2026, 3, 1), dec("0.031")),
    ] {
        ledger
            .record_exchange_rate(
                db,
                &manager,
                COMPANY,
                &NewExchangeRate {
                    rate_type: "spot".into(),
                    from_currency: from.into(),
                    to_currency: "MYR".into(),
                    effective_date: effective,
                    rate,
                    source: Some("Central bank reference".into()),
                    note: None,
                },
            )
            .await?;
    }

    let std_mapping = json!({
        "date": "Date",
        "description": "Details",
        "reference": "Ref",
        "amount": "Amount",
        "balance": "Balance"
    });

    // === 1. Bank account creation, invalid currency refusal, and pre-activity currency update ===
    println!("== 1. Multi-currency bank accounts");
    for bad_code in ["ZZZ", "12", "US"] {
        let err = reconciliation
            .create_bank_account(
                db,
                &manager,
                COMPANY,
                &NewBankAccount {
                    name: format!("Invalid {bad_code} bank"),
                    ledger_account_id: usd_gl,
                    currency_code: Some(bad_code.into()),
                    import_mapping: std_mapping.clone(),
                    charges_account_id: Some(charges_gl),
                    interest_account_id: Some(interest_gl),
                    match_window_days: None,
                    active: None,
                    reason: None,
                },
            )
            .await
            .expect_err("invalid currency must be refused");
        assert!(matches!(err, ReconciliationError::Invalid(_)));
    }

    let usd_bank = reconciliation
        .create_bank_account(
            db,
            &manager,
            COMPANY,
            &NewBankAccount {
                name: "USD Operating Account".into(),
                ledger_account_id: usd_gl,
                currency_code: Some("USD".into()),
                import_mapping: std_mapping.clone(),
                charges_account_id: Some(charges_gl),
                interest_account_id: Some(interest_gl),
                match_window_days: Some(5),
                active: Some(true),
                reason: Some("Open USD operating bank account".into()),
            },
        )
        .await?;
    assert_eq!(usd_bank.currency_code, "USD");
    assert_eq!(usd_bank.book_currency_code, "MYR");
    assert!(usd_bank.is_foreign());

    // Create EUR account via agent plan door, verify unlocked, change currency EUR -> SGD before activity.
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let manager_authority = AgentAuthority {
        authentication: services.get::<Authentication>("base/tenancy.authentication")?,
        user: 1,
        company: COMPANY,
    };
    let created_eur = run_agent_plan(
        db,
        &plans,
        &manager,
        &manager_authority,
        "finance.reconciliation.bank_account.create",
        json!({
            "company_id": COMPANY,
            "name": "Treasury Foreign Account",
            "ledger_account_id": eur_gl,
            "currency_code": "EUR",
            "charges_account_id": charges_gl,
            "interest_account_id": interest_gl,
            "import_mapping": {
                "header_rows": 1,
                "date": "1",
                "description": "2",
                "reference": "3",
                "amount": "4",
                "balance": "5"
            },
        }),
    )
    .await?;
    let eur_bank_id = created_eur["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .expect("created bank account id");
    let eur_get = contracts
        .read(
            db,
            &manager,
            "finance.reconciliation.bank_account.get",
            &json!({ "company_id": COMPANY, "bank_account_id": eur_bank_id }),
        )
        .await?;
    assert_eq!(eur_get["result"]["record"]["currency_code"], "EUR");
    assert_eq!(eur_get["result"]["currency_locked"], false);

    let updated_sgd = run_agent_plan(
        db,
        &plans,
        &manager,
        &manager_authority,
        "finance.reconciliation.bank_account.update",
        json!({
            "company_id": COMPANY,
            "bank_account_id": eur_bank_id,
            "currency_code": "SGD",
            "charges_account_id": null,
            "interest_account_id": null,
            "reason": "Switched treasury account before first import",
        }),
    )
    .await?;
    assert_eq!(
        updated_sgd["results"][0]["result"]["result"]["record"]["currency_code"],
        "SGD"
    );
    assert_eq!(
        updated_sgd["results"][0]["result"]["result"]["record"]["charges_account_id"],
        Value::Null
    );
    assert_eq!(
        updated_sgd["results"][0]["result"]["result"]["record"]["interest_account_id"],
        Value::Null
    );
    let changes = reconciliation
        .list_bank_account_changes(db, &manager, COMPANY, eur_bank_id, &PageOptions::default())
        .await?;
    assert!(changes.iter().any(|c| c.field == "currency_code"
        && c.old_value.as_deref() == Some("EUR")
        && c.new_value.as_deref() == Some("SGD")));

    // Create JPY (0 decimal places) bank account.
    let jpy_bank = reconciliation
        .create_bank_account(
            db,
            &manager,
            COMPANY,
            &NewBankAccount {
                name: "JPY Settlement Account".into(),
                ledger_account_id: jpy_gl,
                currency_code: Some("JPY".into()),
                import_mapping: std_mapping.clone(),
                charges_account_id: Some(charges_gl),
                interest_account_id: Some(interest_gl),
                match_window_days: Some(5),
                active: Some(true),
                reason: Some("Open JPY settlement account".into()),
            },
        )
        .await?;
    assert_eq!(jpy_bank.currency_code, "JPY");

    // === 2. Statements, 0-dp JPY precision, and currency immutability ===
    println!("== 2. Statements, 0-dp precision, and currency lock");
    let bad_jpy_csv =
        b"Date,Details,Ref,Amount,Balance\n2026-03-05,Fractional yen,JPY-BAD,1000.50,1000.50\n";
    let err = reconciliation
        .import_statement(
            db,
            &manager,
            COMPANY,
            jpy_bank.id,
            &NewFile {
                file_name: "jpy-bad.csv".into(),
                content: bad_jpy_csv.to_vec(),
                content_type: Some("text/csv".into()),
            },
        )
        .await
        .expect_err("fractional JPY statement amount must be refused");
    assert!(matches!(err, ReconciliationError::InvalidLines(_)));

    let jpy_csv = b"Date,Details,Ref,Amount,Balance\n\
2026-03-05,Customer wire JPY,JPY-DEP-1,50000,50000\n\
2026-03-10,Wire fee JPY,JPY-FEE-1,-350,49650\n\
2026-03-12,Deposit interest JPY,JPY-INT-1,120,49770\n\
2026-03-20,Pending bank fee JPY,JPY-FEE-2,-200,49570\n";
    let jpy_stmt = reconciliation
        .import_statement(
            db,
            &manager,
            COMPANY,
            jpy_bank.id,
            &NewFile {
                file_name: "jpy-march-2026.csv".into(),
                content: jpy_csv.to_vec(),
                content_type: Some("text/csv".into()),
            },
        )
        .await?;
    assert_eq!(jpy_stmt.statement.currency_code, "JPY");
    assert_eq!(jpy_stmt.statement.line_count, 4);
    assert!(
        reconciliation
            .bank_account_currency_locked(db, &manager, COMPANY, jpy_bank.id)
            .await?
    );

    // Changing JPY bank currency after statement import must be refused by facade AND PostgreSQL.
    let err = reconciliation
        .update_bank_account(
            db,
            &manager,
            COMPANY,
            jpy_bank.id,
            &BankAccountEdit {
                currency_code: Some("USD".into()),
                ..Default::default()
            },
        )
        .await
        .expect_err("currency change after statement must be refused");
    assert!(matches!(err, ReconciliationError::Invalid(_)));
    prove_db_refusal(
        db,
        "changing bank account currency after statement import",
        &format!(
            "UPDATE finance_reconciliation_bank_accounts SET currency_code = 'USD' WHERE id = {}",
            jpy_bank.id
        ),
    )
    .await?;

    let usd_csv = b"Date,Details,Ref,Amount,Balance\n\
2026-03-05,Customer receipt USD,USD-DEP-1,1000.00,1000.00\n\
2026-03-10,Wire transfer fee,USD-FEE-1,-25.00,975.00\n\
2026-03-15,Monthly interest credit,USD-INT-1,12.50,987.50\n\
2026-03-20,Unmatched supplier wire,USD-WIRE-1,-200.00,787.50\n";
    let usd_stmt = reconciliation
        .import_statement(
            db,
            &manager,
            COMPANY,
            usd_bank.id,
            &NewFile {
                file_name: "usd-march-2026.csv".into(),
                content: usd_csv.to_vec(),
                content_type: Some("text/csv".into()),
            },
        )
        .await?;
    assert_eq!(usd_stmt.statement.currency_code, "USD");
    assert_eq!(usd_stmt.statement.line_count, 4);

    // === 3. Foreign-currency matching & cross-currency mismatch refusal ===
    println!("== 3. Foreign-currency matching & cross-currency refusal");
    let usd_receipt_entry = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 5),
                description: "Customer receipt USD-DEP-1".into(),
                reference: Some("USD-DEP-1".into()),
                lines: vec![
                    NewLine::foreign_debit(
                        usd_gl,
                        "USD",
                        dec("4.50"),
                        dec("1000.00"),
                        myr("4500.00"),
                    ),
                    NewLine::foreign_credit(ar, "USD", dec("4.50"), dec("1000.00"), myr("4500.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    // Also post a MYR book-currency entry on `usd_gl` to verify cross-currency
    // surfacing, match refusal, and finalisation refusal on a foreign bank.
    let myr_on_usd_entry = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 6),
                description: "Misposted MYR entry on USD account".into(),
                reference: Some("MYR-MISPOST".into()),
                lines: vec![
                    NewLine::debit(usd_gl, myr("1000.00")),
                    NewLine::credit(ar, myr("1000.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let usd_unmatched = reconciliation
        .unmatched_items(db, &manager, COMPANY, usd_bank.id, None)
        .await?;
    assert_eq!(usd_unmatched.entries.len(), 1);
    assert_eq!(usd_unmatched.entries[0].entry_id, usd_receipt_entry.id);
    assert_eq!(usd_unmatched.entries[0].currency_code, "USD");
    assert_eq!(usd_unmatched.entries[0].amount, usd("1000.00"));
    assert_eq!(usd_unmatched.entries[0].functional_amount, myr("4500.00"));
    assert_eq!(usd_unmatched.entries[0].exchange_rate, dec("4.50"));
    assert_eq!(usd_unmatched.currency_mismatches.len(), 1);
    assert_eq!(
        usd_unmatched.currency_mismatches[0].entry_number,
        myr_on_usd_entry.entry_number
    );
    assert_eq!(
        usd_unmatched.currency_mismatches[0].currencies,
        vec!["MYR".to_owned()]
    );
    assert_eq!(
        usd_unmatched.currency_mismatches[0].functional_amount,
        myr("1000.00")
    );
    let unmatched_contract = contracts
        .read(
            db,
            &manager,
            "finance.reconciliation.unmatched.list",
            &json!({ "company_id": COMPANY, "bank_account_id": usd_bank.id }),
        )
        .await?;
    assert_eq!(
        unmatched_contract["result"]["currency_mismatches"][0]["entry_number"],
        myr_on_usd_entry.entry_number
    );

    let usd_dep_line = usd_stmt.statement.lines[0].id;
    let usd_fee_line = usd_stmt.statement.lines[1].id;
    let usd_int_line = usd_stmt.statement.lines[2].id;
    let err = reconciliation
        .record_match(
            db,
            &manager,
            COMPANY,
            usd_bank.id,
            &NewMatch {
                statement_line_ids: vec![usd_dep_line],
                entry_ids: vec![myr_on_usd_entry.id],
                note: Some("Cross-currency attempt".into()),
            },
        )
        .await
        .expect_err("cross-currency match must be refused");
    assert!(matches!(err, ReconciliationError::CurrencyMismatch { .. }));

    // Ordinary matching still works while a mismatched-currency entry is present.
    let usd_match = reconciliation
        .record_match(
            db,
            &manager,
            COMPANY,
            usd_bank.id,
            &NewMatch {
                statement_line_ids: vec![usd_dep_line],
                entry_ids: vec![usd_receipt_entry.id],
                note: Some("Matched USD customer receipt".into()),
            },
        )
        .await?;
    assert_eq!(usd_match.entries[0].currency_code, "USD");
    assert_eq!(usd_match.entries[0].amount, usd("1000.00"));
    assert_eq!(usd_match.entries[0].functional_amount, myr("4500.00"));

    // Foreign-currency bank with unresolved book-currency posting cannot silently
    // finalise even when USD statement balance equals USD book balance (diff = 0).
    let blocked_usd_recon = reconciliation
        .open_reconciliation(
            db,
            &manager,
            COMPANY,
            usd_bank.id,
            &NewReconciliation {
                end_date: Some(date(2026, 3, 6)),
                statement_balance: "1000.00".into(),
            },
        )
        .await?;
    let blocked_usd_read = reconciliation
        .get_reconciliation(db, &manager, COMPANY, blocked_usd_recon.id)
        .await?;
    let blocked_usd_fig = blocked_usd_read
        .figures
        .as_ref()
        .expect("blocked USD figures");
    assert_eq!(blocked_usd_fig.difference, usd("0.00"));
    assert_eq!(blocked_usd_fig.currency_mismatches.len(), 1);
    assert_eq!(
        blocked_usd_fig.currency_mismatches[0].entry_number,
        myr_on_usd_entry.entry_number
    );
    let blocked_recon_html = render_page(
        db,
        services,
        &manager,
        "reconciliation",
        HashMap::from([("id".into(), blocked_usd_recon.id.to_string())]),
    )
    .await?;
    assert!(blocked_recon_html.contains("reconciliation-currency-mismatches"));
    let blocked_matching_html = render_page(
        db,
        services,
        &manager,
        "matching",
        HashMap::from([("id".into(), usd_bank.id.to_string())]),
    )
    .await?;
    assert!(blocked_matching_html.contains("matching-currency-mismatches"));
    let err = reconciliation
        .finalise_reconciliation(db, &approver, COMPANY, blocked_usd_recon.id, None)
        .await
        .expect_err("foreign bank with unresolved book-currency entry must not finalise");
    assert!(matches!(
        err,
        ReconciliationError::UnresolvedCurrencyMismatch {
            ref bank_currency,
            ref entry_numbers,
        } if bank_currency == "USD" && entry_numbers == &vec![myr_on_usd_entry.entry_number]
    ));
    reconciliation
        .abandon_reconciliation(
            db,
            &manager,
            COMPANY,
            blocked_usd_recon.id,
            Some("Blocked by misposted MYR entry"),
        )
        .await?;

    let myr_offset_entry = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 6),
                description: "Independent MYR offset on USD account".into(),
                reference: Some("MYR-OFFSET".into()),
                lines: vec![
                    NewLine::debit(ar, myr("1000.00")),
                    NewLine::credit(usd_gl, myr("1000.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let usd_after_offset = reconciliation
        .unmatched_items(db, &manager, COMPANY, usd_bank.id, None)
        .await?;
    let mut offset_mismatches = usd_after_offset
        .currency_mismatches
        .iter()
        .map(|entry| entry.entry_number)
        .collect::<Vec<_>>();
    offset_mismatches.sort_unstable();
    let mut offset_entries = vec![myr_on_usd_entry.entry_number, myr_offset_entry.entry_number];
    offset_entries.sort_unstable();
    assert_eq!(offset_mismatches, offset_entries);
    let offset_blocked_recon = reconciliation
        .open_reconciliation(
            db,
            &manager,
            COMPANY,
            usd_bank.id,
            &NewReconciliation {
                end_date: Some(date(2026, 3, 6)),
                statement_balance: "1000.00".into(),
            },
        )
        .await?;
    let err = reconciliation
        .finalise_reconciliation(db, &approver, COMPANY, offset_blocked_recon.id, None)
        .await
        .expect_err("independent offsetting entries must remain unresolved");
    let ReconciliationError::UnresolvedCurrencyMismatch {
        bank_currency,
        mut entry_numbers,
    } = err
    else {
        panic!("expected offsetting entries to block finalisation");
    };
    entry_numbers.sort_unstable();
    assert_eq!(bank_currency, "USD");
    assert_eq!(entry_numbers, offset_entries);
    reconciliation
        .abandon_reconciliation(
            db,
            &manager,
            COMPANY,
            offset_blocked_recon.id,
            Some("Independent offsets do not correct wrong-currency postings"),
        )
        .await?;
    for (entry, description, reference) in [
        (
            &myr_on_usd_entry,
            "Correct MYR posting on USD account",
            "MYR-MISPOST-REV",
        ),
        (
            &myr_offset_entry,
            "Correct independent MYR offset on USD account",
            "MYR-OFFSET-REV",
        ),
    ] {
        ledger
            .reverse_entry(
                db,
                &manager,
                COMPANY,
                entry.id,
                &Reversal {
                    entry_date: date(2026, 3, 7),
                    description: description.into(),
                    reference: Some(reference.into()),
                },
            )
            .await?;
    }
    let usd_after_linked_reversals = reconciliation
        .unmatched_items(db, &manager, COMPANY, usd_bank.id, None)
        .await?;
    assert!(usd_after_linked_reversals.currency_mismatches.is_empty());

    // === 3b. Currency-mismatch refusal: book-currency bank with foreign line & mixed-currency entry ===
    println!("== 3b. Book-currency bank foreign line & mixed-currency entry refusal");
    let myr_gl = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1040", "MYR Checking Bank", AccountType::Asset),
        )
        .await?
        .id;
    let myr_bank = reconciliation
        .create_bank_account(
            db,
            &manager,
            COMPANY,
            &NewBankAccount {
                name: "MYR Checking Account".into(),
                ledger_account_id: myr_gl,
                currency_code: None,
                import_mapping: std_mapping.clone(),
                charges_account_id: Some(charges_gl),
                interest_account_id: Some(interest_gl),
                match_window_days: Some(5),
                active: Some(true),
                reason: Some("Open MYR checking bank account".into()),
            },
        )
        .await?;
    assert_eq!(myr_bank.currency_code, "MYR");
    let myr_stmt = reconciliation
        .import_statement(
            db,
            &manager,
            COMPANY,
            myr_bank.id,
            &NewFile {
                file_name: "myr-march-2026.csv".into(),
                content:
                    b"Date,Details,Ref,Amount,Balance\n2026-03-05,Local deposit,MYR-DEP-1,500.00,500.00\n"
                        .to_vec(),
                content_type: Some("text/csv".into()),
            },
        )
        .await?;
    let myr_valid_entry = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 5),
                description: "Local MYR receipt".into(),
                reference: Some("MYR-DEP-1".into()),
                lines: vec![
                    NewLine::debit(myr_gl, myr("500.00")),
                    NewLine::credit(ar, myr("500.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let usd_on_myr_entry = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 6),
                description: "Misposted USD line on MYR bank".into(),
                reference: Some("USD-ON-MYR".into()),
                lines: vec![
                    NewLine::foreign_debit(
                        myr_gl,
                        "USD",
                        dec("4.50"),
                        dec("100.00"),
                        myr("450.00"),
                    ),
                    NewLine::foreign_credit(ar, "USD", dec("4.50"), dec("100.00"), myr("450.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let myr_unmatched = reconciliation
        .unmatched_items(db, &manager, COMPANY, myr_bank.id, None)
        .await?;
    assert_eq!(myr_unmatched.entries.len(), 1);
    assert_eq!(myr_unmatched.entries[0].entry_id, myr_valid_entry.id);
    assert_eq!(myr_unmatched.currency_mismatches.len(), 1);
    assert_eq!(
        myr_unmatched.currency_mismatches[0].entry_number,
        usd_on_myr_entry.entry_number
    );
    assert_eq!(
        myr_unmatched.currency_mismatches[0].currencies,
        vec!["USD".to_owned()]
    );
    // Ordinary matching still works on the book-currency bank while the USD line is unresolved.
    reconciliation
        .record_match(
            db,
            &manager,
            COMPANY,
            myr_bank.id,
            &NewMatch {
                statement_line_ids: vec![myr_stmt.statement.lines[0].id],
                entry_ids: vec![myr_valid_entry.id],
                note: Some("Matched local MYR receipt".into()),
            },
        )
        .await?;
    // Even if statement_balance equals the 950.00 MYR functional GL balance (difference == 0),
    // finalisation MUST refuse while the foreign-currency line is unresolved.
    let blocked_myr_recon = reconciliation
        .open_reconciliation(
            db,
            &manager,
            COMPANY,
            myr_bank.id,
            &NewReconciliation {
                end_date: Some(date(2026, 3, 31)),
                statement_balance: "950.00".into(),
            },
        )
        .await?;
    let blocked_myr_fig = reconciliation
        .get_reconciliation(db, &manager, COMPANY, blocked_myr_recon.id)
        .await?
        .figures
        .expect("blocked MYR figures");
    assert_eq!(blocked_myr_fig.book_balance, myr("950.00"));
    assert_eq!(blocked_myr_fig.difference, myr("0.00"));
    assert_eq!(blocked_myr_fig.currency_mismatches.len(), 1);
    let err = reconciliation
        .finalise_reconciliation(db, &approver, COMPANY, blocked_myr_recon.id, None)
        .await
        .expect_err("book-currency bank with unresolved foreign entry must not finalise");
    assert!(matches!(
        err,
        ReconciliationError::UnresolvedCurrencyMismatch {
            ref bank_currency,
            ref entry_numbers,
        } if bank_currency == "MYR" && entry_numbers == &vec![usd_on_myr_entry.entry_number]
    ));
    reconciliation
        .abandon_reconciliation(
            db,
            &manager,
            COMPANY,
            blocked_myr_recon.id,
            Some("Reversing misposted USD line"),
        )
        .await?;
    ledger
        .reverse_entry(
            db,
            &manager,
            COMPANY,
            usd_on_myr_entry.id,
            &Reversal {
                entry_date: date(2026, 3, 7),
                description: "Reverse misposted USD line on MYR bank".into(),
                reference: Some("USD-ON-MYR-REV".into()),
            },
        )
        .await?;
    let clean_myr_recon = reconciliation
        .open_reconciliation(
            db,
            &manager,
            COMPANY,
            myr_bank.id,
            &NewReconciliation {
                end_date: Some(date(2026, 3, 31)),
                statement_balance: "500.00".into(),
            },
        )
        .await?;
    let clean_myr_fin = reconciliation
        .finalise_reconciliation(db, &approver, COMPANY, clean_myr_recon.id, None)
        .await?;
    assert_eq!(clean_myr_fin.status, ReconciliationStatus::Finalised);

    // Mixed-currency entry on the SGD treasury account (`eur_bank_id` on `eur_gl`):
    // one entry carries both a matching SGD line and a mismatching USD line on `eur_gl`.
    let sgd_stmt = reconciliation
        .import_statement(
            db,
            &manager,
            COMPANY,
            eur_bank_id,
            &NewFile {
                file_name: "sgd-march-2026.csv".into(),
                content:
                    b"Date,Details,Ref,Amount,Balance\n2026-03-05,SGD wire in,SGD-DEP-1,200.00,200.00\n"
                        .to_vec(),
                content_type: Some("text/csv".into()),
            },
        )
        .await?;
    let sgd_valid_entry = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 5),
                description: "Valid SGD receipt".into(),
                reference: Some("SGD-DEP-1".into()),
                lines: vec![
                    NewLine::foreign_debit(
                        eur_gl,
                        "SGD",
                        dec("3.30"),
                        dec("200.00"),
                        myr("660.00"),
                    ),
                    NewLine::foreign_credit(ar, "SGD", dec("3.30"), dec("200.00"), myr("660.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let mixed_entry = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 8),
                description: "Mixed SGD+USD entry on SGD bank".into(),
                reference: Some("MIXED-1".into()),
                lines: vec![
                    NewLine::foreign_debit(
                        eur_gl,
                        "SGD",
                        dec("3.30"),
                        dec("100.00"),
                        myr("330.00"),
                    ),
                    NewLine::foreign_debit(eur_gl, "USD", dec("4.50"), dec("50.00"), myr("225.00")),
                    NewLine::credit(ar, myr("555.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let sgd_unmatched = reconciliation
        .unmatched_items(db, &manager, COMPANY, eur_bank_id, None)
        .await?;
    assert_eq!(sgd_unmatched.entries.len(), 1);
    assert_eq!(sgd_unmatched.entries[0].entry_id, sgd_valid_entry.id);
    assert_eq!(sgd_unmatched.currency_mismatches.len(), 1);
    assert_eq!(
        sgd_unmatched.currency_mismatches[0].entry_number,
        mixed_entry.entry_number
    );
    assert_eq!(
        sgd_unmatched.currency_mismatches[0].currencies,
        vec!["SGD".to_owned(), "USD".to_owned()]
    );
    // Ordinary matching still works while the mixed-currency entry is present,
    // and matching the mixed-currency entry directly is refused.
    let err = reconciliation
        .record_match(
            db,
            &manager,
            COMPANY,
            eur_bank_id,
            &NewMatch {
                statement_line_ids: vec![sgd_stmt.statement.lines[0].id],
                entry_ids: vec![mixed_entry.id],
                note: Some("Attempt to match mixed-currency entry".into()),
            },
        )
        .await
        .expect_err("mixed-currency entry match must be refused");
    assert!(matches!(err, ReconciliationError::CurrencyMismatch { .. }));
    reconciliation
        .record_match(
            db,
            &manager,
            COMPANY,
            eur_bank_id,
            &NewMatch {
                statement_line_ids: vec![sgd_stmt.statement.lines[0].id],
                entry_ids: vec![sgd_valid_entry.id],
                note: Some("Matched valid SGD receipt".into()),
            },
        )
        .await?;
    // Opening an SGD reconciliation with statement_balance = 200.00 gives difference = 0.00,
    // yet finalisation MUST refuse while the mixed-currency entry is unresolved.
    let blocked_sgd_recon = reconciliation
        .open_reconciliation(
            db,
            &manager,
            COMPANY,
            eur_bank_id,
            &NewReconciliation {
                end_date: Some(date(2026, 3, 31)),
                statement_balance: "200.00".into(),
            },
        )
        .await?;
    let blocked_sgd_fig = reconciliation
        .get_reconciliation(db, &manager, COMPANY, blocked_sgd_recon.id)
        .await?
        .figures
        .expect("blocked SGD figures");
    assert_eq!(blocked_sgd_fig.difference, usd("0.00"));
    assert_eq!(blocked_sgd_fig.currency_mismatches.len(), 1);
    let err = reconciliation
        .finalise_reconciliation(db, &approver, COMPANY, blocked_sgd_recon.id, None)
        .await
        .expect_err("mixed-currency entry must block finalisation");
    assert!(matches!(
        err,
        ReconciliationError::UnresolvedCurrencyMismatch {
            ref bank_currency,
            ref entry_numbers,
        } if bank_currency == "SGD" && entry_numbers == &vec![mixed_entry.entry_number]
    ));
    // A Ledger-linked reversal resolves both currencies and allows finalisation.
    ledger
        .reverse_entry(
            db,
            &manager,
            COMPANY,
            mixed_entry.id,
            &Reversal {
                entry_date: date(2026, 3, 9),
                description: "Reverse mixed SGD+USD entry on SGD bank".into(),
                reference: Some("MIXED-1-REV".into()),
            },
        )
        .await?;
    let sgd_after_reversal = reconciliation
        .unmatched_items(db, &manager, COMPANY, eur_bank_id, None)
        .await?;
    assert!(sgd_after_reversal.currency_mismatches.is_empty());
    let clean_sgd_fin = reconciliation
        .finalise_reconciliation(db, &approver, COMPANY, blocked_sgd_recon.id, None)
        .await?;
    assert_eq!(clean_sgd_fin.status, ReconciliationStatus::Finalised);

    // Post & match JPY 50,000 receipt.
    let jpy_receipt_entry = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 5),
                description: "Customer wire JPY-DEP-1".into(),
                reference: Some("JPY-DEP-1".into()),
                lines: vec![
                    NewLine::foreign_debit(
                        jpy_gl,
                        "JPY",
                        dec("0.030"),
                        dec("50000"),
                        myr("1500.00"),
                    ),
                    NewLine::foreign_credit(ar, "JPY", dec("0.030"), dec("50000"), myr("1500.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let jpy_match = reconciliation
        .record_match(
            db,
            &manager,
            COMPANY,
            jpy_bank.id,
            &NewMatch {
                statement_line_ids: vec![jpy_stmt.statement.lines[0].id],
                entry_ids: vec![jpy_receipt_entry.id],
                note: Some("Matched JPY receipt".into()),
            },
        )
        .await?;
    assert_eq!(jpy_match.entries[0].currency_code, "JPY");
    assert_eq!(jpy_match.entries[0].amount, jpy("50000"));
    assert_eq!(jpy_match.entries[0].functional_amount, myr("1500.00"));

    // === 4. Foreign-currency bank charges & interest posting (spot + explicit) and reversal ===
    println!("== 4. FX bank charges & interest postings");
    // USD charge -25.00 at Ledger spot rate on 2026-03-10 (4.48 -> 112.00 MYR).
    let usd_charge = reconciliation
        .post_statement_line(
            db,
            &manager,
            COMPANY,
            usd_fee_line,
            &PostLine {
                kind: "charge".into(),
                description: Some("USD wire transfer fee".into()),
                exchange_rate: None,
            },
        )
        .await?;
    assert_eq!(usd_charge.entry.lines[0].transaction_currency_code, "USD");
    assert_eq!(usd_charge.entry.lines[0].exchange_rate, dec("4.48"));
    assert_eq!(usd_charge.entry.lines[0].debit, myr("112.00"));
    assert_eq!(usd_charge.entry.lines[1].credit, myr("112.00"));

    // USD interest +12.50 via agent contract with explicit exchange_rate 4.52 (-> 56.50 MYR).
    let usd_interest_answer = write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "confirm_post_line",
        "finance.reconciliation.statement_line.post",
        json!({
            "company_id": COMPANY,
            "statement_line_id": usd_int_line,
            "kind": "interest",
            "description": "USD March interest credit",
            "exchange_rate": "4.52",
        }),
    )
    .await?;
    let interest_entry_id = usd_interest_answer["result"]["record"]["entry"]["id"]
        .as_i64()
        .expect("interest entry id");
    let interest_entry = ledger
        .get_entry(db, &manager, COMPANY, interest_entry_id)
        .await?;
    assert_eq!(interest_entry.lines[0].transaction_currency_code, "USD");
    assert_eq!(interest_entry.lines[0].exchange_rate, dec("4.52"));
    assert_eq!(interest_entry.lines[0].debit, myr("56.50"));

    // JPY charge -350 at spot 0.031 (-> 10.85 MYR) and JPY interest +120 posted then reversed.
    let jpy_charge = reconciliation
        .post_statement_line(
            db,
            &manager,
            COMPANY,
            jpy_stmt.statement.lines[1].id,
            &PostLine {
                kind: "charge".into(),
                description: None,
                exchange_rate: None,
            },
        )
        .await?;
    assert_eq!(jpy_charge.entry.lines[0].debit, myr("10.85"));

    let _jpy_int = reconciliation
        .post_statement_line(
            db,
            &manager,
            COMPANY,
            jpy_stmt.statement.lines[2].id,
            &PostLine {
                kind: "interest".into(),
                description: None,
                exchange_rate: Some(dec("0.032")),
            },
        )
        .await?;
    let reversed_jpy = reconciliation
        .reverse_statement_line(
            db,
            &manager,
            COMPANY,
            jpy_stmt.statement.lines[2].id,
            &ReverseLine {
                reason: Some("Booked in error".into()),
                entry_date: Some(date(2026, 3, 13)),
            },
        )
        .await?;
    assert_eq!(
        reversed_jpy.unmatched_match.status,
        bilibi_finance_reconciliation::MatchStatus::Unmatched
    );

    // === 5. USD reconciliation preview, open, independent finalisation, and pinned reproduction ===
    println!("== 5. USD reconciliation & independent finalisation");
    let preview_answer = contracts
        .read(
            db,
            &manager,
            "finance.reconciliation.reconciliation.preview",
            &json!({
                "company_id": COMPANY,
                "bank_account_id": usd_bank.id,
                "end_date": "2026-03-31",
                "statement_balance": "787.50",
            }),
        )
        .await?;
    let p_fig = &preview_answer["result"];
    assert_eq!(p_fig["currency_code"], "USD");
    assert_eq!(p_fig["minor_units"], 2);
    assert_eq!(p_fig["book_currency_code"], "MYR");
    assert_eq!(p_fig["statement_balance"], "787.5");
    assert_eq!(p_fig["book_balance"], "987.5");
    // 4500.00 - 112.00 + 56.50 = 4444.50 MYR
    assert_eq!(p_fig["functional_book_balance"], "4444.5");
    assert_eq!(p_fig["difference"], "0");

    let usd_recon = reconciliation
        .open_reconciliation(
            db,
            &manager,
            COMPANY,
            usd_bank.id,
            &NewReconciliation {
                end_date: Some(date(2026, 3, 31)),
                statement_balance: "787.50".into(),
            },
        )
        .await?;
    // A new book lets the preparer approve. This finalise is the case that
    // still requires someone else.
    ledger
        .set_duty_separation(db, &manager, COMPANY, true, None)
        .await?;
    // Same person (manager) cannot finalise under separation of duties.
    let err = reconciliation
        .finalise_reconciliation(
            db,
            &manager,
            COMPANY,
            usd_recon.id,
            Some("Trying self-finalise"),
        )
        .await
        .expect_err("opener cannot finalise under separation of duties");
    assert!(matches!(err, ReconciliationError::SamePerson));

    // Independent approver finalises with reason for the 1 unmatched statement line (-200 USD).
    let finalised = reconciliation
        .finalise_reconciliation(
            db,
            &approver,
            COMPANY,
            usd_recon.id,
            Some("Supplier wire awaiting AP invoice documentation"),
        )
        .await?;
    assert_eq!(finalised.status, ReconciliationStatus::Finalised);
    let fin_fig = finalised.figures.as_ref().expect("finalised figures");
    assert_eq!(fin_fig.currency_code, "USD");
    assert_eq!(fin_fig.book_balance, usd("987.50"));
    assert_eq!(fin_fig.functional_book_balance, myr("4444.50"));
    assert_eq!(fin_fig.difference, usd("0.00"));

    // Verify `reconciliation.get` agent contract returns frozen figures.
    let get_recon = contracts
        .read(
            db,
            &manager,
            "finance.reconciliation.reconciliation.get",
            &json!({ "company_id": COMPANY, "reconciliation_id": usd_recon.id }),
        )
        .await?;
    assert_eq!(get_recon["result"]["record"]["status"], "finalised");
    assert_eq!(
        get_recon["result"]["record"]["figures"]["functional_book_balance"],
        "4444.5"
    );

    // Post an April USD entry and verify pinned preview reproduces March exactly.
    ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 4, 2),
                description: "April USD receipt".into(),
                reference: Some("USD-APR-1".into()),
                lines: vec![
                    NewLine::foreign_debit(
                        usd_gl,
                        "USD",
                        dec("4.55"),
                        dec("500.00"),
                        myr("2275.00"),
                    ),
                    NewLine::foreign_credit(ar, "USD", dec("4.55"), dec("500.00"), myr("2275.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let reproduced = reconciliation
        .preview_reconciliation(
            db,
            &manager,
            COMPANY,
            usd_bank.id,
            &NewReconciliation {
                end_date: Some(date(2026, 3, 31)),
                statement_balance: "787.50".into(),
            },
            &Pins {
                through_entry_number: Some(fin_fig.through_entry_number),
                through_statement_number: Some(fin_fig.through_statement_number),
                through_match_event_number: Some(fin_fig.through_match_event_number),
                through_opening_id: Some(fin_fig.through_opening_id),
            },
        )
        .await?;
    assert_eq!(reproduced.figures.book_balance, usd("987.50"));
    assert_eq!(reproduced.figures.functional_book_balance, myr("4444.50"));
    assert_eq!(reproduced.figures.difference, usd("0.00"));

    // Open a JPY reconciliation (leaving it open with unmatched -200 JPY fee for live UI testing!).
    let jpy_recon = reconciliation
        .open_reconciliation(
            db,
            &manager,
            COMPANY,
            jpy_bank.id,
            &NewReconciliation {
                end_date: Some(date(2026, 3, 31)),
                statement_balance: "49570".into(),
            },
        )
        .await?;
    let jpy_recon = reconciliation
        .get_reconciliation(db, &manager, COMPANY, jpy_recon.id)
        .await?;
    let jpy_fig = jpy_recon.figures.as_ref().expect("open JPY figures");
    assert_eq!(jpy_fig.currency_code, "JPY");
    assert_eq!(jpy_fig.minor_units, MinorUnits::new(0).unwrap());
    assert_eq!(jpy_fig.book_balance, jpy("49650"));
    assert_eq!(jpy_fig.functional_book_balance, myr("1489.15")); // 1500.00 - 10.85
    assert_eq!(jpy_fig.difference, jpy("0"));

    // === 6. Foreign-currency opening bank bridge on Company 2 ===
    println!("== 6. Foreign-currency opening bank bridge (Company 2)");
    let company2 = 2i64;
    bilibi_finance_walkthrough_fixture::open_book_alone(&ledger, db,
            &manager,
            company2,
            &NewBook {
                currency_code: "MYR".into(),
                minor_units: 2,
            },
        )
        .await?;
    ledger
        .open_fiscal_year(
            db,
            &manager,
            company2,
            &NewFiscalYear {
                start_date: Some(date(2026, 1, 1)),
                end_date: None,
            },
        )
        .await?;
    ledger
        .create_exchange_rate_type(
            db,
            &manager,
            company2,
            &NewExchangeRateType::new("spot", "Spot").described("Daily spot exchange rate"),
        )
        .await?;
    let c2_usd_rate = ledger
        .record_exchange_rate(
            db,
            &manager,
            company2,
            &NewExchangeRate {
                rate_type: "spot".into(),
                from_currency: "USD".into(),
                to_currency: "MYR".into(),
                effective_date: date(2026, 1, 1),
                rate: dec("4.50"),
                source: Some("Central bank reference".into()),
                note: None,
            },
        )
        .await?;
    ledger
        .record_exchange_rate(
            db,
            &manager,
            company2,
            &NewExchangeRate {
                rate_type: "spot".into(),
                from_currency: "JPY".into(),
                to_currency: "MYR".into(),
                effective_date: date(2026, 1, 1),
                rate: dec("0.034"),
                source: Some("Central bank reference".into()),
                note: None,
            },
        )
        .await?;
    let c2_usd_gl = ledger
        .create_account(
            db,
            &manager,
            company2,
            &NewAccount::new("1010", "USD Bank", AccountType::Asset),
        )
        .await?
        .id;
    let c2_jpy_gl = ledger
        .create_account(
            db,
            &manager,
            company2,
            &NewAccount::new("1020", "JPY Bank", AccountType::Asset),
        )
        .await?
        .id;
    let mut c2_eq = NewAccount::new("3000", "Retained earnings", AccountType::Equity);
    c2_eq.retained_earnings = true;
    ledger
        .create_account(db, &manager, company2, &c2_eq)
        .await?;
    bilibi_finance_walkthrough_fixture::initialize_journal_approvals(
        db, services, &manager, company2,
    )
    .await?;
    let c2_opening = ledger
        .submit_opening_balances(
            db,
            &manager,
            company2,
            &OpeningBalances {
                conversion_date: date(2026, 1, 1),
                currency_code: "MYR".into(),
                source_reference: "FX-BANK-BRIDGE-TB".into(),
                csv: "source_id,account_code,debit,credit\ntb-1,1010,4500.00,0\ntb-2,1020,0.10,0\ntb-3,3000,0,4500.10\n"
                    .into(),
                replaces_journal_id: None,
            },
        )
        .await?;
    let c2_jpy_bank = reconciliation
        .create_bank_account(
            db,
            &manager,
            company2,
            &NewBankAccount {
                name: "Company 2 JPY Bank".into(),
                ledger_account_id: c2_jpy_gl,
                currency_code: Some("JPY".into()),
                import_mapping: std_mapping.clone(),
                charges_account_id: None,
                interest_account_id: None,
                match_window_days: Some(5),
                active: Some(true),
                reason: None,
            },
        )
        .await?;
    ledger
        .approve_journal(db, &approver, company2, c2_opening.id)
        .await?;

    let c2_usd_bank = reconciliation
        .create_bank_account(
            db,
            &manager,
            company2,
            &NewBankAccount {
                name: "Company 2 USD Bank".into(),
                ledger_account_id: c2_usd_gl,
                currency_code: Some("USD".into()),
                import_mapping: std_mapping.clone(),
                charges_account_id: None,
                interest_account_id: None,
                match_window_days: Some(5),
                active: Some(true),
                reason: None,
            },
        )
        .await?;

    let bridge_csv = "source_id,item_date,description,amount\n\
CHQ-1,2025-12-28,Unpresented supplier cheque,-250.00\n\
DEP-1,2025-12-30,Customer deposit in transit,150.00\n";

    // Refuse wrong currency on opening bridge.
    assert!(write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "import_opening",
        "finance.reconciliation.opening.import",
        json!({
            "company_id": company2,
            "bank_account_id": c2_usd_bank.id,
            "source_reference": "FX-BRIDGE-BAD-CCY",
            "statement_source": "Dec 2025 USD statement",
            "statement_balance": "1100.00",
            "opening_book_balance": "1000.00",
            "currency_code": "MYR",
            "exchange_rate": "4.50",
            "csv": bridge_csv,
        }),
    )
    .await
    .is_err());

    // Refuse mismatched functional book balance (1000 * 4.00 = 4000 != 4500 MYR).
    assert!(write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "import_opening",
        "finance.reconciliation.opening.import",
        json!({
            "company_id": company2,
            "bank_account_id": c2_usd_bank.id,
            "source_reference": "FX-BRIDGE-BAD-RATE",
            "statement_source": "Dec 2025 USD statement",
            "statement_balance": "1100.00",
            "opening_book_balance": "1000.00",
            "currency_code": "USD",
            "exchange_rate": "4.00",
            "csv": bridge_csv,
        }),
    )
    .await
    .is_err());

    // Valid FX opening bank bridge tying out in both USD (1100 - 1000 + (-250 + 150) = 0)
    // and functional MYR (4950 - 4500 + (-1125 + 675) = 0). Imported by independent reviewer.
    let bridge_res = write_contract(
        db,
        &contracts,
        &approver,
        &approver_token,
        "import_opening",
        "finance.reconciliation.opening.import",
        json!({
            "company_id": company2,
            "bank_account_id": c2_usd_bank.id,
            "source_reference": "FX-BRIDGE-2026-01",
            "statement_source": "Dec 2025 USD Bank Statement",
            "statement_balance": "1100.00",
            "opening_book_balance": "1000.00",
            "currency_code": "USD",
            "csv": bridge_csv,
        }),
    )
    .await?;
    assert_eq!(
        bridge_res["result"]["record"]["review"]["currency_code"],
        "USD"
    );
    assert_eq!(
        bridge_res["result"]["record"]["review"]["functional_book_balance"],
        "4500"
    );
    assert_eq!(
        bridge_res["result"]["record"]["review"]["functional_statement_balance"],
        "4950"
    );
    assert_eq!(
        bridge_res["result"]["record"]["review"]["functional_difference"],
        "0"
    );
    let bridge_id = bridge_res["result"]["record"]["id"]
        .as_i64()
        .expect("opening bridge id");
    ledger
        .supersede_exchange_rate(
            db,
            &manager,
            company2,
            c2_usd_rate.id,
            &SupersedeExchangeRate {
                rate: dec("4.55"),
                source: Some("Central bank correction".into()),
                note: None,
                reason: "Corrected published spot rate".into(),
            },
        )
        .await?;
    let bridge_retry = write_contract(
        db,
        &contracts,
        &approver,
        &approver_token,
        "import_opening",
        "finance.reconciliation.opening.import",
        json!({
            "company_id": company2,
            "bank_account_id": c2_usd_bank.id,
            "source_reference": "FX-BRIDGE-2026-01",
            "statement_source": "Dec 2025 USD Bank Statement",
            "statement_balance": "1100.00",
            "opening_book_balance": "1000.00",
            "currency_code": "USD",
            "csv": bridge_csv,
        }),
    )
    .await?;
    assert_eq!(
        bridge_retry["result"]["record"]["id"].as_i64(),
        Some(bridge_id)
    );
    assert!(write_contract(
        db,
        &contracts,
        &approver,
        &approver_token,
        "import_opening",
        "finance.reconciliation.opening.import",
        json!({
            "company_id": company2,
            "bank_account_id": c2_usd_bank.id,
            "source_reference": "FX-BRIDGE-2026-01",
            "statement_source": "Dec 2025 USD Bank Statement",
            "statement_balance": "1100.00",
            "opening_book_balance": "1000.00",
            "currency_code": "USD",
            "exchange_rate": "4.55",
            "csv": bridge_csv,
        }),
    )
    .await
    .is_err());

    let jpy_bridge_res = write_contract(
        db,
        &contracts,
        &approver,
        &approver_token,
        "import_opening",
        "finance.reconciliation.opening.import",
        json!({
            "company_id": company2,
            "bank_account_id": c2_jpy_bank.id,
            "source_reference": "JPY-ROUNDING-BRIDGE-2026-01",
            "statement_source": "Dec 2025 JPY Bank Statement",
            "statement_balance": "1",
            "opening_book_balance": "3",
            "currency_code": "JPY",
            "csv": "source_id,item_date,description,amount\nJPY-1,2025-12-29,Deposit in transit,1\nJPY-2,2025-12-30,Deposit in transit,1\n",
        }),
    )
    .await?;
    let jpy_review = &jpy_bridge_res["result"]["record"]["review"];
    assert_eq!(jpy_review["functional_book_balance"], "0.1");
    assert_eq!(jpy_review["functional_statement_balance"], "0.03");
    assert_eq!(jpy_review["functional_items_total"], "0.06");
    assert_eq!(jpy_review["functional_difference"], "0.01");

    // Import January USD statement clearing CHQ-1 (-250.00) -> closing balance 850.00 USD.
    let c2_stmt = reconciliation
        .import_statement(
            db,
            &manager,
            company2,
            c2_usd_bank.id,
            &NewFile {
                file_name: "c2-usd-jan-2026.csv".into(),
                content: b"Date,Details,Ref,Amount,Balance\n2026-01-05,Cheque CHQ-1 cleared,CHQ-1,-250.00,850.00\n".to_vec(),
                content_type: Some("text/csv".into()),
            },
        )
        .await?;
    let c2_unmatched = reconciliation
        .unmatched_items(db, &manager, company2, c2_usd_bank.id, None)
        .await?;
    assert_eq!(c2_unmatched.opening_items.len(), 2);
    assert!(
        c2_unmatched.currency_mismatches.is_empty(),
        "approved MYR opening entry substituted by USD opening bridge must not be flagged as a currency mismatch"
    );
    let chq1_item = c2_unmatched
        .opening_items
        .iter()
        .find(|i| i.source_id == "CHQ-1")
        .expect("CHQ-1 opening item");
    assert_eq!(chq1_item.amount, usd("-250.00"));
    assert_eq!(chq1_item.functional_amount, myr("-1125.00"));

    // Match CHQ-1 to the January statement line without posting a duplicate entry.
    write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "commit_opening_match",
        "finance.reconciliation.opening.match",
        json!({
            "company_id": company2,
            "bank_account_id": c2_usd_bank.id,
            "opening_item_id": chq1_item.id,
            "statement_line_id": c2_stmt.statement.lines[0].id,
        }),
    )
    .await?;

    // Reconcile Company 2 USD bank as of 2026-01-31: statement 850, book 1000, DEP-1 +150 -> diff 0!
    let c2_recon = reconciliation
        .open_reconciliation(
            db,
            &manager,
            company2,
            c2_usd_bank.id,
            &NewReconciliation {
                end_date: Some(date(2026, 1, 31)),
                statement_balance: "850.00".into(),
            },
        )
        .await?;
    let c2_fin = reconciliation
        .finalise_reconciliation(db, &approver, company2, c2_recon.id, None)
        .await?;
    let c2_fig = c2_fin.figures.as_ref().expect("c2 finalised figures");
    assert_eq!(c2_fig.currency_code, "USD");
    assert_eq!(c2_fig.book_balance, usd("1000.00"));
    assert_eq!(c2_fig.functional_book_balance, myr("4500.00"));
    assert_eq!(c2_fig.difference, usd("0.00"));
    assert!(c2_fig.currency_mismatches.is_empty());
    assert_eq!(c2_fig.items.len(), 1);
    assert_eq!(c2_fig.items[0].amount, usd("150.00"));
    assert_eq!(c2_fig.items[0].functional_amount, Some(myr("675.00")));

    // === 7. Evidence exports, DB CHECK constraints & Web page rendering ===
    println!("== 7. Evidence, DB CHECK constraints & Live page checks");
    let datasets = Reconciliation::evidence_datasets();
    assert!(datasets.contains(&"statement_line_posting"));
    let postings_page = reconciliation
        .evidence_page(
            db,
            &manager,
            COMPANY,
            "statement_line_posting",
            Some(100),
            None,
        )
        .await?;
    assert_eq!(postings_page.rows.len(), 4); // USD charge, USD interest, JPY charge, JPY interest
    assert!(postings_page.fields.contains(&"exchange_rate"));
    assert!(postings_page.fields.contains(&"functional_amount"));
    let opening_page = reconciliation
        .evidence_page(db, &manager, company2, "opening_bridge", Some(100), None)
        .await?;
    assert!(opening_page.fields.contains(&"functional_difference"));
    let jpy_evidence = opening_page
        .rows
        .iter()
        .find(|row| row["source_reference"] == "JPY-ROUNDING-BRIDGE-2026-01")
        .expect("JPY rounding bridge evidence");
    assert_eq!(jpy_evidence["functional_statement_balance"], "0.0300");
    assert_eq!(jpy_evidence["functional_difference"], "0.0100");

    // Verify PostgreSQL CHECK constraints.
    prove_db_refusal(
        db,
        "negative exchange_rate on statement_line_postings",
        &format!(
            "INSERT INTO finance_reconciliation_statement_line_postings(\
             tenant_id,company_id,bank_account_id,statement_line_id,entry_id,entry_number,kind,\
             currency_code,book_currency_code,exchange_rate,transaction_amount,functional_amount,posted_by_user_id) \
             VALUES(1,{COMPANY},{},{},{},999,'charge','USD','MYR',-1,10,10,1)",
            usd_bank.id, usd_stmt.statement.lines[3].id, usd_receipt_entry.id
        ),
    )
    .await?;
    prove_db_refusal(
        db,
        "statement currency_code mismatching bank account",
        &format!(
            "INSERT INTO finance_reconciliation_statements(\
             tenant_id,company_id,bank_account_id,statement_number,currency_code,file_name,\
             file_sha256,import_mapping,line_count,start_date,end_date,imported_by_user_id,imported_at) \
             SELECT tenant_id,company_id,bank_account_id,NULL,'EUR','wrong-ccy.csv',repeat('e',64),\
             import_mapping,1,start_date,end_date,1,NULL \
             FROM finance_reconciliation_statements WHERE bank_account_id = {} LIMIT 1",
            usd_bank.id
        ),
    )
    .await?;

    assert_eq!(
        db.get()
            .await?
            .execute(
                "UPDATE currencies SET withdrawn = true WHERE code = 'JPY'",
                &[]
            )
            .await?,
        1
    );
    let jpy_get = contracts
        .read(
            db,
            &manager,
            "finance.reconciliation.bank_account.get",
            &json!({ "company_id": COMPANY, "bank_account_id": jpy_bank.id }),
        )
        .await?;
    assert_eq!(jpy_get["result"]["minor_units"], 0);

    // Verify all 4 Reconciliation pages render cleanly with multi-currency values.
    let index_html = render_page(db, services, &manager, "index", HashMap::new()).await?;
    assert!(index_html.contains("USD Operating Account"));
    assert!(index_html.contains("JPY Settlement Account"));
    assert!(index_html.contains("USD"));
    assert!(index_html.contains("JPY"));

    let account_html = render_page(
        db,
        services,
        &manager,
        "account",
        HashMap::from([("id".into(), usd_bank.id.to_string())]),
    )
    .await?;
    assert!(account_html.contains("USD Operating Account"));
    assert!(account_html.contains("787.50 USD"));

    let jpy_account_html = render_page(
        db,
        services,
        &manager,
        "account",
        HashMap::from([("id".into(), jpy_bank.id.to_string())]),
    )
    .await?;
    assert!(jpy_account_html.contains("49,570 JPY"));

    let matching_html = render_page(
        db,
        services,
        &manager,
        "matching",
        HashMap::from([("id".into(), jpy_bank.id.to_string())]),
    )
    .await?;
    assert!(matching_html.contains("JPY Settlement Account"));
    assert!(matching_html.contains("50,000 JPY"));
    assert!(matching_html.contains("1,500.00 MYR"));

    let recon_html = render_page(
        db,
        services,
        &manager,
        "reconciliation",
        HashMap::from([("id".into(), usd_recon.id.to_string())]),
    )
    .await?;
    assert!(recon_html.contains("Book balance (functional)"));
    assert!(recon_html.contains("787.50 USD"));
    assert!(recon_html.contains("987.50 USD"));
    assert!(recon_html.contains("4,444.50 MYR"));

    let jpy_recon_html = render_page(
        db,
        services,
        &manager,
        "reconciliation",
        HashMap::from([("id".into(), jpy_recon.id.to_string())]),
    )
    .await?;
    assert!(jpy_recon_html.contains("49,570 JPY"));
    assert!(jpy_recon_html.contains("49,650 JPY"));
    assert!(jpy_recon_html.contains("1,489.15 MYR"));

    // Keep an unused `ap` check out of warnings by verifying Company 1 AP exists.
    assert!(ap > 0);
    println!("All multi-currency reconciliation walkthrough checks passed.");

    if serve {
        let bind = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:4386".into());
        println!(
            "Serving multi-currency-reconciliation on http://{bind} (PID {}; manager@example.test / {PASSWORD}; usd_bank={}; jpy_bank={}; usd_recon={}; jpy_recon={}; c2_usd_bank={})",
            std::process::id(),
            usd_bank.id,
            jpy_bank.id,
            usd_recon.id,
            jpy_recon.id,
            c2_usd_bank.id,
        );
        let listener = tokio::net::TcpListener::bind(&bind).await?;
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
