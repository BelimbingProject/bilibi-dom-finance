//! End-to-end Supply Chain PO + Goods Receipt + Purchase Return -> Base Events ->
//! Finance Payables 3-way match walkthrough. Mount Supply Chain for the full proof;
//! `absent` proves Finance alone boots without Supply Chain.
use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Handler, Registry,
};
use bilibi_authz::grants::Grants;
use bilibi_database::Db;
use bilibi_finance_ledger::Money;
use bilibi_finance_payables::{DocumentLineInput, NewDocument, Payables, Settings, SettingsInput};
use bilibi_finance_walkthrough_fixture::{install, sign_in, without_step_up, COMPANY};
use bilibi_module_registry::Services;
use bilibi_queue::{Config, Executor};
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use bilibi_ui::page::{PageRequest, PageService};
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio_postgres::Transaction;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();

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
                credential_binding: format!("return-matching:{}", self.user),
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
        return Err(format!("missing write operation {key} (Supply Chain mounted?)").into());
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

async fn drain_events(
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
                    "finance/payables.purchase_orders"
                        | "finance/payables.goods_receipts"
                        | "finance/payables.vendors"
                )
            });
            if !pending {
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

async fn bill_page_html(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    bill_id: i64,
) -> Result<String> {
    let pages =
        services.get::<PageService<Scope, bilibi_database::Error>>("finance/payables.pages")?;
    let mut path = HashMap::new();
    path.insert("id".to_owned(), bill_id.to_string());
    let query = HashMap::new();
    Ok(pages
        .0
        .render(PageRequest {
            db,
            operation: "bill",
            scope: Some(scope),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .html)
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
        std::env::var("APP_ORIGIN").unwrap_or_else(|_| "https://scm-fin-1.localhost".into());
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_database::seeds::run(db, &modules, app.services.catalog()?, &app.services).await?;
    let services = &app.services;
    without_step_up(services)?;
    let installed = install(db, services).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let manager = sign_in(db, services, 1, 1).await?;
    let p = services.get::<Payables>(bilibi_finance_payables::SERVICE)?;

    if std::env::args().any(|a| a == "absent") {
        assert!(!p.order_source_available());
        println!("PASS Finance boots with order_source_available=false without Supply Chain");
        return Ok(());
    }

    assert!(p.order_source_available());
    let grants = services.get::<Grants>("base/authz.grants")?;
    for key in [
        "supply-chain.purchasing.view",
        "supply-chain.purchasing.configuration.manage",
        "supply-chain.purchasing.orders.manage",
        "supply-chain.purchasing.orders.approve",
        "supply-chain.purchasing.orders.receive",
        "supply-chain.receiving.view",
        "supply-chain.receiving.receipts.manage",
        "supply-chain.receiving.receipts.post-receipt",
        "admin.company.view",
        "admin.company.create",
        "admin.company.update",
    ] {
        for user in [manager.user(), admin.user()] {
            grants
                .set_direct(
                    db,
                    &admin,
                    user,
                    key,
                    Some(bilibi_authz::grants::Direct::Allow(
                        bilibi_authz::Reach::All,
                    )),
                )
                .await?;
        }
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

    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .unwrap()
            .id
    };
    p.put_settings(
        db,
        &manager,
        COMPANY,
        &SettingsInput {
            settings: Settings {
                payable_account_id: account("2000"),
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

    // 1. Create a supplier in Supply Chain (syncs into Payables vendors via domain events).
    let supplier = write(
        db,
        services,
        &manager,
        "supply_chain.purchasing.supplier.create",
        json!({
            "company_id": COMPANY,
            "code": "RET-SUP-1",
            "name": "Return Test Supplier"
        }),
    )
    .await?;
    let supplier_id = supplier["record"]["id"].as_i64().unwrap();
    drain_events(&pool, db, services, &admin).await?;
    let vendor_id = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "RET-VEN-1",
        "Return Test Vendor",
    )
    .await?;

    // 2. Create, submit, approve, and send a PO with two lines:
    //    Line 1 (qty 10, price 25.00): partially received (6), partially returned (2 -> net 4) without status change.
    //    Line 2 (qty 10, price 10.00): fully received (10), billed & posted (10), then returned (4 -> net 6) flagging review.
    let po = write(
        db,
        services,
        &manager,
        "supply_chain.purchasing.order.create",
        json!({
            "company_id": COMPANY,
            "supplier_id": supplier_id,
            "currency_code": "MYR",
            "lines": [
                {"description": "Steel Rod", "quantity": "10", "unit": "pcs", "unit_price": "25.00"},
                {"description": "Brass Nut", "quantity": "10", "unit": "pcs", "unit_price": "10.00"}
            ]
        }),
    )
    .await?;
    let po_id = po["record"]["id"].as_i64().unwrap();
    let line1_id = po["record"]["lines"][0]["id"].as_i64().unwrap();
    let line2_id = po["record"]["lines"][1]["id"].as_i64().unwrap();

    let sub = write(
        db,
        services,
        &manager,
        "supply_chain.purchasing.order.submit",
        json!({"company_id": COMPANY, "order_id": po_id}),
    )
    .await?;
    let rev = sub["record"]["revision"].as_str().unwrap().to_owned();
    let app_po = write(
        db,
        services,
        &admin,
        "supply_chain.purchasing.order.approve",
        json!({"company_id": COMPANY, "order_id": po_id, "expected_revision": rev, "reason": "Approved"}),
    )
    .await?;
    let rev = app_po["record"]["revision"].as_str().unwrap().to_owned();
    write(
        db,
        services,
        &manager,
        "supply_chain.purchasing.order.send",
        json!({"company_id": COMPANY, "order_id": po_id, "expected_revision": rev}),
    )
    .await?;

    // 3. Receive 6 on line 1 (PO becomes partially_received).
    let gr1 = write(
        db,
        services,
        &manager,
        "supply_chain.receiving.receipt.create",
        json!({
            "company_id": COMPANY,
            "order_id": po_id,
            "lines": [{"order_line_id": line1_id, "received_quantity": "6"}]
        }),
    )
    .await?;
    let gr1_id = gr1["record"]["id"].as_i64().unwrap();
    let gr1_detail = read_op(
        db,
        services,
        &manager,
        "supply_chain.receiving.receipt.get",
        json!({"company_id": COMPANY, "receipt_id": gr1_id}),
    )
    .await?;
    write(
        db,
        services,
        &manager,
        "supply_chain.receiving.receipt.post",
        json!({
            "company_id": COMPANY,
            "receipt_id": gr1_id,
            "expected_revision": gr1_detail["record"]["posting_revision"]
        }),
    )
    .await?;
    drain_events(&pool, db, services, &admin).await?;

    // 4. Partially return 2 on line 1 (PO stays partially_received - NO status change!).
    let ret1 = write(
        db,
        services,
        &manager,
        "supply_chain.purchasing.return.save",
        json!({
            "company_id": COMPANY,
            "order_id": po_id,
            "reason": "2 damaged units",
            "lines": [{"order_line_id": line1_id, "quantity": "2"}]
        }),
    )
    .await?;
    let ret1_id = ret1["record"]["id"].as_i64().unwrap();
    write(
        db,
        services,
        &manager,
        "supply_chain.purchasing.return.submit",
        json!({"company_id": COMPANY, "return_id": ret1_id}),
    )
    .await?;
    write(
        db,
        services,
        &admin,
        "supply_chain.purchasing.return.post",
        json!({"company_id": COMPANY, "return_id": ret1_id}),
    )
    .await?;
    let po_after_ret1 = read_op(
        db,
        services,
        &manager,
        "supply_chain.purchasing.order.get",
        json!({"company_id": COMPANY, "order_id": po_id}),
    )
    .await?;
    assert_eq!(po_after_ret1["record"]["status"], "partially_received");
    drain_events(&pool, db, services, &admin).await?;

    // 5. Try to post a supplier bill for 6 (the pre-return quantity) -> Payables MUST hold it!
    let units = installed.book.minor_units;
    let bill1 = p
        .create_bill(
            db,
            &manager,
            COMPANY,
            &NewDocument {
                vendor_id: Some(vendor_id),
                party_document_number: Some("BILL-RET-OVER".into()),
                document_date: date(2026, 12, 20),
                due_date: None,
                currency_code: None,
                exchange_rate: None,
                description: None,
                lines: vec![DocumentLineInput {
                    description: "Steel Rod billed for 6".into(),
                    account_id: account("5000"),
                    amount: Money::parse("150.00", units)?,
                    tax_code_id: None,
                    external_order_line_id: None,
                    order_line_id: Some(line1_id),
                    quantity: Some(Decimal::from(6)),
                    dimensions: Vec::new(),
                }],
                tax_lines: None,
            },
        )
        .await?;
    let bill1_approved = p.approve_document(db, &admin, COMPANY, bill1.id).await?;
    assert_eq!(
        bill1_approved.status, "approved",
        "approve_document must not auto-post when 6 exceeds net received 4"
    );
    let bill1_held = p.post_document(db, &manager, COMPANY, bill1.id).await?;
    assert_eq!(bill1_held.status, "held");
    assert_eq!(bill1_held.match_status.as_deref(), Some("held"));
    let mline = &bill1_held.match_events.last().unwrap().lines[0];
    assert_eq!(mline.received_quantity, Some(Decimal::from(4)));
    assert!(
        mline
            .exceptions
            .iter()
            .any(|e| e.code == "quantity_exceeds_received"),
        "expected quantity_exceeds_received, got {:?}",
        mline.exceptions
    );
    println!(
        "PASS bill for pre-return qty 6 held against net received 4: {:?}",
        mline.exceptions
    );

    // 6. Receive 3 more on line 1 (net = 7, still partially_received!) -> bill1 now matches and posts!
    let gr2 = write(
        db,
        services,
        &manager,
        "supply_chain.receiving.receipt.create",
        json!({
            "company_id": COMPANY,
            "order_id": po_id,
            "lines": [{"order_line_id": line1_id, "received_quantity": "3"}]
        }),
    )
    .await?;
    let gr2_id = gr2["record"]["id"].as_i64().unwrap();
    let gr2_detail = read_op(
        db,
        services,
        &manager,
        "supply_chain.receiving.receipt.get",
        json!({"company_id": COMPANY, "receipt_id": gr2_id}),
    )
    .await?;
    write(
        db,
        services,
        &manager,
        "supply_chain.receiving.receipt.post",
        json!({
            "company_id": COMPANY,
            "receipt_id": gr2_id,
            "expected_revision": gr2_detail["record"]["posting_revision"]
        }),
    )
    .await?;
    drain_events(&pool, db, services, &admin).await?;
    let bill1_posted = p.post_document(db, &manager, COMPANY, bill1.id).await?;
    assert_eq!(bill1_posted.status, "posted");
    assert_eq!(bill1_posted.match_status.as_deref(), Some("matched"));
    println!("PASS subsequent partial receipt (net 7, still partially_received) lets bill 6 match");

    // 7. Receive 10 on line 2 -> match & post a bill for 10 -> then return 4 on line 2!
    //    Already-matched posted bill MUST be flagged as review_needed (not silently kept matched),
    //    and posting a debit note for 4 clears the review back to matched.
    let gr3 = write(
        db,
        services,
        &manager,
        "supply_chain.receiving.receipt.create",
        json!({
            "company_id": COMPANY,
            "order_id": po_id,
            "lines": [{"order_line_id": line2_id, "received_quantity": "10"}]
        }),
    )
    .await?;
    let gr3_id = gr3["record"]["id"].as_i64().unwrap();
    let gr3_detail = read_op(
        db,
        services,
        &manager,
        "supply_chain.receiving.receipt.get",
        json!({"company_id": COMPANY, "receipt_id": gr3_id}),
    )
    .await?;
    write(
        db,
        services,
        &manager,
        "supply_chain.receiving.receipt.post",
        json!({
            "company_id": COMPANY,
            "receipt_id": gr3_id,
            "expected_revision": gr3_detail["record"]["posting_revision"]
        }),
    )
    .await?;
    drain_events(&pool, db, services, &admin).await?;

    let bill2 = p
        .create_bill(
            db,
            &manager,
            COMPANY,
            &NewDocument {
                vendor_id: Some(vendor_id),
                party_document_number: Some("BILL-POSTED-RET".into()),
                document_date: date(2026, 12, 20),
                due_date: None,
                currency_code: None,
                exchange_rate: None,
                description: None,
                lines: vec![DocumentLineInput {
                    description: "Brass Nut billed for 10".into(),
                    account_id: account("5000"),
                    amount: Money::parse("100.00", units)?,
                    tax_code_id: None,
                    external_order_line_id: None,
                    order_line_id: Some(line2_id),
                    quantity: Some(Decimal::from(10)),
                    dimensions: Vec::new(),
                }],
                tax_lines: None,
            },
        )
        .await?;
    let bill2_approved = p.approve_document(db, &admin, COMPANY, bill2.id).await?;
    let bill2_posted = if bill2_approved.status == "posted" {
        bill2_approved
    } else {
        p.post_document(db, &manager, COMPANY, bill2.id).await?
    };
    assert_eq!(bill2_posted.status, "posted");
    assert_eq!(bill2_posted.match_status.as_deref(), Some("matched"));

    // Return 4 on line 2 (PO stays partially_received because line 1 has 7 of 10).
    let ret2 = write(
        db,
        services,
        &manager,
        "supply_chain.purchasing.return.save",
        json!({
            "company_id": COMPANY,
            "order_id": po_id,
            "reason": "4 returned after billing",
            "lines": [{"order_line_id": line2_id, "quantity": "4"}]
        }),
    )
    .await?;
    let ret2_id = ret2["record"]["id"].as_i64().unwrap();
    write(
        db,
        services,
        &manager,
        "supply_chain.purchasing.return.submit",
        json!({"company_id": COMPANY, "return_id": ret2_id}),
    )
    .await?;
    write(
        db,
        services,
        &admin,
        "supply_chain.purchasing.return.post",
        json!({"company_id": COMPANY, "return_id": ret2_id}),
    )
    .await?;
    drain_events(&pool, db, services, &admin).await?;

    let bill2_flagged = p.get_document(db, &manager, COMPANY, bill2.id).await?;
    assert_eq!(
        bill2_flagged.match_status.as_deref(),
        Some("review_needed"),
        "already-matched bill must be flagged review_needed after return"
    );
    assert_eq!(bill2_flagged.match_reviews.len(), 1);
    assert_eq!(bill2_flagged.match_reviews[0].status, "open");
    let html = bill_page_html(db, services, &manager, bill2.id).await?;
    assert!(
        html.contains("Matched bill needs review"),
        "bill detail page must display review banner"
    );
    println!("PASS already-matched bill flagged review_needed and rendered attention card");

    // Post a debit note for the 4 returned units -> clears the review back to matched!
    let dn = p
        .create_debit_note(
            db,
            &manager,
            COMPANY,
            bill2.id,
            &NewDocument {
                vendor_id: None,
                party_document_number: Some("DN-RET-4".into()),
                document_date: date(2026, 12, 21),
                due_date: None,
                currency_code: None,
                exchange_rate: None,
                description: Some("Credit for 4 returned Brass Nuts".into()),
                lines: vec![DocumentLineInput {
                    description: "Returned Brass Nut".into(),
                    account_id: account("5000"),
                    amount: Money::parse("40.00", units)?,
                    tax_code_id: None,
                    external_order_line_id: None,
                    order_line_id: Some(line2_id),
                    quantity: Some(Decimal::from(4)),
                    dimensions: Vec::new(),
                }],
                tax_lines: None,
            },
        )
        .await?;
    let dn_approved = p.approve_document(db, &admin, COMPANY, dn.id).await?;
    let dn_posted = if dn_approved.status == "posted" {
        dn_approved
    } else {
        p.post_document(db, &manager, COMPANY, dn.id).await?
    };
    assert_eq!(dn_posted.status, "posted");

    let bill2_cleared = p.get_document(db, &manager, COMPANY, bill2.id).await?;
    assert_eq!(bill2_cleared.match_status.as_deref(), Some("matched"));
    assert_eq!(bill2_cleared.match_reviews[0].status, "resolved");
    println!("PASS debit note for returned quantity resolved match review back to matched");

    Ok(())
}
