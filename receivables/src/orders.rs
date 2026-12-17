//! Commerce's documented v1 events, kept as Finance-owned facts. Event
//! delivery only copies parts; the scheduled worker uses the normal authorized
//! draft and customer paths. No publisher dependency and no borrowed user authority.
mod invoice;

use crate::{invalid, store, ReceivableError as R, Receivables, Result, MODULE, VIEW};
use bilibi_agent_api::OperationClient;
use bilibi_authz::SystemScope;
use bilibi_database::{Db, Error};
use bilibi_events::{Event, On, Subscribe, Subscriber, SubscriberFuture, SUBSCRIBERS};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_queue::{
    Execution, Handler, HandlerBinding, HandlerFuture, Outcome, Worker, CAPABILITY_POLICIES,
    HANDLERS, WORKERS,
};
use bilibi_schedule::{Definition, Misfire, Overlap, Reach, Schedule, DEFINITIONS, EXECUTE};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio_postgres::Transaction;

const CONFIRMED: &str = "commerce/sales.order_confirmed";
const STATUS: &str = "commerce/sales.order_status_changed";
const WORKER: &str = "finance/receivables-order-invoices";
pub(crate) const PRINCIPAL: &str = "finance-receivables-order-invoices";
pub(crate) const SWEEP_SERVICE: &str = "finance/receivables.order_invoice_sweep";
/// Predicate over delivery alias `d`: true unless its sales order already has
/// an active (`draft` or `issued`, not `discarded`) directly linked invoice.
pub(crate) const ORDER_NOT_INVOICED_SQL: &str = "NOT EXISTS (\
    SELECT 1 FROM finance_receivables_sales_orders ao \
    JOIN finance_receivables_documents adoc \
      ON adoc.tenant_id = ao.tenant_id \
     AND adoc.company_id = ao.company_id \
     AND adoc.id = ao.document_id \
    WHERE ao.tenant_id = d.tenant_id \
      AND ao.company_id = d.company_id \
      AND ao.order_id = d.order_id \
      AND adoc.status <> 'discarded'\
) AND NOT EXISTS (\
    SELECT 1 FROM finance_receivables_documents src \
    WHERE src.tenant_id = d.tenant_id \
      AND src.company_id = d.company_id \
      AND src.source_kind = 'commerce/sales_order' \
      AND src.source_id = d.order_id \
      AND src.status <> 'discarded'\
)";

const ORDER_INVOICED_SQL: &str = "SELECT EXISTS(\
    SELECT 1 FROM finance_receivables_sales_orders o \
    JOIN finance_receivables_documents doc \
      ON doc.tenant_id = o.tenant_id \
     AND doc.company_id = o.company_id \
     AND doc.id = o.document_id \
    WHERE o.tenant_id = $1 AND o.company_id = $2 \
      AND o.order_id = $3 AND doc.status <> 'discarded'\
) OR EXISTS(\
    SELECT 1 FROM finance_receivables_documents src \
    WHERE src.tenant_id = $1 AND src.company_id = $2 \
      AND src.source_kind = 'commerce/sales_order' \
      AND src.source_id = $3 AND src.status <> 'discarded'\
)";

const DELIVERY_INVOICED_SQL: &str = "SELECT EXISTS(\
    SELECT 1 FROM finance_receivables_sales_deliveries d \
    JOIN finance_receivables_documents doc \
      ON doc.tenant_id = d.tenant_id \
     AND doc.company_id = d.company_id \
     AND doc.id = d.document_id \
    WHERE d.tenant_id = $1 AND d.company_id = $2 \
      AND d.order_id = $3 AND doc.status <> 'discarded'\
)";

const ACTIVE_INVOICE_SQL: &str = "SELECT id FROM (\
    SELECT doc.id FROM finance_receivables_documents doc \
    WHERE doc.tenant_id = $1 AND doc.company_id = $2 \
      AND doc.source_kind = 'commerce/sales_order' AND doc.source_id = $3 \
      AND doc.status <> 'discarded' \
    UNION \
    SELECT doc.id FROM finance_receivables_sales_orders o \
    JOIN finance_receivables_documents doc \
      ON doc.tenant_id = o.tenant_id AND doc.company_id = o.company_id \
     AND doc.id = o.document_id \
    WHERE o.tenant_id = $1 AND o.company_id = $2 AND o.order_id = $3 \
      AND doc.status <> 'discarded' \
    UNION \
    SELECT doc.id FROM finance_receivables_sales_deliveries d \
    JOIN finance_receivables_documents doc \
      ON doc.tenant_id = d.tenant_id AND doc.company_id = d.company_id \
     AND doc.id = d.document_id \
    WHERE d.tenant_id = $1 AND d.company_id = $2 AND d.order_id = $3 \
      AND doc.status <> 'discarded'\
) taken ORDER BY id LIMIT 1";

/// True when `order_id` has a directly linked sales-order invoice whose
/// document is not `discarded`.
pub(crate) async fn order_invoiced_actively(
    client: &(impl tokio_postgres::GenericClient + Sync),
    tenant: i64,
    company: i64,
    order_id: i64,
) -> bilibi_database::Result<bool> {
    Ok(client
        .query_one(ORDER_INVOICED_SQL, &[&tenant, &company, &order_id])
        .await?
        .get(0))
}

const DIRECT_INVOICE_SQL: &str = "SELECT id FROM (\
    SELECT doc.id FROM finance_receivables_documents doc \
    WHERE doc.tenant_id = $1 AND doc.company_id = $2 \
      AND doc.source_kind = 'commerce/sales_order' AND doc.source_id = $3 \
      AND doc.status <> 'discarded' \
    UNION \
    SELECT doc.id FROM finance_receivables_sales_orders o \
    JOIN finance_receivables_documents doc \
      ON doc.tenant_id = o.tenant_id AND doc.company_id = o.company_id \
     AND doc.id = o.document_id \
    WHERE o.tenant_id = $1 AND o.company_id = $2 AND o.order_id = $3 \
      AND doc.status <> 'discarded'\
) taken ORDER BY id LIMIT 1";

/// The active invoice for this order: the Commerce source draft, or the
/// invoice linked on the order copy. A discarded document is not returned.
/// Delivery invoices are a separate check.
pub(crate) async fn direct_invoice_id_on(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    order_id: i64,
) -> bilibi_database::Result<Option<i64>> {
    Ok(client
        .query_opt(DIRECT_INVOICE_SQL, &[&tenant, &company, &order_id])
        .await?
        .map(|row| row.get(0)))
}

/// Same check on the operation client a draft is prepared with.
pub(crate) async fn order_invoiced_on(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    order_id: i64,
) -> bilibi_database::Result<bool> {
    // EXISTS always returns one row. The operation client has query_opt, not query_one.
    let found: bool = client
        .query_opt(ORDER_INVOICED_SQL, &[&tenant, &company, &order_id])
        .await?
        .ok_or(Error::Internal)?
        .get(0);
    Ok(found)
}

/// A delivery of this order already has an invoice that was not discarded.
pub(crate) async fn order_delivery_invoiced(
    client: &(impl tokio_postgres::GenericClient + Sync),
    tenant: i64,
    company: i64,
    order_id: i64,
) -> bilibi_database::Result<bool> {
    Ok(client
        .query_one(DELIVERY_INVOICED_SQL, &[&tenant, &company, &order_id])
        .await?
        .get(0))
}

/// Same check on the operation client a draft is prepared with.
pub(crate) async fn order_delivery_invoiced_on(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    order_id: i64,
) -> bilibi_database::Result<bool> {
    let found: bool = client
        .query_opt(DELIVERY_INVOICED_SQL, &[&tenant, &company, &order_id])
        .await?
        .ok_or(Error::Internal)?
        .get(0);
    Ok(found)
}

/// The invoice a Commerce redelivery should announce: the active source draft,
/// the order's direct invoice, or a delivery invoice. Discarded documents are
/// not announced.
pub(crate) async fn active_order_invoice_id(
    client: &(impl tokio_postgres::GenericClient + Sync),
    tenant: i64,
    company: i64,
    order_id: i64,
) -> bilibi_database::Result<Option<i64>> {
    Ok(client
        .query_opt(ACTIVE_INVOICE_SQL, &[&tenant, &company, &order_id])
        .await?
        .map(|row| row.get(0)))
}
macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

pub(super) const ORDERS: store::Table = store::Table {
    name: "finance_receivables_sales_orders",
    kind: "finance.receivables.sales_order",
    columns: &[
        "order_id",
        "order_number",
        "revision",
        "status",
        "part_count",
        "facts",
        "issue_date",
        "document_id",
        "job_id",
        "waiting_reason",
        "attempted_at",
    ],
    timestamps: false,
};
pub(super) const ORDER_PARTS: store::Table = store::Table {
    name: "finance_receivables_sales_order_parts",
    kind: "finance.receivables.sales_order_part",
    columns: &["sales_order_id", "part_index", "event_key", "payload"],
    timestamps: false,
};

/// A copied confirmed sales order kept as an expected-order reference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SalesOrder {
    pub id: i64,
    pub order_id: i64,
    pub order_number: String,
    pub status: String,
    pub document_id: Option<i64>,
    pub waiting_reason: String,
    #[serde(default)]
    pub currency_code: Option<String>,
    #[serde(default)]
    pub quotation_id: Option<i64>,
}
#[derive(Deserialize)]
struct Snapshot {
    company_id: i64,
    order_id: i64,
    order_number: String,
    revision: i64,
    order_status: String,
    customer_kind: String,
    customer_id: i64,
    currency_code: String,
    part_index: i32,
    part_count: i32,
    lines: Vec<Line>,
}
#[derive(Deserialize)]
struct Line {
    line_number: i32,
    #[allow(dead_code)]
    description: String,
    #[allow(dead_code)]
    quantity: String,
    #[allow(dead_code)]
    unit_price: String,
    #[allow(dead_code)]
    #[serde(default)]
    tax_code: Option<String>,
    #[allow(dead_code)]
    tax_rate: String,
}

/// Resolves a Commerce order or return line's `(tax_code, tax_rate)` against
/// active Receivables tax codes.
///
/// A 0% line with `tax_code: None`, blank, or `"NONE"` (case-insensitive)
/// becomes an untaxed line (`Ok(None)`), matching manual drafts and
/// `invoicing.readiness` (where tax codes are optional). Every real tax code
/// matches by exact case so codes differing only by case keep their own
/// liability accounts. A taxed line (`tax_rate > 0`) without a real tax code
/// is always refused so tax is never silently dropped or invented.
pub(crate) fn resolve_event_tax_code(
    codes: &[Value],
    tax_code: Option<&str>,
    tax_rate: &str,
    source: &str,
) -> Result<Option<i64>> {
    let line_rate: Decimal = tax_rate
        .parse()
        .map_err(|_| invalid("tax_code", format!("the {source} tax rate is invalid")))?;
    if line_rate < Decimal::ZERO {
        return Err(invalid(
            "tax_code",
            format!("the {source} tax rate is invalid"),
        ));
    }
    let Some(code_name) = tax_code
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("NONE"))
    else {
        if line_rate == Decimal::ZERO {
            return Ok(None);
        }
        return Err(invalid(
            "tax_code",
            format!(
                "a taxed {source} line must name an active Receivables tax code (NONE or blank is only valid when the tax rate is 0)"
            ),
        ));
    };
    let code = codes
        .iter()
        .find(|c| c["code"] == code_name && c["active"] == true)
        .ok_or_else(|| {
            invalid(
                "tax_code",
                format!(
                    "tax code {code_name} is not an active Receivables tax code; add or activate each {source} tax code in Receivables settings"
                ),
            )
        })?;
    let rate: Decimal = store::decode(code["rate"].clone())?;
    if line_rate != rate {
        return Err(invalid(
            "tax_code",
            format!("the {source} tax rate differs from the Receivables tax code"),
        ));
    }
    Ok(Some(code["id"].as_i64().ok_or(Error::Internal)?))
}
fn snapshot(payload: &Value) -> bilibi_database::Result<Snapshot> {
    let s: Snapshot = serde_json::from_value(payload.clone()).map_err(|_| Error::Invalid)?;
    if s.company_id <= 0
        || s.order_id <= 0
        || s.customer_id <= 0
        || s.revision <= 0
        || s.currency_code.len() != 3
        || !matches!(s.customer_kind.as_str(), "company" | "person")
        || !matches!(s.order_status.as_str(), "confirmed" | "cancelled")
        || !(1..=100).contains(&s.part_count)
        || !(1..=s.part_count).contains(&s.part_index)
        || s.lines.len() != 1
        || s.lines[0].line_number != s.part_index
        || s.order_number.is_empty()
        || s.order_number.len() > 100
    {
        return Err(Error::Invalid);
    }
    Ok(s)
}
pub(super) fn header(payload: &Value) -> Value {
    let mut facts = payload.clone();
    for key in ["lines", "part_index", "revision", "order_status"] {
        facts.as_object_mut().expect("snapshot object").remove(key);
    }
    facts
}
inventory::submit! { Contribution::new(SUBSCRIBERS, "finance/receivables.sales_orders", provenance!(), &Subscriber {
    events: &[On { event: CONFIRMED, versions: &[1] }, On { event: STATUS, versions: &[1] }], handler: &Orders,
}) }
struct Orders;
impl Subscribe for Orders {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            let s = snapshot(&event.payload)?;
            // Core owns the party code. Keep its reference, not a copied
            // identity; customer reads resolve the current permitted facts.
            let mut payload = event.payload.clone();
            payload
                .as_object_mut()
                .ok_or(Error::Invalid)?
                .remove("customer_code");
            if event.version != 1 || event.tenant != scope.tenant() {
                return Err(Error::Invalid);
            }
            let tenant = scope.tenant();
            // Same lock as all company ledger writes, including the worker.
            tx.query_opt(
                "SELECT id FROM companies WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
                &[&tenant, &s.company_id],
            )
            .await?
            .ok_or(Error::NotFound)?;
            let old=tx.query_opt("SELECT to_jsonb(o) FROM finance_receivables_sales_orders o WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3", &[&tenant,&s.company_id,&s.order_id]).await?.map(|r| r.get::<_,Value>(0));
            let facts = header(&payload);
            let mut changes = Vec::new();
            let mut order = if let Some(old) = old {
                if old["facts"] != facts {
                    return Err(Error::Conflict);
                }
                old
            } else {
                store::save(tx,ORDERS,tenant,s.company_id,None,json!({"order_id":s.order_id,"order_number":s.order_number,"revision":s.revision,"status":s.order_status,"part_count":s.part_count,"facts":facts,"issue_date":event.recorded_at.get(..10).ok_or(Error::Invalid)?,"document_id":null,"job_id":null,"waiting_reason":"Waiting for all order lines.","attempted_at":null}),&mut changes).await?
            };
            if s.revision > order["revision"].as_i64().ok_or(Error::Internal)? {
                let old = order.clone();
                order["revision"] = json!(s.revision);
                order["status"] = json!(s.order_status);
                if s.order_status == "cancelled" {
                    order["waiting_reason"] =
                        json!("The sales order was cancelled. Review any invoice already created.");
                }
                order = store::save(
                    tx,
                    ORDERS,
                    tenant,
                    s.company_id,
                    Some(old),
                    order,
                    &mut changes,
                )
                .await?;
                if s.order_status == "cancelled" {
                    let waiting_deliveries = tx
                        .query(
                            "SELECT to_jsonb(d) FROM finance_receivables_sales_deliveries d \
                             WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.order_id=$3 \
                               AND d.document_id IS NULL AND d.status='delivered'",
                            &[&tenant, &s.company_id, &s.order_id],
                        )
                        .await?;
                    for r in waiting_deliveries {
                        let d_old: Value = r.get(0);
                        let mut d_after = d_old.clone();
                        d_after["waiting_reason"] =
                            json!("The sales order was cancelled. Review before invoicing.");
                        store::save(
                            tx,
                            crate::deliveries::DELIVERIES,
                            tenant,
                            s.company_id,
                            Some(d_old),
                            d_after,
                            &mut changes,
                        )
                        .await?;
                    }
                }
            }
            if event.name == CONFIRMED {
                if s.order_status != "confirmed" {
                    return Err(Error::Invalid);
                }
                let id = order["id"].as_i64().ok_or(Error::Internal)?;
                if let Some(existing)=tx.query_opt("SELECT payload FROM finance_receivables_sales_order_parts WHERE tenant_id=$1 AND company_id=$2 AND sales_order_id=$3 AND part_index=$4", &[&tenant,&s.company_id,&id,&s.part_index]).await? {
                    if existing.get::<_,Value>(0)!=payload { return Err(Error::Conflict); }
                } else {
                    store::save(tx,ORDER_PARTS,tenant,s.company_id,None,json!({"sales_order_id":id,"part_index":s.part_index,"event_key":event.key,"payload":payload}),&mut changes).await?;
                }
            }
            if order["status"] == "confirmed"
                && order["document_id"].is_null()
                && order["waiting_reason"] == "Waiting for all order lines."
            {
                let id = order["id"].as_i64().ok_or(Error::Internal)?;
                let count: i64=tx.query_one("SELECT count(*) FROM finance_receivables_sales_order_parts WHERE tenant_id=$1 AND company_id=$2 AND sales_order_id=$3", &[&tenant,&s.company_id,&id]).await?.get(0);
                if count == i64::from(s.part_count) {
                    let mut after = order.clone();
                    after["waiting_reason"] = json!("");
                    store::save(
                        tx,
                        ORDERS,
                        tenant,
                        s.company_id,
                        Some(order),
                        after,
                        &mut changes,
                    )
                    .await?;
                    let waiting_deliveries = tx
                        .query(
                            "SELECT to_jsonb(d) FROM finance_receivables_sales_deliveries d \
                             WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.order_id=$3 \
                               AND d.document_id IS NULL AND d.status='delivered' \
                               AND d.waiting_reason <> 'Waiting for all delivery lines.' \
                               AND (SELECT count(*) FROM finance_receivables_sales_delivery_parts p \
                                    WHERE p.tenant_id=d.tenant_id AND p.company_id=d.company_id \
                                      AND p.sales_delivery_id=d.id) = d.part_count",
                            &[&tenant, &s.company_id, &s.order_id],
                        )
                        .await?;
                    for r in waiting_deliveries {
                        let d_old: Value = r.get(0);
                        let mut d_after = d_old.clone();
                        d_after["waiting_reason"] = json!("Waiting for invoice preparation.");
                        store::save(
                            tx,
                            crate::deliveries::DELIVERIES,
                            tenant,
                            s.company_id,
                            Some(d_old),
                            d_after,
                            &mut changes,
                        )
                        .await?;
                    }
                }
            }
            Ok(changes)
        })
    }

    fn handoff(
        &self,
        _event: &Event,
        changes: &[bilibi_database::Change],
    ) -> Option<bilibi_events::Handoff> {
        crate::deliveries::handoff_ready_delivery(changes)
    }
}

const ORDER_SELECT: &str = "SELECT to_jsonb(o) || jsonb_build_object(\
    'currency_code', o.facts->>'currency_code',\
    'quotation_id', CASE WHEN jsonb_typeof(o.facts->'quotation_id') = 'number' THEN (o.facts->>'quotation_id')::bigint ELSE NULL END\
  ) FROM finance_receivables_sales_orders o";

impl Receivables {
    /// Bounded source rows, authorized for the explicit company, even without Commerce.
    pub async fn sales_orders(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        after: i64,
        limit: i64,
    ) -> Result<Vec<SalesOrder>> {
        let client = db.get().await.map_err(Error::from)?;
        self.sales_orders_on(&**client, scope, company, after, limit)
            .await
    }
    pub(super) async fn sales_orders_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        after: i64,
        limit: i64,
    ) -> Result<Vec<SalesOrder>> {
        self.authorize_on(client, scope, company, VIEW).await?;
        if after < 0 || !(1..=100).contains(&limit) {
            return Err(R::InvalidOption);
        }
        client
            .query(
                &format!(
                    "{ORDER_SELECT} WHERE o.tenant_id=$1 AND o.company_id=$2 AND o.id>$3 ORDER BY o.id LIMIT $4"
                ),
                &[&scope.tenant(), &company, &after, &limit],
            )
            .await?
            .iter()
            .map(|r| store::decode(r.get(0)).map_err(R::from))
            .collect()
    }
}

fn no_args(args: Value) -> bilibi_database::Result<Value> {
    if args.as_object().is_some_and(|o| o.is_empty()) {
        Ok(args)
    } else {
        Err(Error::Invalid)
    }
}
inventory::submit! { Contribution::new(WORKERS, WORKER, provenance!(), &Worker { max_attempts: 5, validate: |args| bilibi_schedule::worker::validate(args,no_args) }) }
inventory::submit! { Contribution::new(HANDLERS, WORKER, provenance!(), &HandlerBinding { service: SWEEP_SERVICE, capability: EXECUTE }) }
inventory::submit! { Contribution::new(CAPABILITY_POLICIES, WORKER, provenance!(), &bilibi_schedule::TENANT_POLICY) }
inventory::submit! { Contribution::new(DEFINITIONS, WORKER, provenance!(), &Definition {
    name: "Draft invoices from sales orders", expression: "* * * * *", timezone: "Etc/UTC", task_name: "Receivables order invoices", worker: WORKER, args: || json!({}), overlap: Overlap::Forbid, misfire: Misfire::Coalesce, reach: Reach::EachTenant, owner_route: Some("/finance/receivables/invoices"),
}) }
pub(crate) struct InvoiceOrders {
    pub receivables: Arc<Receivables>,
    pub schedule: Arc<Schedule>,
    pub queue: Arc<bilibi_queue::Queue>,
}
impl Handler for InvoiceOrders {
    fn perform<'a>(
        &'a self,
        db: &'a mut Db,
        execution: &'a Execution,
        args: Value,
    ) -> HandlerFuture<'a> {
        Box::pin(self.schedule.run(db, execution, args, async |db, _| {
            match self.run(db, execution).await {
                Ok(()) => Outcome::Completed,
                Err(_) => Outcome::Retry("order_invoice_sweep_failed"),
            }
        }))
    }
}
impl InvoiceOrders {
    async fn run(&self, db: &mut Db, execution: &Execution) -> Result<()> {
        let scope = execution.scope().ok_or(R::Unauthorized)?;
        let owner = &self.receivables;
        let client = db.get_mut().await.map_err(Error::from)?;
        // The waiting deliveries, read under the job's fence. Each delivery is then
        // queued in its own fenced transaction on the same connection (ADR 37).
        let (capability, rows) = {
            let fence = execution
                .begin(&mut *client, "finance.receivables.order_invoice_sweep")
                .await?;
            let capability =
                if bilibi_authz::in_operator_tenant(fence.sql(), scope.tenant()).await? {
                    EXECUTE
                } else if scope.principal().is_some() {
                    bilibi_schedule::TENANT_WORK
                } else {
                    bilibi_schedule::TENANT_RUN
                };
            let rows = fence
                .sql()
                .query(
                    &format!(
                        "SELECT d.id, d.company_id FROM finance_receivables_sales_deliveries d \
                         JOIN companies c ON c.tenant_id=d.tenant_id AND c.id=d.company_id \
                           AND c.deleted_at IS NULL AND c.status<>'archived' \
                         WHERE d.tenant_id=$1 AND d.status='delivered' AND d.document_id IS NULL \
                           AND d.waiting_reason <> 'Waiting for all delivery lines.' \
                           AND {ORDER_NOT_INVOICED_SQL} \
                           AND (SELECT count(*) FROM finance_receivables_sales_delivery_parts p \
                                WHERE p.tenant_id=d.tenant_id AND p.company_id=d.company_id \
                                  AND p.sales_delivery_id=d.id) = d.part_count \
                         ORDER BY d.attempted_at NULLS FIRST, d.id LIMIT 100"
                    ),
                    &[&scope.tenant()],
                )
                .await
                .map_err(Error::from)?;
            fence.commit().await?;
            (capability, rows)
        };
        for row in rows {
            let id: i64 = row.get(0);
            let company: i64 = row.get(1);
            // Scheduling authority covers this scheduling metadata only. The
            // separately queued worker must prove every Finance permission.
            let mut tx = match owner
                .write(
                    &mut *client,
                    scope,
                    company,
                    capability,
                    "finance.receivables.queue_delivery_invoice",
                )
                .await
            {
                Ok(tx) => tx,
                Err(R::CompanyArchived | R::CompanyNotFound | R::Unauthorized) => continue,
                Err(e) => return Err(e),
            };
            execution.fence(tx.sql()).await?;
            let old = store::find(
                tx.sql(),
                crate::deliveries::DELIVERIES,
                scope.tenant(),
                company,
                Some(id),
            )
            .await?
            .ok_or(Error::NotFound)?;
            if old["document_id"].is_number()
                || old["status"] != "delivered"
                || old["waiting_reason"] == "Waiting for all delivery lines."
            {
                continue;
            }
            let order_id = old["order_id"].as_i64().ok_or(Error::Internal)?;
            if order_invoiced_actively(tx.sql(), scope.tenant(), company, order_id).await? {
                continue;
            }
            let part_count = old["part_count"].as_i64().ok_or(Error::Internal)?;
            let arrived_parts: i64 = tx
                .sql()
                .query_one(
                    "SELECT count(*) FROM finance_receivables_sales_delivery_parts \
                     WHERE tenant_id=$1 AND company_id=$2 AND sales_delivery_id=$3",
                    &[&scope.tenant(), &company, &id],
                )
                .await
                .map_err(Error::from)?
                .get(0);
            if arrived_parts != part_count {
                continue;
            }
            if let Some(job) = old["job_id"].as_i64() {
                match bilibi_queue::lookup(tx.sql(), scope.tenant(), job).await {
                    Ok(state) if !state.state.terminal() => continue,
                    Ok(_) | Err(Error::NotFound) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            let system = SystemScope::rehydrate(tx.sql(), scope.tenant(), Some(PRINCIPAL)).await?;
            let job = self
                .queue
                .enqueue_system_within(
                    &mut tx,
                    &system,
                    crate::deliveries::DELIVERY_WORKER,
                    json!({"company_id": company, "sales_delivery_id": id}),
                )
                .await?;
            let tenant = scope.tenant();
            let stamp: String = tx
                .sql()
                .query_one(
                    "SELECT to_char(timezone('UTC',clock_timestamp()),'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
                    &[],
                )
                .await
                .map_err(Error::from)?
                .get(0);
            tx.mutate(move |sql| {
                Box::pin(async move {
                    let mut after = old.clone();
                    after["job_id"] = json!(job.id());
                    after["attempted_at"] = json!(stamp);
                    let mut changes = Vec::new();
                    store::save(
                        sql,
                        crate::deliveries::DELIVERIES,
                        tenant,
                        company,
                        Some(old),
                        after,
                        &mut changes,
                    )
                    .await?;
                    Ok(((), changes))
                })
            })
            .await?;
            tx.commit().await?;
        }
        let _ = client;
        self.sweep_returns(db, execution, scope, capability).await?;
        Ok(())
    }
}

impl InvoiceOrders {
    async fn sweep_returns(
        &self,
        db: &mut Db,
        execution: &Execution,
        scope: &Scope,
        capability: &str,
    ) -> Result<()> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let owner = &self.receivables;
        let rows = {
            let fence = execution
                .begin(&mut *client, "finance.receivables.order_return_sweep")
                .await?;
            let rows = fence
                .sql()
                .query(
                    "SELECT r.id, r.company_id FROM finance_receivables_sales_returns r \
                     JOIN companies c ON c.tenant_id=r.tenant_id AND c.id=r.company_id \
                       AND c.deleted_at IS NULL AND c.status<>'archived' \
                     WHERE r.tenant_id=$1 AND r.status='received' AND r.document_id IS NULL \
                       AND r.waiting_reason <> 'Waiting for all return lines.' \
                       AND (SELECT count(*) FROM finance_receivables_sales_return_parts p \
                            WHERE p.tenant_id=r.tenant_id AND p.company_id=r.company_id \
                              AND p.sales_return_id=r.id) = r.part_count \
                     ORDER BY r.attempted_at NULLS FIRST, r.id LIMIT 100",
                    &[&scope.tenant()],
                )
                .await
                .map_err(Error::from)?;
            fence.commit().await?;
            rows
        };
        for row in rows {
            let id: i64 = row.get(0);
            let company: i64 = row.get(1);
            let mut tx = match owner
                .write(
                    &mut *client,
                    scope,
                    company,
                    capability,
                    "finance.receivables.queue_return_credit",
                )
                .await
            {
                Ok(tx) => tx,
                Err(R::CompanyArchived | R::CompanyNotFound | R::Unauthorized) => continue,
                Err(e) => return Err(e),
            };
            execution.fence(tx.sql()).await?;
            let old = store::find(
                tx.sql(),
                crate::returns::RETURNS,
                scope.tenant(),
                company,
                Some(id),
            )
            .await?
            .ok_or(Error::NotFound)?;
            if old["document_id"].is_number()
                || old["status"] != "received"
                || old["waiting_reason"] == "Waiting for all return lines."
            {
                continue;
            }
            let part_count = old["part_count"].as_i64().ok_or(Error::Internal)?;
            let arrived_parts: i64 = tx
                .sql()
                .query_one(
                    "SELECT count(*) FROM finance_receivables_sales_return_parts \
                     WHERE tenant_id=$1 AND company_id=$2 AND sales_return_id=$3",
                    &[&scope.tenant(), &company, &id],
                )
                .await
                .map_err(Error::from)?
                .get(0);
            if arrived_parts != part_count {
                continue;
            }
            if let Some(job) = old["job_id"].as_i64() {
                match bilibi_queue::lookup(tx.sql(), scope.tenant(), job).await {
                    Ok(state) if !state.state.terminal() => continue,
                    Ok(_) | Err(Error::NotFound) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            let system = SystemScope::rehydrate(tx.sql(), scope.tenant(), Some(PRINCIPAL)).await?;
            let job = self
                .queue
                .enqueue_system_within(
                    &mut tx,
                    &system,
                    crate::returns::RETURN_WORKER,
                    json!({"company_id": company, "sales_return_id": id}),
                )
                .await?;
            let tenant = scope.tenant();
            let stamp: String = tx
                .sql()
                .query_one(
                    "SELECT to_char(timezone('UTC',clock_timestamp()),'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
                    &[],
                )
                .await
                .map_err(Error::from)?
                .get(0);
            tx.mutate(move |sql| {
                Box::pin(async move {
                    let mut after = old.clone();
                    after["job_id"] = json!(job.id());
                    after["attempted_at"] = json!(stamp);
                    let mut changes = Vec::new();
                    store::save(
                        sql,
                        crate::returns::RETURNS,
                        tenant,
                        company,
                        Some(old),
                        after,
                        &mut changes,
                    )
                    .await?;
                    Ok(((), changes))
                })
            })
            .await?;
            tx.commit().await?;
        }
        Ok(())
    }
}
