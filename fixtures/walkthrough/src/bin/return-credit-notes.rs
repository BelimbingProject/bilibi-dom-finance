//! Real Commerce orders, deliveries, and returns -> durable events ->
//! Receivables draft credit notes, on a fresh DB.
//! Mount Commerce for the full proof; `absent` proves Finance alone boots.
use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Handler, Registry,
};
use bilibi_authz::grants::Grants;
use bilibi_database::Db;
use bilibi_finance_ledger::{AccountType, Ledger, NewAccount};
use bilibi_finance_receivables::{DocumentQuery, Receivables};
use bilibi_finance_walkthrough_fixture::bank_numbers;
use bilibi_finance_walkthrough_fixture::{install, sign_in, without_step_up};
use bilibi_module_registry::Services;
use bilibi_queue::{Config, Executor};
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio_postgres::Transaction;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_einvoice_roles!();

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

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
                credential_binding: format!("return-credit-notes:{}", self.user),
            })
        })
    }
}

async fn read_op(
    db: &Db,
    services: &Services,
    scope: &Scope,
    key: &str,
    input: Value,
) -> Result<Value> {
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let Handler::Read(handler) = registry
        .operations
        .get(key)
        .ok_or_else(|| format!("missing read operation {key}"))?
        .definition
        .handler
    else {
        return Err("expected read".into());
    };
    let client = db.get().await?;
    Ok(handler.call(&**client, scope, &input).await?.envelope(key)["result"].clone())
}

async fn write(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    key: &str,
    input: Value,
) -> Result<Value> {
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let authentication = services.get::<Authentication>("base/tenancy.authentication")?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    if !registry.operations.contains_key(key) {
        return Err(format!("missing write operation {key} (Commerce mounted?)").into());
    }
    let authority = FixtureAuthority {
        authentication,
        tenant: scope.tenant(),
        user: scope.user(),
        company: scope.chosen_company().map(|id| id.get()),
    };
    let ops = [PlannedOperation {
        key: key.into(),
        input,
    }];
    let preview = plans.preview(db, &authority, &ops).await?;
    if preview["valid"] != true {
        return Err(format!("preview invalid for {key}: {preview}").into());
    }
    let committed = plans.commit(db, scope, &authority, &ops).await?;
    Ok(committed["results"][0]["result"]["result"].clone())
}

async fn drain_events_and_jobs(
    pool: &bilibi_database_pool::Pool,
    db: &Db,
    services: &Services,
    admin: &Scope,
) -> Result<()> {
    let events = services.get::<bilibi_base::events::Events>(bilibi_base::events::SERVICE)?;
    let executor = Executor::from_services(
        services,
        pool,
        Config {
            concurrency: 2,
            poll_interval: Duration::from_millis(50),
            lease_seconds: 30,
            max_runtime: Duration::from_secs(60),
        },
    )?;
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(executor.run(shutdown));
    let result = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let c = db.get().await?;
            let pending_events = events.deliveries(&**c, admin, 1, true, 500).await?;
            let pending = pending_events.iter().any(|d| {
                matches!(
                    d.subscriber.as_str(),
                    "finance/receivables.sales_orders"
                        | "finance/receivables.sales_deliveries"
                        | "finance/receivables.sales_returns"
                )
            });
            let pending_jobs: i64 = c
                .query_one(
                    "SELECT count(*) FROM base_queue_jobs \
                     WHERE tenant_id=1 AND worker_id IN ('finance/receivables-invoice-delivery','finance/receivables-credit-return') \
                       AND state IN ('available','scheduled','executing','retryable')",
                    &[],
                )
                .await?
                .get(0);
            if !pending && pending_jobs == 0 {
                return Ok::<_, bilibi_database::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let _ = stop.send(true);
    worker.await??;
    result??;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let origin =
        std::env::var("APP_ORIGIN").unwrap_or_else(|_| "https://com-ret-subs.localhost".into());
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_database::seeds::run(db, &modules, app.services.catalog()?, &app.services).await?;
    let services = &app.services;
    without_step_up(services)?;
    let installed = install(db, services).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let manager = sign_in(db, services, 1, 1).await?;
    let ar = services.get::<Receivables>(bilibi_finance_receivables::SERVICE)?;

    if std::env::args().any(|a| a == "absent") {
        assert!(ar.sales_returns(db, &manager, 1, 0, 100).await?.is_empty());
        println!("PASS Finance boots and reads empty sales return copies without Commerce");
        return Ok(());
    }

    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .unwrap()
            .id
    };
    let _ = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount::new("4800", "Realized FX Gain", AccountType::Income),
        )
        .await?;
    ar.configure(
        db,
        &manager,
        1,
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
        1,
        &json!({"code":"INV","name":"Sales invoices","kind":"invoice","prefix":"SI-","number_width":4}),
    )
    .await?;
    ar.create_series(
        db,
        &manager,
        1,
        &json!({"code":"CN","name":"Credit notes","kind":"credit_note","prefix":"CN-","number_width":4}),
    )
    .await?;
    ar.create_tax_code(
        db,
        &manager,
        1,
        &json!({"code":"ZERO","name":"Zero rate","rate":"0","account_id":account("2100")}),
    )
    .await?;

    let grants = services.get::<Grants>("base/authz.grants")?;
    for key in [
        "commerce.sales.view",
        "commerce.sales.manage",
        "commerce.sales.confirm",
        "finance.receivables.documents.issue",
        "admin.address.view",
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
    let principal = "finance-receivables-order-invoices";
    for cap in [
        "finance.receivables.documents.manage",
        "finance.receivables.customers.manage",
        "finance.receivables.documents.issue",
        "finance.ledger.view",
        "finance.ledger.entries.post",
        "admin.company.view",
        "admin.company.update",
        "admin.person.view",
        "admin.address.view",
    ] {
        grants
            .set_system(db, &admin, principal, cap, Some(true))
            .await?;
    }
    grants
        .set_system(
            db,
            &admin,
            "domain-events",
            "events.delivery.deliver",
            Some(true),
        )
        .await?;

    // Order 1: 1 delivery -> issued invoice -> return -> draft credit note created automatically!
    let order = write(
        db,
        services,
        &manager,
        "commerce.sales.order.create",
        json!({
            "company_id": 1,
            "customer_kind": "company",
            "customer_code": "company_010",
            "currency_code": "MYR",
            "lines": [
                {"description": "Widget A", "quantity": "5", "unit": "unit", "unit_price": "100.00", "tax_code": "ZERO", "tax_rate": "0"},
                {"description": "Widget B", "quantity": "2", "unit": "unit", "unit_price": "50.00", "tax_code": "ZERO", "tax_rate": "0"}
            ]
        }),
    )
    .await?;
    let order_id = order["record"]["id"].as_i64().unwrap();
    write(
        db,
        services,
        &manager,
        "commerce.sales.order.transition",
        json!({"company_id": 1, "id": order_id, "revision": order["record"]["revision"], "status": "confirmed"}),
    )
    .await?;

    let del = write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.create",
        json!({"company_id": 1, "order_id": order_id, "reference": "DEL-001"}),
    )
    .await?;
    let del_id = del["record"]["id"].as_i64().unwrap();
    let del_shipped = write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": 1, "id": del_id, "revision": del["record"]["revision"], "status": "shipped"}),
    )
    .await?;
    write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": 1, "id": del_id, "revision": del_shipped["record"]["revision"], "status": "delivered"}),
    )
    .await?;

    drain_events_and_jobs(&pool, db, services, &admin).await?;

    // Issue the delivery invoice first.
    let deliveries = ar.sales_deliveries(db, &manager, 1, 0, 100).await?;
    let inv_id = deliveries
        .iter()
        .find(|d| d.delivery_id == del_id)
        .and_then(|d| d.document_id)
        .expect("delivery draft invoice");

    // First create and receive a return BEFORE issuing the invoice -> held in waiting state!
    let ret_held = write(
        db,
        services,
        &manager,
        "commerce.sales.return.create",
        json!({
            "company_id": 1,
            "order_id": order_id,
            "reason": "Early return before invoice issued",
            "lines": [{"order_line_number": 2, "quantity": "1"}]
        }),
    )
    .await?;
    let ret_held_id = ret_held["record"]["id"].as_i64().unwrap();
    write(
        db,
        services,
        &manager,
        "commerce.sales.return.transition",
        json!({"company_id": 1, "id": ret_held_id, "revision": ret_held["record"]["revision"], "status": "received"}),
    )
    .await?;
    drain_events_and_jobs(&pool, db, services, &admin).await?;

    let held_returns = ar.sales_returns(db, &manager, 1, 0, 100).await?;
    let held_row = held_returns
        .iter()
        .find(|r| r.return_id == ret_held_id)
        .expect("copied return");
    assert!(
        held_row.document_id.is_none() && held_row.waiting_reason.contains("issued invoice"),
        "expected waiting for issued invoice, got: {held_row:?}"
    );

    // Issue the invoice, then Retry the held return -> creates draft credit note!
    ar.issue_document(db, &manager, 1, inv_id).await?;
    bank_numbers::setup_review(
        db,
        services,
        &manager,
        "finance.receivables.sales_return.credit",
        &json!({"company_id": 1, "sales_return_id": held_row.id}),
        &bank_numbers::readers(db, &manager).await?,
    )
    .await?;
    let retried = write(
        db,
        services,
        &manager,
        "finance.receivables.sales_return.credit",
        json!({"company_id": 1, "sales_return_id": held_row.id}),
    )
    .await?;
    let cn1_id = retried["record"]["id"].as_i64().unwrap();
    let cn1 = ar.get_document(db, &manager, 1, cn1_id).await?;
    assert_eq!(cn1.kind, "credit_note");
    assert_eq!(cn1.status, "draft");
    assert_eq!(cn1.credited_document_id, Some(inv_id));

    // Now receive a second return while the invoice IS issued -> auto-creates draft credit note!
    let ret2 = write(
        db,
        services,
        &manager,
        "commerce.sales.return.create",
        json!({
            "company_id": 1,
            "order_id": order_id,
            "reason": "Damaged unit",
            "lines": [{"order_line_number": 1, "quantity": "2"}]
        }),
    )
    .await?;
    let ret2_id = ret2["record"]["id"].as_i64().unwrap();
    write(
        db,
        services,
        &manager,
        "commerce.sales.return.transition",
        json!({"company_id": 1, "id": ret2_id, "revision": ret2["record"]["revision"], "status": "received"}),
    )
    .await?;
    drain_events_and_jobs(&pool, db, services, &admin).await?;

    let all_returns = ar.sales_returns(db, &manager, 1, 0, 100).await?;
    let row2 = all_returns
        .iter()
        .find(|r| r.return_id == ret2_id)
        .expect("second return");
    let cn2_id = row2.document_id.expect("auto-created draft credit note");
    let cn2 = ar.get_document(db, &manager, 1, cn2_id).await?;
    assert_eq!(cn2.kind, "credit_note");
    assert_eq!(cn2.status, "draft");
    assert_eq!(cn2.credited_document_id, Some(inv_id));
    assert_eq!(cn2.total.to_string(), "200");

    // Staff issues the credit note!
    let issued_cn2 = ar.issue_document(db, &manager, 1, cn2_id).await?;
    assert_eq!(issued_cn2.status, "issued");

    // Check read operations and evidence.
    let page = read_op(
        db,
        services,
        &manager,
        "finance.receivables.sales_return.page",
        json!({"company_id": 1, "page": 1}),
    )
    .await?;
    assert_eq!(page["total"], 0);
    let ev = ar
        .evidence_page(db, &manager, 1, "sales_return", None, None)
        .await?;
    assert_eq!(ev.rows.len(), 2);

    // Check query for credit notes by sales_order source.
    let cns = ar
        .list_documents(
            db,
            &manager,
            1,
            &DocumentQuery {
                kind: Some("credit_note".into()),
                source: Some("sales_order".into()),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(cns.len(), 2);

    println!("PASS Commerce sales returns -> Finance draft credit notes verified end-to-end");
    Ok(())
}
