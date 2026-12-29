//! End-to-end disposable walkthrough proof for multi-currency Finance Payables:
//! - Foreign-currency bills (USD 2 dp, JPY 0 dp) with Ledger spot rate lookup
//!   and explicit rate override (including multi-line rounding residual)
//! - Foreign-currency debit note inheriting bill currency/rate + mismatch refusal
//! - FX 3-way PO / goods-receipt / bill match (and currency-mismatch hold when
//!   order source is mounted; unavailable refusal when Finance boots alone)
//! - Partial and full foreign-currency payments at different settlement rates
//!   posting exact realized FX gain and realized FX loss (clearing AP control to
//!   exact 0.00 in both currencies), plus payment reversal restoring balances
//! - Single-currency foreign payment batches (JPY 0 dp and USD 2 dp), CSV export,
//!   confirmation, and mixed-currency batch refusal
//! - Staged 17-column FX opening AP import (USD + JPY bills reconciling in MYR)
//!   and subsequent settlement posting realized FX
//! - Refusals for missing FX accounts, invalid rates, mismatched currencies
//! - Aging report, control-account tie-out, auditor evidence, agent contracts,
//!   live UI page checks, and `--serve` mode for browser verification.
use bilibi_agent_api::{
    page::PageContracts,
    plans::{PlannedOperation, Plans},
};
use bilibi_finance_ledger::{
    AccountType, Ledger, NewAccount, NewExchangeRate, NewExchangeRateType,
};
use bilibi_finance_payables::{
    AllocationInput, BalancePins, DocumentLineInput, NewDocument, NewPayment, NewTaxCode, Payables,
    PayablesError, Settings, SettingsInput, TaxCodeDetails,
};
use bilibi_finance_walkthrough_fixture::{
    install,
    multi_currency_payables::{
        approve_and_post, dec, jpy, myr, prove_fx_bill_and_debit_note_forms,
        prove_fx_bill_refusals, prove_fx_opening_import, prove_fx_payment_batches,
        prove_reports_and_pages, setup_desks_and_storage, usd, write_contract, Outcome,
    },
    payment_batches::Browser,
    without_step_up, COMPANY, PASSWORD,
};
use jiff::civil::date;
use serde_json::json;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();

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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4385".into());
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_database::seeds::run(db, &modules, app.services.catalog()?, &app.services).await?;
    without_step_up(&app.services)?;
    let services = &app.services;
    let installed = install(db, services).await?;

    let (manager, approver, manager_token) = setup_desks_and_storage(db, services).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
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
    let payable_acct = acc("2000");
    let tax_acct = acc("2100");
    let expense = acc("5000");

    // Create Realized FX Gain (Income) and Realized FX Loss (Expense) accounts.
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

    // Configure Payables initially WITHOUT FX accounts to prove refusal when realized FX arises.
    payables
        .put_settings(
            db,
            &manager,
            COMPANY,
            &SettingsInput {
                settings: Settings {
                    payable_account_id: payable_acct,
                    quantity_tolerance: None,
                    price_tolerance: None,
                    realized_fx_gain_account_id: None,
                    realized_fx_loss_account_id: None,
                    supplier_advance_account_id: None,
                },
                reason: Some("Multi-currency walkthrough initial setup".into()),
            },
        )
        .await?;

    let tax_code = payables
        .create_tax_code(
            db,
            &manager,
            COMPANY,
            &NewTaxCode {
                code: "TX6".into(),
                details: TaxCodeDetails {
                    name: "Input tax 6%".into(),
                    rate: "6".into(),
                    account_id: tax_acct,
                    active: true,
                    reason: None,
                },
            },
        )
        .await?;

    // Seed spot rate type and dated spot rates in Ledger.
    ledger
        .create_exchange_rate_type(
            db,
            &manager,
            COMPANY,
            &NewExchangeRateType::new("spot", "Spot").described("Daily spot rate"),
        )
        .await?;
    for (from_cur, day, rate_text) in [
        ("USD", date(2026, 3, 1), "4.5000"),
        ("USD", date(2026, 3, 10), "4.4000"),
        ("USD", date(2026, 3, 20), "4.6500"),
        ("JPY", date(2026, 3, 1), "0.0300"),
        ("JPY", date(2026, 3, 15), "0.0290"),
        ("SGD", date(2026, 3, 1), "3.3500"),
    ] {
        ledger
            .record_exchange_rate(
                db,
                &manager,
                COMPANY,
                &NewExchangeRate {
                    rate_type: "spot".into(),
                    from_currency: from_cur.into(),
                    to_currency: "MYR".into(),
                    effective_date: day,
                    rate: dec(rate_text),
                    source: Some("Reference rate".into()),
                    note: None,
                },
            )
            .await?;
    }

    let usd_vendor = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "fx-sup-usd",
        "Pacific Components Inc",
    )
    .await?;
    let jpy_vendor = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "fx-sup-jpy",
        "Osaka Precision Ltd",
    )
    .await?;

    // --- Scenario 1: Validation refusals on foreign bills ---
    prove_fx_bill_refusals(
        db, &payables, &manager, COMPANY, usd_vendor, jpy_vendor, expense,
    )
    .await?;

    // --- Scenario 2: Post USD bill (spot lookup), USD bill (explicit rate + rounding residual), JPY 0-dp bill, and USD debit note ---
    // USD Bill #1: 1,000.00 USD + 6% tax (60.00 USD) = 1,060.00 USD @ spot 4.50 -> 4,770.00 MYR.
    let usd_bill1 = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &NewDocument {
                vendor_id: Some(usd_vendor),
                party_document_number: Some("USD-INV-1001".into()),
                document_date: date(2026, 3, 2),
                due_date: Some(date(2026, 4, 1)),
                currency_code: Some("USD".into()),
                exchange_rate: None,
                description: Some("USD hardware with 6% input tax".into()),
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Server components".into(),
                    account_id: expense,
                    amount: usd("1000.00"),
                    tax_code_id: Some(tax_code.id),
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,

                    dimensions: Vec::new(),
                }],
                tax_lines: None,
            },
        )
        .await?;
    let usd_bill1 =
        approve_and_post(db, &payables, &approver, &manager, COMPANY, usd_bill1.id).await?;
    assert_eq!(usd_bill1.currency_code, "USD");
    assert_eq!(usd_bill1.book_currency_code, "MYR");
    assert_eq!(usd_bill1.exchange_rate, dec("4.5000"));
    assert_eq!(usd_bill1.total, usd("1060.00"));
    assert_eq!(usd_bill1.functional_total, myr("4770.00"));
    let bill1_entry = ledger
        .get_entry(db, &manager, COMPANY, usd_bill1.entry_id.unwrap())
        .await?;
    assert!(bill1_entry
        .lines
        .iter()
        .all(|l| l.transaction_currency_code == "USD"));

    // USD Bill #2: Explicit override rate 4.5555 with 3 lines (33.33 + 33.33 + 33.34 = 100.00 USD -> 455.55 MYR).
    // Line conversions: 151.83 + 151.83 + 151.88 = 455.54 MYR -> +0.01 MYR rounding residual handled automatically!
    let usd_bill2 = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &NewDocument {
                vendor_id: Some(usd_vendor),
                party_document_number: Some("USD-INV-1002".into()),
                document_date: date(2026, 3, 3),
                due_date: Some(date(2026, 4, 2)),
                currency_code: Some("USD".into()),
                exchange_rate: Some(dec("4.5555")),
                description: Some("Explicit rate override with multi-line rounding".into()),
                lines: vec![
                    DocumentLineInput {
                        tariff_code: None,
                        description: "Batch A".into(),
                        account_id: expense,
                        amount: usd("33.33"),
                        tax_code_id: None,
                        external_order_line_id: None,
                        order_line_id: None,
                        quantity: None,

                        dimensions: Vec::new(),
                    },
                    DocumentLineInput {
                        tariff_code: None,
                        description: "Batch B".into(),
                        account_id: expense,
                        amount: usd("33.33"),
                        tax_code_id: None,
                        external_order_line_id: None,
                        order_line_id: None,
                        quantity: None,

                        dimensions: Vec::new(),
                    },
                    DocumentLineInput {
                        tariff_code: None,
                        description: "Batch C".into(),
                        account_id: expense,
                        amount: usd("33.34"),
                        tax_code_id: None,
                        external_order_line_id: None,
                        order_line_id: None,
                        quantity: None,

                        dimensions: Vec::new(),
                    },
                ],
                tax_lines: None,
            },
        )
        .await?;
    let usd_bill2 =
        approve_and_post(db, &payables, &approver, &manager, COMPANY, usd_bill2.id).await?;
    assert_eq!(usd_bill2.exchange_rate, dec("4.5555"));
    assert_eq!(usd_bill2.functional_total, myr("455.55"));

    // JPY Bill #1: Zero-decimal currency 150,000 JPY @ spot 0.0300 -> 4,500.00 MYR.
    let jpy_bill1 = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &NewDocument {
                vendor_id: Some(jpy_vendor),
                party_document_number: Some("JPY-INV-2001".into()),
                document_date: date(2026, 3, 4),
                due_date: Some(date(2026, 4, 3)),
                currency_code: Some("JPY".into()),
                exchange_rate: None,
                description: Some("Precision tools in JPY".into()),
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Machining parts".into(),
                    account_id: expense,
                    amount: jpy("150000"),
                    tax_code_id: None,
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,

                    dimensions: Vec::new(),
                }],
                tax_lines: None,
            },
        )
        .await?;
    let jpy_bill1 =
        approve_and_post(db, &payables, &approver, &manager, COMPANY, jpy_bill1.id).await?;
    assert_eq!(jpy_bill1.currency_code, "JPY");
    assert_eq!(jpy_bill1.total, jpy("150000"));
    assert_eq!(jpy_bill1.functional_total, myr("4500.00"));

    // Debit note in wrong currency refused.
    let wrong_dn_cur = payables
        .create_debit_note(
            db,
            &manager,
            COMPANY,
            usd_bill1.id,
            &NewDocument {
                vendor_id: None,
                party_document_number: Some("DN-WRONG-CUR".into()),
                document_date: date(2026, 3, 5),
                due_date: None,
                currency_code: Some("SGD".into()),
                exchange_rate: None,
                description: None,
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Mismatch".into(),
                    account_id: expense,
                    amount: usd("10.00"),
                    tax_code_id: None,
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,

                    dimensions: Vec::new(),
                }],
                tax_lines: None,
            },
        )
        .await;
    assert!(matches!(wrong_dn_cur, Err(PayablesError::Invalid(_))));

    // Debit note with mismatched explicit exchange rate refused (names the bill's rate).
    let wrong_dn_rate = payables
        .create_debit_note(
            db,
            &manager,
            COMPANY,
            usd_bill1.id,
            &NewDocument {
                vendor_id: None,
                party_document_number: Some("DN-WRONG-RATE".into()),
                document_date: date(2026, 3, 5),
                due_date: None,
                currency_code: Some("USD".into()),
                exchange_rate: Some(dec("4.60")),
                description: None,
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Rate mismatch".into(),
                    account_id: expense,
                    amount: usd("10.00"),
                    tax_code_id: None,
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,
                    dimensions: Vec::new(),
                }],
                tax_lines: None,
            },
        )
        .await;
    match wrong_dn_rate {
        Err(PayablesError::Invalid(errs)) => {
            assert!(
                errs.iter()
                    .any(|e| e.field == "exchange_rate" && e.message.contains("4.5")),
                "expected exchange_rate refusal naming 4.5, got {errs:?}"
            );
        }
        other => panic!("expected exchange_rate mismatch refusal, got {other:?}"),
    }

    // USD Debit Note against USD Bill #1: reduces by 60.00 USD -> inherits USD & 4.50 -> 270.00 MYR.
    let usd_dn = payables
        .create_debit_note(
            db,
            &manager,
            COMPANY,
            usd_bill1.id,
            &NewDocument {
                vendor_id: None,
                party_document_number: Some("USD-DN-1001".into()),
                document_date: date(2026, 3, 5),
                due_date: None,
                currency_code: None,
                exchange_rate: None,
                description: Some("Damaged unit credit".into()),
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Return allowance".into(),
                    account_id: expense,
                    amount: usd("60.00"),
                    tax_code_id: None,
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,

                    dimensions: Vec::new(),
                }],
                tax_lines: None,
            },
        )
        .await?;
    let usd_dn = approve_and_post(db, &payables, &approver, &manager, COMPANY, usd_dn.id).await?;
    assert_eq!(usd_dn.currency_code, "USD");
    assert_eq!(usd_dn.exchange_rate, dec("4.5000"));
    assert_eq!(usd_dn.functional_total, myr("270.00"));
    let usd_bill1_after_dn = payables
        .get_document(db, &manager, COMPANY, usd_bill1.id)
        .await?;
    assert_eq!(usd_bill1_after_dn.outstanding, Some(usd("1000.00")));
    assert_eq!(
        usd_bill1_after_dn.functional_outstanding,
        Some(myr("4500.00"))
    );
    println!("PASS: USD & JPY bills (spot lookup, explicit override, multi-line rounding) and inherited-currency debit note posted");

    // --- Scenario 3: FX 3-way match check ---
    // With Supply Chain unmounted (standalone Finance), a foreign bill naming an order line is refused.
    if !payables.order_source_available() {
        let no_src = payables
            .create_bill(
                db,
                &manager,
                COMPANY,
                &NewDocument {
                    vendor_id: Some(usd_vendor),
                    party_document_number: Some("USD-PO-UNAVAIL".into()),
                    document_date: date(2026, 3, 5),
                    due_date: None,
                    currency_code: Some("USD".into()),
                    exchange_rate: None,
                    description: None,
                    lines: vec![DocumentLineInput {
                        tariff_code: None,
                        description: "PO line".into(),
                        account_id: expense,
                        amount: usd("500.00"),
                        tax_code_id: None,
                        external_order_line_id: None,
                        order_line_id: Some(77001),
                        quantity: Some(dec("5")),

                        dimensions: Vec::new(),
                    }],
                    tax_lines: None,
                },
            )
            .await;
        assert!(matches!(no_src, Err(PayablesError::Invalid(_))));
        println!("PASS: FX 3-way match unavailable refusal verified (standalone Finance)");
    }

    // --- Scenario 4: Missing FX accounts refusal, then configure FX accounts via contract, then partial & full settlements + reversal ---
    // Submit payment of 400.00 USD on 2026-03-10 @ spot 4.40 (Realized FX Gain = +40.00 MYR) before FX accounts configured.
    let no_fx_submit = payables
        .submit_payment(
            db,
            &manager,
            COMPANY,
            &NewPayment {
                payment_date: date(2026, 3, 10),
                vendor_id: Some(usd_vendor),
                supplier_key: None,
                paid_from_account_id: cash,
                exchange_rate: None,
                reference: Some("FX-NO-ACCT".into()),
                description: None,
                allocations: vec![AllocationInput {
                    document_id: usd_bill1.id,
                    amount: usd("400.00"),
                }],
                already_paid: false,
            },
        )
        .await;
    assert!(matches!(
        no_fx_submit,
        Err(PayablesError::Invalid(ref errs))
            if errs.iter().any(|e| e.field == "realized_fx_gain_account_id")
    ));

    // Configure realized FX gain via PageContracts, then group two account
    // creations with realized FX loss settings in a single agent plan commit.
    write_contract(
        db,
        &contracts,
        &manager,
        &manager_token,
        "save_settings",
        "finance.payables.settings.put",
        json!({
            "company_id": COMPANY,
            "realized_fx_gain_account_id": fx_gain_acct,
            "reason": "Enable multi-currency gain account",
        }),
    )
    .await?;
    let live = app.security.guard(db, &manager_token).await?;
    let browser = Browser {
        app: &app,
        token: &manager_token,
    };
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let grouped_ops = vec![
        PlannedOperation {
            key: "finance.ledger.account.create".into(),
            input: json!({
                "company_id": COMPANY,
                "code": "5191",
                "name": "Grouped Expense 1",
                "account_type": "expense",
            }),
        },
        PlannedOperation {
            key: "finance.ledger.account.create".into(),
            input: json!({
                "company_id": COMPANY,
                "code": "5192",
                "name": "Grouped Expense 2",
                "account_type": "expense",
            }),
        },
        PlannedOperation {
            key: "finance.payables.settings.put".into(),
            input: json!({
                "company_id": COMPANY,
                "realized_fx_loss_account_id": fx_loss_acct,
                "reason": "Enable multi-currency settlements",
            }),
        },
    ];
    let grouped_preview = plans.preview(db, &browser, &grouped_ops).await?;
    assert_eq!(grouped_preview["valid"], true);
    let grouped_commit = plans.commit(db, &live, &browser, &grouped_ops).await?;
    assert_eq!(grouped_commit["results"].as_array().map_or(0, Vec::len), 3);
    let updated_settings = payables.get_settings(db, &manager, COMPANY).await?;
    assert_eq!(
        updated_settings.realized_fx_gain_account_id,
        Some(fx_gain_acct)
    );
    assert_eq!(
        updated_settings.realized_fx_loss_account_id,
        Some(fx_loss_acct)
    );

    // Partial settlement #1: 400.00 USD on 2026-03-10 @ spot 4.40 -> booking 1,800.00 MYR, cash 1,760.00 MYR, FX Gain +40.00 MYR.
    let req1 = payables
        .submit_payment(
            db,
            &manager,
            COMPANY,
            &NewPayment {
                payment_date: date(2026, 3, 10),
                vendor_id: Some(usd_vendor),
                supplier_key: None,
                paid_from_account_id: cash,
                exchange_rate: None,
                reference: Some("USD-PART-1".into()),
                description: Some("First partial USD payment (FX gain)".into()),
                allocations: vec![AllocationInput {
                    document_id: usd_bill1.id,
                    amount: usd("400.00"),
                }],
                already_paid: false,
            },
        )
        .await?;
    assert_eq!(req1.currency_code, "USD");
    assert_eq!(req1.exchange_rate, dec("4.4000"));
    assert_eq!(req1.functional_amount, myr("1760.00"));
    let pay1 = payables
        .approve_payment(db, &approver, COMPANY, req1.id)
        .await?;
    assert_eq!(pay1.realized_fx_gain_loss, myr("40.00"));
    assert_eq!(
        pay1.allocations[0].functional_booking_amount,
        Some(myr("1800.00"))
    );
    assert_eq!(
        pay1.allocations[0].functional_settlement_amount,
        Some(myr("1760.00"))
    );
    assert_eq!(
        pay1.allocations[0].realized_fx_gain_loss,
        Some(myr("40.00"))
    );
    let pay1_entry = ledger
        .get_entry(db, &manager, COMPANY, pay1.entry_id)
        .await?;
    assert!(pay1_entry.lines.iter().any(|l| {
        l.account_id == fx_gain_acct
            && l.credit == myr("40.00")
            && l.transaction_currency_code == "MYR"
    }));

    let mid_bill1 = payables
        .get_document(db, &manager, COMPANY, usd_bill1.id)
        .await?;
    assert_eq!(mid_bill1.outstanding, Some(usd("600.00")));
    assert_eq!(mid_bill1.functional_outstanding, Some(myr("2700.00")));

    // Final settlement #2: 600.00 USD on 2026-03-20 @ spot 4.65 -> booking 2,700.00 MYR, cash 2,790.00 MYR, FX Loss -90.00 MYR.
    let req2 = payables
        .submit_payment(
            db,
            &manager,
            COMPANY,
            &NewPayment {
                payment_date: date(2026, 3, 20),
                vendor_id: Some(usd_vendor),
                supplier_key: None,
                paid_from_account_id: cash,
                exchange_rate: None,
                reference: Some("USD-FINAL-2".into()),
                description: Some("Final USD settlement (FX loss)".into()),
                allocations: vec![AllocationInput {
                    document_id: usd_bill1.id,
                    amount: usd("600.00"),
                }],
                already_paid: false,
            },
        )
        .await?;
    let pay2 = payables
        .approve_payment(db, &approver, COMPANY, req2.id)
        .await?;
    assert_eq!(pay2.realized_fx_gain_loss, myr("-90.00"));
    let pay2_entry = ledger
        .get_entry(db, &manager, COMPANY, pay2.entry_id)
        .await?;
    assert!(pay2_entry.lines.iter().any(|l| {
        l.account_id == fx_loss_acct
            && l.debit == myr("90.00")
            && l.transaction_currency_code == "MYR"
    }));

    // Bill #1 is now 0.00 in BOTH transaction currency and functional currency!
    let settled_bill1 = payables
        .get_document(db, &manager, COMPANY, usd_bill1.id)
        .await?;
    assert_eq!(settled_bill1.outstanding, Some(usd("0.00")));
    assert_eq!(settled_bill1.functional_outstanding, Some(myr("0.00")));

    // Control account tie-out must have 0.00 difference!
    let tie = payables
        .tie_out_control_accounts(
            db,
            &manager,
            COMPANY,
            date(2026, 3, 31),
            &BalancePins::default(),
        )
        .await?;
    assert!(tie.tied_out, "AP control account must tie out: {tie:?}");

    // Reverse pay2 on 2026-03-21 -> restores bill #1 to 600.00 USD / 2,700.00 MYR and reverses FX loss!
    let rev2 = payables
        .reverse_payment(
            db,
            &approver,
            COMPANY,
            pay2.id,
            date(2026, 3, 21),
            Some("Bank transfer returned".into()),
        )
        .await?;
    assert_eq!(rev2.reverses_payment_id, Some(pay2.id));
    assert_eq!(rev2.realized_fx_gain_loss, myr("90.00"));
    let restored_bill1 = payables
        .get_document(db, &manager, COMPANY, usd_bill1.id)
        .await?;
    assert_eq!(restored_bill1.outstanding, Some(usd("600.00")));
    assert_eq!(restored_bill1.functional_outstanding, Some(myr("2700.00")));
    println!("PASS: partial & full USD settlements (realized FX gain +40.00 MYR, FX loss -90.00 MYR), control tie-out, and reversal");

    // Cross-currency payment allocation refusal (create an SGD bill for usd_vendor and try paying USD + SGD together).
    let sgd_bill = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &NewDocument {
                vendor_id: Some(usd_vendor),
                party_document_number: Some("SGD-INV-3001".into()),
                document_date: date(2026, 3, 5),
                due_date: Some(date(2026, 4, 4)),
                currency_code: Some("SGD".into()),
                exchange_rate: None,
                description: Some("SGD hosting fee".into()),
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Cloud hosting".into(),
                    account_id: expense,
                    amount: usd("200.00"),
                    tax_code_id: None,
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,

                    dimensions: Vec::new(),
                }],
                tax_lines: None,
            },
        )
        .await?;
    let sgd_bill =
        approve_and_post(db, &payables, &approver, &manager, COMPANY, sgd_bill.id).await?;
    let cross_cur = payables
        .submit_payment(
            db,
            &manager,
            COMPANY,
            &NewPayment {
                payment_date: date(2026, 3, 12),
                vendor_id: Some(usd_vendor),
                supplier_key: None,
                paid_from_account_id: cash,
                exchange_rate: None,
                reference: Some("CROSS-CUR".into()),
                description: None,
                allocations: vec![
                    AllocationInput {
                        document_id: usd_bill2.id,
                        amount: usd("100.00"),
                    },
                    AllocationInput {
                        document_id: sgd_bill.id,
                        amount: usd("200.00"),
                    },
                ],
                already_paid: false,
            },
        )
        .await;
    assert!(matches!(cross_cur, Err(PayablesError::Invalid(_))));
    println!("PASS: cross-currency payment allocation cleanly refused");

    // --- Scenario 5: Multi-currency payment batches (JPY 0-dp batch, USD 2-dp batch, mixed-currency refusal) ---
    prove_fx_payment_batches(
        db,
        &payables,
        &manager,
        &approver,
        COMPANY,
        cash,
        jpy_vendor,
        usd_vendor,
        jpy_bill1.id,
        usd_bill2.id,
    )
    .await?;

    // --- Scenario 6: Staged 17-column FX opening AP import on Company 2 + settlement with realized FX ---
    prove_fx_opening_import(
        db,
        services,
        &contracts,
        &ledger,
        &payables,
        &manager,
        &manager_token,
        &approver,
    )
    .await?;

    // --- Scenario 7: Aging, Tie-out, Evidence & Live UI Page Rendering ---
    prove_reports_and_pages(
        db,
        services,
        &payables,
        &manager,
        COMPANY,
        usd_bill1.id,
        req1.id,
    )
    .await?;

    // --- Scenario 8: Live foreign-currency debit note & bill form interactions ---
    prove_fx_bill_and_debit_note_forms(
        db,
        services,
        &payables,
        &manager,
        &manager_token,
        COMPANY,
        usd_vendor,
        expense,
        usd_bill1.id,
    )
    .await?;

    let tariff_bill = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &NewDocument {
                vendor_id: Some(usd_vendor),
                party_document_number: Some("USD-INV-TARIFF".into()),
                document_date: date(2026, 3, 25),
                due_date: Some(date(2026, 4, 24)),
                currency_code: Some("USD".into()),
                exchange_rate: Some(dec("4.2075")),
                description: Some("One tax code over two tariff codes".into()),
                lines: vec![
                    DocumentLineInput {
                        tariff_code: Some("8471".into()),
                        description: "Tariff 8471".into(),
                        account_id: expense,
                        amount: usd("10.00"),
                        tax_code_id: Some(tax_code.id),
                        external_order_line_id: None,
                        order_line_id: None,
                        quantity: None,
                        dimensions: Vec::new(),
                    },
                    DocumentLineInput {
                        tariff_code: Some("8473".into()),
                        description: "Tariff 8473".into(),
                        account_id: expense,
                        amount: usd("10.00"),
                        tax_code_id: Some(tax_code.id),
                        external_order_line_id: None,
                        order_line_id: None,
                        quantity: None,
                        dimensions: Vec::new(),
                    },
                ],
                tax_lines: None,
            },
        )
        .await?;
    let tariff_bill =
        approve_and_post(db, &payables, &approver, &manager, COMPANY, tariff_bill.id).await?;
    let stored: Vec<_> = tariff_bill
        .tax_lines
        .iter()
        .map(|t| (t.tax_amount, t.functional_tax_amount))
        .collect();
    assert_eq!(stored, [(usd("0.60"), myr("2.52")); 2]);
    assert_eq!(tariff_bill.functional_total_tax, myr("5.04"));
    let posted_tax = ledger
        .get_entry(db, &manager, COMPANY, tariff_bill.entry_id.unwrap())
        .await?
        .lines
        .iter()
        .filter(|l| l.account_id == tax_acct)
        .fold(dec("0"), |sum, l| sum + l.debit.amount());
    assert_eq!(posted_tax, tariff_bill.functional_total_tax.amount());
    println!("PASS: a foreign bill with two tariff groups reconciles to the tax account");

    for (rate, last) in [("4.445", "2.23"), ("4.333", "2.16")] {
        let mut input = NewDocument {
            vendor_id: Some(usd_vendor),
            party_document_number: Some(format!("FX-BILL-{rate}")),
            document_date: date(2026, 3, 27),
            due_date: Some(date(2026, 4, 27)),
            currency_code: Some("USD".into()),
            exchange_rate: Some(dec(rate)),
            description: None,
            lines: vec![DocumentLineInput {
                tariff_code: None,
                description: "Supplies".into(),
                account_id: expense,
                amount: usd("1.00"),
                tax_code_id: None,
                external_order_line_id: None,
                order_line_id: None,
                quantity: None,
                dimensions: Vec::new(),
            }],
            tax_lines: None,
        };
        let bill = payables.create_bill(db, &manager, COMPANY, &input).await?;
        approve_and_post(db, &payables, &approver, &manager, COMPANY, bill.id).await?;
        input.vendor_id = None;
        input.due_date = None;
        input.lines[0].amount = usd("0.50");
        // Two drafts each expect the first half. Once one posts, the other
        // must be replaced rather than silently changing its reviewed amount.
        input.party_document_number = Some(format!("STALE-{rate}"));
        let stale = payables
            .create_debit_note(db, &manager, COMPANY, bill.id, &input)
            .await?;
        for part in [1, 2] {
            if part == 2 {
                let approved = payables
                    .approve_document(db, &approver, COMPANY, stale.id)
                    .await?;
                assert_eq!(approved.status, "approved");
                let refusal = payables
                    .post_document(db, &manager, COMPANY, stale.id)
                    .await
                    .expect_err("the remaining book value changed");
                assert!(matches!(refusal, PayablesError::Invalid(fields)
                    if fields.iter().any(|field| field.message.contains("Void this debit note"))));
                let voided = payables
                    .void_document(db, &approver, COMPANY, stale.id, "Bill balance changed")
                    .await?;
                assert_eq!(voided.status, "voided");
            }
            input.party_document_number = Some(format!("FX-NOTE-{rate}-{part}"));
            let note = payables
                .create_debit_note(db, &manager, COMPANY, bill.id, &input)
                .await?;
            let posted =
                approve_and_post(db, &payables, &approver, &manager, COMPANY, note.id).await?;
            if part == 2 {
                assert_eq!(posted.functional_total, myr(last));
            }
        }
        let paid = payables
            .get_document(db, &manager, COMPANY, bill.id)
            .await?;
        assert_eq!(paid.functional_outstanding, Some(myr("0.00")));
        assert_eq!(paid.outstanding, Some(usd("0.00")));
    }
    assert!(
        payables
            .tie_out_control_accounts(
                db,
                &manager,
                COMPANY,
                date(2026, 3, 31),
                &BalancePins::default()
            )
            .await?
            .tied_out
    );

    if serve {
        let bind = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:4385".into());
        println!(
            "Serving multi-currency-payables on http://{bind} (PID {}; manager@example.test / {PASSWORD}; approver@example.test / {PASSWORD})",
            std::process::id()
        );
        let listener = tokio::net::TcpListener::bind(&bind).await?;
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
