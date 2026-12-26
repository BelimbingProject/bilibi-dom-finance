//! Standalone Finance proof for Commerce v1 order, delivery and return events
//! carrying nullable `tax_code` (`null` for 0%-tax lines, matching Commerce).
//!
//! Runs without Commerce mounted by delivering v1 event envelopes directly to
//! Receivables' registered Base Event subscribers on a fresh disposable DB:
//! - `order_confirmed` + `delivery_delivered` with `tax_code: null, tax_rate: "0"`
//!   alongside a taxed `"STANDARD"` 6% line -> ingests into
//!   `finance_receivables_sales_orders`, drafts an invoice with `tax_code_id: None`
//!   on the untaxed line (identical to manual drafts), checks `document.page`
//!   frozen-at-issue party fields and `sales_delivery` link, and issues cleanly.
//! - `return_received` with `tax_code: null, tax_rate: "0"` -> ingests, drafts a
//!   credit note with `tax_code_id: None`, and issues cleanly.
//! - Money/tax safety refusals: `tax_code: null` with positive `tax_rate: "6"` is
//!   refused on both delivery invoicing and return credit notes; an explicit
//!   missing 0% `tax_code: "MISSING"` is also refused rather than silently dropped.
//! - An order billed over three deliveries: their invoices add up to the order.
use bilibi_agent_api::Registry;
use bilibi_authz::{grants::Grants, SystemScope};
use bilibi_base::events::{Event, Subscriber, SUBSCRIBERS};
use bilibi_finance_ledger::{AccountType, Ledger, NewAccount};
use bilibi_finance_receivables::{ReceivableError, Receivables};
use bilibi_finance_walkthrough_fixture::{install, sign_in, without_step_up, COMPANY};
use bilibi_module_registry::Services;
use serde_json::{json, Value};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

fn subscriber(services: &Services, id: &str) -> Outcome<&'static Subscriber> {
    Ok(services
        .catalog()?
        .entries::<Subscriber>(SUBSCRIBERS)?
        .iter()
        .find(|e| e.id == id)
        .and_then(|e| e.get::<Subscriber>().ok())
        .ok_or_else(|| format!("missing subscriber {id}"))?)
}

async fn deliver_version(
    db: &mut bilibi_database::Db,
    sub: &'static Subscriber,
    sys: &SystemScope,
    seq: i64,
    version: u16,
    name: &str,
    key: &str,
    payload: Value,
) -> Outcome<(usize, Option<bilibi_base::events::Handoff>)> {
    let client = db.get_mut().await?;
    let event = Event {
        id: seq,
        tenant: 1,
        name: name.to_owned(),
        version,
        subject: key.to_owned(),
        key: key.to_owned(),
        payload,
        recorded_at: "2026-03-10T10:00:00.000000Z".to_owned(),
        attempt: 1,
        cause: None,
    };
    let tx = (**client).transaction().await?;
    let changes = sub.handler.handle(&tx, sys, &event).await?;
    let handoff = sub.handler.handoff(&event, &changes);
    let count = changes.len();
    tx.commit().await?;
    Ok((count, handoff))
}

async fn deliver(
    db: &mut bilibi_database::Db,
    sub: &'static Subscriber,
    sys: &SystemScope,
    seq: i64,
    name: &str,
    key: &str,
    payload: Value,
) -> Outcome<usize> {
    Ok(deliver_version(db, sub, sys, seq, 1, name, key, payload)
        .await?
        .0)
}

fn assert_tax_code_refused(err: ReceivableError, expected_fragment: &str, label: &str) {
    match err {
        ReceivableError::Invalid(fields) => {
            assert!(
                fields
                    .iter()
                    .any(|f| f.field == "tax_code" && f.message.contains(expected_fragment)),
                "{label}: expected tax_code error containing {expected_fragment:?}, got {fields:?}"
            );
        }
        other => panic!("{label}: expected Invalid(tax_code), got {other:?}"),
    }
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:43199".into());
    let app = bilibi_web::App::new(&pool, &origin)?;
    let services = &app.services;
    without_step_up(services)?;

    let installed = install(db, services).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let manager = sign_in(db, services, 1, 1).await?;
    let ar = services.get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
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
            "invoice_layout": {
                "address": "10 Jalan Export\n50000 Kuala Lumpur"
            }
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
    ar.create_series(
        db,
        &manager,
        COMPANY,
        &json!({"code":"CN","name":"Credit notes","kind":"credit_note","prefix":"CN-","number_width":4}),
    )
    .await?;
    let standard_tax = ar
        .create_tax_code(
            db,
            &manager,
            COMPANY,
            &json!({"code":"STANDARD","name":"Six percent","rate":"6","account_id":account("2100")}),
        )
        .await?;

    let grants = services.get::<Grants>("base/authz.grants")?;
    for key in [
        "finance.receivables.documents.issue",
        "finance.receivables.payments.post",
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

    let customer_party_id: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT id FROM companies WHERE tenant_id=1 AND code='company_010'",
            &[],
        )
        .await?
        .get(0);

    let orders_sub = subscriber(services, "finance/receivables.sales_orders")?;
    let deliveries_sub = subscriber(services, "finance/receivables.sales_deliveries")?;
    let returns_sub = subscriber(services, "finance/receivables.sales_returns")?;
    let sys = {
        let client = db.get().await?;
        SystemScope::rehydrate(&**client, 1, Some("domain-events")).await?
    };

    // 1. Confirmed order with a 0%-tax line carrying `tax_code: null` alongside a 6% taxed line.
    let order_part = |part_index: i32, line: Value| {
        json!({
            "company_id": COMPANY,
            "order_id": 1001,
            "order_number": "SO-NULL-001",
            "revision": 1,
            "order_status": "confirmed",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": part_index,
            "part_count": 2,
            "lines": [line]
        })
    };
    deliver(
        db,
        orders_sub,
        &sys,
        1,
        "commerce/sales.order_confirmed",
        "so:1001:r1:p1",
        order_part(
            1,
            json!({
                "line_number": 1,
                "product_id": null,
                "description": "Zero-rated export service",
                "quantity": "3",
                "unit_price": "100.00",
                "tax_code": null,
                "tax_rate": "0"
            }),
        ),
    )
    .await?;
    deliver(
        db,
        orders_sub,
        &sys,
        2,
        "commerce/sales.order_confirmed",
        "so:1001:r1:p2",
        order_part(
            2,
            json!({
                "line_number": 2,
                "product_id": null,
                "description": "Taxable support",
                "quantity": "1",
                "unit_price": "50.00",
                "tax_code": "STANDARD",
                "tax_rate": "6"
            }),
        ),
    )
    .await?;

    let orders = ar.sales_orders(db, &manager, COMPANY, 0, 100).await?;
    assert_eq!(orders.len(), 1, "order with nullable tax_code must ingest");
    assert_eq!(orders[0].order_number, "SO-NULL-001");
    assert_eq!(orders[0].waiting_reason, "");

    // 2. Deliver both lines and draft the invoice.
    let delivery_part = |part_index: i32, order_line_number: i32, qty: &str| {
        json!({
            "company_id": COMPANY,
            "delivery_id": 2001,
            "delivery_number": "DO-NULL-001",
            "revision": 1,
            "status": "delivered",
            "order_id": 1001,
            "order_number": "SO-NULL-001",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "reference": "AWB-NULL-001",
            "part_index": part_index,
            "part_count": 2,
            "lines": [{
                "line_number": part_index,
                "order_line_number": order_line_number,
                "product_id": null,
                "ordered_quantity": qty,
                "quantity": qty
            }]
        })
    };
    deliver(
        db,
        deliveries_sub,
        &sys,
        3,
        "commerce/sales.delivery_delivered",
        "do:2001:r1:p1",
        delivery_part(1, 1, "3"),
    )
    .await?;
    deliver(
        db,
        deliveries_sub,
        &sys,
        4,
        "commerce/sales.delivery_delivered",
        "do:2001:r1:p2",
        delivery_part(2, 2, "1"),
    )
    .await?;

    let deliveries = ar.sales_deliveries(db, &manager, COMPANY, 0, 100).await?;
    assert_eq!(deliveries.len(), 1);
    let draft = ar
        .invoice_sales_delivery(db, &manager, COMPANY, deliveries[0].id, None)
        .await?;
    assert_eq!(draft.status, "draft");
    assert_eq!(draft.lines.len(), 2);
    assert_eq!(draft.lines[0].tax_code_id, None);
    assert_eq!(draft.lines[0].tax_rate, None);
    assert_eq!(
        draft.lines[0].tax_amount.shown(installed.book.minor_units),
        "0.00"
    );
    assert_eq!(draft.lines[1].tax_code_id, Some(standard_tax.id));
    assert_eq!(
        draft.lines[1].tax_amount.shown(installed.book.minor_units),
        "3.00"
    );
    assert_eq!(draft.tax_lines.len(), 1);
    assert_eq!(draft.subtotal.shown(installed.book.minor_units), "350.00");
    assert_eq!(draft.tax_total.shown(installed.book.minor_units), "3.00");
    assert_eq!(draft.total.shown(installed.book.minor_units), "353.00");

    // Verify document.page exposes sales_delivery link and frozen-at-issue null party fields on draft.
    let page = registry
        .read(
            db,
            &manager,
            "finance.receivables.document.page",
            &json!({"company_id": COMPANY}),
        )
        .await?;
    let row = &page["result"]["documents"][0];
    assert_eq!(row["id"], draft.id);
    assert!(row["sales_order"].is_null());
    assert_eq!(row["sales_delivery"]["delivery_number"], "DO-NULL-001");
    assert_eq!(row["sales_delivery"]["order_number"], "SO-NULL-001");
    assert!(row["party_code"].is_null());
    assert!(row["party_name"].is_null());

    // Issue the mixed untaxed + taxed invoice and confirm frozen party snapshots populate.
    let issued = ar.issue_document(db, &manager, COMPANY, draft.id).await?;
    assert_eq!(issued.status, "issued");
    assert_eq!(issued.party_code.as_deref(), Some("company_010"));
    assert!(issued.party_name.is_some());

    // 3. Sales return with `tax_code: null, tax_rate: "0"` drafts and issues a credit note cleanly.
    deliver(
        db,
        returns_sub,
        &sys,
        5,
        "commerce/sales.return_received",
        "sr:3001:r1:p1",
        json!({
            "company_id": COMPANY,
            "return_id": 3001,
            "return_number": "SR-NULL-001",
            "revision": 1,
            "status": "received",
            "order_id": 1001,
            "order_number": "SO-NULL-001",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "reason": "Returned untaxed unit",
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "order_line_number": 1,
                "description": "Zero-rated export service",
                "quantity": "2",
                "unit_price": "100.00",
                "tax_code": null,
                "tax_rate": "0"
            }]
        }),
    )
    .await?;
    let returns = ar.sales_returns(db, &manager, COMPANY, 0, 100).await?;
    assert_eq!(returns.len(), 1);
    let legacy_return = returns[0].id;
    let legacy_line = |quantity| {
        json!([{
            "description": "Zero-rated export service",
            "quantity": quantity,
            "unit_price": "100.00",
            "account_id": account("4000")
        }])
    };
    let legacy = ar
        .create_draft(
            db,
            &manager,
            COMPANY,
            &json!({
                "kind": "credit_note",
                "customer_id": issued.customer_id,
                "credited_document_id": issued.id,
                "issue_date": "2026-03-10",
                "description": "Returned untaxed units",
                "lines": legacy_line("2")
            }),
        )
        .await?;
    let legacy = ar
        .update_draft(
            db,
            &manager,
            COMPANY,
            legacy.id,
            &json!({
                "lines": legacy_line("1")
            }),
        )
        .await?;
    {
        let client = db.get_mut().await?;
        let tx = (**client).transaction().await?;
        tx.batch_execute("DROP TABLE finance_receivables_return_credits")
            .await?;
        tx.batch_execute(include_str!(
            "../../../../receivables/migrations/028-discarded-sales-draft-links.sql"
        ))
        .await?;
        tx.execute(
            "UPDATE finance_receivables_sales_returns SET document_id=$1 WHERE tenant_id=1 AND company_id=$2 AND id=$3",
            &[&legacy.id, &COMPANY, &legacy_return],
        ).await?;
        tx.batch_execute(include_str!(
            "../../../../receivables/migrations/029-return-credits.sql"
        ))
        .await?;
        tx.batch_execute(include_str!(
            "../../../../receivables/migrations/030-reopen-discarded-return-credits.sql"
        ))
        .await?;
        tx.batch_execute(include_str!(
            "../../../../receivables/migrations/031-reserve-saved-return-credits.sql"
        ))
        .await?;
        tx.commit().await?;
    }
    let preserved = ar.get_document(db, &manager, COMPANY, legacy.id).await?;
    assert_eq!(preserved.status, "draft");
    assert_eq!(preserved.credited_document_id, Some(issued.id));
    assert_eq!(preserved.lines[0].quantity.normalize().to_string(), "1");
    assert_eq!(
        preserved.sales_return.expect("legacy link").id,
        legacy_return
    );
    let cn_draft = ar
        .credit_sales_return(db, &manager, COMPANY, returns[0].id, None, None)
        .await?;
    assert_ne!(cn_draft.id, legacy.id);
    assert_eq!(cn_draft.lines[0].quantity.normalize().to_string(), "1");
    assert_eq!(
        cn_draft
            .sales_return
            .as_ref()
            .expect("completed link")
            .document_ids,
        [legacy.id, cn_draft.id]
    );
    let retry = ar
        .credit_sales_return(db, &manager, COMPANY, legacy_return, None, None)
        .await?;
    assert_eq!(retry.id, cn_draft.id);
    assert_eq!(cn_draft.kind, "credit_note");
    assert_eq!(cn_draft.status, "draft");
    assert_eq!(cn_draft.credited_document_id, Some(issued.id));
    assert_eq!(cn_draft.lines.len(), 1);
    assert_eq!(cn_draft.lines[0].tax_code_id, None);
    assert_eq!(cn_draft.lines[0].tax_rate, None);
    assert!(cn_draft.tax_lines.is_empty());
    assert_eq!(cn_draft.total.shown(installed.book.minor_units), "100.00");
    let cn_issued = ar
        .issue_document(db, &manager, COMPANY, cn_draft.id)
        .await?;
    assert_eq!(cn_issued.status, "issued");

    // 4. Money & tax safety: taxed line (`tax_rate > 0`) with `tax_code: null` MUST be refused.
    deliver(
        db,
        orders_sub,
        &sys,
        6,
        "commerce/sales.order_confirmed",
        "so:1002:r1:p1",
        json!({
            "company_id": COMPANY,
            "order_id": 1002,
            "order_number": "SO-BAD-TAX",
            "revision": 1,
            "order_status": "confirmed",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "product_id": null,
                "description": "Taxed line missing code",
                "quantity": "1",
                "unit_price": "100.00",
                "tax_code": null,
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
        "do:2002:r1:p1",
        json!({
            "company_id": COMPANY,
            "delivery_id": 2002,
            "delivery_number": "DO-BAD-TAX",
            "revision": 1,
            "status": "delivered",
            "order_id": 1002,
            "order_number": "SO-BAD-TAX",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "order_line_number": 1,
                "product_id": null,
                "ordered_quantity": "1",
                "quantity": "1"
            }]
        }),
    )
    .await?;
    let bad_delivery = ar
        .sales_deliveries(db, &manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|d| d.delivery_id == 2002)
        .expect("copied bad-tax delivery");
    let err = ar
        .invoice_sales_delivery(db, &manager, COMPANY, bad_delivery.id, None)
        .await
        .expect_err("taxed line with null tax_code must be refused");
    assert_tax_code_refused(
        err,
        "active Receivables tax code",
        "delivery null tax_code with 6%",
    );

    deliver(
        db,
        returns_sub,
        &sys,
        8,
        "commerce/sales.return_received",
        "sr:3002:r1:p1",
        json!({
            "company_id": COMPANY,
            "return_id": 3002,
            "return_number": "SR-BAD-TAX",
            "revision": 1,
            "status": "received",
            "order_id": 1001,
            "order_number": "SO-NULL-001",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "order_line_number": 2,
                "description": "Taxed return missing code",
                "quantity": "1",
                "unit_price": "50.00",
                "tax_code": null,
                "tax_rate": "6"
            }]
        }),
    )
    .await?;
    let bad_return = ar
        .sales_returns(db, &manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|r| r.return_id == 3002)
        .expect("copied bad-tax return");
    let err = ar
        .credit_sales_return(db, &manager, COMPANY, bad_return.id, None, Some(issued.id))
        .await
        .expect_err("taxed return line with null tax_code must be refused");
    assert_tax_code_refused(
        err,
        "active Receivables tax code",
        "return null tax_code with 6%",
    );

    // 5. Explicit missing 0% tax code MUST still be refused (never silently dropped).
    deliver(
        db,
        orders_sub,
        &sys,
        9,
        "commerce/sales.order_confirmed",
        "so:1003:r1:p1",
        json!({
            "company_id": COMPANY,
            "order_id": 1003,
            "order_number": "SO-MISSING-ZERO",
            "revision": 1,
            "order_status": "confirmed",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "product_id": null,
                "description": "Explicit missing zero code",
                "quantity": "1",
                "unit_price": "25.00",
                "tax_code": "MISSING_ZERO",
                "tax_rate": "0"
            }]
        }),
    )
    .await?;
    deliver(
        db,
        deliveries_sub,
        &sys,
        10,
        "commerce/sales.delivery_delivered",
        "do:2003:r1:p1",
        json!({
            "company_id": COMPANY,
            "delivery_id": 2003,
            "delivery_number": "DO-MISSING-ZERO",
            "revision": 1,
            "status": "delivered",
            "order_id": 1003,
            "order_number": "SO-MISSING-ZERO",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "order_line_number": 1,
                "product_id": null,
                "ordered_quantity": "1",
                "quantity": "1"
            }]
        }),
    )
    .await?;
    let missing_zero = ar
        .sales_deliveries(db, &manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|d| d.delivery_id == 2003)
        .expect("copied missing-zero delivery");
    let err = ar
        .invoice_sales_delivery(db, &manager, COMPANY, missing_zero.id, None)
        .await
        .expect_err("explicit missing 0% tax_code must still be refused");
    assert_tax_code_refused(
        err,
        "MISSING_ZERO",
        "delivery explicit missing 0% tax_code names code",
    );
    let err = ar
        .invoice_sales_delivery(db, &manager, COMPANY, missing_zero.id, None)
        .await
        .expect_err("explicit missing 0% tax_code must still be refused");
    assert_tax_code_refused(
        err,
        "add or activate",
        "delivery explicit missing 0% tax_code",
    );

    // 6. Exact-case matching for real tax codes: wrong case ("standard" vs "STANDARD") is refused,
    //    and two active tax codes differing only by case ("SST" vs "sst") resolve to their own tax
    //    codes and post tax to their own distinct liability accounts.
    deliver(
        db,
        orders_sub,
        &sys,
        11,
        "commerce/sales.order_confirmed",
        "so:1004:r1:p1",
        json!({
            "company_id": COMPANY,
            "order_id": 1004,
            "order_number": "SO-WRONG-CASE",
            "revision": 1,
            "order_status": "confirmed",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "product_id": null,
                "description": "Wrong-case tax code must not match STANDARD",
                "quantity": "1",
                "unit_price": "100.00",
                "tax_code": "standard",
                "tax_rate": "6"
            }]
        }),
    )
    .await?;
    deliver(
        db,
        deliveries_sub,
        &sys,
        12,
        "commerce/sales.delivery_delivered",
        "do:2004:r1:p1",
        json!({
            "company_id": COMPANY,
            "delivery_id": 2004,
            "delivery_number": "DO-WRONG-CASE",
            "revision": 1,
            "status": "delivered",
            "order_id": 1004,
            "order_number": "SO-WRONG-CASE",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "order_line_number": 1,
                "product_id": null,
                "ordered_quantity": "1",
                "quantity": "1"
            }]
        }),
    )
    .await?;
    let wrong_case_del = ar
        .sales_deliveries(db, &manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|d| d.delivery_id == 2004)
        .expect("copied wrong-case delivery");
    let err = ar
        .invoice_sales_delivery(db, &manager, COMPANY, wrong_case_del.id, None)
        .await
        .expect_err("wrong-case real tax code must be refused");
    assert_tax_code_refused(err, "standard", "wrong-case tax code names code");

    // Two active tax codes differing only by case ("SST" -> 2100, "sst" -> 2110) must each keep
    // their own tax code ID and post tax to their own liability account.
    let second_tax_account = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount {
                code: "2110".into(),
                name: "Service tax payable".into(),
                account_type: AccountType::Liability,
                parent_id: None,
                active: true,
                retained_earnings: false,
            },
        )
        .await?;
    let upper_sst = ar
        .create_tax_code(
            db,
            &manager,
            COMPANY,
            &json!({"code": "SST", "name": "Sales tax 6%", "rate": "6", "account_id": account("2100")}),
        )
        .await?;
    let lower_sst = ar
        .create_tax_code(
            db,
            &manager,
            COMPANY,
            &json!({"code": "sst", "name": "Service tax 6%", "rate": "6", "account_id": second_tax_account.id}),
        )
        .await?;
    assert_ne!(upper_sst.id, lower_sst.id);
    assert_ne!(account("2100"), second_tax_account.id);

    deliver(
        db,
        orders_sub,
        &sys,
        19,
        "commerce/sales.order_confirmed",
        "so:1007:r1:p1",
        json!({
            "company_id": COMPANY,
            "order_id": 1007,
            "order_number": "SO-CASE-SPLIT",
            "revision": 1,
            "order_status": "confirmed",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 1,
            "part_count": 2,
            "lines": [{
                "line_number": 1,
                "product_id": null,
                "description": "Upper SST goods",
                "quantity": "1",
                "unit_price": "100.00",
                "tax_code": "SST",
                "tax_rate": "6"
            }]
        }),
    )
    .await?;
    deliver(
        db,
        orders_sub,
        &sys,
        20,
        "commerce/sales.order_confirmed",
        "so:1007:r1:p2",
        json!({
            "company_id": COMPANY,
            "order_id": 1007,
            "order_number": "SO-CASE-SPLIT",
            "revision": 1,
            "order_status": "confirmed",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 2,
            "part_count": 2,
            "lines": [{
                "line_number": 2,
                "product_id": null,
                "description": "Lower sst services",
                "quantity": "1",
                "unit_price": "200.00",
                "tax_code": "sst",
                "tax_rate": "6"
            }]
        }),
    )
    .await?;
    deliver(
        db,
        deliveries_sub,
        &sys,
        21,
        "commerce/sales.delivery_delivered",
        "do:2007:r1:p1",
        json!({
            "company_id": COMPANY,
            "delivery_id": 2007,
            "delivery_number": "DO-CASE-SPLIT",
            "revision": 1,
            "status": "delivered",
            "order_id": 1007,
            "order_number": "SO-CASE-SPLIT",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "part_index": 1,
            "part_count": 2,
            "lines": [{
                "line_number": 1,
                "order_line_number": 1,
                "product_id": null,
                "ordered_quantity": "1",
                "quantity": "1"
            }]
        }),
    )
    .await?;
    deliver(
        db,
        deliveries_sub,
        &sys,
        22,
        "commerce/sales.delivery_delivered",
        "do:2007:r1:p2",
        json!({
            "company_id": COMPANY,
            "delivery_id": 2007,
            "delivery_number": "DO-CASE-SPLIT",
            "revision": 1,
            "status": "delivered",
            "order_id": 1007,
            "order_number": "SO-CASE-SPLIT",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "part_index": 2,
            "part_count": 2,
            "lines": [{
                "line_number": 2,
                "order_line_number": 2,
                "product_id": null,
                "ordered_quantity": "1",
                "quantity": "1"
            }]
        }),
    )
    .await?;
    let split_del = ar
        .sales_deliveries(db, &manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|d| d.delivery_id == 2007)
        .expect("copied case-split delivery");
    let split_draft = ar
        .invoice_sales_delivery(db, &manager, COMPANY, split_del.id, None)
        .await?;
    assert_eq!(split_draft.lines.len(), 2);
    assert_eq!(split_draft.lines[0].tax_code_id, Some(upper_sst.id));
    assert_eq!(split_draft.lines[1].tax_code_id, Some(lower_sst.id));
    let split_issued = ar
        .issue_document(db, &manager, COMPANY, split_draft.id)
        .await?;
    let split_entry_id = split_issued
        .ledger_entry_id
        .expect("issued case-split invoice must post a ledger entry");
    let split_entry = ledger
        .get_entry(db, &manager, COMPANY, split_entry_id)
        .await?;
    let upper_credit: rust_decimal::Decimal = split_entry
        .lines
        .iter()
        .filter(|l| l.account_id == account("2100"))
        .map(|l| l.credit.amount())
        .sum();
    let lower_credit: rust_decimal::Decimal = split_entry
        .lines
        .iter()
        .filter(|l| l.account_id == second_tax_account.id)
        .map(|l| l.credit.amount())
        .sum();
    assert_eq!(
        upper_credit,
        rust_decimal::Decimal::new(600, 2),
        "SST (6% of 100.00) must post 6.00 to account 2100, got {split_entry:?}"
    );
    assert_eq!(
        lower_credit,
        rust_decimal::Decimal::new(1200, 2),
        "sst (6% of 200.00) must post 12.00 to account 2110, got {split_entry:?}"
    );

    // 7. Deactivate all tax codes so ZERO active Finance tax codes exist; "NONE" / "none" at 0% must still succeed.
    for tax_id in [standard_tax.id, upper_sst.id, lower_sst.id] {
        ar.update_tax_code(db, &manager, COMPANY, tax_id, &json!({"active": false}))
            .await?;
    }
    deliver(
        db,
        orders_sub,
        &sys,
        13,
        "commerce/sales.order_confirmed",
        "so:1005:r1:p1",
        json!({
            "company_id": COMPANY,
            "order_id": 1005,
            "order_number": "SO-NONE-ZERO",
            "revision": 1,
            "order_status": "confirmed",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 1,
            "part_count": 2,
            "lines": [{
                "line_number": 1,
                "product_id": null,
                "description": "Untaxed item upper NONE",
                "quantity": "2",
                "unit_price": "40.00",
                "tax_code": "NONE",
                "tax_rate": "0"
            }]
        }),
    )
    .await?;
    deliver(
        db,
        orders_sub,
        &sys,
        14,
        "commerce/sales.order_confirmed",
        "so:1005:r1:p2",
        json!({
            "company_id": COMPANY,
            "order_id": 1005,
            "order_number": "SO-NONE-ZERO",
            "revision": 1,
            "order_status": "confirmed",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 2,
            "part_count": 2,
            "lines": [{
                "line_number": 2,
                "product_id": null,
                "description": "Untaxed item lower none",
                "quantity": "1",
                "unit_price": "20.00",
                "tax_code": "none",
                "tax_rate": "0"
            }]
        }),
    )
    .await?;
    deliver(
        db,
        deliveries_sub,
        &sys,
        15,
        "commerce/sales.delivery_delivered",
        "do:2005:r1:p1",
        json!({
            "company_id": COMPANY,
            "delivery_id": 2005,
            "delivery_number": "DO-NONE-ZERO",
            "revision": 1,
            "status": "delivered",
            "order_id": 1005,
            "order_number": "SO-NONE-ZERO",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "part_index": 1,
            "part_count": 2,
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
    deliver(
        db,
        deliveries_sub,
        &sys,
        16,
        "commerce/sales.delivery_delivered",
        "do:2005:r1:p2",
        json!({
            "company_id": COMPANY,
            "delivery_id": 2005,
            "delivery_number": "DO-NONE-ZERO",
            "revision": 1,
            "status": "delivered",
            "order_id": 1005,
            "order_number": "SO-NONE-ZERO",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "part_index": 2,
            "part_count": 2,
            "lines": [{
                "line_number": 2,
                "order_line_number": 2,
                "product_id": null,
                "ordered_quantity": "1",
                "quantity": "1"
            }]
        }),
    )
    .await?;
    let none_del = ar
        .sales_deliveries(db, &manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|d| d.delivery_id == 2005)
        .expect("copied NONE-0% delivery");
    let none_draft = ar
        .invoice_sales_delivery(db, &manager, COMPANY, none_del.id, None)
        .await?;
    assert_eq!(none_draft.lines.len(), 2);
    assert_eq!(none_draft.lines[0].tax_code_id, None);
    assert_eq!(none_draft.lines[1].tax_code_id, None);
    assert_eq!(none_draft.tax_total.amount(), rust_decimal::Decimal::ZERO);
    assert_eq!(
        none_draft.total.amount(),
        rust_decimal::Decimal::new(10000, 2)
    );

    // `tax_code: "NONE"` with positive tax_rate MUST still be refused.
    deliver(
        db,
        orders_sub,
        &sys,
        17,
        "commerce/sales.order_confirmed",
        "so:1006:r1:p1",
        json!({
            "company_id": COMPANY,
            "order_id": 1006,
            "order_number": "SO-NONE-TAXED",
            "revision": 1,
            "order_status": "confirmed",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "product_id": null,
                "description": "Invalid NONE with 6%",
                "quantity": "1",
                "unit_price": "100.00",
                "tax_code": "NONE",
                "tax_rate": "6"
            }]
        }),
    )
    .await?;
    deliver(
        db,
        deliveries_sub,
        &sys,
        18,
        "commerce/sales.delivery_delivered",
        "do:2006:r1:p1",
        json!({
            "company_id": COMPANY,
            "delivery_id": 2006,
            "delivery_number": "DO-NONE-TAXED",
            "revision": 1,
            "status": "delivered",
            "order_id": 1006,
            "order_number": "SO-NONE-TAXED",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "order_line_number": 1,
                "product_id": null,
                "ordered_quantity": "1",
                "quantity": "1"
            }]
        }),
    )
    .await?;
    let bad_none_del = ar
        .sales_deliveries(db, &manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|d| d.delivery_id == 2006)
        .expect("copied NONE-6% delivery");
    let err = ar
        .invoice_sales_delivery(db, &manager, COMPANY, bad_none_del.id, None)
        .await
        .expect_err("NONE with positive tax_rate must be refused");
    assert_tax_code_refused(
        err,
        "NONE or blank is only valid when the tax rate is 0",
        "delivery NONE with 6%",
    );

    // An order of 3 x 1.25 at 6% is 3.75 + 0.23. Billed one at a time, each
    // third alone would be 1.25 + 0.08, a cent more than was ordered. That holds
    // after another line of the order is invoiced and its tax code deactivated.
    for tax_id in [standard_tax.id, upper_sst.id] {
        ar.update_tax_code(db, &manager, COMPANY, tax_id, &json!({"active": true}))
            .await?;
    }
    deliver(
        db,
        orders_sub,
        &sys,
        19,
        "commerce/sales.order_confirmed",
        "so:1011:r1:p1",
        json!({
            "company_id": COMPANY,
            "order_id": 1011,
            "order_number": "SO-PARTS",
            "revision": 1,
            "order_status": "confirmed",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 1,
            "part_count": 2,
            "lines": [{
                "line_number": 1,
                "product_id": null,
                "description": "Bracket",
                "quantity": "3",
                "unit_price": "1.25",
                "tax_code": "STANDARD",
                "tax_rate": "6"
            }]
        }),
    )
    .await?;
    deliver(
        db,
        orders_sub,
        &sys,
        23,
        "commerce/sales.order_confirmed",
        "so:1011:r1:p2",
        json!({
            "company_id": COMPANY,
            "order_id": 1011,
            "order_number": "SO-PARTS",
            "revision": 1,
            "order_status": "confirmed",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 2,
            "part_count": 2,
            "lines": [{
                "line_number": 2,
                "product_id": null,
                "description": "Fitting",
                "quantity": "1",
                "unit_price": "100.00",
                "tax_code": "SST",
                "tax_rate": "6"
            }]
        }),
    )
    .await?;
    deliver(
        db,
        deliveries_sub,
        &sys,
        24,
        "commerce/sales.delivery_delivered",
        "do:2020:r1:p1",
        json!({
            "company_id": COMPANY,
            "delivery_id": 2020,
            "delivery_number": "DO-FITTING",
            "revision": 1,
            "status": "delivered",
            "order_id": 1011,
            "order_number": "SO-PARTS",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "order_line_number": 2,
                "product_id": null,
                "ordered_quantity": "1",
                "quantity": "1"
            }]
        }),
    )
    .await?;
    let fitting = ar
        .sales_deliveries(db, &manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|d| d.delivery_id == 2020)
        .expect("copied fitting delivery");
    let fitting_draft = ar
        .invoice_sales_delivery(db, &manager, COMPANY, fitting.id, None)
        .await?;
    ar.issue_document(db, &manager, COMPANY, fitting_draft.id)
        .await?;
    let returned = |id: i64, quantity: &str| {
        json!({
            "company_id":COMPANY,"return_id":id,"return_number":format!("SR-{id}"),
            "revision":1,"status":"received","order_id":1011,"order_number":"SO-PARTS",
            "order_revision":1,"customer_kind":"company","customer_id":customer_party_id,
            "currency_code":"MYR","part_index":1,"part_count":1,
            "lines":[{"line_number":1,"order_line_number":1,"description":"Bracket",
                "quantity":quantity,"unit_price":"1.25","tax_code":"STANDARD","tax_rate":"6"}]
        })
    };
    deliver(
        db,
        returns_sub,
        &sys,
        81,
        "commerce/sales.return_received",
        "sr:3081:r1:p1",
        returned(3081, "2"),
    )
    .await?;
    let split = ar
        .sales_returns(db, &manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|r| r.return_id == 3081)
        .expect("copied two-unit return")
        .id;
    for choice in [None, Some(fitting_draft.id), Some(issued.id)] {
        let result = ar
            .credit_sales_return(db, &manager, COMPANY, split, None, choice)
            .await;
        assert!(
            matches!(result, Err(ReceivableError::Invalid(_))),
            "only the fitting is invoiced"
        );
    }
    ar.update_tax_code(
        db,
        &manager,
        COMPANY,
        upper_sst.id,
        &json!({"active": false}),
    )
    .await?;
    let mut taxes = Vec::new();
    let mut billed = Vec::new();
    for part in 1..=3_i64 {
        deliver(
            db,
            deliveries_sub,
            &sys,
            19 + part,
            "commerce/sales.delivery_delivered",
            &format!("do:{}:r1:p1", 2010 + part),
            json!({
                "company_id": COMPANY,
                "delivery_id": 2010 + part,
                "delivery_number": format!("DO-PART-{part}"),
                "revision": 1,
                "status": "delivered",
                "order_id": 1011,
                "order_number": "SO-PARTS",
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
                    "quantity": "1"
                }]
            }),
        )
        .await?;
        let delivery = ar
            .sales_deliveries(db, &manager, COMPANY, 0, 100)
            .await?
            .into_iter()
            .find(|d| d.delivery_id == 2010 + part)
            .expect("copied part delivery");
        let draft = ar
            .invoice_sales_delivery(db, &manager, COMPANY, delivery.id, None)
            .await?;
        assert_eq!(draft.subtotal.shown(installed.book.minor_units), "1.25");
        taxes.push(draft.tax_total.shown(installed.book.minor_units));
        billed.push(ar.issue_document(db, &manager, COMPANY, draft.id).await?);
    }
    assert_eq!(taxes, ["0.08", "0.07", "0.08"]);
    assert!(
        matches!(
            ar.credit_sales_return(db, &manager, COMPANY, split, None, Some(billed[0].id))
                .await,
            Err(ReceivableError::Invalid(_))
        ),
        "one delivery cannot cover two units"
    );
    let first = ar
        .credit_sales_return(db, &manager, COMPANY, split, None, None)
        .await?;
    let ids = first.sales_return.expect("linked draft").document_ids;
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], first.id);
    let retry = ar
        .credit_sales_return(db, &manager, COMPANY, split, None, None)
        .await?;
    assert_eq!(retry.sales_return.expect("linked retry").document_ids, ids);
    for attrs in [
        json!({"credited_document_id": billed[1].id}),
        json!({"lines": [{"description": "Rounded delivery", "quantity": "2", "unit_price": "1.25"}]}),
    ] {
        let refusal = ar
            .update_draft(db, &manager, COMPANY, first.id, &attrs)
            .await
            .unwrap_err();
        assert!(
            matches!(refusal, ReceivableError::Invalid(fields) if fields.iter().any(|field|
            field.message.contains("Delete this draft and raise it again")))
        );
    }
    ar.discard_draft(db, &manager, COMPANY, ids[1]).await?;
    let replacement = ar
        .credit_sales_return(db, &manager, COMPANY, split, None, None)
        .await?;
    assert_ne!(replacement.id, ids[1]);
    assert_eq!(replacement.credited_document_id, Some(billed[1].id));
    assert_eq!(replacement.lines[0].quantity.normalize().to_string(), "1");
    assert!(replacement
        .sales_return
        .expect("linked replacement")
        .document_ids
        .contains(&first.id));
    // The first two invoices are reserved even while both notes are drafts.
    deliver(
        db,
        returns_sub,
        &sys,
        82,
        "commerce/sales.return_received",
        "sr:3082:r1:p1",
        returned(3082, "1"),
    )
    .await?;
    let last = ar
        .sales_returns(db, &manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|r| r.return_id == 3082)
        .expect("copied last return")
        .id;
    let series = ar.create_series(
        db, &manager, COMPANY,
        &json!({"code":"RP","name":"Receipts","kind":"payment","prefix":"RP-","number_width":4}),
    ).await?;
    let payment = ar.record_payment(
        db, &manager, COMPANY,
        &json!({
        "series_id":series.id,"customer_id":billed[2].customer_id,"payment_date":"2026-03-10",
        "amount":"1.33","deposit_account_id":account("1000"),
        "allocations":[{"document_id":billed[2].id,"amount":"1.33"}]
    }),).await?;
    let refusal = ar
        .credit_sales_return(db, &manager, COMPANY, last, None, None)
        .await
        .unwrap_err();
    let reference = billed[2]
        .document_reference
        .as_deref()
        .expect("issued invoice");
    assert!(
        matches!(&refusal, ReceivableError::Invalid(fields) if fields.iter().any(|f|
            f.message.contains("MYR 1.33") && f.message.contains(reference))),
        "{refusal:?}"
    );
    ar.reverse_payment(
        db,
        &manager,
        COMPANY,
        payment.id,
        &json!({"reversal_date":"2026-03-11","reason":"Customer returned the goods"}),
    )
    .await?;
    let third = ar
        .credit_sales_return(db, &manager, COMPANY, last, None, None)
        .await?;
    assert_eq!(third.issue_date.as_deref(), Some("2026-03-11"));
    for (index, id) in [first.id, replacement.id, third.id].into_iter().enumerate() {
        let credit = ar.issue_document(db, &manager, COMPANY, id).await?;
        assert_eq!(credit.credited_document_id, Some(billed[index].id));
        assert_eq!(
            credit.sales_return.expect("linked credit").id,
            if index == 2 { last } else { split }
        );
        assert_eq!(
            credit.tax_total.shown(installed.book.minor_units),
            taxes[index]
        );
        assert_eq!(
            ar.get_document(db, &manager, COMPANY, billed[index].id)
                .await?
                .outstanding,
            Some(bilibi_finance_ledger::Money::ZERO)
        );
    }
    println!("Return split across invoices, retry, paid balance and reversal passed");
    println!("order of 3.75 + 0.23 billed in three deliveries: tax {taxes:?}");

    deliver(
        db,
        orders_sub,
        &sys,
        30,
        "commerce/sales.order_confirmed",
        "so:1012:r1:p1",
        json!({
            "company_id": COMPANY,
            "order_id": 1012,
            "order_number": "SO-STATED",
            "revision": 1,
            "order_status": "confirmed",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "product_id": null,
                "description": "Panel",
                "quantity": "3",
                "unit_price": "10.00",
                "subtotal": "27.00",
                "tax_code": null,
                "tax_rate": "0"
            }]
        }),
    )
    .await?;
    for part in 1..=3_i64 {
        deliver(
            db,
            deliveries_sub,
            &sys,
            30 + part,
            "commerce/sales.delivery_delivered",
            &format!("do:{}:r1:p1", 2030 + part),
            json!({
                "company_id": COMPANY,
                "delivery_id": 2030 + part,
                "delivery_number": format!("DO-STATED-{part}"),
                "revision": 1,
                "status": "delivered",
                "order_id": 1012,
                "order_number": "SO-STATED",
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
                    "quantity": "1"
                }]
            }),
        )
        .await?;
        let delivery = ar
            .sales_deliveries(db, &manager, COMPANY, 0, 100)
            .await?
            .into_iter()
            .find(|d| d.delivery_id == 2030 + part)
            .expect("copied stated-subtotal delivery");
        let draft = ar
            .invoice_sales_delivery(db, &manager, COMPANY, delivery.id, None)
            .await?;
        assert_eq!(draft.subtotal.shown(installed.book.minor_units), "10.00");
    }

    // Version 2 tax-inclusive events: invoice_requested, order_confirmed +
    // order_status_changed (order invoice + 3-part delivery split), and return_received.
    let invoice_req_sub = subscriber(services, "finance/receivables.invoice_requests")?;
    let (_, v1_handoff) = deliver_version(
        db,
        invoice_req_sub,
        &sys,
        40,
        1,
        "commerce/sales.invoice_requested",
        "inv:quotation:9100:1",
        json!({
            "company_id": COMPANY,
            "id": 9100,
            "kind": "quotation",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "lines": [{
                "description": "v1 net line ignores stray inclusive flag",
                "quantity": "1",
                "unit_price": "12.00",
                "price_includes_tax": true,
                "tax_code": "STANDARD",
                "tax_rate": "6"
            }]
        }),
    )
    .await?;
    assert!(
        v1_handoff.expect("v1 handoff").args["lines"][0]
            .get("price_includes_tax")
            .is_none(),
        "v1 invoice_requested must never pass price_includes_tax through"
    );
    let (_, v2_handoff) = deliver_version(
        db,
        invoice_req_sub,
        &sys,
        41,
        2,
        "commerce/sales.invoice_requested",
        "inv:quotation:9101:1",
        json!({
            "company_id": COMPANY,
            "id": 9101,
            "kind": "quotation",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "subtotal": "11.32",
            "tax_total": "0.68",
            "total": "12.00",
            "lines": [{
                "description": "v2 shelf item",
                "quantity": "1",
                "unit_price": "12.00",
                "price_includes_tax": true,
                "tax_code": "STANDARD",
                "tax_rate": "6",
                "subtotal": "11.32",
                "tax_total": "0.68",
                "total": "12.00"
            }]
        }),
    )
    .await?;
    let v2_args = v2_handoff.expect("v2 handoff").args;
    assert_eq!(v2_args["lines"][0]["price_includes_tax"], json!(true));
    let v2_req_draft = ar
        .create_draft(
            db,
            &manager,
            COMPANY,
            &json!({
                "kind": "invoice",
                "source_kind": "commerce/quotation",
                "source_id": v2_args["id"],
                "customer_record_kind": v2_args["customer_kind"],
                "customer_record_id": v2_args["customer_id"],
                "currency_code": v2_args["currency_code"],
                "lines": v2_args["lines"],
            }),
        )
        .await?;
    assert!(v2_req_draft.lines[0].price_includes_tax);
    assert_eq!(
        v2_req_draft.subtotal.shown(installed.book.minor_units),
        "11.32"
    );
    assert_eq!(
        v2_req_draft.tax_total.shown(installed.book.minor_units),
        "0.68"
    );
    assert_eq!(
        v2_req_draft.total.shown(installed.book.minor_units),
        "12.00"
    );

    // v2 order_confirmed + order_status_changed -> order invoice + v2 return_received credit note.
    let v2_order_payload = json!({
        "company_id": COMPANY,
        "order_id": 1020,
        "order_number": "SO-V2-INCL-1",
        "revision": 1,
        "order_status": "confirmed",
        "customer_kind": "company",
        "customer_id": customer_party_id,
        "currency_code": "MYR",
        "subtotal": "11.32",
        "tax_total": "0.68",
        "total": "12.00",
        "part_index": 1,
        "part_count": 1,
        "lines": [{
            "line_number": 1,
            "product_id": null,
            "description": "Counter loaf",
            "quantity": "1",
            "unit_price": "12.00",
            "price_includes_tax": true,
            "tax_code": "STANDARD",
            "tax_rate": "6",
            "subtotal": "11.32",
            "tax_total": "0.68",
            "total": "12.00"
        }]
    });
    deliver_version(
        db,
        orders_sub,
        &sys,
        42,
        2,
        "commerce/sales.order_status_changed",
        "so:1020:r1:status:p1",
        v2_order_payload.clone(),
    )
    .await?;
    deliver_version(
        db,
        orders_sub,
        &sys,
        43,
        2,
        "commerce/sales.order_confirmed",
        "so:1020:r1:confirmed:p1",
        v2_order_payload,
    )
    .await?;
    let v2_order = ar
        .sales_orders(db, &manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|o| o.order_id == 1020)
        .expect("copied v2 order");
    let v2_order_draft = ar
        .invoice_sales_order(db, &manager, COMPANY, v2_order.id, None)
        .await?;
    assert_eq!(
        v2_order_draft.subtotal.shown(installed.book.minor_units),
        "11.32"
    );
    assert_eq!(
        v2_order_draft.tax_total.shown(installed.book.minor_units),
        "0.68"
    );
    assert_eq!(
        v2_order_draft.total.shown(installed.book.minor_units),
        "12.00"
    );
    let v2_order_issued = ar
        .issue_document(db, &manager, COMPANY, v2_order_draft.id)
        .await?;
    assert_eq!(v2_order_issued.status, "issued");

    deliver_version(
        db,
        returns_sub,
        &sys,
        44,
        2,
        "commerce/sales.return_received",
        "sr:3020:r1:p1",
        json!({
            "company_id": COMPANY,
            "return_id": 3020,
            "return_number": "SR-V2-INCL-1",
            "revision": 1,
            "status": "received",
            "order_id": 1020,
            "order_number": "SO-V2-INCL-1",
            "order_revision": 1,
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "reason": "Counter sale undone",
            "subtotal": "11.32",
            "tax_total": "0.68",
            "total": "12.00",
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "order_line_number": 1,
                "description": "Counter loaf",
                "quantity": "1",
                "unit_price": "12.00",
                "price_includes_tax": true,
                "tax_code": "STANDARD",
                "tax_rate": "6",
                "subtotal": "11.32",
                "tax_total": "0.68",
                "total": "12.00"
            }]
        }),
    )
    .await?;
    let v2_return = ar
        .sales_returns(db, &manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|r| r.return_id == 3020)
        .expect("copied v2 return");
    let v2_cn = ar
        .credit_sales_return(db, &manager, COMPANY, v2_return.id, None, None)
        .await?;
    assert_eq!(v2_cn.credited_document_id, Some(v2_order_issued.id));
    assert_eq!(v2_cn.subtotal.shown(installed.book.minor_units), "11.32");
    assert_eq!(v2_cn.tax_total.shown(installed.book.minor_units), "0.68");
    assert_eq!(v2_cn.total.shown(installed.book.minor_units), "12.00");
    let v2_cn_issued = ar.issue_document(db, &manager, COMPANY, v2_cn.id).await?;
    assert_eq!(v2_cn_issued.status, "issued");

    // v2 order_confirmed + 3 partial deliveries of 3 x 10.00 @ 6% inclusive (28.30 + 1.70 = 30.00).
    deliver_version(
        db,
        orders_sub,
        &sys,
        45,
        2,
        "commerce/sales.order_confirmed",
        "so:1021:r1:p1",
        json!({
            "company_id": COMPANY,
            "order_id": 1021,
            "order_number": "SO-V2-SPLIT",
            "revision": 1,
            "order_status": "confirmed",
            "customer_kind": "company",
            "customer_id": customer_party_id,
            "currency_code": "MYR",
            "subtotal": "28.30",
            "tax_total": "1.70",
            "total": "30.00",
            "part_index": 1,
            "part_count": 1,
            "lines": [{
                "line_number": 1,
                "product_id": null,
                "description": "Pastry box",
                "quantity": "3",
                "unit_price": "10.00",
                "price_includes_tax": true,
                "tax_code": "STANDARD",
                "tax_rate": "6",
                "subtotal": "28.30",
                "tax_total": "1.70",
                "total": "30.00"
            }]
        }),
    )
    .await?;
    let mut v2_nets = Vec::new();
    let mut v2_taxes = Vec::new();
    let mut v2_totals = Vec::new();
    for part in 1..=3_i64 {
        deliver(
            db,
            deliveries_sub,
            &sys,
            45 + part,
            "commerce/sales.delivery_delivered",
            &format!("do:{}:r1:p1", 2040 + part),
            json!({
                "company_id": COMPANY,
                "delivery_id": 2040 + part,
                "delivery_number": format!("DO-V2-SPLIT-{part}"),
                "revision": 1,
                "status": "delivered",
                "order_id": 1021,
                "order_number": "SO-V2-SPLIT",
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
                    "quantity": "1"
                }]
            }),
        )
        .await?;
        let delivery = ar
            .sales_deliveries(db, &manager, COMPANY, 0, 100)
            .await?
            .into_iter()
            .find(|d| d.delivery_id == 2040 + part)
            .expect("copied v2 split delivery");
        let draft = ar
            .invoice_sales_delivery(db, &manager, COMPANY, delivery.id, None)
            .await?;
        v2_nets.push(draft.subtotal.shown(installed.book.minor_units));
        v2_taxes.push(draft.tax_total.shown(installed.book.minor_units));
        v2_totals.push(draft.total.shown(installed.book.minor_units));
    }
    assert_eq!(v2_nets, ["9.43", "9.44", "9.43"]);
    assert_eq!(v2_taxes, ["0.57", "0.56", "0.57"]);
    assert_eq!(v2_totals, ["10.00", "10.00", "10.00"]);

    println!("PASS Commerce v1 and v2 order/delivery/return/invoice_requested events ingested, drafted, issued, and tax-inclusive totals matched to the cent");
    Ok(())
}
