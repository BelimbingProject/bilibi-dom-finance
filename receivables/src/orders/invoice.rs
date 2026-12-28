//! Sales order invoice review and draft preparation.
use super::{header, ORDERS};
use crate::{
    documents, invalid, store, Document, ReceivableError as R, Receivables, Result,
    MANAGE_DOCUMENTS,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};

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
    #[serde(default)]
    subtotal: Option<String>,
    #[serde(default)]
    tax_total: Option<String>,
    #[serde(default)]
    total: Option<String>,
    lines: Vec<OrderLineSnapshot>,
}

#[derive(Deserialize)]
struct OrderLineSnapshot {
    line_number: i32,
    description: String,
    quantity: String,
    unit_price: String,
    #[serde(default)]
    price_includes_tax: bool,
    #[serde(default)]
    tax_code: Option<String>,
    tax_rate: String,
    #[serde(default)]
    subtotal: Option<String>,
    #[serde(default)]
    tax_total: Option<String>,
    #[serde(default)]
    total: Option<String>,
}

async fn find_order(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    sales_order_id: Option<i64>,
    order_id: Option<i64>,
) -> Result<(&'static str, Value)> {
    match (sales_order_id, order_id) {
        (Some(_), Some(_)) => Err(invalid(
            "sales_order_id",
            "supply either sales_order_id or order_id, not both",
        )),
        (None, None) => Err(invalid(
            "sales_order_id",
            "supply sales_order_id or order_id",
        )),
        (Some(id), None) => match store::find(client, ORDERS, tenant, company, Some(id)).await? {
            Some(row) => Ok(("sales_order_id", row)),
            None => {
                let message = match client
                    .query_opt(
                        "SELECT id FROM finance_receivables_sales_orders WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3",
                        &[&tenant, &company, &id],
                    )
                    .await?
                {
                    Some(found) => {
                        let found_id: i64 = found.get(0);
                        format!(
                            "is not a Finance sales_order_id; {id} matches Commerce order_id {id} (Finance sales_order_id {found_id}) — pass order_id: {id} or sales_order_id: {found_id}, or check finance.receivables.sales_order.list"
                        )
                    }
                    None => "is not a copied Finance sales_order_id of this company; if you have a Commerce order ID pass order_id instead, or check finance.receivables.sales_order.list (if it has not arrived yet, confirm the order and check event delivery)".into(),
                };
                Err(invalid("sales_order_id", message))
            }
        },
        (None, Some(commerce_order_id)) => {
            let row = client
                .query_opt(
                    "SELECT to_jsonb(o) FROM finance_receivables_sales_orders o \
                     WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3",
                    &[&tenant, &company, &commerce_order_id],
                )
                .await?
                .map(|r| r.get::<_, Value>(0));
            match row {
                Some(row) => Ok(("order_id", row)),
                None => {
                    let message = match client
                        .query_opt(
                            "SELECT order_id FROM finance_receivables_sales_orders WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                            &[&tenant, &company, &commerce_order_id],
                        )
                        .await?
                    {
                        Some(found) => {
                            let found_order_id: i64 = found.get(0);
                            format!(
                                "is not a Commerce order_id; {commerce_order_id} matches Finance sales_order_id {commerce_order_id} (Commerce order_id {found_order_id}) — pass sales_order_id: {commerce_order_id} or order_id: {found_order_id}, or check finance.receivables.sales_order.list"
                            )
                        }
                        None => "is not a copied Commerce order_id of this company; if you have a Finance row ID pass sales_order_id instead, or check finance.receivables.sales_order.list (if it has not arrived yet, confirm the order and check event delivery)".into(),
                    };
                    Err(invalid("order_id", message))
                }
            }
        }
    }
}

fn verify_totals(
    field: &str,
    prepared: &documents::Prepared,
    totals: &Value,
    source_lines: &[Value],
) -> Result<()> {
    let amount = |v: &Value| -> Result<Decimal> { store::decode(v.clone()).map_err(R::from) };
    for (name, index) in [("subtotal", 0), ("tax_total", 1), ("total", 2)] {
        if let Some(expected_str) = totals[index].as_str() {
            let expected: Decimal = expected_str.parse().map_err(|_| Error::Internal)?;
            if amount(&prepared.after[name])? != expected {
                return Err(invalid(
                    field,
                    "the order totals differ from the invoice totals; review currency precision and tax codes",
                ));
            }
        }
    }
    let invoice_lines = &prepared.replacement.as_ref().ok_or(Error::Internal)?.0;
    for (invoice, source) in invoice_lines.iter().zip(source_lines) {
        if let Some(s) = source["subtotal"].as_str() {
            let expected: Decimal = s.parse().map_err(|_| Error::Internal)?;
            if amount(&invoice["amount"])? != expected {
                return Err(invalid(
                    field,
                    "an order line subtotal differs from the invoice line amount",
                ));
            }
        }
        if let Some(s) = source["tax_total"].as_str() {
            let expected: Decimal = s.parse().map_err(|_| Error::Internal)?;
            if amount(&invoice["tax_amount"])? != expected {
                return Err(invalid(
                    field,
                    "an order line tax total differs from the invoice line tax amount",
                ));
            }
        }
        if let Some(s) = source["total"].as_str() {
            let expected: Decimal = s.parse().map_err(|_| Error::Internal)?;
            if amount(&invoice["amount"])? + amount(&invoice["tax_amount"])? != expected {
                return Err(invalid(
                    field,
                    "an order line total differs from the invoice line total",
                ));
            }
        }
    }
    Ok(())
}

impl Receivables {
    pub(crate) async fn order_review(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        sales_order_id: Option<i64>,
        order_id: Option<i64>,
        attrs: &Value,
    ) -> Result<Value> {
        self.join(client, scope, company, MANAGE_DOCUMENTS).await?;
        let tenant = scope.tenant();
        let (field, row) = find_order(client, tenant, company, sales_order_id, order_id).await?;
        if row["document_id"].is_number() {
            return Ok(json!({"order": row}));
        }
        let row_id = row["id"].as_i64().ok_or(Error::Internal)?;
        let commerce_order_id = row["order_id"].as_i64().ok_or(Error::Internal)?;
        // A Commerce source draft does not write this row's document_id.
        // Return that invoice instead of preparing a second one.
        if let Some(existing) =
            super::direct_invoice_id_on(client, tenant, company, commerce_order_id).await?
        {
            let mut linked = row;
            linked["document_id"] = json!(existing);
            return Ok(json!({"order": linked}));
        }
        let order_number = row["order_number"].as_str().ok_or(Error::Internal)?;
        if row["status"] != "confirmed" {
            return Err(invalid(
                field,
                format!("sales order {order_number} was cancelled"),
            ));
        }

        // Prevent double-invoicing: if any delivery for this order already has
        // an active (non-discarded) invoice, invoice remaining deliveries per
        // delivery through finance.receivables.sales_delivery.invoice.
        let invoiced_deliveries = client
            .query(
                "SELECT sd.id, sd.delivery_number, sd.document_id \
                 FROM finance_receivables_sales_deliveries sd \
                 JOIN finance_receivables_documents doc \
                   ON doc.tenant_id=sd.tenant_id AND doc.company_id=sd.company_id AND doc.id=sd.document_id \
                 WHERE sd.tenant_id=$1 AND sd.company_id=$2 AND sd.order_id=$3 \
                   AND doc.status <> 'discarded' \
                 ORDER BY sd.id",
                &[&tenant, &company, &commerce_order_id],
            )
            .await?;
        if !invoiced_deliveries.is_empty() {
            let refs: Vec<String> = invoiced_deliveries
                .iter()
                .map(|r| {
                    format!(
                        "{} (sales_delivery_id {}, document {})",
                        r.get::<_, String>(1),
                        r.get::<_, i64>(0),
                        r.get::<_, i64>(2),
                    )
                })
                .collect();
            return Err(invalid(
                field,
                format!(
                    "sales order {order_number} already has invoiced deliveries ({}); prepare invoices for remaining deliveries with finance.receivables.sales_delivery.invoice",
                    refs.join(", ")
                ),
            ));
        }

        let parts = client
            .query(
                "SELECT payload FROM finance_receivables_sales_order_parts \
                 WHERE tenant_id=$1 AND company_id=$2 AND sales_order_id=$3 ORDER BY part_index",
                &[&tenant, &company, &row_id],
            )
            .await?;
        if parts.len() != row["part_count"].as_u64().ok_or(Error::Internal)? as usize {
            return Err(invalid(
                field,
                format!("wait for all lines of sales order {order_number} to arrive"),
            ));
        }
        let first: Value = parts[0].get(0);
        let order_head: OrderHeaderSnapshot =
            serde_json::from_value(first).map_err(|_| Error::Invalid)?;
        if order_head.company_id != company || order_head.order_id != commerce_order_id {
            return Err(invalid(
                field,
                "confirmed sales order facts are inconsistent",
            ));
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
        let mut source_lines = Vec::new();
        for (index, p) in parts.iter().enumerate() {
            let payload: Value = p.get(0);
            let part: OrderHeaderSnapshot =
                serde_json::from_value(payload.clone()).map_err(|_| Error::Invalid)?;
            if header(&payload) != row["facts"]
                || part.lines.len() != 1
                || part.lines[0].line_number as usize != index + 1
            {
                return Err(invalid(
                    field,
                    "confirmed sales order lines are inconsistent",
                ));
            }
            let l = part.lines.into_iter().next().expect("one line per part");
            let tax_code_id =
                super::resolve_event_tax_code(&codes, l.tax_code.as_deref(), &l.tax_rate, "order")?;
            let mut line = json!({
                "description": l.description,
                "quantity": l.quantity,
                "unit_price": l.unit_price,
                "price_includes_tax": l.price_includes_tax,
            });
            if let Some(tax_code_id) = tax_code_id {
                line["tax_code_id"] = json!(tax_code_id);
            }
            source_lines.push(json!({
                "subtotal": l.subtotal,
                "tax_total": l.tax_total,
                "total": l.total,
            }));
            lines.push(line);
        }

        let customer = client
            .query_opt(
                "SELECT to_jsonb(c) FROM finance_receivables_customers c \
                 WHERE tenant_id=$1 AND company_id=$2 AND record_kind=$3 AND record_id=$4",
                &[
                    &tenant,
                    &company,
                    &order_head.customer_kind,
                    &order_head.customer_id.to_string(),
                ],
            )
            .await?
            .map(|r| r.get::<_, Value>(0));
        let target = json!({
            "record_kind": order_head.customer_kind,
            "record_id": order_head.customer_id,
        });
        let creation = if let Some(ref cust_row) = customer {
            let parsed = self.customer(client, scope, cust_row.clone()).await?;
            Self::invoiceable(&parsed)?;
            None
        } else {
            let p = self
                .prepare_code(client, scope, company, store::CUSTOMERS, None, &target)
                .await?;
            Some(json!({"customer": p.after, "target": p.target}))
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

        let mut draft_attrs = json!({
            "kind": "invoice",
            "series_id": eligible[0]["id"],
            "customer_id": customer.as_ref().map(|c| c["id"].clone()),
            "currency_code": resolved_currency.code,
            "issue_date": issue,
            "due_date": crate::payment_terms::order_due_date(issue_date, &row["facts"])?,
            "description": format!("Sales order {}", order_head.order_number),
            "lines": lines,
        });
        if let Some(rate) = explicit_rate {
            draft_attrs["exchange_rate"] = json!(rate.to_string());
        } else if let Some(ref rt) = explicit_rate_type {
            draft_attrs["rate_type"] = json!(rt);
        }

        let totals = json!([order_head.subtotal, order_head.tax_total, order_head.total,]);
        let draft_preview = if customer.is_some() {
            let prepared = self
                .prepare_draft(client, scope, company, None, &draft_attrs)
                .await?;
            verify_totals(field, &prepared, &totals, &source_lines)?;
            Some(json!({
                "after": prepared.after,
                "lines": prepared.replacement.as_ref().map(|(l, _)| l),
                "tax_lines": prepared.replacement.as_ref().map(|(_, t)| t),
            }))
        } else {
            None
        };

        Ok(json!({
            "field": field,
            "order": row,
            "book": book,
            "setup": setup,
            "exchange_rate": draft_rate.exchange_rate.map(|r| r.to_string()),
            "rate_type": draft_rate.rate_type,
            "chart": chart,
            "codes": codes,
            "series": eligible[0],
            "customer": customer,
            "creation": creation,
            "target": target,
            "attrs": draft_attrs,
            "totals": totals,
            "source_lines": source_lines,
            "draft": draft_preview,
        }))
    }

    pub(crate) async fn invoice_order_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        sales_order_id: Option<i64>,
        order_id: Option<i64>,
        attrs: &Value,
    ) -> Result<Document> {
        let review = self
            .order_review(tx.sql(), scope, company, sales_order_id, order_id, attrs)
            .await?;
        let old = review["order"].clone();
        if let Some(document) = old["document_id"].as_i64() {
            return documents::read(tx.sql(), scope.tenant(), company, document).await;
        }
        let field = review["field"].as_str().unwrap_or("sales_order_id");
        let mut draft_attrs = review["attrs"].clone();
        if draft_attrs["customer_id"].is_null() {
            let c = self
                .save_customer_on(tx, scope, company, None, &review["target"])
                .await?;
            draft_attrs["customer_id"] = json!(c.id);
            let prepared = self
                .prepare_draft(tx.sql(), scope, company, None, &draft_attrs)
                .await?;
            let source_lines = review["source_lines"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            verify_totals(field, &prepared, &review["totals"], source_lines)?;
        }
        let draft = self
            .save_draft_on(tx, scope, company, None, &draft_attrs)
            .await?;
        let tenant = scope.tenant();
        let document_id = draft.id;
        let commerce_order_id = old["order_id"].as_i64().ok_or(Error::Internal)?;
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut after = old.clone();
                after["document_id"] = json!(document_id);
                after["waiting_reason"] = json!("");
                let mut changes = Vec::new();
                store::save(sql, ORDERS, tenant, company, Some(old), after, &mut changes).await?;
                let waiting_deliveries = sql
                    .query(
                        "SELECT to_jsonb(d) FROM finance_receivables_sales_deliveries d \
                         WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.order_id=$3 \
                           AND d.document_id IS NULL \
                           AND d.waiting_reason <> '' \
                           AND d.waiting_reason <> 'Waiting for all delivery lines.' \
                         ORDER BY d.id",
                        &[&tenant, &company, &commerce_order_id],
                    )
                    .await?;
                for r in waiting_deliveries {
                    let d_old: Value = r.get(0);
                    let mut d_after = d_old.clone();
                    d_after["waiting_reason"] = json!("");
                    store::save(
                        sql,
                        crate::deliveries::DELIVERIES,
                        tenant,
                        company,
                        Some(d_old),
                        d_after,
                        &mut changes,
                    )
                    .await?;
                }
                Ok(((), changes))
            })
        })
        .await?;
        documents::read(tx.sql(), tenant, company, document_id).await
    }

    /// Creates at most one draft invoice per confirmed Commerce sales order
    /// when no delivery for it already has an active invoice, settling any
    /// uninvoiced deliveries for the order. Refusals roll back customer
    /// creation, relationship, and draft together.
    pub async fn invoice_sales_order(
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
                "finance.receivables.invoice_sales_order",
            )
            .await?;
        let attrs = match series {
            Some(sid) => json!({"series_id": sid}),
            None => json!({}),
        };
        let document = self
            .invoice_order_on(&mut tx, scope, company, Some(id), None, &attrs)
            .await?;
        tx.commit().await?;
        Ok(document)
    }
}
