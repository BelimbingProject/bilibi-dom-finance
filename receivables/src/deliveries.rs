//! Finance-owned copies of Commerce `delivery_delivered` v1 events and
//! delivery-based invoice preparation / auto-issuance. No publisher dependency.
use crate::{
    documents, invalid,
    orders::{self, PRINCIPAL},
    store::{self, Table},
    Document, ReceivableError as R, Receivables, Result, ISSUE, MANAGE_DOCUMENTS, MODULE, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_authz::SystemScope;
use bilibi_database::{Change, Db, Error, MutationTransaction};
use bilibi_events::{Event, Handoff, On, Subscribe, Subscriber, SubscriberFuture, SUBSCRIBERS};
use bilibi_finance_ledger::LedgerError;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_queue::{
    Execution, Handler, HandlerBinding, HandlerFuture, Outcome, Worker, HANDLERS, WORKERS,
};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};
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

pub(super) const DELIVERIES: Table = Table {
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
}

#[derive(Deserialize)]
struct DeliverySnapshot {
    company_id: i64,
    delivery_id: i64,
    delivery_number: String,
    revision: i64,
    status: String,
    order_id: i64,
    order_number: String,
    order_revision: i64,
    customer_kind: String,
    customer_id: i64,
    #[serde(default)]
    reference: Option<String>,
    part_index: i32,
    part_count: i32,
    lines: Vec<DeliveryLine>,
}

#[derive(Deserialize)]
struct DeliveryLine {
    line_number: i32,
    order_line_number: i32,
    #[serde(default)]
    product_id: Option<i64>,
    ordered_quantity: String,
    quantity: String,
}

#[derive(Deserialize)]
struct OrderHeaderSnapshot {
    company_id: i64,
    order_id: i64,
    order_number: String,
    customer_kind: String,
    customer_id: i64,
    currency_code: String,
    #[serde(default)]
    exchange_rate: Option<Value>,
    #[serde(default)]
    rate_type: Option<Value>,
    lines: Vec<OrderLineSnapshot>,
}

#[derive(Deserialize)]
struct OrderLineSnapshot {
    line_number: i32,
    #[serde(default)]
    product_id: Option<i64>,
    description: String,
    quantity: String,
    unit_price: String,
    tax_code: String,
    tax_rate: String,
}

fn delivery_snapshot(payload: &Value) -> bilibi_database::Result<DeliverySnapshot> {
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

fn header(payload: &Value) -> Value {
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
                        "issue_date": event.recorded_at.get(..10).ok_or(Error::Invalid)?,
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
                    let mut after = delivery.clone();
                    after["waiting_reason"] = json!("Waiting for invoice preparation.");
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
    'order_status', o.status\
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
                "SELECT count(*) FROM finance_receivables_sales_deliveries \
                 WHERE tenant_id=$1 AND company_id=$2 AND document_id IS NULL",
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
                    "{DELIVERY_SELECT} WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.document_id IS NULL ORDER BY d.id LIMIT 25 OFFSET $3"
                ),
                &[&tenant, &company, &offset],
            )
            .await?
            .iter()
            .map(|r| store::decode(r.get(0)))
            .collect::<bilibi_database::Result<_>>()?;
        Ok(json!({"records": rows, "total": total, "page": page}))
    }

    pub(super) async fn delivery_review(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<Value> {
        self.join(client, scope, company, MANAGE_DOCUMENTS).await?;
        let tenant = scope.tenant();
        let row = store::find(client, DELIVERIES, tenant, company, Some(id))
            .await?
            .ok_or_else(|| {
                invalid(
                    "sales_delivery_id",
                    "is not a copied sales delivery of this company",
                )
            })?;
        if row["document_id"].is_number() {
            return Ok(json!({"delivery": row}));
        }
        let parts = client
            .query(
                "SELECT payload FROM finance_receivables_sales_delivery_parts \
                 WHERE tenant_id=$1 AND company_id=$2 AND sales_delivery_id=$3 ORDER BY part_index",
                &[&tenant, &company, &id],
            )
            .await?;
        if parts.len() != row["part_count"].as_u64().ok_or(Error::Internal)? as usize {
            return Err(invalid(
                "sales_delivery_id",
                "wait for all delivery lines to arrive",
            ));
        }
        let first: Value = parts[0].get(0);
        let del = delivery_snapshot(&first)?;
        let order_row = client
            .query_opt(
                "SELECT to_jsonb(o) FROM finance_receivables_sales_orders o \
                 WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3",
                &[&tenant, &company, &del.order_id],
            )
            .await?
            .map(|r| r.get::<_, Value>(0))
            .ok_or_else(|| {
                invalid(
                    "sales_delivery_id",
                    format!(
                        "wait for confirmed sales order {} to arrive",
                        del.order_number
                    ),
                )
            })?;
        if order_row["status"] != "confirmed" {
            return Err(invalid(
                "sales_delivery_id",
                format!("sales order {} was cancelled", del.order_number),
            ));
        }
        let order_row_id = order_row["id"].as_i64().ok_or(Error::Internal)?;
        let order_parts = client
            .query(
                "SELECT payload FROM finance_receivables_sales_order_parts \
                 WHERE tenant_id=$1 AND company_id=$2 AND sales_order_id=$3 ORDER BY part_index",
                &[&tenant, &company, &order_row_id],
            )
            .await?;
        if order_parts.len() != order_row["part_count"].as_u64().ok_or(Error::Internal)? as usize {
            return Err(invalid(
                "sales_delivery_id",
                format!(
                    "wait for all lines of sales order {} to arrive",
                    del.order_number
                ),
            ));
        }
        let order_first: Value = order_parts[0].get(0);
        let order_head: OrderHeaderSnapshot =
            serde_json::from_value(order_first.clone()).map_err(|_| Error::Invalid)?;
        if order_head.company_id != del.company_id
            || order_head.order_id != del.order_id
            || order_head.customer_kind != del.customer_kind
            || order_head.customer_id != del.customer_id
        {
            return Err(invalid(
                "sales_delivery_id",
                "delivery customer does not match the confirmed sales order",
            ));
        }
        let mut order_lines_by_num: BTreeMap<i32, OrderLineSnapshot> = BTreeMap::new();
        for (index, p) in order_parts.iter().enumerate() {
            let payload: Value = p.get(0);
            let part: OrderHeaderSnapshot =
                serde_json::from_value(payload.clone()).map_err(|_| Error::Invalid)?;
            if orders::header(&payload) != order_row["facts"]
                || part.lines.len() != 1
                || part.lines[0].line_number as usize != index + 1
            {
                return Err(invalid(
                    "sales_delivery_id",
                    "confirmed sales order lines are inconsistent",
                ));
            }
            let line = part.lines.into_iter().next().expect("one line per part");
            order_lines_by_num.insert(line.line_number, line);
        }

        // Sum all delivered quantities across recorded deliveries for this order
        // to reject over-delivery against the expected confirmed order.
        let cum_rows = client
            .query(
                "SELECT (p.payload->'lines'->0->>'order_line_number')::integer AS line_num, \
                        sum((p.payload->'lines'->0->>'quantity')::numeric)::text \
                 FROM finance_receivables_sales_delivery_parts p \
                 JOIN finance_receivables_sales_deliveries d \
                   ON d.tenant_id=p.tenant_id AND d.company_id=p.company_id AND d.id=p.sales_delivery_id \
                 WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.order_id=$3 AND d.status='delivered' \
                 GROUP BY 1",
                &[&tenant, &company, &del.order_id],
            )
            .await?;
        let mut cum_qty: BTreeMap<i32, Decimal> = BTreeMap::new();
        for r in cum_rows {
            let line_num: i32 = r.get(0);
            let qty: Decimal = r.get::<_, String>(1).parse().map_err(|_| Error::Internal)?;
            cum_qty.insert(line_num, qty);
        }

        let book = self
            .ledger
            .book_figures_on(client, scope, company, MANAGE_DOCUMENTS)
            .await?;
        let resolved_currency = self
            .resolve_currency_with_saved(
                client,
                scope,
                Some(&json!(order_head.currency_code)),
                &book.currency_code,
                &book.currency_code,
                book.minor_units,
                "currency_code",
                None,
            )
            .await?;
        let setup = store::find(client, store::SETUPS, tenant, company, None)
            .await?
            .ok_or(R::NotConfigured)?;
        let chart = self
            .ledger
            .list_accounts_for_on(client, scope, company, MANAGE_DOCUMENTS)
            .await?;
        let codes = store::list(client, store::TAX, tenant, company).await?;
        let series_rows = store::list(client, store::SERIES, tenant, company).await?;
        let series_filter = attrs.get("series_id").and_then(Value::as_i64);
        let active_invoice_series: Vec<_> = series_rows
            .iter()
            .filter(|r| r["kind"] == "invoice" && r["active"] == true)
            .collect();
        if active_invoice_series.is_empty() {
            return Err(invalid(
                "series_id",
                "add an active invoice series in Receivables settings",
            ));
        }
        let eligible: Vec<_> = active_invoice_series
            .into_iter()
            .filter(|r| series_filter.is_none_or(|sid| r["id"] == sid))
            .collect();
        if eligible.len() != 1 {
            return Err(invalid(
                "series_id",
                "choose one active invoice series; automatic drafts need exactly one active invoice series",
            ));
        }

        let mut lines = Vec::new();
        for (index, p) in parts.iter().enumerate() {
            let payload: Value = p.get(0);
            let part = delivery_snapshot(&payload)?;
            if header(&payload) != row["facts"] || part.part_index as usize != index + 1 {
                return Err(invalid(
                    "sales_delivery_id",
                    "the delivery lines do not match the delivered record",
                ));
            }
            for l in part.lines {
                let order_line = order_lines_by_num
                    .get(&l.order_line_number)
                    .ok_or_else(|| {
                        invalid(
                            "sales_delivery_id",
                            format!(
                                "delivery line {} references unknown sales order line {}",
                                l.line_number, l.order_line_number
                            ),
                        )
                    })?;
                if l.product_id != order_line.product_id {
                    return Err(invalid(
                        "sales_delivery_id",
                        format!(
                            "delivery line {} product does not match sales order line {}",
                            l.line_number, l.order_line_number
                        ),
                    ));
                }
                let del_qty: Decimal = l.quantity.parse().map_err(|_| {
                    invalid("sales_delivery_id", "delivery quantity must be a decimal")
                })?;
                let del_ordered: Decimal = l.ordered_quantity.parse().map_err(|_| {
                    invalid("sales_delivery_id", "ordered quantity must be a decimal")
                })?;
                let ord_qty: Decimal = order_line.quantity.parse().map_err(|_| Error::Internal)?;
                if del_qty <= Decimal::ZERO || del_ordered != ord_qty || del_qty > ord_qty {
                    return Err(invalid(
                        "sales_delivery_id",
                        format!(
                            "delivery line {} quantity does not fit sales order line {}",
                            l.line_number, l.order_line_number
                        ),
                    ));
                }
                if cum_qty
                    .get(&l.order_line_number)
                    .is_some_and(|total| *total > ord_qty)
                {
                    return Err(invalid(
                        "sales_delivery_id",
                        format!(
                            "delivered quantities exceed ordered quantity on line {}",
                            l.order_line_number
                        ),
                    ));
                }
                let code = codes
                    .iter()
                    .find(|c| c["code"] == order_line.tax_code && c["active"] == true)
                    .ok_or_else(|| {
                        invalid(
                            "tax_code",
                            "add or activate each order tax code in Receivables settings",
                        )
                    })?;
                let rate: Decimal = store::decode(code["rate"].clone())?;
                if order_line.tax_rate.parse::<Decimal>().ok() != Some(rate) {
                    return Err(invalid(
                        "tax_code",
                        "the order tax rate differs from the Receivables tax code",
                    ));
                }
                lines.push(json!({
                    "description": order_line.description,
                    "quantity": l.quantity,
                    "unit_price": order_line.unit_price,
                    "tax_code_id": code["id"],
                }));
            }
        }

        let customer = client
            .query_opt(
                "SELECT to_jsonb(c) FROM finance_receivables_customers c \
                 WHERE tenant_id=$1 AND company_id=$2 AND record_kind=$3 AND record_id=$4",
                &[
                    &tenant,
                    &company,
                    &del.customer_kind,
                    &del.customer_id.to_string(),
                ],
            )
            .await?
            .map(|r| r.get::<_, Value>(0));
        let target = json!({"record_kind": del.customer_kind, "record_id": del.customer_id});
        let (creation, customer_facts) = if let Some(ref cust_row) = customer {
            let parsed = self.customer(client, scope, cust_row.clone()).await?;
            Self::invoiceable(&parsed)?;
            (None, Some(parsed))
        } else {
            let p = self
                .prepare_code(client, scope, company, store::CUSTOMERS, None, &target)
                .await?;
            (Some(json!({"customer": p.after, "target": p.target})), None)
        };

        let parsed_rate =
            crate::fx::parse_exchange_rate(attrs.get("exchange_rate"), "exchange_rate")?;
        let parsed_rate_type = crate::fx::parse_rate_type(attrs.get("rate_type"), "rate_type")?;
        let (explicit_rate, explicit_rate_type) = if parsed_rate.is_some()
            || parsed_rate_type.is_some()
        {
            (parsed_rate, parsed_rate_type)
        } else {
            let order_rate =
                crate::fx::parse_exchange_rate(order_head.exchange_rate.as_ref(), "exchange_rate")?;
            let order_rate_type =
                crate::fx::parse_rate_type(order_head.rate_type.as_ref(), "rate_type")?;
            if order_rate.is_some() {
                (order_rate, None)
            } else {
                (None, order_rate_type)
            }
        };
        let issue = row["issue_date"].as_str().ok_or(Error::Internal)?;
        let issue_date: Date = issue
            .parse()
            .map_err(|_| invalid("issue_date", "is invalid"))?;
        let draft_rate = self
            .resolve_draft_rate(
                client,
                scope,
                company,
                &resolved_currency.code,
                &book.currency_code,
                explicit_rate,
                explicit_rate_type.clone(),
                Some(issue_date),
            )
            .await?;

        let auto_issue = setup["auto_issue_delivery_invoices"] == json!(true);
        if auto_issue {
            self.join(client, scope, company, ISSUE).await?;
            let issue_book = self.ledger.get_book_on(client, scope, company).await?;
            let _ = self.ledger.list_accounts_on(client, scope, company).await?;
            self.resolve_posting_rate(
                client,
                scope,
                company,
                &resolved_currency.code,
                &issue_book.currency_code,
                explicit_rate,
                explicit_rate_type.clone(),
                issue_date,
            )
            .await?;
            let day = issue.to_owned().try_into().map_err(|_| Error::Internal)?;
            if let Some(ref cust) = customer_facts {
                self.frozen_party(client, scope, &cust.party, &day).await?;
            } else {
                let facts = bilibi_finance_ledger::PartyLinks::new(&self.parties)
                    .summary(client, scope, &del.customer_kind, del.customer_id)
                    .await?;
                self.frozen_party(client, scope, &facts, &day).await?;
            }
        }

        let description = match del
            .reference
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(reference) => format!(
                "Sales order {} · Delivery {} ({reference})",
                order_head.order_number, del.delivery_number
            ),
            None => format!(
                "Sales order {} · Delivery {}",
                order_head.order_number, del.delivery_number
            ),
        };
        let mut draft_attrs = json!({
            "kind": "invoice",
            "series_id": eligible[0]["id"],
            "customer_id": customer.as_ref().map(|c| c["id"].clone()),
            "currency_code": resolved_currency.code,
            "issue_date": issue,
            "description": description,
            "lines": lines,
        });
        if let Some(rate) = explicit_rate {
            draft_attrs["exchange_rate"] = json!(rate.to_string());
        } else if let Some(ref rt) = explicit_rate_type {
            draft_attrs["rate_type"] = json!(rt);
        }
        Ok(json!({
            "delivery": row,
            "order": order_row,
            "book": book,
            "setup": setup,
            "auto_issue": auto_issue,
            "exchange_rate": draft_rate.exchange_rate.map(|r| r.to_string()),
            "rate_type": draft_rate.rate_type,
            "chart": chart,
            "codes": codes,
            "series": eligible[0],
            "customer": customer,
            "creation": creation,
            "target": target,
            "attrs": draft_attrs,
        }))
    }

    pub(super) async fn invoice_delivery_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<Document> {
        let review = self
            .delivery_review(tx.sql(), scope, company, id, attrs)
            .await?;
        let old = review["delivery"].clone();
        if let Some(document) = old["document_id"].as_i64() {
            return documents::read(tx.sql(), scope.tenant(), company, document).await;
        }
        let mut draft_attrs = review["attrs"].clone();
        if draft_attrs["customer_id"].is_null() {
            let c = self
                .save_customer_on(tx, scope, company, None, &review["target"])
                .await?;
            draft_attrs["customer_id"] = json!(c.id);
        }
        let draft = self
            .save_draft_on(tx, scope, company, None, &draft_attrs)
            .await?;
        let tenant = scope.tenant();
        let document_id = draft.id;
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut after = old.clone();
                after["document_id"] = json!(document_id);
                after["waiting_reason"] = json!("");
                let mut changes = Vec::new();
                store::save(
                    sql,
                    DELIVERIES,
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
        if review["auto_issue"] == json!(true) {
            return self
                .issue_document_on(tx, scope, company, document_id, &json!({}))
                .await;
        }
        Ok(draft)
    }

    /// Creates at most one invoice per delivered Commerce delivery. Refusals
    /// roll back customer, relationship, draft, and auto-issuance together.
    pub async fn invoice_sales_delivery(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
        series: Option<i64>,
    ) -> Result<Document> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                MANAGE_DOCUMENTS,
                "finance.receivables.invoice_sales_delivery",
            )
            .await?;
        let attrs = match series {
            Some(sid) => json!({"series_id": sid}),
            None => json!({}),
        };
        let document = self
            .invoice_delivery_on(&mut tx, scope, company, id, &attrs)
            .await?;
        tx.commit().await?;
        Ok(document)
    }
}

fn delivery_args(args: Value) -> bilibi_database::Result<Value> {
    if args.as_object().is_some_and(|o| o.len() == 2)
        && ["company_id", "sales_delivery_id"]
            .iter()
            .all(|key| args[*key].as_i64().is_some_and(|n| n > 0))
    {
        Ok(args)
    } else {
        Err(Error::Invalid)
    }
}

inventory::submit! {
    Contribution::new(
        WORKERS,
        DELIVERY_WORKER,
        provenance!(),
        &Worker {
            max_attempts: 5,
            validate: delivery_args,
        },
    )
}
inventory::submit! {
    Contribution::new(
        HANDLERS,
        DELIVERY_WORKER,
        provenance!(),
        &HandlerBinding {
            service: DELIVERY_JOB_SERVICE,
            capability: MANAGE_DOCUMENTS,
        },
    )
}

pub(crate) struct InvoiceDelivery {
    pub receivables: Arc<Receivables>,
}

impl Handler for InvoiceDelivery {
    fn perform<'a>(
        &'a self,
        db: &'a mut Db,
        execution: &'a Execution,
        args: Value,
    ) -> HandlerFuture<'a> {
        Box::pin(async move {
            match self.run(db, execution, args).await {
                Ok(()) => Outcome::Completed,
                Err(R::Unauthorized) => Outcome::Cancel("actor_refused"),
                Err(_) => Outcome::Retry("delivery_invoice_failed"),
            }
        })
    }
}

impl InvoiceDelivery {
    async fn run(&self, db: &mut Db, execution: &Execution, args: Value) -> Result<()> {
        let scope = execution.scope().ok_or(R::Unauthorized)?;
        if scope.principal() != Some(PRINCIPAL) {
            return Err(R::Unauthorized);
        }
        let company = args["company_id"].as_i64().ok_or(R::InvalidOption)?;
        let id = args["sales_delivery_id"].as_i64().ok_or(R::InvalidOption)?;
        let owner = &self.receivables;
        let client = db.get_mut().await.map_err(Error::from)?;
        let invoiced = async {
            let mut tx = owner
                .write(
                    &mut *client,
                    scope,
                    company,
                    MANAGE_DOCUMENTS,
                    "finance.receivables.invoice_sales_delivery",
                )
                .await?;
            execution.fence(tx.sql()).await?;
            let document = owner
                .invoice_delivery_on(&mut tx, scope, company, id, &json!({}))
                .await?;
            tx.commit().await?;
            Ok::<_, R>(document)
        }
        .await;
        match invoiced {
            Ok(_) => {}
            Err(R::Failed(e) | R::Ledger(LedgerError::Failed(e))) => return Err(e.into()),
            Err(R::CompanyArchived | R::CompanyNotFound) => return Ok(()),
            Err(e) => {
                let reason = match e {
                    R::Invalid(fields) => fields
                        .iter()
                        .map(|f| f.message.as_str())
                        .collect::<Vec<_>>()
                        .join("; "),
                    R::Ledger(LedgerError::Invalid(fields)) => fields
                        .iter()
                        .map(|f| f.message.as_str())
                        .collect::<Vec<_>>()
                        .join("; "),
                    R::Unauthorized | R::Ledger(LedgerError::Unauthorized) => {
                        "Grant the order worker permission to prepare invoices, create customers, and (when auto-issuing) issue invoices and post to the ledger."
                            .into()
                    }
                    other => other.to_string(),
                };
                let mut tx = owner
                    .write(
                        &mut *client,
                        scope,
                        company,
                        MANAGE_DOCUMENTS,
                        "finance.receivables.delivery_invoice_waiting",
                    )
                    .await?;
                execution.fence(tx.sql()).await?;
                let old = store::find(tx.sql(), DELIVERIES, scope.tenant(), company, Some(id))
                    .await?
                    .ok_or(Error::NotFound)?;
                if old["document_id"].is_null()
                    && old["status"] == "delivered"
                    && old["waiting_reason"] != "Waiting for all delivery lines."
                    && old["waiting_reason"] != reason
                {
                    let tenant = scope.tenant();
                    tx.mutate(move |sql| {
                        Box::pin(async move {
                            let mut after = old.clone();
                            after["waiting_reason"] = json!(reason);
                            let mut changes = Vec::new();
                            store::save(
                                sql,
                                DELIVERIES,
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
                }
                tx.commit().await?;
            }
        }
        Ok(())
    }
}
