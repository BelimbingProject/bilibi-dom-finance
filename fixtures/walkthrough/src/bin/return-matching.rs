//! End-to-end Supply Chain PO + Goods Receipt + Purchase Return -> Base Events ->
//! Finance Payables 3-way match walkthrough. Mount Supply Chain for the full proof;
//! `absent` proves Finance alone boots without Supply Chain.
#[path = "return-matching/choosing.rs"]
mod choosing;
#[path = "return-matching/history.rs"]
mod history;

use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Registry,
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
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    key: &str,
    input: Value,
) -> Result<Value> {
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    Ok(registry.read(db, scope, key, &input).await?["result"].clone())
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
                        | "finance/payables.supplier_registered"
                        | "supply_chain/purchasing.vendor_registered"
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

struct Walkthrough<'a> {
    pool: &'a bilibi_database_pool::Pool,
    db: &'a mut Db,
    services: &'a Services,
    payables: &'a Payables,
    manager: &'a Scope,
    admin: &'a Scope,
    account_id: i64,
    units: bilibi_finance_ledger::MinorUnits,
}

impl Walkthrough<'_> {
    async fn post_receipt(&mut self, po_id: i64, order_line_id: i64, qty: &str) -> Result<()> {
        let gr = write(
            self.db,
            self.services,
            self.manager,
            "supply_chain.receiving.receipt.create",
            json!({"company_id": COMPANY, "order_id": po_id, "lines": [{"order_line_id": order_line_id, "received_quantity": qty}]}),
        )
        .await?;
        let gr_id = gr["record"]["id"].as_i64().unwrap();
        let gr_detail = read_op(
            self.db,
            self.services,
            self.manager,
            "supply_chain.receiving.receipt.get",
            json!({"company_id": COMPANY, "receipt_id": gr_id}),
        )
        .await?;
        write(
            self.db,
            self.services,
            self.manager,
            "supply_chain.receiving.receipt.post",
            json!({"company_id": COMPANY, "receipt_id": gr_id, "expected_revision": gr_detail["record"]["posting_revision"]}),
        )
        .await?;
        drain_events(self.pool, self.db, self.services, self.admin).await
    }

    async fn post_return(
        &mut self,
        po_id: i64,
        order_line_id: i64,
        qty: &str,
        reason: &str,
    ) -> Result<()> {
        let ret = write(
            self.db,
            self.services,
            self.manager,
            "supply_chain.purchasing.return.save",
            json!({"company_id": COMPANY, "order_id": po_id, "reason": reason, "lines": [{"order_line_id": order_line_id, "quantity": qty}]}),
        )
        .await?;
        let ret_id = ret["record"]["id"].as_i64().unwrap();
        write(
            self.db,
            self.services,
            self.manager,
            "supply_chain.purchasing.return.submit",
            json!({"company_id": COMPANY, "return_id": ret_id}),
        )
        .await?;
        write(
            self.db,
            self.services,
            self.admin,
            "supply_chain.purchasing.return.post",
            json!({"company_id": COMPANY, "return_id": ret_id}),
        )
        .await?;
        drain_events(self.pool, self.db, self.services, self.admin).await
    }

    async fn post_debit_note(
        &mut self,
        bill_id: i64,
        order_line_id: i64,
        num: &str,
        qty: i64,
        amt: &str,
    ) -> Result<()> {
        let dn = self
            .payables
            .create_debit_note(
                self.db,
                self.manager,
                COMPANY,
                bill_id,
                &NewDocument {
                    vendor_id: None,
                    party_document_number: Some(num.into()),
                    document_date: date(2026, 12, 21),
                    due_date: None,
                    currency_code: None,
                    exchange_rate: None,
                    description: Some(format!("Credit {num}")),
                    lines: vec![DocumentLineInput {
                        tariff_code: None,
                        description: format!("Credit {num}"),
                        account_id: self.account_id,
                        amount: Money::parse(amt, self.units)?,
                        tax_code_id: None,
                        external_order_line_id: None,
                        order_line_id: Some(order_line_id),
                        quantity: Some(Decimal::from(qty)),
                        dimensions: Vec::new(),
                    }],
                    tax_lines: None,
                },
            )
            .await?;
        let app = self
            .payables
            .approve_document(self.db, self.admin, COMPANY, dn.id)
            .await?;
        let posted = if app.status == "posted" {
            app
        } else {
            self.payables
                .post_document(self.db, self.manager, COMPANY, dn.id)
                .await?
        };
        assert_eq!(posted.status, "posted");
        Ok(())
    }

    /// Records and posts a bill for one order line; it may come back held.
    async fn bill(
        &mut self,
        vendor_id: i64,
        num: &str,
        order_line_id: i64,
        qty: &str,
        amt: &str,
    ) -> Result<bilibi_finance_payables::Document> {
        let new = NewDocument {
            vendor_id: Some(vendor_id),
            party_document_number: Some(num.into()),
            document_date: date(2026, 12, 20),
            due_date: None,
            currency_code: None,
            exchange_rate: None,
            description: None,
            lines: vec![DocumentLineInput {
                tariff_code: None,
                description: format!("{qty} billed at {amt}"),
                account_id: self.account_id,
                amount: Money::parse(amt, self.units)?,
                tax_code_id: None,
                external_order_line_id: None,
                order_line_id: Some(order_line_id),
                quantity: Some(qty.parse()?),
                dimensions: Vec::new(),
            }],
            tax_lines: None,
        };
        let (p, manager) = (self.payables, self.manager);
        let bill = p.create_bill(self.db, manager, COMPANY, &new).await?;
        let bill = p
            .approve_document(self.db, self.admin, COMPANY, bill.id)
            .await?;
        if bill.status == "posted" {
            return Ok(bill);
        }
        Ok(p.post_document(self.db, manager, COMPANY, bill.id).await?)
    }

    async fn assert_match(&mut self, bill_id: i64, expected: &str) -> Result<()> {
        let doc = self
            .payables
            .get_document(self.db, self.manager, COMPANY, bill_id)
            .await?;
        assert_eq!(doc.match_status.as_deref(), Some(expected));
        Ok(())
    }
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
    let vendor_id: i64 = db.get().await?.query_one(
        "SELECT id FROM finance_payables_vendors WHERE tenant_id=1 AND company_id=$1 AND order_supplier_id=$2",
        &[&COMPANY, &supplier_id],
    ).await?.get(0);
    let stranger = bilibi_finance_walkthrough_fixture::vendors::vendor(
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

    let units = installed.book.minor_units;
    let exp_acct = account("5000");
    let mut w = Walkthrough {
        pool: &pool,
        db,
        services,
        payables: &p,
        manager: &manager,
        admin: &admin,
        account_id: exp_acct,
        units,
    };

    // 3. Receive 6 on line 1 (PO becomes partially_received).
    w.post_receipt(po_id, line1_id, "6").await?;

    // 4. Partially return 2 on line 1 (PO stays partially_received - NO status change!).
    w.post_return(po_id, line1_id, "2", "2 damaged units")
        .await?;
    let po_after_ret1 = read_op(
        w.db,
        services,
        &manager,
        "supply_chain.purchasing.order.get",
        json!({"company_id": COMPANY, "order_id": po_id}),
    )
    .await?;
    assert_eq!(po_after_ret1["record"]["status"], "partially_received");

    // 5. Try to post a supplier bill for 6 (the pre-return quantity) -> Payables MUST hold it!
    let bill1 = p
        .create_bill(
            w.db,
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
                    tariff_code: None,
                    description: "Steel Rod billed for 6".into(),
                    account_id: exp_acct,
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
    let bill1_approved = p.approve_document(w.db, &admin, COMPANY, bill1.id).await?;
    assert_eq!(
        bill1_approved.status, "approved",
        "approve_document must not auto-post when 6 exceeds net received 4"
    );
    let bill1_held = p.post_document(w.db, &manager, COMPANY, bill1.id).await?;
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
    w.post_receipt(po_id, line1_id, "3").await?;
    let bill1_posted = p.post_document(w.db, &manager, COMPANY, bill1.id).await?;
    assert_eq!(bill1_posted.status, "posted");
    assert_eq!(bill1_posted.match_status.as_deref(), Some("matched"));
    println!("PASS subsequent partial receipt (net 7, still partially_received) lets bill 6 match");

    // 7. Receive 10 on line 2 -> match & post a bill for 10 -> then return 4 on line 2!
    //    Already-matched posted bill MUST be flagged as review_needed (not silently kept matched),
    //    and posting a debit note for 4 clears the review back to matched.
    w.post_receipt(po_id, line2_id, "10").await?;

    let bill2 = w
        .bill(vendor_id, "BILL-POSTED-RET", line2_id, "10", "100.00")
        .await?;
    assert_eq!(bill2.status, "posted");
    assert_eq!(bill2.match_status.as_deref(), Some("matched"));

    // Return 4 on line 2 (PO stays partially_received because line 1 has 7 of 10).
    w.post_return(po_id, line2_id, "4", "4 returned after billing")
        .await?;

    let bill2_flagged = p.get_document(w.db, &manager, COMPANY, bill2.id).await?;
    assert_eq!(
        bill2_flagged.match_status.as_deref(),
        Some("review_needed"),
        "already-matched bill must be flagged review_needed after return"
    );
    assert_eq!(bill2_flagged.match_reviews.len(), 1);
    assert_eq!(bill2_flagged.match_reviews[0].status, "open");
    let pinned = read_op(
        w.db,
        services,
        &manager,
        "finance.payables.document.get",
        json!({"company_id": COMPANY, "document_id": bill2.id, "as_of": "2026-12-20"}),
    )
    .await?;
    assert_eq!(pinned["match_reviews"], json!([]));
    assert!(pinned["match_status"].is_null());
    let html = bill_page_html(w.db, services, &manager, bill2.id).await?;
    assert!(
        html.contains("Matched bill needs review"),
        "bill detail page must display review banner"
    );
    println!("PASS already-matched bill flagged review_needed and rendered attention card");

    // Partial debit note for 1 of 4 returned units keeps review open without poisoning tx.mutate.
    w.post_debit_note(bill2.id, line2_id, "DN-RET-1", 1, "10.00")
        .await?;
    w.assert_match(bill2.id, "review_needed").await?;

    // Remaining 3 units clear the review back to matched.
    w.post_debit_note(bill2.id, line2_id, "DN-RET-3", 3, "30.00")
        .await?;
    let bill2_cleared = p.get_document(w.db, &manager, COMPANY, bill2.id).await?;
    assert_eq!(bill2_cleared.match_status.as_deref(), Some("matched"));
    assert_eq!(bill2_cleared.match_reviews[0].status, "resolved");
    println!("PASS debit note for returned quantity resolved match review back to matched");

    // 8. Multi-bill order line: receive 3 more on line 1 (net = 10) and post bill_b for 4.
    w.post_receipt(po_id, line1_id, "3").await?;

    let bill_b = w
        .bill(vendor_id, "BILL-B-4", line1_id, "4", "100.00")
        .await?;
    assert_eq!(bill_b.match_status.as_deref(), Some("matched"));

    // Return 2 (net = 8 < 10) flags both bill1 and bill_b; crediting 2 on bill_b resolves both.
    w.post_return(po_id, line1_id, "2", "Multi-bill return 2")
        .await?;
    w.assert_match(bill1.id, "review_needed").await?;
    w.assert_match(bill_b.id, "review_needed").await?;

    w.post_debit_note(bill_b.id, line1_id, "DN-MB-2A", 2, "50.00")
        .await?;
    w.assert_match(bill1.id, "matched").await?;
    w.assert_match(bill_b.id, "matched").await?;

    // Return 3 (net = 5 < 8) flags both; crediting remaining 2 on bill_b (own net = 0, total = 6 > 5)
    // resolves bill_b while bill1 stays review_needed even after another return drops net to 4.
    w.post_return(po_id, line1_id, "3", "Multi-bill return 3")
        .await?;
    w.assert_match(bill1.id, "review_needed").await?;
    w.assert_match(bill_b.id, "review_needed").await?;

    w.post_debit_note(bill_b.id, line1_id, "DN-MB-2B", 2, "50.00")
        .await?;
    w.assert_match(bill_b.id, "matched").await?;
    w.assert_match(bill1.id, "review_needed").await?;

    w.post_return(po_id, line1_id, "1", "Multi-bill return 1")
        .await?;
    w.assert_match(bill_b.id, "matched").await?;
    w.assert_match(bill1.id, "review_needed").await?;
    println!("PASS multi-bill and full-credit debit note review resolution");

    // 9. A bill line is money, so it is compared with the rounded amount the
    //    order gives: 1.5 at 0.33 is 0.50. One cent more is a real difference.
    let po = write(
        w.db,
        services,
        &manager,
        "supply_chain.purchasing.order.create",
        json!({
            "company_id": COMPANY, "supplier_id": supplier_id, "currency_code": "MYR",
            "lines": [{"description": "Sealant", "quantity": "3", "unit": "kg", "unit_price": "0.33"}]
        }),
    )
    .await?;
    let po_id = po["record"]["id"].as_i64().unwrap();
    let line_id = po["record"]["lines"][0]["id"].as_i64().unwrap();
    for (step, scope) in [
        ("submit", &manager),
        ("approve", &admin),
        ("send", &manager),
    ] {
        let order = read_op(
            w.db,
            services,
            &manager,
            "supply_chain.purchasing.order.get",
            json!({"company_id": COMPANY, "order_id": po_id}),
        )
        .await?;
        let mut input = json!({"company_id": COMPANY, "order_id": po_id});
        if step != "submit" {
            input["expected_revision"] = order["record"]["revision"].clone();
        }
        let key = format!("supply_chain.purchasing.order.{step}");
        write(w.db, services, scope, &key, input).await?;
    }
    w.post_receipt(po_id, line_id, "3").await?;
    let exact = w
        .bill(vendor_id, "BILL-ROUND", line_id, "1.5", "0.50")
        .await?;
    assert_eq!(exact.match_status.as_deref(), Some("matched"));
    let over = w
        .bill(vendor_id, "BILL-CENT", line_id, "1.5", "0.51")
        .await?;
    assert_eq!(over.match_status.as_deref(), Some("held"));
    let held = &over.match_events.last().unwrap().lines[0].exceptions;
    assert!(
        held.len() == 1 && held[0].code == "price_differs",
        "{held:?}"
    );
    println!("PASS 1.5 at 0.33 billed 0.50 matches; 0.51 is held: {held:?}");
    w.billing_history(supplier_id, vendor_id).await?;
    w.choosing(supplier_id, vendor_id, stranger).await?;
    w.finance_first(stranger, vendor_id).await?;

    Ok(())
}
