//! Disposable running proof for Payables multi-supplier payment batches,
//! pluggable payment file format export/import via Base Artifacts, reviewed
//! agent contracts, reversal/cancellation/archive guards and evidence export.
//! Pass `--serve` to keep the composed app listening for browser inspection.
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use bilibi_agent_api::plans::{PlannedOperation, Plans};
use bilibi_authz::grants::Grants;
use bilibi_database::Error;
use bilibi_finance_ledger::{AccountType, Ledger, Money, NewAccount};
use bilibi_finance_payables::{
    AllocationInput, BatchConfirmationInput, BatchConfirmationOutcome, NewPayment, NewPaymentBatch,
    Payables, PayablesError, PaymentBankAccountInput, Settings, SettingsInput, VendorInput,
    GENERIC_CSV_FORMAT,
};
use bilibi_finance_reports::Reports;
use bilibi_finance_walkthrough_fixture::{
    already_paid::AlreadyPaidContext,
    attachments::configure_storage,
    bank_rejection::{verify_bank_rejection, RejectionContext},
    install,
    payment_batches::{
        post_supplier_bill, raw_refusal, sha256_hex, submit_and_approve_payment,
        verify_extension_archive_evidence_and_pages, Browser, Outcome, PipeSummaryFormat,
        TailContext, PIPE_FORMAT_TAG_SETTING,
    },
    payment_selection::{verify_select_all_matching, SelectionContext},
    sign_in, COMPANY, PASSWORD,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use bilibi_ui::download::{DownloadRequest, DownloadService};
use jiff::civil::date;
use serde_json::json;
use std::{collections::HashMap, os::unix::fs::PermissionsExt, sync::Arc};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reconciliation_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_einvoice_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payroll_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reports_roles!();

inventory::submit! {
    Contribution::new(
        bilibi_settings::DEFINITIONS,
        PIPE_FORMAT_TAG_SETTING,
        Provenance {
            module: "finance/payables",
            source: file!(),
            line: line!(),
        },
        &bilibi_settings::Setting::Definition(bilibi_settings::Definition {
            value_type: bilibi_settings::ValueType::String,
            scopes: &[bilibi_settings::ScopeKind::Company],
            default: || json!("STD"),
            nullable: false,
            encrypted: false,
            minimum: None,
            maximum: None,
            validator: None,
            editor: None,
        }),
    )
}

macro_rules! read_role {
    ($module:literal, $cap:expr) => {
        inventory::submit! {
            Contribution::new(
                bilibi_authz::VOCABULARY,
                concat!("walkthrough.fixture.payment-batches.", $module),
                Provenance { module: $module, source: file!(), line: line!() },
                &bilibi_authz::VocabularyContribution {
                    domains: &[],
                    verbs: &[],
                    capabilities: &[],
                    system_principals: &[],
                    roles: &[bilibi_authz::RoleDefinition {
                        code: "manager",
                        name: "manager",
                        description: "Walkthrough auditor",
                        grant_all: false,
                        capabilities: &[$cap],
                    }],
                },
            )
        }
    };
}
read_role!("finance/sst", bilibi_finance_sst::VIEW);
read_role!("finance/fixed_assets", bilibi_finance_fixed_assets::VIEW);

#[tokio::main]
async fn main() -> Outcome<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();

    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4329".into());
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    let services = &app.services;
    let installed = install(db, services).await?;

    db.get()
        .await?
        .batch_execute(
            "INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES(4,1,'person_4','Alex Reviewer','human','admin@example.test'),(5,1,'person_5','Lee Viewer','human','viewer@example.test') ON CONFLICT DO NOTHING;
             INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title,work_email) VALUES(3,1,4,1,'Reviewer','admin@example.test'),(4,1,5,1,'Reader','viewer@example.test') ON CONFLICT DO NOTHING;
             UPDATE users SET person_id=4 WHERE tenant_id=1 AND id=4 AND person_id IS NULL; INSERT INTO user_desks(tenant_id,person_id,company_id) SELECT tenant_id,person_id,1 FROM users WHERE tenant_id=1 AND id=4 AND person_id IS NOT NULL ON CONFLICT DO NOTHING;
             UPDATE users SET person_id=5 WHERE tenant_id=1 AND id=2 AND person_id IS NULL; INSERT INTO user_desks(tenant_id,person_id,company_id) SELECT tenant_id,person_id,1 FROM users WHERE tenant_id=1 AND id=2 AND person_id IS NOT NULL ON CONFLICT DO NOTHING;
             SELECT setval(pg_get_serial_sequence('persons','id'),(SELECT max(id) FROM persons));
             SELECT setval(pg_get_serial_sequence('person_affiliations','id'),(SELECT max(id) FROM person_affiliations));",
        )
        .await?;

    let manager = sign_in(db, services, 1, 1).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let staff = sign_in(db, services, 1, 3).await?;
    let foreign = sign_in(db, services, 2, 5).await?;

    let grants = services.get::<Grants>("base/authz.grants")?;
    grants
        .set_direct(
            db,
            &admin,
            2,
            "finance.payables.view",
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;

    let storage_dir = std::env::var("PAYMENT_BATCH_STORAGE").unwrap_or_else(|_| {
        std::env::temp_dir()
            .join(format!(
                "bilibi-finance-payment-batches-{}",
                std::process::id()
            ))
            .display()
            .to_string()
    });
    std::fs::create_dir_all(&storage_dir)?;
    std::fs::set_permissions(&storage_dir, std::fs::Permissions::from_mode(0o700))?;
    configure_storage(db, services, &admin, &storage_dir).await?;

    let payables = services.get::<Payables>(bilibi_finance_payables::SERVICE)?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let reports = services.get::<Reports>(bilibi_finance_reports::SERVICE)?;
    let units = installed.book.minor_units;
    let money = |s: &str| Money::parse(s, units).expect("valid money");
    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .map(|a| a.id)
            .ok_or(Error::NotFound)
    };
    let cash = account("1000")?;
    let payable = account("2000")?;
    let expense = account("5000")?;
    let alt_bank = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1020", "Operating bank", AccountType::Asset),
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
                    payable_account_id: payable,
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

    // 1. Pluggable format registry proof.
    let initial_formats = payables
        .list_payment_file_formats(db, &manager, COMPANY)
        .await?;
    assert_eq!(initial_formats.len(), 1);
    assert_eq!(initial_formats[0].format_key, GENERIC_CSV_FORMAT);
    payables.register_payment_file_format(Arc::new(PipeSummaryFormat))?;
    assert!(payables
        .register_payment_file_format(Arc::new(PipeSummaryFormat))
        .is_err());
    let formats = payables
        .list_payment_file_formats(db, &manager, COMPANY)
        .await?;
    assert_eq!(formats.len(), 2);
    assert_eq!(formats[0].format_key, GENERIC_CSV_FORMAT);
    assert_eq!(formats[1].format_key, "pipe_summary_v1");
    println!("PASS: built-in generic_csv and dynamic extension format adapter registered");

    // 2. Paying company statutory details, extension setting, bank accounts,
    // suppliers (company + person), posted bills and approved payment requests.
    db.get()
        .await?
        .execute(
            "UPDATE companies SET registration_number='202601000123', tax_id='C1122334400' WHERE tenant_id=1 AND id=$1",
            &[&COMPANY],
        )
        .await?;
    {
        let boundary =
            services.get::<bilibi_database::MutationBoundary>("base/database.mutations")?;
        let base_settings = services.get::<bilibi_settings::Settings>("base/settings.store")?;
        let raw = db.get_mut().await?;
        let mut tx = boundary
            .begin(
                raw,
                admin.mutation_context("walkthrough.payment_format_tag"),
            )
            .await?;
        base_settings
            .put(
                &mut tx,
                &admin,
                bilibi_settings::Target::Company(bilibi_party_ids::OrganisationId::new(COMPANY)?),
                PIPE_FORMAT_TAG_SETTING,
                json!("KL-GIRO"),
            )
            .await?;
        tx.commit().await?;
    }
    payables
        .put_payment_bank_account(
            db,
            &admin,
            COMPANY,
            &PaymentBankAccountInput {
                ledger_account_id: alt_bank,
                bank_account_number: Some("9900112233".into()),
                bank_code: Some("MBBEMYKL".into()),
                payer_id: Some("PAYER-MY-01".into()),
            },
        )
        .await?;

    let vendor_a = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "batch-sup-a",
        "North Paper Supplies",
    )
    .await?;
    let vendor_a_record = payables.get_vendor(db, &manager, COMPANY, vendor_a).await?;
    db.get()
        .await?
        .execute(
            "UPDATE companies SET registration_number='201801009988', tax_id='C9988776600' WHERE tenant_id=1 AND id=$1",
            &[&vendor_a_record.party.id],
        )
        .await?;
    payables
        .update_vendor(
            db,
            &manager,
            COMPANY,
            vendor_a,
            &VendorInput {
                record_kind: Some(vendor_a_record.party.kind.clone()),
                record_id: Some(vendor_a_record.party.id),
                new_company: None,
                new_person: None,
                payment_terms_days: vendor_a_record.payment_terms_days,
                payable_account_id: vendor_a_record.payable_account_id,
                expense_account_id: vendor_a_record.expense_account_id,
                tax_code_id: vendor_a_record.tax_code_id,
                bank_account_number: Some("8001234567".into()),
                bank_code: Some("CIMBMYKL".into()),
                payee_id: Some("SUP-A-01".into()),
                national_id: None,
                active: vendor_a_record.active,
            },
        )
        .await?;
    let vendor_b = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "batch-sup-b",
        "East Industrial Parts",
    )
    .await?;
    let vendor_person = payables
        .create_vendor(
            db,
            &manager,
            COMPANY,
            &VendorInput {
                record_kind: None,
                record_id: None,
                new_company: None,
                new_person: Some(json!({
                    "name": "Aina Bakar",
                    "kind": "human",
                    "email": "aina@example.test",
                    "phone": ""
                })),
                payment_terms_days: 14,
                payable_account_id: None,
                expense_account_id: None,
                tax_code_id: None,
                bank_account_number: Some("1122334455".into()),
                bank_code: Some("PBBEMYKL".into()),
                payee_id: Some("IND-01".into()),
                national_id: Some("900102-14-5678".into()),
                active: true,
            },
        )
        .await?;

    let bill_a = post_supplier_bill(
        db,
        &payables,
        &manager,
        &admin,
        vendor_a,
        expense,
        units,
        "INV-A-101",
        "1,250.00",
    )
    .await?;
    let bill_b = post_supplier_bill(
        db,
        &payables,
        &manager,
        &admin,
        vendor_b,
        expense,
        units,
        "INV-B-202",
        "480.50",
    )
    .await?;
    let bill_c = post_supplier_bill(
        db,
        &payables,
        &manager,
        &admin,
        vendor_a,
        expense,
        units,
        "INV-A-103",
        "310.00",
    )
    .await?;
    let bill_d = post_supplier_bill(
        db,
        &payables,
        &manager,
        &admin,
        vendor_b,
        expense,
        units,
        "INV-B-204",
        "95.00",
    )
    .await?;

    let (req_a, pay_a) = submit_and_approve_payment(
        db,
        &payables,
        &manager,
        &admin,
        vendor_a,
        bill_a.id,
        cash,
        units,
        "1,250.00",
        "=PAY-A-101",
    )
    .await?;
    let (req_b, pay_b) = submit_and_approve_payment(
        db,
        &payables,
        &manager,
        &admin,
        vendor_b,
        bill_b.id,
        cash,
        units,
        "480.50",
        "PAY-B-202",
    )
    .await?;
    let (_req_c, pay_c) = submit_and_approve_payment(
        db,
        &payables,
        &manager,
        &admin,
        vendor_a,
        bill_c.id,
        alt_bank,
        units,
        "310.00",
        "PAY-C-103",
    )
    .await?;
    let bill_person = post_supplier_bill(
        db,
        &payables,
        &manager,
        &admin,
        vendor_person.id,
        expense,
        units,
        "INV-P-301",
        "180.00",
    )
    .await?;
    let (_req_person, pay_person) = submit_and_approve_payment(
        db,
        &payables,
        &manager,
        &admin,
        vendor_person.id,
        bill_person.id,
        alt_bank,
        units,
        "180.00",
        "PAY-D-PERSON",
    )
    .await?;
    let unapproved_req = payables
        .submit_payment(
            db,
            &manager,
            COMPANY,
            &NewPayment {
                payment_date: date(2026, 11, 10),
                vendor_id: Some(vendor_b),
                supplier_key: None,
                paid_from_account_id: cash,
                exchange_rate: None,
                reference: Some("PAY-UNAPPROVED".into()),
                description: None,
                allocations: vec![AllocationInput {
                    document_id: bill_d.id,
                    amount: money("95.00"),
                }],
                already_paid: false,
            },
        )
        .await?;

    // 3. Authorization & validation refusals on batch creation.
    let valid_new = NewPaymentBatch {
        payment_date: date(2026, 11, 12),
        paid_from_account_id: cash,
        format_key: GENERIC_CSV_FORMAT.into(),
        payment_ids: vec![pay_a.id, pay_b.id],
        reference: Some("RUN-NOV-01".into()),
        description: Some("Mid-November supplier payment run".into()),
    };
    assert!(matches!(
        payables
            .create_payment_batch(db, &staff, COMPANY, &valid_new)
            .await,
        Err(PayablesError::Unauthorized)
    ));
    assert!(matches!(
        payables
            .create_payment_batch(db, &foreign, COMPANY, &valid_new)
            .await,
        Err(PayablesError::CompanyNotFound | PayablesError::Unauthorized)
    ));
    let mut wrong_acct = valid_new.clone();
    wrong_acct.payment_ids = vec![pay_a.id, pay_c.id];
    assert!(matches!(
        payables
            .create_payment_batch(db, &admin, COMPANY, &wrong_acct)
            .await,
        Err(PayablesError::Invalid(_))
    ));

    // 4. Create Batch #1, verify double-batch refusal and active-batch reversal guard.
    let batch1 = payables
        .create_payment_batch(db, &admin, COMPANY, &valid_new)
        .await?;
    assert_eq!(batch1.batch_number, 1);
    assert_eq!(batch1.status, "draft");
    assert_eq!(batch1.item_count, 2);
    assert_eq!(batch1.total_amount, money("1,730.50"));

    let dup = NewPaymentBatch {
        payment_ids: vec![pay_a.id],
        ..valid_new.clone()
    };
    assert!(matches!(
        payables
            .create_payment_batch(db, &admin, COMPANY, &dup)
            .await,
        Err(PayablesError::Invalid(_) | PayablesError::PaymentInBatch)
    ));
    {
        let c = db.get().await?;
        let item0 = &batch1.items[0];
        raw_refusal(
            c,
            "double-batch partial unique index",
            &format!(
                "BEGIN; SELECT id FROM companies WHERE tenant_id=1 AND id={COMPANY} FOR UPDATE; INSERT INTO finance_payables_payment_batches(id,tenant_id,company_id,payment_date,paid_from_account_id,currency_code,format_key,status,item_count,total_amount,functional_total_amount,created_by_user_id) VALUES(999,1,{COMPANY},'2026-11-12',{cash},'MYR','generic_csv','draft',1,1250.00,1250.00,4); INSERT INTO finance_payables_payment_batch_items(tenant_id,company_id,batch_id,line_number,request_id,payment_id,party_key,party_code,party_name,amount,currency_code,exchange_rate,functional_amount,status) VALUES(1,{COMPANY},999,1,{},{},'{}','{}','{}',1250.00,'MYR',1,1250.00,'pending'); COMMIT;",
                req_a.id, pay_a.id, item0.party_key, item0.party_code, item0.party_name
            ),
            "duplicate key",
        )
        .await?;
    }

    assert!(matches!(
        payables
            .reverse_payment(db, &admin, COMPANY, pay_a.id, date(2026, 11, 15), None)
            .await,
        Err(PayablesError::PaymentInBatch)
    ));
    {
        let c = db.get().await?;
        raw_refusal(
            c,
            "batched payment reversal trigger",
            &format!(
                "BEGIN; SELECT id FROM companies WHERE tenant_id=1 AND id={COMPANY} FOR UPDATE; INSERT INTO finance_payables_payments(tenant_id,company_id,payment_date,party_key,party_name,paid_from_account_id,amount,currency_code,exchange_rate,functional_amount,reverses_payment_id,entry_id,entry_number,posted_by_user_id) VALUES(1,{COMPANY},'2026-11-15','{}','North Paper',{cash},1250.00,'MYR',1,1250.00,{},{},{},4); COMMIT;",
                pay_a.party_key, pay_a.id, pay_a.entry_id, pay_a.entry_number
            ),
            "active or bank-accepted payment batch",
        )
        .await?;
    }
    println!(
        "PASS: double-batching and active-batch payment reversal refused by facade and PostgreSQL"
    );

    // 5. Export Batch #1, download via Base Artifacts, then cancel and prove release.
    let exported1 = payables
        .export_payment_batch(db, &admin, COMPANY, batch1.id)
        .await?;
    assert_eq!(exported1.status, "exported");
    assert!(exported1.export_artifact_id.is_some());
    let export_file = payables
        .read_payment_batch_export(db, &viewer, COMPANY, batch1.id)
        .await?;
    assert_eq!(
        Some(sha256_hex(&export_file.bytes)),
        exported1.export_sha256
    );
    let csv_text = String::from_utf8(export_file.bytes.clone())?;
    assert!(csv_text.contains("\"'=PAY-A-101\""));

    let downloads = services.get::<DownloadService<Scope, Error>>("finance/payables.files")?;
    let dl_body = downloads
        .0
        .serve(DownloadRequest {
            db,
            operation: "batch_export",
            scope: &viewer,
            path: &HashMap::from([("id".into(), batch1.id.to_string())]),
            query: &HashMap::new(),
        })
        .await?;
    assert_eq!(dl_body.bytes, export_file.bytes);

    let cancelled1 = payables
        .cancel_payment_batch(
            db,
            &admin,
            COMPANY,
            batch1.id,
            "Superseded before transmission to bank",
        )
        .await?;
    assert_eq!(cancelled1.status, "cancelled");
    assert!(cancelled1.items.iter().all(|i| i.status == "cancelled"));
    assert!(matches!(
        payables
            .export_payment_batch(db, &admin, COMPANY, batch1.id)
            .await,
        Err(PayablesError::PaymentBatchNotDraft | PayablesError::PaymentBatchCancelled)
    ));
    assert!(matches!(
        payables
            .cancel_payment_batch(db, &admin, COMPANY, batch1.id, "Again")
            .await,
        Err(PayablesError::PaymentBatchCancelled)
    ));
    let candidates_after_cancel = payables
        .list_payment_batch_candidates(db, &manager, COMPANY, Some(cash))
        .await?;
    assert_eq!(candidates_after_cancel.len(), 2);
    println!("PASS: exported artifact verified via Base Artifacts; cancelling exported batch releases items");

    // 6. Reviewed Agent Plans (`finance.payables.payment_batch.*`): create -> export -> confirm.
    let login = app.user.login(db, "admin@example.test", PASSWORD).await?;
    let live = app.security.guard(db, &login.token).await?;
    let browser = Browser {
        app: &app,
        token: &login.token,
    };
    let plans = services.get::<Plans>("base/agent_api.plans")?;

    let bad_plan = vec![PlannedOperation {
        key: "finance.payables.payment_batch.create".into(),
        input: json!({
            "company_id": COMPANY,
            "payment_date": "2026-11-14",
            "paid_from_account_id": cash,
            "format_key": GENERIC_CSV_FORMAT,
            "request_ids": [req_a.id, unapproved_req.id],
        }),
    }];
    assert_eq!(
        plans.preview(db, &browser, &bad_plan).await?["valid"],
        false
    );

    let create_ops = vec![PlannedOperation {
        key: "finance.payables.payment_batch.create".into(),
        input: json!({
            "company_id": COMPANY,
            "payment_date": "2026-11-14",
            "paid_from_account_id": cash,
            "format_key": GENERIC_CSV_FORMAT,
            "request_ids": [req_a.id, req_b.id],
            "reference": "RUN-NOV-02",
        }),
    }];
    assert_eq!(
        plans.preview(db, &browser, &create_ops).await?["valid"],
        true
    );
    let committed = plans.commit(db, &live, &browser, &create_ops).await?;
    let batch2_id = committed["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .ok_or("missing committed batch id")?;

    let export_ops = vec![PlannedOperation {
        key: "finance.payables.payment_batch.export".into(),
        input: json!({"company_id": COMPANY, "batch_id": batch2_id}),
    }];
    assert_eq!(
        plans.preview(db, &browser, &export_ops).await?["valid"],
        true
    );
    plans.commit(db, &live, &browser, &export_ops).await?;

    let bank_put_ops = vec![PlannedOperation {
        key: "finance.payables.bank_account.put".into(),
        input: json!({
            "company_id": COMPANY,
            "ledger_account_id": cash,
            "bank_account_number": "7700112233",
            "bank_code": "HBMBMYKL",
            "payer_id": "PAYER-CASH-01",
        }),
    }];
    assert_eq!(
        plans.preview(db, &browser, &bank_put_ops).await?["valid"],
        true
    );
    plans.commit(db, &live, &browser, &bank_put_ops).await?;
    assert_eq!(
        payables
            .list_payment_bank_accounts(db, &viewer, COMPANY)
            .await?
            .len(),
        2
    );

    let partial_csv =
        "payment_reference,status,bank_reference\r\n=PAY-A-101,accepted,BNK-SETTLED-01\r\n";
    let partial_preview = payables
        .preview_payment_batch_confirmation(
            db,
            &admin,
            COMPANY,
            batch2_id,
            &BatchConfirmationInput {
                file_name: "partial-by-ref.csv".into(),
                content_type: Some("text/csv".into()),
                bytes: partial_csv.as_bytes().to_vec(),
            },
        )
        .await?;
    assert_eq!(partial_preview.accepted_count, 1);
    assert_eq!(partial_preview.rejected_count, 0);
    assert_eq!(partial_preview.pending_count, 1);
    assert_eq!(partial_preview.pending_amount, money("480.50"));
    assert_eq!(partial_preview.items.len(), 1);
    assert_eq!(
        partial_preview.items[0].outcome,
        BatchConfirmationOutcome::Accepted
    );

    let partial_ops = vec![PlannedOperation {
        key: "finance.payables.payment_batch.confirm".into(),
        input: json!({
            "company_id": COMPANY,
            "batch_id": batch2_id,
            "file_name": "partial-by-ref.csv",
            "content_type": "text/csv",
            "content_base64": BASE64.encode(partial_csv.as_bytes()),
        }),
    }];
    assert_eq!(
        plans.preview(db, &browser, &partial_ops).await?["valid"],
        true
    );
    plans.commit(db, &live, &browser, &partial_ops).await?;

    let partial2 = payables
        .get_payment_batch(db, &viewer, COMPANY, batch2_id)
        .await?;
    assert_eq!(partial2.status, "exported");
    assert_eq!(partial2.accepted_count, Some(1));
    assert_eq!(partial2.rejected_count, Some(0));
    assert_eq!(partial2.confirmations.len(), 1);
    assert_eq!(partial2.items[0].status, "accepted");
    assert_eq!(partial2.items[1].status, "exported");
    assert!(matches!(
        payables
            .cancel_payment_batch(db, &admin, COMPANY, batch2_id, "Partially confirmed")
            .await,
        Err(PayablesError::PaymentBatchPartiallyConfirmed)
    ));

    let return_csv = format!(
        "line_number,payment_number,amount,status,bank_reference,detail\r\n2,{},480.50,rejected,BNK-REJ-02,Beneficiary account closed\r\n",
        pay_b.payment_number
    );
    let confirm_ops = vec![PlannedOperation {
        key: "finance.payables.payment_batch.confirm".into(),
        input: json!({
            "company_id": COMPANY,
            "batch_id": batch2_id,
            "file_name": "bank-return-batch-2.csv",
            "content_type": "text/csv",
            "content_base64": BASE64.encode(return_csv.as_bytes()),
        }),
    }];
    assert_eq!(
        plans.preview(db, &browser, &confirm_ops).await?["valid"],
        true
    );
    plans.commit(db, &live, &browser, &confirm_ops).await?;

    let confirmed2 = payables
        .get_payment_batch(db, &viewer, COMPANY, batch2_id)
        .await?;
    assert_eq!(confirmed2.status, "confirmed");
    assert_eq!(confirmed2.accepted_count, Some(1));
    assert_eq!(confirmed2.rejected_count, Some(1));
    assert_eq!(confirmed2.confirmations.len(), 2);
    assert_eq!(confirmed2.items[0].status, "accepted");
    assert_eq!(confirmed2.items[1].status, "rejected");
    let conf_file = payables
        .read_payment_batch_confirmation(db, &viewer, COMPANY, batch2_id)
        .await?;
    assert_eq!(conf_file.bytes, return_csv.as_bytes());

    assert!(matches!(
        payables
            .reverse_payment(db, &admin, COMPANY, pay_a.id, date(2026, 11, 16), None)
            .await,
        Err(PayablesError::PaymentInBatch)
    ));
    let reversal_b = payables
        .reverse_payment(
            db,
            &admin,
            COMPANY,
            pay_b.id,
            date(2026, 11, 16),
            Some("Bank rejected transfer: beneficiary account closed".into()),
        )
        .await?;
    assert_eq!(reversal_b.reverses_payment_id, Some(pay_b.id));
    assert_eq!(
        payables
            .get_document(db, &manager, COMPANY, bill_b.id)
            .await?
            .outstanding,
        Some(money("480.50"))
    );

    assert!(matches!(
        payables
            .cancel_payment_batch(db, &admin, COMPANY, batch2_id, "Too late")
            .await,
        Err(PayablesError::PaymentBatchConfirmed)
    ));
    {
        let c = db.get().await?;
        for (label, sql, expected) in [
            (
                "delete batch",
                format!("BEGIN; DELETE FROM finance_payables_payment_batches WHERE id={batch2_id}; COMMIT;"),
                "is refused",
            ),
            (
                "delete batch item",
                format!("BEGIN; DELETE FROM finance_payables_payment_batch_items WHERE batch_id={batch2_id}; COMMIT;"),
                "is refused",
            ),
            (
                "update confirmation",
                format!("BEGIN; UPDATE finance_payables_payment_batch_confirmations SET accepted_count=2 WHERE batch_id={batch2_id}; COMMIT;"),
                "is refused",
            ),
            (
                "confirmed to cancelled",
                format!("BEGIN; UPDATE finance_payables_payment_batches SET status='cancelled', cancelled_by_user_id=4, cancelled_at=now(), cancel_reason='x' WHERE id={batch2_id}; COMMIT;"),
                "confirmed",
            ),
        ] {
            raw_refusal(c, label, &sql, expected).await?;
        }
    }
    println!("PASS: agent Plans create/export/confirm, accepted lock, rejected payment reversal and DB immutability");

    let (draft_id, exported_id) = verify_extension_archive_evidence_and_pages(
        db,
        TailContext {
            services,
            ledger: &ledger,
            payables: &payables,
            reports: &reports,
            manager: &manager,
            admin: &admin,
            viewer: &viewer,
            cash,
            alt_bank,
            expense,
            vendor_a,
            vendor_b,
            units,
            pay_c_id: pay_c.id,
            person_pay_id: pay_person.id,
            batch2_id,
            valid_new: &valid_new,
        },
    )
    .await?;

    verify_select_all_matching(
        db,
        SelectionContext {
            services,
            payables: &payables,
            manager: &manager,
            admin: &admin,
            cash,
            expense,
            vendor_a,
            vendor_b,
            units,
        },
    )
    .await?;

    bilibi_finance_walkthrough_fixture::already_paid::prove(
        db,
        AlreadyPaidContext {
            plans: &plans,
            authority: &browser,
            live: &live,
            payables: &payables,
            ledger: &ledger,
            manager: &manager,
            admin: &admin,
            cash,
            expense,
            vendor_a,
            vendor_b,
            units,
        },
    )
    .await?;

    let waiting_id = verify_bank_rejection(
        db,
        RejectionContext {
            pool: &pool,
            plans: &plans,
            browser: &browser,
            live: &live,
            payables: &payables,
            manager: &manager,
            admin: &admin,
            viewer: &viewer,
            cash,
            expense,
            vendors: [vendor_a, vendor_b],
            units,
        },
    )
    .await?;

    if std::env::args().any(|a| a == "--serve") {
        let bind = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:4329".into());
        println!(
            "Payment batches UI listening at {origin} (draft={draft_id} exported={exported_id} waiting={waiting_id} confirmed={batch2_id}; accounts: admin@example.test, manager@example.test, viewer@example.test)"
        );
        let listener = tokio::net::TcpListener::bind(&bind).await?;
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    } else if std::env::var_os("PAYMENT_BATCH_STORAGE").is_none() {
        let _ = std::fs::remove_dir_all(&storage_dir);
    }
    Ok(())
}
