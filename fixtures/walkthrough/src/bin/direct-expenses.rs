//! End-to-end disposable walkthrough proof for Payables one-step direct
//! expenses (`Payables::record_direct_expense` / `finance.payables.expense.record`):
//! - Strict `duty_separation` enforcement (fail closed with `SamePerson`, zero
//!   partial documents/requests/payments/entries written on both facade and AI
//!   Connect preview)
//! - Atomic recording & settlement paid from corporate credit card (liability),
//!   director clearing/payable account (liability, multi-currency USD with
//!   tax & explicit rate -> zero realized FX), and bank account (foreign USD
//!   with later `payment_date` resolving Ledger spot rate -> realized FX loss)
//! - Multi-receipt batching inside ONE single Agent API plan (`Plans`) without
//!   review-fence conflicts
//! - Zero unpaid AP balance in `aged_payables`, exact `0.00` tie-out in
//!   `tie_out_control_accounts`, included in `tax_totals`, and approval
//!   exceptions recorded when separation is disabled
//! - Atomic refusal paths leaving zero partial rows: missing capability,
//!   duplicate receipt number, invalid `paid_from_account_id` (income account,
//!   inactive account, AP control account, unknown account), inactive/unknown
//!   vendor, `order_line_id` supplied, `payment_date < document_date`, and
//!   closed fiscal period.
use bilibi_agent_api::plans::{PlannedOperation, Plans};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_database::Db;
use bilibi_finance_ledger::{
    AccountChange, AccountType, ApprovalExceptionQuery, Ledger, LedgerError, Money, NewAccount,
    NewExchangeRate, NewExchangeRateType,
};
use bilibi_finance_payables::{
    AgingQuery, BalancePins, DocumentLineInput, NewDirectExpense, NewTaxCode, Payables,
    PayablesError, Settings, SettingsInput, TaxCodeDetails, TaxQuery, VendorInput,
};
use bilibi_finance_walkthrough_fixture::{
    install,
    multi_currency_payables::{dec, myr, setup_desks_and_storage, usd, Outcome},
    payment_batches::Browser,
    without_step_up, COMPANY,
};
use jiff::civil::date;
use serde_json::json;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();

async fn table_counts(db: &Db) -> Outcome<(i64, i64, i64, i64)> {
    let c = db.get().await?;
    let docs: i64 = c
        .query_one("SELECT count(*) FROM finance_payables_documents", &[])
        .await?
        .get(0);
    let reqs: i64 = c
        .query_one(
            "SELECT count(*) FROM finance_payables_payment_requests",
            &[],
        )
        .await?
        .get(0);
    let pays: i64 = c
        .query_one("SELECT count(*) FROM finance_payables_payments", &[])
        .await?
        .get(0);
    let entries: i64 = c
        .query_one("SELECT count(*) FROM finance_ledger_entries", &[])
        .await?
        .get(0);
    Ok((docs, reqs, pays, entries))
}

#[tokio::main]
async fn main() -> Outcome<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();

    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4392".into());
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
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let grants = services.get::<Grants>("base/authz.grants")?;

    let acc = |code: &str| -> i64 {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .expect("fixture account")
            .id
    };
    let cash_acct = acc("1000");
    let payable_acct = acc("2000");
    let tax_acct = acc("2100");
    let income_acct = acc("4000");
    let expense_acct = acc("5000");

    let card_acct = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("2150", "Corporate Credit Card", AccountType::Liability),
        )
        .await?
        .id;
    let director_acct = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("2200", "Amount Due to Director", AccountType::Liability),
        )
        .await?
        .id;
    let travel_acct = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("5100", "Travel & Meals", AccountType::Expense),
        )
        .await?
        .id;
    let inactive_cash = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1099", "Closed Petty Cash", AccountType::Asset),
        )
        .await?
        .id;
    ledger
        .update_account(
            db,
            &manager,
            COMPANY,
            inactive_cash,
            &AccountChange {
                name: None,
                parent_id: None,
                active: Some(false),
                retained_earnings: None,
            },
        )
        .await?;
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
                    realized_fx_gain_account_id: Some(fx_gain_acct),
                    realized_fx_loss_account_id: Some(fx_loss_acct),
                    supplier_advance_account_id: None,
                },
                reason: Some("Direct expense walkthrough setup".into()),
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

    ledger
        .create_exchange_rate_type(
            db,
            &manager,
            COMPANY,
            &NewExchangeRateType::new("spot", "Spot").described("Daily spot rate"),
        )
        .await?;
    for (day, rate_text) in [(date(2026, 3, 10), "4.4000"), (date(2026, 3, 15), "4.4500")] {
        ledger
            .record_exchange_rate(
                db,
                &manager,
                COMPANY,
                &NewExchangeRate {
                    rate_type: "spot".into(),
                    from_currency: "USD".into(),
                    to_currency: "MYR".into(),
                    effective_date: day,
                    rate: dec(rate_text),
                    source: Some("Reference rate".into()),
                    note: None,
                },
            )
            .await?;
    }

    let vendor_id = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "direct-sup-1",
        "Stationery & Travel Co",
    )
    .await?;
    let inactive_vendor_id = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "direct-sup-inactive",
        "Dormant Supplier Ltd",
    )
    .await?;
    let inactive_vendor = payables
        .get_vendor(db, &manager, COMPANY, inactive_vendor_id)
        .await?;
    payables
        .update_vendor(
            db,
            &manager,
            COMPANY,
            inactive_vendor_id,
            &VendorInput {
                record_kind: Some(inactive_vendor.record_kind.clone()),
                record_id: Some(inactive_vendor.party.id),
                new_company: None,
                new_person: None,
                payment_terms_days: inactive_vendor.payment_terms_days,
                payable_account_id: inactive_vendor.payable_account_id,
                expense_account_id: inactive_vendor.expense_account_id,
                tax_code_id: inactive_vendor.tax_code_id,
                active: false,
                bank_account_number: None,
                bank_code: None,
                payee_id: None,
                national_id: None,
            },
        )
        .await?;

    let sample_expense = NewDirectExpense {
        vendor_id,
        party_document_number: "CARD-001".into(),
        document_date: date(2026, 3, 12),
        payment_date: None,
        paid_from_account_id: card_acct,
        currency_code: None,
        exchange_rate: None,
        reference: None,
        description: Some("Office supplies & team lunch".into()),
        lines: vec![
            DocumentLineInput {
                description: "Printer toner".into(),
                account_id: expense_acct,
                amount: myr("100.00"),
                tax_code_id: Some(tax_code.id),
                external_order_line_id: None,
                order_line_id: None,
                quantity: None,
                tariff_code: None,
                dimensions: vec![],
            },
            DocumentLineInput {
                description: "Client lunch".into(),
                account_id: travel_acct,
                amount: myr("50.00"),
                tax_code_id: None,
                external_order_line_id: None,
                order_line_id: None,
                quantity: None,
                tariff_code: None,
                dimensions: vec![],
            },
        ],
        tax_lines: None,
    };

    // --- Scenario 1: Strict duty_separation enforcement (fail closed, zero partial rows) ---
    let initial_counts = table_counts(db).await?;
    let sep = ledger.get_duty_separation(db, &manager, COMPANY).await?;
    if !sep.required {
        ledger
            .set_duty_separation(db, &manager, COMPANY, true, Some("Require second approver"))
            .await?;
    }
    let denied_sep = payables
        .record_direct_expense(db, &manager, COMPANY, &sample_expense)
        .await;
    assert!(
        matches!(
            denied_sep,
            Err(PayablesError::Ledger(LedgerError::SamePerson))
        ),
        "expected SamePerson when duty_separation is enabled, got {denied_sep:?}"
    );
    assert_eq!(
        table_counts(db).await?,
        initial_counts,
        "duty_separation refusal must leave zero partial rows"
    );

    // Also prove AI Connect preview refuses when duty_separation is enabled.
    let browser = Browser {
        app: &app,
        token: &manager_token,
    };
    let sep_op = vec![PlannedOperation {
        key: "finance.payables.expense.record".into(),
        input: json!({
            "company_id": COMPANY,
            "vendor_id": vendor_id,
            "party_document_number": "CARD-SEP-001",
            "document_date": "2026-03-12",
            "paid_from_account_id": card_acct,
            "lines": [
                {"description": "Office supplies", "account_id": expense_acct, "amount": "100.00"}
            ]
        }),
    }];
    let sep_preview = plans.preview(db, &browser, &sep_op).await?;
    assert_eq!(sep_preview["valid"], false);
    assert_eq!(table_counts(db).await?, initial_counts);

    // --- Disable duty_separation with audited reason ---
    ledger
        .set_duty_separation(
            db,
            &manager,
            COMPANY,
            false,
            Some("Single-owner company allows self-approval for direct expenses"),
        )
        .await?;

    // --- Scenario 2: Book currency MYR paid by Corporate Credit Card (Liability) + Tax ---
    let card_res = payables
        .record_direct_expense(db, &manager, COMPANY, &sample_expense)
        .await?;
    assert_eq!(card_res.document.status, "posted");
    assert_eq!(card_res.document.document_number, Some(1));
    assert_eq!(card_res.document.due_date, date(2026, 3, 12));
    assert_eq!(card_res.document.total_net, myr("150.00"));
    assert_eq!(card_res.document.total_tax, myr("6.00"));
    assert_eq!(card_res.document.total, myr("156.00"));
    assert_eq!(card_res.document.outstanding, Some(Money::ZERO));
    assert_eq!(card_res.document.functional_outstanding, Some(Money::ZERO));
    assert_eq!(card_res.payment_request.status, "posted");
    assert_eq!(
        card_res
            .payment_request
            .decision
            .as_ref()
            .and_then(|d| d.payment_id),
        Some(card_res.payment.id)
    );
    assert_eq!(card_res.payment.payment_number, 1);
    assert_eq!(card_res.payment.paid_from_account_id, card_acct);
    assert_eq!(card_res.payment.amount, myr("156.00"));
    assert_eq!(card_res.payment.reference.as_deref(), Some("CARD-001"));
    assert_eq!(card_res.payment.realized_fx_gain_loss, Money::ZERO);

    let bill_entry = ledger
        .get_entry(db, &manager, COMPANY, card_res.document.entry_id.unwrap())
        .await?;
    let pay_entry = ledger
        .get_entry(db, &manager, COMPANY, card_res.payment.entry_id)
        .await?;
    let sum_side = |lines: &[bilibi_finance_ledger::EntryLine], debit: bool| -> Money {
        lines.iter().fold(Money::ZERO, |acc, l| {
            acc + if debit { l.debit } else { l.credit }
        })
    };
    assert_eq!(sum_side(&bill_entry.lines, true), myr("156.00"));
    assert_eq!(sum_side(&bill_entry.lines, false), myr("156.00"));
    assert_eq!(sum_side(&pay_entry.lines, true), myr("156.00"));
    assert_eq!(sum_side(&pay_entry.lines, false), myr("156.00"));

    // Approval exceptions must record both same-person approvals.
    let exceptions = ledger
        .list_approval_exceptions(db, &manager, COMPANY, &ApprovalExceptionQuery::default())
        .await?;
    assert!(exceptions
        .iter()
        .any(|x| x.action == "document_approval" && x.same_person));
    assert!(exceptions
        .iter()
        .any(|x| x.action == "payment_approval" && x.same_person));

    // --- Scenario 3: Foreign USD paid by Director Clearing Account (Liability) at explicit rate ---
    let dir_res = payables
        .record_direct_expense(
            db,
            &manager,
            COMPANY,
            &NewDirectExpense {
                vendor_id,
                party_document_number: "DIR-USD-001".into(),
                document_date: date(2026, 3, 12),
                payment_date: None,
                paid_from_account_id: director_acct,
                currency_code: Some("USD".into()),
                exchange_rate: Some(dec("4.42")),
                reference: Some("DIR-REIMB-01".into()),
                description: Some("Cloud hosting paid personally by director".into()),
                lines: vec![DocumentLineInput {
                    description: "Monthly hosting".into(),
                    account_id: expense_acct,
                    amount: usd("100.00"),
                    tax_code_id: Some(tax_code.id),
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,
                    tariff_code: None,
                    dimensions: vec![],
                }],
                tax_lines: None,
            },
        )
        .await?;
    assert_eq!(dir_res.document.currency_code, "USD");
    assert_eq!(dir_res.document.total, usd("106.00"));
    assert_eq!(dir_res.document.functional_total, myr("468.52"));
    assert_eq!(dir_res.document.outstanding, Some(Money::ZERO));
    assert_eq!(dir_res.document.functional_outstanding, Some(Money::ZERO));
    assert_eq!(dir_res.payment.paid_from_account_id, director_acct);
    assert_eq!(dir_res.payment.functional_amount, myr("468.52"));
    assert_eq!(dir_res.payment.realized_fx_gain_loss, Money::ZERO);
    assert_eq!(dir_res.payment.reference.as_deref(), Some("DIR-REIMB-01"));

    // --- Scenario 4: Foreign USD with later payment_date (spot rate lookup + realized FX loss) ---
    let fx_res = payables
        .record_direct_expense(
            db,
            &manager,
            COMPANY,
            &NewDirectExpense {
                vendor_id,
                party_document_number: "FX-SPOT-001".into(),
                document_date: date(2026, 3, 10),
                payment_date: Some(date(2026, 3, 15)),
                paid_from_account_id: cash_acct,
                currency_code: Some("USD".into()),
                exchange_rate: None,
                reference: None,
                description: Some("Foreign travel receipt settled 5 days later".into()),
                lines: vec![DocumentLineInput {
                    description: "Flight".into(),
                    account_id: travel_acct,
                    amount: usd("100.00"),
                    tax_code_id: None,
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,
                    tariff_code: None,
                    dimensions: vec![],
                }],
                tax_lines: None,
            },
        )
        .await?;
    assert_eq!(fx_res.document.functional_total, myr("440.00"));
    assert_eq!(fx_res.payment.functional_amount, myr("445.00"));
    assert_eq!(fx_res.payment.realized_fx_gain_loss, myr("-5.00"));
    assert_eq!(fx_res.document.outstanding, Some(Money::ZERO));
    assert_eq!(fx_res.document.functional_outstanding, Some(Money::ZERO));

    // --- Scenario 5: AI Connect multi-receipt batch in ONE single plan ---
    let live = app.security.guard(db, &manager_token).await?;
    let batch_ops = vec![
        PlannedOperation {
            key: "finance.payables.expense.record".into(),
            input: json!({
                "company_id": COMPANY,
                "vendor_id": vendor_id,
                "party_document_number": "BATCH-001",
                "document_date": "2026-03-14",
                "paid_from_account_id": card_acct,
                "description": "Batch card receipt #1",
                "lines": [
                    {"description": "Software subscription", "account_id": expense_acct, "amount": "80.00"}
                ]
            }),
        },
        PlannedOperation {
            key: "finance.payables.expense.record".into(),
            input: json!({
                "company_id": COMPANY,
                "vendor_id": vendor_id,
                "party_document_number": "BATCH-002",
                "document_date": "2026-03-14",
                "paid_from_account_id": director_acct,
                "currency_code": "USD",
                "exchange_rate": "4.40",
                "description": "Batch director receipt #2",
                "lines": [
                    {"description": "Domain renewal", "account_id": expense_acct, "amount": "20.00"}
                ]
            }),
        },
    ];
    let batch_preview = plans.preview(db, &browser, &batch_ops).await?;
    assert_eq!(
        batch_preview["valid"], true,
        "batch preview failed: {batch_preview}"
    );
    let batch_commit = plans.commit(db, &live, &browser, &batch_ops).await?;
    let results = batch_commit["results"].as_array().expect("results array");
    assert_eq!(results.len(), 2);
    for (idx, r) in results.iter().enumerate() {
        let payload = &r["result"]["result"];
        let rec = &payload["record"];
        assert_eq!(rec["status"], "paid", "step {idx} not paid: {r}");
        assert!(rec["document_id"].as_i64().unwrap_or(0) > 0);
        assert!(rec["document_number"].as_i64().unwrap_or(0) > 0);
        assert!(rec["payment_id"].as_i64().unwrap_or(0) > 0);
        assert!(rec["payment_number"].as_i64().unwrap_or(0) > 0);
        assert!(rec["bill_entry_id"].as_i64().unwrap_or(0) > 0);
        assert!(rec["payment_entry_id"].as_i64().unwrap_or(0) > 0);
        assert_eq!(
            payload["path"].as_str(),
            Some(format!("/finance/payables/bills/{}", rec["document_id"]).as_str())
        );
    }

    // --- Scenario 6: Aging, AP control tie-out, and Tax totals ---
    let aging = payables
        .aged_payables(
            db,
            &manager,
            COMPANY,
            date(2026, 3, 31),
            &AgingQuery::default(),
        )
        .await?;
    assert_eq!(aging.total, Money::ZERO);
    assert!(aging.parties.is_empty());

    let tie_out = payables
        .tie_out_control_accounts(
            db,
            &manager,
            COMPANY,
            date(2026, 3, 31),
            &BalancePins::default(),
        )
        .await?;
    assert!(tie_out.tied_out, "AP control must tie out: {tie_out:?}");
    assert_eq!(tie_out.total_difference, Money::ZERO);

    let tax_totals = payables
        .tax_totals(db, &manager, COMPANY, &TaxQuery::default())
        .await?;
    assert!(
        tax_totals
            .iter()
            .any(|t| t.tax_code == "TX6" && t.document_count >= 2),
        "tax_totals must include direct expense tax lines: {tax_totals:?}"
    );

    // --- Scenario 7: Atomic refusal paths (zero partial rows left behind!) ---
    let counts_before_refusals = table_counts(db).await?;

    // 7a. Missing capability (deny POST_PAYMENTS temporarily)
    grants
        .set_direct(
            db,
            &approver,
            manager.user(),
            bilibi_finance_payables::POST_PAYMENTS,
            Some(Direct::Deny),
        )
        .await?;
    let no_cap = payables
        .record_direct_expense(
            db,
            &manager,
            COMPANY,
            &NewDirectExpense {
                party_document_number: "REFUSE-CAP".into(),
                ..sample_expense.clone()
            },
        )
        .await;
    assert!(matches!(no_cap, Err(PayablesError::Unauthorized)));
    grants
        .set_direct(
            db,
            &approver,
            manager.user(),
            bilibi_finance_payables::POST_PAYMENTS,
            None,
        )
        .await?;

    // 7b. Duplicate party_document_number
    let dup = payables
        .record_direct_expense(db, &manager, COMPANY, &sample_expense)
        .await;
    assert!(matches!(
        dup,
        Err(PayablesError::Invalid(ref es)) if es.iter().any(|e| e.field == "party_document_number")
    ));

    // 7c. Invalid paid_from_account_id: Income account, Inactive account, AP control, Unknown account
    for (slug, bad_acct) in [
        ("REFUSE-INC", income_acct),
        ("REFUSE-INACT", inactive_cash),
        ("REFUSE-AP", payable_acct),
        ("REFUSE-UNK", 999_999),
    ] {
        let res = payables
            .record_direct_expense(
                db,
                &manager,
                COMPANY,
                &NewDirectExpense {
                    party_document_number: slug.into(),
                    paid_from_account_id: bad_acct,
                    ..sample_expense.clone()
                },
            )
            .await;
        assert!(
            matches!(
                res,
                Err(PayablesError::Invalid(ref es)) if es.iter().any(|e| e.field == "paid_from_account_id")
            ),
            "expected paid_from_account_id refusal for {slug}, got {res:?}"
        );
    }

    // 7d. Inactive vendor & unknown vendor
    let bad_vendor_inactive = payables
        .record_direct_expense(
            db,
            &manager,
            COMPANY,
            &NewDirectExpense {
                vendor_id: inactive_vendor_id,
                party_document_number: "REFUSE-V-INACT".into(),
                ..sample_expense.clone()
            },
        )
        .await;
    assert!(matches!(
        bad_vendor_inactive,
        Err(PayablesError::Invalid(_))
    ));
    let bad_vendor_missing = payables
        .record_direct_expense(
            db,
            &manager,
            COMPANY,
            &NewDirectExpense {
                vendor_id: 999_999,
                party_document_number: "REFUSE-V-MISS".into(),
                ..sample_expense.clone()
            },
        )
        .await;
    assert!(matches!(bad_vendor_missing, Err(PayablesError::Invalid(_))));

    // 7e. Order line on direct expense refused
    let mut with_order_line = sample_expense.clone();
    with_order_line.party_document_number = "REFUSE-PO".into();
    with_order_line.lines[0].order_line_id = Some(1);
    with_order_line.lines[0].quantity = Some(dec("1"));
    let po_refused = payables
        .record_direct_expense(db, &manager, COMPANY, &with_order_line)
        .await;
    assert!(matches!(
        po_refused,
        Err(PayablesError::Invalid(ref es)) if es.iter().any(|e| e.field == "order_line_id")
    ));

    // 7f. payment_date before document_date refused
    let early_pay = payables
        .record_direct_expense(
            db,
            &manager,
            COMPANY,
            &NewDirectExpense {
                party_document_number: "REFUSE-EARLY".into(),
                document_date: date(2026, 3, 15),
                payment_date: Some(date(2026, 3, 14)),
                ..sample_expense.clone()
            },
        )
        .await;
    assert!(matches!(
        early_pay,
        Err(PayablesError::Invalid(ref es)) if es.iter().any(|e| e.field == "payment_date")
    ));

    // 7g. Closed fiscal period refused atomically
    let years = ledger.list_fiscal_years(db, &manager, COMPANY).await?;
    let jan_period = years
        .iter()
        .flat_map(|y| &y.periods)
        .find(|p| p.start_date <= date(2026, 1, 15) && date(2026, 1, 15) <= p.end_date)
        .expect("Jan 2026 period");
    ledger
        .close_period(db, &manager, COMPANY, jan_period.id, Some("Month closed"))
        .await?;
    let closed_refused = payables
        .record_direct_expense(
            db,
            &manager,
            COMPANY,
            &NewDirectExpense {
                party_document_number: "REFUSE-CLOSED".into(),
                document_date: date(2026, 1, 15),
                ..sample_expense.clone()
            },
        )
        .await;
    assert!(
        matches!(
            closed_refused,
            Err(PayablesError::Ledger(LedgerError::Invalid(_)))
        ),
        "expected closed period refusal, got {closed_refused:?}"
    );

    assert_eq!(
        table_counts(db).await?,
        counts_before_refusals,
        "refusals must leave zero partial documents, payment requests, payments, or entries"
    );

    println!("Direct expenses walkthrough passed: all atomic posting, multi-currency, batching, tie-out and refusal checks succeeded.");
    Ok(())
}
