//! End-to-end disposable walkthrough proof for Finance Prepayments Slice 1:
//! - Customer prepayment deposits (book MYR and foreign USD): recording without
//!   an invoice, open-deposit summary by customer & currency, partial and
//!   multi-invoice allocations with realized FX gain & loss and final-settlement
//!   rounding clearance, allocation reversal, deposit reversal, and refusals.
//! - Supplier prepayment advances (book MYR and foreign USD): recording without
//!   a bill, open-advance summary by supplier & currency, partial and multi-bill
//!   allocations with realized FX gain & loss and final-settlement rounding
//!   clearance, allocation reversal, advance reversal, and refusals.
//! - Control-account tie-out, aging, received-tax totals, attachment sources,
//!   auditor-pack evidence datasets, reviewed agent contracts, server-rendered
//!   UI checks, and `--serve` mode for Linux Chrome mouse+touch verification.
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_authz::{
    grants::{Direct, Grants},
    Reach,
};
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::{
    AccountType, Ledger, Money, NewAccount, NewExchangeRate, NewExchangeRateType,
};
use bilibi_finance_payables::{
    AgingQuery, BalancePins as ApPins, DocumentLineInput, NewDocument as ApNewDocument,
    NewPrepayment as ApNewPrepayment, NewPrepaymentAllocation as ApNewAlloc, Payables,
    PayablesError, PrepaymentAllocationInput as ApAllocLine, PrepaymentQuery as ApPrepQuery,
    Settings as ApSettings, SettingsInput as ApSettingsInput,
};
use bilibi_finance_receivables::{
    AgingOptions, BalancePins as ArPins, PrepaymentQuery as ArPrepQuery, ReceivableError,
    Receivables, ReceivedTaxOptions,
};
use bilibi_finance_walkthrough_fixture::{
    install,
    multi_currency_payables::{approve_and_post, dec, myr, setup_desks_and_storage, usd, Outcome},
    without_step_up, COMPANY, PASSWORD,
};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{PageRequest, PageService};
use jiff::civil::date;
use serde_json::{json, Value};
use std::collections::HashMap;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();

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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4387".into());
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
    let cash = acc("1000");
    let ar_acct = acc("1100");
    let ap_acct = acc("2000");
    let sales_acct = acc("4000");
    let expense_acct = acc("5000");

    // Create dedicated prepayment and realized FX accounts.
    let cust_deposit_acct = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("2200", "Customer deposits", AccountType::Liability),
        )
        .await?
        .id;
    let supp_advance_acct = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1300", "Supplier advances", AccountType::Asset),
        )
        .await?
        .id;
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

    // Register spot exchange rates for USD -> MYR.
    let _ = ledger
        .create_exchange_rate_type(
            db,
            &manager,
            COMPANY,
            &NewExchangeRateType::new("spot", "Spot rate"),
        )
        .await;
    for (eff, rate) in [
        (date(2026, 1, 10), "4.50"),
        (date(2026, 1, 20), "4.40"),
        (date(2026, 2, 1), "4.60"),
        (date(2026, 3, 1), "4.3333"),
    ] {
        ledger
            .record_exchange_rate(
                db,
                &manager,
                COMPANY,
                &NewExchangeRate {
                    rate_type: "spot".into(),
                    from_currency: "USD".into(),
                    to_currency: "MYR".into(),
                    effective_date: eff,
                    rate: dec(rate),
                    source: Some("Reference rate".into()),
                    note: None,
                },
            )
            .await?;
    }

    // -------------------------------------------------------------------------
    // 1. Configure Receivables & Payables prepayment accounts (+ type refusals)
    // -------------------------------------------------------------------------
    let bad_ar_setup = receivables
        .configure(
            db,
            &manager,
            COMPANY,
            &json!({
                "receivable_account_id": ar_acct,
                "income_account_id": sales_acct,
                "customer_deposit_account_id": supp_advance_acct,
                "realized_fx_gain_account_id": fx_gain_acct,
                "realized_fx_loss_account_id": fx_loss_acct,
            }),
        )
        .await;
    assert!(matches!(bad_ar_setup, Err(ReceivableError::Invalid(_))));
    let ar_setup = receivables
        .configure(
            db,
            &manager,
            COMPANY,
            &json!({
                "receivable_account_id": ar_acct,
                "income_account_id": sales_acct,
                "customer_deposit_account_id": cust_deposit_acct,
                "realized_fx_gain_account_id": fx_gain_acct,
                "realized_fx_loss_account_id": fx_loss_acct,
            }),
        )
        .await?;
    assert_eq!(
        ar_setup.customer_deposit_account_id,
        Some(cust_deposit_acct)
    );

    let bad_ap_setup = payables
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
                    supplier_advance_account_id: Some(cust_deposit_acct),
                },
                reason: Some("Invalid liability account".into()),
            },
        )
        .await;
    assert!(matches!(bad_ap_setup, Err(PayablesError::Invalid(_))));
    let ap_setup = payables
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
                    supplier_advance_account_id: Some(supp_advance_acct),
                },
                reason: Some("Prepayments walkthrough setup".into()),
            },
        )
        .await?;
    assert_eq!(
        ap_setup.supplier_advance_account_id,
        Some(supp_advance_acct)
    );
    println!(
        "PASS: customer_deposit_account_id & supplier_advance_account_id configured and validated"
    );

    // -------------------------------------------------------------------------
    // 2. Receivables: Customer Prepayment Deposits (MYR & USD, FX, rounding, reversals)
    // -------------------------------------------------------------------------
    let inv_series = receivables
        .create_series(
            db,
            &manager,
            COMPANY,
            &json!({"code": "INV", "name": "Sales Invoices", "kind": "invoice", "prefix": "INV-", "width": 5}),
        )
        .await?;
    let _cn_series = receivables
        .create_series(
            db,
            &manager,
            COMPANY,
            &json!({"code": "CN", "name": "Credit Notes", "kind": "credit_note", "prefix": "CN-", "width": 5}),
        )
        .await?;
    let _pmt_series = receivables
        .create_series(
            db,
            &manager,
            COMPANY,
            &json!({"code": "RCP", "name": "Receipts", "kind": "payment", "prefix": "RCP-", "width": 5}),
        )
        .await?;

    let local_customer = receivables
        .create_customer(
            db,
            &manager,
            COMPANY,
            &json!({
                "new_company": {"code": "CUST-LOCAL", "name": "Harbor Retail Sdn Bhd"},
                "payment_terms_days": 30
            }),
        )
        .await?;
    let export_customer = receivables
        .create_customer(
            db,
            &manager,
            COMPANY,
            &json!({
                "new_company": {"code": "CUST-EXP", "name": "Pacific Distributors Inc"},
                "payment_terms_days": 30
            }),
        )
        .await?;

    // 2a. Book-currency MYR customer deposit (no invoice required!)
    let myr_dep = receivables
        .record_prepayment(
            db,
            &manager,
            COMPANY,
            &json!({
                "customer_id": local_customer.id,
                "deposit_date": "2026-01-12",
                "amount": "1000.00",
                "deposit_account_id": cash,
                "reference": "DEP-MYR-01",
                "description": "Local customer deposit"
            }),
        )
        .await?;
    assert_eq!(myr_dep.currency_code, "MYR");
    assert_eq!(myr_dep.status, "open");
    assert_eq!(myr_dep.remaining_amount, myr("1000.00"));
    assert_eq!(myr_dep.prepayment_account_id, cust_deposit_acct);

    // Verify open summary includes the deposit.
    let ar_sum1 = receivables
        .open_prepayment_summary(db, &manager, COMPANY, None, None, None)
        .await?;
    let ar_open_count1: i64 = ar_sum1.parties.iter().map(|p| p.open_count).sum();
    assert_eq!(ar_open_count1, 1);
    assert_eq!(ar_sum1.total_functional_remaining, Some(myr("1000.00")));

    // Issue a MYR invoice and allocate MYR deposit in two parts (400 + 600).
    let myr_inv_draft = receivables
        .create_draft(
            db,
            &manager,
            COMPANY,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": local_customer.id,
                "issue_date": "2026-01-15",
                "due_date": "2026-02-14",
                "lines": [{"description": "Fabricated units", "quantity": "10", "unit_price": "100.00"}]
            }),
        )
        .await?;
    let myr_inv = receivables
        .issue_document(db, &manager, COMPANY, myr_inv_draft.id)
        .await?;
    assert_eq!(myr_inv.outstanding, Some(myr("1000.00")));

    let (myr_alloc1, myr_dep_after1) = receivables
        .allocate_prepayment(
            db,
            &manager,
            COMPANY,
            myr_dep.id,
            &json!({
                "allocation_date": "2026-01-16",
                "reference": "ALLOC-MYR-1",
                "allocations": [{"document_id": myr_inv.id, "amount": "400.00"}]
            }),
        )
        .await?;
    assert_eq!(myr_alloc1.amount, myr("400.00"));
    assert_eq!(myr_dep_after1.status, "partially_allocated");
    assert_eq!(myr_dep_after1.remaining_amount, myr("600.00"));
    let myr_inv_mid = receivables
        .get_document(db, &manager, COMPANY, myr_inv.id)
        .await?;
    assert_eq!(myr_inv_mid.outstanding, Some(myr("600.00")));

    // Reversing a deposit while an active allocation exists must be refused!
    let rev_with_alloc = receivables
        .reverse_prepayment(
            db,
            &manager,
            COMPANY,
            myr_dep.id,
            &json!({"reversal_date": "2026-01-17", "reason": "Should fail while allocated"}),
        )
        .await;
    assert!(matches!(rev_with_alloc, Err(ReceivableError::Invalid(_))));

    let (_myr_alloc2, myr_dep_after2) = receivables
        .allocate_prepayment(
            db,
            &manager,
            COMPANY,
            myr_dep.id,
            &json!({
                "allocation_date": "2026-01-18",
                "reference": "ALLOC-MYR-2",
                "allocations": [{"document_id": myr_inv.id, "amount": "600.00"}]
            }),
        )
        .await?;
    assert_eq!(myr_dep_after2.status, "allocated");
    assert_eq!(myr_dep_after2.remaining_amount, myr("0.00"));
    let myr_inv_done = receivables
        .get_document(db, &manager, COMPANY, myr_inv.id)
        .await?;
    assert_eq!(myr_inv_done.outstanding, Some(myr("0.00")));
    println!("PASS: MYR customer deposit recorded, partially and fully allocated");

    // 2b. Multi-currency USD customer deposit via reviewed agent contract (PageContracts)
    let usd_dep_res = write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "finance/receivables.pages",
        "save_deposit",
        "finance.receivables.prepayment.record",
        json!({
            "company_id": COMPANY,
            "customer_id": export_customer.id,
            "deposit_date": "2026-01-10",
            "currency_code": "USD",
            "amount": "1000.00",
            "deposit_account_id": cash,
            "reference": "DEP-USD-01",
            "description": "Export order prepayment deposit"
        }),
    )
    .await?;
    let usd_dep_id = usd_dep_res["result"]["record"]["id"]
        .as_i64()
        .expect("usd deposit id");
    let usd_dep = receivables
        .get_prepayment(db, &manager, COMPANY, usd_dep_id)
        .await?;
    assert_eq!(usd_dep.currency_code, "USD");
    assert_eq!(usd_dep.exchange_rate, dec("4.50"));
    assert_eq!(usd_dep.functional_amount, myr("4500.00"));

    // Issue two USD invoices at different rates: 4.40 (400 USD = 1760 MYR) and 4.60 (600 USD = 2760 MYR)
    let usd_inv_a_draft = receivables
        .create_draft(
            db,
            &manager,
            COMPANY,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": export_customer.id,
                "currency_code": "USD",
                "issue_date": "2026-01-20",
                "due_date": "2026-02-19",
                "lines": [{"description": "Export lot A", "quantity": "4", "unit_price": "100.00"}]
            }),
        )
        .await?;
    let usd_inv_a = receivables
        .issue_document(db, &manager, COMPANY, usd_inv_a_draft.id)
        .await?;
    assert_eq!(usd_inv_a.functional_total, myr("1760.00"));

    let usd_inv_b_draft = receivables
        .create_draft(
            db,
            &manager,
            COMPANY,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": export_customer.id,
                "currency_code": "USD",
                "issue_date": "2026-02-01",
                "due_date": "2026-03-03",
                "lines": [{"description": "Export lot B", "quantity": "6", "unit_price": "100.00"}]
            }),
        )
        .await?;
    let usd_inv_b = receivables
        .issue_document(db, &manager, COMPANY, usd_inv_b_draft.id)
        .await?;
    assert_eq!(usd_inv_b.functional_total, myr("2760.00"));

    // Cross-currency and cross-customer allocation refusals
    let cross_cur_ar = receivables
        .allocate_prepayment(
            db,
            &manager,
            COMPANY,
            usd_dep_id,
            &json!({
                "allocation_date": "2026-02-02",
                "allocations": [{"document_id": myr_inv.id, "amount": "100.00"}]
            }),
        )
        .await;
    assert!(matches!(cross_cur_ar, Err(ReceivableError::Invalid(_))));
    let non_array_ar = receivables
        .allocate_prepayment(
            db,
            &manager,
            COMPANY,
            usd_dep_id,
            &json!({
                "allocation_date": "2026-02-02",
                "allocations": {"document_id": usd_inv_a.id, "amount": "100.00"}
            }),
        )
        .await;
    assert!(matches!(non_array_ar, Err(ReceivableError::Invalid(_))));

    // Allocate 400 USD to Invoice A via agent contract -> Realized FX Gain = 1800 - 1760 = +40.00 MYR
    let ar_alloc_a_res = write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "finance/receivables.pages",
        "save_allocation",
        "finance.receivables.prepayment.allocate",
        json!({
            "company_id": COMPANY,
            "prepayment_id": usd_dep_id,
            "allocation_date": "2026-01-25",
            "reference": "ALLOC-USD-A",
            "allocations": [{"document_id": usd_inv_a.id, "amount": "400.00"}]
        }),
    )
    .await?;
    let ar_alloc_a_id = ar_alloc_a_res["result"]["record"]["id"]
        .as_i64()
        .expect("alloc a id");
    let usd_dep_mid = receivables
        .get_prepayment(db, &manager, COMPANY, usd_dep_id)
        .await?;
    assert_eq!(usd_dep_mid.remaining_amount, usd("600.00"));
    assert_eq!(usd_dep_mid.functional_remaining_amount, myr("2700.00"));
    assert_eq!(
        usd_dep_mid.allocations[0].realized_fx_gain_loss,
        myr("40.00")
    );

    // Allocate remaining 600 USD to Invoice B -> Realized FX Loss = 2700 - 2760 = -60.00 MYR
    let (_alloc_b, usd_dep_full) = receivables
        .allocate_prepayment(
            db,
            &manager,
            COMPANY,
            usd_dep_id,
            &json!({
                "allocation_date": "2026-02-05",
                "reference": "ALLOC-USD-B",
                "allocations": [{"document_id": usd_inv_b.id, "amount": "600.00"}]
            }),
        )
        .await?;
    assert_eq!(usd_dep_full.status, "allocated");
    assert_eq!(usd_dep_full.remaining_amount, usd("0.00"));
    assert_eq!(usd_dep_full.functional_remaining_amount, myr("0.00"));
    assert_eq!(
        usd_dep_full.allocations[1].realized_fx_gain_loss,
        myr("-60.00")
    );
    println!(
        "PASS: USD customer deposit realized FX gain (+40.00 MYR) and loss (-60.00 MYR) verified"
    );

    // 2c. Rounding clearance proof: 100.00 USD @ 4.3333 = 433.33 MYR split 33.33 + 33.33 + 33.34
    let rnd_dep = receivables
        .record_prepayment(
            db,
            &manager,
            COMPANY,
            &json!({
                "customer_id": export_customer.id,
                "deposit_date": "2026-03-01",
                "currency_code": "USD",
                "amount": "100.00",
                "deposit_account_id": cash,
                "reference": "DEP-RND"
            }),
        )
        .await?;
    assert_eq!(rnd_dep.functional_amount, myr("433.33"));
    let rnd_inv_draft = receivables
        .create_draft(
            db,
            &manager,
            COMPANY,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": export_customer.id,
                "currency_code": "USD",
                "issue_date": "2026-03-01",
                "due_date": "2026-03-31",
                "lines": [{"description": "Rounding test lot", "quantity": "1", "unit_price": "100.00"}]
            }),
        )
        .await?;
    let rnd_inv = receivables
        .issue_document(db, &manager, COMPANY, rnd_inv_draft.id)
        .await?;
    for part in ["33.33", "33.33", "33.34"] {
        receivables
            .allocate_prepayment(
                db,
                &manager,
                COMPANY,
                rnd_dep.id,
                &json!({
                    "allocation_date": "2026-03-02",
                    "allocations": [{"document_id": rnd_inv.id, "amount": part}]
                }),
            )
            .await?;
    }
    let rnd_dep_done = receivables
        .get_prepayment(db, &manager, COMPANY, rnd_dep.id)
        .await?;
    let rnd_inv_done = receivables
        .get_document(db, &manager, COMPANY, rnd_inv.id)
        .await?;
    assert_eq!(rnd_dep_done.remaining_amount, usd("0.00"));
    assert_eq!(rnd_dep_done.functional_remaining_amount, myr("0.00"));
    assert_eq!(rnd_inv_done.outstanding, Some(usd("0.00")));
    println!(
        "PASS: USD customer deposit 3-way rounding clearance leaves exact 0.00 in both currencies"
    );

    // 2d. Reverse allocation + reverse unallocated deposit via agent contracts
    let rev_dep = receivables
        .record_prepayment(
            db,
            &manager,
            COMPANY,
            &json!({
                "customer_id": export_customer.id,
                "deposit_date": "2026-03-05",
                "currency_code": "USD",
                "amount": "250.00",
                "deposit_account_id": cash,
                "reference": "DEP-REV"
            }),
        )
        .await?;
    let rev_inv_draft = receivables
        .create_draft(
            db,
            &manager,
            COMPANY,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": export_customer.id,
                "currency_code": "USD",
                "issue_date": "2026-03-05",
                "due_date": "2026-04-04",
                "lines": [{"description": "Order to reverse", "quantity": "1", "unit_price": "250.00"}]
            }),
        )
        .await?;
    let rev_inv = receivables
        .issue_document(db, &manager, COMPANY, rev_inv_draft.id)
        .await?;
    let (rev_alloc, _) = receivables
        .allocate_prepayment(
            db,
            &manager,
            COMPANY,
            rev_dep.id,
            &json!({
                "allocation_date": "2026-03-06",
                "allocations": [{"document_id": rev_inv.id, "amount": "250.00"}]
            }),
        )
        .await?;
    let _ = write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "finance/receivables.pages",
        "reverse_allocation",
        "finance.receivables.prepayment.allocation.reverse",
        json!({
            "company_id": COMPANY,
            "allocation_id": rev_alloc.id,
            "reversal_date": "2026-03-07",
            "reason": "Allocated to wrong invoice"
        }),
    )
    .await?;
    let restored_dep = receivables
        .get_prepayment(db, &manager, COMPANY, rev_dep.id)
        .await?;
    assert_eq!(restored_dep.status, "open");
    assert_eq!(restored_dep.remaining_amount, usd("250.00"));
    let restored_inv = receivables
        .get_document(db, &manager, COMPANY, rev_inv.id)
        .await?;
    assert_eq!(restored_inv.outstanding, Some(usd("250.00")));

    let _ = write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "finance/receivables.pages",
        "reverse_deposit",
        "finance.receivables.prepayment.reverse",
        json!({
            "company_id": COMPANY,
            "prepayment_id": rev_dep.id,
            "reversal_date": "2026-03-08",
            "reason": "Entered in duplicate"
        }),
    )
    .await?;
    let reversed_dep = receivables
        .get_prepayment(db, &manager, COMPANY, rev_dep.id)
        .await?;
    assert_eq!(reversed_dep.status, "reversed");
    assert_eq!(reversed_dep.remaining_amount, usd("0.00"));
    println!("PASS: customer deposit allocation reversal & deposit reversal verified");

    // Seed one open USD deposit (for browser inspection & allocation check) and verify tie-out.
    let open_usd_dep = receivables
        .record_prepayment(
            db,
            &manager,
            COMPANY,
            &json!({
                "customer_id": export_customer.id,
                "deposit_date": "2026-03-10",
                "currency_code": "USD",
                "amount": "500.00",
                "deposit_account_id": cash,
                "reference": "DEP-OPEN-USD",
                "description": "Open export customer deposit awaiting shipment"
            }),
        )
        .await?;
    let _ = ar_alloc_a_id;
    let ar_tie = receivables
        .tie_out_control_accounts(db, &manager, COMPANY, date(2026, 3, 31), &ArPins::default())
        .await?;
    assert!(
        ar_tie.tied_out,
        "AR control accounts must tie out: {ar_tie:?}"
    );
    let _ar_aging = receivables
        .aged_receivables(
            db,
            &manager,
            COMPANY,
            date(2026, 3, 31),
            &AgingOptions::default(),
        )
        .await?;
    let _ar_rx_tax = receivables
        .received_tax_totals(
            db,
            &manager,
            COMPANY,
            &ReceivedTaxOptions {
                from: date(2026, 1, 1),
                to: date(2026, 3, 31),
                unpaid_months: 12,
                through_entry_number: None,
            },
        )
        .await?;
    for ds in [
        "prepayment",
        "prepayment_reversal",
        "prepayment_allocation",
        "prepayment_allocation_line",
        "prepayment_allocation_reversal",
    ] {
        let page = receivables
            .evidence_page(db, &manager, COMPANY, ds, Some(100), None)
            .await?;
        assert!(
            !page.rows.is_empty(),
            "Receivables evidence {ds} must have rows"
        );
    }
    println!(
        "PASS: Receivables tie-out, aging, received-tax & 5 prepayment evidence datasets verified"
    );

    // -------------------------------------------------------------------------
    // 3. Payables: Supplier Prepayment Advances (MYR & USD, FX, rounding, reversals)
    // -------------------------------------------------------------------------
    let local_vendor = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "SUPP-LOCAL",
        "Valley Metals Sdn Bhd",
    )
    .await?;
    let import_vendor = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "SUPP-IMP",
        "Global Components Ltd",
    )
    .await?;

    // 3a. Book-currency MYR supplier advance (no bill required!)
    let myr_adv = payables
        .record_prepayment(
            db,
            &manager,
            COMPANY,
            &ApNewPrepayment {
                vendor_id: local_vendor,
                payment_date: date(2026, 1, 12),
                amount: myr("800.00"),
                currency_code: None,
                exchange_rate: None,
                paid_from_account_id: cash,
                prepayment_account_id: None,
                reference: Some("ADV-MYR-01".into()),
                description: Some("Local raw material advance".into()),
            },
        )
        .await?;
    assert_eq!(myr_adv.currency_code, "MYR");
    assert_eq!(myr_adv.status, "open");
    assert_eq!(myr_adv.remaining_amount, myr("800.00"));
    assert_eq!(myr_adv.prepayment_account_id, supp_advance_acct);

    let ap_sum1 = payables
        .open_prepayment_summary(db, &manager, COMPANY, None, None, None)
        .await?;
    let ap_open_count1: i64 = ap_sum1.parties.iter().map(|p| p.open_count).sum();
    assert_eq!(ap_open_count1, 1);
    assert_eq!(ap_sum1.total_functional_remaining, myr("800.00"));

    // Create & post MYR bill (800 MYR) and allocate MYR advance in two steps (300 + 500)
    let myr_bill_draft = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &ApNewDocument {
                vendor_id: Some(local_vendor),
                party_document_number: Some("VB-MYR-001".into()),
                document_date: date(2026, 1, 15),
                due_date: Some(date(2026, 2, 14)),
                description: Some("Raw materials".into()),
                currency_code: None,
                exchange_rate: None,
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Steel sheet".into(),
                    account_id: expense_acct,
                    amount: myr("800.00"),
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
    let myr_bill = approve_and_post(
        db,
        &payables,
        &approver,
        &manager,
        COMPANY,
        myr_bill_draft.id,
    )
    .await?;

    let (_ap_a1, myr_adv_mid) = payables
        .allocate_prepayment(
            db,
            &manager,
            COMPANY,
            myr_adv.id,
            &ApNewAlloc {
                allocation_date: date(2026, 1, 16),
                reference: Some("AP-ALLOC-1".into()),
                description: None,
                allocations: vec![ApAllocLine {
                    document_id: myr_bill.id,
                    amount: myr("300.00"),
                }],
            },
        )
        .await?;
    assert_eq!(myr_adv_mid.status, "partially_allocated");
    assert_eq!(myr_adv_mid.remaining_amount, myr("500.00"));
    assert_eq!(
        payables
            .get_document(db, &manager, COMPANY, myr_bill.id)
            .await?
            .outstanding,
        Some(myr("500.00"))
    );

    // Reversing advance while active allocation exists -> refused!
    let bad_rev_adv = payables
        .reverse_prepayment(
            db,
            &manager,
            COMPANY,
            myr_adv.id,
            date(2026, 1, 17),
            "Should fail while allocated",
        )
        .await;
    assert!(matches!(bad_rev_adv, Err(PayablesError::Invalid(_))));

    let (_ap_a2, myr_adv_done) = payables
        .allocate_prepayment(
            db,
            &manager,
            COMPANY,
            myr_adv.id,
            &ApNewAlloc {
                allocation_date: date(2026, 1, 18),
                reference: Some("AP-ALLOC-2".into()),
                description: None,
                allocations: vec![ApAllocLine {
                    document_id: myr_bill.id,
                    amount: myr("500.00"),
                }],
            },
        )
        .await?;
    assert_eq!(myr_adv_done.status, "allocated");
    assert_eq!(myr_adv_done.remaining_amount, myr("0.00"));
    assert_eq!(
        payables
            .get_document(db, &manager, COMPANY, myr_bill.id)
            .await?
            .outstanding,
        Some(myr("0.00"))
    );
    println!("PASS: MYR supplier advance recorded, partially and fully allocated");

    // 3b. Multi-currency USD supplier advance via reviewed agent contract (PageContracts)
    let usd_adv_res = write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "finance/payables.pages",
        "save_advance",
        "finance.payables.prepayment.record",
        json!({
            "company_id": COMPANY,
            "vendor_id": import_vendor,
            "payment_date": "2026-01-10",
            "currency_code": "USD",
            "amount": "1000.00",
            "paid_from_account_id": cash,
            "reference": "ADV-USD-01",
            "description": "Import supplier advance"
        }),
    )
    .await?;
    let usd_adv_id = usd_adv_res["result"]["record"]["id"]
        .as_i64()
        .expect("usd advance id");
    let usd_adv = payables
        .get_prepayment(db, &manager, COMPANY, usd_adv_id)
        .await?;
    assert_eq!(usd_adv.currency_code, "USD");
    assert_eq!(usd_adv.exchange_rate, dec("4.50"));
    assert_eq!(usd_adv.functional_amount, myr("4500.00"));

    // Post two USD bills: Bill A (400 USD @ 4.60 = 1840 MYR -> FX Gain +40.00) and Bill B (600 USD @ 4.40 = 2640 MYR -> FX Loss -60.00)
    let usd_bill_a_draft = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &ApNewDocument {
                vendor_id: Some(import_vendor),
                party_document_number: Some("IMP-USD-A".into()),
                document_date: date(2026, 2, 1),
                due_date: Some(date(2026, 3, 3)),
                description: Some("Imported components lot A".into()),
                currency_code: Some("USD".into()),
                exchange_rate: Some(dec("4.60")),
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Parts lot A".into(),
                    account_id: expense_acct,
                    amount: usd("400.00"),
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
    let usd_bill_a = approve_and_post(
        db,
        &payables,
        &approver,
        &manager,
        COMPANY,
        usd_bill_a_draft.id,
    )
    .await?;
    assert_eq!(usd_bill_a.functional_total, myr("1840.00"));

    let usd_bill_b_draft = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &ApNewDocument {
                vendor_id: Some(import_vendor),
                party_document_number: Some("IMP-USD-B".into()),
                document_date: date(2026, 1, 20),
                due_date: Some(date(2026, 2, 19)),
                description: Some("Imported components lot B".into()),
                currency_code: Some("USD".into()),
                exchange_rate: Some(dec("4.40")),
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Parts lot B".into(),
                    account_id: expense_acct,
                    amount: usd("600.00"),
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
    let usd_bill_b = approve_and_post(
        db,
        &payables,
        &approver,
        &manager,
        COMPANY,
        usd_bill_b_draft.id,
    )
    .await?;
    assert_eq!(usd_bill_b.functional_total, myr("2640.00"));

    // Cross-currency refusal
    let cross_cur_ap = payables
        .allocate_prepayment(
            db,
            &manager,
            COMPANY,
            usd_adv_id,
            &ApNewAlloc {
                allocation_date: date(2026, 2, 2),
                reference: None,
                description: None,
                allocations: vec![ApAllocLine {
                    document_id: myr_bill.id,
                    amount: usd("100.00"),
                }],
            },
        )
        .await;
    assert!(matches!(cross_cur_ap, Err(PayablesError::Invalid(_))));

    // Allocate 400 USD to Bill A via agent contract -> FX Gain = 1840 - 1800 = +40.00 MYR
    let _ = write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "finance/payables.pages",
        "save_advance_allocation",
        "finance.payables.prepayment.allocate",
        json!({
            "company_id": COMPANY,
            "prepayment_id": usd_adv_id,
            "allocation_date": "2026-02-02",
            "reference": "AP-USD-A",
            "allocations": [{"document_id": usd_bill_a.id, "amount": "400.00"}]
        }),
    )
    .await?;
    let usd_adv_mid = payables
        .get_prepayment(db, &manager, COMPANY, usd_adv_id)
        .await?;
    assert_eq!(usd_adv_mid.remaining_amount, usd("600.00"));
    assert_eq!(usd_adv_mid.functional_remaining_amount, myr("2700.00"));
    assert_eq!(
        usd_adv_mid.allocations[0].realized_fx_gain_loss,
        myr("40.00")
    );

    // Allocate remaining 600 USD to Bill B -> FX Loss = 2640 - 2700 = -60.00 MYR
    let (_ap_b, usd_adv_done) = payables
        .allocate_prepayment(
            db,
            &manager,
            COMPANY,
            usd_adv_id,
            &ApNewAlloc {
                allocation_date: date(2026, 2, 5),
                reference: Some("AP-USD-B".into()),
                description: None,
                allocations: vec![ApAllocLine {
                    document_id: usd_bill_b.id,
                    amount: usd("600.00"),
                }],
            },
        )
        .await?;
    assert_eq!(usd_adv_done.status, "allocated");
    assert_eq!(usd_adv_done.remaining_amount, usd("0.00"));
    assert_eq!(usd_adv_done.functional_remaining_amount, myr("0.00"));
    assert_eq!(
        usd_adv_done.allocations[1].realized_fx_gain_loss,
        myr("-60.00")
    );
    println!(
        "PASS: USD supplier advance realized FX gain (+40.00 MYR) and loss (-60.00 MYR) verified"
    );

    // 3c. Rounding clearance proof: 100.00 USD @ 4.3333 split 33.33 + 33.33 + 33.34
    let rnd_adv = payables
        .record_prepayment(
            db,
            &manager,
            COMPANY,
            &ApNewPrepayment {
                vendor_id: import_vendor,
                payment_date: date(2026, 3, 1),
                amount: usd("100.00"),
                currency_code: Some("USD".into()),
                exchange_rate: None,
                paid_from_account_id: cash,
                prepayment_account_id: None,
                reference: Some("ADV-RND".into()),
                description: None,
            },
        )
        .await?;
    assert_eq!(rnd_adv.functional_amount, myr("433.33"));
    let rnd_bill_draft = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &ApNewDocument {
                vendor_id: Some(import_vendor),
                party_document_number: Some("IMP-RND".into()),
                document_date: date(2026, 3, 1),
                due_date: Some(date(2026, 3, 31)),
                description: Some("Rounding bill".into()),
                currency_code: Some("USD".into()),
                exchange_rate: None,
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Parts".into(),
                    account_id: expense_acct,
                    amount: usd("100.00"),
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
    let rnd_bill = approve_and_post(
        db,
        &payables,
        &approver,
        &manager,
        COMPANY,
        rnd_bill_draft.id,
    )
    .await?;
    for part in ["33.33", "33.33", "33.34"] {
        payables
            .allocate_prepayment(
                db,
                &manager,
                COMPANY,
                rnd_adv.id,
                &ApNewAlloc {
                    allocation_date: date(2026, 3, 2),
                    reference: None,
                    description: None,
                    allocations: vec![ApAllocLine {
                        document_id: rnd_bill.id,
                        amount: usd(part),
                    }],
                },
            )
            .await?;
    }
    let rnd_adv_done = payables
        .get_prepayment(db, &manager, COMPANY, rnd_adv.id)
        .await?;
    assert_eq!(rnd_adv_done.remaining_amount, usd("0.00"));
    assert_eq!(rnd_adv_done.functional_remaining_amount, myr("0.00"));
    assert_eq!(
        payables
            .get_document(db, &manager, COMPANY, rnd_bill.id)
            .await?
            .outstanding,
        Some(usd("0.00"))
    );
    println!(
        "PASS: USD supplier advance 3-way rounding clearance leaves exact 0.00 in both currencies"
    );

    // 3d. Reversal of allocation and advance via agent contracts
    let rev_adv = payables
        .record_prepayment(
            db,
            &manager,
            COMPANY,
            &ApNewPrepayment {
                vendor_id: import_vendor,
                payment_date: date(2026, 3, 5),
                amount: usd("200.00"),
                currency_code: Some("USD".into()),
                exchange_rate: None,
                paid_from_account_id: cash,
                prepayment_account_id: None,
                reference: Some("ADV-REV".into()),
                description: None,
            },
        )
        .await?;
    let rev_bill_draft = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &ApNewDocument {
                vendor_id: Some(import_vendor),
                party_document_number: Some("IMP-REV".into()),
                document_date: date(2026, 3, 5),
                due_date: Some(date(2026, 4, 4)),
                description: Some("Reversal check bill".into()),
                currency_code: Some("USD".into()),
                exchange_rate: None,
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Parts".into(),
                    account_id: expense_acct,
                    amount: usd("200.00"),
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
    let rev_bill = approve_and_post(
        db,
        &payables,
        &approver,
        &manager,
        COMPANY,
        rev_bill_draft.id,
    )
    .await?;
    let (ap_rev_alloc, _) = payables
        .allocate_prepayment(
            db,
            &manager,
            COMPANY,
            rev_adv.id,
            &ApNewAlloc {
                allocation_date: date(2026, 3, 6),
                reference: None,
                description: None,
                allocations: vec![ApAllocLine {
                    document_id: rev_bill.id,
                    amount: usd("200.00"),
                }],
            },
        )
        .await?;
    let _ = write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "finance/payables.pages",
        "reverse_advance_allocation",
        "finance.payables.prepayment.allocation.reverse",
        json!({
            "company_id": COMPANY,
            "allocation_id": ap_rev_alloc.id,
            "reversal_date": "2026-03-07",
            "reason": "Allocated to wrong bill"
        }),
    )
    .await?;
    let restored_adv = payables
        .get_prepayment(db, &manager, COMPANY, rev_adv.id)
        .await?;
    assert_eq!(restored_adv.status, "open");
    assert_eq!(restored_adv.remaining_amount, usd("200.00"));
    assert_eq!(
        payables
            .get_document(db, &manager, COMPANY, rev_bill.id)
            .await?
            .outstanding,
        Some(usd("200.00"))
    );

    let _ = write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "finance/payables.pages",
        "reverse_advance",
        "finance.payables.prepayment.reverse",
        json!({
            "company_id": COMPANY,
            "prepayment_id": rev_adv.id,
            "reversal_date": "2026-03-08",
            "reason": "Cancelled supplier order"
        }),
    )
    .await?;
    let reversed_adv = payables
        .get_prepayment(db, &manager, COMPANY, rev_adv.id)
        .await?;
    assert_eq!(reversed_adv.status, "reversed");
    assert_eq!(reversed_adv.remaining_amount, usd("0.00"));
    println!("PASS: supplier advance allocation reversal & advance reversal verified");

    // Seed one open USD advance for browser verification
    let open_usd_adv = payables
        .record_prepayment(
            db,
            &manager,
            COMPANY,
            &ApNewPrepayment {
                vendor_id: import_vendor,
                payment_date: date(2026, 3, 10),
                amount: usd("600.00"),
                currency_code: Some("USD".into()),
                exchange_rate: None,
                paid_from_account_id: cash,
                prepayment_account_id: None,
                reference: Some("ADV-OPEN-USD".into()),
                description: Some("Open import supplier advance awaiting shipment".into()),
            },
        )
        .await?;
    let ap_list = payables
        .page_prepayments(db, &manager, COMPANY, &ApPrepQuery::default())
        .await?;
    assert!(ap_list.total >= 5);
    let ar_list = receivables
        .page_prepayments(db, &manager, COMPANY, &ArPrepQuery::default())
        .await?;
    assert!(ar_list.total >= 5);
    let registry = services.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?;
    for names in [None, Some(false)] {
        let mut input = json!({"company_id":COMPANY,"search":local_customer.name});
        if let Some(names) = names {
            input["names"] = json!(names);
        }
        let found = registry
            .read(db, &manager, "finance.receivables.prepayment.list", &input)
            .await?;
        let first = &found["result"]["records"][0];
        assert_eq!(first["customer_id"], local_customer.id);
        assert_eq!(
            first.get("customer_name"),
            names.is_none().then(|| json!(local_customer.name)).as_ref()
        );
        assert_eq!(
            first.get("customer_code"),
            names.is_none().then(|| json!(local_customer.code)).as_ref()
        );
    }

    let ap_tie = payables
        .tie_out_control_accounts(db, &manager, COMPANY, date(2026, 3, 31), &ApPins::default())
        .await?;
    assert!(
        ap_tie.tied_out,
        "AP control accounts must tie out: {ap_tie:?}"
    );
    let _ap_aging = payables
        .aged_payables(
            db,
            &manager,
            COMPANY,
            date(2026, 3, 31),
            &AgingQuery::default(),
        )
        .await?;
    for ds in [
        "prepayment",
        "prepayment_reversal",
        "prepayment_allocation",
        "prepayment_allocation_line",
        "prepayment_allocation_reversal",
    ] {
        let page = payables
            .evidence_page(db, &manager, COMPANY, ds, Some(100), None)
            .await?;
        assert!(
            !page.rows.is_empty(),
            "Payables evidence {ds} must have rows"
        );
    }
    println!("PASS: Payables tie-out, aging & 5 prepayment evidence datasets verified");

    // -------------------------------------------------------------------------
    // 4. Verify ledger trial balance for Customer Deposits & Supplier Advances
    //    matches open_prepayment_summary to the exact cent!
    // -------------------------------------------------------------------------
    let ar_open = receivables
        .open_prepayment_summary(db, &manager, COMPANY, None, None, None)
        .await?;
    let ap_open = payables
        .open_prepayment_summary(db, &manager, COMPANY, None, None, None)
        .await?;
    assert_eq!(ar_open.parties.iter().map(|p| p.open_count).sum::<i64>(), 1);
    assert_eq!(
        ar_open.total_functional_remaining,
        Some(open_usd_dep.functional_amount)
    );
    assert_eq!(ap_open.parties.iter().map(|p| p.open_count).sum::<i64>(), 1);
    assert_eq!(
        ap_open.total_functional_remaining,
        open_usd_adv.functional_amount
    );

    let tb = ledger
        .trial_balance(db, &manager, COMPANY, date(2026, 3, 31), None)
        .await?;
    let cust_dep_bal = tb
        .rows
        .iter()
        .find(|r| r.account.id == cust_deposit_acct)
        .map(|r| r.credits - r.debits)
        .unwrap_or(Money::ZERO);
    let supp_adv_bal = tb
        .rows
        .iter()
        .find(|r| r.account.id == supp_advance_acct)
        .map(|r| r.debits - r.credits)
        .unwrap_or(Money::ZERO);
    assert_eq!(
        Some(cust_dep_bal),
        ar_open.total_functional_remaining,
        "Customer deposits GL balance must equal open customer deposits summary"
    );
    assert_eq!(
        supp_adv_bal, ap_open.total_functional_remaining,
        "Supplier advances GL balance must equal open supplier advances summary"
    );
    println!(
        "PASS: GL Customer Deposits ({}) & Supplier Advances ({}) tie exactly to open prepayment summaries",
        cust_dep_bal, supp_adv_bal
    );

    // -------------------------------------------------------------------------
    // 5. Deposits held, application history and the two routes to apply them
    // -------------------------------------------------------------------------
    let ar_pages = "finance/receivables.pages";
    let ap_pages = "finance/payables.pages";
    let record = |id: i64| HashMap::from([("id".into(), id.to_string())]);
    for (key, document) in [
        ("finance.receivables.document.get", rev_inv.id),
        ("finance.payables.document.get", rev_bill.id),
    ] {
        for (day, reversed) in [("2026-03-06", false), ("2026-03-07", true)] {
            let read = registry
                .read(
                    db,
                    &manager,
                    key,
                    &json!({"company_id":COMPANY,"document_id":document,"as_of":day}),
                )
                .await?;
            assert_eq!(
                read["result"]["prepayment_allocations"][0]["reversed"],
                reversed
            );
        }
    }
    let invoice = render_page(
        db,
        services,
        &manager,
        ar_pages,
        "invoice",
        record(rev_inv.id),
        HashMap::new(),
    )
    .await?;
    assert!(invoice.contains(&format!("Deposit {}", rev_dep.prepayment_reference)));
    assert!(invoice.contains("Apply to this invoice"));
    let bill = render_page(
        db,
        services,
        &manager,
        ap_pages,
        "bill",
        record(rev_bill.id),
        HashMap::new(),
    )
    .await?;
    assert!(bill.contains(&format!("Advance #{}", rev_adv.prepayment_number)));
    assert!(bill.contains("Use it on this bill"));
    let payment = render_page(
        db,
        services,
        &manager,
        ap_pages,
        "payment_new",
        HashMap::new(),
        HashMap::from([("bill".into(), rev_bill.id.to_string())]),
    )
    .await?;
    assert!(payment.contains("Use it on this bill"));
    for (pages, op, id, key, doc, amount) in [
        (
            ar_pages,
            "deposit",
            open_usd_dep.id,
            "invoice",
            rev_inv.id,
            "250.00",
        ),
        (
            ap_pages,
            "advance",
            open_usd_adv.id,
            "bill",
            rev_bill.id,
            "200.00",
        ),
    ] {
        let dialog = render_page(
            db,
            services,
            &manager,
            pages,
            op,
            record(id),
            HashMap::from([
                ("do".into(), "allocate".into()),
                (key.into(), doc.to_string()),
            ]),
        )
        .await?;
        assert!(dialog.contains(&format!(r#"value="{amount}""#)));
    }
    let aging = registry
        .read(
            db,
            &manager,
            "finance.receivables.aging.get",
            &json!({"company_id":COMPANY,"as_of":"2026-03-31"}),
        )
        .await?;
    let held = &aging["result"]["deposits_held"][export_customer.id.to_string()];
    assert_eq!(
        serde_json::from_value::<rust_decimal::Decimal>(held.clone())?,
        cust_dep_bal.amount()
    );
    let ar_settings_html = render_page(
        db,
        services,
        &manager,
        "finance/receivables.pages",
        "settings",
        HashMap::new(),
        HashMap::new(),
    )
    .await?;
    assert!(ar_settings_html.contains("Customer deposit account"));

    let ar_deposits_html = render_page(
        db,
        services,
        &manager,
        "finance/receivables.pages",
        "receipts",
        HashMap::new(),
        HashMap::from([("tab".into(), "deposits".into())]),
    )
    .await?;
    assert!(ar_deposits_html.contains("Customer deposits"));
    assert!(ar_deposits_html.contains(&open_usd_dep.prepayment_reference));
    assert!(ar_deposits_html.contains("Pacific Distributors Inc"));

    let ar_deposit_detail_html = render_page(
        db,
        services,
        &manager,
        "finance/receivables.pages",
        "deposit",
        HashMap::from([("id".into(), open_usd_dep.id.to_string())]),
        HashMap::new(),
    )
    .await?;
    assert!(ar_deposit_detail_html.contains("Apply to invoices"));

    let ap_setup_html = render_page(
        db,
        services,
        &manager,
        "finance/payables.pages",
        "setup",
        HashMap::new(),
        HashMap::new(),
    )
    .await?;
    assert!(ap_setup_html.contains("Supplier advance account"));

    let ap_advances_html = render_page(
        db,
        services,
        &manager,
        "finance/payables.pages",
        "payments",
        HashMap::new(),
        HashMap::from([("tab".into(), "advances".into())]),
    )
    .await?;
    assert!(ap_advances_html.contains("Supplier advances"));
    assert!(ap_advances_html.contains("payables-advances-pagination"));
    assert!(ap_advances_html.contains(&format!("#{}", open_usd_adv.prepayment_number)));
    assert!(ap_advances_html.contains("Global Components Ltd"));

    let ap_advance_detail_html = render_page(
        db,
        services,
        &manager,
        "finance/payables.pages",
        "advance",
        HashMap::from([("id".into(), open_usd_adv.id.to_string())]),
        HashMap::new(),
    )
    .await?;
    assert!(ap_advance_detail_html.contains("Apply to bills"));
    println!(
        "PASS: Prepayment histories, balances and dialogs (open AR deposit={}, open AP advance={})",
        open_usd_dep.id, open_usd_adv.id
    );

    if serve {
        let bind = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:4387".into());
        println!(
            "Serving prepayments on http://{bind} (PID {}; manager@example.test / {PASSWORD}; open_ar_deposit={}; open_ap_advance={})",
            std::process::id(),
            open_usd_dep.id,
            open_usd_adv.id,
        );
        let listener = tokio::net::TcpListener::bind(&bind).await?;
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
