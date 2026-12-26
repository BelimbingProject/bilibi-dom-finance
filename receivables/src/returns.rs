//! Finance-owned copies of Commerce `return_received` v1 events and
//! return-based draft credit note preparation. No publisher dependency.
mod allocation;
mod credit;

pub(crate) use credit::CreditReturn;

use crate::{
    orders::PRINCIPAL,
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

pub(crate) const RETURN_RECEIVED: &str = "commerce/sales.return_received";
pub(crate) const RETURN_WORKER: &str = "finance/receivables-credit-return";
pub(crate) const RETURN_JOB_SERVICE: &str = "finance/receivables.return_credits";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

pub(crate) const RETURNS: Table = Table {
    name: "finance_receivables_sales_returns",
    kind: "finance.receivables.sales_return",
    columns: &[
        "return_id",
        "return_number",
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

pub(super) async fn linked_return(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    document: i64,
) -> Result<Option<Value>> {
    Ok(client.query_opt(
        "SELECT to_jsonb(r) FROM finance_receivables_return_credits c
         JOIN finance_receivables_sales_returns r ON r.id=c.sales_return_id AND r.tenant_id=$1 AND r.company_id=$2
         WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.document_id=$3",
        &[&tenant, &company, &document],
    ).await?.map(|row| row.get(0)))
}

const RETURN_PARTS: Table = Table {
    name: "finance_receivables_sales_return_parts",
    kind: "finance.receivables.sales_return_part",
    columns: &["sales_return_id", "part_index", "event_key", "payload"],
    timestamps: false,
};

/// A copied sales return and its linked credit notes, or why it is held.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SalesReturn {
    pub id: i64,
    pub return_id: i64,
    pub return_number: String,
    pub order_id: i64,
    pub order_number: String,
    pub order_revision: i64,
    pub status: String,
    pub issue_date: String,
    pub document_id: Option<i64>,
    /// All linked credits, in allocation order.
    #[serde(default)]
    pub document_ids: Vec<i64>,
    pub waiting_reason: String,
    #[serde(default)]
    pub currency_code: Option<String>,
    #[serde(default)]
    pub order_status: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct ReturnSnapshot {
    pub(super) company_id: i64,
    pub(super) return_id: i64,
    pub(super) return_number: String,
    pub(super) revision: i64,
    pub(super) status: String,
    pub(super) order_id: i64,
    pub(super) order_number: String,
    pub(super) order_revision: i64,
    pub(super) customer_kind: String,
    pub(super) customer_id: i64,
    pub(super) currency_code: String,
    #[serde(default)]
    pub(super) reason: Option<String>,
    pub(super) part_index: i32,
    pub(super) part_count: i32,
    pub(super) lines: Vec<ReturnLine>,
}

#[derive(Deserialize)]
pub(super) struct ReturnLine {
    pub(super) line_number: i32,
    pub(super) order_line_number: i32,
    pub(super) description: String,
    pub(super) quantity: String,
    pub(super) unit_price: String,
    #[serde(default)]
    pub(super) price_includes_tax: bool,
    #[serde(default)]
    pub(super) tax_code: Option<String>,
    pub(super) tax_rate: String,
}

pub(super) fn return_snapshot(payload: &Value) -> bilibi_database::Result<ReturnSnapshot> {
    let s: ReturnSnapshot = serde_json::from_value(payload.clone()).map_err(|_| Error::Invalid)?;
    if s.company_id <= 0
        || s.return_id <= 0
        || s.order_id <= 0
        || s.order_revision <= 0
        || s.customer_id <= 0
        || s.revision <= 0
        || s.currency_code.len() != 3
        || !matches!(s.customer_kind.as_str(), "company" | "person")
        || s.status != "received"
        || !(1..=100).contains(&s.part_count)
        || !(1..=s.part_count).contains(&s.part_index)
        || s.lines.len() != 1
        || s.lines[0].line_number != s.part_index
        || s.lines[0].order_line_number <= 0
        || s.return_number.is_empty()
        || s.return_number.len() > 100
        || s.order_number.is_empty()
        || s.order_number.len() > 100
    {
        return Err(Error::Invalid);
    }
    Ok(s)
}

pub(super) fn header(payload: &Value) -> Value {
    let mut facts = payload.clone();
    for key in [
        "lines",
        "part_index",
        "revision",
        "status",
        "prices_include_tax",
    ] {
        facts
            .as_object_mut()
            .expect("return snapshot object")
            .remove(key);
    }
    facts
}

inventory::submit! {
    Contribution::new(
        SUBSCRIBERS,
        "finance/receivables.sales_returns",
        provenance!(),
        &Subscriber {
            events: &[On { event: RETURN_RECEIVED, versions: &[1, 2] }],
            handler: &Returns,
        },
    )
}

struct Returns;

impl Subscribe for Returns {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            let s = return_snapshot(&event.payload)?;
            if !matches!(event.version, 1 | 2) || event.tenant != scope.tenant() {
                return Err(Error::Invalid);
            }
            // Core owns the party code; strip customer_code from the stored copy.
            let mut payload = event.payload.clone();
            let obj = payload.as_object_mut().ok_or(Error::Invalid)?;
            obj.remove("customer_code");
            if event.version == 1 {
                if let Some(lines) = obj.get_mut("lines").and_then(Value::as_array_mut) {
                    for l in lines {
                        if let Some(lo) = l.as_object_mut() {
                            lo.remove("price_includes_tax");
                        }
                    }
                }
            }
            let tenant = scope.tenant();
            tx.query_opt(
                "SELECT id FROM companies WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
                &[&tenant, &s.company_id],
            )
            .await?
            .ok_or(Error::NotFound)?;

            let old = tx
                .query_opt(
                    "SELECT to_jsonb(r) FROM finance_receivables_sales_returns r \
                     WHERE tenant_id=$1 AND company_id=$2 AND return_id=$3",
                    &[&tenant, &s.company_id, &s.return_id],
                )
                .await?
                .map(|r| r.get::<_, Value>(0));
            let facts = header(&payload);
            let mut changes = Vec::new();
            let mut ret = if let Some(old) = old {
                if old["facts"] != facts || old["part_count"] != json!(s.part_count) {
                    return Err(Error::Conflict);
                }
                old
            } else {
                store::save(
                    tx,
                    RETURNS,
                    tenant,
                    s.company_id,
                    None,
                    json!({
                        "return_id": s.return_id,
                        "return_number": s.return_number,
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
                        "waiting_reason": "Waiting for all return lines.",
                        "attempted_at": null,
                    }),
                    &mut changes,
                )
                .await?
            };
            if s.revision > ret["revision"].as_i64().ok_or(Error::Internal)? {
                let old = ret.clone();
                ret["revision"] = json!(s.revision);
                ret["status"] = json!(s.status);
                ret = store::save(
                    tx,
                    RETURNS,
                    tenant,
                    s.company_id,
                    Some(old),
                    ret,
                    &mut changes,
                )
                .await?;
            }
            let id = ret["id"].as_i64().ok_or(Error::Internal)?;
            if let Some(existing) = tx
                .query_opt(
                    "SELECT payload FROM finance_receivables_sales_return_parts \
                     WHERE tenant_id=$1 AND company_id=$2 AND sales_return_id=$3 AND part_index=$4",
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
                    RETURN_PARTS,
                    tenant,
                    s.company_id,
                    None,
                    json!({
                        "sales_return_id": id,
                        "part_index": s.part_index,
                        "event_key": event.key,
                        "payload": payload,
                    }),
                    &mut changes,
                )
                .await?;
            }
            if ret["status"] == "received"
                && ret["document_id"].is_null()
                && ret["waiting_reason"] == "Waiting for all return lines."
            {
                let count: i64 = tx
                    .query_one(
                        "SELECT count(*) FROM finance_receivables_sales_return_parts \
                         WHERE tenant_id=$1 AND company_id=$2 AND sales_return_id=$3",
                        &[&tenant, &s.company_id, &id],
                    )
                    .await?
                    .get(0);
                if count == i64::from(s.part_count) {
                    let mut after = ret.clone();
                    after["waiting_reason"] = json!("Waiting for credit note preparation.");
                    store::save(
                        tx,
                        RETURNS,
                        tenant,
                        s.company_id,
                        Some(ret),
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
        handoff_ready_return(changes)
    }
}

fn handoff_ready_return(changes: &[Change]) -> Option<Handoff> {
    let change = changes.iter().find(|c| {
        c.kind == RETURNS.kind
            && c.new["document_id"].is_null()
            && c.new["status"] == "received"
            && c.new["waiting_reason"] == "Waiting for credit note preparation."
    })?;
    let company_id = change.new["company_id"].as_i64()?;
    Some(Handoff {
        worker: RETURN_WORKER,
        principal: PRINCIPAL,
        args: json!({"company_id": company_id, "sales_return_id": change.id}),
    })
}

const RETURN_SELECT: &str = "SELECT to_jsonb(r) || jsonb_build_object(\
    'currency_code', r.facts->>'currency_code',\
    'document_ids', ARRAY(SELECT c.document_id FROM finance_receivables_return_credits c \
        WHERE c.tenant_id=r.tenant_id AND c.company_id=r.company_id AND c.sales_return_id=r.id ORDER BY c.id),\
    'order_status', o.status\
  ) FROM finance_receivables_sales_returns r \
  LEFT JOIN finance_receivables_sales_orders o \
    ON o.tenant_id = r.tenant_id AND o.company_id = r.company_id AND o.order_id = r.order_id";

impl Receivables {
    /// Bounded copied sales returns, authorized for the explicit company, even without Commerce.
    pub async fn sales_returns(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        after: i64,
        limit: i64,
    ) -> Result<Vec<SalesReturn>> {
        let client = db.get().await.map_err(Error::from)?;
        self.sales_returns_on(&**client, scope, company, after, limit)
            .await
    }

    pub(super) async fn sales_returns_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        after: i64,
        limit: i64,
    ) -> Result<Vec<SalesReturn>> {
        self.authorize_on(client, scope, company, VIEW).await?;
        if after < 0 || !(1..=100).contains(&limit) {
            return Err(R::InvalidOption);
        }
        client
            .query(
                &format!(
                    "{RETURN_SELECT} WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id>$3 ORDER BY r.id LIMIT $4"
                ),
                &[&scope.tenant(), &company, &after, &limit],
            )
            .await?
            .iter()
            .map(|r| store::decode(r.get(0)).map_err(R::from))
            .collect()
    }

    pub(super) async fn sales_return_page(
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
                "SELECT count(*) FROM finance_receivables_sales_returns \
                 WHERE tenant_id=$1 AND company_id=$2 AND document_id IS NULL",
                &[&tenant, &company],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        let page = page.min(((total + 24) / 25).max(1));
        let offset = (page - 1) * 25;
        let rows: Vec<SalesReturn> = client
            .query(
                &format!(
                    "{RETURN_SELECT} WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.document_id IS NULL ORDER BY r.id LIMIT 25 OFFSET $3"
                ),
                &[&tenant, &company, &offset],
            )
            .await?
            .iter()
            .map(|r| store::decode(r.get(0)))
            .collect::<bilibi_database::Result<_>>()?;
        // Offer issued invoices per waiting return's order so staff can pick an invoice on Retry.
        let order_ids: Vec<i64> = rows.iter().map(|r| r.order_id).collect();
        let invoices = if order_ids.is_empty() {
            Vec::new()
        } else {
            client
                .query(
                    "SELECT DISTINCT d.id, d.document_reference, d.issue_date::text, d.currency_code, d.currency_minor_units, d.total::text, \
                            COALESCE(sd.order_id, so.order_id, CASE WHEN d.source_kind='commerce/sales_order' THEN d.source_id END) AS order_id, sd.delivery_number \
                     FROM finance_receivables_documents d \
                     LEFT JOIN finance_receivables_sales_deliveries sd \
                       ON sd.tenant_id=d.tenant_id AND sd.company_id=d.company_id AND sd.document_id=d.id \
                     LEFT JOIN finance_receivables_sales_orders so \
                       ON so.tenant_id=d.tenant_id AND so.company_id=d.company_id AND so.document_id=d.id \
                     WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.kind='invoice' AND d.status='issued' \
                       AND COALESCE(sd.order_id, so.order_id, CASE WHEN d.source_kind='commerce/sales_order' THEN d.source_id END) = ANY($3) \
                     ORDER BY d.id DESC",
                    &[&tenant, &company, &order_ids],
                )
                .await?
                .into_iter()
                .map(|r| {
                    json!({
                        "id": r.get::<_, i64>(0),
                        "document_reference": r.get::<_, Option<String>>(1),
                        "issue_date": r.get::<_, Option<String>>(2),
                        "currency_code": r.get::<_, String>(3),
                        "currency_minor_units": r.get::<_, i16>(4),
                        "total": r.get::<_, String>(5),
                        "order_id": r.get::<_, i64>(6),
                        "delivery_number": r.get::<_, Option<String>>(7),
                    })
                })
                .collect()
        };
        Ok(json!({"records": rows, "total": total, "page": page, "invoices": invoices}))
    }
}
