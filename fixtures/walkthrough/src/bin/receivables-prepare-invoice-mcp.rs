//! Live MCP / agent_api proof for `finance.receivables.sales_order.invoice` and
//! `finance.receivables.sales_delivery.invoice` on a fresh disposable PostgreSQL database:
//! 1. Search discovery & `creates()` metadata (`in_import_picker() == false`).
//! 2. `sales_order.invoice` preview (non-persisting) + commit (`sales_order` & `quotation_id`
//!    links, lines/tax/totals), idempotent replay via `order_id`, and settled-delivery proof
//!    (delivery arrives after order invoice -> no handoff, no waiting row/count, sweep enqueues
//!    zero delivery jobs and writes nothing, manual delivery invoice refused under `delivery_id`).
//! 3. `sales_delivery.invoice` via `delivery_id` + refusal of `sales_order.invoice` when
//!    deliveries exist.
//! 4. Viewer, cross-tenant, and cross-company refusals.
//! 5. Discarding the direct order draft makes its delivery eligible again.
use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Handler, Registry, SearchOptions,
};
use bilibi_authz::{grants::Grants, SystemScope};
use bilibi_base::{
    events::{Event, Handoff, Subscriber, SUBSCRIBERS},
    schedule::{Schedule, EXECUTE as SCHED_EXEC, MANAGE as SCHED_MANAGE, PRINCIPAL as SCHED_USER},
};
use bilibi_database::Db;
use bilibi_finance_receivables::{DocumentQuery, Receivables};
use bilibi_finance_walkthrough_fixture::bank_numbers;
use bilibi_finance_walkthrough_fixture::{install, sign_in, without_step_up, COMPANY};
use bilibi_module_registry::Services;
use bilibi_queue::{Config as QueueConfig, Executor};
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio_postgres::Transaction;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

struct FixtureAuthority {
    authentication: Arc<Authentication>,
    tenant: i64,
    user: i64,
    company: Option<i64>,
}

impl PlanAuthority for FixtureAuthority {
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
                        self.company,
                        String::new(),
                    )
                    .await?,
                credential_binding: format!("prepare-invoice-mcp:{}:{}", self.tenant, self.user),
            })
        })
    }
}

fn authority(services: &Services, scope: &Scope) -> Outcome<FixtureAuthority> {
    Ok(FixtureAuthority {
        authentication: services.get::<Authentication>("base/tenancy.authentication")?,
        tenant: scope.tenant(),
        user: scope.user(),
        company: scope.chosen_company().map(|id| id.get()),
    })
}

fn subscriber(services: &Services, id: &str) -> Outcome<&'static Subscriber> {
    Ok(services
        .catalog()?
        .entries::<Subscriber>(SUBSCRIBERS)?
        .iter()
        .find(|e| e.id == id)
        .and_then(|e| e.get::<Subscriber>().ok())
        .ok_or_else(|| format!("missing subscriber {id}"))?)
}

async fn deliver(
    db: &mut Db,
    sub: &'static Subscriber,
    sys: &SystemScope,
    seq: i64,
    name: &str,
    key: &str,
    payload: Value,
) -> Outcome<Option<Handoff>> {
    let client = db.get_mut().await?;
    let event = Event {
        id: seq,
        tenant: 1,
        name: name.to_owned(),
        version: 1,
        subject: key.to_owned(),
        key: key.to_owned(),
        payload,
        recorded_at: "2026-03-15T10:00:00.000000Z".to_owned(),
        attempt: 1,
        cause: None,
    };
    let tx = (**client).transaction().await?;
    let changes = sub.handler.handle(&tx, sys, &event).await?;
    let handoff = sub.handler.handoff(&event, &changes);
    tx.commit().await?;
    Ok(handoff)
}

async fn run_order_sweep(
    pool: &bilibi_database_pool::Pool,
    db: &mut Db,
    services: &Services,
    admin: &Scope,
) -> Outcome<()> {
    let schedule = services.get::<Schedule>("base/schedule.store")?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let allow = Some(bilibi_authz::grants::Direct::Allow(
        bilibi_authz::Reach::All,
    ));
    for key in [SCHED_MANAGE, SCHED_EXEC] {
        grants
            .set_direct(db, admin, admin.user(), key, allow)
            .await?;
    }
    for key in [SCHED_EXEC, bilibi_tenancy::LIST] {
        grants
            .set_system(db, admin, SCHED_USER, key, Some(true))
            .await?;
    }
    {
        let client = db.get_mut().await?;
        let claimed = schedule
            .run_now(
                client,
                admin,
                "finance/receivables-order-invoices",
                jiff::Timestamp::now(),
            )
            .await?;
        assert!(claimed.is_ok(), "schedule run_now failed: {claimed:?}");
    }
    let cfg = QueueConfig {
        concurrency: 2,
        poll_interval: Duration::from_millis(25),
        lease_seconds: 30,
        max_runtime: Duration::from_secs(30),
    };
    let executor = Executor::from_services(services, pool, cfg)?;
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(executor.run(shutdown));
    let done = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let c = db.get().await?;
            let sweep_done: i64 = c
                .query_one(
                    "SELECT count(*) FROM base_queue_jobs WHERE tenant_id=1 \
                     AND worker_id='finance/receivables-order-invoices' AND state='completed'",
                    &[],
                )
                .await?
                .get(0);
            let active: i64 = c
                .query_one(
                    "SELECT count(*) FROM base_queue_jobs \
                     WHERE state IN ('available','scheduled','executing','retryable')",
                    &[],
                )
                .await?
                .get(0);
            if sweep_done >= 1 && active == 0 {
                return Ok::<_, bilibi_database::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    let _ = stop.send(true);
    worker.await??;
    done??;
    Ok(())
}

fn decimal(v: &Value) -> Decimal {
    v.as_str()
        .expect("decimal string")
        .parse()
        .expect("valid decimal")
}

async fn preview_one(
    plans: &Plans,
    db: &mut Db,
    auth: &FixtureAuthority,
    key: &str,
    input: Value,
) -> Outcome<Value> {
    Ok(plans
        .preview(
            db,
            auth,
            &[PlannedOperation {
                key: key.into(),
                input,
            }],
        )
        .await?)
}

async fn count_documents(db: &Db, ar: &Receivables, scope: &Scope) -> Outcome<usize> {
    Ok(ar
        .list_documents(db, scope, COMPANY, &DocumentQuery::default())
        .await?
        .len())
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
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:43198".into());
    let app = bilibi_web::App::new(&pool, &origin)?;
    let services = &app.services;
    without_step_up(services)?;

    let installed = install(db, services).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let manager = sign_in(db, services, 1, 1).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let other_tenant_manager = sign_in(db, services, 2, 5).await?;
    let ar = services.get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;

    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .expect("walkthrough account")
            .id
    };

    ar.configure(
        db,
        &manager,
        COMPANY,
        &json!({
            "receivable_account_id": account("1100"),
            "income_account_id": account("4000"),
            "invoice_layout": {"bank_details": bank_numbers::INVOICE_TEXT},
        }),
    )
    .await?;
    ar.create_series(
        db,
        &manager,
        COMPANY,
        &json!({"code":"INV","name":"Sales invoices","kind":"invoice","prefix":"SI-","number_width":4}),
    )
    .await?;
    let tax = ar
        .create_tax_code(
            db,
            &manager,
            COMPANY,
            &json!({"code":"SST6","name":"Sales tax 6%","rate":"6","account_id":account("2100")}),
        )
        .await?;

    let grants = services.get::<Grants>("base/authz.grants")?;
    for key in [
        "admin.company.view",
        "admin.company.update",
        "admin.person.view",
    ] {
        grants
            .set_direct(
                db,
                &admin,
                manager.user(),
                key,
                Some(bilibi_authz::grants::Direct::Allow(
                    bilibi_authz::Reach::All,
                )),
            )
            .await?;
    }

    // 1. Discovery & `creates` contract checks (every create/open Finance write declares creates() AND stays out of bulk CSV import picker).
    for (op_key, expected_kind) in [
        (
            "finance.receivables.sales_order.invoice",
            "finance.receivables.document",
        ),
        (
            "finance.receivables.sales_delivery.invoice",
            "finance.receivables.document",
        ),
        (
            "finance.receivables.sales_return.credit",
            "finance.receivables.document",
        ),
        (
            "finance.receivables.series.create",
            "finance.receivables.series",
        ),
        (
            "finance.receivables.tax_code.create",
            "finance.receivables.tax_code",
        ),
        (
            "finance.receivables.customer.create",
            "finance.receivables.customer",
        ),
        (
            "finance.receivables.draft.create",
            "finance.receivables.document",
        ),
        (
            "finance.receivables.payment.record",
            "finance.receivables.payment",
        ),
        (
            "finance.receivables.write_off.submit",
            "finance.receivables.write_off",
        ),
        (
            "finance.receivables.cash_discount.create",
            "finance.receivables.cash_discount_term",
        ),
        (
            "finance.receivables.prepayment.record",
            "finance.receivables.prepayment",
        ),
        ("finance.ledger.account.create", "finance.ledger.account"),
        (
            "finance.ledger.account_group.create",
            "finance.ledger.account",
        ),
        ("finance.ledger.journal.submit", "finance.ledger.journal"),
        (
            "finance.ledger.opening_balances.submit",
            "finance.ledger.journal",
        ),
        (
            "finance.ledger.fiscal_year.open",
            "finance.ledger.fiscal_year",
        ),
        (
            "finance.ledger.dimension.create",
            "finance.ledger.dimension",
        ),
        (
            "finance.ledger.dimension.value.create",
            "finance.ledger.dimension_value",
        ),
        (
            "finance.ledger.dimension.rule.create",
            "finance.ledger.dimension_rule",
        ),
        (
            "finance.ledger.exchange_rate.type.create",
            "finance.ledger.exchange_rate_type",
        ),
        (
            "finance.ledger.exchange_rate.record",
            "finance.ledger.exchange_rate",
        ),
        ("finance.payables.vendor.create", "finance.payables.vendor"),
        (
            "finance.payables.tax_code.create",
            "finance.payables.tax_code",
        ),
        ("finance.payables.bill.create", "finance.payables.document"),
        (
            "finance.payables.debit_note.create",
            "finance.payables.document",
        ),
        (
            "finance.payables.payment.submit",
            "finance.payables.payment_request",
        ),
        (
            "finance.payables.payment_batch.create",
            "finance.payables.payment_batch",
        ),
        (
            "finance.payables.prepayment.record",
            "finance.payables.prepayment",
        ),
        (
            "finance.reconciliation.bank_account.create",
            "finance.reconciliation.bank_account",
        ),
        (
            "finance.reconciliation.match.create",
            "finance.reconciliation.match",
        ),
        (
            "finance.reconciliation.reconciliation.open",
            "finance.reconciliation.reconciliation",
        ),
        (
            "finance.consolidation.group.create",
            "finance.consolidation.group",
        ),
        ("finance.sst.return.prepare", "finance.sst.return"),
        ("finance.sst.adjustment.add", "finance.sst.adjustment"),
        (
            "finance.fixed_assets.asset.acquire",
            "finance.fixed_assets.asset",
        ),
    ] {
        let registered = registry
            .operations
            .get(op_key)
            .ok_or_else(|| format!("missing operation {op_key}"))?;
        let Handler::SafeWrite(handler) = registered.definition.handler else {
            return Err(format!("{op_key} must be SafeWrite").into());
        };
        let created = handler
            .creates()
            .ok_or_else(|| format!("{op_key} must declare creates()"))?;
        assert_eq!(created.kind, expected_kind, "{op_key} kind mismatch");
        assert_eq!(
            created.id_pointer, "/record/id",
            "{op_key} id_pointer mismatch"
        );
        assert!(
            !handler.in_import_picker(),
            "{op_key} must not appear in CSV import picker"
        );
    }
    for op_key in [
        "finance.ledger.book.open",
        "finance.fixed_assets.category.save",
    ] {
        let registered = registry
            .operations
            .get(op_key)
            .ok_or_else(|| format!("missing operation {op_key}"))?;
        let Handler::SafeWrite(handler) = registered.definition.handler else {
            return Err(format!("{op_key} must be SafeWrite").into());
        };
        assert!(
            handler.creates().is_none(),
            "{op_key} must NOT declare creates()"
        );
    }
    let found = {
        let client = db.get().await?;
        registry
            .search(
                &**client,
                &manager,
                "prepare invoice sales order",
                SearchOptions {
                    limit: 20,
                    ..SearchOptions::default()
                },
            )
            .await?
    };
    let found_keys: Vec<&str> = found.iter().filter_map(|o| o["key"].as_str()).collect();
    assert!(
        found_keys.contains(&"finance.receivables.sales_order.invoice"),
        "search must find sales_order.invoice, got {found_keys:?}"
    );
    assert!(
        found_keys.contains(&"finance.receivables.sales_delivery.invoice"),
        "search must find sales_delivery.invoice, got {found_keys:?}"
    );

    let customer_party_id: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT id FROM companies WHERE tenant_id=1 AND code='company_010'",
            &[],
        )
        .await?
        .get(0);
    let other_company_id: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT id FROM companies WHERE tenant_id=1 AND id <> $1 AND deleted_at IS NULL ORDER BY id LIMIT 1",
            &[&COMPANY],
        )
        .await?
        .get(0);

    let orders_sub = subscriber(services, "finance/receivables.sales_orders")?;
    let deliveries_sub = subscriber(services, "finance/receivables.sales_deliveries")?;
    let sys = {
        let client = db.get().await?;
        SystemScope::rehydrate(&**client, 1, Some("domain-events")).await?
    };

    // 2. Direct sales-order invoicing via MCP plan preview + commit (order 4001, linked to quotation 901).
    let order_4001 = |part_index: i32, line: Value| {
        json!({
            "company_id": COMPANY, "order_id": 4001, "order_number": "SO-DIRECT-001",
            "revision": 1, "order_status": "confirmed", "quotation_id": 901,
            "customer_kind": "company", "customer_id": customer_party_id,
            "currency_code": "MYR", "subtotal": "250.00", "tax_total": "12.00", "total": "262.00",
            "part_index": part_index, "part_count": 2, "lines": [line]
        })
    };
    let line1 = json!({
        "line_number": 1, "product_id": null, "description": "Implementation milestone",
        "quantity": "2", "unit_price": "100.00", "tax_code": "SST6", "tax_rate": "6",
        "subtotal": "200.00", "tax_total": "12.00", "total": "212.00"
    });
    let line2 = json!({
        "line_number": 2, "product_id": null, "description": "Zero-rated onboarding",
        "quantity": "1", "unit_price": "50.00", "tax_code": null, "tax_rate": "0",
        "subtotal": "50.00", "tax_total": "0.00", "total": "50.00"
    });
    deliver(
        db,
        orders_sub,
        &sys,
        1,
        "commerce/sales.order_confirmed",
        "so:4001:r1:p1",
        order_4001(1, line1),
    )
    .await?;
    deliver(
        db,
        orders_sub,
        &sys,
        2,
        "commerce/sales.order_confirmed",
        "so:4001:r1:p2",
        order_4001(2, line2),
    )
    .await?;

    let listed_orders = registry
        .read(
            db,
            &manager,
            "finance.receivables.sales_order.list",
            &json!({"company_id": COMPANY}),
        )
        .await?;
    let order_row = &listed_orders["result"]["records"][0];
    let sales_order_row_id = order_row["id"].as_i64().expect("sales_order row id");
    assert_eq!(order_row["order_id"], 4001);
    assert_eq!(order_row["order_number"], "SO-DIRECT-001");
    assert_eq!(order_row["quotation_id"], 901);
    assert_eq!(order_row["currency_code"], "MYR");

    let mgr_auth = authority(services, &manager)?;
    let order_ops = [PlannedOperation {
        key: "finance.receivables.sales_order.invoice".into(),
        input: json!({"company_id": COMPANY, "sales_order_id": sales_order_row_id}),
    }];
    let bank_readers = bank_numbers::readers(db, &manager).await?;
    bank_numbers::setup_review(
        db,
        services,
        &manager,
        &order_ops[0].key,
        &order_ops[0].input,
        &bank_readers,
    )
    .await?;
    let preview = plans.preview(db, &mgr_auth, &order_ops).await?;
    assert_eq!(preview["valid"], true, "preview must be valid: {preview}");
    assert_eq!(
        count_documents(db, &ar, &manager).await?,
        0,
        "preview must NOT persist a draft invoice"
    );

    let committed = plans.commit(db, &manager, &mgr_auth, &order_ops).await?;
    assert_eq!(
        committed["results"][0]["created"]["kind"],
        "finance.receivables.document"
    );
    assert_eq!(
        committed["results"][0]["created"]["id_pointer"],
        "/record/id"
    );
    let order_doc = &committed["results"][0]["result"]["result"]["record"];
    let order_doc_id = order_doc["id"].as_i64().expect("draft document id");
    assert_eq!(order_doc["status"], "draft");
    assert_eq!(order_doc["kind"], "invoice");
    assert_eq!(decimal(&order_doc["subtotal"]), Decimal::new(25000, 2));
    assert_eq!(decimal(&order_doc["tax_total"]), Decimal::new(1200, 2));
    assert_eq!(decimal(&order_doc["total"]), Decimal::new(26200, 2));
    assert_eq!(order_doc["lines"].as_array().unwrap().len(), 2);
    assert_eq!(order_doc["lines"][0]["tax_code_id"], tax.id);
    assert!(order_doc["lines"][1]["tax_code_id"].is_null());
    assert_eq!(order_doc["sales_order"]["id"], sales_order_row_id);
    assert_eq!(order_doc["sales_order"]["order_id"], 4001);
    assert_eq!(order_doc["sales_order"]["order_number"], "SO-DIRECT-001");
    assert_eq!(order_doc["sales_order"]["quotation_id"], 901);
    assert_eq!(order_doc["sales_order"]["document_id"], order_doc_id);
    assert_eq!(
        committed["results"][0]["result"]["result"]["path"],
        format!("/finance/receivables/invoices/{order_doc_id}")
    );
    assert_eq!(count_documents(db, &ar, &manager).await?, 1);

    // Re-calling on already-invoiced order (using Commerce `order_id` too) is idempotent.
    let replay_ops = [PlannedOperation {
        key: "finance.receivables.sales_order.invoice".into(),
        input: json!({"company_id": COMPANY, "order_id": 4001}),
    }];
    let replay_preview = plans.preview(db, &mgr_auth, &replay_ops).await?;
    assert_eq!(replay_preview["valid"], true);
    let replayed = plans.commit(db, &manager, &mgr_auth, &replay_ops).await?;
    assert_eq!(
        replayed["results"][0]["result"]["result"]["record"]["id"],
        order_doc_id
    );
    assert_eq!(
        count_documents(db, &ar, &manager).await?,
        1,
        "replaying sales_order.invoice must not duplicate the draft"
    );

    // A later delivery for order 4001 MUST NOT hand off, appear waiting, be queued by the sweep,
    // or create a second invoice while order 4001 has an active invoice.
    let settled_handoff = deliver(
        db,
        deliveries_sub,
        &sys,
        3,
        "commerce/sales.delivery_delivered",
        "do:5001:r1:p1",
        json!({
            "company_id": COMPANY,
            "delivery_id": 5001,
            "delivery_number": "DO-AFTER-ORDER-INV",
            "revision": 1,
            "status": "delivered",
            "order_id": 4001,
            "order_number": "SO-DIRECT-001",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "order_line_number": 1,
                "product_id": null,
                "ordered_quantity": "2",
                "quantity": "2"
            }]
        }),
    )
    .await?;
    assert!(
        settled_handoff.is_none(),
        "settled delivery must not hand off a job"
    );
    let wait_query = json!({"company_id": COMPANY, "page": 1});
    let waiting = registry
        .read(
            db,
            &manager,
            "finance.receivables.sales_delivery.page",
            &wait_query,
        )
        .await?;
    assert_eq!(waiting["result"]["total"], 0);
    assert!(waiting["result"]["records"].as_array().unwrap().is_empty());

    run_order_sweep(&pool, db, services, &admin).await?;
    {
        let c = db.get().await?;
        let jobs: i64 = c
            .query_one(
                "SELECT count(*) FROM base_queue_jobs \
                 WHERE tenant_id=1 AND worker_id='finance/receivables-invoice-delivery'",
                &[],
            )
            .await?
            .get(0);
        assert_eq!(
            jobs, 0,
            "sweep must not enqueue a delivery job for a directly invoiced order"
        );
        let row = c
            .query_one(
                "SELECT job_id, attempted_at::text, waiting_reason FROM finance_receivables_sales_deliveries \
                 WHERE tenant_id=1 AND company_id=$1 AND delivery_id=5001",
                &[&COMPANY],
            )
            .await?;
        assert!(row.get::<_, Option<i64>>(0).is_none());
        assert!(row.get::<_, Option<String>>(1).is_none());
        assert_eq!(row.get::<_, String>(2), "");
    }
    let waiting = registry
        .read(
            db,
            &manager,
            "finance.receivables.sales_delivery.page",
            &wait_query,
        )
        .await?;
    assert_eq!(waiting["result"]["total"], 0);
    assert!(waiting["result"]["records"].as_array().unwrap().is_empty());

    let dup_del_preview = preview_one(
        &plans,
        db,
        &mgr_auth,
        "finance.receivables.sales_delivery.invoice",
        json!({"company_id": COMPANY, "delivery_id": 5001}),
    )
    .await?;
    assert_eq!(
        dup_del_preview["valid"], false,
        "delivery invoicing must refuse an order already invoiced directly: {dup_del_preview}"
    );
    assert!(
        dup_del_preview["results"][0]["error"]["fields"]["delivery_id"]
            .to_string()
            .contains("already has an invoice"),
        "expected refusal under delivery_id, got {dup_del_preview}"
    );

    // 3. Delivery-based invoicing via Commerce `delivery_id` + mutual exclusion on sales_order.invoice.
    deliver(
        db,
        orders_sub,
        &sys,
        4,
        "commerce/sales.order_confirmed",
        "so:4002:r1:p1",
        json!({
            "company_id": COMPANY,
            "order_id": 4002,
            "order_number": "SO-DELIV-002",
            "revision": 1,
            "order_status": "confirmed",
            "quotation_id": 902,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "product_id": null,
                "description": "Delivered hardware",
                "quantity": "4",
                "unit_price": "75.00",
                "tax_code": "SST6",
                "tax_rate": "6"
            }]
        }),
    )
    .await?;
    deliver(
        db,
        deliveries_sub,
        &sys,
        5,
        "commerce/sales.delivery_delivered",
        "do:5002:r1:p1",
        json!({
            "company_id": COMPANY,
            "delivery_id": 5002,
            "delivery_number": "DO-DELIV-002",
            "revision": 1,
            "status": "delivered",
            "order_id": 4002,
            "order_number": "SO-DELIV-002",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "reference": "AWB-902",
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "order_line_number": 1,
                "product_id": null,
                "ordered_quantity": "4",
                "quantity": "4"
            }]
        }),
    )
    .await?;

    // Order 4002 has an uninvoiced delivery -> sales_order.invoice preview succeeds (not blocked by delivery-first).
    let order_with_uninv_del_preview = preview_one(
        &plans,
        db,
        &mgr_auth,
        "finance.receivables.sales_order.invoice",
        json!({"company_id": COMPANY, "order_id": 4002}),
    )
    .await?;
    assert_eq!(
        order_with_uninv_del_preview["valid"], true,
        "sales_order.invoice must allow confirmed order with uninvoiced delivery: {order_with_uninv_del_preview}"
    );
    assert_eq!(
        count_documents(db, &ar, &manager).await?,
        1,
        "preview must NOT persist a draft"
    );

    // Prepare draft from delivery 5002 using Commerce `delivery_id`.
    let del_ops = [PlannedOperation {
        key: "finance.receivables.sales_delivery.invoice".into(),
        input: json!({"company_id": COMPANY, "delivery_id": 5002}),
    }];
    bank_numbers::setup_review(
        db,
        services,
        &manager,
        &del_ops[0].key,
        &del_ops[0].input,
        &bank_readers,
    )
    .await?;
    let del_preview = plans.preview(db, &mgr_auth, &del_ops).await?;
    assert_eq!(
        del_preview["valid"], true,
        "delivery preview must succeed: {del_preview}"
    );
    assert_eq!(
        count_documents(db, &ar, &manager).await?,
        1,
        "delivery preview must NOT persist a draft"
    );

    let del_committed = plans.commit(db, &manager, &mgr_auth, &del_ops).await?;
    assert_eq!(
        del_committed["results"][0]["created"]["kind"],
        "finance.receivables.document"
    );
    let del_doc = &del_committed["results"][0]["result"]["result"]["record"];
    let del_doc_id = del_doc["id"].as_i64().expect("delivery draft id");
    assert_eq!(del_doc["status"], "draft");
    assert_eq!(decimal(&del_doc["subtotal"]), Decimal::new(30000, 2));
    assert_eq!(decimal(&del_doc["tax_total"]), Decimal::new(1800, 2));
    assert_eq!(decimal(&del_doc["total"]), Decimal::new(31800, 2));
    assert_eq!(del_doc["sales_delivery"]["delivery_id"], 5002);
    assert_eq!(del_doc["sales_delivery"]["delivery_number"], "DO-DELIV-002");
    assert_eq!(del_doc["sales_delivery"]["order_id"], 4002);
    assert_eq!(del_doc["sales_delivery"]["order_number"], "SO-DELIV-002");
    assert_eq!(del_doc["sales_delivery"]["quotation_id"], 902);
    assert_eq!(del_doc["sales_delivery"]["document_id"], del_doc_id);
    assert_eq!(count_documents(db, &ar, &manager).await?, 2);

    // Re-calling delivery invoice is idempotent.
    let del_replay = plans.commit(db, &manager, &mgr_auth, &del_ops).await?;
    assert_eq!(
        del_replay["results"][0]["result"]["result"]["record"]["id"],
        del_doc_id
    );
    assert_eq!(count_documents(db, &ar, &manager).await?, 2);

    // Once delivery 5002 has an active invoice, sales_order.invoice MUST refuse and direct to sales_delivery.invoice.
    let order_with_del_preview = preview_one(
        &plans,
        db,
        &mgr_auth,
        "finance.receivables.sales_order.invoice",
        json!({"company_id": COMPANY, "order_id": 4002}),
    )
    .await?;
    assert_eq!(
        order_with_del_preview["valid"], false,
        "sales_order.invoice must refuse order with an invoiced delivery: {order_with_del_preview}"
    );
    assert!(
        order_with_del_preview
            .to_string()
            .contains("finance.receivables.sales_delivery.invoice"),
        "expected refusal pointing to sales_delivery.invoice, got {order_with_del_preview}"
    );

    // 3b. Order 4003 already has a recorded uninvoiced delivery -> sales_order.invoice succeeds and settles the delivery.
    deliver(
        db,
        orders_sub,
        &sys,
        6,
        "commerce/sales.order_confirmed",
        "so:4003:r1:p1",
        json!({
            "company_id": COMPANY,
            "order_id": 4003,
            "order_number": "SO-TOGETHER-003",
            "revision": 1,
            "order_status": "confirmed",
            "quotation_id": 903,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "product_id": null,
                "description": "Same-day bundle",
                "quantity": "3",
                "unit_price": "40.00",
                "tax_code": "SST6",
                "tax_rate": "6"
            }]
        }),
    )
    .await?;
    deliver(
        db,
        deliveries_sub,
        &sys,
        7,
        "commerce/sales.delivery_delivered",
        "do:5003:r1:p1",
        json!({
            "company_id": COMPANY,
            "delivery_id": 5003,
            "delivery_number": "DO-TOGETHER-003",
            "revision": 1,
            "status": "delivered",
            "order_id": 4003,
            "order_number": "SO-TOGETHER-003",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "order_line_number": 1,
                "product_id": null,
                "ordered_quantity": "3",
                "quantity": "3"
            }]
        }),
    )
    .await?;
    let waiting_5003 = registry
        .read(
            db,
            &manager,
            "finance.receivables.sales_delivery.page",
            &wait_query,
        )
        .await?;
    assert_eq!(waiting_5003["result"]["total"], 1);
    assert_eq!(waiting_5003["result"]["records"][0]["delivery_id"], 5003);

    let order_4003_ops = [PlannedOperation {
        key: "finance.receivables.sales_order.invoice".into(),
        input: json!({"company_id": COMPANY, "order_id": 4003}),
    }];
    let order_4003_commit = plans
        .commit(db, &manager, &mgr_auth, &order_4003_ops)
        .await?;
    let order_4003_doc = &order_4003_commit["results"][0]["result"]["result"]["record"];
    assert_eq!(order_4003_doc["sales_order"]["order_id"], 4003);
    assert_eq!(order_4003_doc["sales_order"]["quotation_id"], 903);
    assert_eq!(decimal(&order_4003_doc["subtotal"]), Decimal::new(12000, 2));
    assert_eq!(decimal(&order_4003_doc["tax_total"]), Decimal::new(720, 2));
    assert_eq!(count_documents(db, &ar, &manager).await?, 3);

    {
        let c = db.get().await?;
        let waiting_reason: String = c
            .query_one(
                "SELECT waiting_reason FROM finance_receivables_sales_deliveries \
                 WHERE tenant_id=1 AND company_id=$1 AND delivery_id=5003",
                &[&COMPANY],
            )
            .await?
            .get(0);
        assert_eq!(
            waiting_reason, "",
            "invoicing the order must clear waiting_reason on uninvoiced deliveries"
        );
    }
    let waiting_after_4003 = registry
        .read(
            db,
            &manager,
            "finance.receivables.sales_delivery.page",
            &wait_query,
        )
        .await?;
    assert_eq!(waiting_after_4003["result"]["total"], 0);
    run_order_sweep(&pool, db, services, &admin).await?;
    {
        let c = db.get().await?;
        let jobs: i64 = c
            .query_one(
                "SELECT count(*) FROM base_queue_jobs \
                 WHERE tenant_id=1 AND worker_id='finance/receivables-invoice-delivery'",
                &[],
            )
            .await?
            .get(0);
        assert_eq!(
            jobs, 0,
            "sweep must not enqueue delivery 5003 after order invoice"
        );
    }
    let dup_5003 = preview_one(
        &plans,
        db,
        &mgr_auth,
        "finance.receivables.sales_delivery.invoice",
        json!({"company_id": COMPANY, "delivery_id": 5003}),
    )
    .await?;
    assert_eq!(dup_5003["valid"], false);

    // 4. Unauthorized, cross-company, and cross-tenant refusals.
    let viewer_auth = authority(services, &viewer)?;
    let other_tenant_auth = authority(services, &other_tenant_manager)?;
    for (label, auth, target_company) in [
        ("viewer", &viewer_auth, COMPANY),
        ("cross-tenant", &other_tenant_auth, COMPANY),
        ("cross-company", &mgr_auth, other_company_id),
    ] {
        for (key, input) in [
            (
                "finance.receivables.sales_order.invoice",
                json!({"company_id": target_company, "order_id": 4001}),
            ),
            (
                "finance.receivables.sales_delivery.invoice",
                json!({"company_id": target_company, "delivery_id": 5002}),
            ),
        ] {
            let refused = preview_one(&plans, db, auth, key, input).await?;
            assert_eq!(
                refused["valid"], false,
                "{label} must be refused on {key}: {refused}"
            );
        }
    }

    // 5. Discarding the direct order draft makes its delivery eligible again.
    ar.discard_draft(db, &manager, COMPANY, order_doc_id)
        .await?;
    let after_discard = registry
        .read(
            db,
            &manager,
            "finance.receivables.sales_delivery.page",
            &wait_query,
        )
        .await?;
    assert_eq!(after_discard["result"]["total"], 1);
    assert_eq!(after_discard["result"]["records"][0]["delivery_id"], 5001);
    let post_discard = preview_one(
        &plans,
        db,
        &mgr_auth,
        "finance.receivables.sales_delivery.invoice",
        json!({"company_id": COMPANY, "delivery_id": 5001}),
    )
    .await?;
    assert_eq!(
        post_discard["valid"], true,
        "delivery must be eligible after discard: {post_discard}"
    );

    // 6. Bug 3 live commit `created` proof + Bug 4 actionable delivery/order ID & BookNotOpen/NotConfigured errors.
    let tax_ops = [PlannedOperation {
        key: "finance.receivables.tax_code.create".into(),
        input: json!({
            "company_id": COMPANY,
            "code": "ZERO0",
            "name": "Zero rated 0%",
            "rate": "0",
            "account_id": account("2100")
        }),
    }];
    let tax_committed = plans.commit(db, &manager, &mgr_auth, &tax_ops).await?;
    assert_eq!(
        tax_committed["results"][0]["created"]["kind"],
        "finance.receivables.tax_code"
    );
    assert_eq!(
        tax_committed["results"][0]["created"]["id_pointer"],
        "/record/id"
    );
    assert!(
        tax_committed["results"][0]["result"]["result"]["record"]["id"]
            .as_i64()
            .is_some_and(|n| n > 0),
        "committed tax_code must expose id at /record/id: {tax_committed}"
    );

    // Cross-ID hints: passing Commerce delivery_id 5002 as sales_delivery_id must name the Finance sales_delivery_id and list op.
    let del_row_id = del_doc["sales_delivery"]["id"]
        .as_i64()
        .expect("finance sales_delivery row id");
    let wrong_del_field = preview_one(
        &plans,
        db,
        &mgr_auth,
        "finance.receivables.sales_delivery.invoice",
        json!({"company_id": COMPANY, "sales_delivery_id": 5002}),
    )
    .await?;
    let wrong_del_msg =
        wrong_del_field["results"][0]["error"]["fields"]["sales_delivery_id"].to_string();
    assert!(
        wrong_del_msg.contains(&format!("Finance sales_delivery_id {del_row_id}"))
            && wrong_del_msg.contains("delivery_id: 5002")
            && wrong_del_msg.contains("finance.receivables.sales_delivery.list"),
        "expected cross-ID hint for sales_delivery_id, got {wrong_del_field}"
    );

    let wrong_commerce_del = preview_one(
        &plans,
        db,
        &mgr_auth,
        "finance.receivables.sales_delivery.invoice",
        json!({"company_id": COMPANY, "delivery_id": del_row_id}),
    )
    .await?;
    let wrong_commerce_del_msg =
        wrong_commerce_del["results"][0]["error"]["fields"]["delivery_id"].to_string();
    assert!(
        wrong_commerce_del_msg.contains("Commerce delivery_id 5002")
            && wrong_commerce_del_msg.contains("finance.receivables.sales_delivery.list"),
        "expected reverse cross-ID hint for delivery_id, got {wrong_commerce_del}"
    );

    let wrong_order_field = preview_one(
        &plans,
        db,
        &mgr_auth,
        "finance.receivables.sales_order.invoice",
        json!({"company_id": COMPANY, "sales_order_id": 4001}),
    )
    .await?;
    let wrong_order_msg =
        wrong_order_field["results"][0]["error"]["fields"]["sales_order_id"].to_string();
    assert!(
        wrong_order_msg.contains(&format!("Finance sales_order_id {sales_order_row_id}"))
            && wrong_order_msg.contains("order_id: 4001")
            && wrong_order_msg.contains("finance.receivables.sales_order.list"),
        "expected cross-ID hint for sales_order_id, got {wrong_order_field}"
    );

    let missing_del = preview_one(
        &plans,
        db,
        &mgr_auth,
        "finance.receivables.sales_delivery.invoice",
        json!({"company_id": COMPANY, "sales_delivery_id": 999_999}),
    )
    .await?;
    assert!(
        missing_del["results"][0]["error"]["fields"]["sales_delivery_id"]
            .to_string()
            .contains("finance.receivables.sales_delivery.list"),
        "missing delivery error must name sales_delivery.list: {missing_del}"
    );

    // BookNotOpen & NotConfigured actionable errors (using admin on `other_company_id`, which has no open book yet).
    let admin_auth = authority(services, &admin)?;
    let unopened_ar = preview_one(
        &plans,
        db,
        &admin_auth,
        "finance.receivables.draft.create",
        json!({
            "company_id": other_company_id,
            "kind": "invoice",
            "customer_id": 1,
            "series_id": 1,
            "issue_date": "2026-03-10",
            "lines": []
        }),
    )
    .await?;
    let unopened_ar_msg = unopened_ar["results"][0]["error"]["fields"]["base"].to_string();
    assert!(
        unopened_ar_msg.contains("finance.receivables.invoicing.readiness")
            && unopened_ar_msg.contains("finance.ledger.book.open"),
        "Receivables BookNotOpen must point to readiness + book.open, got {unopened_ar}"
    );

    let unopened_fy = preview_one(
        &plans,
        db,
        &admin_auth,
        "finance.ledger.fiscal_year.open",
        json!({"company_id": other_company_id, "start_date": "2026-01-01"}),
    )
    .await?;
    let unopened_fy_msg = unopened_fy["results"][0]["error"]["fields"]["base"].to_string();
    assert!(
        unopened_fy_msg.contains("book is not open")
            && unopened_fy_msg.contains("finance.ledger.book.open"),
        "Ledger BookNotOpen must keep 'book is not open' and name book.open, got {unopened_fy}"
    );

    // Open book on `other_company_id` without configuring Receivables -> NotConfigured must point to readiness + setup.configure.
    let open_book_ops = [PlannedOperation {
        key: "finance.ledger.book.open".into(),
        input: json!({"company_id": other_company_id, "currency_code": "MYR", "minor_units": 2}),
    }];
    plans
        .commit(db, &admin, &admin_auth, &open_book_ops)
        .await?;
    let unconfigured_ar = preview_one(
        &plans,
        db,
        &admin_auth,
        "finance.receivables.draft.create",
        json!({
            "company_id": other_company_id,
            "kind": "invoice",
            "customer_id": 1,
            "series_id": 1,
            "issue_date": "2026-03-10",
            "lines": []
        }),
    )
    .await?;
    let unconfigured_ar_msg = unconfigured_ar["results"][0]["error"]["fields"]["base"].to_string();
    assert!(
        unconfigured_ar_msg.contains("finance.receivables.invoicing.readiness")
            && unconfigured_ar_msg.contains("finance.receivables.setup.configure"),
        "Receivables NotConfigured must point to readiness + setup.configure, got {unconfigured_ar}"
    );

    // 7. Discarding the delivery draft on order 4002 makes order 4002 eligible for sales_order.invoice.
    ar.discard_draft(db, &manager, COMPANY, del_doc_id).await?;
    let after_del_discard = preview_one(
        &plans,
        db,
        &mgr_auth,
        "finance.receivables.sales_order.invoice",
        json!({"company_id": COMPANY, "order_id": 4002}),
    )
    .await?;
    assert_eq!(
        after_del_discard["valid"], true,
        "discarding delivery draft must allow sales_order.invoice on order 4002: {after_del_discard}"
    );

    println!("PASS MCP sales_order.invoice & sales_delivery.invoice preview/commit, creates() metadata, cross-ID hints, BookNotOpen/NotConfigured guidance, source links, mutual exclusion, settled sweep, discard fallback, replay, and authorization proved live");
    Ok(())
}
