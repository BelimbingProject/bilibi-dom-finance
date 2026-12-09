//! End-to-end disposable walkthrough proof for Finance Contra Settlements (FIN-PRE-2):
//! - Same Core company trading on both Receivables and Payables sides (and a
//!   single-sided customer excluded from eligible contra parties).
//! - Context discovery (`finance.ledger.contra.context`), partial contra, full
//!   contra clearing exact remaining balance, cross-currency refusal, over-limit
//!   refusal, closed-period refusal, same-foreign-currency (USD) contra with
//!   realized FX loss across different booking rates, and atomic reversal
//!   restoring both invoice and bill balances + ledger entry.
//! - Reviewed agent operations (`finance.ledger.contra.context/.list/.get/.post/.reverse`),
//!   Receivables/Payables control-account tie-outs, Ledger trial balance,
//!   auditor-pack evidence exports, server-rendered UI checks, and `--serve`
//!   mode for Linux Chrome mouse+touch checks.
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_authz::{
    grants::{Direct, Grants},
    Reach,
};
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::{
    AccountType, Ledger, LedgerError, Money, NewAccount, NewContra, NewExchangeRate,
    NewExchangeRateType, ReverseContra, TotalsQuery,
};
use bilibi_finance_payables::{
    BalancePins as ApPins, DocumentLineInput, NewDocument as ApNewDocument, Payables,
    Settings as ApSettings, SettingsInput as ApSettingsInput,
};
use bilibi_finance_receivables::{BalancePins as ArPins, Receivables};
use bilibi_finance_walkthrough_fixture::{
    install,
    multi_currency_payables::{approve_and_post, dec, myr, setup_desks_and_storage, usd, Outcome},
    without_step_up, COMPANY, PASSWORD,
};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{PageRequest, PageService};
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();

async fn preview_contract(
    db: &mut Db,
    contracts: &PageContracts,
    scope: &Scope,
    token: &str,
    service: &'static str,
    event: &'static str,
    contract: &'static str,
    input: Value,
) -> Outcome<Value> {
    let call = Call {
        scope,
        credential: token,
        service,
        event,
        contract,
    };
    Ok(contracts.preview(db, &call, input).await?)
}

async fn write_contract(
    db: &mut Db,
    contracts: &PageContracts,
    scope: &Scope,
    token: &str,
    service: &'static str,
    event: &'static str,
    contract: &'static str,
    input: Value,
) -> Outcome<Value> {
    let call = Call {
        scope,
        credential: token,
        service,
        event,
        contract,
    };
    Ok(contracts.submit(db, &call, input).await?)
}

async fn render_page(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    service: &'static str,
    operation: &'static str,
    path: HashMap<String, String>,
    query: HashMap<String, String>,
) -> Outcome<String> {
    let page = services.get::<PageService<Scope, Error>>(service)?;
    let body = page
        .0
        .render(PageRequest {
            db,
            scope: Some(scope),
            operation,
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?;
    Ok(body.html)
}

async fn issue_inv(
    db: &mut Db,
    ar: &Receivables,
    s: &Scope,
    series: i64,
    customer: i64,
    issue: &str,
    due: &str,
    ccy: Option<&str>,
    qty: &str,
    price: &str,
    desc: &str,
) -> Outcome<bilibi_finance_receivables::Document> {
    let mut attrs = json!({
        "kind": "invoice", "series_id": series, "customer_id": customer,
        "issue_date": issue, "due_date": due,
        "lines": [{"description": desc, "quantity": qty, "unit_price": price}]
    });
    if let Some(c) = ccy {
        attrs["currency_code"] = json!(c);
        attrs["rate_type"] = json!("spot");
    }
    let d = ar.create_draft(db, s, COMPANY, &attrs).await?;
    Ok(ar.issue_document(db, s, COMPANY, d.id).await?)
}

async fn post_bill(
    db: &mut Db,
    ap: &Payables,
    mgr: &Scope,
    app: &Scope,
    vendor: i64,
    expense: i64,
    ref_no: &str,
    doc_date: jiff::civil::Date,
    due: jiff::civil::Date,
    fx: Option<(&str, Decimal)>,
    amt: Money,
    desc: &str,
) -> Outcome<bilibi_finance_payables::Document> {
    let d = ap
        .create_bill(
            db,
            mgr,
            COMPANY,
            &ApNewDocument {
                vendor_id: Some(vendor),
                party_document_number: Some(ref_no.into()),
                document_date: doc_date,
                due_date: Some(due),
                description: Some(desc.into()),
                currency_code: fx.map(|(c, _)| c.to_owned()),
                exchange_rate: fx.map(|(_, r)| r),
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: desc.into(),
                    account_id: expense,
                    amount: amt,
                    tax_code_id: None,
                    order_line_id: None,
                    quantity: None,
                    external_order_line_id: None,
                    dimensions: vec![],
                }],
                tax_lines: None,
            },
        )
        .await?;
    approve_and_post(db, ap, app, mgr, COMPANY, d.id).await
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4388".into());
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_database::seeds::run(db, &modules, app.services.catalog()?, &app.services).await?;
    without_step_up(&app.services)?;
    let services = &app.services;
    let installed = install(db, services).await?;

    let (_manager, approver, manager_token) = setup_desks_and_storage(db, services).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    for user in [1_i64, 4] {
        for cap in bilibi_finance_receivables::CAPABILITIES
            .into_iter()
            .chain(bilibi_finance_payables::CAPABILITIES)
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
                .set_direct(db, &approver, user, cap, Some(Direct::Allow(Reach::All)))
                .await?;
        }
    }
    let manager = bilibi_finance_walkthrough_fixture::sign_in(db, services, 1, 1).await?;
    let approver = bilibi_finance_walkthrough_fixture::sign_in(db, services, 1, 4).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let receivables = services.get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let payables = services.get::<Payables>(bilibi_finance_payables::SERVICE)?;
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
    let ar_acct = acc("1100");
    let ap_acct = acc("2000");
    let sales_acct = acc("4000");
    let expense_acct = acc("5000");

    let fx_gain_acct = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("4900", "Realized FX gain", AccountType::Income),
        )
        .await?
        .id;
    let fx_loss_acct = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("6900", "Realized FX loss", AccountType::Expense),
        )
        .await?
        .id;

    let _ = ledger
        .create_exchange_rate_type(
            db,
            &manager,
            COMPANY,
            &NewExchangeRateType::new("spot", "Spot rate"),
        )
        .await;
    ledger
        .record_exchange_rate(
            db,
            &manager,
            COMPANY,
            &NewExchangeRate {
                rate_type: "spot".into(),
                from_currency: "USD".into(),
                to_currency: "MYR".into(),
                rate: dec("4.50"),
                effective_date: date(2026, 2, 1),
                source: Some("Central Bank".into()),
                note: None,
            },
        )
        .await?;

    // Configure Receivables & Payables with FX accounts.
    receivables
        .configure(
            db,
            &manager,
            COMPANY,
            &json!({
                "receivable_account_id": ar_acct,
                "income_account_id": sales_acct,
                "realized_fx_gain_account_id": fx_gain_acct,
                "realized_fx_loss_account_id": fx_loss_acct,
            }),
        )
        .await?;
    payables
        .put_settings(
            db,
            &manager,
            COMPANY,
            &ApSettingsInput {
                settings: ApSettings {
                    payable_account_id: ap_acct,
                    quantity_tolerance: None,
                    price_tolerance: None,
                    realized_fx_gain_account_id: Some(fx_gain_acct),
                    realized_fx_loss_account_id: Some(fx_loss_acct),
                    supplier_advance_account_id: None,
                },
                reason: Some("Contra walkthrough setup".into()),
            },
        )
        .await?;
    let inv_series = receivables
        .create_series(
            db,
            &manager,
            COMPANY,
            &json!({"code": "INV", "name": "Sales Invoices", "kind": "invoice", "prefix": "INV-", "width": 5}),
        )
        .await?;

    // Close January 2026 so we can verify closed-period contra refusal, while keeping Feb+ open.
    let fy = &ledger.list_fiscal_years(db, &manager, COMPANY).await?[0];
    ledger
        .close_period(db, &manager, COMPANY, fy.periods[0].id, Some("Close Jan"))
        .await?;

    // Create one dual-role Core company (both customer & supplier) and one AR-only customer.
    let trade_customer = receivables
        .create_customer(
            db,
            &manager,
            COMPANY,
            &json!({
                "new_company": {"code": "DUAL-01", "name": "Apex Trading Sdn Bhd"},
                "payment_terms_days": 30
            }),
        )
        .await?;
    let _ar_only_customer = receivables
        .create_customer(
            db,
            &manager,
            COMPANY,
            &json!({
                "new_company": {"code": "ARONLY-01", "name": "Solo Retail Sdn Bhd"},
                "payment_terms_days": 30
            }),
        )
        .await?;

    let vendor_res = write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "finance/payables.pages",
        "create_vendor",
        "finance.payables.vendor.create",
        json!({
            "company_id": COMPANY,
            "record_kind": trade_customer.party.kind,
            "record_id": trade_customer.party.id,
            "payment_terms_days": 30,
        }),
    )
    .await?;
    let trade_vendor_id = vendor_res["result"]["record"]["id"]
        .as_i64()
        .expect("created vendor id");

    let myr_inv1 = issue_inv(
        db,
        &receivables,
        &manager,
        inv_series.id,
        trade_customer.id,
        "2026-02-05",
        "2026-03-07",
        None,
        "10",
        "100.00",
        "Finished widgets",
    )
    .await?;
    let myr_inv2 = issue_inv(
        db,
        &receivables,
        &manager,
        inv_series.id,
        trade_customer.id,
        "2026-02-08",
        "2026-03-10",
        None,
        "4",
        "100.00",
        "Spare parts",
    )
    .await?;
    let usd_inv = issue_inv(
        db,
        &receivables,
        &manager,
        inv_series.id,
        trade_customer.id,
        "2026-02-05",
        "2026-03-07",
        Some("USD"),
        "3",
        "100.00",
        "Export assembly",
    )
    .await?;

    let myr_bill1 = post_bill(
        db,
        &payables,
        &manager,
        &approver,
        trade_vendor_id,
        expense_acct,
        "SUP-MYR-101",
        date(2026, 2, 5),
        date(2026, 3, 7),
        None,
        myr("600.00"),
        "Raw alloy",
    )
    .await?;
    let myr_bill2 = post_bill(
        db,
        &payables,
        &manager,
        &approver,
        trade_vendor_id,
        expense_acct,
        "SUP-MYR-102",
        date(2026, 2, 9),
        date(2026, 3, 11),
        None,
        myr("500.00"),
        "Packaging boxes",
    )
    .await?;
    let usd_bill = post_bill(
        db,
        &payables,
        &manager,
        &approver,
        trade_vendor_id,
        expense_acct,
        "SUP-USD-201",
        date(2026, 2, 5),
        date(2026, 3, 7),
        Some(("USD", dec("4.20"))),
        usd("200.00"),
        "Imported sensors",
    )
    .await?;

    // 1. Verify context returns ONLY the dual-role party with both open invoices & open bills.
    let ctx_all = ledger.contra_context(db, &manager, COMPANY, None).await?;
    assert_eq!(ctx_all.parties.len(), 1);
    assert_eq!(ctx_all.parties[0].party_code, "DUAL-01");
    let ctx = ledger
        .contra_context(
            db,
            &manager,
            COMPANY,
            Some((&trade_customer.party.kind, trade_customer.party.id)),
        )
        .await?;
    assert_eq!(ctx.open_invoices.len(), 3);
    assert_eq!(ctx.open_bills.len(), 3);
    println!("PASS: contra_context discovered dual-role party DUAL-01 cleanly");

    // 2. Partial contra (400.00 MYR) via facade.
    let c1 = ledger
        .post_contra(
            db,
            &manager,
            COMPANY,
            &NewContra {
                party_kind: Some(trade_customer.party.kind.clone()),
                party_id: Some(trade_customer.party.id),
                receivable_document_id: myr_inv1.id,
                payable_document_id: myr_bill1.id,
                contra_date: date(2026, 2, 10),
                amount: "400.00".into(),
                reference: Some("CONTRA-REF-1".into()),
                description: Some("Partial Feb offset".into()),
            },
        )
        .await?;
    assert_eq!(c1.contra_number, 1);
    assert_eq!(c1.contra_reference, "CTR-00001");
    assert_eq!(c1.amount, myr("400.00"));
    assert_eq!(c1.realized_fx_gain_loss, myr("0.00"));
    let inv1_after1 = receivables
        .get_document(db, &manager, COMPANY, myr_inv1.id)
        .await?;
    let bill1_after1 = payables
        .get_document(db, &manager, COMPANY, myr_bill1.id)
        .await?;
    assert_eq!(inv1_after1.outstanding, Some(myr("600.00")));
    assert_eq!(bill1_after1.outstanding, Some(myr("200.00")));
    assert_eq!(inv1_after1.contra_settlements.len(), 1);
    assert_eq!(bill1_after1.contra_settlements.len(), 1);
    println!("PASS: Partial MYR contra (400.00) settled both sides and updated subledgers");

    // 3. Full contra for remaining MYR Bill #1 (200.00 MYR) via AI contract preview + commit.
    let preview2 = preview_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "finance/ledger.pages",
        "preview_contra",
        "finance.ledger.contra.post",
        json!({
            "company_id": COMPANY,
            "party_kind": trade_customer.party.kind,
            "party_id": trade_customer.party.id,
            "receivable_document_id": myr_inv1.id,
            "payable_document_id": myr_bill1.id,
            "contra_date": "2026-02-12",
            "amount": "200.00",
            "reference": "CONTRA-REF-2"
        }),
    )
    .await?;
    assert_eq!(preview2["results"][0]["valid"], true);
    let c2_res = write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "finance/ledger.pages",
        "post_contra",
        "finance.ledger.contra.post",
        json!({
            "company_id": COMPANY,
            "party_kind": trade_customer.party.kind,
            "party_id": trade_customer.party.id,
            "receivable_document_id": myr_inv1.id,
            "payable_document_id": myr_bill1.id,
            "contra_date": "2026-02-12",
            "amount": "200.00",
            "reference": "CONTRA-REF-2"
        }),
    )
    .await?;
    assert_eq!(c2_res["result"]["record"]["contra_reference"], "CTR-00002");
    assert_eq!(
        receivables
            .get_document(db, &manager, COMPANY, myr_inv1.id)
            .await?
            .outstanding,
        Some(myr("400.00"))
    );
    assert_eq!(
        payables
            .get_document(db, &manager, COMPANY, myr_bill1.id)
            .await?
            .outstanding,
        Some(myr("0.00"))
    );
    println!("PASS: Full MYR settlement (200.00) via reviewed contract cleared Bill #1 to 0.00");

    // 4. Refusals: over-limit, cross-currency, closed period.
    let over_limit = ledger
        .post_contra(
            db,
            &manager,
            COMPANY,
            &NewContra {
                party_kind: None,
                party_id: None,
                receivable_document_id: myr_inv1.id,
                payable_document_id: myr_bill2.id,
                contra_date: date(2026, 2, 13),
                amount: "450.00".into(),
                reference: None,
                description: None,
            },
        )
        .await;
    assert!(matches!(over_limit, Err(LedgerError::Invalid(_))));

    let cross_ccy = ledger
        .post_contra(
            db,
            &manager,
            COMPANY,
            &NewContra {
                party_kind: None,
                party_id: None,
                receivable_document_id: usd_inv.id,
                payable_document_id: myr_bill2.id,
                contra_date: date(2026, 2, 13),
                amount: "100.00".into(),
                reference: None,
                description: None,
            },
        )
        .await;
    assert!(matches!(cross_ccy, Err(LedgerError::Invalid(_))));

    let closed_period = ledger
        .post_contra(
            db,
            &manager,
            COMPANY,
            &NewContra {
                party_kind: None,
                party_id: None,
                receivable_document_id: myr_inv1.id,
                payable_document_id: myr_bill2.id,
                contra_date: date(2026, 1, 20),
                amount: "50.00".into(),
                reference: None,
                description: None,
            },
        )
        .await;
    assert!(closed_period.is_err());
    println!("PASS: Over-limit, cross-currency (USD vs MYR), and closed-period refusals enforced");

    // 5. Same-foreign-currency USD contra with different booking FX rates (AR@4.50 vs AP@4.20 -> FX loss 60.00 MYR).
    let c3 = ledger
        .post_contra(
            db,
            &manager,
            COMPANY,
            &NewContra {
                party_kind: None,
                party_id: None,
                receivable_document_id: usd_inv.id,
                payable_document_id: usd_bill.id,
                contra_date: date(2026, 2, 15),
                amount: "200.00".into(),
                reference: Some("CONTRA-USD-1".into()),
                description: Some("Foreign currency offset".into()),
            },
        )
        .await?;
    assert_eq!(c3.currency_code, "USD");
    assert_eq!(c3.functional_receivable_amount, myr("900.00"));
    assert_eq!(c3.functional_payable_amount, myr("840.00"));
    assert_eq!(c3.realized_fx_gain_loss, myr("-60.00"));
    assert_eq!(
        payables
            .get_document(db, &manager, COMPANY, usd_bill.id)
            .await?
            .functional_outstanding,
        Some(myr("0.00"))
    );
    assert_eq!(
        receivables
            .get_document(db, &manager, COMPANY, usd_inv.id)
            .await?
            .functional_outstanding,
        Some(myr("450.00"))
    );

    // 6. Reverse USD contra and verify full restoration + idempotency refusal on double reversal.
    let bad_rev_date = ledger
        .reverse_contra(
            db,
            &manager,
            COMPANY,
            &ReverseContra {
                contra_id: c3.id,
                reversal_date: date(2026, 2, 14),
                reason: "Too early".into(),
            },
        )
        .await;
    assert!(matches!(bad_rev_date, Err(LedgerError::Invalid(_))));

    let rev_res = write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "finance/ledger.pages",
        "reverse_contra",
        "finance.ledger.contra.reverse",
        json!({
            "company_id": COMPANY,
            "contra_id": c3.id,
            "reversal_date": "2026-02-18",
            "reason": "Wrong foreign pair selected"
        }),
    )
    .await?;
    assert_eq!(
        rev_res["result"]["record"]["reversal"]["reversal_date"],
        "2026-02-18"
    );
    assert_eq!(
        payables
            .get_document(db, &manager, COMPANY, usd_bill.id)
            .await?
            .outstanding,
        Some(usd("200.00"))
    );
    assert_eq!(
        receivables
            .get_document(db, &manager, COMPANY, usd_inv.id)
            .await?
            .outstanding,
        Some(usd("300.00"))
    );
    let double_rev = ledger
        .reverse_contra(
            db,
            &manager,
            COMPANY,
            &ReverseContra {
                contra_id: c3.id,
                reversal_date: date(2026, 2, 19),
                reason: "Second attempt".into(),
            },
        )
        .await;
    assert!(matches!(double_rev, Err(LedgerError::Invalid(_))));
    println!(
        "PASS: USD diff-rate contra (FX loss -60.00 MYR) and atomic reversal restored both sides"
    );

    // 7. Trial balance, control-account tie-outs (0.00 diff), and Auditor Pack evidence export.
    let tb = ledger
        .trial_balance(db, &manager, COMPANY, date(2026, 2, 28), None)
        .await?;
    let debits: Decimal = tb.rows.iter().map(|r| r.debits.amount()).sum();
    let credits: Decimal = tb.rows.iter().map(|r| r.credits.amount()).sum();
    assert_eq!(debits, credits);

    let ar_tie = receivables
        .tie_out_control_accounts(db, &manager, COMPANY, date(2026, 2, 28), &ArPins::default())
        .await?;
    assert!(ar_tie.tied_out);
    let ap_tie = payables
        .tie_out_control_accounts(db, &manager, COMPANY, date(2026, 2, 28), &ApPins::default())
        .await?;
    assert!(ap_tie.tied_out);
    let _totals = ledger
        .account_totals_by_owner(
            db,
            &manager,
            COMPANY,
            &TotalsQuery {
                from: Some(date(2026, 1, 1)),
                to: Some(date(2026, 2, 28)),
                through_entry_number: None,
                exclude_closing: false,
            },
        )
        .await?;

    let l_ev = ledger
        .evidence_page(db, &manager, COMPANY, "contra", None, None)
        .await?;
    assert_eq!(l_ev.rows.len(), 3);
    let r_ev = receivables
        .evidence_page(db, &manager, COMPANY, "contra_settlement", None, None)
        .await?;
    assert_eq!(r_ev.rows.len(), 3);
    let p_ev = payables
        .evidence_page(db, &manager, COMPANY, "contra_settlement", None, None)
        .await?;
    assert_eq!(p_ev.rows.len(), 3);
    println!(
        "PASS: Trial balance balanced, AR/AP control tie-outs = 0.00, evidence exports complete"
    );

    // 8. Server-rendered UI checks across Ledger, Receivables, and Payables.
    let contras_html = render_page(
        db,
        services,
        &manager,
        "finance/ledger.pages",
        "contras",
        HashMap::new(),
        HashMap::new(),
    )
    .await?;
    assert!(contras_html.contains("CTR-00001"));
    assert!(contras_html.contains("Apex Trading Sdn Bhd"));

    let contra_detail_html = render_page(
        db,
        services,
        &manager,
        "finance/ledger.pages",
        "contra",
        HashMap::from([("id".into(), c1.id.to_string())]),
        HashMap::new(),
    )
    .await?;
    assert!(contra_detail_html.contains("CTR-00001"));
    assert!(contra_detail_html.contains("Reverse contra"));

    let inv1_html = render_page(
        db,
        services,
        &manager,
        "finance/receivables.pages",
        "invoice",
        HashMap::from([("id".into(), myr_inv1.id.to_string())]),
        HashMap::new(),
    )
    .await?;
    assert!(inv1_html.contains("CTR-00001"));

    let bill1_html = render_page(
        db,
        services,
        &manager,
        "finance/payables.pages",
        "bill",
        HashMap::from([("id".into(), myr_bill1.id.to_string())]),
        HashMap::new(),
    )
    .await?;
    assert!(bill1_html.contains("CTR-00001"));

    let cust_html = render_page(
        db,
        services,
        &manager,
        "finance/receivables.pages",
        "customer",
        HashMap::from([("id".into(), trade_customer.id.to_string())]),
        HashMap::new(),
    )
    .await?;
    assert!(cust_html.contains("Contra settlement"));

    let vendors_html = render_page(
        db,
        services,
        &manager,
        "finance/payables.pages",
        "vendors",
        HashMap::new(),
        HashMap::new(),
    )
    .await?;
    assert!(vendors_html.contains("Apex Trading Sdn Bhd"));
    assert!(vendors_html.contains("Contra settlement"));
    println!(
        "PASS: UI routes rendered cleanly (open AR inv2={}, open AP bill2={}, contra1={})",
        myr_inv2.id, myr_bill2.id, c1.id
    );

    if serve {
        let bind = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:4388".into());
        println!(
            "Serving contra-settlements on http://{bind} (PID {}; manager@example.test / {PASSWORD}; inv2={}; bill2={}; contra1={})",
            std::process::id(),
            myr_inv2.id,
            myr_bill2.id,
            c1.id,
        );
        let listener = tokio::net::TcpListener::bind(&bind).await?;
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
