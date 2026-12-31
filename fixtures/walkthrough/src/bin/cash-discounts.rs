//! Disposable early-payment cash-discount proof for Finance Receivables.
//! Proves term configuration, customer/invoice defaults, automatic and explicit
//! settlement rebates (including opening invoices), balanced GL posting,
//! atomic reversal, settlement facts and domain events, agent operation
//! review/commit, refusals, SQL constraints, evidence export and row audits.
use bilibi_agent_api::page::PageContracts;
use bilibi_agent_api::plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans};
use bilibi_authz::grants::Grants;
use bilibi_finance_ledger::{
    AccountChange, AccountType, Ledger, NewAccount, NewBook, NewFiscalYear, OpeningBalances,
};
use bilibi_finance_receivables::{
    AgingOptions, BalancePins, ReceivableError as R, Receivables, CASH_DISCOUNT_REVERSED_EVENT,
    CASH_DISCOUNT_SETTLED_EVENT,
};
use bilibi_finance_walkthrough_fixture::{sign_in, CHART, CURRENCY, MINOR_UNITS};
use bilibi_tenancy::{Authentication, ProofFuture};
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::sync::Arc;

#[path = "../print_dates.rs"]
mod print_dates;

struct Authority(Arc<Authentication>);
impl PlanAuthority for Authority {
    fn verify<'a>(
        &'a self,
        tx: &'a tokio_postgres::Transaction<'_>,
    ) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self
                    .0
                    .authenticate_session(tx, 1, 1, None, Some(1), String::new())
                    .await?,
                credential_binding: "cash-discounts-fixture:1".into(),
            })
        })
    }
}

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();

fn expect_field<T: std::fmt::Debug>(
    result: std::result::Result<T, R>,
    field: &str,
    contains: &str,
) {
    match result {
        Err(R::Invalid(errors)) => {
            assert!(
                errors
                    .iter()
                    .any(|e| e.field == field && e.message.contains(contains)),
                "expected error on `{field}` containing `{contains}`, got {errors:?}"
            );
        }
        other => panic!("expected Invalid on `{field}` containing `{contains}`, got {other:?}"),
    }
}

fn dec(s: &str) -> Decimal {
    Decimal::from_str_exact(s).expect("decimal")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:3188".into());
    let app = bilibi_web::App::new(&pool, &origin)?;
    let services = &app.services;
    bilibi_finance_walkthrough_fixture::without_step_up(services)?;
    bilibi_finance_walkthrough_fixture::install_platform(db).await?;
    services
        .get::<Grants>("base/authz.grants")?
        .reconcile(db)
        .await?;

    // Give admin and manager full Finance + Core access on Company 001.
    db.get()
        .await?
        .batch_execute(
            "INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES(4,1,'person_4','Alex Admin','human','admin@example.test') ON CONFLICT DO NOTHING;
             INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title) VALUES(3,1,4,1,'Reviewer') ON CONFLICT DO NOTHING;
             UPDATE users SET person_id=4 WHERE id=4 AND tenant_id=1 AND person_id IS NULL;
             INSERT INTO user_desks(tenant_id,user_id,company_id) SELECT tenant_id,id,1 FROM users WHERE id=4 AND tenant_id=1 ON CONFLICT DO NOTHING;
             SELECT setval(pg_get_serial_sequence('persons','id'),(SELECT max(id) FROM persons));
             SELECT setval(pg_get_serial_sequence('person_affiliations','id'),(SELECT max(id) FROM person_affiliations))",
        )
        .await?;
    let admin = sign_in(db, services, 1, 4).await?;
    if let Ok(root) = std::env::var("BILIBI_ATTACHMENTS_DEMO_ROOT") {
        std::fs::create_dir_all(&root)?;
        bilibi_finance_walkthrough_fixture::attachments::configure_storage(
            db, services, &admin, &root,
        )
        .await?;
        let chromium = std::env::var("WALKTHROUGH_CHROMIUM")
            .or_else(|_| std::env::var("BILIBI_PDF_CHROMIUM"))
            .ok()
            .filter(|p| !p.trim().is_empty())
            .or_else(|| {
                ["/usr/bin/google-chrome", "/usr/bin/chromium"]
                    .into_iter()
                    .find(|p| std::path::Path::new(p).exists())
                    .map(str::to_owned)
            });
        if let Some(binary) = chromium {
            let boundary =
                services.get::<bilibi_database::MutationBoundary>("base/database.mutations")?;
            let settings = services.get::<bilibi_settings::Settings>("base/settings.store")?;
            let client = db.get_mut().await?;
            let mut tx = boundary
                .begin(client, admin.mutation_context("walkthrough.pdf_settings"))
                .await?;
            settings
                .put(
                    &mut tx,
                    &admin,
                    bilibi_settings::Target::Global,
                    "pdf.chromium.binary",
                    json!(binary),
                )
                .await?;
            tx.commit().await?;
        }
    }
    let grants = services.get::<Grants>("base/authz.grants")?;
    for user in [1, 4] {
        for cap in bilibi_finance_receivables::CAPABILITIES
            .into_iter()
            .chain(bilibi_finance_ledger::CAPABILITIES)
            .chain([
                bilibi_company::VIEW,
                bilibi_company::CREATE,
                bilibi_company::UPDATE,
                "admin.address.view",
            ])
        {
            grants
                .set_direct(
                    db,
                    &admin,
                    user,
                    cap,
                    Some(bilibi_authz::grants::Direct::Allow(
                        bilibi_authz::Reach::All,
                    )),
                )
                .await?;
        }
    }
    let manager = sign_in(db, services, 1, 1).await?;
    let checker = sign_in(db, services, 1, 4).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let ar = services.get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let authority = Authority(services.get::<Authentication>("base/tenancy.authentication")?);

    // Open book, chart of accounts (including contra-revenue and expense discount accounts), and fiscal year.
    bilibi_finance_walkthrough_fixture::open_book_alone(&ledger, db,
            &manager,
            1,
            &NewBook {
                currency_code: CURRENCY.into(),
                minor_units: MINOR_UNITS,
            },
        )
        .await?;
    for (code, name, kind, retained) in CHART {
        let mut new = NewAccount::new(code, name, kind);
        new.retained_earnings = retained;
        ledger.create_account(db, &manager, 1, &new).await?;
    }
    let contra_rev = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount::new("4900", "Cash Discounts Allowed", AccountType::Income),
        )
        .await?;
    let disc_exp = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount::new("5900", "Early Settlement Rebates", AccountType::Expense),
        )
        .await?;
    let inactive_exp = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount::new("5999", "Retired Rebates", AccountType::Expense),
        )
        .await?;
    ledger
        .update_account(
            db,
            &manager,
            1,
            inactive_exp.id,
            &AccountChange {
                active: Some(false),
                ..Default::default()
            },
        )
        .await?;
    let accounts = ledger.list_accounts(db, &manager, 1).await?;
    let acc = |code: &str| {
        accounts
            .iter()
            .find(|a| a.code == code)
            .unwrap_or_else(|| panic!("account {code}"))
            .id
    };
    let bank = acc("1000");
    let control = acc("1100");
    let revenue = acc("4000");
    let liability = acc("2000");

    ledger
        .open_fiscal_year(
            db,
            &manager,
            1,
            &NewFiscalYear {
                start_date: Some(date(2026, 1, 1)),
                end_date: Some(date(2026, 12, 31)),
            },
        )
        .await?;

    // Approve opening balances (500.00 in Receivables control) before posting live invoices,
    // so we can import an opening invoice and settle it with an early-payment cash discount.
    bilibi_finance_walkthrough_fixture::initialize_journal_approvals(db, services, &manager, 1)
        .await?;
    let opening_j = ledger
        .submit_opening_balances(
            db,
            &manager,
            1,
            &OpeningBalances {
                conversion_date: date(2026, 10, 1),
                currency_code: CURRENCY.into(),
                source_reference: "OPEN-CD-2026".into(),
                csv: "source_id,account_code,debit,credit\nreceivables,1100,500.00,\ncapital,3000,,500.00\n"
                    .into(),
                replaces_journal_id: None,
            },
        )
        .await?;
    ledger
        .approve_journal(db, &checker, 1, opening_j.id)
        .await?;
    bilibi_finance_walkthrough_fixture::initialize_journal_approvals(db, services, &manager, 1)
        .await?;

    // Configure Receivables initially WITHOUT cash_discount_account_id so we can prove the missing-account refusal.
    let setup = ar
        .configure(
            db,
            &manager,
            1,
            &json!({"receivable_account_id": control, "income_account_id": revenue}),
        )
        .await?;
    assert_eq!(setup.cash_discount_account_id, None);
    let inv_series = ar
        .create_series(
            db,
            &manager,
            1,
            &json!({"code": "INV", "name": "Invoices", "kind": "invoice", "prefix": "INV-", "number_width": 4}),
        )
        .await?;
    let open_series = ar
        .create_series(
            db,
            &manager,
            1,
            &json!({"code": "OPN", "name": "Opening invoices", "kind": "invoice", "prefix": "OPN-", "number_width": 4}),
        )
        .await?;
    let cn_series = ar
        .create_series(
            db,
            &manager,
            1,
            &json!({"code": "CN", "name": "Credit notes", "kind": "credit_note", "prefix": "CN-", "number_width": 4}),
        )
        .await?;
    let rct_series = ar
        .create_series(
            db,
            &manager,
            1,
            &json!({"code": "RCT", "name": "Receipts", "kind": "payment", "prefix": "RCT-", "number_width": 4}),
        )
        .await?;

    // 1. Term validation & refusals.
    expect_field(
        ar.create_cash_discount_term(
            db,
            &manager,
            1,
            &json!({"code": "BAD1", "name": "Zero rate", "discount_days": 10, "rate": "0"}),
        )
        .await,
        "rate",
        "greater than 0",
    );
    expect_field(
        ar.create_cash_discount_term(
            db,
            &manager,
            1,
            &json!({"code": "BAD2", "name": "Full rate", "discount_days": 10, "rate": "100"}),
        )
        .await,
        "rate",
        "less than 100",
    );
    expect_field(
        ar.create_cash_discount_term(
            db,
            &manager,
            1,
            &json!({"code": "BAD3", "name": "Too fine", "discount_days": 10, "rate": "2.12345"}),
        )
        .await,
        "rate",
        "more than 4 decimal places",
    );
    expect_field(
        ar.create_cash_discount_term(
            db,
            &manager,
            1,
            &json!({"code": "BAD4", "name": "Negative days", "discount_days": -1, "rate": "2"}),
        )
        .await,
        "discount_days",
        "greater than or equal to 0",
    );
    expect_field(
        ar.create_cash_discount_term(
            db,
            &manager,
            1,
            &json!({"code": "BAD5", "name": "Wrong account", "discount_days": 10, "rate": "2", "account_id": liability}),
        )
        .await,
        "account_id",
        "income or expense",
    );
    expect_field(
        ar.create_cash_discount_term(
            db,
            &manager,
            1,
            &json!({"code": "BAD6", "name": "Inactive account", "discount_days": 10, "rate": "2", "account_id": inactive_exp.id}),
        )
        .await,
        "account_id",
        "inactive",
    );

    // Create two terms: 2/10 (uses company default account) and 3/7 (explicit contra-revenue account).
    let term_2_10 = ar
        .create_cash_discount_term(
            db,
            &manager,
            1,
            &json!({"code": "2/10", "name": "2% within 10 days", "discount_days": 10, "rate": "2"}),
        )
        .await?;
    assert_eq!(term_2_10.code, "2/10");
    assert_eq!(term_2_10.discount_days, 10);
    assert_eq!(term_2_10.rate, dec("2"));
    assert_eq!(term_2_10.account_id, None);
    assert!(term_2_10.active);

    // Duplicate code refused.
    expect_field(
        ar.create_cash_discount_term(
            db,
            &manager,
            1,
            &json!({"code": "2/10", "name": "Duplicate", "discount_days": 5, "rate": "1"}),
        )
        .await,
        "code",
        "already been taken",
    );

    let term_3_7 = ar
        .create_cash_discount_term(
            db,
            &manager,
            1,
            &json!({"code": "3/7", "name": "3% within 7 days", "discount_days": 7, "rate": "3.0000", "account_id": contra_rev.id}),
        )
        .await?;
    assert_eq!(term_3_7.account_id, Some(contra_rev.id));

    // Deactivate 3/7 temporarily to prove inactive term refusal.
    let inactive_3_7 = ar
        .update_cash_discount_term(
            db,
            &manager,
            1,
            term_3_7.id,
            &json!({"name": "3% in 7 days (paused)", "active": false}),
        )
        .await?;
    assert!(!inactive_3_7.active);
    assert_eq!(inactive_3_7.code, "3/7");
    assert_eq!(inactive_3_7.rate, dec("3"));

    // Create customer with default term 2/10 (linking fixture Company 35).
    expect_field(
        ar.create_customer(
            db,
            &manager,
            1,
            &json!({"record_kind": "company", "record_id": 35, "payment_terms_days": 30, "cash_discount_term_id": term_3_7.id}),
        )
        .await,
        "cash_discount_term_id",
        "inactive cash discount term",
    );
    let customer = ar
        .create_customer(
            db,
            &manager,
            1,
            &json!({"record_kind": "company", "record_id": 35, "payment_terms_days": 30, "cash_discount_term_id": term_2_10.id}),
        )
        .await?;
    assert_eq!(customer.cash_discount_term_id, Some(term_2_10.id));

    // Import the opening invoice backing the 500.00 opening control balance so control ties out throughout.
    let csv = format!(
        "source_id,customer_code,document_reference,document_date,due_date,original_total,outstanding,control_account_code,party_kind,item_kind,source_kind,source_system,currency_code,source_tax_facts\n\
         SRC-1,{},OLD-INV-01,2026-09-25,2026-10-25,500.00,500.00,1100,company,invoice,invoice,Legacy,{CURRENCY},unknown\n",
        customer.code
    );
    ar.import_opening_invoices(
        db,
        &checker,
        1,
        &json!({
            "source_reference": "OPEN-CD-1",
            "currency_code": CURRENCY,
            "series_id": open_series.id,
            "csv": csv,
            "opening_account_classifications": { control.to_string(): "receivables_control" }
        }),
    )
    .await?;
    let open_doc_id = ar
        .list_documents(db, &manager, 1, &Default::default())
        .await?
        .into_iter()
        .next()
        .expect("opening invoice")
        .id;

    // Draft invoice inherits customer default term 2/10 automatically.
    let draft1 = ar
        .create_draft(
            db,
            &manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": customer.id,
                "issue_date": "2026-10-01",
                "lines": [{"description": "Advisory retainer", "quantity": "1", "unit_price": "1000.00"}]
            }),
        )
        .await?;
    assert_eq!(draft1.cash_discount_term_id, Some(term_2_10.id));
    let inv1 = ar.issue_document(db, &manager, 1, draft1.id).await?;
    assert_eq!(inv1.cash_discount_term_id, Some(term_2_10.id));

    // Credit notes refuse cash_discount_term_id.
    expect_field(
        ar.create_draft(
            db,
            &manager,
            1,
            &json!({
                "kind": "credit_note",
                "series_id": cn_series.id,
                "customer_id": customer.id,
                "credited_document_id": inv1.id,
                "cash_discount_term_id": term_2_10.id,
                "description": "Test",
                "lines": [{"description": "Adjustment", "quantity": "1", "unit_price": "10.00"}]
            }),
        )
        .await,
        "cash_discount_term_id",
        "only invoices",
    );

    // 2. Missing discount account refusal (neither term 2/10 nor setup has one yet).
    expect_field(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-08",
                "amount": "980.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv1.id, "amount": "1000.00", "apply_cash_discount": true}]
            }),
        )
        .await,
        "discount_amount",
        "Configure a cash discount account",
    );

    // Configure company default cash_discount_account_id and verify setup_changes records it.
    let setup = ar
        .configure(
            db,
            &manager,
            1,
            &json!({"cash_discount_account_id": disc_exp.id, "invoice_layout": {"address": "12 Market Way, Kuala Lumpur"}}),
        )
        .await?;
    assert_eq!(setup.cash_discount_account_id, Some(disc_exp.id));
    let changes = ar
        .list_setup_changes(db, &manager, 1, &Default::default())
        .await?;
    assert!(changes
        .iter()
        .any(|c| c.field == "cash_discount_account_id" && c.new_value == disc_exp.id));

    // 3. Refusals: expired window, over-discount (> term rate and >= settled), inactive term.
    expect_field(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-12",
                "amount": "980.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv1.id, "amount": "1000.00", "apply_cash_discount": true}]
            }),
        )
        .await,
        "cash_discount_term_id",
        "window ended on 11 Oct 2026",
    );
    expect_field(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-08",
                "amount": "975.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv1.id, "amount": "1000.00", "cash_discount_term_id": term_2_10.id, "discount_amount": "25.00"}]
            }),
        )
        .await,
        "discount_amount",
        "exceeds the maximum early-payment discount",
    );
    expect_field(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-08",
                "amount": "1.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv1.id, "amount": "1000.00", "discount_amount": "1000.00"}]
            }),
        )
        .await,
        "discount_amount",
        "needs an early-payment cash discount term",
    );
    // Substituting a different company term (3/7) onto inv1 (issued with 2/10) is refused.
    expect_field(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-05",
                "amount": "970.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv1.id, "amount": "1000.00", "cash_discount_term_id": term_3_7.id}]
            }),
        )
        .await,
        "cash_discount_term_id",
        "must match the early-payment cash discount term agreed on this invoice",
    );
    // Deactivating the invoice's own agreed term (2/10) refuses receipt discount until reactivated.
    ar.update_cash_discount_term(db, &manager, 1, term_2_10.id, &json!({"active": false}))
        .await?;
    expect_field(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-05",
                "amount": "980.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv1.id, "amount": "1000.00", "cash_discount_term_id": term_2_10.id}]
            }),
        )
        .await,
        "cash_discount_term_id",
        "inactive cash discount term",
    );
    ar.update_cash_discount_term(db, &manager, 1, term_2_10.id, &json!({"active": true}))
        .await?;

    // 4. Eligible automatic settlement on Day 7 (2026-10-08 <= 2026-10-11): Debit Bank 980 + Debit Discount 20 = Credit AR 1000.
    let paid1 = ar
        .record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-08",
                "amount": "980.00",
                "deposit_account_id": bank,
                "reference": "FPX-001",
                "allocations": [{"document_id": inv1.id, "amount": "1000.00", "apply_cash_discount": true}]
            }),
        )
        .await?;
    assert_eq!(paid1.amount.amount(), dec("980.00"));
    assert_eq!(paid1.discount_total.amount(), dec("20.00"));
    assert_eq!(paid1.allocations.len(), 1);
    assert_eq!(paid1.allocations[0].settled_amount.amount(), dec("1000.00"));
    assert_eq!(paid1.allocations[0].cash_received.amount(), dec("980.00"));
    assert_eq!(paid1.allocations[0].discount_amount.amount(), dec("20.00"));
    assert_eq!(
        paid1.allocations[0].cash_discount_term_id,
        Some(term_2_10.id)
    );
    assert_eq!(paid1.allocations[0].discount_account_id, Some(disc_exp.id));

    let entry1 = ledger
        .get_entry(db, &manager, 1, paid1.ledger_entry_id)
        .await?;
    assert_eq!(entry1.lines.len(), 3);
    assert!(entry1
        .lines
        .iter()
        .any(|l| l.account_id == bank && l.debit.amount() == dec("980.00") && l.credit.is_zero()));
    assert!(entry1.lines.iter().any(|l| {
        l.account_id == disc_exp.id && l.debit.amount() == dec("20.00") && l.credit.is_zero()
    }));
    assert!(entry1.lines.iter().any(|l| {
        l.account_id == control && l.credit.amount() == dec("1000.00") && l.debit.is_zero()
    }));

    let inv1_after = ar.get_document(db, &manager, 1, inv1.id).await?;
    assert_eq!(inv1_after.outstanding.unwrap().amount(), dec("0.00"));
    let tie1 = ar
        .tie_out_control_accounts(db, &manager, 1, date(2026, 10, 31), &BalancePins::default())
        .await?;
    assert!(
        tie1.tied_out,
        "control must tie out after discounted receipt: {tie1:?}"
    );

    // Check settlement facts & domain event.
    let facts = ar
        .list_cash_discount_settlements(db, &manager, 1, None, None)
        .await?;
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].payment_id, paid1.id);
    assert_eq!(facts[0].discount_total.amount(), dec("20.00"));
    assert!(!facts[0].reversed);
    let settled_events: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_events WHERE tenant_id=1 AND name=$1",
            &[&CASH_DISCOUNT_SETTLED_EVENT],
        )
        .await?
        .get(0);
    assert_eq!(settled_events, 1);

    // 5. Atomic reversal of the discounted receipt restores both receivables and discount GL account.
    let rev1 = ar
        .reverse_payment(
            db,
            &manager,
            1,
            paid1.id,
            &json!({"reversal_date": "2026-10-08", "reason": "Dishonoured cheque"}),
        )
        .await?;
    let rev_entry_id = rev1.reversal.as_ref().expect("reversal").ledger_entry_id;
    let rev_entry = ledger.get_entry(db, &manager, 1, rev_entry_id).await?;
    assert!(rev_entry
        .lines
        .iter()
        .any(|l| l.account_id == bank && l.credit.amount() == dec("980.00")));
    assert!(rev_entry
        .lines
        .iter()
        .any(|l| l.account_id == disc_exp.id && l.credit.amount() == dec("20.00")));
    assert!(rev_entry
        .lines
        .iter()
        .any(|l| l.account_id == control && l.debit.amount() == dec("1000.00")));

    let inv1_restored = ar.get_document(db, &manager, 1, inv1.id).await?;
    assert_eq!(inv1_restored.outstanding.unwrap().amount(), dec("1000.00"));
    let tie2 = ar
        .tie_out_control_accounts(db, &manager, 1, date(2026, 10, 31), &BalancePins::default())
        .await?;
    assert!(tie2.tied_out, "control must tie out after reversal");
    let facts_rev = ar
        .list_cash_discount_settlements(db, &manager, 1, None, None)
        .await?;
    assert!(facts_rev[0].reversed);
    let reversed_events: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_events WHERE tenant_id=1 AND name=$1",
            &[&CASH_DISCOUNT_REVERSED_EVENT],
        )
        .await?
        .get(0);
    assert_eq!(reversed_events, 1);

    // 6. Finding 1: Reactivate 3/7 via reviewed agent plan; verify receipt posters CANNOT substitute
    //    active 3/7 onto inv1 (issued with 2/10) or apply discounts to an invoice that cleared its term.
    let reactivate_ops = vec![PlannedOperation {
        key: "finance.receivables.cash_discount.update".into(),
        input: json!({"company_id": 1, "cash_discount_term_id": term_3_7.id, "name": "3% within 7 days", "active": true}),
    }];
    let preview1 = plans.preview(db, &authority, &reactivate_ops).await?;
    assert_eq!(
        preview1["valid"], true,
        "term update preview failed: {preview1}"
    );
    plans
        .commit(db, &manager, &authority, &reactivate_ops)
        .await?;

    // Active 3/7 is STILL refused on inv1 (agreed term is 2/10).
    expect_field(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-08",
                "amount": "970.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv1.id, "amount": "1000.00", "cash_discount_term_id": term_3_7.id}]
            }),
        )
        .await,
        "cash_discount_term_id",
        "must match the early-payment cash discount term agreed on this invoice",
    );

    // Issue a new invoice inv_3_7 explicitly agreed with 3/7 and settle via reviewed agent plan (contra-revenue account).
    let draft_3_7 = ar
        .create_draft(
            db,
            &manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": customer.id,
                "issue_date": "2026-10-01",
                "cash_discount_term_id": term_3_7.id,
                "lines": [{"description": "Retainer on 3/7", "quantity": "1", "unit_price": "1000.00"}]
            }),
        )
        .await?;
    let inv_3_7 = ar.issue_document(db, &manager, 1, draft_3_7.id).await?;
    let pay_ops = vec![PlannedOperation {
        key: "finance.receivables.payment.record".into(),
        input: json!({
            "company_id": 1,
            "series_id": rct_series.id,
            "customer_id": customer.id,
            "payment_date": "2026-10-08",
            "amount": "970.00",
            "deposit_account_id": bank,
            "reference": "FPX-002",
            "allocations": [{"document_id": inv_3_7.id, "amount": "1000.00", "cash_discount_term_id": term_3_7.id}]
        }),
    }];
    let preview2 = plans.preview(db, &authority, &pay_ops).await?;
    assert_eq!(
        preview2["valid"], true,
        "payment preview failed: {preview2}"
    );
    let committed = plans.commit(db, &manager, &authority, &pay_ops).await?;
    let paid2_id = committed["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("missing payment id in {committed}"));
    let paid2 = ar.get_payment(db, &manager, 1, paid2_id).await?;
    assert_eq!(paid2.amount.amount(), dec("970.00"));
    assert_eq!(paid2.discount_total.amount(), dec("30.00"));
    assert_eq!(
        paid2.allocations[0].discount_account_id,
        Some(contra_rev.id)
    );

    // Finding 4: Printed invoice shows Paid = cash received (970.00), Adjustments = 30.00, Outstanding = 0.00.
    {
        let pdf = ar.print_document(db, &manager, 1, inv_3_7.id).await?;
        assert!(pdf.bytes.starts_with(b"%PDF-"));
        let mut child = std::process::Command::new("pdftotext")
            .args(["-", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .expect("pdftotext stdin")
                .write_all(&pdf.bytes)?;
        }
        let out = child.wait_with_output()?;
        assert!(out.status.success(), "pdftotext failed");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains(&format!("Paid: {CURRENCY} 970.00"))
                && text.contains(&format!("Adjustments: {CURRENCY} 30.00"))
                && text.contains(&format!("Outstanding: {CURRENCY} 0.00"))
                && !text.contains(&format!("Paid: {CURRENCY} 1,000.00")),
            "printed invoice overstated Paid or omitted rebate from Adjustments:\n{text}"
        );
    }

    // Settle inv1 with its own agreed term 2/10 and an explicit smaller discount (15.00 <= 20.00 cap).
    let paid_explicit = ar
        .record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-10",
                "amount": "985.00",
                "deposit_account_id": bank,
                "reference": "FPX-003",
                "allocations": [{"document_id": inv1.id, "amount": "1000.00", "cash_discount_term_id": term_2_10.id, "discount_amount": "15.00"}]
            }),
        )
        .await?;
    assert_eq!(paid_explicit.amount.amount(), dec("985.00"));
    assert_eq!(paid_explicit.discount_total.amount(), dec("15.00"));
    assert_eq!(
        paid_explicit.allocations[0].cash_discount_term_id,
        Some(term_2_10.id)
    );
    assert_eq!(
        paid_explicit.allocations[0].discount_account_id,
        Some(disc_exp.id)
    );

    // Cleared-term invoice refuses both automatic fallback to customer default AND explicit company term.
    let draft2 = ar
        .create_draft(
            db,
            &manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": customer.id,
                "issue_date": "2026-10-02",
                "clear_cash_discount_term": true,
                "lines": [{"description": "One-off support", "quantity": "1", "unit_price": "200.00"}]
            }),
        )
        .await?;
    assert_eq!(draft2.cash_discount_term_id, None);
    let inv2 = ar.issue_document(db, &manager, 1, draft2.id).await?;
    expect_field(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-10",
                "amount": "195.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv2.id, "amount": "200.00", "discount_amount": "5.00"}]
            }),
        )
        .await,
        "discount_amount",
        "needs an early-payment cash discount term",
    );
    expect_field(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-10",
                "amount": "196.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv2.id, "amount": "200.00", "apply_cash_discount": true}]
            }),
        )
        .await,
        "apply_cash_discount",
        "no early-payment cash discount term is configured for this invoice",
    );
    expect_field(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-10",
                "amount": "196.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv2.id, "amount": "200.00", "cash_discount_term_id": term_2_10.id, "discount_amount": "4.00"}]
            }),
        )
        .await,
        "cash_discount_term_id",
        "issued without an early-payment cash discount term",
    );
    // Settle cleared-term inv2 in full with zero discount so aging stays 0.00.
    let paid_inv2 = ar
        .record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-10",
                "amount": "200.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv2.id, "amount": "200.00"}]
            }),
        )
        .await?;
    assert_eq!(paid_inv2.discount_total.amount(), dec("0.00"));

    // Finding 2: Split payment rounding cap + reversal on a 0.51 invoice with 2/10 (single cap = 0.01).
    let draft_split = ar
        .create_draft(
            db,
            &manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": customer.id,
                "issue_date": "2026-10-01",
                "cash_discount_term_id": term_2_10.id,
                "lines": [{"description": "Micro fee", "quantity": "1", "unit_price": "0.51"}]
            }),
        )
        .await?;
    let inv_split = ar.issue_document(db, &manager, 1, draft_split.id).await?;
    let split_p1 = ar
        .record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-02",
                "amount": "0.24",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv_split.id, "amount": "0.25", "apply_cash_discount": true}]
            }),
        )
        .await?;
    assert_eq!(split_p1.discount_total.amount(), dec("0.01"));
    // Second split of 0.26 must NOT get another 0.01 (neither automatically nor explicitly).
    expect_field(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-03",
                "amount": "0.25",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv_split.id, "amount": "0.26", "apply_cash_discount": true}]
            }),
        )
        .await,
        "cash_discount_term_id",
        "produces a zero remaining early-payment discount",
    );
    expect_field(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-03",
                "amount": "0.25",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv_split.id, "amount": "0.26", "cash_discount_term_id": term_2_10.id, "discount_amount": "0.01"}]
            }),
        )
        .await,
        "discount_amount",
        "exceeds the maximum early-payment discount",
    );
    // Settling the second 0.26 with 0.00 discount brings total cash to 0.50 (identical to single receipt).
    let split_p2 = ar
        .record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-03",
                "amount": "0.26",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv_split.id, "amount": "0.26"}]
            }),
        )
        .await?;
    assert_eq!(split_p2.discount_total.amount(), dec("0.00"));
    // Reversing split_p1 restores the cumulative cap so re-settling 0.25 in window grants 0.01 again.
    ar.reverse_payment(
        db,
        &manager,
        1,
        split_p1.id,
        &json!({"reversal_date": "2026-10-04", "reason": "Re-enter split receipt"}),
    )
    .await?;
    let split_p3 = ar
        .record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-04",
                "amount": "0.24",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv_split.id, "amount": "0.25", "apply_cash_discount": true}]
            }),
        )
        .await?;
    assert_eq!(split_p3.discount_total.amount(), dec("0.01"));

    // A cash discount on a taxable invoice reverses that invoice's SST in
    // the payment posting, and reversing the receipt restores it.
    let tax_liab = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount {
                code: "2150".into(),
                name: "Service Tax Payable".into(),
                account_type: AccountType::Liability,
                parent_id: None,
                active: true,
                retained_earnings: false,
            },
        )
        .await?;
    let st6 = ar
        .create_tax_code(
            db,
            &manager,
            1,
            &json!({"code": "ST6", "name": "Service Tax 6%", "rate": "6", "account_id": tax_liab.id}),
        )
        .await?;
    let draft_tax = ar
        .create_draft(
            db,
            &manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": customer.id,
                "issue_date": "2026-10-01",
                "cash_discount_term_id": term_2_10.id,
                "lines": [{"description": "Taxable consulting", "quantity": "1", "unit_price": "100.00", "tax_code_id": st6.id}]
            }),
        )
        .await?;
    let inv_tax = ar.issue_document(db, &manager, 1, draft_tax.id).await?;
    assert_eq!(inv_tax.tax_total.amount(), dec("6.00"));
    assert_eq!(inv_tax.total.amount(), dec("106.00"));
    let paid_tax = ar
        .record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-05",
                "amount": "103.88",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv_tax.id, "amount": "106.00", "apply_cash_discount": true}]
            }),
        )
        .await?;
    assert_eq!(paid_tax.discount_total.amount(), dec("2.12"));
    let (tax_debit, discount_debit): (Decimal, Decimal) = {
        let c = db.get().await?;
        let row = c
            .query_one(
                "SELECT COALESCE(sum(debit) FILTER (WHERE account_id=$1),0),COALESCE(sum(debit) FILTER (WHERE account_id=$2),0) FROM finance_ledger_entry_lines WHERE entry_id=$3",
                &[&tax_liab.id, &paid_tax.allocations[0].discount_account_id, &paid_tax.ledger_entry_id],
            )
            .await?;
        (row.get(0), row.get(1))
    };
    assert_eq!((tax_debit, discount_debit), (dec("0.12"), dec("2.00")));
    let reversed_tax = ar
        .reverse_payment(
            db,
            &manager,
            1,
            paid_tax.id,
            &json!({"reversal_date": "2026-10-06", "reason": "Discount proved"}),
        )
        .await?;
    let directions: Vec<(String, Decimal)> = {
        let c = db.get().await?;
        c.query(
            "SELECT direction,tax_amount FROM finance_receivables_cash_discount_tax_lines WHERE payment_id=$1 ORDER BY id",
            &[&paid_tax.id],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
    };
    assert_eq!(
        directions,
        [
            ("reversal".to_owned(), dec("0.12")),
            ("restoration".to_owned(), dec("0.12"))
        ]
    );
    assert!(reversed_tax.reversal.is_some());
    ar.record_payment(
        db,
        &manager,
        1,
        &json!({
            "series_id": rct_series.id,
            "customer_id": customer.id,
            "payment_date": "2026-10-07",
            "amount": "106.00",
            "deposit_account_id": bank,
            "allocations": [{"document_id": inv_tax.id, "amount": "106.00"}]
        }),
    )
    .await?;

    // Finding 6: Bulk receipt batches term & allocation-history lookups (O(1) scan of cash_discount_terms for 8 invoices).
    let mut bulk_allocs = Vec::new();
    for i in 1..=8 {
        let d = ar
            .create_draft(
                db,
                &manager,
                1,
                &json!({
                    "kind": "invoice",
                    "series_id": inv_series.id,
                    "customer_id": customer.id,
                    "issue_date": "2026-10-01",
                    "cash_discount_term_id": term_2_10.id,
                    "lines": [{"description": format!("Bulk item {i}"), "quantity": "1", "unit_price": "100.00"}]
                }),
            )
            .await?;
        let issued = ar.issue_document(db, &manager, 1, d.id).await?;
        bulk_allocs.push(json!({
            "document_id": issued.id,
            "amount": "100.00",
            "apply_cash_discount": true
        }));
    }
    let bulk_ops = vec![PlannedOperation {
        key: "finance.receivables.payment.record".into(),
        input: json!({
            "company_id": 1,
            "series_id": rct_series.id,
            "customer_id": customer.id,
            "payment_date": "2026-10-06",
            "amount": "784.00",
            "deposit_account_id": bank,
            "reference": "BULK-CD-8",
            "allocations": bulk_allocs
        }),
    }];
    let term_scans_before: i64 = {
        let client = db.get().await?;
        client
            .batch_execute("SELECT pg_stat_force_next_flush(); SELECT pg_stat_clear_snapshot();")
            .await?;
        client
            .query_one(
                "SELECT COALESCE(seq_scan + idx_scan, 0) FROM pg_stat_user_tables WHERE relname='finance_receivables_cash_discount_terms'",
                &[],
            )
            .await?
            .get(0)
    };
    let bulk_preview = plans.preview(db, &authority, &bulk_ops).await?;
    assert_eq!(
        bulk_preview["valid"], true,
        "bulk discounted receipt preview failed: {bulk_preview}"
    );
    let term_scans_after: i64 = {
        let client = db.get().await?;
        client
            .batch_execute("SELECT pg_stat_force_next_flush(); SELECT pg_stat_clear_snapshot();")
            .await?;
        client
            .query_one(
                "SELECT COALESCE(seq_scan + idx_scan, 0) FROM pg_stat_user_tables WHERE relname='finance_receivables_cash_discount_terms'",
                &[],
            )
            .await?
            .get(0)
    };
    let scan_delta = term_scans_after - term_scans_before;
    assert!(
        scan_delta <= 2,
        "expected batched term lookup for 8-invoice bulk receipt (<= 2 scans), got {scan_delta}"
    );
    let bulk_committed = plans.commit(db, &manager, &authority, &bulk_ops).await?;
    let bulk_pay_id = bulk_committed["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .expect("bulk payment id");
    let bulk_pay = ar.get_payment(db, &manager, 1, bulk_pay_id).await?;
    assert_eq!(bulk_pay.amount.amount(), dec("784.00"));
    assert_eq!(bulk_pay.discount_total.amount(), dec("16.00"));
    assert_eq!(bulk_pay.allocations.len(), 8);

    // 7. Opening invoice settlement with early-payment cash discount (using customer default term 2/10).
    // 2026-10-04 is 9 days after 2026-09-25 -> within 2/10 window (cutoff 2026-10-05)!
    let paid_open = ar
        .record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-04",
                "amount": "490.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": open_doc_id, "amount": "500.00", "apply_cash_discount": true}]
            }),
        )
        .await?;
    assert_eq!(paid_open.discount_total.amount(), dec("10.00"));
    assert_eq!(
        ar.get_document(db, &manager, 1, open_doc_id)
            .await?
            .outstanding
            .unwrap()
            .amount(),
        dec("0.00")
    );
    let aging = ar
        .aged_receivables(
            db,
            &manager,
            1,
            date(2026, 10, 31),
            &AgingOptions::default(),
        )
        .await?;
    assert_eq!(aging.total, dec("0.00"));
    let tie3 = ar
        .tie_out_control_accounts(db, &manager, 1, date(2026, 10, 31), &aging.pins())
        .await?;
    assert!(
        tie3.tied_out,
        "opening invoice + cash discount must tie out"
    );

    let books = print_dates::Books {
        ar: &ar,
        admin: &admin,
        manager: &manager,
        customer: customer.id,
        invoices: inv_series.id,
        credit_notes: cn_series.id,
    };
    print_dates::prove(db, services, books).await?;

    // 8. Archived company refusals.
    db.get()
        .await?
        .batch_execute("UPDATE companies SET status='archived' WHERE tenant_id=1 AND id=1")
        .await?;
    assert!(matches!(
        ar.create_cash_discount_term(
            db,
            &manager,
            1,
            &json!({"code": "ARC", "name": "Archived", "discount_days": 5, "rate": "1"})
        )
        .await,
        Err(R::CompanyArchived)
    ));
    assert!(matches!(
        ar.update_cash_discount_term(db, &manager, 1, term_2_10.id, &json!({"active": false}))
            .await,
        Err(R::CompanyArchived)
    ));
    assert!(matches!(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-10-08",
                "amount": "1.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": inv1.id, "amount": "1.00"}]
            })
        )
        .await,
        Err(R::CompanyArchived)
    ));
    db.get()
        .await?
        .batch_execute("UPDATE companies SET status='active' WHERE tenant_id=1 AND id=1")
        .await?;

    // 9. PostgreSQL check constraints and append-only triggers.
    let raw = db.get_mut().await?;
    for sql in [
        format!(
            "UPDATE finance_receivables_cash_discount_terms SET rate=5 WHERE id={}",
            term_2_10.id
        ),
        format!(
            "UPDATE finance_receivables_cash_discount_terms SET discount_days=20 WHERE id={}",
            term_2_10.id
        ),
        format!(
            "UPDATE finance_receivables_cash_discount_terms SET code='X' WHERE id={}",
            term_2_10.id
        ),
        format!(
            "DELETE FROM finance_receivables_cash_discount_terms WHERE id={}",
            term_2_10.id
        ),
        format!(
            "UPDATE finance_receivables_allocations SET discount_amount=0 WHERE payment_id={}",
            paid1.id
        ),
        format!(
            "INSERT INTO finance_receivables_allocations(tenant_id,company_id,payment_id,document_id,amount,settled_amount,cash_received,discount_amount,discount_account_id) VALUES(1,1,{},{},100,100,90,5,{})",
            paid1.id, inv1.id, disc_exp.id
        ),
        format!(
            "INSERT INTO finance_receivables_allocations(tenant_id,company_id,payment_id,document_id,amount,settled_amount,cash_received,discount_amount,discount_account_id) VALUES(1,1,{},{},100,100,90,10,NULL)",
            paid1.id, inv1.id
        ),
        // Finding 5: otherwise valid discounted allocation with NULL cash_discount_term_id must fail even with SET CONSTRAINTS ALL IMMEDIATE.
        format!(
            "INSERT INTO finance_receivables_allocations(tenant_id,company_id,payment_id,document_id,amount,settled_amount,cash_received,discount_amount,cash_discount_term_id,discount_account_id) VALUES(1,1,{},{},100,100,98,2,NULL,{}); SET CONSTRAINTS ALL IMMEDIATE",
            paid1.id, inv1.id, disc_exp.id
        ),
    ] {
        let tx = raw.transaction().await?;
        let res = tx.batch_execute(&sql).await;
        tx.rollback().await?;
        assert!(res.is_err(), "PostgreSQL guard missing for: {sql}");
    }

    // 10. Evidence export & row-level audit coverage.
    assert!(Receivables::evidence_datasets().contains(&"cash_discount_term"));
    let term_ev = ar
        .evidence_page(db, &manager, 1, "cash_discount_term", None, None)
        .await?;
    assert_eq!(term_ev.rows.len(), 2);
    let alloc_ev = ar
        .evidence_page(db, &manager, 1, "allocation", None, None)
        .await?;
    assert!(alloc_ev.fields.contains(&"settled_amount"));
    assert!(alloc_ev.fields.contains(&"cash_received"));
    assert!(alloc_ev.fields.contains(&"discount_amount"));
    assert!(alloc_ev.fields.contains(&"cash_discount_term_id"));
    assert!(alloc_ev.fields.contains(&"discount_account_id"));
    assert!(alloc_ev.rows.len() >= 17);
    let missing_audits: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM finance_receivables_cash_discount_terms r WHERE r.tenant_id=1 AND r.company_id=1 AND NOT EXISTS (SELECT 1 FROM base_audit_mutations a WHERE a.tenant_id=r.tenant_id AND a.auditable_type='finance.receivables.cash_discount_term' AND a.auditable_id=r.id::text)",
            &[],
        )
        .await?
        .get(0);
    assert_eq!(missing_audits, 0, "unaudited cash_discount_term rows");

    // Verify agent read operations.
    let listed: Value = contracts
        .read(
            db,
            &manager,
            "finance.receivables.cash_discount.list",
            &json!({"company_id": 1}),
        )
        .await?;
    assert_eq!(
        listed["result"]["records"].as_array().map(Vec::len),
        Some(2)
    );
    let settlements_read: Value = contracts
        .read(
            db,
            &manager,
            "finance.receivables.cash_discount.settlements",
            &json!({"company_id": 1}),
        )
        .await?;
    assert!(
        settlements_read["result"]["records"]
            .as_array()
            .is_some_and(|rows| rows.len() >= 7),
        "expected all discounted settlements in feed"
    );

    println!("cash-discounts walkthrough passed: terms, auto/explicit/opening settlement, GL tie-out, reversal, events, refusals, SQL guards and evidence verified.");
    Ok(())
}
