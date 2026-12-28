//! Delivery invoice review, draft/auto-issue preparation, and queue worker.
use super::{delivery_snapshot, header, DELIVERIES, DELIVERY_JOB_SERVICE, DELIVERY_WORKER};
use crate::{
    documents, invalid,
    orders::{self, PRINCIPAL},
    store, Document, ReceivableError as R, Receivables, Result, ISSUE, MANAGE_DOCUMENTS, MODULE,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_ledger::LedgerError;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_queue::{
    Execution, Handler, HandlerBinding, HandlerFuture, Outcome, Worker, HANDLERS, WORKERS,
};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};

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
    #[serde(default)]
    price_includes_tax: bool,
    #[serde(default)]
    tax_code: Option<String>,
    tax_rate: String,
}

async fn find_delivery(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    sales_delivery_id: Option<i64>,
    delivery_id: Option<i64>,
) -> Result<(&'static str, Value)> {
    match (sales_delivery_id, delivery_id) {
        (Some(_), Some(_)) => Err(invalid(
            "sales_delivery_id",
            "supply either sales_delivery_id or delivery_id, not both",
        )),
        (None, None) => Err(invalid(
            "sales_delivery_id",
            "supply sales_delivery_id or delivery_id",
        )),
        (Some(id), None) => match store::find(client, DELIVERIES, tenant, company, Some(id)).await?
        {
            Some(row) => Ok(("sales_delivery_id", row)),
            None => {
                let message = match client
                    .query_opt(
                        "SELECT id FROM finance_receivables_sales_deliveries WHERE tenant_id=$1 AND company_id=$2 AND delivery_id=$3",
                        &[&tenant, &company, &id],
                    )
                    .await?
                {
                    Some(found) => {
                        let found_id: i64 = found.get(0);
                        format!(
                            "is not a Finance sales_delivery_id; {id} matches Commerce delivery_id {id} (Finance sales_delivery_id {found_id}) — pass delivery_id: {id} or sales_delivery_id: {found_id}, or check finance.receivables.sales_delivery.list"
                        )
                    }
                    None => "is not a copied Finance sales_delivery_id of this company; if you have a Commerce delivery ID pass delivery_id instead, or check finance.receivables.sales_delivery.list (if it has not arrived yet, mark the delivery delivered and check event delivery)".into(),
                };
                Err(invalid("sales_delivery_id", message))
            }
        },
        (None, Some(commerce_delivery_id)) => {
            let row = client
                .query_opt(
                    "SELECT to_jsonb(d) FROM finance_receivables_sales_deliveries d \
                     WHERE tenant_id=$1 AND company_id=$2 AND delivery_id=$3",
                    &[&tenant, &company, &commerce_delivery_id],
                )
                .await?
                .map(|r| r.get::<_, Value>(0));
            match row {
                Some(row) => Ok(("delivery_id", row)),
                None => {
                    let message = match client
                        .query_opt(
                            "SELECT delivery_id FROM finance_receivables_sales_deliveries WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                            &[&tenant, &company, &commerce_delivery_id],
                        )
                        .await?
                    {
                        Some(found) => {
                            let found_delivery_id: i64 = found.get(0);
                            format!(
                                "is not a Commerce delivery_id; {commerce_delivery_id} matches Finance sales_delivery_id {commerce_delivery_id} (Commerce delivery_id {found_delivery_id}) — pass sales_delivery_id: {commerce_delivery_id} or delivery_id: {found_delivery_id}, or check finance.receivables.sales_delivery.list"
                            )
                        }
                        None => "is not a copied Commerce delivery_id of this company; if you have a Finance row ID pass sales_delivery_id instead, or check finance.receivables.sales_delivery.list (if it has not arrived yet, mark the delivery delivered and check event delivery)".into(),
                    };
                    Err(invalid("delivery_id", message))
                }
            }
        }
    }
}

impl Receivables {
    pub(crate) async fn delivery_review(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        sales_delivery_id: Option<i64>,
        delivery_id: Option<i64>,
        attrs: &Value,
    ) -> Result<Value> {
        self.join(client, scope, company, MANAGE_DOCUMENTS).await?;
        let tenant = scope.tenant();
        let (field, row) =
            find_delivery(client, tenant, company, sales_delivery_id, delivery_id).await?;
        if row["document_id"].is_number() {
            return Ok(json!({"delivery": row}));
        }
        let id = row["id"].as_i64().ok_or(Error::Internal)?;
        let parts = client
            .query(
                "SELECT payload FROM finance_receivables_sales_delivery_parts \
                 WHERE tenant_id=$1 AND company_id=$2 AND sales_delivery_id=$3 ORDER BY part_index",
                &[&tenant, &company, &id],
            )
            .await?;
        if parts.len() != row["part_count"].as_u64().ok_or(Error::Internal)? as usize {
            return Err(invalid(field, "wait for all delivery lines to arrive"));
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
                    field,
                    format!(
                        "wait for confirmed sales order {} to arrive",
                        del.order_number
                    ),
                )
            })?;
        if order_row["status"] != "confirmed" {
            return Err(invalid(
                field,
                format!("sales order {} was cancelled", del.order_number),
            ));
        }
        if let Some(order_doc_id) =
            orders::direct_invoice_id_on(client, tenant, company, del.order_id).await?
        {
            return Err(invalid(
                field,
                format!(
                    "sales order {} already has an invoice (document {order_doc_id}); cannot invoice a delivery for the same order",
                    del.order_number
                ),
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
                field,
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
                field,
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
                    field,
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
                    field,
                    "the delivery lines do not match the delivered record",
                ));
            }
            for l in part.lines {
                let order_line = order_lines_by_num
                    .get(&l.order_line_number)
                    .ok_or_else(|| {
                        invalid(
                            field,
                            format!(
                                "delivery line {} references unknown sales order line {}",
                                l.line_number, l.order_line_number
                            ),
                        )
                    })?;
                if l.product_id != order_line.product_id {
                    return Err(invalid(
                        field,
                        format!(
                            "delivery line {} product does not match sales order line {}",
                            l.line_number, l.order_line_number
                        ),
                    ));
                }
                let del_qty: Decimal = l
                    .quantity
                    .parse()
                    .map_err(|_| invalid(field, "delivery quantity must be a decimal"))?;
                let del_ordered: Decimal = l
                    .ordered_quantity
                    .parse()
                    .map_err(|_| invalid(field, "ordered quantity must be a decimal"))?;
                let ord_qty: Decimal = order_line.quantity.parse().map_err(|_| Error::Internal)?;
                if del_qty <= Decimal::ZERO || del_ordered != ord_qty || del_qty > ord_qty {
                    return Err(invalid(
                        field,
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
                        field,
                        format!(
                            "delivered quantities exceed ordered quantity on line {}",
                            l.order_line_number
                        ),
                    ));
                }
                let tax_code_id = orders::resolve_event_tax_code(
                    &codes,
                    order_line.tax_code.as_deref(),
                    &order_line.tax_rate,
                    "order",
                )?;
                let mut line = json!({
                    "description": order_line.description,
                    "quantity": l.quantity,
                    "unit_price": order_line.unit_price,
                    "price_includes_tax": order_line.price_includes_tax,
                });
                if let Some(tax_code_id) = tax_code_id {
                    line["tax_code_id"] = json!(tax_code_id);
                }
                lines.push(line);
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
            "due_date": crate::payment_terms::order_due_date(issue_date, &order_row["facts"])?,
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

    pub(crate) async fn invoice_delivery_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        sales_delivery_id: Option<i64>,
        delivery_id: Option<i64>,
        attrs: &Value,
    ) -> Result<Document> {
        let review = self
            .delivery_review(
                tx.sql(),
                scope,
                company,
                sales_delivery_id,
                delivery_id,
                attrs,
            )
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
            .save_part_on(
                tx,
                scope,
                company,
                None,
                &draft_attrs,
                documents::DraftSource::Delivery(old["order_id"].as_i64().ok_or(Error::Internal)?),
            )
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
        documents::read(tx.sql(), tenant, company, document_id).await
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
            .invoice_delivery_on(&mut tx, scope, company, Some(id), None, &attrs)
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
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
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
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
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
            if let Some(old) =
                store::find(tx.sql(), DELIVERIES, scope.tenant(), company, Some(id)).await?
            {
                if old["document_id"].is_null() {
                    if let Some(order_id) = old["order_id"].as_i64() {
                        if orders::order_invoiced_actively(
                            tx.sql(),
                            scope.tenant(),
                            company,
                            order_id,
                        )
                        .await?
                        {
                            if old["waiting_reason"] != "" {
                                let tenant = scope.tenant();
                                tx.mutate(move |sql| {
                                    Box::pin(async move {
                                        let mut after = old.clone();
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
                                tx.commit().await?;
                            }
                            return Ok(());
                        }
                    }
                }
            }
            let _ = owner
                .invoice_delivery_on(&mut tx, scope, company, Some(id), None, &json!({}))
                .await?;
            tx.commit().await?;
            Ok::<_, R>(())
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
