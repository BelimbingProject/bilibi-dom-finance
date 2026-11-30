//! Receivables #99 proof with real Core/Finance facades and operation handlers.
//! Use a fresh disposable DATABASE_URL. CUSTOMERS_BROWSER=1 keeps the proved
//! app running at APP_ORIGIN/BIND_ADDR for the browser walkthrough afterwards.
use bilibi_address::{AddressInput, AddressKind, AddressService, AttachmentInput};
use bilibi_agent_api::{Handler, Registry, WriteHandler};
use bilibi_company::CompanyService;
use bilibi_database::MutationBoundary;
use bilibi_finance_ledger::{Ledger, LedgerError};
use bilibi_finance_receivables::{ReceivableError, Receivables};
use bilibi_finance_walkthrough_fixture::{install, sign_in};
use bilibi_party::{CalendarDate, EffectiveDates, OrganisationId, PartyId};
use serde_json::json;

#[path = "../statement_cover.rs"]
mod statement_cover;

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;
bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
inventory::submit! { bilibi_module_registry::Contribution::new(bilibi_authz::VOCABULARY,"walkthrough.fixture.customer-composition",bilibi_module_registry::Provenance { module:"finance/receivables", source:file!(), line:line!() }, &bilibi_authz::VocabularyContribution {
    domains:&[],verbs:&[],capabilities:&[],system_principals:&[],roles:&[
        bilibi_authz::RoleDefinition {code:"manager",name:"manager",description:"Walkthrough fixture role",grant_all:false,capabilities:&bilibi_finance_receivables::CAPABILITIES},
    ],
}) }
fn handler<'a>(registry: &'a Registry, key: &str) -> &'a dyn WriteHandler {
    let Handler::SafeWrite(handler) = registry.operations[key].definition.handler else {
        panic!("not a write")
    };
    handler
}
// The plan engine hands previews this transaction-backed operation client.
struct PlanPreview<'a, 'b>(&'a tokio_postgres::Transaction<'b>);
impl bilibi_tenancy::ProofClient for PlanPreview<'_, '_> {
    fn query_opt<'a>(
        &'a self,
        sql: &'a str,
        args: &'a [&'a (dyn tokio_postgres::types::ToSql + Sync)],
    ) -> bilibi_tenancy::ProofFuture<'a, Option<tokio_postgres::Row>> {
        Box::pin(async move { Ok(self.0.query_opt(sql, args).await?) })
    }
}
impl bilibi_tenancy::ReadClient for PlanPreview<'_, '_> {
    fn query<'a>(
        &'a self,
        sql: &'a str,
        args: &'a [&'a (dyn tokio_postgres::types::ToSql + Sync)],
    ) -> bilibi_tenancy::ProofFuture<'a, Vec<tokio_postgres::Row>> {
        Box::pin(async move { Ok(self.0.query(sql, args).await?) })
    }
}
impl bilibi_agent_api::OperationClient for PlanPreview<'_, '_> {
    fn sql_client(&self) -> bilibi_tenancy::ProofFuture<'_, &tokio_postgres::Client> {
        Box::pin(async move { Ok(self.0.client()) })
    }
    fn transaction(&self) -> Option<&tokio_postgres::Transaction<'_>> {
        Some(self.0)
    }
}
fn day(s: &str) -> CalendarDate {
    s.to_owned().try_into().expect("fixture date")
}
fn refused<T: std::fmt::Debug>(answer: Result<T, ReceivableError>, field: &str, words: &str) {
    // A refusal Receivables decides, or one Core's composed write raises through the ledger.
    let refusals: Vec<(String, String)> = match &answer {
        Err(ReceivableError::Invalid(errors)) => errors
            .iter()
            .map(|e| (e.field.to_string(), e.message.to_string()))
            .collect(),
        Err(ReceivableError::Ledger(LedgerError::Invalid(errors))) => errors
            .iter()
            .map(|e| (e.field.to_string(), e.message.to_string()))
            .collect(),
        _ => Vec::new(),
    };
    assert!(
        refusals
            .iter()
            .any(|(f, m)| f == field && m.contains(words)),
        "{answer:?}"
    );
    println!("PASS: refusal at {field}: {words}");
}
#[tokio::main]
async fn main() -> Outcome<()> {
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let origin = std::env::var("APP_ORIGIN").unwrap_or("http://127.0.0.1:43999".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    let installed = install(db, &app.services).await?;
    let manager = sign_in(db, &app.services, 1, 1).await?;
    let admin = sign_in(db, &app.services, 1, 4).await?;
    if let (Ok(binary), Ok(root)) = (
        std::env::var("BILIBI_PDF_CHROMIUM"),
        std::env::var("BILIBI_ATTACHMENTS_DEMO_ROOT"),
    ) {
        std::fs::create_dir_all(&root)?;
        bilibi_finance_walkthrough_fixture::attachments::configure_storage(
            db,
            &app.services,
            &admin,
            &root,
        )
        .await?;
        let boundary = app
            .services
            .get::<MutationBoundary>("base/database.mutations")?;
        let settings = app
            .services
            .get::<bilibi_settings::Settings>("base/settings.store")?;
        let mut client = db.get_mut().await?;
        let mut tx = boundary
            .begin(client, admin.mutation_context("walkthrough.pdf_settings"))
            .await?;
        settings
            .put(
                &mut tx,
                &admin,
                bilibi_settings::Target::Global,
                "pdf.chromium.binary",
                json!(binary),
            )
            .await?;
        tx.commit().await?;
    }
    let ar = app
        .services
        .get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let companies = app
        .services
        .get::<CompanyService>(bilibi_company::SERVICE)?;
    let addresses = app
        .services
        .get::<AddressService>(bilibi_address::SERVICE)?;
    let registry = app.services.get::<Registry>("base/agent_api.registry")?;
    let mutations = app
        .services
        .get::<MutationBoundary>("base/database.mutations")?;
    let grants = app
        .services
        .get::<bilibi_authz::grants::Grants>("base/authz.grants")?;
    for capability in [
        bilibi_finance_receivables::VIEW,
        bilibi_finance_receivables::MANAGE_DOCUMENTS,
    ] {
        grants
            .set_system(
                db,
                &admin,
                "finance-receivables-send-invoice",
                capability,
                Some(true),
            )
            .await?;
    }
    let ledger = app.services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .unwrap()
            .id
    };
    ar.configure(
        db,
        &manager,
        1,
        &json!({"receivable_account_id":account("1100"),"income_account_id":account("4000")}),
    )
    .await?;
    let series = ar.create_series(db, &manager,1,&json!({"code":"CUSTOMER-INV","name":"Customer invoices","kind":"invoice","prefix":"CU-","number_width":4})).await?;
    let create_key = "finance.receivables.customer.create";
    let create = handler(&registry, create_key);
    let input = json!({"company_id":1,"new_company":{"name":"Orchid Atelier","tax_id":"C909090","registration_number":"20269999","email":"finance@orchid.example.test","phone":"+6031234567"},"payment_terms_days":30});
    let mut raw = db.get_mut().await?;
    let mut tx = mutations
        .begin(raw, manager.mutation_context("walkthrough.customer"))
        .await?;
    let preview = create
        .preview(tx.sql(), &manager, &input)
        .await?
        .envelope(create_key);
    assert_eq!(
        preview["result"]["changes"]["target"]["creation"]["name"],
        "Orchid Atelier"
    );
    // Count on the open transaction itself: the preview holds the company lock, so
    // a second pooled connection (`ar.list_customers`) would wait on it forever,
    // and the transaction sees any row the preview wrote, which that one would not.
    let previewed: i64 = tx
        .sql()
        .query_one(
            "SELECT count(*) FROM finance_receivables_customers WHERE company_id=1",
            &[],
        )
        .await?
        .get(0);
    assert_eq!(previewed, 0);
    let answer = create
        .commit(&mut tx, &manager, &input)
        .await?
        .envelope(create_key);
    let customer_id = answer["result"]["record"]["id"].as_i64().unwrap();
    tx.commit().await?;
    let customer = ar.get_customer(db, &manager, 1, customer_id).await?;
    let company = customer.party.id;
    let owner = PartyId::Organisation(OrganisationId::new(company)?);
    let source = OrganisationId::new(1)?;
    let mut raw = db.get_mut().await?;
    let role = bilibi_company::relationship_role_by_code(&**raw, &manager, "customer")
        .await?
        .unwrap();
    let current = bilibi_company::current_relationship(&**raw, &manager, source, owner, role.id)
        .await?
        .unwrap();
    println!(
        "PASS: operation preview writes nothing; one commit creates company, Finance link and current relationship"
    );

    let settings = app
        .services
        .get::<bilibi_settings::Settings>("base/settings.store")?;
    let mut policy = mutations
        .begin(
            raw,
            manager.mutation_context("walkthrough.duplicate-policy"),
        )
        .await?;
    settings
        .put(
            &mut policy,
            &manager,
            bilibi_settings::Target::Tenant,
            "company.duplicates.on_create",
            json!("require_reason"),
        )
        .await?;
    policy.commit().await?;

    // Duplicate suggestions are Core's own masked review, and its policy
    // refuses a second company unless the matching ids and reason are reviewed.
    let duplicate =
        json!({"company_id":1,"new_company":{"name":"Orchid Atelier","code":"orchid-second"}});
    let tx = mutations
        .begin(raw, manager.mutation_context("walkthrough.duplicate"))
        .await?;
    let review = create
        .preview(tx.sql(), &manager, &duplicate)
        .await?
        .envelope(create_key);
    let candidates = review["result"]["changes"]["target"]["creation"]["duplicate_candidates"]
        .as_array()
        .unwrap();
    assert!(candidates.iter().any(|c| c["id"] == company));
    tx.rollback().await?;
    refused(
        ar.create_customer(db, &manager, 1, &duplicate).await,
        "new_company.create_anyway",
        "Matching companies exist",
    );
    let mut accepted = duplicate.clone();
    accepted["new_company"]["create_anyway"] = json!({"candidate_ids":candidates.iter().map(|c|c["id"].clone()).collect::<Vec<_>>(),"reason":"Separate legal entity confirmed"});
    ar.create_customer(db, &manager, 1, &accepted).await?;
    println!("PASS: Core duplicate review and reason survive the composed Finance write");

    // Late audit failure occurs after Core wrote its company and relationship.
    // Every business row and every capture must disappear with the failed write.
    let raw = db.get().await?;
    let before: (i64, i64, i64, i64) = {
        let r=raw.query_one("SELECT (SELECT count(*) FROM companies),(SELECT count(*) FROM company_relationships),(SELECT count(*) FROM finance_receivables_customers),(SELECT count(*) FROM base_audit_mutations)",&[]).await?;
        (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    raw.batch_execute("CREATE FUNCTION customer_capture_fault() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.auditable_type='finance.receivables.customer' THEN RAISE EXCEPTION 'customer composition audit fault'; END IF; RETURN NEW; END $$; CREATE TRIGGER customer_capture_fault BEFORE INSERT ON base_audit_mutations FOR EACH ROW EXECUTE FUNCTION customer_capture_fault()").await?;
    let failed = ar
        .create_customer(
            db,
            &manager,
            1,
            &json!({"new_company":{"name":"Violet Observatory"}}),
        )
        .await;
    let raw = db.get().await?;
    raw.batch_execute("DROP TRIGGER customer_capture_fault ON base_audit_mutations; DROP FUNCTION customer_capture_fault()").await?;
    assert!(failed.is_err());
    let r=raw.query_one("SELECT (SELECT count(*) FROM companies),(SELECT count(*) FROM company_relationships),(SELECT count(*) FROM finance_receivables_customers),(SELECT count(*) FROM base_audit_mutations)",&[]).await?;
    assert_eq!(before, (r.get(0), r.get(1), r.get(2), r.get(3)));
    println!(
        "PASS: late Finance audit failure rolls back company, relationship, customer and all captures"
    );

    // Existing-company linking records a missing relationship in the same write.
    let existing = ar
        .create_customer(
            db,
            &manager,
            1,
            &json!({"record_kind":"company","record_id":10}),
        )
        .await?;
    assert_eq!(existing.party.id, 10);
    // A consumer is created in Core in the same transaction as its customer.
    let consumer = ar.create_customer(db, &manager, 1, &json!({"new_person":{"name":"TV consumer","kind":"human","email":"consumer@example.test","phone":""}})).await?;
    assert_eq!(consumer.party.kind, "person");
    assert_eq!(consumer.code, consumer.party.code);
    assert!(!consumer.code.is_empty());

    let invoice = |date: &str| json!({"kind":"invoice","series_id":series.id,"customer_id":customer.id,"issue_date":date,"lines":[{"description":"Professional services","quantity":"1","unit_price":"100"}]});
    let draft = ar
        .create_draft(db, &manager, 1, &invoice("2026-08-31"))
        .await?;
    // Ending the customer relationship in Companies does not stop invoicing:
    // only the customer's and its company's status decide, so the draft below
    // still issues.
    companies
        .unlink_relationship(db, &manager, current.id, current.version)
        .await?;
    let unrelated = ar
        .create_draft(db, &manager, 1, &invoice("2026-08-31"))
        .await?;
    ar.discard_draft(db, &manager, 1, unrelated.id).await?;
    println!("PASS: a new invoice needs no current customer relationship; status alone decides");

    // Billing intervals, kind priority, primary fallback, complete frozen facts.
    // Malaysia and Kuala Lumpur come from the Platform's bundled reference geography.
    let primary = addresses
        .create_and_attach(
            db,
            &manager,
            owner,
            &AddressInput {
                line1: Some("Primary office".into()),
                ..AddressInput::default()
            },
            &AttachmentInput {
                is_primary: true,
                dates: EffectiveDates::new(Some(day("2000-01-01")), Some(day("2099-12-31")))?,
                ..AttachmentInput::default()
            },
        )
        .await?;
    let long_line = "Billing street ".repeat(30).trim_end().to_owned();
    let billing = addresses
        .create_and_attach(
            db,
            &manager,
            owner,
            &AddressInput {
                line1: Some(long_line.clone()),
                line2: Some("Level 2".into()),
                line3: Some("Accounts office".into()),
                locality: Some("Kuala Lumpur".into()),
                postcode: Some("50000".into()),
                country_iso: Some("MY".into()),
                admin1_code: Some("MY.14".into()),
                ..AddressInput::default()
            },
            &AttachmentInput {
                kinds: vec![AddressKind::Billing],
                dates: EffectiveDates::new(Some(day("2026-08-01")), Some(day("2026-08-31")))?,
                ..AttachmentInput::default()
            },
        )
        .await?;
    let issue_key = "finance.receivables.document.issue";
    let issue = handler(&registry, issue_key);
    let issue_input = json!({"company_id":1,"document_id":draft.id});
    let mut raw = db.get_mut().await?;
    let mut tx = mutations
        .begin(raw, manager.mutation_context("walkthrough.issue"))
        .await?;
    let preview = issue
        .preview(tx.sql(), &manager, &issue_input)
        .await?
        .envelope(issue_key);
    let party = &preview["result"]["changes"]["after"];
    assert_eq!(party["party_tax_identifier"], "C909090");
    assert_eq!(party["party_registration_identifier"], "20269999");
    assert_eq!(party["party_email"], "finance@orchid.example.test");
    assert_eq!(party["party_phone"], "+6031234567");
    assert_eq!(party["party_line1"], long_line);
    let committed = issue
        .commit(&mut tx, &manager, &issue_input)
        .await?
        .envelope(issue_key);
    for key in [
        "name",
        "tax_identifier",
        "registration_identifier",
        "email",
        "phone",
        "line1",
        "line2",
        "line3",
        "locality",
        "postcode",
        "admin1_code",
        "country_iso",
    ] {
        let key = format!("party_{key}");
        assert_eq!(party[&key], committed["result"]["record"][&key]);
    }
    tx.commit().await?;
    // A send preview and a rolled-back commit must not leave a delivery job.
    let send_key = "finance.receivables.document.send";
    let send = handler(&registry, send_key);
    let mail = json!({"company_id":1,"document_id":draft.id,"recipient":"finance@orchid.example.test","subject":"Invoice","body":"Please find your invoice attached."});
    let mut tx = mutations
        .begin(raw, manager.mutation_context("walkthrough.send_invoice"))
        .await?;
    let preview = send
        .preview(tx.sql(), &manager, &mail)
        .await?
        .envelope(send_key);
    assert_eq!(
        preview["result"]["changes"]["recipient"],
        "finance@orchid.example.test"
    );
    send.commit(&mut tx, &manager, &mail).await?;
    tx.rollback().await?;
    let count: i64 = raw
        .query_one("SELECT count(*) FROM finance_receivables_mail", &[])
        .await?
        .get(0);
    assert_eq!(count, 0, "rolled-back send must leave no email or job");
    println!("PASS: invoice send reviews the recipient and rolls back with its plan");
    // Sales workflow (staff@example.test, Company 001 only) prepares drafts but
    // never issues, so it is refused sending the issued invoice outside the company.
    raw.batch_execute(
        "INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES(7,1,'person_7','Sam Sales','human','staff@example.test') ON CONFLICT DO NOTHING;
         INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title) VALUES(7,1,7,1,'Sales') ON CONFLICT DO NOTHING;
         UPDATE users SET person_id=7 WHERE tenant_id=1 AND id=3 AND person_id IS NULL;
         INSERT INTO user_desks(tenant_id,person_id,company_id) SELECT tenant_id,person_id,1 FROM users WHERE tenant_id=1 AND id=3 AND person_id IS NOT NULL ON CONFLICT DO NOTHING;
         SELECT setval(pg_get_serial_sequence('persons','id'),(SELECT max(id) FROM persons));
         SELECT setval(pg_get_serial_sequence('person_affiliations','id'),(SELECT max(id) FROM person_affiliations))",
    )
    .await?;
    let roles: Vec<i64> = raw
        .query(
            "SELECT role_id FROM principal_roles WHERE tenant_id=1 AND user_id=3",
            &[],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    for role in roles {
        grants.assign_role(db, &admin, 3, role, false).await?;
    }
    let mut raw = db.get_mut().await?;
    let sales_role: i64 = raw
        .query_one(
            "SELECT id FROM roles WHERE tenant_id=1 AND code='sales_workflow'",
            &[],
        )
        .await?
        .get(0);
    let mut tx = mutations
        .begin(raw, admin.mutation_context("walkthrough.sales_role"))
        .await?;
    grants
        .assign_role_with_in(
            &mut tx,
            &admin,
            3,
            sales_role,
            true,
            &bilibi_authz::grants::Assignment {
                company_id: Some(1),
                purpose: "Sales team".into(),
                ..Default::default()
            },
        )
        .await?;
    tx.commit().await?;
    let sales = sign_in(db, &app.services, 1, 3).await?;
    assert_eq!(
        ar.get_document(db, &sales, 1, draft.id).await?.status,
        "issued"
    );
    let mut raw = db.get_mut().await?;
    let mut tx = mutations
        .begin(raw, sales.mutation_context("walkthrough.sales_send"))
        .await?;
    assert!(matches!(
        send.preview(tx.sql(), &sales, &mail).await,
        Err(bilibi_agent_api::Error::Forbidden)
    ));
    assert!(matches!(
        send.commit(&mut tx, &sales, &mail).await,
        Err(bilibi_agent_api::Error::Forbidden)
    ));
    tx.rollback().await?;
    println!("PASS: sales workflow reads the issued invoice but its send is refused");
    let key = statement_cover::SEND;
    let statement = handler(&registry, key);
    let input = statement_cover::draft(db, &app.services, &admin, &manager, customer.id).await?;
    let mut raw = db.get_mut().await?;
    let mut tx = mutations
        .begin(raw, manager.mutation_context("walkthrough.statement"))
        .await?;
    let preview = statement
        .preview(&PlanPreview(tx.sql()), &manager, &input)
        .await?
        .envelope(key);
    assert_eq!(
        preview["result"]["statement"]["customer"]["documents"][0]["document_id"],
        draft.id
    );
    let total = &preview["result"]["statement"]["customer"]["total"];
    let total: rust_decimal::Decimal = total
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| total.to_string())
        .parse()?;
    assert_eq!(total, rust_decimal::Decimal::from(100));
    statement.commit(&mut tx, &manager, &input).await?;
    tx.rollback().await?;
    let count: i64 = raw
        .query_one("SELECT count(*) FROM finance_receivables_mail", &[])
        .await?
        .get(0);
    assert_eq!(count, 0, "rolled-back statement must leave no email or job");
    println!(
        "PASS: statement review names the open invoice and its balance; rollback leaves no email"
    );
    if std::env::var_os("BILIBI_PDF_CHROMIUM").is_some() {
        let mut raw = db.get_mut().await?;
        let mut tx = mutations.begin(raw, manager.mutation_context(key)).await?;
        let review = statement
            .preview(&PlanPreview(tx.sql()), &manager, &input)
            .await?
            .envelope(key);
        assert_eq!(review["result"]["subject"], input["subject"]);
        assert_eq!(review["result"]["body"], input["body"]);
        statement.commit(&mut tx, &manager, &input).await?;
        tx.commit().await?;
        statement_cover::delivered(&pool, db, &app.services, &input).await?;
        let pdf = ar.print_document(db, &manager, 1, draft.id).await?;
        assert!(pdf.bytes.starts_with(b"%PDF-"));
        println!("PASS: the issued invoice renders as a PDF");
    }
    let frozen = ar.get_document(db, &manager, 1, draft.id).await?;
    assert_eq!(frozen.party_line1.as_deref(), Some(long_line.as_str()));
    println!(
        "PASS: preview equals committed party facts, including >255-character billing line and inclusive end date"
    );
    let fallback = ar
        .create_draft(db, &manager, 1, &invoice("2026-09-01"))
        .await?;
    let issued = ar.issue_document(db, &manager, 1, fallback.id).await?;
    assert_eq!(issued.party_line1.as_deref(), Some("Primary office"));
    println!("PASS: expired billing attachment falls back to primary address");
    let stale_draft = ar
        .create_draft(db, &manager, 1, &invoice("2026-08-31"))
        .await?;
    let stale_input = json!({"company_id":1,"document_id":stale_draft.id});
    let mut raw = db.get_mut().await?;
    let review_tx = mutations
        .begin(raw, manager.mutation_context("walkthrough.changed-billing"))
        .await?;
    issue
        .preview(review_tx.sql(), &manager, &stale_input)
        .await?;
    // The preview holds the company lock until its transaction ends, so the
    // billing change cannot run beside it: end that transaction, change the
    // address, then try to commit on a new one. The review is local to the
    // transaction it was taken on, so the old preview cannot authorise it.
    review_tx.rollback().await?;
    addresses
        .update(
            db,
            &manager,
            billing.address.id,
            &bilibi_address::Update {
                version: billing.address.version,
                address: AddressInput {
                    line1: Some("Changed billing office".into()),
                    ..billing.address.address.clone()
                },
            },
        )
        .await?;
    let mut raw = db.get_mut().await?;
    let mut review_tx = mutations
        .begin(
            raw,
            manager.mutation_context("walkthrough.changed-billing-commit"),
        )
        .await?;
    let changed = issue.commit(&mut review_tx, &manager, &stale_input).await;
    assert!(
        matches!(
            changed,
            Err(bilibi_agent_api::Error::Backend(
                bilibi_database::Error::Conflict
            ))
        ),
        "changed billing must require a fresh issue review"
    );
    review_tx.rollback().await?;
    assert_eq!(
        ar.get_document(db, &manager, 1, stale_draft.id)
            .await?
            .status,
        "draft"
    );
    println!(
        "PASS: a billing address changed after preview refuses the reviewed issue without posting"
    );
    assert_eq!(
        ar.get_document(db, &manager, 1, draft.id)
            .await?
            .party_line1,
        frozen.party_line1
    );
    assert_eq!(
        bilibi_address::billing_address(&**db.get().await?, &manager, owner, &day("2026-09-01"))
            .await?
            .unwrap()
            .address
            .id,
        primary.address.id
    );
    println!("PASS: subsequent address changes leave issued snapshots unchanged");
    let mask_draft = ar
        .create_draft(db, &manager, 1, &invoice("2026-08-31"))
        .await?;
    grants
        .set_direct(
            db,
            &admin,
            manager.user(),
            "admin.address.view",
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    refused(
        ar.issue_document(db, &manager, 1, mask_draft.id).await,
        "customer_id",
        "Addresses view permission",
    );
    grants
        .set_direct(db, &admin, manager.user(), "admin.address.view", None)
        .await?;
    assert_eq!(
        ar.get_document(db, &manager, 1, mask_draft.id)
            .await?
            .status,
        "draft"
    );
    assert!(
        ledger
            .get_entry(db, &manager, 1, frozen.ledger_entry_id.unwrap())
            .await?
            .id
            > 0
    );
    println!("PASS: address-view denial leaves the invoice unissued");
    println!(
        "PASS: all customer composition checks completed; invoice {} customer {}",
        draft.id, customer.id
    );
    if std::env::var("CUSTOMERS_BROWSER").as_deref() == Ok("1") {
        bilibi_walkthrough_fixture::set_instance_role(db, "development").await?;
        let executor = bilibi_queue::Executor::from_services(
            &app.services,
            &pool,
            bilibi_queue::Config::default(),
        )?;
        let (_stop, stopped) = tokio::sync::watch::channel(false);
        tokio::spawn(async move { executor.run(stopped).await });
        let listener = tokio::net::TcpListener::bind(
            std::env::var("BIND_ADDR").unwrap_or("127.0.0.1:43999".into()),
        )
        .await?;
        println!(
            "Customer browser proof at {origin}; manager@example.test uses the walkthrough password."
        );
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
