//! Helper scenarios for the `multi-currency-payables` walkthrough binary:
//! staged 17-column FX opening AP import + settlement with realized FX,
//! aging / control-account tie-out / evidence checks, and Payables FX page
//! rendering checks.
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::{
    AccountType, Ledger, MinorUnits, Money, NewAccount, NewBook, NewFiscalYear, OpeningBalances,
};
use bilibi_finance_payables::{
    AgingQuery, AllocationInput, BalancePins, BatchConfirmationInput, Document, DocumentLineInput,
    DocumentQuery, NewDocument, NewPayment, NewPaymentBatch, Payables, PayablesError, Settings,
    SettingsInput, GENERIC_CSV_FORMAT,
};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, os::unix::fs::PermissionsExt, str::FromStr};

pub type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

/// Grants Company 1/2 desks to manager & approver and configures batch storage.
pub async fn setup_desks_and_storage(
    db: &mut Db,
    services: &Services,
) -> Outcome<(Scope, Scope, String)> {
    db.get()
        .await?
        .batch_execute(
            "INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES(4,1,'person_4','Alex Reviewer','human','admin@example.test') ON CONFLICT DO NOTHING;
             INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title,work_email) VALUES(3,1,4,1,'Reviewer','admin@example.test') ON CONFLICT DO NOTHING;
             UPDATE users SET person_id=4 WHERE tenant_id=1 AND id=4 AND person_id IS NULL;
             INSERT INTO user_desks(tenant_id,user_id,company_id) SELECT tenant_id,id,1 FROM users WHERE tenant_id=1 AND id=4 ON CONFLICT DO NOTHING;
             INSERT INTO user_desks(tenant_id,user_id,company_id) SELECT tenant_id,id,2 FROM users WHERE tenant_id=1 AND id IN (1,4) ON CONFLICT DO NOTHING;
             SELECT setval(pg_get_serial_sequence('persons','id'),(SELECT max(id) FROM persons));
             SELECT setval(pg_get_serial_sequence('person_affiliations','id'),(SELECT max(id) FROM person_affiliations));",
        )
        .await?;
    let manager = crate::sign_in(db, services, 1, 1).await?;
    let approver = crate::sign_in(db, services, 1, 4).await?;
    let login = services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(db, "manager@example.test", crate::PASSWORD)
        .await?;
    let storage_dir = std::env::var("PAYMENT_BATCH_STORAGE").unwrap_or_else(|_| {
        std::env::temp_dir()
            .join(format!("bilibi-finance-mc-payables-{}", std::process::id()))
            .display()
            .to_string()
    });
    std::fs::create_dir_all(&storage_dir)?;
    std::fs::set_permissions(&storage_dir, std::fs::Permissions::from_mode(0o700))?;
    crate::attachments::configure_storage(db, services, &approver, &storage_dir).await?;
    Ok((manager, approver, login.token))
}

pub fn dec(text: &str) -> Decimal {
    Decimal::from_str(text).expect("valid decimal literal")
}

pub fn usd(text: &str) -> Money {
    Money::parse(text, MinorUnits::new(2).unwrap()).expect("valid USD amount")
}

pub fn jpy(text: &str) -> Money {
    Money::parse(text, MinorUnits::new(0).unwrap()).expect("valid JPY amount")
}

pub fn myr(text: &str) -> Money {
    Money::parse(text, MinorUnits::new(2).unwrap()).expect("valid MYR amount")
}

pub async fn approve_and_post(
    db: &mut Db,
    payables: &Payables,
    approver: &Scope,
    poster: &Scope,
    company: i64,
    doc_id: i64,
) -> Outcome<Document> {
    let approved = payables
        .approve_document(db, approver, company, doc_id)
        .await?;
    if approved.status == "posted" {
        Ok(approved)
    } else {
        Ok(payables.post_document(db, poster, company, doc_id).await?)
    }
}

pub async fn render_page(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    operation: &'static str,
    path: HashMap<String, String>,
    query: HashMap<String, String>,
) -> Outcome<String> {
    let page = services.get::<PageService<Scope, Error>>("finance/payables.pages")?;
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

pub async fn write_contract(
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
                service: "finance/payables.pages",
                event,
                contract,
            },
            input,
        )
        .await?;
    Ok(answer)
}

/// Proves staged 17-column FX opening AP import on Company 2 (USD + JPY bills
/// reconciling to MYR AP control) and settling the USD opening bill at a
/// different rate to post realized FX loss while clearing AP control to 0.00.
#[allow(clippy::too_many_arguments)]
pub async fn prove_fx_opening_import(
    db: &mut Db,
    services: &Services,
    contracts: &PageContracts,
    ledger: &Ledger,
    payables: &Payables,
    manager: &Scope,
    manager_token: &str,
    approver: &Scope,
) -> Outcome<()> {
    let company2 = 2i64;
    ledger
        .open_book(
            db,
            manager,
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
            manager,
            company2,
            &NewFiscalYear {
                start_date: Some(date(2026, 1, 1)),
                end_date: None,
            },
        )
        .await?;
    let cash2 = ledger
        .create_account(
            db,
            manager,
            company2,
            &NewAccount::new("1000", "Bank", AccountType::Asset),
        )
        .await?
        .id;
    let ap2 = ledger
        .create_account(
            db,
            manager,
            company2,
            &NewAccount::new("2000", "Accounts payable", AccountType::Liability),
        )
        .await?
        .id;
    let mut eq_new = NewAccount::new("3000", "Retained earnings", AccountType::Equity);
    eq_new.retained_earnings = true;
    let _eq2 = ledger
        .create_account(db, manager, company2, &eq_new)
        .await?
        .id;
    let gain2 = ledger
        .create_account(
            db,
            manager,
            company2,
            &NewAccount::new("4900", "Realized FX gain", AccountType::Income),
        )
        .await?
        .id;
    let loss2 = ledger
        .create_account(
            db,
            manager,
            company2,
            &NewAccount::new("6900", "Realized FX loss", AccountType::Expense),
        )
        .await?
        .id;

    crate::initialize_journal_approvals(db, services, manager, company2).await?;

    // Opening trial balance: Bank 20,000.00 Dr, Accounts Payable 9,000.00 Cr, Retained Earnings 11,000.00 Cr.
    let tb_csv = "source_id,account_code,debit,credit\ntb-1,1000,20000.00,0\ntb-2,2000,0,9000.00\ntb-3,3000,0,11000.00\n";
    let opening_j = ledger
        .submit_opening_balances(
            db,
            manager,
            company2,
            &OpeningBalances {
                conversion_date: date(2026, 7, 1),
                currency_code: "MYR".into(),
                source_reference: "FX-OPEN-TB-2".into(),
                csv: tb_csv.into(),
                replaces_journal_id: None,
            },
        )
        .await?;
    ledger
        .approve_journal(db, approver, company2, opening_j.id)
        .await?;

    payables
        .put_settings(
            db,
            manager,
            company2,
            &SettingsInput {
                settings: Settings {
                    payable_account_id: ap2,
                    quantity_tolerance: None,
                    price_tolerance: None,
                    realized_fx_gain_account_id: Some(gain2),
                    realized_fx_loss_account_id: Some(loss2),
                    supplier_advance_account_id: None,
                },
                reason: Some("Company 2 FX opening setup".into()),
            },
        )
        .await?;
    let vendor2 = crate::vendors::vendor(
        db,
        services,
        manager,
        company2,
        "fx-open-sup",
        "Global Opening Supplier",
    )
    .await?;
    let v2_code = payables
        .get_vendor(db, manager, company2, vendor2)
        .await?
        .code;

    // Stage and reconcile a 17-column FX opening AP register:
    // - 1,000.00 USD @ 4.50 = 4,500.00 MYR
    // - 150,000 JPY @ 0.03 = 4,500.00 MYR
    // Total functional outstanding = 9,000.00 MYR -> ties out to AP Control!
    let fx_csv = format!(
        "source_id,vendor_code,vendor_name,document_reference,document_date,due_date,original_total,outstanding,control_account_code,party_kind,item_kind,source_kind,source_system,currency_code,source_tax_facts,exchange_rate,functional_outstanding\n\
         open-usd-1,{v2_code},Global Opening Supplier,OPEN-USD-001,2026-06-15,2026-07-15,1000.00,1000.00,2000,company,bill,bill,legacy-erp,USD,unknown,4.5000,4500.00\n\
         extra-bill,{v2_code},Global Opening Supplier,FX-BILL,2026-06-15,2026-07-15,100,100,2000,company,bill,bill,legacy-erp,USD,unknown,4.50,450.00\n\
         extra-credit,{v2_code},Global Opening Supplier,FX-CREDIT,2026-06-15,,100,100,2000,company,supplier_credit,credit_note,legacy-erp,USD,unknown,4.50,450.00\n\
         small-bill,{v2_code},Global Opening Supplier,FX-SMALL,2026-06-15,2026-07-15,1,1,2000,company,bill,bill,legacy-erp,USD,unknown,0.60,0.60\n\
         small-credit,{v2_code},Global Opening Supplier,FX-OFFSET,2026-06-15,,1,1,2000,company,supplier_credit,credit_note,legacy-erp,USD,unknown,0.60,0.60\n\
         open-jpy-1,{v2_code},Global Opening Supplier,OPEN-JPY-001,2026-06-20,2026-07-20,150000,150000,2000,company,bill,bill,legacy-erp,JPY,unknown,0.0300,4500.00\n"
    );
    let classifications = json!([
        {"account_id": cash2, "classification": "not_a_control"},
        {"account_id": ap2, "classification": "payables_control"},
    ]);
    write_contract(
        db,
        contracts,
        manager,
        manager_token,
        "import_opening",
        "finance.payables.opening.stage",
        json!({
            "company_id": company2,
            "source_reference": "FX-AP-OPEN-1",
            "currency_code": "MYR",
            "part": 1,
            "part_count": 1,
            "csv": fx_csv,
            "opening_account_classifications": classifications,
        }),
    )
    .await?;
    let imported = payables
        .import_opening_bills(
            db,
            approver,
            company2,
            &json!({
                "source_reference": "FX-AP-OPEN-1",
                "currency_code": "MYR",
                "csv": "",
                "staged": true,
                "opening_account_classifications": classifications,
            }),
        )
        .await?;
    assert_eq!(imported["state"], "reconciled");
    let opening_docs = payables
        .list_documents(db, manager, company2, &DocumentQuery::default())
        .await?;
    assert_eq!(opening_docs.len(), 6);
    let usd_open_doc = opening_docs
        .iter()
        .find(|d| d.party_document_number.as_deref() == Some("OPEN-USD-001"))
        .expect("USD opening bill");
    let usd_open_doc_id = usd_open_doc.id;
    assert_eq!(usd_open_doc.currency_code, "USD");
    assert_eq!(usd_open_doc.exchange_rate, dec("4.5000"));
    assert_eq!(usd_open_doc.functional_total, myr("4500.00"));

    // Settle the imported USD opening bill on 2026-07-10 at explicit rate 4.60 -> Realized FX Loss -100.00 MYR!
    let open_req = payables
        .submit_payment(
            db,
            manager,
            company2,
            &NewPayment {
                payment_date: date(2026, 7, 10),
                vendor_id: Some(vendor2),
                supplier_key: None,
                paid_from_account_id: cash2,
                exchange_rate: Some(dec("4.6000")),
                reference: Some("OPEN-USD-SETTLE".into()),
                description: Some("Settle opening USD bill with realized FX loss".into()),
                allocations: vec![AllocationInput {
                    document_id: usd_open_doc_id,
                    amount: usd("1000.00"),
                }],
                already_paid: false,
            },
        )
        .await?;
    let open_pay = payables
        .approve_payment(db, approver, company2, open_req.id)
        .await?;
    assert_eq!(open_pay.realized_fx_gain_loss, myr("-100.00"));
    let open_after = payables
        .get_document(db, manager, company2, usd_open_doc_id)
        .await?;
    assert_eq!(open_after.outstanding, Some(usd("0.00")));
    assert_eq!(open_after.functional_outstanding, Some(myr("0.00")));
    let doc_id = |reference: &str| {
        opening_docs
            .iter()
            .find(|d| d.party_document_number.as_deref() == Some(reference))
            .expect("opening item")
            .id
    };
    for (day, amount) in [("2026-07-15", "0.01"), ("2026-07-01", "99.99")] {
        payables.apply_credit(db, manager, company2, &json!({
             "reference":format!("APPLY-{day}"), "effective_date":day, "amount":amount,
             "target_document_id":doc_id("FX-BILL"), "credit_document_id":doc_id("FX-CREDIT"),
         })).await?;
    }
    for (index, (paid, booked)) in [("0.96", "0.58"), ("0.03", "0.01"), ("0.01", "0.01")]
        .iter()
        .enumerate()
    {
        let request = payables
            .submit_payment(
                db,
                manager,
                company2,
                &NewPayment {
                    payment_date: date(2026, 7, 20),
                    vendor_id: Some(vendor2),
                    supplier_key: None,
                    paid_from_account_id: cash2,
                    exchange_rate: Some(dec("0.60")),
                    reference: Some(format!("PART-{index}")),
                    description: None,
                    allocations: vec![AllocationInput {
                        document_id: doc_id("FX-SMALL"),
                        amount: usd(paid),
                    }],
                    already_paid: true,
                },
            )
            .await?;
        let payment = payables
            .approve_payment(db, approver, company2, request.id)
            .await?;
        assert_eq!(
            payment.allocations[0].functional_booking_amount,
            Some(myr(booked))
        );
    }
    for reference in ["FX-BILL", "FX-CREDIT", "FX-SMALL"] {
        let settled = payables
            .get_document(db, manager, company2, doc_id(reference))
            .await?;
        assert_eq!(settled.outstanding, Some(Money::ZERO));
        assert_eq!(settled.functional_outstanding, Some(Money::ZERO));
    }
    let tie2 = payables
        .tie_out_control_accounts(
            db,
            manager,
            company2,
            date(2026, 7, 31),
            &BalancePins::default(),
        )
        .await?;
    assert!(
        tie2.tied_out,
        "Company 2 FX opening AP control must tie out: {tie2:?}"
    );
    println!("PASS: staged 17-column FX opening AP import (USD + JPY -> 9,000 MYR) and settlement with realized FX loss (-100 MYR)");
    Ok(())
}

/// Proves aging, control-account tie-out, auditor evidence columns, and live
/// HTML rendering of affected Payables FX pages.
pub async fn prove_reports_and_pages(
    db: &mut Db,
    services: &Services,
    payables: &Payables,
    manager: &Scope,
    company: i64,
    usd_bill1_id: i64,
    req1_id: i64,
) -> Outcome<()> {
    let aged = payables
        .aged_payables(
            db,
            manager,
            company,
            date(2026, 3, 31),
            &AgingQuery::default(),
        )
        .await?;
    assert_eq!(aged.currency_code, "MYR");
    // Open bills on Company 1: usd_bill1 (600 USD = 2,700.00 MYR) + sgd_bill (200 SGD = 670.00 MYR) = 3,370.00 MYR.
    assert_eq!(aged.total, myr("3370.00"));
    let tie_final = payables
        .tie_out_control_accounts(
            db,
            manager,
            company,
            date(2026, 3, 31),
            &BalancePins::default(),
        )
        .await?;
    assert!(tie_final.tied_out, "Final tie-out must pass: {tie_final:?}");

    let ev_docs = payables
        .evidence_page(db, manager, company, "document", Some(100), None)
        .await?;
    assert!(ev_docs.fields.contains(&"exchange_rate"));
    assert!(ev_docs.fields.contains(&"functional_total"));
    let ev_alloc = payables
        .evidence_page(db, manager, company, "allocation", Some(100), None)
        .await?;
    assert!(ev_alloc.fields.contains(&"realized_fx_gain_loss"));

    // Verify rendered HTML on affected Payables pages shows FX provenance cleanly.
    let setup_html = render_page(
        db,
        services,
        manager,
        "setup",
        HashMap::new(),
        HashMap::new(),
    )
    .await?;
    assert!(setup_html.contains("Realized FX gain account"));
    assert!(setup_html.contains("Realized FX loss account"));

    let bills_html = render_page(
        db,
        services,
        manager,
        "bills",
        HashMap::new(),
        HashMap::new(),
    )
    .await?;
    assert!(bills_html.contains("USD"));
    assert!(bills_html.contains("JPY"));
    assert!(bills_html.contains("4,770.00 MYR"));

    let bill_html = render_page(
        db,
        services,
        manager,
        "bill",
        HashMap::from([("id".into(), usd_bill1_id.to_string())]),
        HashMap::new(),
    )
    .await?;
    assert!(bill_html.contains("1 USD = 4.5 MYR"));
    assert!(bill_html.contains("4,770.00 MYR"));

    let pay_html = render_page(
        db,
        services,
        manager,
        "payment",
        HashMap::from([("id".into(), req1_id.to_string())]),
        HashMap::new(),
    )
    .await?;
    assert!(pay_html.contains("1 USD = 4.4 MYR"));
    assert!(pay_html.contains("40.00 MYR gain"));

    let aged_html = render_page(
        db,
        services,
        manager,
        "aged",
        HashMap::new(),
        HashMap::from([("as_of".into(), "2026-03-31".into())]),
    )
    .await?;
    assert!(aged_html.contains("3,370.00 MYR"));
    assert!(aged_html.contains("600.00 USD (2,700.00 MYR)"));
    println!("PASS: aging, tie-out, auditor evidence, and Payables FX pages verified");
    Ok(())
}

/// Proves the live BillForm behavior for foreign-currency debit notes (read-only
/// inherited bill rate, no editable rate field, date changes across different or
/// missing spot rates preserve the bill rate and save cleanly) and for ordinary
/// foreign-currency bills (user-typed rates survive date changes, while untouched
/// auto-filled spot rates refresh on date changes and currency switches).
#[allow(clippy::too_many_arguments)]
pub async fn prove_fx_bill_and_debit_note_forms(
    db: &mut Db,
    services: &Services,
    payables: &Payables,
    manager: &Scope,
    manager_token: &str,
    company: i64,
    usd_vendor: i64,
    expense: i64,
    usd_bill1_id: i64,
) -> Outcome<()> {
    let pages = services.get::<PageService<Scope, Error>>("finance/payables.pages")?;

    // 1. Open Record debit note dialog on posted USD Bill #1 (1 USD = 4.5 MYR).
    let supplier = payables
        .get_document(db, manager, company, usd_bill1_id)
        .await?
        .party;
    assert!(!supplier.code.is_empty(), "the supplier has a code");
    let supplier_fact = format!("{} · {}", supplier.name, supplier.code);
    let mut bill_page = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(manager),
            operation: "bill",
            path: &HashMap::from([("id".into(), usd_bill1_id.to_string())]),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .expect("bill detail live page");
    let _ = bill_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Refresh,
        })
        .await?;
    let opened_dn = bill_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({"type": "show_debit_note"})),
        })
        .await?;
    assert!(opened_dn.html.contains("payables-record-bill-facts"));
    assert!(
        opened_dn.html.contains(&supplier_fact),
        "expected the supplier's name and code in the debit note form"
    );
    assert!(
        opened_dn.html.contains("1 USD = 4.5 MYR"),
        "expected read-only bill exchange rate fact in debit note form"
    );
    assert!(
        !opened_dn.html.contains("payables-record-exchange-rate"),
        "debit note form must not render an editable exchange rate input"
    );
    assert!(
        !opened_dn.html.contains("bill[exchange_rate]"),
        "debit note form must not post bill[exchange_rate]"
    );
    assert!(
        !opened_dn.html.contains("payables-record-currency"),
        "debit note form must not render a currency picker"
    );

    // Change date to 2026-03-10 (where USD spot rate is 4.4000, not 4.5000).
    let dn_other_spot = bill_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({
                "type": "edit",
                "bill[number]": "USD-DN-UI-1",
                "bill[date]": "2026-03-10",
                "bill[description]": "Date changed to different spot rate",
                "bill[line_1_description]": "Allowance",
                "bill[line_1_account]": expense.to_string(),
                "bill[line_1_amount]": "20.00"
            })),
        })
        .await?;
    assert!(dn_other_spot.html.contains("1 USD = 4.5 MYR"));
    assert!(
        dn_other_spot.html.contains("90.00 MYR"),
        "expected book equivalent 90.00 MYR at inherited 4.5 rate"
    );
    assert!(!dn_other_spot.html.contains("payables-record-exchange-rate"));

    // Change date to 2026-02-15 (before any USD spot rate exists) — must keep 4.5 rate.
    let dn_no_spot = bill_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({
                "type": "edit",
                "bill[number]": "USD-DN-UI-1",
                "bill[date]": "2026-02-15",
                "bill[description]": "Date with no spot rate",
                "bill[line_1_description]": "Allowance",
                "bill[line_1_account]": expense.to_string(),
                "bill[line_1_amount]": "20.00"
            })),
        })
        .await?;
    assert!(dn_no_spot.html.contains("90.00 MYR"));
    assert!(!dn_no_spot.html.contains("No spot rate"));

    // Change to 2026-03-22 (after the 2026-03-21 reversal, where USD spot is 4.6500 != 4.5000)
    // and save -> succeeds inheriting the bill's 4.5000 rate.
    let saved_dn = bill_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({
                "type": "save",
                "bill[number]": "USD-DN-UI-1",
                "bill[date]": "2026-03-22",
                "bill[description]": "Saved after date change",
                "bill[line_1_description]": "Allowance",
                "bill[line_1_account]": expense.to_string(),
                "bill[line_1_amount]": "20.00"
            })),
        })
        .await?;
    let dn_redirect = saved_dn.redirect.as_deref().unwrap_or_else(|| {
        panic!(
            "saving debit note after date change must succeed and redirect; html={}",
            saved_dn.html
        )
    });
    let ui_dn_id: i64 = dn_redirect
        .rsplit('/')
        .next()
        .expect("debit note id in redirect")
        .parse()?;
    let ui_dn = payables
        .get_document(db, manager, company, ui_dn_id)
        .await?;
    assert_eq!(ui_dn.document_type, "debit_note");
    assert_eq!(ui_dn.status, "draft");
    assert_eq!(ui_dn.document_date, date(2026, 3, 22));
    assert_eq!(ui_dn.currency_code, "USD");
    assert_eq!(ui_dn.exchange_rate, dec("4.5000"));
    assert_eq!(ui_dn.total, usd("20.00"));
    assert_eq!(ui_dn.functional_total, myr("90.00"));

    // Also confirm /finance/payables/bills?debit_note=<id> opens the same read-only rate fact.
    let bills_dn_html = render_page(
        db,
        services,
        manager,
        "bills",
        HashMap::new(),
        HashMap::from([("debit_note".into(), usd_bill1_id.to_string())]),
    )
    .await?;
    assert!(bills_dn_html.contains("payables-record-bill-facts"));
    assert!(bills_dn_html.contains(&supplier_fact));
    assert!(bills_dn_html.contains("1 USD = 4.5 MYR"));
    assert!(!bills_dn_html.contains("payables-record-exchange-rate"));

    // 2. Ordinary foreign bill form: untouched spot rate updates on date change,
    //    manually typed rate survives date changes, currency switch forces refresh.
    let mut bills_page = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(manager),
            operation: "bills",
            path: &HashMap::new(),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .expect("bills live page");
    let _ = bills_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Refresh,
        })
        .await?;
    let _ = bills_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({"type": "show_record"})),
        })
        .await?;
    let usd_mar2 = bills_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({
                "type": "edit",
                "bill[vendor]": usd_vendor.to_string(),
                "bill[currency]": "USD",
                "bill[date]": "2026-03-02"
            })),
        })
        .await?;
    assert!(
        usd_mar2.html.contains("value=\"4.5\""),
        "expected spot rate 4.5 for USD on 2026-03-02"
    );
    let usd_mar10 = bills_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({
                "type": "edit",
                "bill[vendor]": usd_vendor.to_string(),
                "bill[currency]": "USD",
                "bill[date]": "2026-03-10",
                "bill[exchange_rate]": "4.5"
            })),
        })
        .await?;
    assert!(
        usd_mar10.html.contains("value=\"4.4\""),
        "untouched auto-filled spot rate must refresh when bill date changes"
    );
    let typed_rate = bills_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({
                "type": "edit",
                "bill[vendor]": usd_vendor.to_string(),
                "bill[currency]": "USD",
                "bill[date]": "2026-03-10",
                "bill[exchange_rate]": "4.5555"
            })),
        })
        .await?;
    assert!(typed_rate.html.contains("value=\"4.5555\""));
    assert!(!typed_rate.html.contains("Spot rate from"));
    let date_after_typed = bills_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({
                "type": "edit",
                "bill[vendor]": usd_vendor.to_string(),
                "bill[currency]": "USD",
                "bill[date]": "2026-03-20",
                "bill[exchange_rate]": "4.5555"
            })),
        })
        .await?;
    assert!(
        date_after_typed.html.contains("value=\"4.5555\""),
        "user-typed exchange rate must survive a bill date change"
    );
    let jpy_switch = bills_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({
                "type": "edit",
                "bill[vendor]": usd_vendor.to_string(),
                "bill[currency]": "JPY",
                "bill[date]": "2026-03-20",
                "bill[exchange_rate]": "4.5555"
            })),
        })
        .await?;
    assert!(
        jpy_switch.html.contains("value=\"0.029\""),
        "switching bill currency must refresh the spot rate"
    );
    let _ = bills_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({
                "type": "edit",
                "bill[vendor]": usd_vendor.to_string(),
                "bill[currency]": "USD",
                "bill[date]": "2026-03-10"
            })),
        })
        .await?;
    let _ = bills_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({
                "type": "edit",
                "bill[vendor]": usd_vendor.to_string(),
                "bill[number]": "USD-UI-MANUAL-RATE",
                "bill[currency]": "USD",
                "bill[date]": "2026-03-10",
                "bill[exchange_rate]": "4.5555",
                "bill[line_1_description]": "Custom rate item",
                "bill[line_1_account]": expense.to_string(),
                "bill[line_1_amount]": "10.00"
            })),
        })
        .await?;
    let _ = bills_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({
                "type": "edit",
                "bill[vendor]": usd_vendor.to_string(),
                "bill[number]": "USD-UI-MANUAL-RATE",
                "bill[currency]": "USD",
                "bill[date]": "2026-03-20",
                "bill[due]": "2026-04-19",
                "bill[exchange_rate]": "4.5555",
                "bill[line_1_description]": "Custom rate item",
                "bill[line_1_account]": expense.to_string(),
                "bill[line_1_amount]": "10.00"
            })),
        })
        .await?;
    let saved_bill = bills_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: manager_token,
            input: LiveInput::Event(&json!({
                "type": "save",
                "bill[vendor]": usd_vendor.to_string(),
                "bill[number]": "USD-UI-MANUAL-RATE",
                "bill[currency]": "USD",
                "bill[date]": "2026-03-20",
                "bill[due]": "2026-04-19",
                "bill[exchange_rate]": "4.5555",
                "bill[line_1_description]": "Custom rate item",
                "bill[line_1_account]": expense.to_string(),
                "bill[line_1_amount]": "10.00"
            })),
        })
        .await?;
    let bill_redirect = saved_bill.redirect.as_deref().unwrap_or_else(|| {
        panic!(
            "saving bill with preserved manual rate must succeed; html={}",
            saved_bill.html
        )
    });
    let ui_bill_id: i64 = bill_redirect
        .rsplit('/')
        .next()
        .expect("bill id in redirect")
        .parse()?;
    let ui_bill = payables
        .get_document(db, manager, company, ui_bill_id)
        .await?;
    assert_eq!(ui_bill.currency_code, "USD");
    assert_eq!(ui_bill.exchange_rate, dec("4.5555"));
    assert_eq!(ui_bill.document_date, date(2026, 3, 20));
    println!("PASS: foreign-currency debit note form (read-only bill rate, date-change save) and bill manual-rate preservation verified");
    Ok(())
}

/// Proves JPY 0-dp and USD 2-dp payments, mixed-currency payment batch refusal,
/// and single-currency JPY payment batch CSV export & confirmation.
#[allow(clippy::too_many_arguments)]
pub async fn prove_fx_payment_batches(
    db: &mut Db,
    payables: &Payables,
    manager: &Scope,
    approver: &Scope,
    company: i64,
    cash: i64,
    jpy_vendor: i64,
    usd_vendor: i64,
    jpy_bill1_id: i64,
    usd_bill2_id: i64,
) -> Outcome<()> {
    let jpy_req = payables
        .submit_payment(
            db,
            manager,
            company,
            &NewPayment {
                payment_date: date(2026, 3, 15),
                vendor_id: Some(jpy_vendor),
                supplier_key: None,
                paid_from_account_id: cash,
                exchange_rate: None,
                reference: Some("JPY-PAY-1".into()),
                description: Some("Full JPY payment at 0.0290 (FX gain 150.00 MYR)".into()),
                allocations: vec![AllocationInput {
                    document_id: jpy_bill1_id,
                    amount: jpy("150000"),
                }],
                already_paid: false,
            },
        )
        .await?;
    let jpy_pay = payables
        .approve_payment(db, approver, company, jpy_req.id)
        .await?;
    assert_eq!(jpy_pay.currency_code, "JPY");
    assert_eq!(jpy_pay.functional_amount, myr("4350.00"));
    assert_eq!(jpy_pay.realized_fx_gain_loss, myr("150.00"));

    let usd2_req = payables
        .submit_payment(
            db,
            manager,
            company,
            &NewPayment {
                payment_date: date(2026, 3, 15),
                vendor_id: Some(usd_vendor),
                supplier_key: None,
                paid_from_account_id: cash,
                exchange_rate: Some(dec("4.5000")),
                reference: Some("USD-PAY-2".into()),
                description: Some("Full USD bill #2 payment".into()),
                allocations: vec![AllocationInput {
                    document_id: usd_bill2_id,
                    amount: usd("100.00"),
                }],
                already_paid: false,
            },
        )
        .await?;
    let usd2_pay = payables
        .approve_payment(db, approver, company, usd2_req.id)
        .await?;
    assert_eq!(usd2_pay.realized_fx_gain_loss, myr("5.55"));

    // Mixed-currency payment batch refused.
    let mixed_batch = payables
        .create_payment_batch(
            db,
            approver,
            company,
            &NewPaymentBatch {
                payment_date: date(2026, 3, 16),
                paid_from_account_id: cash,
                format_key: GENERIC_CSV_FORMAT.into(),
                payment_ids: vec![jpy_pay.id, usd2_pay.id],
                reference: Some("MIXED-BAD".into()),
                description: None,
            },
        )
        .await;
    assert!(matches!(mixed_batch, Err(PayablesError::Invalid(_))));

    // Single-currency JPY payment batch -> export CSV with 0-decimal JPY amount -> confirm.
    let jpy_batch = payables
        .create_payment_batch(
            db,
            approver,
            company,
            &NewPaymentBatch {
                payment_date: date(2026, 3, 16),
                paid_from_account_id: cash,
                format_key: GENERIC_CSV_FORMAT.into(),
                payment_ids: vec![jpy_pay.id],
                reference: Some("BATCH-JPY-1".into()),
                description: Some("JPY supplier run".into()),
            },
        )
        .await?;
    assert_eq!(jpy_batch.currency_code, "JPY");
    assert_eq!(jpy_batch.total_amount, jpy("150000"));
    assert_eq!(jpy_batch.functional_total_amount, myr("4350.00"));
    let exported_jpy = payables
        .export_payment_batch(db, approver, company, jpy_batch.id)
        .await?;
    let jpy_file = payables
        .read_payment_batch_export(db, manager, company, exported_jpy.id)
        .await?;
    let jpy_csv = String::from_utf8(jpy_file.bytes)?;
    assert!(
        jpy_csv.contains("\"JPY\",150000,"),
        "JPY batch export must format 0 dp: {jpy_csv}"
    );
    let conf_csv = format!(
        "line_number,payment_number,amount,status,bank_reference\r\n1,{},150000,accepted,BANK-JPY-01\r\n",
        jpy_pay.payment_number
    );
    let confirmed_jpy = payables
        .confirm_payment_batch(
            db,
            approver,
            company,
            jpy_batch.id,
            &BatchConfirmationInput {
                file_name: "jpy-return.csv".into(),
                content_type: Some("text/csv".into()),
                bytes: conf_csv.into_bytes(),
            },
        )
        .await?;
    assert_eq!(confirmed_jpy.status, "confirmed");
    println!("PASS: single-currency JPY payment batch export (0 dp) & confirmation + mixed-currency refusal");
    Ok(())
}

/// Proves FX bill validation refusals (missing spot rate, zero rate,
/// book currency rate != 1, and 0-dp JPY fractional amount refusal).
#[allow(clippy::too_many_arguments)]
pub async fn prove_fx_bill_refusals(
    db: &mut Db,
    payables: &Payables,
    manager: &Scope,
    company: i64,
    usd_vendor: i64,
    jpy_vendor: i64,
    expense: i64,
) -> Outcome<()> {
    let missing_rate = payables
        .create_bill(
            db,
            manager,
            company,
            &NewDocument {
                vendor_id: Some(usd_vendor),
                party_document_number: Some("EUR-MISSING-RATE".into()),
                document_date: date(2026, 3, 2),
                due_date: Some(date(2026, 4, 1)),
                currency_code: Some("EUR".into()),
                exchange_rate: None,
                description: None,
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "EUR line".into(),
                    account_id: expense,
                    amount: usd("100.00"),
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
    assert!(matches!(missing_rate, Err(PayablesError::Invalid(_))));

    let zero_rate = payables
        .create_bill(
            db,
            manager,
            company,
            &NewDocument {
                vendor_id: Some(usd_vendor),
                party_document_number: Some("USD-ZERO-RATE".into()),
                document_date: date(2026, 3, 2),
                due_date: Some(date(2026, 4, 1)),
                currency_code: Some("USD".into()),
                exchange_rate: Some(dec("0")),
                description: None,
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Zero rate".into(),
                    account_id: expense,
                    amount: usd("100.00"),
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
    assert!(matches!(zero_rate, Err(PayablesError::Invalid(_))));

    let book_bad_rate = payables
        .create_bill(
            db,
            manager,
            company,
            &NewDocument {
                vendor_id: Some(usd_vendor),
                party_document_number: Some("MYR-BAD-RATE".into()),
                document_date: date(2026, 3, 2),
                due_date: Some(date(2026, 4, 1)),
                currency_code: Some("MYR".into()),
                exchange_rate: Some(dec("1.5")),
                description: None,
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Book rate".into(),
                    account_id: expense,
                    amount: myr("100.00"),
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
    assert!(matches!(book_bad_rate, Err(PayablesError::Invalid(_))));

    let bad_jpy_precision = payables
        .create_bill(
            db,
            manager,
            company,
            &NewDocument {
                vendor_id: Some(jpy_vendor),
                party_document_number: Some("JPY-BAD-DP".into()),
                document_date: date(2026, 3, 2),
                due_date: Some(date(2026, 4, 1)),
                currency_code: Some("JPY".into()),
                exchange_rate: None,
                description: None,
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Fractional yen".into(),
                    account_id: expense,
                    amount: usd("1000.50"),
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
    assert!(matches!(bad_jpy_precision, Err(PayablesError::Invalid(_))));
    println!("PASS: FX bill validation refusals (missing spot rate, zero rate, book rate != 1, JPY decimal precision)");
    Ok(())
}
