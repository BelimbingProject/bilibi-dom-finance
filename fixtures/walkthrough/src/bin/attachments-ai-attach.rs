//! Disposable running proof for `finance.attachments.attach` and optional
//! receipt-to-draft-bill capture on `finance.payables.bill.create` (issue #334).
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use bilibi_agent_api::{Handler, Registry, INLINE_FILE_BYTES};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_authz::Reach;
use bilibi_database::MutationBoundary;
use bilibi_finance_attachments::{Attachments, SERVICE as ATTACHMENTS_SERVICE};
use bilibi_finance_ledger::Ledger;
use bilibi_finance_payables::{
    Payables, Settings, SettingsInput, DOCUMENT_SOURCE, SERVICE as PAYABLES_SERVICE,
};
use bilibi_finance_walkthrough_fixture::{
    attachments::configure_storage, commit_write_operation, install, preview_write_operation,
    sign_in, COMPANY,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::os::unix::fs::PermissionsExt;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reconciliation_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_einvoice_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payroll_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reports_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn is_forbidden(err: &(dyn std::error::Error + 'static)) -> bool {
    matches!(
        err.downcast_ref::<bilibi_agent_api::Error>(),
        Some(
            bilibi_agent_api::Error::Forbidden
                | bilibi_agent_api::Error::Backend(bilibi_database::Error::Forbidden)
        )
    )
}

fn is_not_found_or_forbidden(err: &(dyn std::error::Error + 'static)) -> bool {
    is_forbidden(err)
        || matches!(
            err.downcast_ref::<bilibi_agent_api::Error>(),
            Some(
                bilibi_agent_api::Error::NotFound
                    | bilibi_agent_api::Error::Backend(bilibi_database::Error::NotFound)
            )
        )
}

fn assert_redacted(record: &Value) {
    for hidden in [
        "artifact_id",
        "events",
        "source_module",
        "captured_by_user_id",
        "captured_by_impersonator_id",
    ] {
        assert!(
            record.get(hidden).is_none(),
            "attachment output leaked {hidden}: {record}"
        );
    }
}

async fn count_rows(db: &bilibi_database::Db, sql: &str) -> Outcome<i64> {
    let client = db.get().await?;
    Ok(client.query_one(sql, &[]).await?.get(0))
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4334".into());
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    let services = &app.services;
    let installed = install(db, services).await?;

    let manager = sign_in(db, services, 1, 1).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let staff = sign_in(db, services, 1, 3).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let other_tenant = sign_in(db, services, 2, 5).await?;

    let storage_root = std::env::var("BILIBI_ATTACHMENTS_DEMO_ROOT")
        .unwrap_or_else(|_| format!("/tmp/bilibi-ai-attach-334-{}", std::process::id()));
    std::fs::create_dir_all(&storage_root)?;
    std::fs::set_permissions(&storage_root, std::fs::Permissions::from_mode(0o700))?;
    configure_storage(db, services, &admin, &storage_root).await?;

    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let attachments = services.get::<Attachments>(ATTACHMENTS_SERVICE)?;
    let payables = services.get::<Payables>(PAYABLES_SERVICE)?;
    let _ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let grants = services.get::<Grants>("base/authz.grants")?;

    println!("== 1. Registry descriptions and guides");
    let attach_desc = {
        let client = db.get().await?;
        registry
            .describe(&**client, &manager, "finance.attachments.attach")
            .await?
    };
    assert_eq!(attach_desc["output"]["x-plan-only"], true);
    assert_eq!(
        attach_desc["input"]["properties"]["content"]["writeOnly"],
        true
    );
    let bill_desc = {
        let client = db.get().await?;
        registry
            .describe(&**client, &manager, "finance.payables.bill.create")
            .await?
    };
    assert_eq!(
        bill_desc["input"]["properties"]["attachments"]["items"]["properties"]["content"]
            ["writeOnly"],
        true
    );
    let guide = {
        let client = db.get().await?;
        registry
            .guide(&**client, &manager, "finance.attachments")
            .await?
    };
    let guide_body = guide["body"].as_str().unwrap_or("");
    assert!(!guide_body.is_empty() && guide_body.len() <= 8192);
    println!(
        "describe + guide checks passed (attachments guide = {} bytes)",
        guide_body.len()
    );

    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .expect("fixture account")
            .id
    };
    let ap_account = account("2000");
    let expense_account = account("5000");
    payables
        .put_settings(
            db,
            &manager,
            COMPANY,
            &SettingsInput {
                settings: Settings {
                    payable_account_id: ap_account,
                    quantity_tolerance: None,
                    price_tolerance: None,
                    realized_fx_gain_account_id: None,
                    realized_fx_loss_account_id: None,
                    supplier_advance_account_id: None,
                },
                reason: Some("Setup payables for attachment proof".into()),
            },
        )
        .await?;
    let vendor_res = commit_write_operation(
        db,
        services,
        &manager,
        "finance.payables.vendor.create",
        &json!({
            "company_id": COMPANY,
            "new_company": {
                "name": "Sample Supplier Ltd"
            },
            "payment_terms_days": 30
        }),
    )
    .await?;
    let vendor_id = vendor_res["result"]["record"]["id"]
        .as_i64()
        .expect("vendor id");

    println!("== 2. finance.attachments.attach dry-run plan, commit, list, read and audit");
    let plain_bill = commit_write_operation(
        db,
        services,
        &manager,
        "finance.payables.bill.create",
        &json!({
            "company_id": COMPANY,
            "vendor_id": vendor_id,
            "party_document_number": "INV-PLAIN-001",
            "document_date": "2026-03-10",
            "lines": [{"description": "Supplies", "account_id": expense_account, "amount": "120.00"}]
        }),
    )
    .await?;
    let bill_id = plain_bill["result"]["record"]["id"]
        .as_i64()
        .expect("bill id");
    assert!(
        plain_bill["result"].get("attachments").is_none(),
        "plain bill.create must not add attachments key"
    );

    let receipt_bytes = b"%PDF-1.4\n% Sample supplier receipt 001\n%%EOF\n";
    let receipt_sha = sha256_hex(receipt_bytes);
    let attach_input = json!({
        "company_id": COMPANY,
        "source": DOCUMENT_SOURCE,
        "document_id": bill_id,
        "file_name": "receipt-001.pdf",
        "content": BASE64.encode(receipt_bytes),
        "content_type": "application/pdf"
    });

    let before_att_count = count_rows(db, "SELECT count(*) FROM finance_attachments").await?;
    let before_art_count = count_rows(db, "SELECT count(*) FROM base_artifacts").await?;
    let plan = preview_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &attach_input,
    )
    .await?;
    assert_eq!(plan["valid"], true, "attach plan failed: {plan}");
    assert!(
        plan["operations"][0]["input"].get("content").is_none(),
        "plan must scrub writeOnly content"
    );
    let preview_step = &plan["results"][0]["preview"]["result"];
    assert_eq!(preview_step["file_name"], "receipt-001.pdf");
    assert_eq!(preview_step["content_type"], "application/pdf");
    assert_eq!(preview_step["byte_size"], receipt_bytes.len() as i64);
    assert_eq!(preview_step["sha256"], receipt_sha);
    assert_eq!(preview_step["document_date"], "2026-03-10");
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM finance_attachments").await?,
        before_att_count,
        "dry-run plan must not insert attachment rows"
    );
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM base_artifacts").await?,
        before_art_count,
        "dry-run plan must not store artifact bytes"
    );

    let committed = commit_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &attach_input,
    )
    .await?;
    let att_rec = &committed["result"]["record"];
    assert_redacted(att_rec);
    let att_id = att_rec["id"].as_i64().expect("attachment id");
    assert_eq!(att_rec["file_name"], "receipt-001.pdf");
    assert_eq!(att_rec["sha256"], receipt_sha);
    assert_eq!(att_rec["status"], "standing");

    let listed = {
        let client = db.get().await?;
        registry
            .call_on(
                &**client,
                &manager,
                "finance.attachments.list",
                &json!({"company_id": COMPANY, "source": DOCUMENT_SOURCE, "document_id": bill_id}),
            )
            .await?
    };
    let listed_rows = listed["result"]["records"]
        .as_array()
        .expect("records array");
    assert!(
        listed_rows
            .iter()
            .any(|row| row["id"].as_i64() == Some(att_id) && row["file_name"] == "receipt-001.pdf"),
        "attached file missing from finance.attachments.list: {listed}"
    );
    let downloaded = attachments
        .read_attachment(db, &manager, COMPANY, att_id)
        .await?;
    assert_eq!(downloaded.bytes, receipt_bytes);
    assert_eq!(downloaded.sha256, receipt_sha);
    let audit_rows = count_rows(
        db,
        &format!("SELECT count(*) FROM base_audit_mutations WHERE auditable_type='finance.attachments.attachment' AND auditable_id='{att_id}'"),
    )
    .await?;
    assert!(audit_rows >= 1, "missing audit row for attachment {att_id}");

    // Work-company default (omit company_id) + attaching to a final (posted) bill
    let _approved = payables
        .approve_document(db, &admin, COMPANY, bill_id)
        .await?;
    let post_bill_attach = commit_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &json!({
            "source": DOCUMENT_SOURCE,
            "document_id": bill_id,
            "file_name": "supporting-note.txt",
            "content": BASE64.encode(b"supporting note after posting"),
            "content_type": "text/plain"
        }),
    )
    .await?;
    assert_eq!(
        post_bill_attach["result"]["record"]["file_name"],
        "supporting-note.txt"
    );
    println!("attach plan, commit, list, download, audit, omitted company_id and final-record attach passed");

    println!("== 3. finance.attachments.attach refusal paths");
    // Viewer lacks finance.attachments.create
    let err = commit_write_operation(
        db,
        services,
        &viewer,
        "finance.attachments.attach",
        &attach_input,
    )
    .await
    .expect_err("viewer must be refused");
    assert!(
        is_forbidden(err.as_ref()),
        "expected Forbidden for viewer, got {err:?}"
    );

    // Staff granted attachments.create + ledger.view, but payables.view denied -> Forbidden
    grants
        .set_direct(
            db,
            &admin,
            3,
            "finance.attachments.create",
            Some(Direct::Allow(Reach::All)),
        )
        .await?;
    grants
        .set_direct(
            db,
            &admin,
            3,
            "finance.ledger.view",
            Some(Direct::Allow(Reach::All)),
        )
        .await?;
    grants
        .set_direct(db, &admin, 3, "finance.payables.view", Some(Direct::Deny))
        .await?;
    let err = commit_write_operation(
        db,
        services,
        &staff,
        "finance.attachments.attach",
        &attach_input,
    )
    .await
    .expect_err("missing source view capability must be refused");
    assert!(
        is_forbidden(err.as_ref()),
        "expected Forbidden without source view capability, got {err:?}"
    );

    // Deny ledger.view while allowing payables.view -> Forbidden
    grants
        .set_direct(
            db,
            &admin,
            3,
            "finance.payables.view",
            Some(Direct::Allow(Reach::All)),
        )
        .await?;
    grants
        .set_direct(db, &admin, 3, "finance.ledger.view", Some(Direct::Deny))
        .await?;
    let err = commit_write_operation(
        db,
        services,
        &staff,
        "finance.attachments.attach",
        &attach_input,
    )
    .await
    .expect_err("missing ledger.view must be refused");
    assert!(
        is_forbidden(err.as_ref()),
        "expected Forbidden without ledger.view, got {err:?}"
    );
    // Reset staff direct grants
    for cap in [
        "finance.attachments.create",
        "finance.ledger.view",
        "finance.payables.view",
    ] {
        grants.set_direct(db, &admin, 3, cap, None).await?;
    }

    // Cross-tenant attempt (tenant 2 manager -> tenant 1 bill & company)
    let err = commit_write_operation(
        db,
        services,
        &other_tenant,
        "finance.attachments.attach",
        &attach_input,
    )
    .await
    .expect_err("cross-tenant attach must fail");
    assert!(
        is_not_found_or_forbidden(err.as_ref()),
        "expected NotFound/Forbidden cross-tenant, got {err:?}"
    );

    // Wrong company (Company 2 does not own Company 1's bill)
    let err = commit_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &json!({
            "company_id": 2,
            "source": DOCUMENT_SOURCE,
            "document_id": bill_id,
            "file_name": "wrong-company.pdf",
            "content": BASE64.encode(receipt_bytes),
            "content_type": "application/pdf"
        }),
    )
    .await
    .expect_err("wrong company must fail");
    assert!(
        is_not_found_or_forbidden(err.as_ref()),
        "expected NotFound/Forbidden for wrong company, got {err:?}"
    );

    // Missing document ID
    let err = commit_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &json!({
            "company_id": COMPANY,
            "source": DOCUMENT_SOURCE,
            "document_id": 999_999,
            "file_name": "missing.pdf",
            "content": BASE64.encode(receipt_bytes)
        }),
    )
    .await
    .expect_err("missing bill must fail");
    assert!(
        matches!(
            err.downcast_ref::<bilibi_agent_api::Error>(),
            Some(bilibi_agent_api::Error::NotFound)
        ),
        "expected NotFound for missing bill, got {err:?}"
    );

    // Unknown source
    let err = commit_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &json!({
            "company_id": COMPANY,
            "source": "finance/payables/nonexistent",
            "document_id": bill_id,
            "file_name": "bad-source.pdf",
            "content": BASE64.encode(receipt_bytes)
        }),
    )
    .await
    .expect_err("unknown source must fail");
    match err.downcast_ref::<bilibi_agent_api::Error>() {
        Some(bilibi_agent_api::Error::InvalidInput(fields)) if fields.contains_key("source") => {}
        other => return Err(format!("expected InvalidInput(source), got {other:?}").into()),
    }

    // Invalid base64 & empty file & oversized file
    let bad_b64 = commit_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &json!({
            "company_id": COMPANY,
            "source": DOCUMENT_SOURCE,
            "document_id": bill_id,
            "file_name": "bad.pdf",
            "content": "!!!not-base64!!!"
        }),
    )
    .await
    .expect_err("invalid base64 must fail");
    match bad_b64.downcast_ref::<bilibi_agent_api::Error>() {
        Some(bilibi_agent_api::Error::InvalidInput(fields)) if fields.contains_key("content") => {}
        other => return Err(format!("expected InvalidInput(content), got {other:?}").into()),
    }

    let empty = commit_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &json!({
            "company_id": COMPANY,
            "source": DOCUMENT_SOURCE,
            "document_id": bill_id,
            "file_name": "empty.pdf",
            "content": ""
        }),
    )
    .await
    .expect_err("empty file must fail");
    match empty.downcast_ref::<bilibi_agent_api::Error>() {
        Some(bilibi_agent_api::Error::InvalidInput(fields)) if fields.contains_key("content") => {}
        other => return Err(format!("expected InvalidInput(content), got {other:?}").into()),
    }

    let oversized = preview_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &json!({
            "company_id": COMPANY,
            "source": DOCUMENT_SOURCE,
            "document_id": bill_id,
            "file_name": "too-big.bin",
            "content": BASE64.encode(vec![b'X'; INLINE_FILE_BYTES + 1])
        }),
    )
    .await;
    assert!(
        oversized.is_err() || oversized.as_ref().is_ok_and(|v| v["valid"] == false),
        "oversized file must be refused: {oversized:?}"
    );
    println!("all attach refusal paths failed closed");

    println!("== 4. Receipt-to-draft-bill capture on finance.payables.bill.create");
    // Temporarily deny finance.attachments.create on manager (user 1)
    grants
        .set_direct(
            db,
            &admin,
            1,
            "finance.attachments.create",
            Some(Direct::Deny),
        )
        .await?;

    // Without attachments -> succeeds (100% backward compatible)
    let no_att_bill = commit_write_operation(
        db,
        services,
        &manager,
        "finance.payables.bill.create",
        &json!({
            "company_id": COMPANY,
            "vendor_id": vendor_id,
            "party_document_number": "INV-MGR-NO-ATT",
            "document_date": "2026-03-11",
            "lines": [{"description": "Paper", "account_id": expense_account, "amount": "45.00"}]
        }),
    )
    .await?;
    assert!(no_att_bill["result"]["record"]["id"].as_i64().is_some());

    // With attachments -> refused (Forbidden), 0 bill created
    let bill_count_before =
        count_rows(db, "SELECT count(*) FROM finance_payables_documents").await?;
    let denied_bill = commit_write_operation(
        db,
        services,
        &manager,
        "finance.payables.bill.create",
        &json!({
            "company_id": COMPANY,
            "vendor_id": vendor_id,
            "party_document_number": "INV-MGR-WITH-ATT",
            "document_date": "2026-03-11",
            "lines": [{"description": "Paper", "account_id": expense_account, "amount": "45.00"}],
            "attachments": [{
                "file_name": "receipt.pdf",
                "content": BASE64.encode(receipt_bytes),
                "content_type": "application/pdf"
            }]
        }),
    )
    .await
    .expect_err("bill.create with attachments must require finance.attachments.create");
    assert!(
        is_forbidden(denied_bill.as_ref()),
        "expected Forbidden when missing attachments.create, got {denied_bill:?}"
    );
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM finance_payables_documents").await?,
        bill_count_before,
        "refused bill.create must leave no bill behind"
    );

    // Restore attachments.create, deny payables.view -> still Forbidden, 0 bill created
    grants
        .set_direct(db, &admin, 1, "finance.attachments.create", None)
        .await?;
    grants
        .set_direct(db, &admin, 1, "finance.payables.view", Some(Direct::Deny))
        .await?;
    let denied_view = commit_write_operation(
        db,
        services,
        &manager,
        "finance.payables.bill.create",
        &json!({
            "company_id": COMPANY,
            "vendor_id": vendor_id,
            "party_document_number": "INV-MGR-NO-VIEW",
            "document_date": "2026-03-11",
            "lines": [{"description": "Paper", "account_id": expense_account, "amount": "45.00"}],
            "attachments": [{
                "file_name": "receipt.pdf",
                "content": BASE64.encode(receipt_bytes),
                "content_type": "application/pdf"
            }]
        }),
    )
    .await
    .expect_err("bill.create with attachments must require finance.payables.view");
    assert!(
        is_forbidden(denied_view.as_ref()),
        "expected Forbidden when missing payables.view, got {denied_view:?}"
    );
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM finance_payables_documents").await?,
        bill_count_before
    );
    grants
        .set_direct(db, &admin, 1, "finance.payables.view", None)
        .await?;

    // Invalid attachment on bill.create -> refused with indexed field error, 0 bill created
    let bad_att_bill = commit_write_operation(
        db,
        services,
        &manager,
        "finance.payables.bill.create",
        &json!({
            "company_id": COMPANY,
            "vendor_id": vendor_id,
            "party_document_number": "INV-BAD-ATT",
            "document_date": "2026-03-12",
            "lines": [{"description": "Bad att", "account_id": expense_account, "amount": "99.00"}],
            "attachments": [{
                "file_name": "broken.pdf",
                "content": "not*valid*base64"
            }]
        }),
    )
    .await
    .expect_err("invalid attachment on bill.create must fail");
    match bad_att_bill.downcast_ref::<bilibi_agent_api::Error>() {
        Some(bilibi_agent_api::Error::InvalidInput(fields))
            if fields.contains_key("attachments.0.content") => {}
        other => {
            return Err(
                format!("expected InvalidInput(attachments.0.content), got {other:?}").into(),
            )
        }
    }
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM finance_payables_documents").await?,
        bill_count_before
    );

    // Atomic rollback proof: commit without prepared capture must roll back bill creation
    {
        let mutations = services.get::<MutationBoundary>("base/database.mutations")?;
        let op = registry
            .operations
            .get("finance.payables.bill.create")
            .expect("bill.create registered");
        let Handler::SafeWrite(handler) = op.definition.handler else {
            return Err("expected SafeWrite".into());
        };
        let rollback_input = json!({
            "company_id": COMPANY,
            "vendor_id": vendor_id,
            "party_document_number": "INV-ROLLBACK-001",
            "document_date": "2026-03-12",
            "lines": [{"description": "Should roll back", "account_id": expense_account, "amount": "88.00"}],
            "attachments": [{
                "file_name": "receipt.pdf",
                "content": BASE64.encode(receipt_bytes),
                "content_type": "application/pdf"
            }]
        });
        let client = db.get_mut().await?;
        let mut tx = mutations
            .begin(client, manager.mutation_context("walkthrough.rollback"))
            .await?;
        let _ = handler.preview(tx.sql(), &manager, &rollback_input).await?;
        match handler
            .commit_prepared(&mut tx, &manager, &rollback_input, None)
            .await
        {
            Err(bilibi_agent_api::Error::InvalidInput(fields))
                if fields.contains_key("attachments") => {}
            Err(err) => {
                return Err(format!("expected InvalidInput(attachments), got {err:?}").into())
            }
            Ok(_) => return Err("missing prepared capture must fail commit_prepared".into()),
        }
        drop(tx);
        let leaked = count_rows(
            db,
            "SELECT count(*) FROM finance_payables_documents WHERE party_document_number='INV-ROLLBACK-001'",
        )
        .await?;
        assert_eq!(
            leaked, 0,
            "rolled-back bill.create must leave no orphan bill"
        );
    }

    // Happy path: receipt PDF + delivery image captured atomically on bill.create
    let pdf_bytes = b"%PDF-1.4\n% Supplier invoice 2026-03-15\n%%EOF\n";
    let png_bytes = b"\x89PNG\r\n\x1a\nfake-png-receipt-image-bytes";
    let pdf_sha = sha256_hex(pdf_bytes);
    let png_sha = sha256_hex(png_bytes);
    let capture_input = json!({
        "company_id": COMPANY,
        "vendor_id": vendor_id,
        "party_document_number": "INV-CAPTURED-001",
        "document_date": "2026-03-15",
        "description": "Captured from supplier receipt",
        "lines": [{"description": "Office equipment", "account_id": expense_account, "amount": "350.00"}],
        "attachments": [
            {
                "file_name": "supplier-invoice.pdf",
                "content": BASE64.encode(pdf_bytes),
                "content_type": "application/pdf"
            },
            {
                "file_name": "delivery-slip.png",
                "content": BASE64.encode(png_bytes),
                "content_type": "image/png"
            }
        ]
    });
    let bills_before = count_rows(db, "SELECT count(*) FROM finance_payables_documents").await?;
    let atts_before = count_rows(db, "SELECT count(*) FROM finance_attachments").await?;
    let capture_plan = preview_write_operation(
        db,
        services,
        &manager,
        "finance.payables.bill.create",
        &capture_input,
    )
    .await?;
    assert_eq!(
        capture_plan["valid"], true,
        "capture plan failed: {capture_plan}"
    );
    assert!(
        capture_plan["operations"][0]["input"]["attachments"][0]
            .get("content")
            .is_none(),
        "bill.create plan must scrub writeOnly attachment content"
    );
    let preview_atts = capture_plan["results"][0]["preview"]["result"]["changes"]["attachments"]
        .as_array()
        .expect("preview attachments");
    assert_eq!(preview_atts.len(), 2);
    assert_eq!(preview_atts[0]["sha256"], pdf_sha);
    assert_eq!(preview_atts[1]["sha256"], png_sha);
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM finance_payables_documents").await?,
        bills_before
    );
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM finance_attachments").await?,
        atts_before
    );

    let capture_commit = commit_write_operation(
        db,
        services,
        &manager,
        "finance.payables.bill.create",
        &capture_input,
    )
    .await?;
    let captured_bill_id = capture_commit["result"]["record"]["id"]
        .as_i64()
        .expect("captured bill id");
    let attached_list = capture_commit["result"]["attachments"]
        .as_array()
        .expect("committed attachments");
    assert_eq!(attached_list.len(), 2);
    for rec in attached_list {
        assert_redacted(rec);
        assert_eq!(rec["document_id"], captured_bill_id);
        assert_eq!(rec["status"], "standing");
    }
    let id1 = attached_list[0]["id"].as_i64().expect("att 1 id");
    let id2 = attached_list[1]["id"].as_i64().expect("att 2 id");
    let listed_captured = {
        let client = db.get().await?;
        registry
            .call_on(
                &**client,
                &manager,
                "finance.attachments.list",
                &json!({"company_id": COMPANY, "source": DOCUMENT_SOURCE, "document_id": captured_bill_id}),
            )
            .await?
    };
    assert_eq!(
        listed_captured["result"]["records"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    let dl1 = attachments
        .read_attachment(db, &manager, COMPANY, id1)
        .await?;
    let dl2 = attachments
        .read_attachment(db, &manager, COMPANY, id2)
        .await?;
    assert_eq!(dl1.bytes, pdf_bytes);
    assert_eq!(dl2.bytes, png_bytes);
    let audit_bill = count_rows(
        db,
        &format!("SELECT count(*) FROM base_audit_mutations WHERE auditable_type='finance.payables.document' AND auditable_id='{captured_bill_id}'"),
    )
    .await?;
    let audit_atts = count_rows(
        db,
        &format!("SELECT count(*) FROM base_audit_mutations WHERE auditable_type='finance.attachments.attachment' AND auditable_id IN ('{id1}','{id2}')"),
    )
    .await?;
    assert!(audit_bill >= 1 && audit_atts >= 2, "missing audit rows");
    println!("receipt-to-draft-bill capture, rollback, list, download and audit checks passed");

    println!("== 5. Expiring staging, idempotent request_key, retain_in promotion, deduplication and sweep");
    // 5a. Committed attachments were promoted via retain_in (retain_until set, expires_at cleared, staging row removed)
    let promoted_count = count_rows(
        db,
        &format!(
            "SELECT count(*) FROM base_artifacts ba \
             JOIN finance_attachments fa ON fa.artifact_id::text = ba.public_id \
             WHERE fa.id IN ({att_id},{id1},{id2}) \
               AND ba.retain_until IS NOT NULL AND ba.expires_at IS NULL"
        ),
    )
    .await?;
    assert_eq!(
        promoted_count, 3,
        "all 3 committed attachments must be promoted to retained with expires_at cleared"
    );
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM finance_attachments_staged").await?,
        0,
        "committed staging rows must be consumed"
    );

    // 5b. Duplicate (source, document_id, sha256) refused on finance.attachments.attach
    let arts_before_dup = count_rows(db, "SELECT count(*) FROM base_artifacts").await?;
    let dup_attach = commit_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &attach_input,
    )
    .await
    .expect_err("duplicate standing attachment on same record must be refused");
    match dup_attach.downcast_ref::<bilibi_agent_api::Error>() {
        Some(bilibi_agent_api::Error::InvalidInput(fields)) if fields.contains_key("content") => {}
        other => {
            return Err(
                format!("expected InvalidInput(content) on duplicate, got {other:?}").into(),
            )
        }
    }
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM base_artifacts").await?,
        arts_before_dup,
        "duplicate attach refusal must stage zero new artifacts"
    );

    // Duplicate file within one bill.create attachments array is also refused
    let dup_in_bill = commit_write_operation(
        db,
        services,
        &manager,
        "finance.payables.bill.create",
        &json!({
            "company_id": COMPANY,
            "vendor_id": vendor_id,
            "party_document_number": "INV-DUP-FILES",
            "document_date": "2026-03-16",
            "lines": [{"description": "Dup files", "account_id": expense_account, "amount": "50.00"}],
            "attachments": [
                {"file_name": "a.pdf", "content": BASE64.encode(pdf_bytes), "content_type": "application/pdf"},
                {"file_name": "b.pdf", "content": BASE64.encode(pdf_bytes), "content_type": "application/pdf"}
            ]
        }),
    )
    .await
    .expect_err("duplicate files inside bill.create must be refused");
    match dup_in_bill.downcast_ref::<bilibi_agent_api::Error>() {
        Some(bilibi_agent_api::Error::InvalidInput(fields))
            if fields.contains_key("attachments.1.content") => {}
        other => {
            return Err(
                format!("expected InvalidInput(attachments.1.content), got {other:?}").into(),
            )
        }
    }

    // Removing a standing attachment on a draft allows re-attaching the same file later
    let _removed = commit_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.remove",
        &json!({
            "company_id": COMPANY,
            "attachment_id": id1,
            "reason": "Re-uploading after removal"
        }),
    )
    .await?;
    let reattached = commit_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &json!({
            "company_id": COMPANY,
            "source": DOCUMENT_SOURCE,
            "document_id": captured_bill_id,
            "file_name": "supplier-invoice-reattached.pdf",
            "content": BASE64.encode(pdf_bytes),
            "content_type": "application/pdf"
        }),
    )
    .await?;
    assert_eq!(
        reattached["result"]["record"]["file_name"],
        "supplier-invoice-reattached.pdf"
    );

    // 5c. Expiring staging, request_key idempotent reuse, conflict, and rollback leaving zero retained artifacts
    struct ProofAuthority(bilibi_tenancy::Scope);
    impl bilibi_agent_api::plans::PlanAuthority for ProofAuthority {
        fn verify<'a>(
            &'a self,
            _tx: &'a tokio_postgres::Transaction<'_>,
        ) -> bilibi_tenancy::ProofFuture<'a, bilibi_agent_api::plans::PlanIdentity> {
            let scope = self.0.clone();
            Box::pin(async move {
                Ok(bilibi_agent_api::plans::PlanIdentity {
                    scope,
                    credential_binding: "walkthrough-proof".into(),
                })
            })
        }
    }
    let authority = ProofAuthority(manager.clone());
    let attach_handler = match registry
        .operations
        .get("finance.attachments.attach")
        .expect("attach registered")
        .definition
        .handler
    {
        Handler::SafeWrite(handler) => handler,
        _ => return Err("expected SafeWrite for attach".into()),
    };
    let retry_bytes = b"%PDF-1.4\n% Retry idempotent receipt\n%%EOF\n";
    let retry_input = json!({
        "company_id": COMPANY,
        "source": DOCUMENT_SOURCE,
        "document_id": captured_bill_id,
        "file_name": "retry-receipt.pdf",
        "content": BASE64.encode(retry_bytes),
        "content_type": "application/pdf",
        "request_key": "req-attach-retry-1"
    });
    let arts_before_stage = count_rows(db, "SELECT count(*) FROM base_artifacts").await?;
    let retained_before_stage = count_rows(
        db,
        "SELECT count(*) FROM base_artifacts WHERE retain_until IS NOT NULL",
    )
    .await?;
    let staged_1 = attach_handler
        .prepare(db, &manager, &retry_input, &authority)
        .await?
        .expect("staged capture returned");
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM base_artifacts").await?,
        arts_before_stage + 1
    );
    assert_eq!(
        count_rows(
            db,
            "SELECT count(*) FROM base_artifacts WHERE retain_until IS NOT NULL",
        )
        .await?,
        retained_before_stage,
        "staged upload in prepare must NOT be retained yet"
    );
    assert_eq!(
        count_rows(
            db,
            "SELECT count(*) FROM base_artifacts WHERE retain_until IS NULL AND expires_at IS NOT NULL",
        )
        .await?,
        1,
        "staged upload in prepare must be an expiring non-retained artifact"
    );
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM finance_attachments_staged").await?,
        1
    );

    // Retrying prepare with same request_key reuses the staged artifact (zero duplicates!)
    let staged_2 = attach_handler
        .prepare(db, &manager, &retry_input, &authority)
        .await?
        .expect("reused staged capture");
    assert_eq!(
        staged_1, staged_2,
        "retry with same request_key must reuse identical staged capture"
    );
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM base_artifacts").await?,
        arts_before_stage + 1,
        "retry must not create a second artifact row"
    );
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM finance_attachments_staged").await?,
        1
    );

    // Reusing same request_key with DIFFERENT bytes is refused on request_key
    let conflict_input = json!({
        "company_id": COMPANY,
        "source": DOCUMENT_SOURCE,
        "document_id": captured_bill_id,
        "file_name": "retry-receipt.pdf",
        "content": BASE64.encode(b"%PDF-1.4\n% DIFFERENT BYTES\n%%EOF\n"),
        "content_type": "application/pdf",
        "request_key": "req-attach-retry-1"
    });
    let conflict_plan = preview_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &conflict_input,
    )
    .await?;
    assert_eq!(
        conflict_plan["valid"], false,
        "request_key conflict must fail preview: {conflict_plan}"
    );
    let conflict_err = commit_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &conflict_input,
    )
    .await
    .expect_err("request_key conflict must fail commit");
    match conflict_err.downcast_ref::<bilibi_agent_api::Error>() {
        Some(bilibi_agent_api::Error::InvalidInput(fields))
            if fields.contains_key("request_key") => {}
        other => return Err(format!("expected InvalidInput(request_key), got {other:?}").into()),
    }

    // Committing retry_input reuses the staged artifact, promotes it via retain_in, and clears staging
    let retry_committed = commit_write_operation(
        db,
        services,
        &manager,
        "finance.attachments.attach",
        &retry_input,
    )
    .await?;
    let retry_att_id = retry_committed["result"]["record"]["id"]
        .as_i64()
        .expect("retry attachment id");
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM base_artifacts").await?,
        arts_before_stage + 1,
        "commit after staged retry must promote the reused artifact without creating another"
    );
    assert_eq!(
        count_rows(
            db,
            &format!(
                "SELECT count(*) FROM base_artifacts ba \
                 JOIN finance_attachments fa ON fa.artifact_id::text = ba.public_id \
                 WHERE fa.id = {retry_att_id} AND ba.retain_until IS NOT NULL AND ba.expires_at IS NULL"
            ),
        )
        .await?,
        1
    );
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM finance_attachments_staged").await?,
        0
    );

    // 5d. Failed bill.create after prepare (concurrent duplicate bill number) leaves ZERO retained artifacts,
    //     only an expiring staged artifact that sweep_staged_expired cleans up cleanly.
    let bill_handler = match registry
        .operations
        .get("finance.payables.bill.create")
        .expect("bill.create registered")
        .definition
        .handler
    {
        Handler::SafeWrite(handler) => handler,
        _ => return Err("expected SafeWrite for bill.create".into()),
    };
    let race_bytes = b"%PDF-1.4\n% Receipt for raced duplicate bill\n%%EOF\n";
    let race_input = json!({
        "company_id": COMPANY,
        "vendor_id": vendor_id,
        "party_document_number": "INV-RACE-DUP-001",
        "document_date": "2026-03-17",
        "request_key": "req-bill-race-1",
        "lines": [{"description": "Raced line", "account_id": expense_account, "amount": "75.00"}],
        "attachments": [{
            "file_name": "raced-receipt.pdf",
            "content": BASE64.encode(race_bytes),
            "content_type": "application/pdf"
        }]
    });
    let retained_before_race = count_rows(
        db,
        "SELECT count(*) FROM base_artifacts WHERE retain_until IS NOT NULL",
    )
    .await?;
    let staged_race = bill_handler
        .prepare(db, &manager, &race_input, &authority)
        .await?
        .expect("staged bill attachment");
    // Another caller wins the invoice number before commit_prepared runs
    let _winner = commit_write_operation(
        db,
        services,
        &manager,
        "finance.payables.bill.create",
        &json!({
            "company_id": COMPANY,
            "vendor_id": vendor_id,
            "party_document_number": "INV-RACE-DUP-001",
            "document_date": "2026-03-17",
            "lines": [{"description": "Winner line", "account_id": expense_account, "amount": "75.00"}]
        }),
    )
    .await?;
    {
        let mutations = services.get::<MutationBoundary>("base/database.mutations")?;
        let client = db.get_mut().await?;
        let mut tx = mutations
            .begin(client, manager.mutation_context("walkthrough.race_dup"))
            .await?;
        match bill_handler
            .commit_prepared(&mut tx, &manager, &race_input, Some(&staged_race))
            .await
        {
            Err(bilibi_agent_api::Error::InvalidInput(fields))
                if fields.contains_key("party_document_number") => {}
            Err(err) => {
                return Err(
                    format!("expected InvalidInput(party_document_number), got {err:?}").into(),
                )
            }
            Ok(_) => return Err("raced duplicate bill commit must fail".into()),
        }
        drop(tx);
    }
    assert_eq!(
        count_rows(
            db,
            "SELECT count(*) FROM base_artifacts WHERE retain_until IS NOT NULL",
        )
        .await?,
        retained_before_race,
        "failed commit after prepare must leave ZERO new retained artifacts"
    );
    assert_eq!(
        count_rows(
            db,
            "SELECT count(*) FROM base_artifacts WHERE retain_until IS NULL AND expires_at IS NOT NULL",
        )
        .await?,
        1,
        "abandoned staged artifact remains expiring and non-retained"
    );
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM finance_attachments_staged").await?,
        1
    );

    // Force-expire the abandoned staged artifact and run sweep_staged_expired
    {
        let client = db.get().await?;
        client
            .batch_execute(
                "UPDATE base_artifacts \
                 SET expires_at = created_at + interval '1 microsecond' \
                 WHERE retain_until IS NULL AND expires_at IS NOT NULL; \
                 UPDATE finance_attachments_staged \
                 SET expires_at = clock_timestamp() - interval '1 minute';",
            )
            .await?;
    }
    let purged = attachments.sweep_staged_expired(db).await?;
    assert_eq!(
        purged, 1,
        "scheduled sweep must purge the expired staged artifact"
    );
    assert_eq!(
        count_rows(db, "SELECT count(*) FROM finance_attachments_staged").await?,
        0,
        "ArtifactOwner::expire must delete the expired staging row"
    );
    assert_eq!(
        count_rows(
            db,
            "SELECT count(*) FROM base_artifacts WHERE retain_until IS NULL AND purged_at IS NULL",
        )
        .await?,
        0,
        "expired staged artifact must be purged in base_artifacts"
    );
    println!("staging, request_key idempotency, retain_in promotion, deduplication and sweep checks passed");

    // Clean up temporary storage directory if we created it under /tmp
    if storage_root.starts_with("/tmp/bilibi-ai-attach-334-") {
        let _ = std::fs::remove_dir_all(&storage_root);
    }
    println!("ALL attachments-ai-attach PROOFS PASSED");
    Ok(())
}
