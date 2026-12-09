//! NU1: one disposable browser fixture for the Finance click-through sweep.
//! Run with DATABASE_URL, APP_ORIGIN, BIND_ADDR and BILIBI_SETTINGS_KEY.
//! Identity fixture SQL only; every Finance record is created by its facade.
use bilibi_authz::{RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_database::Error;
use bilibi_finance_attachments::{Attachments, NewFile};
use bilibi_finance_ledger::{
    AccountType, EntryOwner, Ledger, Money, NewAccount, NewEntry, NewLine, PostOptions,
};
use bilibi_finance_payables::{
    DocumentLineInput, NewDocument, Payables, Settings, SettingsInput, DOCUMENT_SOURCE,
};
use bilibi_finance_reconciliation::{NewBankAccount, Reconciliation};
use bilibi_finance_walkthrough_fixture::{attachments::configure_storage, install, sign_in};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{PageRequest, PageService};
use jiff::civil::date;
use serde_json::json;
use std::collections::HashMap;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reconciliation_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reports_roles!();
macro_rules! browser_roles {
    ($id:literal, $module:literal, $caps:path) => {
        inventory::submit! { Contribution::new(VOCABULARY,$id,Provenance {module:$module,source:file!(),line:line!()},&VocabularyContribution {
            domains:&[],verbs:&[],capabilities:&[],system_principals:&[],roles:&[
                RoleDefinition {code:"manager",name:"manager",description:"Walkthrough fixture role",grant_all:false,capabilities:&$caps},
            ],
        }) }
    };
}
browser_roles!(
    "walkthrough.browser.einvoice",
    "finance/einvoice",
    bilibi_finance_einvoice::CAPABILITIES
);
browser_roles!(
    "walkthrough.browser.assets",
    "finance/fixed_assets",
    bilibi_finance_fixed_assets::CAPABILITIES
);
browser_roles!(
    "walkthrough.browser.payroll",
    "finance/payroll",
    bilibi_finance_payroll::CAPABILITIES
);
browser_roles!(
    "walkthrough.browser.receivables",
    "finance/receivables",
    bilibi_finance_receivables::CAPABILITIES
);
browser_roles!(
    "walkthrough.browser.sst",
    "finance/sst",
    bilibi_finance_sst::CAPABILITIES
);
inventory::submit! { Contribution::new(VOCABULARY,"walkthrough.fixture.finance.browser",Provenance {module:"finance/ledger",source:file!(),line:line!()},&VocabularyContribution {
    domains:&[],verbs:&[],capabilities:&[],system_principals:&[],roles:&[
        RoleDefinition {code:"viewer",name:"viewer",description:"Walkthrough fixture role",grant_all:false,capabilities:&[
            "finance.ledger.view", "finance.attachments.view", "finance.payables.view", "finance.receivables.view",
            "finance.einvoice.view", "finance.fixed-assets.view", "finance.payroll.view",
            "finance.reconciliation.view", "finance.sst.view",
        ]},
    ],
}) }

const COMPANY: i64 = 100;

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

async fn setup_page(
    db: &mut bilibi_database::Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
    operation: &'static str,
) -> Outcome<String> {
    let none = HashMap::new();
    Ok(pages
        .0
        .render(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path: &none,
            query: &none,
            body: &[],
            framed: false,
        })
        .await?
        .html
        .to_string())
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
    let origin = std::env::var("APP_ORIGIN")?;
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    let services = &app.services;
    install(db, services).await?;
    db.get().await?.batch_execute(
        "INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES(4,1,'person_4','Alex Admin','human','admin@example.test'),(5,1,'person_5','Lee Viewer','human','viewer@example.test') ON CONFLICT DO NOTHING;
         INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title,work_email) VALUES(3,1,4,1,'Reviewer','admin@example.test'),(4,1,5,1,'Reader','viewer@example.test') ON CONFLICT DO NOTHING;
         UPDATE users SET person_id=4 WHERE tenant_id=1 AND id=4 AND person_id IS NULL; INSERT INTO user_desks(tenant_id,person_id,company_id) SELECT tenant_id,person_id,1 FROM users WHERE tenant_id=1 AND id=4 AND person_id IS NOT NULL ON CONFLICT DO NOTHING;
         UPDATE users SET person_id=5 WHERE tenant_id=1 AND id=2 AND person_id IS NULL; INSERT INTO user_desks(tenant_id,person_id,company_id) SELECT tenant_id,person_id,1 FROM users WHERE tenant_id=1 AND id=2 AND person_id IS NOT NULL ON CONFLICT DO NOTHING;
         SELECT setval(pg_get_serial_sequence('persons','id'),(SELECT max(id) FROM persons));
         SELECT setval(pg_get_serial_sequence('person_affiliations','id'),(SELECT max(id) FROM person_affiliations))"
    ).await?;
    // Tenant 2 is an ordinary tenant. Neither browser account is an operator.
    db.get().await?.batch_execute(
        "INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES(6,2,'person_6','Other Manager','human','manager@other.example.test'),(7,2,'person_7','Other Reviewer','human','reviewer@other.example.test'),(8,2,'person_8','Other Reader','human','viewer@other.example.test') ON CONFLICT DO NOTHING;
         INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title) VALUES(5,2,6,100,'Recorder'),(6,2,7,100,'Reviewer'),(7,2,8,100,'Reader') ON CONFLICT DO NOTHING;
         UPDATE users SET person_id=6 WHERE tenant_id=2 AND id=5 AND person_id IS NULL; INSERT INTO user_desks(tenant_id,person_id,company_id) SELECT tenant_id,person_id,100 FROM users WHERE tenant_id=2 AND id=5 AND person_id IS NOT NULL ON CONFLICT DO NOTHING;
         INSERT INTO user_identities(kind,email,password_hash,last_tenant_id) SELECT 'staff','reviewer@other.example.test',i.password_hash,2 FROM users u JOIN user_identities i ON i.id=u.identity_id WHERE u.id=5 ON CONFLICT DO NOTHING; INSERT INTO users(id,tenant_id,name,identity_id,person_id) SELECT 8,2,'Other Reviewer',id,7 FROM user_identities WHERE kind='staff' AND lower(email)='reviewer@other.example.test' ON CONFLICT DO NOTHING; INSERT INTO user_desks(tenant_id,person_id,company_id) SELECT tenant_id,person_id,100 FROM users WHERE tenant_id=2 AND id=8 AND person_id IS NOT NULL ON CONFLICT DO NOTHING;
         INSERT INTO user_identities(kind,email,password_hash,last_tenant_id) SELECT 'staff','viewer@other.example.test',i.password_hash,2 FROM users u JOIN user_identities i ON i.id=u.identity_id WHERE u.id=5 ON CONFLICT DO NOTHING; INSERT INTO users(id,tenant_id,name,identity_id,person_id) SELECT 9,2,'Other Reader',id,8 FROM user_identities WHERE kind='staff' AND lower(email)='viewer@other.example.test' ON CONFLICT DO NOTHING; INSERT INTO user_desks(tenant_id,person_id,company_id) SELECT tenant_id,person_id,100 FROM users WHERE tenant_id=2 AND id=9 AND person_id IS NOT NULL ON CONFLICT DO NOTHING;
         INSERT INTO principal_roles(tenant_id,user_id,role_id) SELECT 2,8,id FROM roles WHERE tenant_id=2 AND code='admin' ON CONFLICT DO NOTHING;
         INSERT INTO principal_roles(tenant_id,user_id,role_id) SELECT 2,9,id FROM roles WHERE tenant_id=2 AND code='viewer' ON CONFLICT DO NOTHING;
         SELECT setval(pg_get_serial_sequence('persons','id'),(SELECT max(id) FROM persons));
         SELECT setval(pg_get_serial_sequence('person_affiliations','id'),(SELECT max(id) FROM person_affiliations));
         SELECT setval(pg_get_serial_sequence('users','id'),(SELECT max(id) FROM users))"
    ).await?;
    let manager = sign_in(db, services, 2, 5).await?;
    let admin = sign_in(db, services, 2, 8).await?;
    let operator = sign_in(db, services, 1, 4).await?;
    let setup_pages = services.get::<PageService<Scope, Error>>("finance/reports.setup-pages")?;
    let start = setup_page(db, &setup_pages, &manager, "setup").await?;
    assert!(start.contains("Start here") && !start.contains("home-assistant"));
    let details = setup_page(db, &setup_pages, &manager, "details").await?;
    assert!(details.contains("Start here") && !details.contains("id=\"setup-home\""));
    println!("Finance setup: before the required steps, /finance/setup and its details show the checklist with no Finance home link");
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let book = match ledger.get_book(db, &manager, COMPANY).await {
        Err(bilibi_finance_ledger::LedgerError::BookNotOpen) => {
            ledger
                .open_book(
                    db,
                    &manager,
                    COMPANY,
                    &bilibi_finance_ledger::NewBook {
                        currency_code: "MYR".into(),
                        minor_units: 2,
                    },
                )
                .await?
        }
        other => other?,
    };
    let existing = ledger.list_accounts(db, &manager, COMPANY).await?;
    for (code, name, kind, retained) in bilibi_finance_walkthrough_fixture::CHART {
        if !existing.iter().any(|a| a.code == code) {
            let mut account = NewAccount::new(code, name, kind);
            account.retained_earnings = retained;
            ledger
                .create_account(db, &manager, COMPANY, &account)
                .await?;
        }
    }
    if ledger
        .list_fiscal_years(db, &manager, COMPANY)
        .await?
        .is_empty()
    {
        ledger
            .open_fiscal_year(
                db,
                &manager,
                COMPANY,
                &bilibi_finance_ledger::NewFiscalYear {
                    start_date: Some(date(2026, 1, 1)),
                    end_date: None,
                },
            )
            .await?;
    }
    // This fixture's first year is 2026. Check the real Reports page while
    // that year contains today; the browser fixture is also used in later years.
    if jiff::Zoned::now().date().year() == 2026 {
        let years = ledger.list_fiscal_years(db, &manager, COMPANY).await?;
        assert_eq!(
            years.len(),
            1,
            "the preset proof needs a first-year company"
        );
        let pages = services.get::<PageService<Scope, Error>>("finance/reports.pages")?;
        let html = setup_page(db, &pages, &manager, "reports").await?;
        assert!(html.contains("This financial year"));
        assert!(html.contains("Year to date"));
        assert!(!html.contains("Last financial year"));
        println!("Reports first year: current-year and year-to-date choices available, previous year absent");
    }
    let installed = bilibi_finance_walkthrough_fixture::Installed {
        book,
        accounts: ledger.list_accounts(db, &manager, COMPANY).await?,
    };
    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .map(|a| a.id)
            .ok_or(Error::NotFound)
    };
    let root = std::env::var("FINANCE_UI_STORAGE")?;
    std::fs::create_dir_all(&root)?;
    std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    configure_storage(db, services, &operator, &root).await?;
    let payables = services.get::<Payables>(bilibi_finance_payables::SERVICE)?;
    if payables
        .list_tax_codes(db, &manager, COMPANY)
        .await?
        .is_empty()
    {
        payables
            .create_tax_code(
                db,
                &manager,
                COMPANY,
                &bilibi_finance_payables::NewTaxCode {
                    code: "INPUT".into(),
                    details: bilibi_finance_payables::TaxCodeDetails {
                        name: "Input tax".into(),
                        rate: "10".into(),
                        account_id: account("2100")?,
                        active: true,
                        reason: None,
                    },
                },
            )
            .await?;
    }
    // Receivables sample data for the receivables pages: a chart default,
    // numbering, a tax code, four customers, invoices (drafts and issued, one
    // credited), receipts (one reversed). Every record is made by its facade.
    let ar = services
        .get::<bilibi_finance_receivables::Receivables>(bilibi_finance_receivables::SERVICE)?;
    if ar.list_customers(db, &manager, COMPANY).await?.is_empty() {
        ar.configure(db,
            &manager,
            COMPANY,
            &json!({"receivable_account_id": account("1100")?, "income_account_id": account("4000")?, "invoice_layout":{"address":"12 Market Way, Kuala Lumpur"}}),
        )
        .await?;
        let invoices = ar.create_series(db, &manager, COMPANY, &json!({"code":"INV","name":"Invoices","kind":"invoice","prefix":"INV-","number_width":5})).await?;
        let credits = ar.create_series(db, &manager, COMPANY, &json!({"code":"CN","name":"Credit notes","kind":"credit_note","prefix":"CN-","number_width":5})).await?;
        let receipts = ar.create_series(db, &manager, COMPANY, &json!({"code":"RCP","name":"Receipts","kind":"payment","prefix":"RCP-","number_width":5})).await?;
        let tax = ar.create_tax_code(db, &manager, COMPANY, &json!({"code":"SVC","name":"Service tax","rate":"6","account_id":account("2100")?})).await?;
        // Each customer is a Core company of this tenant, with a billing
        // address in Core Address; the first two are recorded as customers
        // of Company 100 in Companies; Finance records the remaining links
        // atomically. The fifth is pending (new invoices refused).
        let companies = services.get::<bilibi_company::CompanyService>(bilibi_company::SERVICE)?;
        let addresses = services.get::<bilibi_address::AddressService>(bilibi_address::SERVICE)?;
        let customer_role = companies
            .relationship_roles(db, &manager, false)
            .await?
            .into_iter()
            .find(|role| role.code == "customer")
            .map(|role| role.id)
            .ok_or(Error::NotFound)?;
        let mut customer = Vec::new();
        for (n, (_code, name, terms, email, city, status, related)) in [
            (
                "ACME",
                "Acme Trading Sdn Bhd",
                30,
                "accounts@acme.example.test",
                "Kuala Lumpur",
                "active",
                true,
            ),
            (
                "BORNEO",
                "Borneo Supplies",
                14,
                "ap@borneo.example.test",
                "Kuching",
                "active",
                true,
            ),
            (
                "CAHAYA",
                "Cahaya Retail",
                0,
                "hello@cahaya.example.test",
                "Penang",
                "active",
                false,
            ),
            (
                "DELTA",
                "Delta Works",
                45,
                "finance@delta.example.test",
                "Johor Bahru",
                "active",
                true,
            ),
            (
                "EMAS",
                "Emas Ventures",
                30,
                "admin@emas.example.test",
                "Ipoh",
                "pending",
                false,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let created = match companies
                .create_company(
                    db,
                    &manager,
                    &bilibi_company::NewCompany {
                        name: name.into(),
                        status: Some(status.into()),
                        email: Some(email.into()),
                        phone: Some(format!("+60 3 5555 01{n:02}")),
                        tax_id: Some(format!("C{:08}", 25_000_000 + n)),
                        registration_number: Some(format!("20240100{:04}", 100 + n)),
                        ..bilibi_company::NewCompany::default()
                    },
                )
                .await?
            {
                bilibi_company::CreateOutcome::Created(company) => company,
                bilibi_company::CreateOutcome::Refused(errors) => {
                    return Err(format!("company {name} refused: {errors:?}").into());
                }
            };
            let target = bilibi_address::PartyId::Organisation(
                bilibi_address::OrganisationId::new(created.id)?,
            );
            addresses
                .create_and_attach(
                    db,
                    &manager,
                    target,
                    &bilibi_address::AddressInput {
                        line1: Some(format!("{} Jalan Contoh", 12 + n)),
                        locality: Some(city.into()),
                        postcode: Some("50000".into()),
                        ..bilibi_address::AddressInput::default()
                    },
                    &bilibi_address::AttachmentInput {
                        kinds: vec![bilibi_address::AddressKind::Billing],
                        is_primary: true,
                        ..bilibi_address::AttachmentInput::default()
                    },
                )
                .await
                .map_err(|e| format!("billing address for {name}: {e:?}"))?;
            if related {
                companies
                    .assign_relationship(
                        db,
                        &manager,
                        &bilibi_party::RelationshipInput {
                            source_organisation_id: bilibi_party::OrganisationId::new(COMPANY)?,
                            target: bilibi_party::PartyId::Organisation(
                                bilibi_party::OrganisationId::new(created.id)?,
                            ),
                            role_id: customer_role,
                            dates: bilibi_party::EffectiveDates::new(None, None)?,
                        },
                    )
                    .await
                    .map_err(|e| format!("customer relationship for {name}: {e:?}"))?;
            }
            customer.push(
                ar.create_customer(db,
                    &manager,
                    COMPANY,
                    &json!({"record_kind":"company","record_id": created.id, "payment_terms_days": terms}),
                )
                .await?,
            );
        }
        let draft = async |db: &mut bilibi_database::Db,
                           customer: i64,
                           date: &str,
                           lines: serde_json::Value| {
            let attrs = json!({"kind":"invoice","series_id":invoices.id,"customer_id":customer,"issue_date":date,"lines":lines});
            ar.create_draft(db, &manager, COMPANY, &attrs).await
        };
        let lines = |n: &str, price: &str, taxed: bool| {
            let mut line = json!({"description":"Consulting","quantity":n,"unit_price":price});
            if taxed {
                line["tax_code_id"] = json!(tax.id)
            }
            json!([line, {"description":"Travel","quantity":"1","unit_price":"80.00"}])
        };
        let mut issued = Vec::new();
        for (who, date, n, price, taxed) in [
            (0, "2026-07-01", "10", "150.00", true),
            (0, "2026-09-15", "5", "200.00", true),
            (1, "2026-08-10", "4", "320.00", false),
            (2, "2026-10-05", "2", "99.90", true),
            (3, "2026-05-20", "8", "175.00", true),
        ] {
            let d = draft(db, customer[who].id, date, lines(n, price, taxed)).await?;
            issued.push(ar.issue_document(db, &manager, COMPANY, d.id).await?);
        }
        let credit = ar.create_draft(db, &manager, COMPANY, &json!({
            "kind":"credit_note","series_id":credits.id,"customer_id":customer[0].id,
            "credited_document_id":issued[1].id,"issue_date":"2026-09-25","description":"Travel not charged",
            "lines":[{"description":"Travel not charged","quantity":"1","unit_price":"80.00"}]
        })).await?;
        ar.issue_document(db, &manager, COMPANY, credit.id).await?;
        draft(db, customer[2].id, "2026-10-18", lines("3", "120.00", true)).await?;
        ar.create_draft(
            db,
            &manager,
            COMPANY,
            &json!({"kind":"invoice","series_id":invoices.id,"customer_id":customer[3].id}),
        )
        .await?;
        let first = ar.record_payment(db, &manager, COMPANY, &json!({
            "series_id":receipts.id,"customer_id":customer[0].id,"payment_date":"2026-08-05",
            "amount":issued[0].total.to_string(),"deposit_account_id":account("1000")?,
            "reference":"TRF 88121","allocations":[{"document_id":issued[0].id,"amount":issued[0].total.to_string()}]
        })).await?;
        ar.record_payment(db, &manager, COMPANY, &json!({
            "series_id":receipts.id,"customer_id":customer[1].id,"payment_date":"2026-09-01",
            "amount":"500.00","deposit_account_id":account("1000")?,
            "reference":"Cheque 4471","allocations":[{"document_id":issued[2].id,"amount":"500.00"}]
        })).await?;
        let wrong = ar.record_payment(db, &manager, COMPANY, &json!({
            "series_id":receipts.id,"customer_id":customer[3].id,"payment_date":"2026-10-02",
            "amount":"100.00","deposit_account_id":account("1000")?,
            "reference":"Posted twice","allocations":[{"document_id":issued[4].id,"amount":"100.00"}]
        })).await?;
        ar.reverse_payment(
            db,
            &manager,
            COMPANY,
            wrong.id,
            &json!({"reversal_date":"2026-10-03","reason":"Bank reversed the transfer"}),
        )
        .await?;
        println!(
            "Receivables: /finance/receivables/invoices (first receipt {})",
            first.id
        );
    }
    if std::env::args().any(|arg| arg == "journals") {
        bilibi_finance_walkthrough_fixture::initialize_journal_approvals(
            db, services, &manager, COMPANY,
        )
        .await?;
        let payroll =
            services.get::<bilibi_finance_payroll::Payroll>(bilibi_finance_payroll::SERVICE)?;
        if !payroll
            .list_postings(db, &manager, COMPANY)
            .await?
            .iter()
            .any(|posting| posting.source_kind == "payroll_run" && posting.source_id == 9004)
        {
            historical_payroll(
                db,
                &ledger,
                &manager,
                account("5000")?,
                account("2000")?,
                installed.book.minor_units,
            )
            .await?;
        }
        println!("Journals browser fixture: {origin}; manager@other.example.test and reviewer@other.example.test; walkthrough password");
        axum::serve(
            tokio::net::TcpListener::bind(std::env::var("BIND_ADDR")?).await?,
            bilibi_web::staff_router(app),
        )
        .await?;
        return Ok(());
    }
    if std::env::args().any(|arg| arg == "serve") {
        let _authority = bilibi_finance_walkthrough_fixture::browser::prepare_einvoice(
            &pool, db, services, &manager, &operator, COMPANY,
        )
        .await?;
        axum::serve(
            tokio::net::TcpListener::bind(std::env::var("BIND_ADDR")?).await?,
            bilibi_web::staff_router(app),
        )
        .await?;
        return Ok(());
    }
    payables
        .put_settings(
            db,
            &manager,
            COMPANY,
            &SettingsInput {
                settings: Settings {
                    payable_account_id: account("2000")?,
                    quantity_tolerance: None,
                    price_tolerance: None,
                    realized_fx_gain_account_id: None,
                    realized_fx_loss_account_id: None,
                    supplier_advance_account_id: None,
                },
                reason: None,
            },
        )
        .await?;
    for n in 1..=3 {
        let vendor_id = bilibi_finance_walkthrough_fixture::vendors::vendor(
            db,
            services,
            &manager,
            COMPANY,
            "browser-supplier",
            "Paper supplier",
        )
        .await?;
        let bill = payables
            .create_bill(
                db,
                &manager,
                COMPANY,
                &NewDocument {
                    vendor_id: Some(vendor_id),
                    party_document_number: Some(format!("BROWSER-{n}")),
                    document_date: date(2026, 10, 1),
                    due_date: Some(date(2026, 10, 31)),
                    currency_code: None,
                    exchange_rate: None,
                    description: Some("Browser walkthrough".into()),
                    lines: vec![DocumentLineInput {
                        tariff_code: None,
                        description: "Office supplies".into(),
                        account_id: account("5000")?,
                        amount: Money::parse("72.50", installed.book.minor_units)?,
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
        // Approving posts in the same press, so bills 2 and 3 are in the books.
        if n > 1 {
            bilibi_finance_walkthrough_fixture::payables::approve_then_post(
                db, &payables, &admin, &manager, COMPANY, bill.id,
            )
            .await?;
        }
        let attachments = services.get::<Attachments>(bilibi_finance_attachments::SERVICE)?;
        let attachment = attachments
            .attach(
                db,
                &manager,
                COMPANY,
                DOCUMENT_SOURCE,
                bill.id,
                &NewFile {
                    file_name: format!("supplier-{n}.txt"),
                    content: b"Source document for browser proof".to_vec(),
                    content_type: Some("text/plain".into()),
                },
            )
            .await?;
        if n == 1 {
            attachments
                .place_hold(db, &manager, COMPANY, attachment.id, "Browser review")
                .await?;
        }
        println!("Bill {n}: /finance/payables/bills/{}", bill.id);
    }
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let cost = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1200", "Equipment cost", AccountType::Asset),
        )
        .await?;
    let accumulated = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1290", "Accumulated depreciation", AccountType::Asset),
        )
        .await?;
    // A posted bill that bought equipment and is not yet registered: "+ Asset"
    // offers its line under "Bought on".
    let vendor_id = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "browser-supplier",
        "Paper supplier",
    )
    .await?;
    let laptop = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &NewDocument {
                vendor_id: Some(vendor_id),
                party_document_number: Some("BROWSER-LAPTOP".into()),
                document_date: date(2026, 10, 15),
                due_date: Some(date(2026, 11, 14)),
                currency_code: None,
                exchange_rate: None,
                description: Some("Office laptop".into()),
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Laptop for the accounts team".into(),
                    account_id: cost.id,
                    amount: Money::parse("4200", installed.book.minor_units)?,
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
    bilibi_finance_walkthrough_fixture::payables::approve_then_post(
        db, &payables, &admin, &manager, COMPANY, laptop.id,
    )
    .await?;
    let entry = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 10, 1),
                description: "Equipment acquisition".into(),
                reference: None,
                lines: vec![
                    NewLine::debit(cost.id, Money::parse("120", installed.book.minor_units)?),
                    NewLine::credit(
                        account("3000")?,
                        Money::parse("120", installed.book.minor_units)?,
                    ),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    println!(
        "Acquisition entry {}, line 1; cost {}; accumulated {}",
        entry.id, cost.id, accumulated.id
    );
    let assets = services
        .get::<bilibi_finance_fixed_assets::FixedAssets>(bilibi_finance_fixed_assets::SERVICE)?;
    let revision = assets
        .create_category(
            db,
            &manager,
            COMPANY,
            "Walkthrough equipment",
            &bilibi_finance_fixed_assets::RevisionInput {
                cost_account_id: cost.id,
                accumulated_account_id: accumulated.id,
                expense_account_id: account("5000")?,
                gain_account_id: account("4000")?,
                loss_account_id: account("5000")?,
                assumptions: bilibi_finance_fixed_assets::Assumptions {
                    method: bilibi_finance_fixed_assets::Method::StraightLine,
                    life_months: 3,
                    annual_rate: None,
                },
                reason: "Initial browser assumptions".into(),
            },
        )
        .await?;
    let asset = assets
        .acquire_from_entry(
            db,
            &manager,
            COMPANY,
            entry.id,
            1,
            &bilibi_finance_fixed_assets::AcquisitionInput {
                category_revision_id: revision.id,
                description: "Walkthrough equipment".into(),
                in_service_date: date(2026, 10, 1),
                residual_value: None,
                method: None,
                life_months: None,
                annual_rate: None,

                dimensions: Vec::new(),
            },
        )
        .await?;
    bilibi_finance_walkthrough_fixture::browser::prove_messages(db, services, &manager, asset.id)
        .await?;
    println!("Asset: /finance/fixed-assets/register/{}", asset.id);
    let bank = services.get::<Reconciliation>(bilibi_finance_reconciliation::SERVICE)?.create_bank_account(db, &manager, COMPANY, &NewBankAccount {
        name:"Operating account".into(),ledger_account_id:account("1000")?,currency_code:None,charges_account_id:Some(account("5000")?),interest_account_id:Some(account("4000")?),match_window_days:None,active:None,reason:None,
        import_mapping:json!({"date":"Date","description":"Details","reference":"Ref","amount":"Amount","balance":"Balance"}),
    }).await?;
    let reconciliation = services.get::<Reconciliation>(bilibi_finance_reconciliation::SERVICE)?;
    reconciliation.import_statement(db, &manager, COMPANY, bank.id, &NewFile {
        file_name: "home-statement.csv".into(),
        content: b"Date,Details,Ref,Amount,Balance\n2026-10-01,Deposit,DEP1,100.00,1100.00\n2026-10-02,Bank charge,FEE1,-5.00,1095.00\n".to_vec(),
        content_type: Some("text/csv".into()),
    }).await?;
    let unmatched_count = async |db: &bilibi_database::Db, expected: i64| {
        let counts = reconciliation
            .unmatched_statement_counts(db, &manager, COMPANY)
            .await?;
        assert_eq!(
            counts
                .iter()
                .find(|c| c.bank_account_id == bank.id)
                .map(|c| c.count),
            Some(expected)
        );
        let items = reconciliation
            .unmatched_items(db, &manager, COMPANY, bank.id, None)
            .await?;
        assert_eq!(items.lines.len() as i64, expected);
        Ok::<_, Box<dyn std::error::Error>>(items)
    };
    let items = unmatched_count(db, 2).await?;
    let charge_line = items
        .lines
        .iter()
        .find(|l| l.line.reference.as_deref() == Some("FEE1"))
        .ok_or(Error::Internal)?
        .line
        .id;
    let charge = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 10, 2),
                description: "Bank charge".into(),
                reference: Some("FEE1".into()),
                lines: vec![
                    NewLine::debit(
                        account("5000")?,
                        Money::parse("5", installed.book.minor_units)?,
                    ),
                    NewLine::credit(
                        account("1000")?,
                        Money::parse("5", installed.book.minor_units)?,
                    ),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let charge_match = reconciliation
        .record_match(
            db,
            &manager,
            COMPANY,
            bank.id,
            &bilibi_finance_reconciliation::NewMatch {
                statement_line_ids: vec![charge_line],
                entry_ids: vec![charge.id],
                note: None,
            },
        )
        .await?;
    unmatched_count(db, 1).await?;
    let sst = services.get::<bilibi_finance_sst::Sst>(bilibi_finance_sst::SERVICE)?;
    sst.register(
        db,
        &manager,
        COMPANY,
        &bilibi_finance_sst::RegistrationInput {
            sales_tax_number: Some("X01-2601-00000001".into()),
            period_start: Some(date(2026, 1, 1)),
            ..Default::default()
        },
    )
    .await?;
    let tax_return = sst
        .open_return(
            db,
            &manager,
            COMPANY,
            bilibi_finance_sst::TaxType::SalesTax,
            date(2026, 1, 1),
        )
        .await?;
    let zone = "Asia/Kuala_Lumpur";
    let today = jiff::Timestamp::now().in_tz(zone)?.date().to_string();
    let contracts =
        services.get::<bilibi_agent_api::page::PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let home = contracts
        .read(
            db,
            &manager,
            "finance.reports.home.get",
            &json!({"company_id":COMPANY,"as_of":today,"timezone":zone}),
        )
        .await?;
    assert_eq!(home["result"]["bank_accounts"][0]["count"], 1);
    let periods = home["result"]["due_periods"]
        .as_array()
        .ok_or(Error::Internal)?;
    assert!(periods
        .iter()
        .any(|p| p["period_start"] == tax_return.period_start.to_string()));
    assert!(periods.iter().all(|p| p["period_end"]
        .as_str()
        .is_some_and(|end| end < today.as_str())));
    let failed = &home["result"]["failed_einvoices"];
    assert_eq!(
        (failed["refused"].as_u64(), failed["invalid"].as_u64()),
        (Some(0), Some(0))
    );
    let home_page = setup_page(db, &setup_pages, &manager, "setup").await?;
    assert!(home_page.contains("Ask your AI assistant") && home_page.contains("id=\"home-setup\""));
    assert!(!home_page.contains("setup-required"));
    let details = setup_page(db, &setup_pages, &manager, "details").await?;
    assert!(details.contains("id=\"setup-home\"") && details.contains("Needed to start work"));
    assert!(!details.contains("Start here"));
    println!("Finance home: after the required steps, /finance/setup is the home and its details link back to it");
    println!(
        "Finance home: the open return for an ended period is due; no running period is listed"
    );
    reconciliation
        .unmatch(
            db,
            &manager,
            COMPANY,
            charge_match.id,
            Some("Walkthrough unmatch"),
        )
        .await?;
    unmatched_count(db, 2).await?;
    println!("Finance home: one line left to match after a match agrees with the reconciliation facade; an unmatch counts it again");
    println!("Bank account: /finance/reconciliation/accounts/{}", bank.id);
    historical_payroll(
        db,
        &ledger,
        &manager,
        account("5000")?,
        account("2000")?,
        installed.book.minor_units,
    )
    .await?;
    // Existing authority stand-in creates documents and serves submit/poll locally.
    let _authority = bilibi_finance_walkthrough_fixture::browser::prepare_einvoice(
        &pool, db, services, &manager, &operator, COMPANY,
    )
    .await?;
    println!(
        "Finance browser fixture: {origin}; manager@other.example.test, reviewer@other.example.test, viewer@other.example.test; walkthrough password"
    );
    axum::serve(
        tokio::net::TcpListener::bind(std::env::var("BIND_ADDR")?).await?,
        bilibi_web::staff_router(app),
    )
    .await?;
    Ok(())
}

async fn historical_payroll(
    db: &mut bilibi_database::Db,
    ledger: &Ledger,
    manager: &bilibi_tenancy::Scope,
    expense: i64,
    liability: i64,
    units: bilibi_finance_ledger::MinorUnits,
) -> Outcome<()> {
    // A historical posting gives the browser a reversal to inspect while
    // People is unmounted, as in the payroll walkthrough's historical proof.
    let client = db.get_mut().await?;
    let mut tx = ledger
        .write(
            client,
            manager,
            COMPANY,
            &[bilibi_finance_payroll::POST_POSTINGS],
            "fixture.payroll.browser",
        )
        .await?;
    let posting = ledger
        .post_entry_in(
            &mut tx,
            manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 10, 15),
                description: "Historical payroll fixture".into(),
                reference: None,
                lines: vec![
                    NewLine::debit(expense, Money::parse("137.29", units)?),
                    NewLine::credit(liability, Money::parse("137.29", units)?),
                ],
            },
            &PostOptions {
                owner: Some(EntryOwner {
                    module: "finance/payroll".into(),
                    record: "payroll_run:9004".into(),
                }),
                ..Default::default()
            },
        )
        .await?;
    tx.mutate(move |sql| Box::pin(async move {
        let value: serde_json::Value = sql.query_one("INSERT INTO finance_payroll_posting_events AS e(tenant_id,company_id,source_kind,source_id,source_reference,event,entry_id,entry_number,entry_date,total,currency_code,actor_user_id,occurred_at) VALUES(2,100,'payroll_run',9004,'Historical fixture','posted',$1,$2,'2026-10-15',137.29,'MYR',5,now()) RETURNING to_jsonb(e)", &[&posting.id, &posting.entry_number]).await?.get(0);
        let id = value["id"].as_i64().ok_or(Error::Internal)?;
        Ok(((), vec![bilibi_database::Change { kind: "finance.payroll.posting_event".into(), id, old: serde_json::Value::Null, new: value }]))
    })).await?;
    tx.commit().await?;
    Ok(())
}
