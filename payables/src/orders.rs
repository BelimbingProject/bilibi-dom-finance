//! Payables' own copy of the order source, replacing Bilimbi's runtime
//! `OrderSource`. Supply Chain's documented domain events feed it; their
//! publisher is named only by event name, never by crate, descriptor edge,
//! port or SQL, so Finance composes and boots without Supply Chain and then
//! simply receives nothing. Payloads parse into this module's own types.
use crate::store::{self, Table};
use crate::*;
use bilibi_authz::SystemScope;
use bilibi_database::{Change, Result as DbResult};
use bilibi_events::{Event, Events, On, Subscribe, Subscriber, SubscriberFuture, SUBSCRIBERS};
use bilibi_module_registry::{Contribution, Provenance};
use serde_json::{json, Value};
use tokio_postgres::Transaction;

// Supply Chain Receiving's event contract, version 1 (its receiving/README.md).
const GOODS_RECEIVED: &str = "supply_chain/receiving.goods_received";
const RECEIPT_REVERSED: &str = "supply_chain/receiving.receipt_reversed";
// Supply Chain Purchasing's order event contract, version 1 (its
// purchasing/README.md, "Order events v1").
const ORDER_STATUS_CHANGED: &str = "supply_chain/purchasing.order_status_changed";
const ORDER_APPROVED: &str = "supply_chain/purchasing.order_approved";
const ORDER_AMENDED: &str = "supply_chain/purchasing.order_amended";
/// Every event the copy reads. The order source is available only while all
/// of them are mounted event types: a line cannot name an order line before,
/// and a bill naming one is held as `order_source_unavailable`.
const SOURCE_EVENTS: [&str; 5] = [
    GOODS_RECEIVED,
    RECEIPT_REVERSED,
    ORDER_STATUS_CHANGED,
    ORDER_APPROVED,
    ORDER_AMENDED,
];

pub(crate) fn available(events: &Events) -> bool {
    SOURCE_EVENTS
        .iter()
        .all(|name| events.event_types().any(|mounted| mounted == *name))
}

inventory::submit! { Contribution::new(SUBSCRIBERS, "finance/payables.goods_receipts", Provenance { module: MODULE, source: file!(), line: line!() }, &Subscriber {
    events: &[On { event: GOODS_RECEIVED, versions: &[1] }, On { event: RECEIPT_REVERSED, versions: &[1] }],
    handler: &GoodsReceipts,
}) }

inventory::submit! { Contribution::new(SUBSCRIBERS, "finance/payables.purchase_orders", Provenance { module: MODULE, source: file!(), line: line!() }, &Subscriber {
    events: &[
        On { event: ORDER_STATUS_CHANGED, versions: &[1] },
        On { event: ORDER_APPROVED, versions: &[1] },
        On { event: ORDER_AMENDED, versions: &[1] },
    ],
    handler: &PurchaseOrders,
}) }

#[derive(Deserialize)]
struct OrderSnapshot {
    company_id: i64,
    order_id: i64,
    order_number: i64,
    #[serde(default)]
    supplier_id: Option<i64>,
    supplier_party_kind: Option<String>,
    supplier_party_id: Option<i64>,
    lines: Vec<OrderLineFacts>,
}
#[derive(Deserialize)]
struct OrderLineFacts {
    id: i64,
    quantity: String,
    unit_price: String,
    currency_code: String,
    order_status: String,
    superseded_by_amendment_id: Option<i64>,
    unit: Option<String>,
    #[serde(default)]
    received_quantity: Option<String>,
    #[serde(default)]
    already_billed_quantity: Option<String>,
}

/// One part of an order snapshot: an order line (current or superseded) as
/// the order stands after a transition, approval or amendment. Each part
/// describes the final state and delivery keeps an order's parts in order,
/// so the latest part's facts replace what the copy held; an empty part (an
/// empty draft cancelled) changes nothing.
struct PurchaseOrders;
impl Subscribe for PurchaseOrders {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            let order: OrderSnapshot =
                serde_json::from_value(event.payload.clone()).map_err(|_| Error::Invalid)?;
            let tenant = scope.tenant();
            // Serialize projection changes with the reviewed Payables write.
            // Delivery retains its system authorization and archive policy.
            tx.query_opt(
                "SELECT id FROM companies WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
                &[&tenant, &order.company_id],
            )
            .await?;
            let mut changes = Vec::new();
            if let (Some(supplier), Some(kind), Some(id)) = (
                order.supplier_id,
                order.supplier_party_kind,
                order.supplier_party_id,
            ) {
                changes = party_sync::link(
                    tx,
                    tenant,
                    order.company_id,
                    &kind,
                    id,
                    Some(supplier),
                    false,
                )
                .await?;
            }
            for line in &order.lines {
                let ordered = quantity(&line.quantity)?;
                let received = line
                    .received_quantity
                    .as_deref()
                    .map(quantity)
                    .transpose()?;
                let already_billed = line
                    .already_billed_quantity
                    .as_deref()
                    .map(quantity)
                    .transpose()?;
                let mut facts = json!({"order_id": order.order_id, "order_number": order.order_number,
                    "quantity": ordered, "unit_price": quantity(&line.unit_price)?,
                    "currency_code": line.currency_code, "order_status": line.order_status,
                    "superseded_by_amendment_id": line.superseded_by_amendment_id,
                    "unit": line.unit, "order_event_key": event.key, "supplier_id": order.supplier_id});
                if let Some(received) = received {
                    facts["received_quantity"] = json!(received);
                }
                if let Some(already_billed) = already_billed {
                    facts["already_billed_quantity"] = json!(already_billed);
                }
                let previous =
                    keep_order_facts(tx, tenant, order.company_id, line.id, facts, &mut changes)
                        .await?;
                let (prev_received, prev_billed) = previous.unwrap_or_default();
                let current_received = received.unwrap_or(prev_received);
                let current_billed = already_billed.unwrap_or(prev_billed);
                if previous != Some((current_received, current_billed)) {
                    sync_match_reviews(
                        tx,
                        tenant,
                        order.company_id,
                        line.id,
                        ordered,
                        current_received,
                        &event.key,
                        &mut changes,
                    )
                    .await?;
                }
            }
            Ok(changes)
        })
    }
}

/// Creates the copy of an order line with the order's facts, or replaces the
/// order facts it held; what only receipts carry (line number, description)
/// stays. Returns the previous received and pre-entry billed quantities.
async fn keep_order_facts(
    tx: &Transaction<'_>,
    tenant: i64,
    company: i64,
    order_line: i64,
    facts: Value,
    changes: &mut Vec<Change>,
) -> DbResult<Option<(Decimal, Decimal)>> {
    let existing = tx
        .query_opt(
            "SELECT id,to_jsonb(l),received_quantity,already_billed_quantity FROM finance_payables_order_lines l WHERE tenant_id=$1 AND company_id=$2 AND order_line_id=$3",
            &[&tenant, &company, &order_line],
        )
        .await?;
    let Some(existing) = existing else {
        let mut row = facts;
        row["tenant_id"] = json!(tenant);
        row["company_id"] = json!(company);
        row["order_line_id"] = json!(order_line);
        if row.get("received_quantity").is_none() {
            row["received_quantity"] = json!(Decimal::ZERO);
        }
        if row.get("already_billed_quantity").is_none() {
            row["already_billed_quantity"] = json!(Decimal::ZERO);
        }
        changes.push(store::insert(tx, Table::OrderLines, row).await?.1);
        return Ok(None);
    };
    let (id, before, old_received, old_billed): (i64, Value, Decimal, Decimal) = (
        existing.get(0),
        existing.get(1),
        existing.get(2),
        existing.get(3),
    );
    let after: Value = tx.query_one(
        "UPDATE finance_payables_order_lines SET order_number=($4::jsonb->>'order_number')::bigint, quantity=($4::jsonb->>'quantity')::numeric, unit_price=($4::jsonb->>'unit_price')::numeric, currency_code=$4::jsonb->>'currency_code', order_status=$4::jsonb->>'order_status', superseded_by_amendment_id=($4::jsonb->>'superseded_by_amendment_id')::bigint, unit=COALESCE(unit,$4::jsonb->>'unit'), received_quantity=COALESCE(($4::jsonb->>'received_quantity')::numeric,received_quantity), already_billed_quantity=COALESCE(($4::jsonb->>'already_billed_quantity')::numeric,already_billed_quantity), order_event_key=$4::jsonb->>'order_event_key', supplier_id=COALESCE(($4::jsonb->>'supplier_id')::bigint,supplier_id), updated_at=timezone('UTC',clock_timestamp()) WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND order_id=($4::jsonb->>'order_id')::bigint RETURNING to_jsonb(finance_payables_order_lines)",
        &[&tenant, &company, &id, &facts],
    ).await?.get(0);
    changes.push(store::update_change(Table::OrderLines, id, before, after));
    Ok(Some((old_received.normalize(), old_billed.normalize())))
}

async fn quantity_tolerance(
    c: &(impl tokio_postgres::GenericClient + Sync),
    tenant: i64,
    company: i64,
) -> DbResult<Option<Tolerance>> {
    let row = c
        .query_opt(
            "SELECT quantity_tolerance_kind,quantity_tolerance FROM finance_payables_settings WHERE tenant_id=$1 AND company_id=$2",
            &[&tenant, &company],
        )
        .await?;
    Ok(row.and_then(|r| {
        r.get::<_, Option<String>>(0).map(|kind| Tolerance {
            kind: if kind == "percent" {
                ToleranceKind::Percent
            } else {
                ToleranceKind::Amount
            },
            value: r.get(1),
        })
    }))
}

async fn net_billed_on_line(
    c: &(impl tokio_postgres::GenericClient + Sync),
    tenant: i64,
    company: i64,
    order_line: i64,
) -> DbResult<Decimal> {
    let totals =
        crate::matching::billed_quantities(c, tenant, company, &[order_line], None).await?;
    Ok(totals.get(&order_line).copied().unwrap_or_default())
}

async fn bill_net_billed_on_line(
    c: &(impl tokio_postgres::GenericClient + Sync),
    tenant: i64,
    company: i64,
    bill_id: i64,
    order_line: i64,
) -> DbResult<Decimal> {
    let row = c
        .query_one(
            "SELECT COALESCE((\
                 SELECT sum(l.quantity) FROM finance_payables_document_lines l \
                 JOIN finance_payables_documents d ON d.id=l.document_id AND d.tenant_id=l.tenant_id \
                 WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$3 AND d.document_type='bill' AND d.status='posted' AND l.order_line_id=$4\
             ), 0) - COALESCE((\
                 SELECT sum(dl.quantity) FROM finance_payables_document_lines dl \
                 JOIN finance_payables_documents dd ON dd.id=dl.document_id AND dd.tenant_id=dl.tenant_id \
                 WHERE dd.tenant_id=$1 AND dd.company_id=$2 AND dd.corrects_document_id=$3 AND dd.status='posted' AND dl.order_line_id=$4\
             ), 0)",
            &[&tenant, &company, &bill_id, &order_line],
        )
        .await?;
    Ok(row.get::<_, Decimal>(0).normalize())
}

async fn resolve_reviews(
    sql: &(impl tokio_postgres::GenericClient + Sync),
    rows: &[tokio_postgres::Row],
    actor: Option<(i64, Option<i64>)>,
    reason: &str,
    changes: &mut Vec<Change>,
) -> DbResult<()> {
    let (user_id, imp_id) = actor.map_or((None, None), |(u, i)| (Some(u), i));
    for row in rows {
        let (id, before): (i64, Value) = (row.get(0), row.get(1));
        let after: Value = sql
            .query_one(
                "UPDATE finance_payables_match_reviews SET status='resolved',resolved_by_user_id=$2,resolved_by_impersonator_id=$3,resolution_reason=$4,resolved_at=clock_timestamp(),updated_at=clock_timestamp() \
                 WHERE id=$1 RETURNING to_jsonb(finance_payables_match_reviews)",
                &[&id, &user_id, &imp_id, &reason],
            )
            .await?
            .get(0);
        changes.push(store::update_change(Table::MatchReviews, id, before, after));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn sync_match_reviews(
    tx: &Transaction<'_>,
    tenant: i64,
    company: i64,
    order_line: i64,
    ordered: Decimal,
    received: Decimal,
    event_key: &str,
    changes: &mut Vec<Change>,
) -> DbResult<()> {
    let net_billed = net_billed_on_line(tx, tenant, company, order_line).await?;
    let tolerance = quantity_tolerance(tx, tenant, company).await?;
    let allowance = crate::matching::allowance(&tolerance, ordered);
    if net_billed > received + allowance {
        let bills = tx
            .query(
                "SELECT d.id FROM finance_payables_documents d \
                 JOIN finance_payables_document_lines l ON l.document_id=d.id AND l.tenant_id=d.tenant_id \
                 WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.document_type='bill' AND d.status='posted' AND l.order_line_id=$3 \
                 GROUP BY d.id \
                 HAVING sum(l.quantity) - COALESCE(( \
                     SELECT sum(dl.quantity) FROM finance_payables_document_lines dl \
                     JOIN finance_payables_documents dd ON dd.id=dl.document_id AND dd.tenant_id=dl.tenant_id \
                     WHERE dd.tenant_id=$1 AND dd.company_id=$2 AND dd.corrects_document_id=d.id AND dd.status='posted' AND dl.order_line_id=$3 \
                 ), 0) > 0 ORDER BY d.id",
                &[&tenant, &company, &order_line],
            )
            .await?;
        let active_bill_ids: Vec<i64> = bills.iter().map(|r| r.get(0)).collect();
        let stale = tx
            .query(
                "SELECT id,to_jsonb(r) FROM finance_payables_match_reviews r \
                 WHERE tenant_id=$1 AND company_id=$2 AND order_line_id=$3 AND status='open' AND NOT (document_id = ANY($4)) ORDER BY id",
                &[&tenant, &company, &order_line, &active_bill_ids],
            )
            .await?;
        resolve_reviews(tx, &stale, None, "Cleared by posted debit note", changes).await?;
        let reason = format!(
            "{} net billed on order line #{} against {} received{}",
            net_billed.normalize(),
            order_line,
            received.normalize(),
            if allowance.is_zero() {
                String::new()
            } else {
                format!(" (tolerance {})", allowance.normalize())
            }
        );
        for document_id in active_bill_ids {
            let open = tx
                .query_opt(
                    "SELECT id,event_key,billed_quantity,received_quantity,to_jsonb(r) FROM finance_payables_match_reviews r \
                     WHERE tenant_id=$1 AND company_id=$2 AND document_id=$3 AND order_line_id=$4 AND status='open'",
                    &[&tenant, &company, &document_id, &order_line],
                )
                .await?;
            if let Some(open) = open {
                let (id, existing_key, old_billed, old_received, before): (
                    i64,
                    String,
                    Decimal,
                    Decimal,
                    Value,
                ) = (
                    open.get(0),
                    open.get(1),
                    open.get::<_, Decimal>(2).normalize(),
                    open.get::<_, Decimal>(3).normalize(),
                    open.get(4),
                );
                if existing_key == event_key
                    || (old_billed == net_billed && old_received == received)
                {
                    continue;
                }
                let after: Value = tx
                    .query_one(
                        "UPDATE finance_payables_match_reviews SET event_key=$2,billed_quantity=$3,received_quantity=$4,reason=$5,updated_at=clock_timestamp() \
                         WHERE id=$1 RETURNING to_jsonb(finance_payables_match_reviews)",
                        &[&id, &event_key, &net_billed, &received, &reason],
                    )
                    .await?
                    .get(0);
                changes.push(store::update_change(Table::MatchReviews, id, before, after));
            } else {
                let row = tx
                    .query_one(
                        "INSERT INTO finance_payables_match_reviews (tenant_id,company_id,document_id,order_line_id,event_key,billed_quantity,received_quantity,reason,status) \
                         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'open') \
                         RETURNING id,to_jsonb(finance_payables_match_reviews)",
                        &[
                            &tenant,
                            &company,
                            &document_id,
                            &order_line,
                            &event_key,
                            &net_billed,
                            &received,
                            &reason,
                        ],
                    )
                    .await?;
                let (id, after): (i64, Value) = (row.get(0), row.get(1));
                changes.push(Change {
                    kind: Table::MatchReviews.kind().into(),
                    id,
                    old: Value::Null,
                    new: after,
                });
            }
        }
        return Ok(());
    }
    let open = tx
        .query(
            "SELECT id,to_jsonb(r) FROM finance_payables_match_reviews r \
             WHERE tenant_id=$1 AND company_id=$2 AND order_line_id=$3 AND status='open' ORDER BY id",
            &[&tenant, &company, &order_line],
        )
        .await?;
    resolve_reviews(
        tx,
        &open,
        None,
        "Received quantity covers net billed quantity",
        changes,
    )
    .await?;
    Ok(())
}

/// Resolves open post-posting match reviews on an order line once a posted
/// debit note brings net billed within received quantity + tolerance, or
/// clears `bill_id`'s own net billed quantity on that order line.
pub(crate) async fn reconcile_debit_note(
    tx: &mut bilibi_database::MutationTransaction<'_>,
    s: &Scope,
    company: i64,
    debit_note: &Document,
) -> Result<()> {
    let Some(bill_id) = debit_note.corrects_document_id else {
        return Ok(());
    };
    let mut line_ids: Vec<i64> = debit_note
        .lines
        .iter()
        .filter_map(|l| l.order_line_id)
        .collect();
    line_ids.sort_unstable();
    line_ids.dedup();
    if line_ids.is_empty() {
        return Ok(());
    }
    let tenant = s.tenant();
    let actor = (s.user(), s.impersonator().map(|p| p.user()));
    let mut review_ids: Vec<i64> = Vec::new();
    {
        let sql = tx.sql();
        let tolerance = quantity_tolerance(sql, tenant, company).await?;
        for order_line in &line_ids {
            let Some(line_row) = sql
                .query_opt(
                    "SELECT quantity,received_quantity FROM finance_payables_order_lines WHERE tenant_id=$1 AND company_id=$2 AND order_line_id=$3 AND order_event_key IS NOT NULL",
                    &[&tenant, &company, order_line],
                )
                .await?
            else {
                continue;
            };
            let ordered: Decimal = line_row.get(0);
            let received: Decimal = line_row.get(1);
            let net_billed = net_billed_on_line(sql, tenant, company, *order_line).await?;
            let allowance = crate::matching::allowance(&tolerance, ordered);
            let rows = if net_billed <= received + allowance {
                sql.query(
                    "SELECT id FROM finance_payables_match_reviews \
                     WHERE tenant_id=$1 AND company_id=$2 AND order_line_id=$3 AND status='open' ORDER BY id",
                    &[&tenant, &company, order_line],
                )
                .await?
            } else if bill_net_billed_on_line(sql, tenant, company, bill_id, *order_line).await?
                <= Decimal::ZERO
            {
                sql.query(
                    "SELECT id FROM finance_payables_match_reviews \
                     WHERE tenant_id=$1 AND company_id=$2 AND document_id=$3 AND order_line_id=$4 AND status='open' ORDER BY id",
                    &[&tenant, &company, &bill_id, order_line],
                )
                .await?
            } else {
                continue;
            };
            review_ids.extend(rows.into_iter().map(|r| r.get::<_, i64>(0)));
        }
    }
    review_ids.sort_unstable();
    review_ids.dedup();
    if review_ids.is_empty() {
        return Ok(());
    }
    tx.mutate(move |sql| {
        Box::pin(async move {
            let open = sql
                .query(
                    "SELECT id,to_jsonb(r) FROM finance_payables_match_reviews r \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=ANY($3) AND status='open' ORDER BY id",
                    &[&tenant, &company, &review_ids],
                )
                .await?;
            let mut changes = Vec::new();
            resolve_reviews(
                sql,
                &open,
                Some(actor),
                "Cleared by posted debit note",
                &mut changes,
            )
            .await?;
            Ok(((), changes))
        })
    })
    .await?;
    Ok(())
}

#[derive(Deserialize)]
struct ReceiptPosted {
    company_id: i64,
    posting_id: i64,
    posted_at: String,
    receipt_id: i64,
    receipt_number: i64,
    kind: String,
    order_id: i64,
    order_number: Option<i64>,
    line: ReceiptLine,
}
#[derive(Deserialize)]
struct ReceiptLine {
    order_line_id: i64,
    order_line_number: Option<i32>,
    description: Option<String>,
    unit: Option<String>,
    ordered_quantity: Option<String>,
    received_quantity: String,
    rejected_quantity: String,
}

/// One goods receipt line, or its reversal, posted against an order line.
/// Records the event in `finance_payables_order_receipts` (creating the
/// order-line stub when absent); net `received_quantity` for matching comes
/// from `PurchaseOrders`. The event key makes a redelivery write nothing.
struct GoodsReceipts;
impl Subscribe for GoodsReceipts {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            let posted: ReceiptPosted =
                serde_json::from_value(event.payload.clone()).map_err(|_| Error::Invalid)?;
            let kind = match (event.name.as_str(), posted.kind.as_str()) {
                (GOODS_RECEIVED, "receipt") => "receipt",
                (RECEIPT_REVERSED, "reversal") => "reversal",
                _ => return Err(Error::Invalid),
            };
            let tenant = scope.tenant();
            let company = posted.company_id;
            tx.query_opt(
                "SELECT id FROM companies WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
                &[&tenant, &company],
            )
            .await?;
            let line = &posted.line;
            if tx
                .query_opt(
                    "SELECT 1 FROM finance_payables_order_receipts WHERE tenant_id=$1 AND event_key=$2",
                    &[&tenant, &event.key],
                )
                .await?
                .is_some()
            {
                return Ok(Vec::new());
            }
            let mut changes = Vec::new();
            let facts = json!({"order_id": posted.order_id, "order_number": posted.order_number,
                "line_number": line.order_line_number, "description": line.description, "unit": line.unit,
                "quantity": line.ordered_quantity.as_deref().map(quantity).transpose()?});
            keep_line(tx, tenant, company, line.order_line_id, facts, &mut changes).await?;
            let row = json!({"tenant_id": tenant, "company_id": company, "order_line_id": line.order_line_id,
                "event_key": event.key, "kind": kind, "posting_id": posted.posting_id,
                "receipt_id": posted.receipt_id, "receipt_number": posted.receipt_number,
                "posted_at": posted.posted_at.trim_end_matches('Z'),
                "received_quantity": quantity(&line.received_quantity)?,
                "rejected_quantity": quantity(&line.rejected_quantity)?});
            changes.push(store::insert(tx, Table::OrderReceipts, row).await?.1);
            Ok(changes)
        })
    }
}

/// A source quantity: decimal text with at most four places, as the
/// `numeric(20,4)` columns hold it.
fn quantity(text: &str) -> DbResult<Decimal> {
    let value = Decimal::from_str_exact(text).map_err(|_| Error::Invalid)?;
    if value.scale() > 4 || value.is_sign_negative() || value.abs() >= Decimal::from(10_i64.pow(16))
    {
        return Err(Error::Invalid);
    }
    Ok(value.normalize())
}

/// Creates the copy of an order line, or fills the facts it still lacks.
/// A receipt's snapshot never overwrites what the copy already holds.
async fn keep_line(
    tx: &Transaction<'_>,
    tenant: i64,
    company: i64,
    order_line: i64,
    facts: Value,
    changes: &mut Vec<Change>,
) -> DbResult<()> {
    let existing = tx
        .query_opt(
            "SELECT id,to_jsonb(l) FROM finance_payables_order_lines l WHERE tenant_id=$1 AND company_id=$2 AND order_line_id=$3",
            &[&tenant, &company, &order_line],
        )
        .await?;
    let Some(existing) = existing else {
        let mut row = facts;
        row["tenant_id"] = json!(tenant);
        row["company_id"] = json!(company);
        row["order_line_id"] = json!(order_line);
        row["received_quantity"] = json!(Decimal::ZERO);
        row["already_billed_quantity"] = json!(Decimal::ZERO);
        changes.push(store::insert(tx, Table::OrderLines, row).await?.1);
        return Ok(());
    };
    let (id, before): (i64, Value) = (existing.get(0), existing.get(1));
    let after: Value = tx.query_one(
        "UPDATE finance_payables_order_lines SET order_number=COALESCE(order_number,($4::jsonb->>'order_number')::bigint), line_number=COALESCE(line_number,($4::jsonb->>'line_number')::integer), description=COALESCE(description,$4::jsonb->>'description'), unit=COALESCE(unit,$4::jsonb->>'unit'), quantity=COALESCE(quantity,($4::jsonb->>'quantity')::numeric), updated_at=timezone('UTC',clock_timestamp()) WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING to_jsonb(finance_payables_order_lines)",
        &[&tenant, &company, &id, &facts],
    ).await?.get(0);
    let mut compared = (before.clone(), after.clone());
    for v in [&mut compared.0, &mut compared.1] {
        v["updated_at"] = Value::Null;
    }
    if compared.0 != compared.1 {
        changes.push(store::update_change(Table::OrderLines, id, before, after));
    }
    Ok(())
}

/// What the copy says of one order line now: its order facts once the order
/// source has sent them, and the net received quantity from the order snapshot.
/// None when the copy has no such line with order facts.
pub(crate) struct OrderLine {
    pub order_number: Option<i64>,
    pub quantity: Decimal,
    pub unit_price: Decimal,
    pub currency_code: String,
    pub order_status: String,
    pub superseded_by_amendment_id: Option<i64>,
    pub received_quantity: Decimal,
}
pub(crate) async fn order_line(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    order_line: i64,
) -> DbResult<Option<OrderLine>> {
    let row = c.query_opt(
        "SELECT l.order_number,l.quantity,l.unit_price,l.currency_code,l.order_status,l.superseded_by_amendment_id,l.received_quantity \
         FROM finance_payables_order_lines l WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.order_line_id=$3 AND l.order_event_key IS NOT NULL",
        &[&tenant, &company, &order_line],
    ).await?;
    Ok(row.map(|r| OrderLine {
        order_number: r.get(0),
        quantity: r.get(1),
        unit_price: r.get(2),
        currency_code: r.get(3),
        order_status: r.get(4),
        superseded_by_amendment_id: r.get(5),
        received_quantity: r.get::<_, Decimal>(6).max(Decimal::ZERO),
    }))
}

pub(crate) async fn check_settlement_supplier(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    document_id: i64,
    field: &'static str,
) -> Result<()> {
    if c.query_opt(
        "SELECT 1 FROM finance_payables_bill_supplier_issues
         WHERE tenant_id=$1 AND company_id=$2 AND document_id=$3 LIMIT 1",
        &[&tenant, &company, &document_id],
    )
    .await?
    .is_some()
    {
        return Err(invalid(
            field,
            "Check the supplier on this bill against the purchase order before settling it.",
        ));
    }
    Ok(())
}

/// An approval exception may cover price or quantity, never the payee.
/// Debit notes are checked against their own bill by within_billed instead.
pub(crate) async fn check_bill(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    d: &Document,
) -> Result<()> {
    if d.document_type == "bill" {
        require_supplier(
            c,
            tenant,
            company,
            d.vendor_id,
            d.lines
                .iter()
                .filter_map(|l| Some((l.line_number as usize, l.order_line_id?))),
        )
        .await?;
    }
    Ok(())
}

pub(crate) async fn require_supplier(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    vendor: Option<i64>,
    lines: impl Iterator<Item = (usize, i64)>,
) -> Result<()> {
    let (numbers, ids): (Vec<_>, Vec<_>) = lines.unzip();
    if ids.is_empty() {
        return Ok(());
    }
    let owners: std::collections::BTreeMap<i64, Option<i64>> = c
        .query(
            "SELECT order_line_id,vendor_id FROM finance_payables_order_owners
         WHERE tenant_id=$1 AND company_id=$2 AND order_line_id=ANY($3)",
            &[&tenant, &company, &ids],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let mut errors = Vec::new();
    for (line, id) in numbers.into_iter().zip(ids) {
        let message = match owners.get(&id) {
            Some(Some(owner)) if Some(*owner) == vendor => continue,
            Some(Some(_)) => "Choose an order for the supplier on this bill.",
            Some(None) => {
                "Ask your administrator to update Purchasing and refresh order suppliers."
            }
            None => "is not an order line of this company in the order source",
        };
        errors.push(FieldError {
            line: Some(line),
            ..FieldError::new("order_line_id", message)
        });
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(PayablesError::Invalid(errors))
    }
}
