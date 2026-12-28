//! Disposable walkthrough for AI Connect bank statement uploads.
//! - `finance.reconciliation.statement.import` with uploaded CSV files, limited to what the
//!   upload screen takes
//! - Expiring staging & statutory retention contract proof: dry-run writes 0 bytes/rows,
//!   post-staging commit rollback leaves 0 retained artifacts, `request_key` retry reuses the
//!   existing staged artifact without duplicating bytes, committed import promotes via
//!   `base/artifacts::retain_in` inside the commit transaction, and source bytes download intact
//! - Balance chaining, duplicate detection, period overlap, and authorization refusals
//! - PostgreSQL immutability checks for file-backed statements
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Registry,
};
use bilibi_authz::grants::Grants;
use bilibi_database::Db;
use bilibi_finance_attachments::{Attachments, NewFile};
use bilibi_finance_ledger::{AccountType, Ledger, NewAccount};
use bilibi_finance_reconciliation::{NewBankAccount, Reconciliation};
use bilibi_finance_walkthrough_fixture::{
    attachments::configure_storage, install, sign_in, without_step_up, COMPANY,
};
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{os::unix::fs::PermissionsExt, sync::Arc};
use tokio_postgres::Transaction;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reconciliation_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

struct AgentAuthority {
    authentication: Arc<Authentication>,
    tenant: i64,
    user: i64,
    company: i64,
}
impl PlanAuthority for AgentAuthority {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self
                    .authentication
                    .authenticate_session(
                        tx,
                        self.tenant,
                        self.user,
                        None,
                        Some(self.company),
                        String::new(),
                    )
                    .await?,
                credential_binding: format!("stmt-import-proof:{}:{}", self.tenant, self.user),
            })
        })
    }
}

async fn plan_preview(
    db: &mut Db,
    plans: &Plans,
    authority: &AgentAuthority,
    ops: &[PlannedOperation],
) -> Outcome<Value> {
    Ok(plans.preview(db, authority, ops).await?)
}

async fn plan_commit(
    db: &mut Db,
    plans: &Plans,
    scope: &Scope,
    authority: &AgentAuthority,
    ops: &[PlannedOperation],
) -> Outcome<Value> {
    Ok(plans.commit(db, scope, authority, ops).await?)
}

fn assert_money_eq(actual: &Value, expected: &str) {
    let raw = actual
        .as_str()
        .unwrap_or_else(|| panic!("expected money string, got {actual}"));
    let a = Decimal::from_str_exact(raw).expect("actual decimal");
    let e = Decimal::from_str_exact(expected).expect("expected decimal");
    assert_eq!(a, e, "money mismatch: actual={raw} expected={expected}");
}

async fn count_sql(db: &Db, query: &str) -> Outcome<i64> {
    let client = db.get().await?;
    Ok(client.query_one(query, &[]).await?.get(0))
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4399".into());
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    without_step_up(&app.services)?;
    let services = &app.services;
    let _installed = install(db, services).await?;

    let manager = sign_in(db, services, 1, 1).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    bilibi_finance_walkthrough_fixture::give_desk(db, 1, 3, COMPANY).await?;
    let foreign = sign_in(db, services, 2, 5).await?;

    let storage_dir = std::env::var("FINANCE_UI_STORAGE").unwrap_or_else(|_| {
        std::env::temp_dir()
            .join(format!("bilibi-recon-stmt-import-{}", std::process::id()))
            .display()
            .to_string()
    });
    std::fs::create_dir_all(&storage_dir)?;
    std::fs::set_permissions(&storage_dir, std::fs::Permissions::from_mode(0o700))?;
    configure_storage(db, services, &admin, &storage_dir).await?;

    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let reconciliation = services.get::<Reconciliation>(bilibi_finance_reconciliation::SERVICE)?;
    let attachments = services.get::<Attachments>(bilibi_finance_attachments::SERVICE)?;
    let grants = services.get::<Grants>("base/authz.grants")?;

    let mgr_auth = AgentAuthority {
        authentication: auth.clone(),
        tenant: 1,
        user: 1,
        company: COMPANY,
    };
    let viewer_auth = AgentAuthority {
        authentication: auth.clone(),
        tenant: 1,
        user: 2,
        company: COMPANY,
    };
    let staff_auth = AgentAuthority {
        authentication: auth.clone(),
        tenant: 1,
        user: 3,
        company: COMPANY,
    };

    // 1. Discovery & guide contract checks.
    println!("== 1. Discovery & guide");
    assert!(registry
        .operations
        .contains_key("finance.reconciliation.statement.import"));
    assert!(!registry
        .operations
        .contains_key("finance.reconciliation.statement_line.create"));
    let import_meta = &registry.operations["finance.reconciliation.statement.import"];
    assert_eq!(
        import_meta.input["properties"]["content"]["writeOnly"],
        true
    );
    let guide_resp = {
        let client = db.get().await?;
        registry
            .guide(&**client, &manager, "finance.reconciliation")
            .await?
    };
    let guide_body = guide_resp["body"].as_str().expect("guide body text");
    assert!(guide_body.len() < 8192, "guide must stay under 8192 bytes");
    println!("ok  discovery + guide ({} bytes)", guide_body.len());

    // Give each import scenario its own bank account.
    let mut next_code = 1090;
    let mut make_gl = |name: &str, kind: AccountType| {
        next_code += 1;
        NewAccount::new(next_code.to_string(), name, kind)
    };
    let gl_january = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &make_gl("January Bank", AccountType::Asset),
        )
        .await?;
    let gl_files = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &make_gl("Files Bank", AccountType::Asset),
        )
        .await?;
    let gl_unmapped = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &make_gl("Unmapped Bank", AccountType::Asset),
        )
        .await?;
    let csv_mapping = json!({
        "delimiter": ",",
        "header_rows": 1,
        "date": "Date",
        "date_format": "YYYY-MM-DD",
        "description": "Details",
        "reference": "Ref",
        "amount": "Amount",
        "amount_sign": "deposits_positive",
        "balance": "Balance",
        "decimal_separator": "."
    });

    let january_bank = reconciliation
        .create_bank_account(
            db,
            &manager,
            COMPANY,
            &NewBankAccount {
                name: "January Account".into(),
                ledger_account_id: gl_january.id,
                currency_code: None,
                import_mapping: csv_mapping.clone(),
                charges_account_id: None,
                interest_account_id: None,
                match_window_days: None,
                active: None,
                reason: None,
            },
        )
        .await?;
    let files_bank = reconciliation
        .create_bank_account(
            db,
            &manager,
            COMPANY,
            &NewBankAccount {
                name: "Files Account".into(),
                ledger_account_id: gl_files.id,
                currency_code: None,
                import_mapping: csv_mapping.clone(),
                charges_account_id: None,
                interest_account_id: None,
                match_window_days: None,
                active: None,
                reason: None,
            },
        )
        .await?;
    let unmapped_bank = reconciliation
        .create_bank_account(
            db,
            &manager,
            COMPANY,
            &NewBankAccount {
                name: "Unmapped Account".into(),
                ledger_account_id: gl_unmapped.id,
                currency_code: None,
                import_mapping: Value::Null,
                charges_account_id: None,
                interest_account_id: None,
                match_window_days: None,
                active: None,
                reason: None,
            },
        )
        .await?;
    // 2. CSV upload: dry-run 0 bytes/rows, failed commit 0 retained, request_key retry reuse, retain_in on commit.
    println!("== 2. CSV upload + expiring staging & statutory retention contract");
    let csv_bytes = b"Date,Details,Ref,Amount,Balance\n\
                      2026-02-01,Feb opening,FEB-1,800.00,800.00\n\
                      2026-02-05,Office rent,FEB-2,-300.00,500.00\n";
    let csv_b64 = BASE64.encode(csv_bytes);
    let csv_op = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": files_bank.id,
            "file_name": "feb-2026.csv",
            "content": csv_b64,
            "request_key": "req-csv-feb-1"
        }),
    };

    for (field, value) in [
        ("rows", json!([])),
        ("format", json!("ofx")),
        ("content_type", json!("application/pdf")),
        ("opening_balance", json!("0.00")),
        ("closing_balance", json!("500.00")),
        ("save_mapping", json!(false)),
    ] {
        let mut extra_input = csv_op.clone();
        extra_input.input[field] = value;
        let refused = plan_preview(db, &plans, &mgr_auth, &[extra_input]).await?;
        assert_eq!(refused["valid"], false);
        assert_eq!(
            refused["results"][0]["error"]["fields"][field][0],
            "is not a field of this operation"
        );
    }

    // Dry-run must scrub writeOnly content and write 0 bytes and 0 artifact rows.
    let csv_prev = plan_preview(db, &plans, &mgr_auth, std::slice::from_ref(&csv_op)).await?;
    assert_eq!(csv_prev["valid"], true, "csv preview failed: {csv_prev}");
    assert!(
        !csv_prev.to_string().contains(&csv_b64),
        "writeOnly content must be scrubbed"
    );
    assert_eq!(
        count_sql(db, "SELECT count(*) FROM base_artifacts").await?,
        0
    );
    assert_eq!(
        count_sql(db, "SELECT count(*) FROM finance_attachments_staged").await?,
        0
    );

    // 2-step plan: step 1 stages CSV in `prepare`, step 2 overlaps same period so commit rolls back!
    let conflicting_step2 = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": files_bank.id,
            "file_name": "feb-overlap.csv",
            "content": BASE64.encode(b"Date,Details,Ref,Amount,Balance\n2026-02-03,Overlap,CONF-1,10.00,810.00\n"),
            "request_key": "req-csv-feb-overlap"
        }),
    };
    let rollback_err = plan_commit(
        db,
        &plans,
        &manager,
        &mgr_auth,
        &[csv_op.clone(), conflicting_step2],
    )
    .await;
    assert!(
        rollback_err.is_err(),
        "overlapping step 2 must roll back the commit"
    );
    // Verify zero retained artifacts and two expiring staged artifacts.
    assert_eq!(
        count_sql(
            db,
            "SELECT count(*) FROM base_artifacts WHERE retain_until IS NOT NULL"
        )
        .await?,
        0,
        "failed commit must leak ZERO retained artifacts"
    );
    assert_eq!(
        count_sql(db, "SELECT count(*) FROM base_artifacts WHERE retain_until IS NULL AND expires_at IS NOT NULL").await?,
        2,
        "prepare must stage both files as expiring artifacts"
    );
    assert_eq!(
        count_sql(db, "SELECT count(*) FROM finance_attachments_staged").await?,
        2
    );
    assert_eq!(
        count_sql(db, "SELECT count(*) FROM finance_attachments").await?,
        0
    );

    // Conflicting retry with same request_key but different bytes must be refused cleanly.
    let conflict_key_op = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": files_bank.id,
            "file_name": "feb-2026.csv",
            "content": BASE64.encode(b"Date,Details,Ref,Amount,Balance\n2026-02-01,Different,FEB-X,900.00,900.00\n"),
            "request_key": "req-csv-feb-1"
        }),
    };
    let conflict_key_prev = plan_preview(db, &plans, &mgr_auth, &[conflict_key_op]).await?;
    assert_eq!(conflict_key_prev["valid"], false);
    assert!(
        conflict_key_prev
            .to_string()
            .contains("different pending upload"),
        "{conflict_key_prev}"
    );

    // Retrying the first file reuses its staged artifact and promotes it to retention.
    let csv_commit = plan_commit(db, &plans, &manager, &mgr_auth, &[csv_op]).await?;
    let csv_stmt_id = csv_commit["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .expect("csv statement id");
    let att_id = csv_commit["results"][0]["result"]["result"]["attachment"]["id"]
        .as_i64()
        .expect("attachment id");
    assert_eq!(
        count_sql(db, "SELECT count(*) FROM base_artifacts").await?,
        2,
        "request_key retry must reuse the already-staged artifact without duplicating bytes"
    );
    assert_eq!(
        count_sql(db, "SELECT count(*) FROM base_artifacts WHERE retain_until IS NOT NULL AND expires_at IS NULL").await?,
        1,
        "commit must promote staged artifact via retain_in"
    );
    assert_eq!(
        count_sql(
            db,
            "SELECT count(*) FROM base_artifact_retention_events WHERE event = 'retained'"
        )
        .await?,
        1
    );
    assert_eq!(
        count_sql(db, "SELECT count(*) FROM finance_attachments_staged").await?,
        1
    );
    let downloaded = attachments
        .read_attachment(db, &manager, COMPANY, att_id)
        .await?;
    assert_eq!(downloaded.bytes, csv_bytes);
    println!("ok  staging + rollback (0 retained) + request_key reuse + retain_in + download");

    // The first import of an unmapped account saves the given mapping.
    let unmapped_csv = b"Date,Details,Ref,Amount,Balance\n2026-02-10,Init,UNM-1,100.00,100.00\n";
    let missing_map = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": unmapped_bank.id,
            "file_name": "unmapped.csv",
            "content": BASE64.encode(unmapped_csv),
        }),
    };
    let missing_prev = plan_preview(db, &plans, &mgr_auth, &[missing_map]).await?;
    assert_eq!(missing_prev["valid"], false);
    assert!(
        missing_prev.to_string().contains("not mapped yet"),
        "{missing_prev}"
    );

    let first_map_op = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": unmapped_bank.id,
            "file_name": "unmapped.csv",
            "content": BASE64.encode(unmapped_csv),
            "import_mapping": csv_mapping,
        }),
    };
    let _ = plan_commit(db, &plans, &manager, &mgr_auth, &[first_map_op]).await?;
    let reloaded_unmapped = reconciliation
        .get_bank_account(db, &manager, COMPANY, unmapped_bank.id)
        .await?;
    assert!(reloaded_unmapped.import_mapping.is_some());
    println!("ok  given mapping saved on first CSV import");

    // 3. January CSVs: dry-run preview -> commit -> balance chaining -> dupes -> overlap.
    println!("== 3. CSV balances, duplicates and overlap");
    let january_op = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": january_bank.id,
            "file_name": "jan-part1.csv",
            "content": BASE64.encode(b"Date,Details,Ref,Amount,Balance\n2026-01-05,Opening deposit,DEP-01,1000.00,1000.00\n2026-01-06,Zero note,,0.00,1000.00\n2026-01-07,Supplier payment,PAY-01,-250.00,750.00\n2026-01-09,Customer wire,WIR-01,500.00,1250.00\n"),
        }),
    };
    let preview = plan_preview(db, &plans, &mgr_auth, std::slice::from_ref(&january_op)).await?;
    assert_eq!(preview["valid"], true, "January preview failed: {preview}");
    let changes = &preview["results"][0]["preview"]["result"]["changes"];
    assert_eq!(changes["line_count"], 3);
    assert_eq!(changes["skipped_count"], 1);
    assert_money_eq(&changes["total_debits"], "250.00");
    assert_money_eq(&changes["total_credits"], "1500.00");
    assert_money_eq(&changes["net_amount"], "1250.00");
    assert_money_eq(&changes["opening_balance"], "0.00");
    assert_money_eq(&changes["closing_balance"], "1250.00");
    assert_eq!(changes["retains_source_document"], true);
    let committed = plan_commit(db, &plans, &manager, &mgr_auth, &[january_op]).await?;
    let stmt1_id = committed["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .expect("statement 1 id");
    assert_eq!(
        committed["results"][0]["result"]["result"]["skipped_count"],
        1
    );
    assert!(committed["results"][0]["result"]["result"]["attachment"]["id"].is_i64());
    println!("ok  January CSV preview + commit (statement id={stmt1_id})");

    let mut without_balance = csv_mapping.clone();
    without_balance.as_object_mut().unwrap().remove("balance");

    // Balance chaining refusal: opening 1200.00 against prior closing 1250.00.
    let bad_open = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": january_bank.id,
            "file_name": "bad-opening.csv",
            "content": BASE64.encode(b"Date,Details,Ref,Amount,Balance\n2026-01-12,Later credit,DEP-02,100.00,1300.00\n"),
        }),
    };
    let bad_open_prev = plan_preview(db, &plans, &mgr_auth, &[bad_open]).await?;
    assert_eq!(bad_open_prev["valid"], false);
    assert!(
        bad_open_prev.to_string().contains("prior statement"),
        "{bad_open_prev}"
    );

    // Within-batch duplicate `(date, amount, reference)` refusal.
    let batch_dup = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": january_bank.id,
            "file_name": "batch-duplicate.csv",
            "import_mapping": without_balance,
            "content": BASE64.encode(b"Date,Details,Ref,Amount\n2026-01-12,Dup A,DUP-REF,50.00\n2026-01-12,Dup B,dup-ref,50.00\n"),
        }),
    };
    let batch_dup_prev = plan_preview(db, &plans, &mgr_auth, &[batch_dup]).await?;
    assert_eq!(batch_dup_prev["valid"], false);
    assert!(
        batch_dup_prev.to_string().contains("same batch"),
        "{batch_dup_prev}"
    );

    // Cross-statement duplicate `(date, amount, reference)` refusal (different description!).
    let cross_dup = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": january_bank.id,
            "file_name": "cross-duplicate.csv",
            "import_mapping": without_balance,
            "content": BASE64.encode(b"Date,Details,Ref,Amount\n2026-01-09,Renamed customer wire,wir-01,500.00\n"),
        }),
    };
    let cross_dup_prev = plan_preview(db, &plans, &mgr_auth, &[cross_dup]).await?;
    assert_eq!(cross_dup_prev["valid"], false);
    assert!(
        cross_dup_prev.to_string().contains("duplicates statement"),
        "{cross_dup_prev}"
    );

    // Period-overlap refusal (disjoint line, overlapping date range 2026-01-08..=2026-01-13).
    let overlap_op = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": january_bank.id,
            "file_name": "overlap.csv",
            "import_mapping": without_balance,
            "content": BASE64.encode(b"Date,Details,Ref,Amount\n2026-01-08,Overlapping item,OVL-1,25.00\n2026-01-13,Later item,OVL-2,35.00\n"),
        }),
    };
    let overlap_prev = plan_preview(db, &plans, &mgr_auth, &[overlap_op]).await?;
    assert_eq!(overlap_prev["valid"], false);
    assert!(
        overlap_prev
            .to_string()
            .contains("overlaps existing statement"),
        "{overlap_prev}"
    );

    // Valid chained second statement on january_bank (with non-blocking same-date/amount unreferenced fee warning).
    let january_op2 = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": january_bank.id,
            "file_name": "jan-part2.csv",
            "content": BASE64.encode(b"Date,Details,Ref,Amount,Balance\n2026-01-12,ATM fee 1,,-5.00,1245.00\n2026-01-12,ATM fee 2,,-5.00,1240.00\n2026-01-15,Deposit 2,DEP-02,100.00,1340.00\n"),
        }),
    };
    let prev2 = plan_preview(db, &plans, &mgr_auth, std::slice::from_ref(&january_op2)).await?;
    assert_eq!(prev2["valid"], true, "chained preview failed: {prev2}");
    assert_money_eq(
        &prev2["results"][0]["preview"]["result"]["changes"]["prior_closing_balance"],
        "1250.00",
    );
    assert_eq!(
        prev2["results"][0]["preview"]["result"]["changes"]["duplicate_warnings"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    let committed2 = plan_commit(db, &plans, &manager, &mgr_auth, &[january_op2]).await?;
    let stmt2_id = committed2["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .expect("statement 2 id");
    println!("ok  balance chaining + duplicate/overlap refusals + chained statement id={stmt2_id}");

    // 4. The upload screen's size limit and capability refusals.
    println!("== 4. Size bound & capability/tenant refusals");
    let oversized = BASE64.encode(vec![b'A'; 5 * 1024 * 1024 + 1]);
    let oversized_res = plan_preview(
        db,
        &plans,
        &mgr_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement.import".into(),
            input: json!({
                "company_id": COMPANY,
                "bank_account_id": files_bank.id,
                "file_name": "huge.csv",
                "content": oversized,
            }),
        }],
    )
    .await?;
    assert_eq!(oversized_res["valid"], false);
    assert!(
        oversized_res
            .to_string()
            .contains("The file is larger than 5 MB"),
        "{oversized_res}"
    );

    // A file type the upload screen does not take is refused at both doors.
    let may_csv = b"Date,Details,Ref,Amount,Balance\n2026-05-01,Test,T1,10.00,510.00\n";
    let wrong_type = plan_preview(
        db,
        &plans,
        &mgr_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement.import".into(),
            input: json!({
                "company_id": COMPANY,
                "bank_account_id": files_bank.id,
                "file_name": "may.pdf",
                "content": BASE64.encode(may_csv),
            }),
        }],
    )
    .await?;
    assert_eq!(wrong_type["valid"], false);
    assert!(
        wrong_type.to_string().contains("must end in .csv or .txt"),
        "{wrong_type}"
    );
    let screen = reconciliation
        .import_statement(
            db,
            &manager,
            COMPANY,
            files_bank.id,
            &NewFile {
                file_name: "may.pdf".into(),
                content: may_csv.to_vec(),
                content_type: Some("application/pdf".into()),
            },
        )
        .await;
    assert!(screen
        .err()
        .is_some_and(|e| format!("{e:?}").contains("must end in .csv or .txt")));

    // Viewer lacks IMPORT_STATEMENTS.
    let viewer_prev = plan_preview(
        db,
        &plans,
        &viewer_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement.import".into(),
            input: json!({
                "company_id": COMPANY,
                "bank_account_id": files_bank.id,
                "file_name": "viewer.csv",
                "content": BASE64.encode(b"Date,Details,Ref,Amount,Balance\n2026-05-01,Test,T1,10.00,510.00\n")
            }),
        }],
    )
    .await?;
    assert_eq!(viewer_prev["valid"], false);
    assert!(
        viewer_prev.to_string().contains("missing_capability"),
        "{viewer_prev}"
    );

    // Staff without `finance.attachments.create` cannot upload a statement.
    grants
        .set_direct(
            db,
            &admin,
            3,
            bilibi_finance_attachments::CREATE,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let staff_file_prev = plan_preview(
        db,
        &plans,
        &staff_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement.import".into(),
            input: json!({
                "company_id": COMPANY,
                "bank_account_id": files_bank.id,
                "file_name": "no-att.csv",
                "content": BASE64.encode(b"Date,Details,Ref,Amount,Balance\n2026-05-01,Test,T1,10.00,510.00\n"),
            }),
        }],
    )
    .await?;
    assert_eq!(staff_file_prev["valid"], false);
    grants
        .set_direct(db, &admin, 3, bilibi_finance_attachments::CREATE, None)
        .await?;
    // Without `bank-accounts.manage`, only the saved mapping may be given.
    grants
        .set_direct(
            db,
            &admin,
            3,
            bilibi_finance_reconciliation::MANAGE_BANK_ACCOUNTS,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let mut other_mapping = csv_mapping.clone();
    other_mapping["amount_sign"] = json!("withdrawals_positive");
    other_mapping.as_object_mut().unwrap().remove("balance");
    for (mapping, allowed) in [(&csv_mapping, true), (&other_mapping, false)] {
        let preview = plan_preview(
            db,
            &plans,
            &staff_auth,
            &[PlannedOperation {
                key: "finance.reconciliation.statement.import".into(),
                input: json!({
                    "company_id": COMPANY,
                    "bank_account_id": files_bank.id,
                    "file_name": "mapped.csv",
                    "import_mapping": mapping,
                    "content": BASE64.encode(b"Date,Details,Ref,Amount,Balance\n2026-05-01,Test,T1,10.00,510.00\n"),
                }),
            }],
        )
        .await?;
        assert_eq!(preview["valid"], allowed, "{preview}");
        assert_eq!(
            preview.to_string().contains("missing_capability"),
            !allowed,
            "{preview}"
        );
    }
    grants
        .set_direct(
            db,
            &admin,
            3,
            bilibi_finance_reconciliation::MANAGE_BANK_ACCOUNTS,
            None,
        )
        .await?;
    println!("ok  size bound + capability refusals");

    // Other tenant cannot see statement.
    assert!(reconciliation
        .get_statement(db, &foreign, COMPANY, stmt2_id)
        .await
        .is_err());

    // PostgreSQL refuses direct updates and standalone inserts on file-backed statements.
    {
        let client = db.get().await?;
        assert!(
            client
                .execute(
                    "UPDATE finance_reconciliation_statements SET line_count = line_count + 1 WHERE id = $1",
                    &[&csv_stmt_id],
                )
                .await
                .is_err(),
            "DB trigger must refuse updating a file-backed statement"
        );
        assert!(
            client
                .execute(
                    "INSERT INTO finance_reconciliation_statement_lines(\
                        tenant_id,company_id,statement_id,bank_account_id,line_number,\
                        line_date,description,reference,amount,running_balance,fingerprint) \
                     VALUES(1,$1,$2,$3,99,'2026-02-03'::date,'Direct insert',NULL,10.00,NULL,'direct-fp-1')",
                    &[&COMPANY, &csv_stmt_id, &files_bank.id],
                )
                .await
                .is_err(),
            "DB trigger must refuse inserting lines onto a file-backed statement"
        );
        assert!(
            client
                .execute(
                    "UPDATE finance_reconciliation_statements SET file_name = 'tampered.csv' WHERE id = $1",
                    &[&stmt2_id],
                )
                .await
                .is_err(),
            "DB trigger must refuse mutating immutable columns"
        );
    }
    println!("ok  tenant isolation and database immutability");
    println!("\nALL RECONCILIATION STATEMENT IMPORT PROOFS PASSED");
    Ok(())
}
