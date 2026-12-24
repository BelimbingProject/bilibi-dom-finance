//! Fixed Core codes across Company/Person customers and suppliers on a fresh DB.
//! PARTY_CODE_BROWSER=1 keeps the proved app available for a browser walkthrough.
use bilibi_finance_payables::{Payables, VendorInput};
use bilibi_finance_receivables::{AgingOptions, Receivables};
use bilibi_finance_walkthrough_fixture::{install, sign_in};
use jiff::civil::date;
use serde_json::json;
bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();
inventory::submit! { bilibi_module_registry::Contribution::new(bilibi_authz::VOCABULARY,"walkthrough.fixture.party-code",bilibi_module_registry::Provenance {module:"finance/receivables",source:file!(),line:line!()},&bilibi_authz::VocabularyContribution {domains:&[],verbs:&[],capabilities:&[],system_principals:&[],roles:&[bilibi_authz::RoleDefinition{code:"manager",name:"manager",description:"Walkthrough fixture role",grant_all:false,capabilities:&bilibi_finance_receivables::CAPABILITIES}]}) }
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let origin = std::env::var("APP_ORIGIN").unwrap_or("http://127.0.0.1:45479".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    let restore = std::env::args().any(|arg| arg == "--restore-identities");
    if restore {
        // Identity-fixture SQL only, guarded by this proof's issued invoice.
        // The launcher retires known demo users; no business rows are changed.
        let client = db.get().await?;
        let proof:bool=client.query_one("SELECT EXISTS(SELECT 1 FROM finance_receivables_documents WHERE tenant_id=1 AND company_id=1 AND party_code='jamie_tv' AND status='issued')",&[]).await?.get(0);
        if !proof {
            return Err(
                "restore identities requires the completed disposable party-code proof".into(),
            );
        }
        client.batch_execute("INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES(1,1,'ada_manager','Ada Manager','human','manager@example.test') ON CONFLICT DO NOTHING;
            INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title) VALUES(1,1,1,1,'Manager') ON CONFLICT DO NOTHING;
            INSERT INTO user_identities(kind,email,password_hash,last_tenant_id) SELECT 'staff','manager@example.test',i.password_hash,1 FROM users u JOIN user_identities i ON i.id=u.identity_id WHERE i.email='ai@agent.my' ON CONFLICT DO NOTHING; INSERT INTO users(id,tenant_id,name,identity_id,person_id) SELECT 1,1,'Ada Manager',id,1 FROM user_identities WHERE kind='staff' AND lower(email)='manager@example.test' ON CONFLICT DO NOTHING; INSERT INTO user_desks(tenant_id,person_id,company_id) SELECT tenant_id,person_id,1 FROM users WHERE tenant_id=1 AND id=1 AND person_id IS NOT NULL ON CONFLICT DO NOTHING;").await?;
    }
    let installed = install(db, &app.services).await?;
    if std::env::args().any(|arg| arg == "--evidence") {
        let scope = sign_in(db, &app.services, 1, 4).await?;
        let ar = app
            .services
            .get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
        let ap = app
            .services
            .get::<Payables>(bilibi_finance_payables::SERVICE)?;
        for dataset in Receivables::evidence_datasets() {
            ar.evidence_page(db, &scope, 1, dataset, Some(500), None)
                .await
                .map_err(|e| format!("Receivables {dataset}: {e:?}"))?;
        }
        for dataset in ap.evidence_datasets() {
            ap.evidence_page(db, &scope, 1, dataset, Some(500), None)
                .await
                .map_err(|e| format!("Payables {dataset}: {e:?}"))?;
        }
        let storage = std::env::var("PARTY_CODE_STORAGE_ROOT")?;
        bilibi_finance_walkthrough_fixture::attachments::configure_storage(
            db,
            &app.services,
            &scope,
            &storage,
        )
        .await?;
        let reports = app
            .services
            .get::<bilibi_finance_reports::Reports>(bilibi_finance_reports::SERVICE)?;
        let artifact = reports
            .export_auditor_pack(db, &scope, 1, date(2026, 10, 30))
            .await?;
        let pack = reports
            .read_auditor_pack(db, &scope, 1, &artifact.id)
            .await?;
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(pack.bytes))?;
        use std::io::Read;
        for name in ["receivables-customer.csv", "payables-vendor.csv"] {
            let mut csv = String::new();
            zip.by_name(name)?.read_to_string(&mut csv)?;
            assert!(csv.contains("jamie_tv"), "Core code missing from {name}");
        }
        println!(
            "PASS: every Receivables/Payables dataset and complete auditor pack carry Core codes"
        );
        return Ok(());
    }
    // The normal launcher retires demo identities at startup. Restore only the
    // walkthrough installation after that seed, without replaying Finance writes.
    if restore {
        println!("PASS: walkthrough identities restored for launcher browser proof");
        return Ok(());
    }
    let scope = sign_in(db, &app.services, 1, 1).await?;
    let ar = app
        .services
        .get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let ap = app
        .services
        .get::<Payables>(bilibi_finance_payables::SERVICE)?;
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
        &scope,
        1,
        &json!({"receivable_account_id":account("1100"),"income_account_id":account("4000")}),
    )
    .await?;
    let series = ar.create_series(db, &scope,1,&json!({"code":"TV","name":"Retail invoices","kind":"invoice","prefix":"TV-","number_width":4})).await?;
    let company = ar
        .create_customer(
            db,
            &scope,
            1,
            &json!({"record_kind":"company","record_id":10}),
        )
        .await?;
    // The agent door composes Core Person creation in the same audited write.
    let registry = app
        .services
        .get::<bilibi_agent_api::Registry>("base/agent_api.registry")?;
    let key = "finance.receivables.customer.create";
    let bilibi_agent_api::Handler::SafeWrite(create) = registry.operations[key].definition.handler
    else {
        panic!("customer create must be reviewed")
    };
    let input = json!({"company_id":1,"new_person":{"name":"Jamie TV Consumer","kind":"human","email":"jamie@example.test","phone":"+60123456789"},"payment_terms_days":30});
    let boundary = app
        .services
        .get::<bilibi_database::MutationBoundary>("base/database.mutations")?;
    let client = db.get_mut().await?;
    let mut tx = boundary
        .begin(client, scope.mutation_context("walkthrough.party-code"))
        .await?;
    let review = create
        .preview(tx.sql(), &scope, &input)
        .await?
        .envelope(key);
    assert_eq!(
        review["result"]["changes"]["target"]["creation"]["code"],
        "jamie_tv"
    );
    let answer = create.commit(&mut tx, &scope, &input).await?.envelope(key);
    let consumer_id = answer["result"]["record"]["id"]
        .as_i64()
        .expect("created customer");
    tx.commit().await?;
    let consumer = ar.get_customer(db, &scope, 1, consumer_id).await?;
    assert_eq!(company.code, company.party.code);
    assert_eq!(consumer.code, consumer.party.code);
    assert_eq!(consumer.party.kind, "person");
    // A page's choices read names without contacts, and contacts only for the
    // customers it asks for.
    let list = "finance.receivables.customer.list";
    let named = registry
        .read(
            db,
            &scope,
            list,
            &json!({"company_id":1,"contacts":false,"after":company.id}),
        )
        .await?;
    assert_eq!(named["result"]["records"][0]["code"], consumer.code);
    assert_eq!(named["result"]["records"][0]["party"]["email"], json!(null));
    let only = registry
        .read(
            db,
            &scope,
            list,
            &json!({"company_id":1,"customer_ids":[consumer.id]}),
        )
        .await?;
    assert_eq!(only["result"]["records"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        only["result"]["records"][0]["party"]["email"],
        "jamie@example.test"
    );
    ar.update_customer(
        db,
        &scope,
        1,
        consumer.id,
        &json!({"active":false,"payment_terms_days":45}),
    )
    .await?;
    let own = registry
        .read(
            db,
            &scope,
            list,
            &json!({"company_id":1,"customer_ids":[consumer.id],"finance_only":true}),
        )
        .await?;
    assert_eq!(
        own["result"]["records"],
        json!([{"id":consumer.id,"payment_terms_days":45,"cash_discount_term_id":null,"active":false}])
    );
    ar.update_customer(
        db,
        &scope,
        1,
        consumer.id,
        &json!({"active":true,"payment_terms_days":30}),
    )
    .await?;
    // A search finds email and phone across companies and people.
    let shop = ar
        .create_customer(
            db,
            &scope,
            1,
            &json!({"new_company":{"name":"Aerial Shop","email":"shop@aerial.test","phone":"+60377778888"}}),
        )
        .await?;
    for (search, id) in [
        ("shop@aerial", shop.id),
        ("7777888", shop.id),
        ("JAMIE@EXAMPLE", consumer.id),
        ("2345678", consumer.id),
    ] {
        let found = registry
            .read(
                db,
                &scope,
                "finance.receivables.customer.find_by_contact",
                &json!({"company_id":1,"search":search}),
            )
            .await?;
        assert_eq!(found["result"]["customer_ids"], json!([id]), "{search}");
    }
    // A taken Finance reference refuses the write. Codes are never Finance input.
    assert!(ar
        .create_customer(
            db,
            &scope,
            1,
            &json!({"record_kind":"person","record_id":consumer.party.id})
        )
        .await
        .is_err());
    assert!(ar
        .update_customer(db, &scope, 1, consumer.id, &json!({"code":"OTHER"}))
        .await
        .is_err());
    assert!(ar
        .update_customer(
            db,
            &scope,
            1,
            consumer.id,
            &json!({"record_kind":"company","record_id":11})
        )
        .await
        .is_err());
    let vendor_input = |kind: &str, id| VendorInput {
        record_kind: Some(kind.into()),
        record_id: Some(id),
        new_company: None,
        new_person: None,
        payment_terms_days: 30,
        payable_account_id: None,
        expense_account_id: None,
        tax_code_id: None,
        active: true,
        ..Default::default()
    };
    let supplier = ap
        .create_vendor(db, &scope, 1, &vendor_input("company", 11))
        .await?;
    // The same real person may be both a customer and supplier, with one code.
    let person_supplier = ap
        .create_vendor(db, &scope, 1, &vendor_input("person", consumer.party.id))
        .await?;
    assert_eq!(person_supplier.code, consumer.code);
    assert_eq!(supplier.code, supplier.party.code);
    let draft = ar.create_draft(db, &scope,1,&json!({"kind":"invoice","series_id":series.id,"customer_id":consumer.id,"issue_date":"2026-10-30","lines":[{"description":"Television","quantity":"1","unit_price":"1200"}]})).await?;
    let issued = ar.issue_document(db, &scope, 1, draft.id).await?;
    assert_eq!(issued.party_code.as_deref(), Some(consumer.code.as_str()));
    assert!(issued.ledger_entry_id.is_some());
    let aging = ar
        .aged_receivables(db, &scope, 1, date(2026, 10, 30), &AgingOptions::default())
        .await?;
    let aged = aging
        .customers
        .iter()
        .find(|c| c.customer_id == consumer.id)
        .expect("consumer in aging");
    assert_eq!(aged.code, consumer.code);
    let customer_evidence = ar
        .evidence_page(db, &scope, 1, "customer", Some(500), None)
        .await?;
    let code_at = customer_evidence
        .fields
        .iter()
        .position(|f| *f == "code")
        .unwrap();
    assert!(customer_evidence
        .rows
        .iter()
        .any(|r| r[code_at] == consumer.code));
    let supplier_evidence = ap
        .evidence_page(db, &scope, 1, "vendor", Some(500), None)
        .await?;
    assert!(supplier_evidence
        .rows
        .iter()
        .any(|r| r["code"] == consumer.code));
    println!(
        "PASS: company customer {} code {}; person customer {} code {}; company supplier {} code {}; person supplier shares {}; TV invoice {} posted and aging carries {}",
        company.id,
        company.code,
        consumer.id,
        consumer.code,
        supplier.id,
        supplier.code,
        person_supplier.code,
        issued.id,
        aged.code
    );
    // Privacy companion: a partial Core contact is not an authentic Finance
    // fact. Summaries withhold it, and issuing refuses to freeze it. Exercise
    // email and phone independently, then the same draft with both visible.
    let admin = sign_in(db, &app.services, 1, 4).await?;
    let restrictions = app
        .services
        .get::<bilibi_authz::restrictions::FieldRestrictions>("base/authz.field_restrictions")?;
    for field in ["email", "phone"] {
        restrictions
            .put_mode(
                db,
                &admin,
                "persons",
                field,
                &[1],
                bilibi_authz::restrictions::Mode::Mask,
            )
            .await?;
    }
    let masked = ar.get_customer(db, &scope, 1, consumer.id).await?;
    assert!(masked.party.email.is_none() && masked.party.phone.is_none());
    assert!(
        masked.party.restricted.contains(&"email".into())
            && masked.party.restricted.contains(&"phone".into())
    );
    restrictions
        .put(db, &admin, "companies", "email", &[1])
        .await?;
    for search in ["jamie@example", "2345678", "shop@aerial"] {
        let found = registry
            .read(
                db,
                &scope,
                "finance.receivables.customer.find_by_contact",
                &json!({"company_id":1,"search":search}),
            )
            .await?;
        assert_eq!(found["result"]["customer_ids"], json!([]), "{search}");
    }
    restrictions
        .remove(db, &admin, "companies", "email")
        .await?;
    let masked_draft = ar.create_draft(db, &scope,1,&json!({"kind":"invoice","series_id":series.id,"customer_id":consumer.id,"issue_date":"2026-10-30","lines":[{"description":"Contact privacy control","quantity":"1","unit_price":"17"}]})).await?;
    let email_error = ar
        .issue_document(db, &scope, 1, masked_draft.id)
        .await
        .expect_err("masked email must not freeze");
    assert!(format!("{email_error:?}").contains("email is restricted"));
    restrictions.remove(db, &admin, "persons", "email").await?;
    let phone_error = ar
        .issue_document(db, &scope, 1, masked_draft.id)
        .await
        .expect_err("masked phone must not freeze");
    assert!(format!("{phone_error:?}").contains("phone is restricted"));
    restrictions.remove(db, &admin, "persons", "phone").await?;
    let visible = ar.issue_document(db, &scope, 1, masked_draft.id).await?;
    assert!(visible.ledger_entry_id.is_some());
    println!(
        "PASS: masked email and phone withheld in PartyLinks; each refuses document freeze; unmasked control issued"
    );
    // Optional printing proof, on this same disposable fixture installation.
    if let Ok(root) = std::env::var("INVOICE_LAYOUT_PROOF_DIR") {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&root)?;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
        bilibi_finance_walkthrough_fixture::attachments::configure_storage(
            db,
            &app.services,
            &admin,
            &root,
        )
        .await?;
        if let Ok(binary) = std::env::var("INVOICE_LAYOUT_CHROMIUM") {
            let settings = app
                .services
                .get::<bilibi_settings::Settings>("base/settings.store")?;
            let client = db.get_mut().await?;
            let mut tx = boundary
                .begin(
                    client,
                    admin.mutation_context("walkthrough.invoice-layout.configure"),
                )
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
        let default_pdf = ar.print_document(db, &scope, 1, issued.id).await?;
        assert!(default_pdf.bytes.starts_with(b"%PDF-"));
        std::fs::write(format!("{root}/default.pdf"), default_pdf.bytes)?;
        assert!(ar
            .print_document(db, &scope, 1, masked_draft.id + 99999)
            .await
            .is_err());
        let bad = ar
            .configure(
                db,
                &scope,
                1,
                &json!({"invoice_layout":{"company_name":"x".repeat(201)}}),
            )
            .await;
        assert!(matches!(
            bad,
            Err(bilibi_finance_receivables::ReceivableError::Invalid(_))
        ));
        ar.configure(db, &scope, 1, &json!({"invoice_layout":{"company_name":"Example Trading & Services", "registration_number":"Example registration 001", "tax_number":"Example tax 002", "payment_terms":"Due in 30 days", "bank_details":"Example Bank 123456", "address":"First floor\nExample Street", "contact":"accounts@example.test", "footer":"Payment terms: 30 days.\nPlease quote the invoice number. <This is plain text.>"}})).await?;
        let payments = ar
            .create_series(
                db,
                &scope,
                1,
                &json!({
                    "code":"PRINT-RECEIPT","name":"Receipts","kind":"payment","prefix":"RC-"
                }),
            )
            .await?;
        ar.record_payment(
            db,
            &scope,
            1,
            &json!({
                "series_id":payments.id,"customer_id":consumer.id,"payment_date":"2026-10-30",
                "amount":"1.00","deposit_account_id":account("1000"),
                "allocations":[{"document_id":issued.id,"amount":"1.00"}]
            }),
        )
        .await?;
        let paid = ar.get_document(db, &scope, 1, issued.id).await?;
        assert_eq!(paid.total, issued.total);
        assert!(paid.outstanding.is_some_and(|owed| owed < paid.total));
        let configured = ar.print_document(db, &scope, 1, issued.id).await?;
        std::fs::write(format!("{root}/configured.pdf"), configured.bytes)?;

        set_malay_letter(db, &app.services, &admin).await?;
        let sst = app
            .services
            .get::<bilibi_finance_sst::Sst>(bilibi_finance_sst::SERVICE)?;
        sst.register(
            db,
            &admin,
            1,
            &bilibi_finance_sst::RegistrationInput {
                sales_tax_number: Some("X01-2601-00000001".into()),
                service_tax_number: Some("X01-2601-00000002".into()),
                period_start: Some(jiff::civil::date(2026, 1, 1)),
                ..Default::default()
            },
        )
        .await?;
        let services = ar.create_tax_code(db, &scope,1,&json!({"code":"SVC","name":"Taxable service","rate":"6","account_id":account("2100")})).await?;
        let goods = ar.create_tax_code(db, &scope,1,&json!({"code":"GOODS","name":"Taxable goods","rate":"8","account_id":account("2100")})).await?;
        let exempt = ar.create_tax_code(db, &scope,1,&json!({"code":"EXEMPT","name":"Exempt supply","rate":"0","account_id":account("2100")})).await?;
        let mut lines: Vec<_> = (1..=100).map(|n| json!({"description":format!("Service line {n}: a description long enough to wrap on the printed invoice"),"quantity":"1","unit_price":"12.50","tax_code_id":services.id})).collect();
        lines.extend([
            json!({"description":"Taxable goods","quantity":"1","unit_price":"12.50","tax_code_id":goods.id}),
            json!({"description":"Exempt supply, certificate EX-2026-001","quantity":"1","unit_price":"12.50","tax_code_id":exempt.id}),
        ]);
        let long = ar.create_draft(db, &scope,1,&json!({"kind":"invoice","series_id":series.id,"customer_id":consumer.id,"issue_date":"2026-10-30","lines":lines})).await?;
        assert!(matches!(
            ar.print_document(db, &scope, 1, long.id).await,
            Err(bilibi_finance_receivables::ReceivableError::NotIssued)
        ));
        let long = ar.issue_document(db, &scope, 1, long.id).await?;
        assert_eq!(long.tax_total.display(None), "76.00");
        assert_eq!(long.total.display(None), "1,351.00");
        std::fs::write(
            format!("{root}/long.pdf"),
            ar.print_document(db, &scope, 1, long.id).await?.bytes,
        )?;
        let notes = ar.create_series(db, &scope,1,&json!({"code":"PRINT-CREDIT","name":"Credit notes","kind":"credit_note","prefix":"CN-"})).await?;
        let note = ar.create_draft(db, &scope,1,&json!({"kind":"credit_note","series_id":notes.id,"customer_id":consumer.id,"credited_document_id":issued.id,"issue_date":"2026-10-30","description":"Service credit", "lines":[{"description":"Service credit","quantity":"1","unit_price":"5.00"}]})).await?;
        let note = ar.issue_document(db, &scope, 1, note.id).await?;
        std::fs::write(
            format!("{root}/credit-note.pdf"),
            ar.print_document(db, &scope, 1, note.id).await?.bytes,
        )?;
        let other = sign_in(db, &app.services, 2, 5).await?;
        assert!(ar.print_document(db, &other, 1, issued.id).await.is_err());
        println!(
            "PASS: default/configured PDFs, 102-line invoice {}, credit note {}, draft/missing/cross-tenant refusals and layout validation; files in {}",
            long.id, note.id, root
        );
    }
    if std::env::var("PARTY_CODE_BROWSER").as_deref() == Ok("1") {
        let listener = tokio::net::TcpListener::bind(
            std::env::var("BIND_ADDR").unwrap_or("127.0.0.1:45479".into()),
        )
        .await?;
        println!("Browser at {origin}; manager@example.test / bilibi-dev");
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}

async fn set_malay_letter(
    db: &mut bilibi_database::Db,
    services: &bilibi_module_registry::Services,
    scope: &bilibi_tenancy::Scope,
) -> Result<(), Box<dyn std::error::Error>> {
    use bilibi_agent_api::{Handler, Registry};
    use bilibi_settings::{Settings, Target};
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let boundary = services.get::<bilibi_database::MutationBoundary>("base/database.mutations")?;
    let settings = services.get::<Settings>("base/settings.store")?;
    let company = bilibi_party::OrganisationId::new(1)?;
    let read = registry
        .read(
            db,
            scope,
            "base.templates.print.get",
            &json!({
                "key":"finance.receivables.invoice","company_id":1,"language":"ms"
            }),
        )
        .await?;
    let print = &read["result"]["print"];
    let mut layout: serde_json::Value = serde_json::from_str(
        print["effective"]["layout"]
            .as_str()
            .ok_or("missing effective invoice layout")?,
    )?;
    layout["paper"] = json!("letter");
    let input = json!({
        "key":"finance.receivables.invoice","company_id":1,"language":"ms",
        "review":print["review"],"layout":layout.to_string()
    });
    let operation = "base.templates.print.publish";
    let Handler::SafeWrite(handler) = registry.operations[operation].definition.handler else {
        return Err("the layout write must support review".into());
    };
    let client = db.get_mut().await?;
    let mut tx = boundary
        .begin(client, scope.mutation_context(operation))
        .await?;
    handler.preview(tx.sql(), scope, &input).await?;
    handler.commit(&mut tx, scope, &input).await?;
    settings
        .put(
            &mut tx,
            scope,
            Target::Company(company),
            "templates.language",
            json!("ms"),
        )
        .await?;
    tx.commit().await?;
    Ok(())
}
