//! Live proof for BelimbingProject/bilibi-dom-finance#336:
//! - `finance.einvoice.readiness` (supplier settings, sandbox & production
//!   credentials presence without secret leakage, signing readiness, and
//!   optional source / customer_company_id buyer checks)
//! - `finance.einvoice.document.prefill` upfront `ready`, `missing` and
//!   `readiness` reporting
//! - Automatic buyer TIN, registration number and billing address lookup from
//!   Core company & Core address records (without overwriting frozen source
//!   fields) plus GeoNames `MY.12` -> MyInvois `"10"` mapping
//! - Authorization and cross-tenant isolation
use bilibi_address::{AddressInput, AddressKind, AddressService, AttachmentInput};
use bilibi_agent_api::{page::PageContracts, Error as ContractError, Registry};
use bilibi_authz::{grants::Grants, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_company::{CompanyService, CreateOutcome, Edit, NewCompany};
use bilibi_database::MutationBoundary;
use bilibi_finance_einvoice::{Einvoice, EinvoiceError, ReadinessQuery, ReadinessStatus};
use bilibi_finance_ledger::{AccountType, Ledger, NewAccount, NewBook, NewFiscalYear};
use bilibi_finance_receivables::Receivables;
use bilibi_finance_walkthrough_fixture::{install_platform, install_staff, sign_in};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_party::{EffectiveDates, OrganisationId, PartyId};
use bilibi_settings::{Settings, Target};
use bilibi_tenancy::Scope;
use jiff::{civil::date, Timestamp};
use serde_json::{json, Value};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
inventory::submit! { Contribution::new(
    VOCABULARY,
    "walkthrough.fixture.einvoice-readiness",
    Provenance { module: "finance/einvoice", source: file!(), line: line!() },
    &VocabularyContribution {
        domains: &[],
        verbs: &[],
        capabilities: &[],
        system_principals: &[],
        roles: &[
            RoleDefinition {
                code: "no_einvoice",
                name: "no_einvoice",
                description: "Walkthrough role without einvoice view",
                grant_all: false,
                capabilities: &["finance.ledger.view"],
            },
            RoleDefinition {
                code: "einvoice_viewer_only",
                name: "einvoice_viewer_only",
                description: "Walkthrough role with einvoice view on company 1 only",
                grant_all: false,
                capabilities: &["finance.einvoice.view"],
            },
        ],
    },
) }

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

const COMPANY: i64 = 1;
const SECOND_COMPANY: i64 = 2;

async fn set_company_setting(
    db: &mut bilibi_database::Db,
    mutations: &MutationBoundary,
    settings: &Settings,
    scope: &Scope,
    company: i64,
    key: &str,
    value: Value,
) -> Outcome<()> {
    let client = db.get_mut().await?;
    let mut tx = mutations
        .begin(
            client,
            scope.mutation_context("walkthrough.einvoice.setting"),
        )
        .await?;
    let target = Target::Company(OrganisationId::new(company)?);
    settings.put(&mut tx, scope, target, key, value).await?;
    tx.commit().await?;
    Ok(())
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:43997".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    install_platform(db).await?;
    install_staff(db).await?;
    app.services
        .get::<Grants>("base/authz.grants")?
        .reconcile(db)
        .await?;

    // Seed two extra users: one without einvoice access, one scoped only to company 1.
    db.get()
        .await?
        .batch_execute(
            "INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES \
               (60,1,'person_60','No Einvoice','human','noeinv@example.test'), \
               (61,1,'person_61','Einvoice Viewer','human','einvview@example.test') \
             ON CONFLICT DO NOTHING; \
             INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title) VALUES \
               (60,1,60,1,'Clerk'),(61,1,61,1,'Viewer') ON CONFLICT DO NOTHING; \
             INSERT INTO user_identities(kind,email,password_hash,last_tenant_id) \
               SELECT 'staff','noeinv@example.test',i.password_hash,1 FROM users u JOIN user_identities i ON i.id=u.identity_id WHERE u.id=1 ON CONFLICT DO NOTHING; \
             INSERT INTO user_identities(kind,email,password_hash,last_tenant_id) \
               SELECT 'staff','einvview@example.test',i.password_hash,1 FROM users u JOIN user_identities i ON i.id=u.identity_id WHERE u.id=1 ON CONFLICT DO NOTHING; \
             INSERT INTO users(id,tenant_id,name,identity_id,person_id) \
               SELECT 60,1,'No Einvoice',id,60 FROM user_identities WHERE kind='staff' AND lower(email)='noeinv@example.test' ON CONFLICT DO NOTHING; \
             INSERT INTO users(id,tenant_id,name,identity_id,person_id) \
               SELECT 61,1,'Einvoice Viewer',id,61 FROM user_identities WHERE kind='staff' AND lower(email)='einvview@example.test' ON CONFLICT DO NOTHING; \
             INSERT INTO user_desks(tenant_id,user_id,company_id) VALUES (1,60,1),(1,61,1) ON CONFLICT DO NOTHING; \
             INSERT INTO principal_roles(tenant_id,user_id,role_id) \
               SELECT 1,60,id FROM roles WHERE tenant_id=1 AND code='no_einvoice' ON CONFLICT DO NOTHING; \
             INSERT INTO principal_roles(tenant_id,user_id,role_id,company_id) \
               SELECT 1,61,id,1 FROM roles WHERE tenant_id=1 AND code='einvoice_viewer_only' ON CONFLICT DO NOTHING; \
             SELECT setval(pg_get_serial_sequence('persons','id'),(SELECT max(id) FROM persons)); \
             SELECT setval(pg_get_serial_sequence('person_affiliations','id'),(SELECT max(id) FROM person_affiliations)); \
             SELECT setval(pg_get_serial_sequence('users','id'),(SELECT max(id) FROM users));",
        )
        .await?;

    let admin = sign_in(db, &app.services, 1, 4).await?;
    let no_einvoice = sign_in(db, &app.services, 1, 60).await?;
    let viewer_c1 = sign_in(db, &app.services, 1, 61).await?;
    let other_tenant = sign_in(db, &app.services, 2, 5).await?;

    let einvoice = app
        .services
        .get::<Einvoice>(bilibi_finance_einvoice::SERVICE)?;
    let ledger = app.services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let ar = app
        .services
        .get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let settings = app.services.get::<Settings>("base/settings.store")?;
    let mutations = app
        .services
        .get::<MutationBoundary>("base/database.mutations")?;
    let companies = app
        .services
        .get::<CompanyService>(bilibi_company::SERVICE)?;
    let addresses = app
        .services
        .get::<AddressService>(bilibi_address::SERVICE)?;
    let contracts = app
        .services
        .get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let registry = app.services.get::<Registry>("base/agent_api.registry")?;
    assert!(
        registry
            .operations
            .contains_key("finance.einvoice.readiness"),
        "finance.einvoice.readiness must be registered"
    );

    // 1. Authorization & tenant/company isolation checks.
    assert!(matches!(
        einvoice
            .readiness(db, &no_einvoice, COMPANY, &ReadinessQuery::default())
            .await,
        Err(EinvoiceError::Unauthorized)
    ));
    assert!(matches!(
        contracts
            .read(
                db,
                &no_einvoice,
                "finance.einvoice.readiness",
                &json!({"company_id": COMPANY}),
            )
            .await,
        Err(ContractError::Forbidden)
    ));
    assert!(matches!(
        einvoice
            .readiness(db, &other_tenant, COMPANY, &ReadinessQuery::default())
            .await,
        Err(EinvoiceError::CompanyNotFound | EinvoiceError::Unauthorized)
    ));
    assert!(matches!(
        einvoice
            .readiness(db, &viewer_c1, SECOND_COMPANY, &ReadinessQuery::default())
            .await,
        Err(EinvoiceError::Unauthorized)
    ));
    // Cross-tenant customer_company_id (tenant 2's company id=3) must be refused.
    let tenant2_company: i64 = db
        .get()
        .await?
        .query_one("SELECT id FROM companies WHERE tenant_id=2 LIMIT 1", &[])
        .await?
        .get(0);
    assert!(matches!(
        einvoice
            .readiness(
                db,
                &admin,
                COMPANY,
                &ReadinessQuery {
                    source: None,
                    customer_company_id: Some(tenant2_company),
                },
            )
            .await,
        Err(EinvoiceError::CompanyNotFound | EinvoiceError::Unauthorized)
    ));
    println!("PASS: unauthorized, sibling-company and cross-tenant readiness calls refused");

    // 2. Fresh company reports all missing supplier, credential & signing fields in one shot.
    let initial = contracts
        .read(
            db,
            &admin,
            "finance.einvoice.readiness",
            &json!({"company_id": COMPANY}),
        )
        .await?["result"]
        .clone();
    assert_eq!(initial["ready"], json!(false));
    assert_eq!(initial["ready_to_issue"], json!(false));
    assert_eq!(initial["ready_to_submit"], json!(false));
    assert_eq!(initial["environment"], json!("sandbox"));
    assert_eq!(initial["supplier"]["ready"], json!(false));
    assert_eq!(
        initial["supplier"]["missing"].as_array().map(Vec::len),
        Some(9)
    );
    assert_eq!(
        initial["environments"]["sandbox"]["credentials_configured"],
        json!(false)
    );
    assert_eq!(
        initial["environments"]["production"]["credentials_configured"],
        json!(false)
    );
    assert_eq!(initial["signing"]["signing_required"], json!(true));
    assert_eq!(initial["signing"]["ready"], json!(false));
    assert!(initial["buyer"].is_null());
    println!(
        "PASS: fresh company reports all 9 supplier fields, credentials and signing in one read"
    );

    // 3. Configure supplier profile + sandbox & production credentials + unsigned 1.0 and assert ZERO secret leakage.
    for (field, val) in [
        ("tax_id", "C2584563200"),
        ("registration_type", "BRN"),
        ("registration_number", "202001001234"),
        ("industry_code", "62010"),
        ("business_activity", "Software consultancy"),
        ("phone", "+60312345678"),
        ("address_line1", "10 Jalan Ampang"),
        ("city", "Kuala Lumpur"),
        ("state_code", "14"),
        ("country_code", "MYS"),
    ] {
        set_company_setting(
            db,
            &mutations,
            &settings,
            &admin,
            COMPANY,
            &format!("finance.einvoice.supplier.{field}"),
            json!(val),
        )
        .await?;
    }
    let sandbox_id_sentinel = "SENTINEL-SBX-CLIENT-ID-771";
    let sandbox_secret_sentinel = "SENTINEL-SBX-SECRET-992";
    let prod_id_sentinel = "SENTINEL-PRD-CLIENT-ID-773";
    let prod_secret_sentinel = "SENTINEL-PRD-SECRET-994";
    for (key, val) in [
        ("finance.einvoice.sandbox.client_id", sandbox_id_sentinel),
        (
            "finance.einvoice.sandbox.client_secret",
            sandbox_secret_sentinel,
        ),
        ("finance.einvoice.sandbox.secret_expires_on", "2027-06-30"),
        ("finance.einvoice.production.client_id", prod_id_sentinel),
        (
            "finance.einvoice.production.client_secret",
            prod_secret_sentinel,
        ),
        ("finance.einvoice.document_version", "1.0"),
    ] {
        set_company_setting(db, &mutations, &settings, &admin, COMPANY, key, json!(val)).await?;
    }
    let configured = contracts
        .read(
            db,
            &viewer_c1,
            "finance.einvoice.readiness",
            &json!({"company_id": COMPANY}),
        )
        .await?["result"]
        .clone();
    let serialized = configured.to_string();
    for secret in [
        sandbox_id_sentinel,
        sandbox_secret_sentinel,
        prod_id_sentinel,
        prod_secret_sentinel,
    ] {
        assert!(
            !serialized.contains(secret),
            "readiness response leaked credential sentinel {secret}"
        );
    }
    assert_eq!(configured["ready"], json!(true));
    assert_eq!(configured["ready_to_issue"], json!(true));
    assert_eq!(configured["ready_to_submit"], json!(true));
    assert_eq!(configured["missing"], json!([]));
    assert_eq!(
        configured["environments"]["sandbox"]["credentials_configured"],
        json!(true)
    );
    assert_eq!(
        configured["environments"]["sandbox"]["secret_expires_on"],
        json!("2027-06-30")
    );
    assert_eq!(
        configured["environments"]["production"]["credentials_configured"],
        json!(true)
    );
    assert_eq!(configured["signing"]["signing_required"], json!(false));
    assert_eq!(configured["signing"]["ready"], json!(true));
    let signing_item = configured["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == "signing")
        .unwrap();
    assert_eq!(
        serde_json::from_value::<ReadinessStatus>(signing_item["status"].clone())?,
        ReadinessStatus::Optional
    );
    println!(
        "PASS: configured readiness (v1.0 + sandbox/prod creds) ready with zero secret leakage"
    );

    // 4. Open book + receivables setup, create bare customer company, issue INV-1 with blank frozen buyer facts.
    bilibi_finance_walkthrough_fixture::open_book_alone(&ledger, db,
            &admin,
            COMPANY,
            &NewBook {
                currency_code: "MYR".into(),
                minor_units: 2,
            },
        )
        .await?;
    ledger
        .open_fiscal_year(
            db,
            &admin,
            COMPANY,
            &NewFiscalYear {
                start_date: Some(date(2026, 1, 1)),
                end_date: Some(date(2026, 12, 31)),
            },
        )
        .await?;
    let ar_acct = ledger
        .create_account(
            db,
            &admin,
            COMPANY,
            &NewAccount::new("1200", "Trade Receivables", AccountType::Asset),
        )
        .await?
        .id;
    let rev_acct = ledger
        .create_account(
            db,
            &admin,
            COMPANY,
            &NewAccount::new("4000", "Sales Revenue", AccountType::Income),
        )
        .await?
        .id;
    let tax_acct = ledger
        .create_account(
            db,
            &admin,
            COMPANY,
            &NewAccount::new("2200", "Service Tax Payable", AccountType::Liability),
        )
        .await?
        .id;
    ar.configure(
        db,
        &admin,
        COMPANY,
        &json!({
            "receivable_account_id": ar_acct,
            "income_account_id": rev_acct,
            "invoice_layout": {"address": "10 Jalan Ampang, Kuala Lumpur"}
        }),
    )
    .await?;
    let inv_series = ar
        .create_series(
            db,
            &admin,
            COMPANY,
            &json!({"code": "INV", "name": "Invoices", "kind": "invoice", "prefix": "INV-", "number_width": 4}),
        )
        .await?;
    let sst = ar
        .create_tax_code(
            db,
            &admin,
            COMPANY,
            &json!({"code": "SV8", "name": "Service Tax 8%", "rate": "8", "account_id": tax_acct}),
        )
        .await?;

    // Create a Core company with blank TIN, reg no, phone and no billing address yet.
    let buyer_company = match companies
        .create_company(
            db,
            &admin,
            &NewCompany {
                name: "Selangor Buyer Sdn Bhd".into(),
                ..NewCompany::default()
            },
        )
        .await?
    {
        CreateOutcome::Created(c) => c,
        CreateOutcome::Refused(e) => panic!("company creation refused: {e:?}"),
    };
    let customer = ar
        .create_customer(
            db,
            &admin,
            COMPANY,
            &json!({"record_kind": "company", "record_id": buyer_company.id, "payment_terms_days": 30}),
        )
        .await?;
    let draft1 = ar
        .create_draft(
            db,
            &admin,
            COMPANY,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": customer.id,
                "issue_date": "2026-04-10",
                "lines": [{
                    "description": "Cloud advisory",
                    "quantity": "1",
                    "unit_price": "1000.00",
                    "tax_code_id": sst.id
                }]
            }),
        )
        .await?;
    let inv1 = ar.issue_document(db, &admin, COMPANY, draft1.id).await?;
    assert!(inv1.party_tax_identifier.is_none());
    assert!(inv1.party_line1.is_none());

    // 5. Prefill BEFORE Core company facts exist -> upfront missing list names every buyer & line gap.
    let prefill_before = contracts
        .read(
            db,
            &admin,
            "finance.einvoice.document.prefill",
            &json!({
                "company_id": COMPANY,
                "source": {"module": "finance/receivables", "record": format!("document:{}", inv1.id)}
            }),
        )
        .await?["result"]
        .clone();
    assert_eq!(prefill_before["ready"], json!(false));
    let missing_fields: Vec<&str> = prefill_before["missing"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["field"].as_str())
        .collect();
    for expected in [
        "buyer.tax_id",
        "buyer.registration_type",
        "buyer.registration_number",
        "buyer.phone",
        "buyer.address.lines",
        "buyer.address.city",
        "buyer.address.state_code",
        "buyer.address.country_code",
        "lines[0].classification_code",
        "lines[0].tax_type",
    ] {
        assert!(
            missing_fields.contains(&expected),
            "expected {expected} in upfront missing list, got {missing_fields:?}"
        );
    }
    assert_eq!(
        prefill_before["readiness"]["supplier_missing_count"],
        json!(0)
    );
    assert!(
        prefill_before["readiness"]["buyer_missing_count"]
            .as_u64()
            .unwrap()
            >= 8
    );
    assert_eq!(prefill_before["readiness"]["line_missing_count"], json!(2));
    println!("PASS: document.prefill reports all missing buyer and line fields upfront");

    // 6. Populate TIN, registration number, phone, email & Selangor (MY.12) billing address on Core company.
    let mut version = buyer_company.version;
    for (field, value) in [
        ("tax_id", "C2584563999"),
        ("registration_number", "202001009999"),
        ("phone", "+60 3-5555 0199"),
        ("email", "ap@selangor-buyer.test"),
    ] {
        companies
            .save_as(
                db,
                &admin,
                &Edit {
                    id: buyer_company.id,
                    field: field.into(),
                    value: value.into(),
                    version,
                },
            )
            .await?;
        version += 1;
    }
    addresses
        .create_and_attach(
            db,
            &admin,
            PartyId::Organisation(OrganisationId::new(buyer_company.id)?),
            &AddressInput {
                line1: Some("88 Persiaran Kewajipan".into()),
                locality: Some("Subang Jaya".into()),
                postcode: Some("47600".into()),
                country_iso: Some("MY".into()),
                admin1_code: Some("MY.12".into()),
                ..AddressInput::default()
            },
            &AttachmentInput {
                kinds: vec![AddressKind::Billing],
                is_primary: true,
                priority: 1,
                dates: EffectiveDates::new(None, None)?,
            },
        )
        .await?;

    // 7. Readiness with customer_company_id and with source_kind+source_id both pull Core facts cleanly!
    let readiness_customer = contracts
        .read(
            db,
            &admin,
            "finance.einvoice.readiness",
            &json!({"company_id": COMPANY, "customer_company_id": buyer_company.id}),
        )
        .await?["result"]
        .clone();
    assert_eq!(readiness_customer["ready"], json!(true));
    assert_eq!(readiness_customer["buyer"]["ready"], json!(true));
    assert_eq!(
        readiness_customer["buyer"]["buyer"]["tax_id"],
        json!("C2584563999")
    );
    assert_eq!(
        readiness_customer["buyer"]["buyer"]["registration_type"],
        json!("BRN")
    );
    assert_eq!(
        readiness_customer["buyer"]["buyer"]["registration_number"],
        json!("202001009999")
    );
    assert_eq!(
        readiness_customer["buyer"]["buyer"]["phone"],
        json!("+60355550199")
    );
    assert_eq!(
        readiness_customer["buyer"]["buyer"]["address"]["lines"],
        json!(["88 Persiaran Kewajipan"])
    );
    assert_eq!(
        readiness_customer["buyer"]["buyer"]["address"]["city"],
        json!("Subang Jaya")
    );
    assert_eq!(
        readiness_customer["buyer"]["buyer"]["address"]["state_code"],
        json!("10")
    );
    assert_eq!(
        readiness_customer["buyer"]["buyer"]["address"]["country_code"],
        json!("MYS")
    );

    let readiness_source = contracts
        .read(
            db,
            &admin,
            "finance.einvoice.readiness",
            &json!({"company_id": COMPANY, "source_kind": "invoice", "source_id": inv1.id}),
        )
        .await?["result"]
        .clone();
    assert_eq!(readiness_source["ready"], json!(true));
    assert_eq!(readiness_source["buyer"]["ready"], json!(true));
    assert_eq!(
        readiness_source["buyer"]["company_id"],
        json!(buyer_company.id)
    );

    // 8. Re-running document.prefill on INV-1 now autofills ALL buyer facts from Core company!
    let prefill_after = contracts
        .read(
            db,
            &admin,
            "finance.einvoice.document.prefill",
            &json!({
                "company_id": COMPANY,
                "source": {"module": "finance/receivables", "record": format!("document:{}", inv1.id)}
            }),
        )
        .await?["result"]
        .clone();
    assert_eq!(
        prefill_after["draft"]["buyer"]["tax_id"],
        json!("C2584563999")
    );
    assert_eq!(
        prefill_after["draft"]["buyer"]["registration_type"],
        json!("BRN")
    );
    assert_eq!(
        prefill_after["draft"]["buyer"]["registration_number"],
        json!("202001009999")
    );
    assert_eq!(
        prefill_after["draft"]["buyer"]["phone"],
        json!("+60355550199")
    );
    assert_eq!(
        prefill_after["draft"]["buyer"]["address"]["lines"],
        json!(["88 Persiaran Kewajipan"])
    );
    assert_eq!(
        prefill_after["draft"]["buyer"]["address"]["city"],
        json!("Subang Jaya")
    );
    assert_eq!(
        prefill_after["draft"]["buyer"]["address"]["state_code"],
        json!("10")
    );
    assert_eq!(
        prefill_after["draft"]["buyer"]["address"]["country_code"],
        json!("MYS")
    );
    assert_eq!(prefill_after["readiness"]["buyer_missing_count"], json!(0));
    assert_eq!(prefill_after["readiness"]["line_missing_count"], json!(2));

    // party.prefill also includes the billing address with Selangor MY.12 -> "10".
    let party_prefill = einvoice
        .prefill_party(db, &admin, COMPANY, buyer_company.id)
        .await?;
    let addr = party_prefill
        .address
        .as_ref()
        .expect("party.prefill must include Core billing address");
    assert_eq!(addr.lines, vec!["88 Persiaran Kewajipan"]);
    assert_eq!(addr.state_code.as_deref(), Some("10"));
    assert_eq!(addr.country_code.as_deref(), Some("MYS"));
    println!("PASS: buyer TIN, registration, phone and Selangor billing address pulled from Core");

    // 9. Explicit frozen source fields are NEVER overwritten by later Core edits.
    let draft2 = ar
        .create_draft(
            db,
            &admin,
            COMPANY,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": customer.id,
                "issue_date": "2026-04-11",
                "lines": [{
                    "description": "Cloud advisory",
                    "quantity": "1",
                    "unit_price": "500.00"
                }]
            }),
        )
        .await?;
    let inv2 = ar.issue_document(db, &admin, COMPANY, draft2.id).await?;
    assert_eq!(inv2.party_tax_identifier.as_deref(), Some("C2584563999"));
    // Update Core company's TIN after INV-2 was issued.
    companies
        .save_as(
            db,
            &admin,
            &Edit {
                id: buyer_company.id,
                field: "tax_id".into(),
                value: "C2584563888".into(),
                version,
            },
        )
        .await?;
    let prefill_inv2 = contracts
        .read(
            db,
            &admin,
            "finance.einvoice.document.prefill",
            &json!({
                "company_id": COMPANY,
                "source": {"module": "finance/receivables", "record": format!("document:{}", inv2.id)}
            }),
        )
        .await?["result"]
        .clone();
    assert_eq!(
        prefill_inv2["draft"]["buyer"]["tax_id"],
        json!("C2584563999"),
        "Core live TIN must never overwrite an explicit TIN frozen on the source invoice"
    );
    println!("PASS: frozen source buyer fields preserved without overwrite by later Core edits");

    // 10. Issue INV-1 using the prefilled draft (supplying only the 2 missing line codes + issued_at).
    let mut issue_draft = prefill_after["draft"].clone();
    let now =
        Timestamp::from_second(Timestamp::now().as_second()).unwrap_or_else(|_| Timestamp::now());
    issue_draft["issued_at"] = json!(now.to_string());
    issue_draft["lines"][0]["classification_code"] = json!("022");
    issue_draft["lines"][0]["tax_type"] = json!("02");
    let draft_struct: bilibi_finance_einvoice::Draft = serde_json::from_value(issue_draft)?;
    let issued = einvoice
        .issue_document(db, &admin, COMPANY, &draft_struct)
        .await?;
    assert_eq!(issued.document.buyer.tax_id.as_deref(), Some("C2584563999"));
    assert_eq!(
        issued.document.buyer.address.state_code.as_deref(),
        Some("10")
    );

    // Re-prefill INV-1 now flags that the source already has an active e-invoice.
    let prefill_taken = contracts
        .read(
            db,
            &admin,
            "finance.einvoice.document.prefill",
            &json!({
                "company_id": COMPANY,
                "source": {"module": "finance/receivables", "record": format!("document:{}", inv1.id)}
            }),
        )
        .await?["result"]
        .clone();
    assert_eq!(prefill_taken["ready"], json!(false));
    assert!(prefill_taken["missing"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["field"] == "source"));
    println!(
        "PASS: end-to-end issue from prefilled draft + active e-invoice blocking check passed"
    );
    println!("ALL einvoice-readiness checks passed!");
    Ok(())
}
