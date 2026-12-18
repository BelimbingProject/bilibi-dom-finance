//! Disposable end-to-end walkthrough proof for `BelimbingProject/bilibi-dom-finance#335`:
//! - `finance.reconciliation.statement.import` with structured tabular rows (dry-run preview,
//!   zero-row skipping, commit, balance chaining, duplicate detection, period-overlap refusal)
//! - `finance.reconciliation.statement.import` with uploaded CSV, OFX (1.x SGML & 2.x XML),
//!   and PDF (plain + FlateDecode) files via `import_mapping`
//! - Expiring staging & statutory retention contract proof: dry-run writes 0 bytes/rows,
//!   post-staging commit rollback leaves 0 retained artifacts, `request_key` retry reuses the
//!   existing staged artifact without duplicating bytes, committed import promotes via
//!   `base/artifacts::retain_in` inside the commit transaction, and source bytes download intact
//! - `finance.reconciliation.statement_line.create` on open statements, balance updates,
//!   duplicate/period/chained-statement/finalised-reconciliation refusals, wrong-company &
//!   missing-capability refusals, and PostgreSQL immutability trigger verification.
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Registry, INLINE_FILE_BYTES,
};
use bilibi_artifacts::pdf::{self, Block, Document, Metadata};
use bilibi_authz::grants::Grants;
use bilibi_database::Db;
use bilibi_finance_attachments::Attachments;
use bilibi_finance_ledger::{
    AccountType, Ledger, NewAccount, NewBook, NewEntry, NewFiscalYear, NewLine, PostOptions,
};
use bilibi_finance_reconciliation::{NewBankAccount, Reconciliation};
use bilibi_finance_walkthrough_fixture::{
    attachments::configure_storage, install, sign_in, without_step_up, COMPANY,
};
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use flate2::{write::ZlibEncoder, Compression};
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{io::Write as _, os::unix::fs::PermissionsExt, sync::Arc};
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

fn build_flate_pdf(lines: &[&str]) -> Vec<u8> {
    let mut content = String::from("BT\n/F1 10 Tf\n72 720 Td\n14 TL\n");
    for (idx, line) in lines.iter().enumerate() {
        let escaped = line
            .replace('\\', "\\\\")
            .replace('(', "\\(")
            .replace(')', "\\)");
        if idx == 0 {
            content.push_str(&format!("({escaped}) Tj\n"));
        } else {
            content.push_str(&format!("T* ({escaped}) Tj\n"));
        }
    }
    content.push_str("ET\n");
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(content.as_bytes())
        .expect("zlib compress");
    let compressed = encoder.finish().expect("zlib finish");
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n1 0 obj\n<< /Length ");
    pdf.extend_from_slice(compressed.len().to_string().as_bytes());
    pdf.extend_from_slice(b" /Filter /FlateDecode >>\nstream\n");
    pdf.extend_from_slice(&compressed);
    pdf.extend_from_slice(b"\nendstream\nendobj\n%%EOF\n");
    pdf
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

    // Ensure staff & viewer have desks and affiliations on Company 1.
    db.get()
        .await?
        .batch_execute(
            "INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES \
               (4,1,'person_4','Alex Admin','human','admin@example.test'), \
               (5,1,'person_5','Lee Viewer','human','viewer@example.test') ON CONFLICT DO NOTHING; \
             INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title,work_email) VALUES \
               (3,1,4,1,'Admin','admin@example.test'), \
               (4,1,5,1,'Viewer','viewer@example.test') ON CONFLICT DO NOTHING; \
             UPDATE users SET person_id=4 WHERE tenant_id=1 AND id=4 AND person_id IS NULL; \
             UPDATE users SET person_id=5 WHERE tenant_id=1 AND id=2 AND person_id IS NULL; \
             INSERT INTO user_desks(tenant_id,person_id,company_id) \
               SELECT tenant_id,person_id,1 FROM users WHERE tenant_id=1 AND id IN (1,2,3,4) AND person_id IS NOT NULL \
               ON CONFLICT DO NOTHING; \
             SELECT setval(pg_get_serial_sequence('persons','id'),(SELECT max(id) FROM persons)); \
             SELECT setval(pg_get_serial_sequence('person_affiliations','id'),(SELECT max(id) FROM person_affiliations));",
        )
        .await?;

    let manager = sign_in(db, services, 1, 1).await?;
    let _viewer = sign_in(db, services, 1, 2).await?;
    let staff = sign_in(db, services, 1, 3).await?;
    let admin = sign_in(db, services, 1, 4).await?;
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
    assert!(registry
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

    // Open fiscal year 2026 on Company 1 and create GL accounts + bank accounts.
    ledger
        .open_fiscal_year(
            db,
            &manager,
            COMPANY,
            &NewFiscalYear {
                start_date: Some(date(2026, 1, 1)),
                end_date: Some(date(2026, 12, 31)),
            },
        )
        .await
        .ok();
    let mut next_code = 1090;
    let mut make_gl = |name: &str, kind: AccountType| {
        next_code += 1;
        NewAccount::new(next_code.to_string(), name, kind)
    };
    let gl_rows = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &make_gl("Rows Bank", AccountType::Asset),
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
    let gl_ofx = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &make_gl("OFX Bank", AccountType::Asset),
        )
        .await?;
    let gl_pdf = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &make_gl("PDF Bank", AccountType::Asset),
        )
        .await?;
    let gl_income = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &make_gl("Misc Income", AccountType::Income),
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

    let rows_bank = reconciliation
        .create_bank_account(
            db,
            &manager,
            COMPANY,
            &NewBankAccount {
                name: "Rows Account".into(),
                ledger_account_id: gl_rows.id,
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
    let ofx_bank = reconciliation
        .create_bank_account(
            db,
            &manager,
            COMPANY,
            &NewBankAccount {
                name: "OFX Account".into(),
                ledger_account_id: gl_ofx.id,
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
    let pdf_bank = reconciliation
        .create_bank_account(
            db,
            &manager,
            COMPANY,
            &NewBankAccount {
                name: "PDF Account".into(),
                ledger_account_id: gl_pdf.id,
                currency_code: None,
                import_mapping: json!({
                    "delimiter": "|",
                    "header_rows": 1,
                    "date": "Date",
                    "date_format": "YYYY-MM-DD",
                    "description": "Details",
                    "reference": "Ref",
                    "amount": "Amount",
                    "amount_sign": "deposits_positive",
                    "balance": "Balance",
                    "decimal_separator": "."
                }),
                charges_account_id: None,
                interest_account_id: None,
                match_window_days: None,
                active: None,
                reason: None,
            },
        )
        .await?;

    // Second company on tenant 1 for wrong-company checks.
    let company2: i64 = {
        let c = db.get().await?;
        c.query_one(
            "INSERT INTO companies(tenant_id,code,name,status) VALUES(1,'COMP2','Second Co','active') RETURNING id",
            &[],
        )
        .await?
        .get(0)
    };
    ledger
        .open_book(
            db,
            &manager,
            company2,
            &NewBook {
                currency_code: "MYR".into(),
                minor_units: 2,
            },
        )
        .await?;

    // 2. Tabular rows: dry-run preview -> commit -> balance chaining -> dupes -> overlap.
    println!("== 2. Tabular rows import");
    let rows_op = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": rows_bank.id,
            "file_name": "jan-part1.csv",
            "rows": [
                {"date": "2026-01-05", "description": "Opening deposit", "reference": "DEP-01", "credit": "1000.00", "running_balance": "1000.00"},
                {"date": "2026-01-06", "description": "Zero note", "amount": "0.00", "running_balance": "1000.00"},
                {"date": "2026-01-07", "description": "Supplier payment", "reference": "PAY-01", "debit": "250.00", "running_balance": "750.00"},
                {"date": "2026-01-09", "description": "Customer wire", "reference": "WIR-01", "amount": "500.00", "running_balance": "1250.00"}
            ]
        }),
    };
    let preview = plan_preview(db, &plans, &mgr_auth, std::slice::from_ref(&rows_op)).await?;
    assert_eq!(preview["valid"], true, "rows preview failed: {preview}");
    let changes = &preview["results"][0]["preview"]["result"]["changes"];
    assert_eq!(changes["line_count"], 3);
    assert_eq!(changes["skipped_count"], 1);
    assert_money_eq(&changes["total_debits"], "250.00");
    assert_money_eq(&changes["total_credits"], "1500.00");
    assert_money_eq(&changes["net_amount"], "1250.00");
    assert_money_eq(&changes["opening_balance"], "0.00");
    assert_money_eq(&changes["closing_balance"], "1250.00");
    assert_eq!(changes["retains_source_document"], false);
    assert_eq!(
        count_sql(db, "SELECT count(*) FROM finance_reconciliation_statements").await?,
        0
    );
    assert_eq!(
        count_sql(db, "SELECT count(*) FROM base_artifacts").await?,
        0
    );

    let committed = plan_commit(db, &plans, &manager, &mgr_auth, &[rows_op]).await?;
    let stmt1_id = committed["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .expect("statement 1 id");
    assert_eq!(
        committed["results"][0]["result"]["result"]["skipped_count"],
        1
    );
    assert_eq!(
        committed["results"][0]["result"]["result"]["attachment"],
        Value::Null
    );
    println!("ok  tabular rows preview + commit (statement id={stmt1_id})");

    // Balance chaining refusal: wrong opening balance against prior closing 1250.00.
    let bad_open = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": rows_bank.id,
            "opening_balance": "1200.00",
            "closing_balance": "1300.00",
            "rows": [
                {"date": "2026-01-12", "description": "Later credit", "reference": "DEP-02", "amount": "100.00"}
            ]
        }),
    };
    let bad_open_prev = plan_preview(db, &plans, &mgr_auth, &[bad_open]).await?;
    assert_eq!(bad_open_prev["valid"], false);
    assert!(
        bad_open_prev.to_string().contains("prior statement"),
        "{bad_open_prev}"
    );

    // Balance equation refusal: closing != opening + net.
    let bad_close = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": rows_bank.id,
            "opening_balance": "1250.00",
            "closing_balance": "1999.00",
            "rows": [
                {"date": "2026-01-12", "description": "Later credit", "reference": "DEP-02", "amount": "100.00"}
            ]
        }),
    };
    let bad_close_prev = plan_preview(db, &plans, &mgr_auth, &[bad_close]).await?;
    assert_eq!(bad_close_prev["valid"], false);
    assert!(
        bad_close_prev
            .to_string()
            .contains("does not equal opening balance"),
        "{bad_close_prev}"
    );

    // Within-batch duplicate `(date, amount, reference)` refusal.
    let batch_dup = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": rows_bank.id,
            "rows": [
                {"date": "2026-01-12", "description": "Dup A", "reference": "DUP-REF", "amount": "50.00"},
                {"date": "2026-01-12", "description": "Dup B", "reference": "dup-ref", "amount": "50.00"}
            ]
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
            "bank_account_id": rows_bank.id,
            "rows": [
                {"date": "2026-01-09", "description": "Renamed customer wire", "reference": "wir-01", "amount": "500.00"}
            ]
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
            "bank_account_id": rows_bank.id,
            "rows": [
                {"date": "2026-01-08", "description": "Overlapping item", "reference": "OVL-1", "amount": "25.00"},
                {"date": "2026-01-13", "description": "Later item", "reference": "OVL-2", "amount": "35.00"}
            ]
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

    // Valid chained second statement on rows_bank (with non-blocking same-date/amount unreferenced fee warning).
    let rows_op2 = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": rows_bank.id,
            "opening_balance": "1250.00",
            "closing_balance": "1340.00",
            "rows": [
                {"date": "2026-01-12", "description": "ATM fee 1", "amount": "-5.00"},
                {"date": "2026-01-12", "description": "ATM fee 2", "amount": "-5.00"},
                {"date": "2026-01-15", "description": "Deposit 2", "reference": "DEP-02", "amount": "100.00"}
            ]
        }),
    };
    let prev2 = plan_preview(db, &plans, &mgr_auth, std::slice::from_ref(&rows_op2)).await?;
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
    let committed2 = plan_commit(db, &plans, &manager, &mgr_auth, &[rows_op2]).await?;
    let stmt2_id = committed2["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .expect("statement 2 id");
    println!("ok  balance chaining + duplicate/overlap refusals + chained statement id={stmt2_id}");

    // 3. CSV upload: dry-run 0 bytes/rows, failed commit 0 retained, request_key retry reuse, retain_in on commit.
    println!("== 3. CSV upload + expiring staging & statutory retention contract");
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
            "content_type": "text/csv",
            "request_key": "req-csv-feb-1"
        }),
    };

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
            "rows": [
                {"date": "2026-02-03", "description": "Conflict in same commit", "reference": "CONF-1", "amount": "10.00"}
            ]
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
    // Verify ZERO retained artifacts and 1 expiring non-retained staged artifact!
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
        1,
        "prepare must stage an expiring non-retained artifact"
    );
    assert_eq!(
        count_sql(db, "SELECT count(*) FROM finance_attachments_staged").await?,
        1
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

    // Retry with identical request_key must REUSE the exact same artifact (still 1 artifact total)
    // and promote it via `retain_in` inside commit!
    let csv_commit = plan_commit(db, &plans, &manager, &mgr_auth, &[csv_op]).await?;
    let csv_stmt_id = csv_commit["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .expect("csv statement id");
    let att_id = csv_commit["results"][0]["result"]["result"]["attachment"]["id"]
        .as_i64()
        .expect("attachment id");
    assert_eq!(
        count_sql(db, "SELECT count(*) FROM base_artifacts").await?,
        1,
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
        0
    );
    let downloaded = attachments
        .read_attachment(db, &manager, COMPANY, att_id)
        .await?;
    assert_eq!(downloaded.bytes, csv_bytes);
    println!("ok  staging + rollback (0 retained) + request_key reuse + retain_in + download");

    // First-import `save_mapping: true` on unmapped account + unauthorized mapping replacement check.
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

    let save_map_op = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": unmapped_bank.id,
            "file_name": "unmapped.csv",
            "content": BASE64.encode(unmapped_csv),
            "import_mapping": csv_mapping,
            "save_mapping": true
        }),
    };
    let _ = plan_commit(db, &plans, &manager, &mgr_auth, &[save_map_op]).await?;
    let reloaded_unmapped = reconciliation
        .get_bank_account(db, &manager, COMPANY, unmapped_bank.id)
        .await?;
    assert!(reloaded_unmapped.import_mapping.is_some());
    println!("ok  save_mapping persisted on first CSV import");

    // 4. OFX 1.x SGML + OFX 2.x XML + wrong currency refusal.
    println!("== 4. OFX 1.x SGML and 2.x XML upload");
    let ofx1 = b"OFXHEADER:100\nDATA:OFXSGML\n\n<OFX><BANKMSGSRSV1><STMTTRNRS><STMTRS>\n\
        <CURDEF>MYR\n\
        <BANKTRANLIST>\n\
        <STMTTRN><TRNTYPE>CREDIT<DTPOSTED>20260301120000<TRNAMT>400.00<FITID>OFX-101<NAME>Client A</STMTTRN>\n\
        <STMTTRN><TRNTYPE>DEBIT<DTPOSTED>20260303<TRNAMT>-50.00<FITID>OFX-102<NAME>Bank Fee<MEMO>Monthly</STMTTRN>\n\
        </BANKTRANLIST>\n\
        <LEDGERBAL><BALAMT>350.00</LEDGERBAL>\n\
        </STMTRS></STMTTRNRS></BANKMSGSRSV1></OFX>\n";
    let ofx1_op = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": ofx_bank.id,
            "file_name": "march-1.ofx",
            "content": BASE64.encode(ofx1),
        }),
    };
    let ofx1_prev = plan_preview(db, &plans, &mgr_auth, std::slice::from_ref(&ofx1_op)).await?;
    assert_eq!(ofx1_prev["valid"], true, "ofx1 preview failed: {ofx1_prev}");
    assert_eq!(
        ofx1_prev["results"][0]["preview"]["result"]["changes"]["format"],
        "ofx"
    );
    assert_money_eq(
        &ofx1_prev["results"][0]["preview"]["result"]["changes"]["opening_balance"],
        "0.00",
    );
    assert_money_eq(
        &ofx1_prev["results"][0]["preview"]["result"]["changes"]["closing_balance"],
        "350.00",
    );
    let ofx1_done = plan_commit(db, &plans, &manager, &mgr_auth, &[ofx1_op]).await?;
    assert!(
        ofx1_done["results"][0]["result"]["result"]["attachment"]["id"]
            .as_i64()
            .is_some()
    );

    let ofx2 = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><?OFX OFXHEADER=\"200\"?>\
        <OFX><BANKMSGSRSV1><STMTTRNRS><STMTRS><CURDEF>MYR</CURDEF><BANKTRANLIST>\
        <STMTTRN><TRNTYPE>CREDIT</TRNTYPE><DTPOSTED>20260310</DTPOSTED><TRNAMT>150.00</TRNAMT><FITID>OFX-201</FITID><NAME>Client &amp; Co</NAME></STMTTRN>\
        </BANKTRANLIST><LEDGERBAL><BALAMT>500.00</BALAMT></LEDGERBAL></STMTRS></STMTTRNRS></BANKMSGSRSV1></OFX>";
    let ofx2_op = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": ofx_bank.id,
            "file_name": "march-2.ofx",
            "content": BASE64.encode(ofx2),
            "format": "ofx"
        }),
    };
    let ofx2_done = plan_commit(db, &plans, &manager, &mgr_auth, &[ofx2_op]).await?;
    assert_money_eq(
        &ofx2_done["results"][0]["result"]["result"]["record"]["opening_balance"],
        "350.00",
    );
    assert_money_eq(
        &ofx2_done["results"][0]["result"]["result"]["record"]["closing_balance"],
        "500.00",
    );

    // Wrong CURDEF refusal.
    let bad_cur_ofx = b"<OFX><CURDEF>USD<BANKTRANLIST><STMTTRN><DTPOSTED>20260320<TRNAMT>10.00<FITID>USD-1<NAME>Wrong</STMTTRN></BANKTRANLIST></OFX>";
    let bad_cur_prev = plan_preview(
        db,
        &plans,
        &mgr_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement.import".into(),
            input: json!({
                "company_id": COMPANY,
                "bank_account_id": ofx_bank.id,
                "file_name": "bad-cur.ofx",
                "content": BASE64.encode(bad_cur_ofx),
            }),
        }],
    )
    .await?;
    assert_eq!(bad_cur_prev["valid"], false);
    assert!(bad_cur_prev.to_string().contains("USD"), "{bad_cur_prev}");
    println!("ok  OFX 1.x SGML + OFX 2.x XML + currency guard");

    // 5. PDF upload: rendered table PDF + FlateDecode PDF + encrypted/image-only refusals.
    println!("== 5. PDF upload (plain + FlateDecode + refusals)");
    let pdf_doc = Document {
        title: "Monthly Bank Statement".into(),
        metadata: Metadata::default(),
        blocks: vec![Block::Table {
            headers: vec![
                "Date".into(),
                "Details".into(),
                "Ref".into(),
                "Amount".into(),
                "Balance".into(),
            ],
            rows: vec![
                vec![
                    "2026-04-01".into(),
                    "Deposit".into(),
                    "PDF-1".into(),
                    "600.00".into(),
                    "600.00".into(),
                ],
                vec![
                    "2026-04-04".into(),
                    "Service fee".into(),
                    "PDF-2".into(),
                    "-20.00".into(),
                    "580.00".into(),
                ],
            ],
        }],
    };
    let rendered_pdf = pdf::render(&pdf_doc)?;
    let pdf_op = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": pdf_bank.id,
            "file_name": "april-1.pdf",
            "content": BASE64.encode(&rendered_pdf),
        }),
    };
    let pdf_prev = plan_preview(db, &plans, &mgr_auth, std::slice::from_ref(&pdf_op)).await?;
    assert_eq!(pdf_prev["valid"], true, "pdf preview failed: {pdf_prev}");
    assert_eq!(
        pdf_prev["results"][0]["preview"]["result"]["changes"]["format"],
        "pdf"
    );
    assert_money_eq(
        &pdf_prev["results"][0]["preview"]["result"]["changes"]["closing_balance"],
        "580.00",
    );
    let pdf_done = plan_commit(db, &plans, &manager, &mgr_auth, &[pdf_op]).await?;
    let pdf_stmt_id = pdf_done["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .expect("pdf statement id");
    let pdf_att_id = pdf_done["results"][0]["result"]["result"]["attachment"]["id"]
        .as_i64()
        .expect("pdf attachment id");
    assert_eq!(
        attachments
            .read_attachment(db, &manager, COMPANY, pdf_att_id)
            .await?
            .bytes,
        rendered_pdf
    );

    // FlateDecode compressed PDF chained from 580.00 -> 680.00.
    let flate_pdf = build_flate_pdf(&[
        "Bank Statement - April Part 2",
        "Date | Details | Ref | Amount | Balance",
        "2026-04-10 | Transfer in | PDF-3 | 100.00 | 680.00",
    ]);
    let flate_op = PlannedOperation {
        key: "finance.reconciliation.statement.import".into(),
        input: json!({
            "company_id": COMPANY,
            "bank_account_id": pdf_bank.id,
            "file_name": "april-2.pdf",
            "content": BASE64.encode(&flate_pdf),
        }),
    };
    let flate_done = plan_commit(db, &plans, &manager, &mgr_auth, &[flate_op]).await?;
    assert_money_eq(
        &flate_done["results"][0]["result"]["result"]["record"]["opening_balance"],
        "580.00",
    );
    assert_money_eq(
        &flate_done["results"][0]["result"]["result"]["record"]["closing_balance"],
        "680.00",
    );

    // Encrypted PDF refusal & image-only PDF refusal.
    let enc_pdf = b"%PDF-1.4\n1 0 obj << /Encrypt 2 0 R >> endobj\n%%EOF\n";
    let enc_prev = plan_preview(
        db,
        &plans,
        &mgr_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement.import".into(),
            input: json!({
                "company_id": COMPANY,
                "bank_account_id": pdf_bank.id,
                "file_name": "locked.pdf",
                "content": BASE64.encode(enc_pdf),
            }),
        }],
    )
    .await?;
    assert_eq!(enc_prev["valid"], false);
    assert!(enc_prev.to_string().contains("Encrypted PDF"), "{enc_prev}");

    let empty_pdf = b"%PDF-1.4\n1 0 obj << /Length 0 >>\nstream\n\nendstream\nendobj\n%%EOF\n";
    let empty_pdf_prev = plan_preview(
        db,
        &plans,
        &mgr_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement.import".into(),
            input: json!({
                "company_id": COMPANY,
                "bank_account_id": pdf_bank.id,
                "file_name": "scan.pdf",
                "content": BASE64.encode(empty_pdf),
            }),
        }],
    )
    .await?;
    assert_eq!(empty_pdf_prev["valid"], false);
    assert!(
        empty_pdf_prev.to_string().contains("no extractable text"),
        "{empty_pdf_prev}"
    );
    println!("ok  PDF rendered + FlateDecode + encrypted/image-only refusals");

    // 6. Size limit (> 8 MiB) & authorization refusals.
    println!("== 6. Size bound & capability/tenant refusals");
    let oversized = BASE64.encode(vec![b'A'; INLINE_FILE_BYTES + 1]);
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
    .await;
    assert!(
        oversized_res.is_err() || oversized_res.as_ref().is_ok_and(|v| v["valid"] == false),
        "payload above 8 MiB must be refused"
    );

    // Viewer lacks IMPORT_STATEMENTS.
    let viewer_prev = plan_preview(
        db,
        &plans,
        &viewer_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement.import".into(),
            input: json!({
                "company_id": COMPANY,
                "bank_account_id": rows_bank.id,
                "rows": [{"date": "2026-05-01", "description": "No perm", "amount": "10.00"}]
            }),
        }],
    )
    .await?;
    assert_eq!(viewer_prev["valid"], false);
    assert!(
        viewer_prev.to_string().contains("missing_capability"),
        "{viewer_prev}"
    );

    // Deny `finance.attachments.create` on staff -> file upload refused, tabular rows still allowed!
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
    println!("ok  size bound + capability refusals");

    // 7. `finance.reconciliation.statement_line.create` proofs.
    println!("== 7. statement_line.create");
    // Succeeds on latest open statement (`stmt2_id`, 2026-01-12..=2026-01-15, closing 1340.00).
    let add_line_op = PlannedOperation {
        key: "finance.reconciliation.statement_line.create".into(),
        input: json!({
            "company_id": COMPANY,
            "statement_id": stmt2_id,
            "line_date": "2026-01-14",
            "description": "Edge-case adjustment credit",
            "reference": "ADJ-1",
            "amount": "60.00"
        }),
    };
    let add_prev = plan_preview(db, &plans, &mgr_auth, std::slice::from_ref(&add_line_op)).await?;
    assert_eq!(
        add_prev["valid"], true,
        "statement_line.create preview failed: {add_prev}"
    );
    assert_eq!(
        add_prev["results"][0]["preview"]["result"]["changes"]["new_line_count"],
        4
    );
    assert_money_eq(
        &add_prev["results"][0]["preview"]["result"]["changes"]["new_closing_balance"],
        "1400.00",
    );
    let add_done = plan_commit(db, &plans, &manager, &mgr_auth, &[add_line_op]).await?;
    assert_eq!(
        add_done["results"][0]["result"]["result"]["record"]["line_number"],
        4
    );
    assert_money_eq(
        &add_done["results"][0]["result"]["result"]["statement"]["closing_balance"],
        "1400.00",
    );

    // Identical unreferenced lines on the same rows-mode statement increment occurrence cleanly.
    for (expected_line_no, expected_closing) in [(5, "1395.00"), (6, "1390.00")] {
        let same_fee_op = PlannedOperation {
            key: "finance.reconciliation.statement_line.create".into(),
            input: json!({
                "company_id": COMPANY,
                "statement_id": stmt2_id,
                "line_date": "2026-01-14",
                "description": "Same-day bank fee",
                "amount": "-5.00"
            }),
        };
        let fee_done = plan_commit(db, &plans, &manager, &mgr_auth, &[same_fee_op]).await?;
        assert_eq!(
            fee_done["results"][0]["result"]["result"]["record"]["line_number"],
            expected_line_no
        );
        assert_money_eq(
            &fee_done["results"][0]["result"]["result"]["statement"]["closing_balance"],
            expected_closing,
        );
    }

    // Refuses file-backed statements (CSV and PDF) cleanly.
    for (label, file_stmt_id, line_date) in [
        ("CSV", csv_stmt_id, "2026-02-03"),
        ("PDF", pdf_stmt_id, "2026-04-03"),
    ] {
        let file_backed_prev = plan_preview(
            db,
            &plans,
            &mgr_auth,
            &[PlannedOperation {
                key: "finance.reconciliation.statement_line.create".into(),
                input: json!({
                    "company_id": COMPANY,
                    "statement_id": file_stmt_id,
                    "line_date": line_date,
                    "description": format!("Attempt on {label} file statement"),
                    "amount": "10.00"
                }),
            }],
        )
        .await?;
        assert_eq!(
            file_backed_prev["valid"], false,
            "{label} file-backed statement must refuse statement_line.create"
        );
        assert!(
            file_backed_prev
                .to_string()
                .contains("this statement came from a bank file; import a corrected file instead"),
            "{label} refusal mismatch: {file_backed_prev}"
        );
    }

    // Refuses duplicate `(date, amount, reference)` on statement_line.create.
    let dup_line_prev = plan_preview(
        db,
        &plans,
        &mgr_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement_line.create".into(),
            input: json!({
                "company_id": COMPANY,
                "statement_id": stmt2_id,
                "line_date": "2026-01-14",
                "description": "Duplicate ref",
                "reference": "adj-1",
                "amount": "60.00"
            }),
        }],
    )
    .await?;
    assert_eq!(dup_line_prev["valid"], false);
    assert!(
        dup_line_prev.to_string().contains("Duplicate"),
        "{dup_line_prev}"
    );

    // Refuses date outside statement period (2026-01-12..=2026-01-15).
    let out_of_range = plan_preview(
        db,
        &plans,
        &mgr_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement_line.create".into(),
            input: json!({
                "company_id": COMPANY,
                "statement_id": stmt2_id,
                "line_date": "2026-01-20",
                "description": "Too late",
                "amount": "10.00"
            }),
        }],
    )
    .await?;
    assert_eq!(out_of_range["valid"], false);
    assert!(
        out_of_range.to_string().contains("statement period"),
        "{out_of_range}"
    );

    // Refuses adding a line to `stmt1_id` because `stmt2_id` chains off its closing balance!
    let chained_refusal = plan_preview(
        db,
        &plans,
        &mgr_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement_line.create".into(),
            input: json!({
                "company_id": COMPANY,
                "statement_id": stmt1_id,
                "line_date": "2026-01-08",
                "description": "Would break chain",
                "amount": "10.00"
            }),
        }],
    )
    .await?;
    assert_eq!(chained_refusal["valid"], false);
    assert!(
        chained_refusal
            .to_string()
            .contains("later statement chains"),
        "{chained_refusal}"
    );

    // Refuses wrong company (`company2`) & viewer missing capability.
    let wrong_co_auth = AgentAuthority {
        authentication: auth.clone(),
        tenant: 1,
        user: 1,
        company: company2,
    };
    let wrong_co_prev = plan_preview(
        db,
        &plans,
        &wrong_co_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement_line.create".into(),
            input: json!({
                "company_id": company2,
                "statement_id": stmt2_id,
                "line_date": "2026-01-14",
                "description": "Wrong co",
                "amount": "10.00"
            }),
        }],
    )
    .await?;
    assert_eq!(wrong_co_prev["valid"], false);
    let viewer_line_prev = plan_preview(
        db,
        &plans,
        &viewer_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement_line.create".into(),
            input: json!({
                "company_id": COMPANY,
                "statement_id": stmt2_id,
                "line_date": "2026-01-14",
                "description": "No perm",
                "amount": "10.00"
            }),
        }],
    )
    .await?;
    assert_eq!(viewer_line_prev["valid"], false);

    // Other tenant cannot see statement.
    assert!(reconciliation
        .get_statement(db, &foreign, COMPANY, stmt2_id)
        .await
        .is_err());

    // Finalise a reconciliation through 2026-01-15 on `rows_bank` (balance 1390.00), then prove
    // `statement_line.create` and direct SQL UPDATE are both refused on finalised statements!
    ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 1, 15),
                description: "Reconcile rows bank".into(),
                reference: Some("REC-1".into()),
                lines: vec![
                    NewLine::debit(
                        gl_rows.id,
                        bilibi_finance_ledger::Money::parse(
                            "1390.00",
                            bilibi_finance_ledger::MinorUnits::new(2).unwrap(),
                        )?,
                    ),
                    NewLine::credit(
                        gl_income.id,
                        bilibi_finance_ledger::Money::parse(
                            "1390.00",
                            bilibi_finance_ledger::MinorUnits::new(2).unwrap(),
                        )?,
                    ),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let opened = reconciliation
        .open_reconciliation(
            db,
            &manager,
            COMPANY,
            rows_bank.id,
            &bilibi_finance_reconciliation::NewReconciliation {
                end_date: Some(date(2026, 1, 15)),
                statement_balance: "1390.00".into(),
            },
        )
        .await?;
    grants
        .set_direct(
            db,
            &admin,
            3,
            bilibi_finance_reconciliation::FINALISE_RECONCILIATIONS,
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    let _finalised = reconciliation
        .finalise_reconciliation(
            db,
            &staff,
            COMPANY,
            opened.id,
            Some("All lines verified for walkthrough"),
        )
        .await?;

    let finalised_prev = plan_preview(
        db,
        &plans,
        &mgr_auth,
        &[PlannedOperation {
            key: "finance.reconciliation.statement_line.create".into(),
            input: json!({
                "company_id": COMPANY,
                "statement_id": stmt2_id,
                "line_date": "2026-01-14",
                "description": "After finalisation",
                "amount": "5.00"
            }),
        }],
    )
    .await?;
    assert_eq!(finalised_prev["valid"], false);
    assert!(
        finalised_prev
            .to_string()
            .contains("finalised reconciliation"),
        "{finalised_prev}"
    );

    // Verify PostgreSQL triggers refuse direct UPDATE on a file-backed statement, standalone INSERT
    // onto a file-backed statement, UPDATE on a finalised statement, and immutable column changes.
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
                    "UPDATE finance_reconciliation_statements SET line_count = line_count + 1 WHERE id = $1",
                    &[&stmt2_id],
                )
                .await
                .is_err(),
            "DB trigger must refuse updating a finalised statement"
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
    println!("ok  statement_line.create + finalised/chained/company/perm/DB-trigger refusals");
    println!("\nALL RECONCILIATION STATEMENT IMPORT PROOFS PASSED");
    Ok(())
}
