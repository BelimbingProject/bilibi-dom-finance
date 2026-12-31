//! Live proof for BelimbingProject/bilibi-dom-finance#295:
//! single-shot first-invoice readiness check (facade, MCP/API contract, UI)
//! and opt-in standard numbering series provisioning on a disposable DB.
use bilibi_agent_api::{page::PageContracts, Error as ContractError, Registry};
use bilibi_authz::{grants::Grants, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_database::Error;
use bilibi_finance_ledger::{AccountType, Ledger, NewAccount, NewBook, NewFiscalYear};
use bilibi_finance_receivables::{
    InvoicingReadiness, ReadinessStatus, ReceivableError, Receivables,
};
use bilibi_finance_walkthrough_fixture::{install_platform, sign_in};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{PageRequest, PageService};
use jiff::{civil::date, Timestamp};
use serde_json::json;
use std::collections::HashMap;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
inventory::submit! { Contribution::new(
    VOCABULARY,
    "walkthrough.fixture.receivables-readiness",
    Provenance { module: "finance/receivables", source: file!(), line: line!() },
    &VocabularyContribution {
        domains: &[],
        verbs: &[],
        capabilities: &[],
        system_principals: &[],
        roles: &[
            RoleDefinition {
                code: "manager",
                name: "manager",
                description: "Walkthrough fixture role",
                grant_all: false,
                capabilities: &bilibi_finance_receivables::CAPABILITIES,
            },
            RoleDefinition {
                code: "no_receivables",
                name: "no_receivables",
                description: "Walkthrough role without receivables view",
                grant_all: false,
                capabilities: &["finance.ledger.view"],
            },
        ],
    },
) }

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

const COMPANY: i64 = 1;
const SECOND_COMPANY: i64 = 2;

async fn invoices_html(
    db: &mut bilibi_database::Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
) -> Outcome<String> {
    let none = HashMap::new();
    Ok(pages
        .0
        .render(PageRequest {
            db,
            operation: "invoices",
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

async fn read_contract(
    db: &mut bilibi_database::Db,
    contracts: &PageContracts,
    scope: &Scope,
    company: i64,
    as_of: Option<&str>,
) -> Result<InvoicingReadiness, ContractError> {
    let mut input = json!({"company_id": company});
    if let Some(day) = as_of {
        input["as_of"] = json!(day);
    }
    let reply = contracts
        .read(db, scope, "finance.receivables.invoicing.readiness", &input)
        .await?;
    Ok(serde_json::from_value(reply["result"].clone()).expect("readiness response shape"))
}

fn status_of(r: &InvoicingReadiness, key: &str) -> ReadinessStatus {
    r.items
        .iter()
        .find(|i| i.key == key)
        .unwrap_or_else(|| panic!("missing item {key}"))
        .status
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:43998".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    install_platform(db).await?;
    app.services
        .get::<Grants>("base/authz.grants")?
        .reconcile(db)
        .await?;

    // Add a user without receivables access and a sales-workflow user (receivables view, no ledger view).
    db.get()
        .await?
        .batch_execute(
            "INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES \
               (50,1,'person_50','No Receivables','human','norec@example.test'), \
               (51,1,'person_51','Sales Rep','human','salesrep@example.test') \
             ON CONFLICT DO NOTHING; \
             INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title) VALUES \
               (50,1,50,1,'Clerk'),(51,1,51,1,'Sales') ON CONFLICT DO NOTHING; \
             INSERT INTO user_identities(kind,email,password_hash,last_tenant_id) \
               SELECT 'staff','norec@example.test',i.password_hash,1 FROM users u JOIN user_identities i ON i.id=u.identity_id WHERE u.id=1 ON CONFLICT DO NOTHING; \
             INSERT INTO user_identities(kind,email,password_hash,last_tenant_id) \
               SELECT 'staff','salesrep@example.test',i.password_hash,1 FROM users u JOIN user_identities i ON i.id=u.identity_id WHERE u.id=1 ON CONFLICT DO NOTHING; \
             INSERT INTO users(id,tenant_id,name,identity_id,person_id) \
               SELECT 50,1,'No Receivables',id,50 FROM user_identities WHERE kind='staff' AND lower(email)='norec@example.test' ON CONFLICT DO NOTHING; \
             INSERT INTO users(id,tenant_id,name,identity_id,person_id) \
               SELECT 51,1,'Sales Rep',id,51 FROM user_identities WHERE kind='staff' AND lower(email)='salesrep@example.test' ON CONFLICT DO NOTHING; \
             INSERT INTO user_desks(tenant_id,user_id,company_id) VALUES (1,50,1),(1,51,1) ON CONFLICT DO NOTHING; \
             INSERT INTO principal_roles(tenant_id,user_id,role_id) \
               SELECT 1,50,id FROM roles WHERE tenant_id=1 AND code='no_receivables' ON CONFLICT DO NOTHING; \
             INSERT INTO principal_roles(tenant_id,user_id,role_id,company_id) \
               SELECT 1,51,id,1 FROM roles WHERE tenant_id=1 AND code='sales_workflow' ON CONFLICT DO NOTHING; \
             SELECT setval(pg_get_serial_sequence('persons','id'),(SELECT max(id) FROM persons)); \
             SELECT setval(pg_get_serial_sequence('person_affiliations','id'),(SELECT max(id) FROM person_affiliations)); \
             SELECT setval(pg_get_serial_sequence('users','id'),(SELECT max(id) FROM users));",
        )
        .await?;

    let manager = sign_in(db, &app.services, 1, 1).await?;
    let no_receivables = sign_in(db, &app.services, 1, 50).await?;
    let sales_rep = sign_in(db, &app.services, 1, 51).await?;
    let other_tenant = sign_in(db, &app.services, 2, 5).await?;

    let ledger = app.services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let ar = app
        .services
        .get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let contracts = app
        .services
        .get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let registry = app.services.get::<Registry>("base/agent_api.registry")?;
    let pages = app
        .services
        .get::<PageService<Scope, Error>>("finance/receivables.pages")?;

    // 1. Authorization & tenant/company isolation checks.
    assert!(matches!(
        ar.invoicing_readiness(db, &no_receivables, COMPANY, None)
            .await,
        Err(ReceivableError::Unauthorized)
    ));
    assert!(matches!(
        read_contract(db, &contracts, &no_receivables, COMPANY, None).await,
        Err(ContractError::Forbidden)
    ));
    assert!(matches!(
        ar.invoicing_readiness(db, &other_tenant, COMPANY, None)
            .await,
        Err(ReceivableError::CompanyNotFound | ReceivableError::Unauthorized)
    ));
    assert!(matches!(
        ar.invoicing_readiness(db, &sales_rep, SECOND_COMPANY, None)
            .await,
        Err(ReceivableError::Unauthorized)
    ));
    println!("PASS: unauthorized, cross-tenant and cross-company callers refused");

    // 2. Fresh company with zero Finance setup: all 6 required items missing, tax_codes optional.
    let initial = read_contract(db, &contracts, &manager, COMPANY, None).await?;
    assert!(!initial.ready, "fresh company must not be ready");
    for key in [
        "book",
        "chart_of_accounts",
        "open_period",
        "receivables_setup",
        "invoice_series",
        "customer",
    ] {
        assert_eq!(status_of(&initial, key), ReadinessStatus::Missing, "{key}");
    }
    assert_eq!(
        status_of(&initial, "tax_codes"),
        ReadinessStatus::Optional,
        "tax_codes is optional"
    );
    for item in &initial.items {
        assert!(
            registry.operations.contains_key(item.operation.as_str()),
            "unregistered operation: {}",
            item.operation
        );
        assert!(
            item.href.starts_with("/finance/"),
            "unexpected href: {}",
            item.href
        );
    }
    // Sales-workflow caller (receivables view without ledger view) also gets the checklist cleanly.
    let sales_view = read_contract(db, &contracts, &sales_rep, COMPANY, None).await?;
    assert_eq!(sales_view, initial, "sales_workflow sees same readiness");
    println!(
        "PASS: fresh company reports all 6 missing prerequisites + optional tax_codes in one shot"
    );

    // 3. Invoices page shows the setup checklist with direct links while not ready.
    let html = invoices_html(db, &pages, &manager).await?;
    assert!(html.contains("id=\"receivables-readiness-card\""));
    assert!(html.contains("Invoice setup"));
    for item in &initial.items {
        assert!(
            html.contains(&format!(
                "href=\"{}?return_to=%2Ffinance%2Freceivables%2Finvoices\"",
                item.href
            )),
            "missing link {} in invoices page",
            item.href
        );
    }
    println!("PASS: /finance/receivables/invoices renders setup checklist with every link");

    // 4. Complete each step and verify status transitions missing -> ready.
    bilibi_finance_walkthrough_fixture::open_book_alone(&ledger, db,
            &manager,
            COMPANY,
            &NewBook {
                currency_code: "MYR".into(),
                minor_units: 2,
            },
        )
        .await?;
    let after_book = read_contract(db, &contracts, &manager, COMPANY, None).await?;
    assert!(!after_book.ready);
    assert_eq!(status_of(&after_book, "book"), ReadinessStatus::Ready);
    assert_eq!(
        status_of(&after_book, "chart_of_accounts"),
        ReadinessStatus::Missing
    );

    // Partial chart edge case on Company 2: adding only an asset account switches operation to account.create.
    bilibi_finance_walkthrough_fixture::give_desk(db, 1, 4, SECOND_COMPANY).await?;
    let admin = sign_in(db, &app.services, 1, 4).await?;
    bilibi_finance_walkthrough_fixture::open_book_alone(&ledger, db,
            &admin,
            SECOND_COMPANY,
            &NewBook {
                currency_code: "MYR".into(),
                minor_units: 2,
            },
        )
        .await?;
    ledger
        .create_account(
            db,
            &admin,
            SECOND_COMPANY,
            &NewAccount {
                code: "1100".into(),
                name: "Trade receivables".into(),
                account_type: AccountType::Asset,
                parent_id: None,
                active: true,
                retained_earnings: false,
            },
        )
        .await?;
    let partial = read_contract(db, &contracts, &admin, SECOND_COMPANY, None).await?;
    let chart_item = partial
        .items
        .iter()
        .find(|i| i.key == "chart_of_accounts")
        .unwrap();
    assert_eq!(chart_item.status, ReadinessStatus::Missing);
    assert_eq!(chart_item.operation, "finance.ledger.account.create");
    println!("PASS: partial chart points to finance.ledger.account.create");

    // Apply starter chart on Company 1.
    ledger
        .apply_chart_template(db, &manager, COMPANY, "my-small-business", &[])
        .await?;
    let accounts = ledger.list_accounts(db, &manager, COMPANY).await?;
    let ar_account = accounts.iter().find(|a| a.code == "1130").unwrap().id;
    let income_account = accounts.iter().find(|a| a.code == "4100").unwrap().id;
    let tax_account = accounts.iter().find(|a| a.code == "2120").unwrap().id;
    let after_chart = read_contract(db, &contracts, &manager, COMPANY, None).await?;
    assert_eq!(
        status_of(&after_chart, "chart_of_accounts"),
        ReadinessStatus::Ready
    );

    // Open fiscal year covering today.
    let today = Timestamp::now()
        .to_zoned(bilibi_finance_walkthrough_fixture::zone())
        .date();
    let year_start = date(today.year(), 1, 1);
    let year_end = date(today.year(), 12, 31);
    ledger
        .open_fiscal_year(
            db,
            &manager,
            COMPANY,
            &NewFiscalYear {
                start_date: Some(year_start),
                end_date: Some(year_end),
            },
        )
        .await?;
    let after_year = read_contract(db, &contracts, &manager, COMPANY, None).await?;
    assert_eq!(
        status_of(&after_year, "open_period"),
        ReadinessStatus::Ready
    );

    // Configure Receivables setup AND auto-provision standard series atomically in one call.
    ar.configure(
        db,
        &manager,
        COMPANY,
        &json!({
            "receivable_account_id": ar_account,
            "income_account_id": income_account,
            "create_default_series": true
        }),
    )
    .await?;
    let series = ar.list_series(db, &manager, COMPANY).await?;
    assert_eq!(series.len(), 3, "INV, CN and REC series provisioned");
    // Repeat call with create_default_series: true is an idempotent no-op.
    ar.configure(
        db,
        &manager,
        COMPANY,
        &json!({"create_default_series": true}),
    )
    .await?;
    assert_eq!(ar.list_series(db, &manager, COMPANY).await?.len(), 3);
    let after_setup = read_contract(db, &contracts, &manager, COMPANY, None).await?;
    assert_eq!(
        status_of(&after_setup, "receivables_setup"),
        ReadinessStatus::Ready
    );
    assert_eq!(
        status_of(&after_setup, "invoice_series"),
        ReadinessStatus::Ready
    );
    assert_eq!(
        status_of(&after_setup, "customer"),
        ReadinessStatus::Missing
    );
    assert!(!after_setup.ready);
    println!("PASS: setup.configure with create_default_series provisions INV/CN/REC atomically and idempotently");

    // Add an active customer.
    let customer = ar
        .create_customer(
            db,
            &manager,
            COMPANY,
            &json!({"record_kind": "company", "record_id": 25, "payment_terms_days": 30}),
        )
        .await?;
    let ready = read_contract(db, &contracts, &manager, COMPANY, None).await?;
    assert!(ready.ready, "all required steps satisfied: {ready:?}");
    assert_eq!(status_of(&ready, "customer"), ReadinessStatus::Ready);
    assert_eq!(status_of(&ready, "tax_codes"), ReadinessStatus::Optional);
    println!("PASS: readiness turns true once all 6 required prerequisites are met");

    // 5. Invoices page hides the setup checklist completely once ready.
    let ready_html = invoices_html(db, &pages, &manager).await?;
    assert!(
        !ready_html.contains("id=\"receivables-readiness-card\""),
        "setup checklist must disappear once ready"
    );
    println!(
        "PASS: setup checklist disappears cleanly from /finance/receivables/invoices once ready"
    );

    // 6. Draft and issue a first invoice end-to-end without hitting any unreported prerequisite.
    let invoice_series_id = series.iter().find(|s| s.kind == "invoice").unwrap().id;
    let draft = ar
        .create_draft(
            db,
            &manager,
            COMPANY,
            &json!({
                "kind": "invoice",
                "series_id": invoice_series_id,
                "customer_id": customer.id,
                "issue_date": today.to_string(),
                "lines": [{
                    "description": "Initial consulting",
                    "quantity": "1",
                    "unit_price": "150.00"
                }]
            }),
        )
        .await?;
    let issued = ar.issue_document(db, &manager, COMPANY, draft.id).await?;
    assert_eq!(issued.status, "issued");
    assert_eq!(issued.document_reference.as_deref(), Some("INV-00001"));
    assert!(issued.ledger_entry_id.is_some());
    println!(
        "PASS: first invoice drafted and issued end-to-end ({:?})",
        issued.document_reference
    );

    // 7. Optional tax code flips optional -> ready; out-of-period as_of flips open_period -> missing.
    ar.create_tax_code(
        db,
        &manager,
        COMPANY,
        &json!({"code": "SST", "name": "Service tax", "rate": "8", "account_id": tax_account}),
    )
    .await?;
    let with_tax = read_contract(db, &contracts, &manager, COMPANY, None).await?;
    assert_eq!(status_of(&with_tax, "tax_codes"), ReadinessStatus::Ready);
    let out_of_period = read_contract(
        db,
        &contracts,
        &manager,
        COMPANY,
        Some(&format!("{}-01-15", today.year() + 1)),
    )
    .await?;
    assert!(!out_of_period.ready);
    assert_eq!(
        status_of(&out_of_period, "open_period"),
        ReadinessStatus::Missing
    );
    println!("PASS: tax_codes and dated open_period checks verified");

    // 8. Year-end readiness notice: hidden outside the 30-day lead window,
    // shown within 30 days of year-end and on 1 January (with one-click open
    // for a period manager and named who-to-ask for sales_workflow).
    let before_window = read_contract(
        db,
        &contracts,
        &manager,
        COMPANY,
        Some(&format!("{}-11-15", today.year())),
    )
    .await?;
    assert!(
        before_window.next_fiscal_year.is_none(),
        "no next-year notice >30 days before year-end while periods are open"
    );
    let next_year = today.year() + 1;
    let in_window_mgr = read_contract(
        db,
        &contracts,
        &manager,
        COMPANY,
        Some(&format!("{}-12-15", today.year())),
    )
    .await?;
    let mgr_notice = in_window_mgr
        .next_fiscal_year
        .as_ref()
        .expect("manager sees next_fiscal_year in December window");
    assert!(mgr_notice.can_open);
    assert_eq!(mgr_notice.short_label, next_year.to_string());
    assert_eq!(mgr_notice.start_date, format!("{next_year}-01-01"));

    let in_window_sales = read_contract(
        db,
        &contracts,
        &sales_rep,
        COMPANY,
        Some(&format!("{}-12-15", today.year())),
    )
    .await?;
    let sales_notice = in_window_sales
        .next_fiscal_year
        .as_ref()
        .expect("sales_workflow sees next_fiscal_year in December window");
    assert!(!sales_notice.can_open);
    assert!(
        !sales_notice.ask.is_empty()
            && sales_notice.ask != "your administrator"
            && !sales_notice.ask.contains("Sales Rep"),
        "expected named manager holder, got {:?}",
        sales_notice.ask
    );
    let sales_rendered = sales_notice
        .render("receivables-invoices-next-year", None)?
        .to_string();
    assert!(sales_rendered.contains(&format!(
        "Ask {} to open that fiscal year.",
        sales_notice.ask
    )));
    assert!(!sales_rendered.contains("data-event=\"open_next_year\""));

    let mgr_rendered = mgr_notice
        .render("receivables-invoices-next-year", None)?
        .to_string();
    assert!(mgr_rendered.contains("data-event=\"open_next_year\""));
    assert!(mgr_rendered.contains(&format!("Open {next_year} fiscal year")));

    // Drive the live one-click `open_next_year` event on `/finance/receivables/invoices`.
    let login = app
        .services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(
            db,
            "manager@example.test",
            bilibi_finance_walkthrough_fixture::PASSWORD,
        )
        .await?;
    assert!(!login.pending);
    let empty = HashMap::new();
    let mut live = pages
        .0
        .mount(PageRequest {
            db,
            operation: "invoices",
            scope: Some(&manager),
            path: &empty,
            query: &empty,
            body: &[],
            framed: false,
        })
        .await?
        .expect("invoices live state");
    let _ = live
        .update(bilibi_ui::page::LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: bilibi_ui::page::LiveInput::Refresh,
        })
        .await?;
    let opened = live
        .update(bilibi_ui::page::LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: bilibi_ui::page::LiveInput::Event(&json!({
                "type": bilibi_finance_ledger::OPEN_NEXT_YEAR_EVENT,
                "key": format!("{COMPANY}:{next_year}-01-01"),
            })),
        })
        .await?;
    assert!(
        opened.html.contains(&format!(
            "Fiscal year January to December {next_year} is open."
        )),
        "expected success flash after one-click open"
    );
    assert!(
        !opened
            .html
            .contains("id=\"receivables-invoices-next-year\""),
        "notice clears after opening next year"
    );
    let after_open = read_contract(
        db,
        &contracts,
        &manager,
        COMPANY,
        Some(&format!("{}-12-15", today.year())),
    )
    .await?;
    assert!(
        after_open.next_fiscal_year.is_none(),
        "next_fiscal_year clears once {next_year} is open"
    );
    println!("PASS: year-end notice, who-to-ask and one-click open verified");

    Ok(())
}
