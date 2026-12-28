//! Real Commerce contracts -> durable events -> Receivables deliveries, on a fresh DB.
//! Mount Commerce for the full proof; `absent` proves Finance alone boots.
#[path = "order_invoices/counter.rs"]
mod counter;
use bilibi_address::{AddressInput, AddressService, AttachmentInput};
use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Handler, Registry,
};
use bilibi_authz::grants::Grants;
use bilibi_database::{Db, MutationBoundary};
use bilibi_finance_ledger::{
    AccountType, Ledger, NewAccount, NewExchangeRate, NewExchangeRateType,
};
use bilibi_finance_receivables::{DocumentQuery, Receivables};
use bilibi_finance_walkthrough_fixture::{install, sign_in, without_step_up};
use bilibi_module_registry::Services;
use bilibi_party::PartyId;
use bilibi_party_ids::OrganisationId;
use bilibi_queue::{Config, Executor};
use bilibi_settings::{Settings, Target};
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use jiff::civil::date;
use rust_decimal::Decimal;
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
                credential_binding: format!("order-invoices:{}", self.user),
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
            let orders_pending = pending_events.iter().any(|d| {
                matches!(
                    d.subscriber.as_str(),
                    "finance/receivables.sales_orders"
                        | "finance/receivables.sales_deliveries"
                        | "finance/receivables.counter_sales"
                        | "finance/receivables.sales_returns"
                        | "finance/receivables.invoice_requests"
                        | "commerce/sales.invoice_draft_created"
                        | "commerce/sales.invoice_draft_failed"
                )
            });
            let pending_jobs: i64 = c
                .query_one(
                    "SELECT count(*) FROM base_queue_jobs \
                     WHERE tenant_id=1 AND worker_id IN ('finance/receivables-invoice-delivery',
                        'finance/receivables-order-invoices',
                        'finance/receivables-counter-sale','finance/receivables-credit-return',
                        'finance/receivables-commerce-invoice','base/events-delivery','base/schedule-fan-out') \
                       AND (state IN ('available','scheduled','executing','retryable')
                            OR (worker_id='finance/receivables-commerce-invoice'
                                AND state IN ('cancelled','discarded') AND ending IS NULL))",
                    &[],
                )
                .await?
                .get(0);
            if !orders_pending && pending_jobs == 0 {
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

async fn configure_einvoice(db: &mut Db, services: &Services, admin: &Scope) -> Result<()> {
    let settings = services.get::<Settings>("base/settings.store")?;
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    let client = db.get_mut().await?;
    let mut tx = boundary
        .begin(client, admin.mutation_context("walkthrough.einvoice.setup"))
        .await?;
    let company = Target::Company(OrganisationId::new(1).unwrap());
    for (key, value) in [
        ("finance.einvoice.environment", json!("sandbox")),
        ("finance.einvoice.supplier.tax_id", json!("C2584563222")),
        ("finance.einvoice.supplier.registration_type", json!("BRN")),
        (
            "finance.einvoice.supplier.registration_number",
            json!("202001001234"),
        ),
        ("finance.einvoice.supplier.industry_code", json!("46510")),
        (
            "finance.einvoice.supplier.business_activity",
            json!("Wholesale export"),
        ),
        ("finance.einvoice.supplier.phone", json!("+60355550100")),
        (
            "finance.einvoice.supplier.email",
            json!("billing@example.test"),
        ),
        (
            "finance.einvoice.supplier.address_line1",
            json!("10 Jalan Export"),
        ),
        ("finance.einvoice.supplier.city", json!("Kuala Lumpur")),
        ("finance.einvoice.supplier.postcode", json!("50000")),
        ("finance.einvoice.supplier.state_code", json!("14")),
        ("finance.einvoice.supplier.country_code", json!("MYS")),
    ] {
        settings.put(&mut tx, admin, company, key, value).await?;
    }
    tx.commit().await?;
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
        std::env::var("APP_ORIGIN").unwrap_or_else(|_| "https://com-fin-1.localhost".into());
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_database::seeds::run(db, &modules, app.services.catalog()?, &app.services).await?;
    let services = &app.services;
    without_step_up(services)?;
    let installed = install(db, services).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let manager = sign_in(db, services, 1, 1).await?;
    let ar = services.get::<Receivables>(bilibi_finance_receivables::SERVICE)?;

    if std::env::args().any(|a| a == "absent") {
        assert!(ar.sales_orders(db, &manager, 1, 0, 100).await?.is_empty());
        assert!(ar
            .sales_deliveries(db, &manager, 1, 0, 100)
            .await?
            .is_empty());
        println!("PASS Finance boots and reads empty order/delivery copies without Commerce");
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
    let fx_gain = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount::new("4800", "Realized FX Gain", AccountType::Income),
        )
        .await?
        .id;
    let fx_loss = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount::new("5800", "Realized FX Loss", AccountType::Expense),
        )
        .await?
        .id;
    ledger
        .create_exchange_rate_type(
            db,
            &manager,
            1,
            &NewExchangeRateType::new("spot", "Spot").described("Daily spot rate"),
        )
        .await?;
    ledger
        .record_exchange_rate(
            db,
            &manager,
            1,
            &NewExchangeRate {
                rate_type: "spot".into(),
                from_currency: "USD".into(),
                to_currency: "MYR".into(),
                effective_date: date(2026, 1, 1),
                rate: Decimal::from_str_exact("4.4500").unwrap(),
                source: Some("Reference spot".into()),
                note: None,
            },
        )
        .await?;

    let setup = ar
        .configure(
            db,
            &manager,
            1,
            &json!({
                "receivable_account_id": account("1100"),
                "income_account_id": account("4000"),
                "realized_fx_gain_account_id": fx_gain,
                "realized_fx_loss_account_id": fx_loss,
            }),
        )
        .await?;
    assert!(
        !setup.auto_issue_delivery_invoices,
        "default must leave drafts"
    );

    ar.create_series(
        db,
        &manager,
        1,
        &json!({"code":"ORDER","name":"Sales invoices","kind":"invoice","prefix":"SI-","number_width":4}),
    )
    .await?;
    let zero = ar
        .create_tax_code(
            db,
            &manager,
            1,
            &json!({"code":"ZERO","name":"Zero rate","rate":"0","account_id":account("2100")}),
        )
        .await?;
    ar.create_tax_code(
        db,
        &manager,
        1,
        &json!({"code":"STANDARD","name":"Six percent","rate":"6","account_id":account("2100")}),
    )
    .await?;

    let grants = services.get::<Grants>("base/authz.grants")?;
    for key in [
        "commerce.sales.view",
        "commerce.sales.manage",
        "commerce.sales.confirm",
        "commerce.sales.returns.manage",
        "finance.receivables.documents.issue",
        bilibi_finance_einvoice::SETTINGS,
        bilibi_finance_einvoice::VIEW,
        bilibi_finance_einvoice::ISSUE,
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
    grants
        .set_system(
            db,
            &admin,
            "domain-events",
            "events.delivery.deliver",
            Some(true),
        )
        .await?;
    for key in [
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
            .set_system(
                db,
                &admin,
                "finance-receivables-order-invoices",
                key,
                Some(true),
            )
            .await?;
    }

    if std::env::args().any(|a| a == "counter") {
        return counter::run(&pool, db, services, &admin, &manager, &ar, account("1000")).await;
    }

    // 1. USD sales order confirmed -> records expected order, creates NO invoice yet.
    let order_input = json!({
        "company_id": 1,
        "customer_kind": "company",
        "customer_code": "company_010",
        "currency_code": "USD",
        "lines": [
            {"description": "Export Widget A", "unit": "unit", "quantity": "5", "unit_price": "10.00", "tax_code": "ZERO", "tax_rate": "0"},
            {"description": "Export Widget B", "unit": "unit", "quantity": "4", "unit_price": "25.00", "tax_code": "ZERO", "tax_rate": "0"}
        ]
    });
    let order = write(
        db,
        services,
        &manager,
        "commerce.sales.order.create",
        order_input,
    )
    .await?;
    let order_id = order["record"]["id"].as_i64().unwrap();
    write(
        db,
        services,
        &manager,
        "commerce.sales.order.transition",
        json!({"company_id": 1, "id": order_id, "revision": 1, "status": "confirmed"}),
    )
    .await?;
    drain_events_and_jobs(&pool, db, services, &admin).await?;
    assert_eq!(ar.sales_orders(db, &manager, 1, 0, 100).await?.len(), 1);
    assert!(
        ar.list_documents(db, &manager, 1, &DocumentQuery::default())
            .await?
            .is_empty(),
        "order_confirmed alone must not invoice before delivery"
    );

    // 2. Two partial deliveries -> two separate USD draft invoices.
    let del1 = write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.create",
        json!({
            "company_id": 1,
            "order_id": order_id,
            "reference": "AWB-001",
            "lines": [
                {"order_line_number": 1, "quantity": "2"},
                {"order_line_number": 2, "quantity": "1"}
            ]
        }),
    )
    .await?;
    let del1_id = del1["record"]["id"].as_i64().unwrap();
    write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": 1, "id": del1_id, "revision": 1, "status": "shipped"}),
    )
    .await?;
    write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": 1, "id": del1_id, "revision": 2, "status": "delivered"}),
    )
    .await?;
    drain_events_and_jobs(&pool, db, services, &admin).await?;

    let del2 = write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.create",
        json!({
            "company_id": 1,
            "order_id": order_id,
            "reference": "AWB-002"
        }),
    )
    .await?;
    let del2_id = del2["record"]["id"].as_i64().unwrap();
    write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": 1, "id": del2_id, "revision": 1, "status": "shipped"}),
    )
    .await?;
    write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": 1, "id": del2_id, "revision": 2, "status": "delivered"}),
    )
    .await?;
    drain_events_and_jobs(&pool, db, services, &admin).await?;

    let deliveries = ar.sales_deliveries(db, &manager, 1, 0, 100).await?;
    assert_eq!(deliveries.len(), 2);
    let doc1_id = deliveries[0].document_id.expect("delivery 1 draft");
    let doc2_id = deliveries[1].document_id.expect("delivery 2 draft");
    assert_ne!(doc1_id, doc2_id);

    let doc1 = ar.get_document(db, &manager, 1, doc1_id).await?;
    let doc2 = ar.get_document(db, &manager, 1, doc2_id).await?;
    assert_eq!(doc1.status, "draft");
    assert_eq!(doc1.currency_code, "USD");
    assert_eq!(
        doc1.exchange_rate,
        Some(Decimal::from_str_exact("4.45").unwrap())
    );
    assert_eq!(doc1.total.shown(installed.book.minor_units), "45.00");
    assert_eq!(
        doc1.functional_total.shown(installed.book.minor_units),
        "200.25"
    );
    assert_eq!(doc1.sales_delivery.as_ref().unwrap().delivery_id, del1_id);
    assert_eq!(doc2.status, "draft");
    assert_eq!(doc2.currency_code, "USD");
    assert_eq!(doc2.total.shown(installed.book.minor_units), "105.00");
    assert_eq!(
        doc2.functional_total.shown(installed.book.minor_units),
        "467.25"
    );

    // Replay idempotency & discarded-draft idempotency.
    let events = services.get::<bilibi_base::events::Events>(bilibi_base::events::SERVICE)?;
    events
        .replay(
            db,
            &admin,
            "finance/receivables.sales_deliveries",
            bilibi_base::events::ReplayFrom::Event(1),
            1000,
        )
        .await?;
    drain_events_and_jobs(&pool, db, services, &admin).await?;
    assert_eq!(
        ar.list_documents(db, &manager, 1, &DocumentQuery::default())
            .await?
            .len(),
        2
    );
    ar.discard_draft(db, &manager, 1, doc2_id).await?;
    assert_eq!(
        ar.invoice_sales_delivery(db, &manager, 1, deliveries[1].id, None)
            .await?
            .id,
        doc2_id
    );
    println!("PASS USD order + two partial deliveries produced two USD drafts with replay and discard idempotency");

    // 3. Issue first USD draft and hand off to MyInvois.
    configure_einvoice(db, services, &admin).await?;
    let issued = ar.issue_document(db, &manager, 1, doc1_id).await?;
    assert_eq!(issued.status, "issued");
    assert_eq!(issued.currency_code, "USD");
    assert_eq!(
        issued.exchange_rate,
        Some(Decimal::from_str_exact("4.45").unwrap())
    );

    let doc_read = read_op(
        db,
        services,
        &manager,
        "finance.receivables.document.get",
        json!({"company_id": 1, "document_id": doc1_id}),
    )
    .await?;
    assert!(doc_read["fiscal"]["start"].as_str().is_some());

    let prefill = read_op(
        db,
        services,
        &manager,
        "finance.einvoice.document.prefill",
        json!({
            "company_id": 1,
            "source": {
                "module": "finance/receivables",
                "record": format!("document:{doc1_id}")
            }
        }),
    )
    .await?;
    let mut einv_input = prefill["draft"].clone();
    einv_input["company_id"] = json!(1);
    let now = jiff::Timestamp::now();
    einv_input["issued_at"] = json!(jiff::Timestamp::from_second(now.as_second())
        .unwrap_or(now)
        .to_string());
    let blank = |v: &Value| v.as_str().is_none_or(|s| s.trim().is_empty());
    einv_input["buyer"]["tax_id"] = json!("C2584563999");
    einv_input["buyer"]["registration_type"] = json!("BRN");
    if blank(&einv_input["buyer"]["registration_number"]) {
        einv_input["buyer"]["registration_number"] = json!("202001009999");
    }
    if blank(&einv_input["buyer"]["phone"]) {
        einv_input["buyer"]["phone"] = json!("+60355550199");
    }
    if einv_input["buyer"]["address"]["lines"]
        .as_array()
        .is_none_or(Vec::is_empty)
    {
        einv_input["buyer"]["address"]["lines"] = json!(["1 Buyer Road"]);
    }
    if blank(&einv_input["buyer"]["address"]["city"]) {
        einv_input["buyer"]["address"]["city"] = json!("Kuala Lumpur");
    }
    einv_input["buyer"]["address"]["state_code"] = json!("14");
    einv_input["buyer"]["address"]["country_code"] = json!("MYS");
    for line in einv_input["lines"].as_array_mut().unwrap() {
        line["classification_code"] = json!("022");
        line["tax_type"] = json!("06");
    }
    fn strip_nulls(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.retain(|_, v| !v.is_null());
                for v in map.values_mut() {
                    strip_nulls(v);
                }
            }
            Value::Array(items) => {
                for item in items {
                    strip_nulls(item);
                }
            }
            _ => {}
        }
    }
    strip_nulls(&mut einv_input);
    assert_eq!(einv_input["currency_code"], "USD");
    assert_eq!(einv_input["exchange_rate"], "4.45");
    let einv = write(
        db,
        services,
        &manager,
        "finance.einvoice.document.issue",
        einv_input,
    )
    .await?;
    assert_eq!(einv["record"]["document"]["currency_code"], "USD");
    let doc_after_einv = read_op(
        db,
        services,
        &manager,
        "finance.receivables.document.get",
        json!({"company_id": 1, "document_id": doc1_id}),
    )
    .await?;
    assert_eq!(
        doc_after_einv["fiscal"]["document"]["record"],
        format!("document:{doc1_id}")
    );
    assert_eq!(doc_after_einv["fiscal"]["document"]["number"], "SI-0001");
    assert_eq!(doc_after_einv["fiscal"]["document"]["status"], "issued");
    println!(
        "PASS Issued USD delivery invoice handed off to MyInvois with USD currency and spot rate"
    );

    // 4. Held delivery event (inactive tax code) -> surfaced on page contract -> fixed & retried via AI contract.
    let held_order = write(
        db,
        services,
        &manager,
        "commerce.sales.order.create",
        json!({
            "company_id": 1,
            "customer_kind": "company",
            "customer_code": "company_011",
            "currency_code": "USD",
            "lines": [{"description": "Held item", "unit": "unit", "quantity": "3", "unit_price": "20.00", "tax_code": "ZERO", "tax_rate": "0"}]
        }),
    )
    .await?;
    let held_order_id = held_order["record"]["id"].as_i64().unwrap();
    write(
        db,
        services,
        &manager,
        "commerce.sales.order.transition",
        json!({"company_id": 1, "id": held_order_id, "revision": 1, "status": "confirmed"}),
    )
    .await?;
    let held_del = write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.create",
        json!({"company_id": 1, "order_id": held_order_id}),
    )
    .await?;
    let held_del_id = held_del["record"]["id"].as_i64().unwrap();
    write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": 1, "id": held_del_id, "revision": 1, "status": "shipped"}),
    )
    .await?;
    write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": 1, "id": held_del_id, "revision": 2, "status": "delivered"}),
    )
    .await?;
    ar.update_tax_code(db, &manager, 1, zero.id, &json!({"active":false}))
        .await?;
    drain_events_and_jobs(&pool, db, services, &admin).await?;

    let waiting_page = read_op(
        db,
        services,
        &manager,
        "finance.receivables.sales_delivery.page",
        json!({"company_id": 1, "page": 1}),
    )
    .await?;
    assert_eq!(waiting_page["total"], 1);
    let waiting_row = &waiting_page["records"][0];
    assert!(waiting_row["waiting_reason"]
        .as_str()
        .unwrap()
        .contains("tax code"));
    let held_row_id = waiting_row["id"].as_i64().unwrap();

    ar.update_tax_code(db, &manager, 1, zero.id, &json!({"active":true}))
        .await?;
    let retried = write(
        db,
        services,
        &manager,
        "finance.receivables.sales_delivery.invoice",
        json!({"company_id": 1, "sales_delivery_id": held_row_id}),
    )
    .await?;
    assert_eq!(retried["record"]["status"], "draft");
    assert_eq!(retried["record"]["currency_code"], "USD");
    let waiting_after = read_op(
        db,
        services,
        &manager,
        "finance.receivables.sales_delivery.page",
        json!({"company_id": 1, "page": 1}),
    )
    .await?;
    assert_eq!(waiting_after["total"], 0);
    println!("PASS Held delivery surfaced with reason and retried cleanly through AI contract");

    // 5. Auto-issue setting enabled -> delivered USD order issues automatically.
    // Remove the walkthrough fixture's clerk/viewer field restrictions on customer
    // tax/contact fields so the background worker principal is permitted to freeze
    // customer facts when auto-issuing (otherwise it holds the delivery safely).
    db.get()
        .await?
        .execute(
            "DELETE FROM field_restrictions WHERE tenant_id=1 AND table_id='companies' AND field_id IN ('tax_id','email','phone')",
            &[],
        )
        .await?;
    let addresses = services.get::<AddressService>(bilibi_address::SERVICE)?;
    addresses
        .create_and_attach(
            db,
            &admin,
            PartyId::Organisation(OrganisationId::new(1).unwrap()),
            &AddressInput {
                line1: Some("10 Jalan Export".into()),
                locality: Some("Kuala Lumpur".into()),
                postcode: Some("50000".into()),
                ..AddressInput::default()
            },
            &AttachmentInput {
                is_primary: true,
                ..AttachmentInput::default()
            },
        )
        .await?;
    let updated_setup = write(
        db,
        services,
        &manager,
        "finance.receivables.setup.configure",
        json!({"company_id": 1, "auto_issue_delivery_invoices": true}),
    )
    .await?;
    assert_eq!(
        updated_setup["record"]["auto_issue_delivery_invoices"],
        true
    );

    let auto_order = write(
        db,
        services,
        &manager,
        "commerce.sales.order.create",
        json!({
            "company_id": 1,
            "customer_kind": "company",
            "customer_code": "company_014",
            "currency_code": "USD",
            "lines": [{"description": "Auto-issued widget", "unit": "unit", "quantity": "2", "unit_price": "12.50", "tax_code": "STANDARD", "tax_rate": "6"}]
        }),
    )
    .await?;
    let auto_order_id = auto_order["record"]["id"].as_i64().unwrap();
    write(
        db,
        services,
        &manager,
        "commerce.sales.order.transition",
        json!({"company_id": 1, "id": auto_order_id, "revision": 1, "status": "confirmed"}),
    )
    .await?;
    let auto_del = write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.create",
        json!({"company_id": 1, "order_id": auto_order_id}),
    )
    .await?;
    let auto_del_id = auto_del["record"]["id"].as_i64().unwrap();
    write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": 1, "id": auto_del_id, "revision": 1, "status": "shipped"}),
    )
    .await?;
    write(
        db,
        services,
        &manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": 1, "id": auto_del_id, "revision": 2, "status": "delivered"}),
    )
    .await?;
    drain_events_and_jobs(&pool, db, services, &admin).await?;

    let all_deliveries = ar.sales_deliveries(db, &manager, 1, 0, 100).await?;
    let auto_doc_id = all_deliveries
        .iter()
        .find(|d| d.delivery_id == auto_del_id)
        .and_then(|d| d.document_id)
        .expect("auto-issued invoice linked");
    let auto_doc = ar.get_document(db, &manager, 1, auto_doc_id).await?;
    assert_eq!(auto_doc.status, "issued");
    assert_eq!(auto_doc.currency_code, "USD");
    assert_eq!(auto_doc.total.shown(installed.book.minor_units), "26.50");
    assert_eq!(auto_doc.tax_total.shown(installed.book.minor_units), "1.50");
    assert!(auto_doc.ledger_entry_id.is_some());

    // 6. Auditor evidence export.
    for dataset in [
        "sales_order",
        "sales_order_part",
        "sales_delivery",
        "sales_delivery_part",
        "setup",
        "document",
    ] {
        assert!(!ar
            .evidence_page(db, &manager, 1, dataset, Some(100), None)
            .await?
            .rows
            .is_empty());
    }
    let cust_ev = ar
        .evidence_page(db, &manager, 1, "customer", Some(100), None)
        .await?;
    let n = cust_ev.fields.len();
    assert_eq!(&cust_ev.fields[n - 2..], &["record_kind", "record_id"]);
    println!("PASS Auto-issue setting and auditor evidence verified");

    if std::env::args().any(|a| a == "--serve") {
        // Leave auto-issue off so the held delivery retries into a draft when tested in UI,
        // and create a held delivery whose inactive tax code is reactivated right before serve.
        write(
            db,
            services,
            &manager,
            "finance.receivables.setup.configure",
            json!({"company_id": 1, "auto_issue_delivery_invoices": false}),
        )
        .await?;
        let ui_order = write(
            db,
            services,
            &manager,
            "commerce.sales.order.create",
            json!({
                "company_id": 1,
                "customer_kind": "company",
                "customer_code": "company_016",
                "currency_code": "USD",
                "lines": [{"description": "UI Retry Widget", "unit": "unit", "quantity": "4", "unit_price": "15.00", "tax_code": "ZERO", "tax_rate": "0"}]
            }),
        )
        .await?;
        let ui_order_id = ui_order["record"]["id"].as_i64().unwrap();
        write(
            db,
            services,
            &manager,
            "commerce.sales.order.transition",
            json!({"company_id": 1, "id": ui_order_id, "revision": 1, "status": "confirmed"}),
        )
        .await?;
        let ui_del = write(
            db,
            services,
            &manager,
            "commerce.sales.delivery.create",
            json!({"company_id": 1, "order_id": ui_order_id, "reference": "AWB-UI-RETRY"}),
        )
        .await?;
        let ui_del_id = ui_del["record"]["id"].as_i64().unwrap();
        write(
            db,
            services,
            &manager,
            "commerce.sales.delivery.transition",
            json!({"company_id": 1, "id": ui_del_id, "revision": 1, "status": "shipped"}),
        )
        .await?;
        write(
            db,
            services,
            &manager,
            "commerce.sales.delivery.transition",
            json!({"company_id": 1, "id": ui_del_id, "revision": 2, "status": "delivered"}),
        )
        .await?;
        ar.update_tax_code(db, &manager, 1, zero.id, &json!({"active":false}))
            .await?;
        drain_events_and_jobs(&pool, db, services, &admin).await?;
        ar.update_tax_code(db, &manager, 1, zero.id, &json!({"active":true}))
            .await?;
        // Note: grant company update/view on manager and sign in works cleanly via manager@example.test
        let executor = Executor::from_services(services, &pool, Config::default())?;
        let (_stop, stopped) = tokio::sync::watch::channel(false);
        tokio::spawn(async move { executor.run(stopped).await });
        let bind = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:43188".into());
        println!(
            "Serving order-invoices UI on http://{bind} (origin {origin}; login manager@example.test / {})",
            bilibi_finance_walkthrough_fixture::PASSWORD
        );
        let listener = tokio::net::TcpListener::bind(&bind).await?;
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
