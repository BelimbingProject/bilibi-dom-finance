//! End-to-end multi-currency proof for Finance Receivables.
use bilibi_agent_api::page::PageContracts;
use bilibi_agent_api::plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_authz::Reach;
use bilibi_database::Error;
use bilibi_finance_ledger::{
    AccountChange, AccountType, Ledger, NewAccount, NewBook, NewExchangeRate, NewExchangeRateType,
    NewFiscalYear, OpeningBalances,
};
use bilibi_finance_receivables::{BalancePins, Receivables};
use bilibi_finance_walkthrough_fixture::{sign_in, without_step_up, CHART, CURRENCY, MINOR_UNITS};
use bilibi_tenancy::{Authentication, ProofFuture};
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::json;
use std::sync::Arc;

#[path = "../multi_currency_receivables_regressions.rs"]
mod regressions;
#[path = "../multi_currency_receivables_ui.rs"]
mod ui;
use ui::expect_field;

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
                credential_binding: "multi-currency-receivables:1".into(),
            })
        })
    }
}

struct CheckerAuthority(Arc<Authentication>);
impl PlanAuthority for CheckerAuthority {
    fn verify<'a>(
        &'a self,
        tx: &'a tokio_postgres::Transaction<'_>,
    ) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self
                    .0
                    .authenticate_session(tx, 1, 4, None, Some(1), String::new())
                    .await?,
                credential_binding: "multi-currency-receivables:4".into(),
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

fn dec(s: &str) -> Decimal {
    Decimal::from_str_exact(s).expect("valid decimal")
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
    for user in [1, 4] {
        for cap in bilibi_finance_receivables::CAPABILITIES
            .into_iter()
            .chain(bilibi_finance_ledger::CAPABILITIES)
            .chain([
                bilibi_company::VIEW,
                bilibi_company::CREATE,
                bilibi_company::UPDATE,
                "admin.person.view",
                "admin.person.create",
                "admin.person.update",
                "admin.address.view",
            ])
        {
            grants
                .set_direct(db, &admin, user, cap, Some(Direct::Allow(Reach::All)))
                .await?;
        }
    }
    for cap in [
        bilibi_finance_receivables::VIEW,
        bilibi_finance_receivables::POST_PAYMENTS,
        bilibi_finance_ledger::POST_ENTRIES,
    ] {
        grants
            .set_direct(db, &admin, 2, cap, Some(Direct::Allow(Reach::All)))
            .await?;
    }
    grants
        .set_direct(
            db,
            &admin,
            2,
            bilibi_finance_ledger::VIEW,
            Some(Direct::Deny),
        )
        .await?;

    let manager = sign_in(db, services, 1, 1).await?;
    let checker = sign_in(db, services, 1, 4).await?;
    let no_ledger_view = sign_in(db, services, 1, 2).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let ar = services.get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let auth_svc = services.get::<Authentication>("base/tenancy.authentication")?;
    let authority = Authority(auth_svc.clone());
    let checker_auth = CheckerAuthority(auth_svc);

    // 1. Open MYR book, chart of accounts (with FX gain, FX loss & cash discount accounts), and fiscal year.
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
    let mut extra_ids = Vec::new();
    for (code, name, kind) in [
        ("4800", "Realized FX Gain", AccountType::Income),
        ("5800", "Realized FX Loss", AccountType::Expense),
        ("4900", "Cash Discounts Allowed", AccountType::Income),
        ("5899", "Retired FX Account", AccountType::Expense),
    ] {
        extra_ids.push(
            ledger
                .create_account(db, &manager, 1, &NewAccount::new(code, name, kind))
                .await?
                .id,
        );
    }
    let [fx_gain_id, fx_loss_id, disc_acct_id, inactive_exp_id] =
        extra_ids.try_into().expect("four extra accounts");
    ledger
        .update_account(
            db,
            &manager,
            1,
            inactive_exp_id,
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
    let liability = acc("2000");
    let tax_payable = acc("2100");
    let revenue = acc("4000");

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

    ledger
        .create_exchange_rate_type(
            db,
            &manager,
            1,
            &NewExchangeRateType::new("spot", "Spot").described("Daily transaction rate"),
        )
        .await?;
    for (from, eff, rate) in [
        ("USD", date(2026, 10, 3), "4.4000"),
        ("USD", date(2026, 10, 5), "4.4200"),
        ("USD", date(2026, 10, 12), "4.5000"),
        ("USD", date(2026, 10, 20), "4.3500"),
        ("JPY", date(2026, 10, 1), "0.0300"),
        ("JPY", date(2026, 10, 5), "0.0295"),
        ("EUR", date(2026, 10, 5), "4.7500"),
    ] {
        ledger
            .record_exchange_rate(
                db,
                &manager,
                1,
                &NewExchangeRate {
                    rate_type: "spot".into(),
                    from_currency: from.into(),
                    to_currency: "MYR".into(),
                    effective_date: eff,
                    rate: dec(rate),
                    source: Some("Reference rate".into()),
                    note: None,
                },
            )
            .await?;
    }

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
                source_reference: "OPEN-MC-AR-2026".into(),
                csv: "source_id,account_code,debit,credit\nreceivables,1100,6520.00,\ncapital,3000,,6520.00\n"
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

    let setup0 = ar
        .configure(
            db,
            &manager,
            1,
            &json!({
                "receivable_account_id": control,
                "income_account_id": revenue,
                "cash_discount_account_id": disc_acct_id,
                "invoice_layout": {"address": "12 Market Way, Kuala Lumpur"}
            }),
        )
        .await?;
    assert_eq!(setup0.realized_fx_gain_account_id, None);
    assert_eq!(setup0.realized_fx_loss_account_id, None);

    expect_field(
        ar.configure(
            db,
            &manager,
            1,
            &json!({"realized_fx_gain_account_id": liability}),
        )
        .await,
        "realized_fx_gain_account_id",
        "income or expense",
    );
    expect_field(
        ar.configure(
            db,
            &manager,
            1,
            &json!({"realized_fx_loss_account_id": inactive_exp_id}),
        )
        .await,
        "realized_fx_loss_account_id",
        "inactive",
    );

    let mut series_ids = Vec::new();
    for (code, name, kind, prefix) in [
        ("INV", "Invoices", "invoice", "INV-"),
        ("OPN", "Opening AR", "invoice", "OPN-"),
        ("CN", "Credit notes", "credit_note", "CN-"),
        ("RCT", "Receipts", "payment", "RCT-"),
    ] {
        series_ids.push(
            ar.create_series(
                db,
                &manager,
                1,
                &json!({"code": code, "name": name, "kind": kind, "prefix": prefix, "number_width": 4}),
            )
            .await?
            .id,
        );
    }
    let [inv_series_id, open_series_id, cn_series_id, rct_series_id] =
        series_ids.try_into().expect("four series");
    let tax6 = ar
        .create_tax_code(
            db,
            &manager,
            1,
            &json!({"code": "SST6", "name": "Service Tax 6%", "rate": "6", "account_id": tax_payable}),
        )
        .await?;
    let term_2_10 = ar
        .create_cash_discount_term(
            db,
            &manager,
            1,
            &json!({"code": "2P10", "name": "2% 10 Days", "discount_days": 10, "rate": "2"}),
        )
        .await?;

    let cust_us = ar
        .create_customer(
            db,
            &manager,
            1,
            &json!({"record_kind": "company", "record_id": 2, "payment_terms_days": 30, "cash_discount_term_id": term_2_10.id}),
        )
        .await?;
    let jp_ops = [PlannedOperation {
        key: "finance.receivables.customer.create".into(),
        input: json!({
            "company_id": 1,
            "payment_terms_days": 14,
            "new_person": {
                "name": "Kenji Sato",
                "kind": "human",
                "email": "billing@sato-trading.example",
                "phone": ""
            }
        }),
    }];
    let p_jp = plans.preview(db, &authority, &jp_ops).await?;
    assert_eq!(p_jp["valid"], true, "jp customer preview: {p_jp}");
    let c_jp_exec = plans.commit(db, &manager, &authority, &jp_ops).await?;
    let cust_jp_id = c_jp_exec["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .expect("jp customer id");
    let cust_jp = ar.get_customer(db, &manager, 1, cust_jp_id).await?;

    println!("== 2. Staged foreign-currency opening AR import & tie-out");
    let open_ctx = contracts
        .read(
            db,
            &manager,
            "finance.receivables.opening.context",
            &json!({"company_id": 1}),
        )
        .await?;
    assert_eq!(
        open_ctx["result"]["fx_header"].as_array().map(Vec::len),
        Some(16)
    );
    let classifications = json!([
        {"account_id": control, "classification": "receivables_control"}
    ]);
    let fx_hdr = "source_id,customer_code,document_reference,document_date,due_date,original_total,outstanding,control_account_code,party_kind,item_kind,source_kind,source_system,currency_code,source_tax_facts,exchange_rate,functional_outstanding";
    let within_minor_unit_csv = format!(
        "{fx_hdr}\nTOL-USD-1,{},TOL-USD-1,2026-09-10,2026-10-10,1000.00,1000.00,1100,company,invoice,invoice,legacy-erp,USD,not_applicable,4.4000,4400.01\nTOL-JPY-1,{},TOL-JPY-1,2026-09-12,2026-10-12,100000,100000,1100,person,invoice,invoice,legacy-erp,JPY,not_applicable,0.0300,2999.99\nTOL-CR-1,{},TOL-CR-1,2026-09-18,,200.00,200.00,1100,company,customer_credit,credit_note,legacy-erp,USD,not_applicable,4.4000,880.00\n",
        cust_us.code, cust_jp.code, cust_us.code
    );
    let tolerance_preview = plans
        .preview(
            db,
            &checker_auth,
            &[PlannedOperation {
                key: "finance.receivables.opening.import".into(),
                input: json!({
                    "company_id": 1,
                    "source_reference": "FX-OPEN-MINOR-UNIT-TOLERANCE",
                    "currency_code": "MYR",
                    "series_id": open_series_id,
                    "opening_account_classifications": classifications,
                    "csv": within_minor_unit_csv
                }),
            }],
        )
        .await?;
    assert_eq!(
        tolerance_preview["results"][0]["valid"], true,
        "one-minor-unit opening differences were refused: {tolerance_preview}"
    );
    let opening_input = |source_reference: &str, row: String| {
        json!({
            "source_reference": source_reference,
            "currency_code": "MYR",
            "series_id": open_series_id,
            "opening_account_classifications": classifications,
            "csv": format!("{fx_hdr}\n{row}\n")
        })
    };
    expect_field(
        ar.import_opening_invoices(
            db,
            &manager,
            1,
            &opening_input(
                "FX-OPEN-MISSING-RATE",
                format!(
                    "MISSING-RATE,{},MISSING-RATE,2026-09-10,2026-10-10,50.00,50.00,1100,company,invoice,invoice,legacy-erp,USD,not_applicable,,220.00",
                    cust_us.code
                ),
            ),
        )
        .await,
        "csv",
        "exchange_rate is required",
    );
    expect_field(
        ar.import_opening_invoices(
            db,
            &manager,
            1,
            &opening_input(
                "FX-OPEN-MISSING-FUNCTIONAL",
                format!(
                    "MISSING-FUNCTIONAL,{},MISSING-FUNCTIONAL,2026-09-10,2026-10-10,50.00,50.00,1100,company,invoice,invoice,legacy-erp,USD,not_applicable,4.4000,",
                    cust_us.code
                ),
            ),
        )
        .await,
        "csv",
        "functional_outstanding is required",
    );
    expect_field(
        ar.import_opening_invoices(
            db,
            &manager,
            1,
            &opening_input(
                "FX-OPEN-BEYOND-TOLERANCE",
                format!(
                    "BEYOND-TOLERANCE,{},BEYOND-TOLERANCE,2026-09-10,2026-10-10,50.00,50.00,1100,company,invoice,invoice,legacy-erp,USD,not_applicable,4.4000,220.02",
                    cust_us.code
                ),
            ),
        )
        .await,
        "csv",
        "within one book minor unit",
    );

    let csv_part1 = format!(
        "{fx_hdr}\nOPEN-USD-1,{},LEG-USD-01,2026-09-10,2026-10-10,1200.00,1000.00,1100,company,invoice,invoice,legacy-erp,USD,not_applicable,4.4000,4400.00\nOPEN-JPY-1,{},LEG-JPY-01,2026-09-12,2026-10-12,100000,100000,1100,person,invoice,invoice,legacy-erp,JPY,not_applicable,0.0300,3000.00\n",
        cust_us.code, cust_jp.code
    );
    let csv_part2 = format!(
        "{fx_hdr}\nOPEN-CR-USD-1,{},LEG-CR-01,2026-09-18,,200.00,200.00,1100,company,customer_credit,credit_note,legacy-erp,USD,not_applicable,4.4000,880.00\n",
        cust_us.code
    );
    for (part, csv) in [(1_i64, csv_part1), (2_i64, csv_part2)] {
        let st_ops = [PlannedOperation {
            key: "finance.receivables.opening.stage".into(),
            input: json!({
                "company_id": 1,
                "source_reference": "FX-OPEN-2026",
                "currency_code": "MYR",
                "series_id": open_series_id,
                "part": part,
                "part_count": 2,
                "opening_account_classifications": classifications,
                "csv": csv
            }),
        }];
        let st_prev = plans.preview(db, &authority, &st_ops).await?;
        assert_eq!(
            st_prev["results"][0]["valid"], true,
            "stage {part}: {st_prev}"
        );
        plans.commit(db, &manager, &authority, &st_ops).await?;
    }
    let rec_ops = [PlannedOperation {
        key: "finance.receivables.opening.import".into(),
        input: json!({
            "company_id": 1,
            "source_reference": "FX-OPEN-2026",
            "currency_code": "MYR",
            "series_id": open_series_id,
            "staged": true,
            "opening_account_classifications": classifications,
            "csv": ""
        }),
    }];
    let rec_prev = plans.preview(db, &checker_auth, &rec_ops).await?;
    assert_eq!(
        rec_prev["results"][0]["valid"], true,
        "reconcile: {rec_prev}"
    );
    plans.commit(db, &checker, &checker_auth, &rec_ops).await?;

    let tie0 = ar
        .tie_out_control_accounts(db, &manager, 1, date(2026, 10, 1), &BalancePins::default())
        .await?;
    assert!(tie0.tied_out, "opening FX tie-out failed: {tie0:?}");
    assert_eq!(tie0.total_difference, Decimal::ZERO);

    let open_docs = ar
        .list_documents(db, &manager, 1, &Default::default())
        .await?;
    let open_usd_inv = open_docs
        .iter()
        .find(|d| d.currency_code == "USD" && d.kind == "invoice")
        .expect("open USD invoice");
    let open_usd_cr = open_docs
        .iter()
        .find(|d| d.currency_code == "USD" && d.kind == "opening_credit")
        .expect("open USD credit");

    expect_field(
        ar.record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series_id,
                "customer_id": cust_us.id,
                "currency_code": "USD",
                "exchange_rate": "4.5000",
                "payment_date": "2026-10-12",
                "amount": "1000.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": open_usd_inv.id, "amount": "1000.00"}]
            }),
        )
        .await,
        "realized_fx_gain_account_id",
        "realized FX gain account",
    );

    let setup = ar
        .configure(
            db,
            &manager,
            1,
            &json!({
                "realized_fx_gain_account_id": fx_gain_id,
                "realized_fx_loss_account_id": fx_loss_id
            }),
        )
        .await?;
    assert_eq!(setup.realized_fx_gain_account_id, Some(fx_gain_id));
    assert_eq!(setup.realized_fx_loss_account_id, Some(fx_loss_id));
    let changes = ar
        .list_setup_changes(db, &manager, 1, &Default::default())
        .await?;
    assert!(changes
        .iter()
        .any(|c| c.field == "realized_fx_gain_account_id"));
    assert!(changes
        .iter()
        .any(|c| c.field == "realized_fx_loss_account_id"));

    ar.apply_credit(
        db,
        &manager,
        1,
        &json!({
            "credit_document_id": open_usd_cr.id,
            "target_document_id": open_usd_inv.id,
            "effective_date": "2026-10-05",
            "amount": "100.00",
            "reference": "APPLY-OPEN-USD-1"
        }),
    )
    .await?;
    let refund_ev = ar
        .refund_credit(
            db,
            &manager,
            1,
            &json!({
                "credit_document_id": open_usd_cr.id,
                "cash_account_id": bank,
                "effective_date": "2026-10-12",
                "exchange_rate": "4.5000",
                "amount": "80.00",
                "reference": "REFUND-OPEN-USD-1"
            }),
        )
        .await?;
    let refund_fx = refund_ev["realized_fx_gain_loss"]
        .as_number()
        .map(|n| dec(&n.to_string()))
        .or_else(|| refund_ev["realized_fx_gain_loss"].as_str().map(dec))
        .expect("refund realized_fx_gain_loss");
    assert_eq!(refund_fx, dec("-8.00"));
    let refund_id = refund_ev["id"].as_i64().expect("refund settlement id");
    ar.reverse_settlement(
        db,
        &manager,
        1,
        &json!({
            "settlement_id": refund_id,
            "effective_date": "2026-10-13",
            "reference": "REV-REFUND-OPEN-USD-1"
        }),
    )
    .await?;

    let open_paid = ar
        .record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series_id,
                "customer_id": cust_us.id,
                "currency_code": "USD",
                "rate_type": "spot",
                "payment_date": "2026-10-12",
                "amount": "900.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": open_usd_inv.id, "amount": "900.00"}]
            }),
        )
        .await?;
    assert_eq!(open_paid.functional_amount.amount(), dec("4050"));
    assert_eq!(open_paid.realized_fx_gain_loss.amount(), dec("90"));
    let refreshed_open_usd = ar.get_document(db, &manager, 1, open_usd_inv.id).await?;
    assert_eq!(
        refreshed_open_usd.outstanding.unwrap().amount(),
        Decimal::ZERO
    );
    assert_eq!(
        refreshed_open_usd.functional_outstanding.unwrap().amount(),
        Decimal::ZERO
    );

    println!("== 3. Foreign-currency invoices (USD 2dp & JPY 0dp), partial/full FX settlements & reversals");
    let usd_draft = ar
        .create_draft(
            db,
            &manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": inv_series_id,
                "customer_id": cust_us.id,
                "currency_code": "USD",
                "issue_date": "2026-10-05",
                "clear_cash_discount_term": true,
                "lines": [{"description": "Cloud platform subscription", "quantity": "1", "unit_price": "1000.00", "tax_code_id": tax6.id}]
            }),
        )
        .await?;
    assert_eq!(usd_draft.currency_code, "USD");
    assert_eq!(usd_draft.currency_minor_units, 2);
    assert_eq!(usd_draft.exchange_rate, Some(dec("4.42")));
    assert_eq!(usd_draft.total.amount(), dec("1060"));
    assert_eq!(usd_draft.functional_total.amount(), dec("4685.20"));
    let usd_inv = ar.issue_document(db, &manager, 1, usd_draft.id).await?;
    let inv_entry = ledger
        .get_entry(db, &manager, 1, usd_inv.ledger_entry_id.unwrap())
        .await?;
    assert_eq!(inv_entry.lines[0].transaction_currency_code, "USD");
    assert_eq!(inv_entry.lines[0].exchange_rate, dec("4.42"));
    assert_eq!(inv_entry.lines[0].transaction_debit.amount(), dec("1060"));
    assert_eq!(inv_entry.lines[0].debit.amount(), dec("4685.20"));

    let part_pay = ar
        .record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series_id,
                "customer_id": cust_us.id,
                "currency_code": "USD",
                "rate_type": "spot",
                "payment_date": "2026-10-12",
                "amount": "500.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": usd_inv.id, "amount": "500.00"}]
            }),
        )
        .await?;
    assert_eq!(part_pay.realized_fx_gain_loss.amount(), dec("40.00"));

    let final_pay = ar
        .record_payment(
            db,
            &manager,
            1,
            &json!({
                "series_id": rct_series_id,
                "customer_id": cust_us.id,
                "currency_code": "USD",
                "rate_type": "spot",
                "payment_date": "2026-10-20",
                "amount": "560.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": usd_inv.id, "amount": "560.00"}]
            }),
        )
        .await?;
    assert_eq!(final_pay.realized_fx_gain_loss.amount(), dec("-39.20"));
    let cleared_inv = ar.get_document(db, &manager, 1, usd_inv.id).await?;
    assert_eq!(cleared_inv.outstanding.unwrap().amount(), Decimal::ZERO);
    assert_eq!(
        cleared_inv.functional_outstanding.unwrap().amount(),
        Decimal::ZERO
    );

    let rev_pay = ar
        .reverse_payment(
            db,
            &no_ledger_view,
            1,
            final_pay.id,
            &json!({"reversal_date": "2026-10-21", "reason": "Returned wire transfer"}),
        )
        .await?;
    assert!(rev_pay.reversal.is_some());
    ar.record_payment(
        db,
        &manager,
        1,
        &json!({
            "series_id": rct_series_id,
            "customer_id": cust_us.id,
            "currency_code": "USD",
            "exchange_rate": "4.3500",
            "payment_date": "2026-10-22",
            "amount": "560.00",
            "deposit_account_id": bank,
            "allocations": [{"document_id": usd_inv.id, "amount": "560.00"}]
        }),
    )
    .await?;

    let jpy_draft = ar
        .create_draft(
            db,
            &manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": inv_series_id,
                "customer_id": cust_us.id,
                "currency_code": "JPY",
                "exchange_rate": "0.0310",
                "issue_date": "2026-10-06",
                "clear_cash_discount_term": true,
                "lines": [{"description": "Hardware appliance export", "quantity": "3", "unit_price": "50000"}]
            }),
        )
        .await?;
    assert_eq!(jpy_draft.currency_minor_units, 0);
    assert_eq!(jpy_draft.total.amount(), dec("150000"));
    assert_eq!(jpy_draft.functional_total.amount(), dec("4650.00"));
    let jpy_inv = ar.issue_document(db, &manager, 1, jpy_draft.id).await?;

    let jpy_cn_draft = ar
        .create_draft(
            db,
            &manager,
            1,
            &json!({
                "kind": "credit_note",
                "series_id": cn_series_id,
                "customer_id": cust_us.id,
                "credited_document_id": jpy_inv.id,
                "issue_date": "2026-10-08",
                "description": "Returned one unit",
                "lines": [{"description": "Returned unit", "quantity": "1", "unit_price": "50000"}]
            }),
        )
        .await?;
    let jpy_cn = ar.issue_document(db, &manager, 1, jpy_cn_draft.id).await?;
    assert_eq!(jpy_cn.currency_code, "JPY");
    assert_eq!(jpy_cn.realized_fx_gain_loss.amount(), dec("-75.00"));

    ui::verify_refusals_reports_and_ui(
        db,
        services,
        &manager,
        &ar,
        &contracts,
        inv_series_id,
        rct_series_id,
        cust_us.id,
        term_2_10.id,
        bank,
        &jpy_inv,
    )
    .await?;
    regressions::verify_review_regressions(
        db,
        &regressions::RegressionCtx {
            ledger: &ledger,
            ar: &ar,
            manager: &manager,
            checker: &checker,
            inv_series_id,
            cn_series_id,
            rct_series_id,
            cust_us_id: cust_us.id,
            revenue,
            tax_payable,
            tax6_id: tax6.id,
            term_2_10_id: term_2_10.id,
            bank,
            write_off_account: fx_loss_id,
            open_usd_cr_id: open_usd_cr.id,
        },
    )
    .await?;

    println!("multi-currency-receivables walkthrough passed.");

    if std::env::args().any(|arg| arg == "--serve" || arg == "serve") {
        let bind = std::env::var("BIND_ADDR").map_err(|_| Error::Invalid)?;
        let listener = tokio::net::TcpListener::bind(&bind).await?;
        println!(
            "Serving multi-currency-receivables proof at {origin}; PID {}",
            std::process::id()
        );
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
