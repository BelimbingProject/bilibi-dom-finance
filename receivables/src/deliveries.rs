//! Finance-owned copies of Commerce `delivery_delivered` v1 events and
//! delivery-based invoice preparation / auto-issuance. No publisher dependency.
mod invoice;

pub(crate) use invoice::InvoiceDelivery;

use crate::{
    orders::{order_invoiced_actively, ORDER_NOT_INVOICED_SQL, PRINCIPAL},
    store::{self, Table},
    ReceivableError as R, Receivables, Result, MODULE, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_authz::SystemScope;
use bilibi_database::{Change, Db, Error};
use bilibi_events::{Event, Handoff, On, Subscribe, Subscriber, SubscriberFuture, SUBSCRIBERS};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_postgres::Transaction;

pub(crate) const DELIVERED: &str = "commerce/sales.delivery_delivered";
pub(crate) const DELIVERY_WORKER: &str = "finance/receivables-invoice-delivery";
pub(crate) const DELIVERY_JOB_SERVICE: &str = "finance/receivables.delivery_invoices";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

pub(crate) const DELIVERIES: Table = Table {
    name: "finance_receivables_sales_deliveries",
    kind: "finance.receivables.sales_delivery",
    columns: &[
        "delivery_id",
        "delivery_number",
        "revision",
        "order_id",
        "order_number",
        "order_revision",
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

const DELIVERY_PARTS: Table = Table {
    name: "finance_receivables_sales_delivery_parts",
    kind: "finance.receivables.sales_delivery_part",
    columns: &["sales_delivery_id", "part_index", "event_key", "payload"],
    timestamps: false,
};

/// A copied sales delivery and its linked invoice, or why it is held.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SalesDelivery {
    pub id: i64,
    pub delivery_id: i64,
    pub delivery_number: String,
    pub order_id: i64,
    pub order_number: String,
    pub order_revision: i64,
    pub status: String,
    pub issue_date: String,
    pub document_id: Option<i64>,
    pub waiting_reason: String,
    #[serde(default)]
    pub currency_code: Option<String>,
    #[serde(default)]
    pub order_status: Option<String>,
    #[serde(default)]
    pub quotation_id: Option<i64>,
}

#[derive(Deserialize)]
pub(super) struct DeliverySnapshot {
    pub(super) company_id: i64,
    pub(super) delivery_id: i64,
    pub(super) delivery_number: String,
    pub(super) revision: i64,
    pub(super) status: String,
    pub(super) order_id: i64,
    pub(super) order_number: String,
    pub(super) order_revision: i64,
    pub(super) customer_kind: String,
    pub(super) customer_id: i64,
    #[serde(default)]
    pub(super) reference: Option<String>,
    pub(super) part_index: i32,
    pub(super) part_count: i32,
    pub(super) lines: Vec<DeliveryLine>,
}

#[derive(Deserialize)]
pub(super) struct DeliveryLine {
    pub(super) line_number: i32,
    pub(super) order_line_number: i32,
    #[serde(default)]
    pub(super) product_id: Option<i64>,
    pub(super) ordered_quantity: String,
    pub(super) quantity: String,
}

pub(super) fn delivery_snapshot(payload: &Value) -> bilibi_database::Result<DeliverySnapshot> {
    let s: DeliverySnapshot =
        serde_json::from_value(payload.clone()).map_err(|_| Error::Invalid)?;
    if s.company_id <= 0
        || s.delivery_id <= 0
        || s.order_id <= 0
        || s.order_revision <= 0
        || s.customer_id <= 0
        || s.revision <= 0
        || !matches!(s.customer_kind.as_str(), "company" | "person")
        || s.status != "delivered"
        || !(1..=100).contains(&s.part_count)
        || !(1..=s.part_count).contains(&s.part_index)
        || s.lines.len() != 1
        || s.lines[0].line_number != s.part_index
        || s.lines[0].order_line_number <= 0
        || s.delivery_number.is_empty()
        || s.delivery_number.len() > 100
        || s.order_number.is_empty()
        || s.order_number.len() > 100
    {
        return Err(Error::Invalid);
    }
    Ok(s)
}

pub(super) fn header(payload: &Value) -> Value {
    let mut facts = payload.clone();
    for key in ["lines", "part_index", "revision", "status"] {
        facts
            .as_object_mut()
            .expect("delivery snapshot object")
            .remove(key);
    }
    facts
}

inventory::submit! {
    Contribution::new(
        SUBSCRIBERS,
        "finance/receivables.sales_deliveries",
        provenance!(),
        &Subscriber {
            events: &[On { event: DELIVERED, versions: &[1] }],
            handler: &Deliveries,
        },
    )
}

struct Deliveries;

impl Subscribe for Deliveries {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            let s = delivery_snapshot(&event.payload)?;
            if event.version != 1 || event.tenant != scope.tenant() {
                return Err(Error::Invalid);
            }
            // Core owns the party code; strip customer_code from the stored copy.
            let mut payload = event.payload.clone();
            payload
                .as_object_mut()
                .ok_or(Error::Invalid)?
                .remove("customer_code");
            let tenant = scope.tenant();
            tx.query_opt(
                "SELECT id FROM companies WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
                &[&tenant, &s.company_id],
            )
            .await?
            .ok_or(Error::NotFound)?;

            let old = tx
                .query_opt(
                    "SELECT to_jsonb(d) FROM finance_receivables_sales_deliveries d \
                     WHERE tenant_id=$1 AND company_id=$2 AND delivery_id=$3",
                    &[&tenant, &s.company_id, &s.delivery_id],
                )
                .await?
                .map(|r| r.get::<_, Value>(0));
            let facts = header(&payload);
            let mut changes = Vec::new();
            let mut delivery = if let Some(old) = old {
                if old["facts"] != facts || old["part_count"] != json!(s.part_count) {
                    return Err(Error::Conflict);
                }
                old
            } else {
                store::save(
                    tx,
                    DELIVERIES,
                    tenant,
                    s.company_id,
                    None,
                    json!({
                        "delivery_id": s.delivery_id,
                        "delivery_number": s.delivery_number,
                        "revision": s.revision,
                        "order_id": s.order_id,
                        "order_number": s.order_number,
                        "order_revision": s.order_revision,
                        "status": s.status,
                        "part_count": s.part_count,
                        "facts": facts,
                        "issue_date": crate::orders::event_day(tx, tenant, s.company_id, event).await?,
                        "document_id": null,
                        "job_id": null,
                        "waiting_reason": "Waiting for all delivery lines.",
                        "attempted_at": null,
                    }),
                    &mut changes,
                )
                .await?
            };
            if s.revision > delivery["revision"].as_i64().ok_or(Error::Internal)? {
                let old = delivery.clone();
                delivery["revision"] = json!(s.revision);
                delivery["status"] = json!(s.status);
                delivery = store::save(
                    tx,
                    DELIVERIES,
                    tenant,
                    s.company_id,
                    Some(old),
                    delivery,
                    &mut changes,
                )
                .await?;
            }
            let id = delivery["id"].as_i64().ok_or(Error::Internal)?;
            if let Some(existing) = tx
                .query_opt(
                    "SELECT payload FROM finance_receivables_sales_delivery_parts \
                     WHERE tenant_id=$1 AND company_id=$2 AND sales_delivery_id=$3 AND part_index=$4",
                    &[&tenant, &s.company_id, &id, &s.part_index],
                )
                .await?
            {
                if existing.get::<_, Value>(0) != payload {
                    return Err(Error::Conflict);
                }
            } else {
                store::save(
                    tx,
                    DELIVERY_PARTS,
                    tenant,
                    s.company_id,
                    None,
                    json!({
                        "sales_delivery_id": id,
                        "part_index": s.part_index,
                        "event_key": event.key,
                        "payload": payload,
                    }),
                    &mut changes,
                )
                .await?;
            }
            if delivery["status"] == "delivered"
                && delivery["document_id"].is_null()
                && delivery["waiting_reason"] == "Waiting for all delivery lines."
            {
                let count: i64 = tx
                    .query_one(
                        "SELECT count(*) FROM finance_receivables_sales_delivery_parts \
                         WHERE tenant_id=$1 AND company_id=$2 AND sales_delivery_id=$3",
                        &[&tenant, &s.company_id, &id],
                    )
                    .await?
                    .get(0);
                if count == i64::from(s.part_count) {
                    let order_invoiced =
                        order_invoiced_actively(tx, tenant, s.company_id, s.order_id).await?;
                    let mut after = delivery.clone();
                    after["waiting_reason"] = if order_invoiced {
                        json!("")
                    } else {
                        json!("Waiting for invoice preparation.")
                    };
                    store::save(
                        tx,
                        DELIVERIES,
                        tenant,
                        s.company_id,
                        Some(delivery),
                        after,
                        &mut changes,
                    )
                    .await?;
                }
            }
            Ok(changes)
        })
    }

    fn handoff(&self, _event: &Event, changes: &[Change]) -> Option<Handoff> {
        handoff_ready_delivery(changes)
    }
}

pub(crate) fn handoff_ready_delivery(changes: &[Change]) -> Option<Handoff> {
    let change = changes.iter().find(|c| {
        c.kind == DELIVERIES.kind
            && c.new["document_id"].is_null()
            && c.new["status"] == "delivered"
            && c.new["waiting_reason"] == "Waiting for invoice preparation."
    })?;
    let company_id = change.new["company_id"].as_i64()?;
    Some(Handoff {
        worker: DELIVERY_WORKER,
        principal: PRINCIPAL,
        args: json!({"company_id": company_id, "sales_delivery_id": change.id}),
    })
}

const DELIVERY_SELECT: &str = "SELECT to_jsonb(d) || jsonb_build_object(\
    'currency_code', o.facts->>'currency_code',\
    'order_status', o.status,\
    'quotation_id', CASE WHEN jsonb_typeof(o.facts->'quotation_id') = 'number' THEN (o.facts->>'quotation_id')::bigint ELSE NULL END\
  ) FROM finance_receivables_sales_deliveries d \
  LEFT JOIN finance_receivables_sales_orders o \
    ON o.tenant_id = d.tenant_id AND o.company_id = d.company_id AND o.order_id = d.order_id";

impl Receivables {
    /// Bounded copied deliveries, authorized for the explicit company, even without Commerce.
    pub async fn sales_deliveries(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        after: i64,
        limit: i64,
    ) -> Result<Vec<SalesDelivery>> {
        let client = db.get().await.map_err(Error::from)?;
        self.sales_deliveries_on(&**client, scope, company, after, limit)
            .await
    }

    pub(super) async fn sales_deliveries_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        after: i64,
        limit: i64,
    ) -> Result<Vec<SalesDelivery>> {
        self.authorize_on(client, scope, company, VIEW).await?;
        if after < 0 || !(1..=100).contains(&limit) {
            return Err(R::InvalidOption);
        }
        client
            .query(
                &format!(
                    "{DELIVERY_SELECT} WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id>$3 ORDER BY d.id LIMIT $4"
                ),
                &[&scope.tenant(), &company, &after, &limit],
            )
            .await?
            .iter()
            .map(|r| store::decode(r.get(0)).map_err(R::from))
            .collect()
    }

    pub(super) async fn sales_delivery_page(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        page: i64,
    ) -> Result<Value> {
        self.authorize_on(client, scope, company, VIEW).await?;
        if page < 1 {
            return Err(R::InvalidOption);
        }
        let tenant = scope.tenant();
        let total: i64 = client
            .query_opt(
                &format!(
                    "SELECT count(*) FROM finance_receivables_sales_deliveries d \
                     WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.document_id IS NULL \
                       AND {ORDER_NOT_INVOICED_SQL}"
                ),
                &[&tenant, &company],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        let page = page.min(((total + 24) / 25).max(1));
        let offset = (page - 1) * 25;
        let rows: Vec<SalesDelivery> = client
            .query(
                &format!(
                    "{DELIVERY_SELECT} WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.document_id IS NULL \
                       AND {ORDER_NOT_INVOICED_SQL} ORDER BY d.id LIMIT 25 OFFSET $3"
                ),
                &[&tenant, &company, &offset],
            )
            .await?
            .iter()
            .map(|r| store::decode(r.get(0)))
            .collect::<bilibi_database::Result<_>>()?;
        Ok(json!({"records": rows, "total": total, "page": page}))
    }
}
