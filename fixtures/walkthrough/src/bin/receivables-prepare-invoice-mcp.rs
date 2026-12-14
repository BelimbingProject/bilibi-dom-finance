//! Live MCP / agent_api proof for preparing invoices from sales orders and deliveries
//! (`finance.receivables.sales_order.invoice` and `finance.receivables.sales_delivery.invoice`).
//!
//! Runs standalone on a fresh disposable PostgreSQL database without Commerce mounted:
//! 1. Discovery & `creates`: verifies both operations are discoverable via search for
//!    "prepare invoice sales order delivery" and declare `creates` (`finance.receivables.document`
//!    at `/record/id`) with `in_import_picker() == false`.
//! 2. `finance.receivables.sales_order.invoice` (preview + commit):
//!    - Preview returns review with totals/lines and writes ZERO rows to the database.
//!    - Commit creates the draft linked via `sales_order` (preserving `order_id`,
//!      `order_number`, `quotation_id`, `currency_code`), lines, tax, and totals, and
//!      emits `created` metadata.
//!    - Re-calling on the already-invoiced order is idempotent (returns the same draft,
//!      creates no duplicate).
//!    - Calling `finance.receivables.sales_delivery.invoice` on a delivery whose parent
//!      order was already invoiced directly is refused cleanly (no double-invoicing).
//! 3. `finance.receivables.sales_delivery.invoice` (preview + commit via `delivery_id`):
//!    - Calling `finance.receivables.sales_order.invoice` on an order that already has
//!      a delivery is refused cleanly, directing the caller to `sales_delivery.invoice`.
//!    - Preview via Commerce `delivery_id` writes ZERO rows to the database.
//!    - Commit creates the draft and returns `record.sales_delivery` populated with
//!      `delivery_id`, `delivery_number`, `order_id`, `order_number`, `quotation_id`,
//!      and emits `created` metadata.
//!    - Re-calling on the already-invoiced delivery is idempotent (returns the same draft).
//! 4. Security & isolation:
//!    - Viewer (lacking `finance.receivables.documents.manage`) is refused cleanly.
//!    - Cross-tenant caller (tenant 2 manager) targeting tenant 1's company/order/delivery
//!      is refused cleanly.
//!    - Cross-company call (wrong `company_id` within tenant 1) is refused cleanly.
use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Handler, Registry, SearchOptions,
};
use bilibi_authz::{grants::Grants, SystemScope};
use bilibi_base::events::{Event, Subscriber, SUBSCRIBERS};
use bilibi_database::Db;
use bilibi_finance_receivables::{DocumentQuery, Receivables};
use bilibi_finance_walkthrough_fixture::{install, sign_in, without_step_up, COMPANY};
use bilibi_module_registry::Services;
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::sync::Arc;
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
) -> Outcome<()> {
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
    let _ = sub.handler.handle(&tx, sys, &event).await?;
    tx.commit().await?;
    Ok(())
}

fn decimal(v: &Value) -> Decimal {
    v.as_str()
        .expect("decimal string")
        .parse()
        .expect("valid decimal")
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

    // 1. Discovery & `creates` contract checks.
    for op_key in [
        "finance.receivables.sales_order.invoice",
        "finance.receivables.sales_delivery.invoice",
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
        assert_eq!(created.kind, "finance.receivables.document");
        assert_eq!(created.id_pointer, "/record/id");
        assert!(!handler.in_import_picker());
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
    deliver(
        db,
        orders_sub,
        &sys,
        1,
        "commerce/sales.order_confirmed",
        "so:4001:r1:p1",
        json!({
            "company_id": COMPANY,
            "order_id": 4001,
            "order_number": "SO-DIRECT-001",
            "revision": 1,
            "order_status": "confirmed",
            "quotation_id": 901,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "subtotal": "250.00",
            "tax_total": "12.00",
            "total": "262.00",
            "part_index": 1,
            "part_count": 2,
            "lines": [{
                "line_number": 1,
                "product_id": null,
                "description": "Implementation milestone",
                "quantity": "2",
                "unit_price": "100.00",
                "tax_code": "SST6",
                "tax_rate": "6",
                "subtotal": "200.00",
                "tax_total": "12.00",
                "total": "212.00"
            }]
        }),
    )
    .await?;
    deliver(
        db,
        orders_sub,
        &sys,
        2,
        "commerce/sales.order_confirmed",
        "so:4001:r1:p2",
        json!({
            "company_id": COMPANY,
            "order_id": 4001,
            "order_number": "SO-DIRECT-001",
            "revision": 1,
            "order_status": "confirmed",
            "quotation_id": 901,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "subtotal": "250.00",
            "tax_total": "12.00",
            "total": "262.00",
            "part_index": 2,
            "part_count": 2,
            "lines": [{
                "line_number": 2,
                "product_id": null,
                "description": "Zero-rated onboarding",
                "quantity": "1",
                "unit_price": "50.00",
                "tax_code": null,
                "tax_rate": "0",
                "subtotal": "50.00",
                "tax_total": "0.00",
                "total": "50.00"
            }]
        }),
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

    // A later delivery for order 4001 MUST NOT create a second invoice.
    deliver(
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
    let dup_del_preview = plans
        .preview(
            db,
            &mgr_auth,
            &[PlannedOperation {
                key: "finance.receivables.sales_delivery.invoice".into(),
                input: json!({"company_id": COMPANY, "delivery_id": 5001}),
            }],
        )
        .await?;
    assert_eq!(
        dup_del_preview["valid"], false,
        "delivery invoicing must refuse an order already invoiced directly: {dup_del_preview}"
    );
    assert!(
        dup_del_preview
            .to_string()
            .contains("already has an invoice"),
        "expected already-invoiced message, got {dup_del_preview}"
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

    // Order 4002 has a delivery -> sales_order.invoice MUST refuse and direct to sales_delivery.invoice.
    let order_with_del_preview = plans
        .preview(
            db,
            &mgr_auth,
            &[PlannedOperation {
                key: "finance.receivables.sales_order.invoice".into(),
                input: json!({"company_id": COMPANY, "order_id": 4002}),
            }],
        )
        .await?;
    assert_eq!(
        order_with_del_preview["valid"], false,
        "sales_order.invoice must refuse order with deliveries: {order_with_del_preview}"
    );
    assert!(
        order_with_del_preview
            .to_string()
            .contains("finance.receivables.sales_delivery.invoice"),
        "expected refusal pointing to sales_delivery.invoice, got {order_with_del_preview}"
    );

    // Prepare draft from delivery 5002 using Commerce `delivery_id`.
    let del_ops = [PlannedOperation {
        key: "finance.receivables.sales_delivery.invoice".into(),
        input: json!({"company_id": COMPANY, "delivery_id": 5002}),
    }];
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

    // 4. Unauthorized, cross-company, and cross-tenant refusals.
    let viewer_auth = authority(services, &viewer)?;
    for (key, input) in [
        (
            "finance.receivables.sales_order.invoice",
            json!({"company_id": COMPANY, "order_id": 4001}),
        ),
        (
            "finance.receivables.sales_delivery.invoice",
            json!({"company_id": COMPANY, "delivery_id": 5002}),
        ),
    ] {
        let denied = plans
            .preview(
                db,
                &viewer_auth,
                &[PlannedOperation {
                    key: key.into(),
                    input,
                }],
            )
            .await?;
        assert_eq!(
            denied["valid"], false,
            "viewer without manage capability must be refused on {key}: {denied}"
        );
    }

    let other_tenant_auth = authority(services, &other_tenant_manager)?;
    for (key, input) in [
        (
            "finance.receivables.sales_order.invoice",
            json!({"company_id": COMPANY, "order_id": 4001}),
        ),
        (
            "finance.receivables.sales_delivery.invoice",
            json!({"company_id": COMPANY, "delivery_id": 5002}),
        ),
    ] {
        let cross_tenant = plans
            .preview(
                db,
                &other_tenant_auth,
                &[PlannedOperation {
                    key: key.into(),
                    input,
                }],
            )
            .await?;
        assert_eq!(
            cross_tenant["valid"], false,
            "cross-tenant caller must be refused on {key}: {cross_tenant}"
        );
    }

    for (key, input) in [
        (
            "finance.receivables.sales_order.invoice",
            json!({"company_id": other_company_id, "order_id": 4001}),
        ),
        (
            "finance.receivables.sales_delivery.invoice",
            json!({"company_id": other_company_id, "delivery_id": 5002}),
        ),
    ] {
        let cross_company = plans
            .preview(
                db,
                &mgr_auth,
                &[PlannedOperation {
                    key: key.into(),
                    input,
                }],
            )
            .await?;
        assert_eq!(
            cross_company["valid"], false,
            "cross-company target must be refused on {key}: {cross_company}"
        );
    }

    println!("PASS MCP sales_order.invoice & sales_delivery.invoice preview/commit, source links, mutual exclusion, replay, and authorization proved live");
    Ok(())
}
