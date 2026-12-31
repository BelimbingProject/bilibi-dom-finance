//! Month-end unrealized foreign-currency revaluation, through the facades and
//! the same agent contracts the page posts with.
use bilibi_agent_api::plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_authz::Reach;
use bilibi_finance_ledger::{
    AccountType, Entry, Ledger, MinorUnits, Money, NewAccount, NewBook, NewEntry, NewExchangeRate,
    NewExchangeRateType, NewFiscalYear, NewLine,
};
use bilibi_finance_payables::{
    DocumentLineInput, NewDocument, NewTaxCode, Payables, Settings, SettingsInput, TaxCodeDetails,
};
use bilibi_finance_receivables::Receivables;
use bilibi_finance_reconciliation::{NewBankAccount, Reconciliation};
use bilibi_finance_revaluation::{PostInput, Revaluation, RevaluationError};
use bilibi_finance_walkthrough_fixture::{
    payables::approve_then_post, sign_in, vendors, without_step_up, CHART, CURRENCY, MINOR_UNITS,
};
use bilibi_tenancy::{Authentication, ProofFuture};
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::sync::Arc;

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
                credential_binding: "fx-revaluation:1".into(),
            })
        })
    }
}

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reconciliation_roles!();

fn dec(text: &str) -> Decimal {
    Decimal::from_str_exact(text).expect("decimal")
}
fn myr(text: &str) -> Money {
    Money::parse(text, MinorUnits::new(MINOR_UNITS).expect("places")).expect("amount")
}

fn leads_with_first_year(refusals: &[bilibi_finance_ledger::FieldError]) -> bool {
    refusals.first().is_some_and(|field| {
        field.field == "valuation_date" && field.message == "is before the first fiscal year"
    }) && refusals.iter().all(|field| {
        field.message
            != "Open the next period before reversing on its first day, or post without a reversal."
    })
}

fn message(error: RevaluationError, field: &str) -> String {
    match error {
        RevaluationError::Invalid(fields) => fields
            .into_iter()
            .find(|item| item.field == field)
            .map(|item| item.message)
            .unwrap_or_else(|| panic!("no {field} refusal")),
        other => {
            let mut chain = String::new();
            let mut source = std::error::Error::source(&other);
            while let Some(item) = source {
                chain.push_str(&format!(" -> {item}"));
                source = std::error::Error::source(item);
            }
            panic!("unexpected refusal: {other:?}{chain}");
        }
    }
}

fn record(committed: &Value) -> &Value {
    let record = &committed["results"][0]["result"]["result"]["record"];
    assert!(record.get("id").is_some(), "posted record: {committed}");
    record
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
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4383".into());
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_database::seeds::run(db, &modules, app.services.catalog()?, &app.services).await?;
    let services = &app.services;
    without_step_up(services)?;
    bilibi_finance_walkthrough_fixture::install_platform(db).await?;
    bilibi_finance_walkthrough_fixture::install_staff(db).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(db).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let caps: Vec<&str> = bilibi_finance_ledger::CAPABILITIES
        .into_iter()
        .chain(bilibi_finance_receivables::CAPABILITIES)
        .chain(bilibi_finance_payables::CAPABILITIES)
        .chain(bilibi_finance_reconciliation::CAPABILITIES)
        .chain(bilibi_finance_revaluation::CAPABILITIES)
        .chain([
            bilibi_company::VIEW,
            bilibi_company::CREATE,
            bilibi_company::UPDATE,
            "admin.person.view",
            "admin.person.create",
            "admin.person.update",
        ])
        .collect();
    for user in [1, 4] {
        for cap in &caps {
            grants
                .set_direct(db, &admin, user, cap, Some(Direct::Allow(Reach::All)))
                .await?;
        }
    }

    let manager = sign_in(db, services, 1, 1).await?;
    let approver = sign_in(db, services, 1, 4).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let receivables = services.get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let payables = services.get::<Payables>(bilibi_finance_payables::SERVICE)?;
    let reconciliation = services.get::<Reconciliation>(bilibi_finance_reconciliation::SERVICE)?;
    let revaluation = services.get::<Revaluation>(bilibi_finance_revaluation::SERVICE)?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let authority = Authority(services.get::<Authentication>("base/tenancy.authentication")?);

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
        let mut account = NewAccount::new(code, name, kind);
        account.retained_earnings = retained;
        ledger.create_account(db, &manager, 1, &account).await?;
    }
    let bank_gl = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount::new("1010", "USD bank", AccountType::Asset),
        )
        .await?
        .id;
    let book_only = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount::new("1020", "USD book only", AccountType::Asset),
        )
        .await?
        .id;
    let gain = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount::new(
                "4810",
                "Unrealized foreign currency gain",
                AccountType::Income,
            ),
        )
        .await?
        .id;
    let loss = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount::new(
                "5810",
                "Unrealized foreign currency loss",
                AccountType::Expense,
            ),
        )
        .await?
        .id;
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
    let accounts = ledger.list_accounts(db, &manager, 1).await?;
    let acc = |code: &str| {
        accounts
            .iter()
            .find(|account| account.code == code)
            .expect(code)
            .id
    };
    let cash = acc("1000");
    let receivable = acc("1100");
    let payable = acc("2000");
    let tax = acc("2100");
    let equity = acc("3000");
    let sales = acc("4000");
    let expense = acc("5000");
    let charges = acc("6000");

    let refused = revaluation
        .save_settings(db, &manager, 1, cash, loss)
        .await
        .expect_err("an asset account is not a gain account");
    assert_eq!(
        message(refused, "gain_account_id"),
        "Choose an income account for unrealized gains."
    );
    let saved = plans
        .commit(
            db,
            &manager,
            &authority,
            &[PlannedOperation {
                key: "finance.revaluation.settings.save".into(),
                input: json!({"company_id": 1, "gain_account_id": gain, "loss_account_id": loss}),
            }],
        )
        .await?;
    assert_eq!(record(&saved)["gain_account_id"], gain);

    ledger
        .create_exchange_rate_type(db, &manager, 1, &NewExchangeRateType::new("spot", "Spot"))
        .await?;
    let empty = revaluation
        .post(
            db,
            &manager,
            1,
            &PostInput {
                valuation_date: date(2026, 2, 28),
                rate_type: "spot".into(),
                auto_reverse: false,
            },
        )
        .await
        .expect_err("nothing is open");
    assert_eq!(
        message(empty, "valuation_date"),
        "Nothing is open in a foreign currency on this date."
    );
    {
        let client = db.get().await?;
        assert!(revaluation
            .list_runs_on(&**client, &manager, 1)
            .await?
            .is_empty());
    }

    ledger
        .record_exchange_rate(
            db,
            &manager,
            1,
            &NewExchangeRate {
                rate_type: "spot".into(),
                from_currency: "USD".into(),
                to_currency: CURRENCY.into(),
                effective_date: date(2026, 3, 10),
                rate: dec("4.00"),
                source: Some("Reference rate".into()),
                note: None,
            },
        )
        .await?;
    receivables
        .configure(
            db,
            &manager,
            1,
            &json!({"receivable_account_id": receivable, "income_account_id": sales}),
        )
        .await?;
    let series = receivables
        .create_series(
            db,
            &manager,
            1,
            &json!({"code": "INV", "name": "Invoices", "kind": "invoice", "prefix": "INV-", "number_width": 4}),
        )
        .await?;
    let zero = receivables
        .create_tax_code(
            db,
            &manager,
            1,
            &json!({"code": "ZR", "name": "Zero rate", "rate": "0", "account_id": tax}),
        )
        .await?;
    let customer = receivables
        .create_customer(
            db,
            &manager,
            1,
            &json!({"record_kind": "company", "record_id": 2, "payment_terms_days": 30}),
        )
        .await?;
    let draft = receivables
        .create_draft(
            db,
            &manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": series.id,
                "customer_id": customer.id,
                "currency_code": "USD",
                "issue_date": "2026-03-10",
                "lines": [{"description": "Services", "quantity": "1", "unit_price": "1000.00", "tax_code_id": zero.id}]
            }),
        )
        .await?;
    assert_eq!(draft.functional_total.amount(), dec("4000.00"));
    receivables
        .issue_document(db, &manager, 1, draft.id)
        .await?;

    payables
        .put_settings(
            db,
            &manager,
            1,
            &SettingsInput {
                settings: Settings {
                    payable_account_id: payable,
                    quantity_tolerance: None,
                    price_tolerance: None,
                    realized_fx_gain_account_id: None,
                    realized_fx_loss_account_id: None,
                    supplier_advance_account_id: None,
                },
                reason: Some("Open the payable control".into()),
            },
        )
        .await?;
    let input_tax = payables
        .create_tax_code(
            db,
            &manager,
            1,
            &NewTaxCode {
                code: "ZR".into(),
                details: TaxCodeDetails {
                    name: "Zero rate".into(),
                    rate: "0".into(),
                    account_id: tax,
                    active: true,
                    reason: None,
                },
            },
        )
        .await?;
    let vendor =
        vendors::vendor(db, services, &manager, 1, "fx-supplier", "Foreign supplier").await?;
    let bill = payables
        .create_bill(
            db,
            &manager,
            1,
            &NewDocument {
                vendor_id: Some(vendor),
                party_document_number: Some("USD-200".into()),
                document_date: date(2026, 3, 10),
                due_date: Some(date(2026, 4, 10)),
                currency_code: Some("USD".into()),
                exchange_rate: Some(dec("4.00")),
                description: Some("Foreign supplies".into()),
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Supplies".into(),
                    account_id: expense,
                    amount: myr("200.00"),
                    tax_code_id: Some(input_tax.id),
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,
                    dimensions: Vec::new(),
                }],
                tax_lines: None,
            },
        )
        .await?;
    let bill = approve_then_post(db, &payables, &approver, &manager, 1, bill.id).await?;
    assert_eq!(bill.functional_total.amount(), dec("800.00"));

    reconciliation
        .create_bank_account(
            db,
            &manager,
            1,
            &NewBankAccount {
                name: "USD bank".into(),
                ledger_account_id: bank_gl,
                currency_code: Some("USD".into()),
                import_mapping: json!({"date": "Date", "description": "Details", "reference": "Ref", "amount": "Amount", "balance": "Balance"}),
                charges_account_id: None,
                interest_account_id: None,
                match_window_days: None,
                active: Some(true),
                reason: Some("Open the USD bank".into()),
            },
        )
        .await?;
    ledger
        .post_entry(
            db,
            &manager,
            1,
            &NewEntry {
                entry_date: date(2026, 3, 10),
                description: "USD bank opening balance".into(),
                reference: None,
                lines: vec![
                    NewLine::foreign_debit(
                        bank_gl,
                        "USD",
                        dec("4.00"),
                        dec("100.00"),
                        myr("400.00"),
                    ),
                    NewLine::credit(equity, myr("400.00")),
                ],
            },
            &Default::default(),
        )
        .await?;
    ledger
        .post_entry(
            db,
            &manager,
            1,
            &NewEntry {
                entry_date: date(2026, 3, 12),
                description: "Book-currency charge on the USD bank".into(),
                reference: None,
                lines: vec![
                    NewLine::credit(bank_gl, myr("10.00")),
                    NewLine::debit(charges, myr("10.00")),
                ],
            },
            &Default::default(),
        )
        .await?;
    reconciliation
        .create_bank_account(
            db,
            &manager,
            1,
            &NewBankAccount {
                name: "USD book only".into(),
                ledger_account_id: book_only,
                currency_code: Some("USD".into()),
                import_mapping: json!({"date": "Date", "description": "Details", "reference": "Ref", "amount": "Amount", "balance": "Balance"}),
                charges_account_id: None,
                interest_account_id: None,
                match_window_days: None,
                active: Some(true),
                reason: Some("A foreign bank with only a book-currency balance".into()),
            },
        )
        .await?;
    ledger
        .post_entry(
            db,
            &manager,
            1,
            &NewEntry {
                entry_date: date(2026, 3, 12),
                description: "Book-currency balance on an empty foreign bank".into(),
                reference: None,
                lines: vec![
                    NewLine::credit(book_only, myr("10.00")),
                    NewLine::debit(charges, myr("10.00")),
                ],
            },
            &Default::default(),
        )
        .await?;

    ledger
        .create_exchange_rate_type(
            db,
            &manager,
            1,
            &NewExchangeRateType::new("closing", "Closing"),
        )
        .await?;
    let input = PostInput {
        valuation_date: date(2026, 3, 31),
        rate_type: "closing".into(),
        auto_reverse: true,
    };
    let missing = revaluation.preview(db, &manager, 1, &input).await?;
    assert!(!missing.postable);
    assert_eq!(missing.missing_rates, vec!["USD".to_string()]);
    let blocked = revaluation
        .post(db, &manager, 1, &input)
        .await
        .expect_err("missing rate");
    assert_eq!(
        message(blocked, "rate_type"),
        "Record a rate for USD on or before this date."
    );
    {
        let client = db.get().await?;
        assert!(revaluation
            .list_runs_on(&**client, &manager, 1)
            .await?
            .is_empty());
    }

    ledger
        .record_exchange_rate(
            db,
            &manager,
            1,
            &NewExchangeRate {
                rate_type: "closing".into(),
                from_currency: "USD".into(),
                to_currency: CURRENCY.into(),
                effective_date: date(2026, 3, 15),
                rate: dec("4.20"),
                source: Some("Mid-month rate".into()),
                note: None,
            },
        )
        .await?;
    let mid = PostInput {
        valuation_date: date(2026, 3, 15),
        rate_type: "closing".into(),
        auto_reverse: true,
    };
    let mid_preview = revaluation.preview(db, &manager, 1, &mid).await?;
    assert!(mid_preview.postable, "15 Mar: {:?}", mid_preview.refusals);
    assert_eq!(mid_preview.reversal_date.as_deref(), Some("2026-04-01"));
    assert_eq!(mid_preview.functional_gain.amount(), dec("220.00"));
    assert_eq!(mid_preview.functional_loss.amount(), dec("40.00"));
    assert_eq!(mid_preview.lines.len(), 3);
    let mid_bank = mid_preview
        .lines
        .iter()
        .find(|line| line.account_id == bank_gl)
        .expect("USD bank");
    assert_eq!(mid_bank.foreign_amount, dec("100.00"));
    assert_eq!(mid_bank.carrying_amount, myr("400.00"));
    assert_eq!(mid_bank.already_booked, myr("0.00"));
    assert_eq!(mid_bank.gain_loss, myr("20.00"));
    assert!(mid_preview
        .lines
        .iter()
        .all(|line| line.account_id != book_only));
    let mid_run = revaluation.post(db, &manager, 1, &mid).await?;
    assert_eq!(mid_run.reversal_date.as_deref(), Some("2026-04-01"));
    let mid_reversal = ledger
        .get_entry(
            db,
            &manager,
            1,
            mid_run.reversal_entry_id.expect("15 Mar reversal"),
        )
        .await?;
    assert_eq!(mid_reversal.entry_date, date(2026, 4, 1));
    assert_eq!(side(&mid_reversal, gain, true), dec("220.00"));
    assert_eq!(side(&mid_reversal, bank_gl, false), dec("20.00"));
    assert_eq!(side(&mid_reversal, book_only, true), dec("0"));
    assert_eq!(side(&mid_reversal, book_only, false), dec("0"));
    let inside = revaluation
        .post(
            db,
            &manager,
            1,
            &PostInput {
                valuation_date: date(2026, 3, 20),
                rate_type: "closing".into(),
                auto_reverse: false,
            },
        )
        .await
        .expect_err("a non-reversing date inside an open reversal");
    assert_eq!(
        message(inside, "valuation_date"),
        "An earlier revaluation is still open on this date. Reverse this one as well, or wait until that earlier run has reversed."
    );

    ledger
        .record_exchange_rate(
            db,
            &manager,
            1,
            &NewExchangeRate {
                rate_type: "closing".into(),
                from_currency: "USD".into(),
                to_currency: CURRENCY.into(),
                effective_date: date(2026, 3, 31),
                rate: dec("4.50"),
                source: Some("Closing rate".into()),
                note: None,
            },
        )
        .await?;
    let preview = revaluation.preview(db, &manager, 1, &input).await?;
    assert!(preview.postable, "refusals: {:?}", preview.refusals);
    assert_eq!(preview.reversal_date.as_deref(), Some("2026-04-01"));
    assert_eq!(preview.functional_gain.amount(), dec("330.00"));
    assert_eq!(preview.functional_loss.amount(), dec("60.00"));
    assert_eq!(preview.lines.len(), 3);
    let usd = preview
        .lines
        .iter()
        .find(|line| line.account_id == bank_gl)
        .expect("USD bank");
    assert_eq!(usd.foreign_amount, dec("100.00"));
    assert_eq!(usd.carrying_amount, myr("400.00"));
    assert_eq!(usd.already_booked, myr("20.00"));
    assert_eq!(usd.gain_loss, myr("30.00"));
    assert!(preview
        .lines
        .iter()
        .all(|line| line.account_id != book_only));

    let posted = plans
        .commit(
            db,
            &manager,
            &authority,
            &[PlannedOperation {
                key: "finance.revaluation.run.post".into(),
                input: json!({
                    "company_id": 1,
                    "valuation_date": "2026-03-31",
                    "rate_type": "closing",
                    "auto_reverse": true
                }),
            }],
        )
        .await?;
    let run_id = record(&posted)["id"].as_i64().expect("run id");
    let run = {
        let client = db.get().await?;
        revaluation
            .get_run_on(&**client, &manager, 1, run_id)
            .await?
    };
    assert_eq!(run.reversal_date.as_deref(), Some("2026-04-01"));
    let entry = ledger.get_entry(db, &manager, 1, run.entry_id).await?;
    assert_eq!(
        entry.description,
        "Unrealized foreign currency revaluation 31 Mar 2026"
    );
    assert_balanced(&entry, dec("390.00"));
    assert_eq!(side(&entry, gain, false), dec("330.00"));
    assert_eq!(side(&entry, loss, true), dec("60.00"));
    assert_eq!(side(&entry, receivable, true), dec("300.00"));
    assert_eq!(side(&entry, payable, false), dec("60.00"));
    assert_eq!(side(&entry, bank_gl, true), dec("30.00"));
    assert_eq!(side(&entry, book_only, true), dec("0"));
    assert_eq!(side(&entry, book_only, false), dec("0"));
    let reversal = ledger
        .get_entry(db, &manager, 1, run.reversal_entry_id.expect("reversal"))
        .await?;
    assert_eq!(reversal.entry_date, date(2026, 4, 1));
    assert_eq!(
        reversal.description,
        "Reverse unrealized foreign currency revaluation 31 Mar 2026"
    );
    assert_eq!(side(&reversal, gain, true), dec("330.00"));

    let again = revaluation
        .preview(
            db,
            &manager,
            1,
            &PostInput {
                valuation_date: date(2026, 4, 1),
                rate_type: "closing".into(),
                auto_reverse: false,
            },
        )
        .await?;
    assert!(again.postable, "1 Apr: {:?}", again.refusals);
    assert_eq!(again.functional_gain.amount(), dec("550.00"));
    assert_eq!(again.functional_loss.amount(), dec("100.00"));
    let april_bank = again
        .lines
        .iter()
        .find(|line| line.account_id == bank_gl)
        .expect("USD bank");
    assert_eq!(april_bank.carrying_amount, myr("400.00"));
    assert_eq!(april_bank.already_booked, myr("0.00"));
    assert_eq!(april_bank.gain_loss, myr("50.00"));
    assert!(again.lines.iter().all(|line| line.account_id != book_only));
    let stacked = revaluation
        .post(
            db,
            &manager,
            1,
            &PostInput {
                valuation_date: date(2026, 3, 20),
                rate_type: "closing".into(),
                auto_reverse: false,
            },
        )
        .await
        .expect_err("a non-reversing earlier date stacks on the later run");
    assert_eq!(
        message(stacked, "valuation_date"),
        "A revaluation is already posted after this date. Post this date only when it reverses on or before that later date."
    );

    let evidence = revaluation
        .evidence_page(db, &manager, 1, "run", Some(50), None)
        .await?;
    assert!(evidence
        .rows
        .iter()
        .any(|row| row.first().and_then(Value::as_i64) == Some(run_id)));
    let lines = revaluation
        .evidence_page(db, &manager, 1, "run_line", Some(50), None)
        .await?;
    assert_eq!(lines.rows.len(), 6);

    let years = ledger.list_fiscal_years(db, &manager, 1).await?;
    let january = years
        .iter()
        .flat_map(|year| year.periods.iter())
        .find(|period| period.start_date == date(2026, 1, 1))
        .expect("January");
    ledger
        .close_period(db, &manager, 1, january.id, None)
        .await?;
    let early = revaluation
        .preview(
            db,
            &manager,
            1,
            &PostInput {
                valuation_date: date(2025, 12, 31),
                rate_type: "closing".into(),
                auto_reverse: true,
            },
        )
        .await?;
    assert!(
        leads_with_first_year(&early.refusals),
        "before the first year while controlled: {:?}",
        early.refusals
    );
    ledger
        .set_controlled_bookkeeping(
            db,
            &manager,
            1,
            false,
            Some("Prove a closed period still refuses a revaluation."),
        )
        .await?;
    let closed = revaluation
        .preview(
            db,
            &manager,
            1,
            &PostInput {
                valuation_date: date(2026, 1, 31),
                rate_type: "closing".into(),
                auto_reverse: false,
            },
        )
        .await?;
    assert!(
        closed.refusals.iter().any(|field| {
            field.field == "valuation_date" && field.message.contains("closed period")
        }),
        "closed while uncontrolled: {:?}",
        closed.refusals
    );
    let uncovered = revaluation
        .preview(
            db,
            &manager,
            1,
            &PostInput {
                valuation_date: date(2027, 6, 15),
                rate_type: "closing".into(),
                auto_reverse: false,
            },
        )
        .await?;
    assert!(
        uncovered.refusals.iter().all(|field| {
            !field.message.contains("closed period")
                && !field.message.contains("fiscal period")
                && field.message != "is before the first fiscal year"
        }),
        "no period while uncontrolled: {:?}",
        uncovered.refusals
    );
    let early_off = revaluation
        .preview(
            db,
            &manager,
            1,
            &PostInput {
                valuation_date: date(2025, 12, 31),
                rate_type: "closing".into(),
                auto_reverse: true,
            },
        )
        .await?;
    assert!(
        leads_with_first_year(&early_off.refusals),
        "before the first year while uncontrolled: {:?}",
        early_off.refusals
    );
    let after_last = revaluation
        .preview(
            db,
            &manager,
            1,
            &PostInput {
                valuation_date: date(2026, 12, 31),
                rate_type: "closing".into(),
                auto_reverse: true,
            },
        )
        .await?;
    assert_eq!(after_last.reversal_date.as_deref(), Some("2027-01-01"));
    assert!(
        after_last.refusals.iter().all(|field| {
            field.field != "auto_reverse" && field.message != "is before the first fiscal year"
        }),
        "reversal after the last period: {:?}",
        after_last.refusals
    );
    let mut permanent = PostInput {
        valuation_date: date(2026, 4, 1),
        rate_type: "closing".into(),
        auto_reverse: false,
    };
    revaluation.post(db, &manager, 1, &permanent).await?;
    let note = payables
        .create_debit_note(
            db,
            &manager,
            1,
            bill.id,
            &NewDocument {
                vendor_id: None,
                party_document_number: Some("USD-DN-FULL".into()),
                document_date: date(2026, 4, 2),
                due_date: None,
                currency_code: None,
                exchange_rate: None,
                description: None,
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Returned supplies".into(),
                    account_id: expense,
                    amount: myr("200.00"),
                    tax_code_id: Some(input_tax.id),
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,
                    dimensions: Vec::new(),
                }],
                tax_lines: None,
            },
        )
        .await?;
    approve_then_post(db, &payables, &approver, &manager, 1, note.id).await?;
    permanent.valuation_date = date(2026, 4, 30);
    let next = revaluation.preview(db, &manager, 1, &permanent).await?;
    assert_eq!(next.lines.len(), 1);
    assert_eq!(next.lines[0].account_id, payable);
    assert_eq!(next.lines[0].already_booked, myr("-100.00"));
    assert_eq!(next.lines[0].gain_loss, myr("100.00"));
    assert_eq!(next.lines[0].source_id, bill.id);
    assert_eq!(next.lines[0].closing_rate, dec("4.50"));
    let offset = revaluation.post(db, &manager, 1, &permanent).await?;
    let entry = ledger.get_entry(db, &manager, 1, offset.entry_id).await?;
    assert_balanced(&entry, dec("100.00"));
    assert_eq!(side(&entry, payable, true), dec("100.00"));
    assert_eq!(side(&entry, gain, false), dec("100.00"));
    permanent.valuation_date = date(2026, 5, 1);
    assert!(revaluation
        .preview(db, &manager, 1, &permanent)
        .await?
        .lines
        .is_empty());
    println!("fx revaluation posted run {run_id}");
    Ok(())
}

fn assert_balanced(entry: &Entry, total: Decimal) {
    let debit: Decimal = entry.lines.iter().map(|line| line.debit.amount()).sum();
    let credit: Decimal = entry.lines.iter().map(|line| line.credit.amount()).sum();
    assert_eq!(debit, credit);
    assert_eq!(debit, total);
}

fn side(entry: &Entry, account: i64, debit: bool) -> Decimal {
    entry
        .lines
        .iter()
        .filter(|line| line.account_id == account)
        .map(|line| {
            if debit {
                line.debit.amount()
            } else {
                line.credit.amount()
            }
        })
        .sum()
}
