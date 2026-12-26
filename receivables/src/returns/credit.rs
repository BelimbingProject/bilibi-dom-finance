//! Return credit note review, draft preparation, and queue worker.
use super::allocation::{self, CREDITS};
use super::{header, return_snapshot, RETURNS, RETURN_JOB_SERVICE, RETURN_WORKER};
use crate::{
    documents, invalid, orders::PRINCIPAL, store, Document, ReceivableError as R, Receivables,
    Result, MANAGE_DOCUMENTS, MODULE,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_ledger::{LedgerError, MinorUnits, Money};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_queue::{
    Execution, Handler, HandlerBinding, HandlerFuture, Outcome, Worker, HANDLERS, WORKERS,
};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::sync::Arc;

impl Receivables {
    pub(crate) async fn return_review(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<Value> {
        self.join(client, scope, company, MANAGE_DOCUMENTS).await?;
        let tenant = scope.tenant();
        let row = match store::find(client, RETURNS, tenant, company, Some(id)).await? {
            Some(row) => row,
            None => {
                let message = match client
                    .query_opt(
                        "SELECT id FROM finance_receivables_sales_returns WHERE tenant_id=$1 AND company_id=$2 AND return_id=$3",
                        &[&tenant, &company, &id],
                    )
                    .await?
                {
                    Some(found) => {
                        let found_id: i64 = found.get(0);
                        format!(
                            "is not a Finance sales_return_id; {id} matches Commerce return_id {id} (Finance sales_return_id {found_id}) — pass sales_return_id: {found_id}, or check finance.receivables.sales_return.list"
                        )
                    }
                    None => "is not a copied Finance sales_return_id of this company; check finance.receivables.sales_return.list (if it has not arrived yet, confirm the return receipt and check event delivery)".into(),
                };
                return Err(invalid("sales_return_id", message));
            }
        };
        if row["document_id"].is_number() {
            return Ok(json!({"sales_return": row}));
        }
        let parts = client
            .query(
                "SELECT payload FROM finance_receivables_sales_return_parts \
                 WHERE tenant_id=$1 AND company_id=$2 AND sales_return_id=$3 ORDER BY part_index",
                &[&tenant, &company, &id],
            )
            .await?;
        if parts.len() != row["part_count"].as_u64().ok_or(Error::Internal)? as usize {
            return Err(invalid(
                "sales_return_id",
                "wait for all return lines to arrive",
            ));
        }
        let first: Value = parts[0].get(0);
        let ret = return_snapshot(&first)?;

        let series_rows = store::list(client, store::SERIES, tenant, company).await?;
        let series_filter = attrs.get("series_id").and_then(Value::as_i64);
        let active_credit_series: Vec<_> = series_rows
            .iter()
            .filter(|r| r["kind"] == "credit_note" && r["active"] == true)
            .collect();
        if active_credit_series.is_empty() {
            return Err(invalid(
                "series_id",
                "add an active credit note series in Receivables settings",
            ));
        }
        let eligible: Vec<_> = active_credit_series
            .into_iter()
            .filter(|r| series_filter.is_none_or(|sid| r["id"] == sid))
            .collect();
        if eligible.len() != 1 {
            return Err(invalid(
                "series_id",
                "choose one active credit note series; automatic credit notes need exactly one active series",
            ));
        }

        let customer = client
            .query_opt(
                "SELECT to_jsonb(c) FROM finance_receivables_customers c \
                 WHERE tenant_id=$1 AND company_id=$2 AND record_kind=$3 AND record_id=$4",
                &[
                    &tenant,
                    &company,
                    &ret.customer_kind,
                    &ret.customer_id.to_string(),
                ],
            )
            .await?
            .map(|r| r.get::<_, Value>(0))
            .ok_or_else(|| {
                invalid(
                    "credited_document_id",
                    format!(
                        "wait for an issued invoice for sales order {} before preparing a credit note",
                        ret.order_number
                    ),
                )
            })?;
        let customer_id = customer["id"].as_i64().ok_or(Error::Internal)?;

        let mut lines = Vec::new();
        let codes = store::list(client, store::TAX, tenant, company).await?;
        for (index, p) in parts.iter().enumerate() {
            let payload: Value = p.get(0);
            let part = return_snapshot(&payload)?;
            if header(&payload) != row["facts"] || part.part_index as usize != index + 1 {
                return Err(invalid(
                    "sales_return_id",
                    "the return lines do not match the received record",
                ));
            }
            for l in part.lines {
                let qty: Decimal = l
                    .quantity
                    .parse()
                    .map_err(|_| invalid("sales_return_id", "return quantity must be a decimal"))?;
                if qty <= Decimal::ZERO {
                    return Err(invalid(
                        "sales_return_id",
                        format!("return line {} quantity must be positive", l.line_number),
                    ));
                }
                if l.tax_code.is_none() {
                    crate::orders::resolve_event_tax_code(&codes, None, &l.tax_rate, "return")?;
                }
                lines.push((
                    l.order_line_number,
                    qty,
                    json!({
                        "description": l.description,
                        "quantity": l.quantity,
                        "unit_price": l.unit_price,
                        "price_includes_tax": l.price_includes_tax,
                        "tax_code": l.tax_code,
                        "tax_rate": l.tax_rate,
                    }),
                ));
            }
        }

        let reserved = client.query(
            "SELECT q.order_line_number, sum(q.quantity)
             FROM finance_receivables_return_credits c
             JOIN finance_receivables_documents d ON d.id=c.document_id AND d.tenant_id=$1 AND d.company_id=$2 AND d.status<>'discarded'
             CROSS JOIN LATERAL jsonb_to_recordset(c.quantities) q(order_line_number integer,quantity numeric)
             WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.sales_return_id=$3
               AND q.order_line_number IS NOT NULL
             GROUP BY q.order_line_number",
            &[&tenant, &company, &id],
        ).await?;
        for reservation in reserved {
            let number: i32 = reservation.get(0);
            let mut taken: Decimal = reservation.get(1);
            for (_, remaining, _) in lines.iter_mut().filter(|(line, _, _)| *line == number) {
                let qty = taken.min(*remaining);
                *remaining -= qty;
                taken -= qty;
            }
        }
        let explicit = attrs.get("credited_document_id").and_then(Value::as_i64);
        let candidates =
            allocation::candidates(client, tenant, customer_id, &ret, explicit).await?;
        let mut credits = Vec::new();
        let mut shortages = Vec::new();
        for candidate in candidates {
            let mut remaining = lines.clone();
            let (mut candidate_lines, quantities) = candidate.allocate(&mut remaining);
            if candidate_lines.is_empty() {
                continue;
            }
            let credited_doc = candidate.invoice;
            let invoice_id = credited_doc["id"].as_i64().ok_or(Error::Internal)?;
            let counter_invoice = if client
                .query_opt(
                    "SELECT 1 FROM finance_receivables_counter_sales
             WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3
               AND (invoice_id IS NULL OR invoice_id=$4)",
                    &[&tenant, &company, &ret.order_id, &invoice_id],
                )
                .await?
                .is_some()
            {
                let invoice = documents::read(client, tenant, company, invoice_id).await?;
                crate::commerce_invoice::verify_lines(&json!(candidate_lines), &invoice)
                    .is_ok()
                    .then_some(invoice)
            } else {
                None
            };
            if counter_invoice.is_none() {
                for line in &mut candidate_lines {
                    let tax_code_id = crate::orders::resolve_event_tax_code(
                        &codes,
                        line["tax_code"].as_str(),
                        line["tax_rate"].as_str().ok_or(Error::Internal)?,
                        "return",
                    )?;
                    let fields = line.as_object_mut().ok_or(Error::Internal)?;
                    fields.remove("tax_code");
                    fields.remove("tax_rate");
                    if let Some(tax_code_id) = tax_code_id {
                        fields.insert("tax_code_id".into(), json!(tax_code_id));
                    }
                }
            }

            let parsed_rate =
                crate::fx::parse_exchange_rate(attrs.get("exchange_rate"), "exchange_rate")?;
            let parsed_rate_type = crate::fx::parse_rate_type(attrs.get("rate_type"), "rate_type")?;
            let (explicit_rate, explicit_rate_type) = if let Some(invoice) = &counter_invoice {
                (invoice.exchange_rate, None)
            } else if parsed_rate.is_some() || parsed_rate_type.is_some() {
                (parsed_rate, parsed_rate_type)
            } else if credited_doc["rate_type"].is_null()
                && !credited_doc["exchange_rate"].is_null()
            {
                (
                    Some(store::decode::<Decimal>(
                        credited_doc["exchange_rate"].clone(),
                    )?),
                    None,
                )
            } else {
                (None, credited_doc["rate_type"].as_str().map(str::to_owned))
            };

            let ret_date = row["issue_date"].as_str().ok_or(Error::Internal)?;
            let inv_date = credited_doc["issue_date"].as_str().unwrap_or(ret_date);
            let issue = if ret_date < inv_date {
                inv_date
            } else {
                ret_date
            };
            let issue_date: jiff::civil::Date = issue
                .parse()
                .map_err(|_| invalid("issue_date", "is invalid"))?;
            let mut description = match ret
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(reason) => format!(
                    "{reason} (Sales return {} · Order {})",
                    ret.return_number, ret.order_number
                ),
                None => format!(
                    "Sales return {} · Order {}",
                    ret.return_number, ret.order_number
                ),
            };
            if description.chars().count() > 500 {
                description = description.chars().take(500).collect();
            }
            let mut draft_attrs = json!({
                "kind": "credit_note",
                "series_id": eligible[0]["id"],
                "customer_id": customer_id,
                "credited_document_id": credited_doc["id"],
                "currency_code": ret.currency_code,
                "issue_date": issue,
                "description": description,
                "lines": candidate_lines,
            });
            if let Some(rate) = explicit_rate {
                draft_attrs["exchange_rate"] = json!(rate.to_string());
            } else if let Some(ref rt) = explicit_rate_type {
                draft_attrs["rate_type"] = json!(rt);
            }
            let source = counter_invoice.as_ref().map_or(
                documents::DraftSource::Return(&quantities),
                documents::DraftSource::CounterCredit,
            );
            let mut prepared = self
                .prepare_part(client, scope, company, None, &draft_attrs, source)
                .await?;
            let units = MinorUnits::new(
                prepared.after["currency_minor_units"]
                    .as_i64()
                    .ok_or(Error::Internal)?,
            )
            .ok_or(Error::Internal)?;
            let total: Money = store::decode(prepared.after["total"].clone())?;
            let (available_on, balance) = crate::settlements::return_balance(
                client, tenant, company, invoice_id, issue_date, total, units,
            )
            .await?;
            if total > balance {
                let reference = credited_doc["document_reference"]
                    .as_str()
                    .ok_or(Error::Internal)?;
                shortages.push(format!(
                    "{reference} ({} {})",
                    ret.currency_code,
                    (total - balance).display(units)
                ));
                continue;
            }
            if available_on != issue {
                draft_attrs["issue_date"] = json!(available_on);
                prepared = self
                    .prepare_part(client, scope, company, None, &draft_attrs, source)
                    .await?;
            }
            lines = remaining;
            credits.push(json!({
                "credited_invoice": credited_doc,
                "counter_invoice_id": counter_invoice.as_ref().map(|invoice| invoice.id),
                "quantities": quantities,
                "attrs": draft_attrs,
                "draft": prepared.after,
                "lines": prepared.replacement,
                "facts": prepared.facts,
                "balance": balance,
            }));
        }
        if let Some((line, qty, _)) = lines.iter().find(|(_, qty, _)| !qty.is_zero()) {
            let message = if !shortages.is_empty() {
                format!(
                    "Check receipts for {} to reverse the settlement or arrange a refund.",
                    shortages.join(", ")
                )
            } else if explicit.is_some() {
                format!("Clear the invoice choice to match line {line} across invoices.")
            } else {
                format!(
                    "Check issued invoices and credits for order {} line {line} before crediting the remaining {} units.",
                    ret.order_number,
                    qty.normalize()
                )
            };
            return Err(invalid("credited_document_id", message));
        }
        Ok(json!({"sales_return": row, "credits": credits}))
    }

    pub(crate) async fn credit_return_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<Document> {
        let review = self
            .return_review(tx.sql(), scope, company, id, attrs)
            .await?;
        let old = review["sales_return"].clone();
        let Some(credits) = review["credits"].as_array() else {
            let document = old["document_id"].as_i64().ok_or(Error::Internal)?;
            return documents::read(tx.sql(), scope.tenant(), company, document).await;
        };
        let mut links = Vec::new();
        for credit in credits {
            let draft_attrs = &credit["attrs"];
            let counter_invoice = if let Some(invoice) = credit["counter_invoice_id"].as_i64() {
                Some(documents::read(tx.sql(), scope.tenant(), company, invoice).await?)
            } else {
                None
            };
            let quantities = credit["quantities"].as_array().ok_or(Error::Internal)?;
            let source = counter_invoice.as_ref().map_or(
                documents::DraftSource::Return(quantities),
                documents::DraftSource::CounterCredit,
            );
            let draft = self
                .save_part_on(tx, scope, company, None, draft_attrs, source)
                .await?;
            links.push(json!({"sales_return_id": id, "document_id": draft.id, "quantities":credit["quantities"]}));
        }
        let tenant = scope.tenant();
        let document_id = links
            .first()
            .and_then(|l| l["document_id"].as_i64())
            .ok_or(Error::Internal)?;
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut after = old.clone();
                after["document_id"] = json!(document_id);
                after["waiting_reason"] = json!("");
                let mut changes = Vec::new();
                for link in links {
                    store::save(sql, CREDITS, tenant, company, None, link, &mut changes).await?;
                }
                store::save(
                    sql,
                    RETURNS,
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
        documents::read(tx.sql(), tenant, company, document_id).await
    }

    /// Prepare one draft per billed invoice and return the first with all linked IDs.
    /// Staff review and issue the credit note separately.
    pub async fn credit_sales_return(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
        series: Option<i64>,
        credited_document_id: Option<i64>,
    ) -> Result<Document> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                MANAGE_DOCUMENTS,
                "finance.receivables.credit_sales_return",
            )
            .await?;
        let mut attrs = json!({});
        if let Some(sid) = series {
            attrs["series_id"] = json!(sid);
        }
        if let Some(doc_id) = credited_document_id {
            attrs["credited_document_id"] = json!(doc_id);
        }
        let document = self
            .credit_return_on(&mut tx, scope, company, id, &attrs)
            .await?;
        tx.commit().await?;
        Ok(document)
    }
}

fn return_args(args: Value) -> bilibi_database::Result<Value> {
    if args.as_object().is_some_and(|o| o.len() == 2)
        && ["company_id", "sales_return_id"]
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
        RETURN_WORKER,
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
        &Worker {
            max_attempts: 5,
            validate: return_args,
        },
    )
}
inventory::submit! {
    Contribution::new(
        HANDLERS,
        RETURN_WORKER,
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
        &HandlerBinding {
            service: RETURN_JOB_SERVICE,
            capability: MANAGE_DOCUMENTS,
        },
    )
}

pub(crate) struct CreditReturn {
    pub receivables: Arc<Receivables>,
}

impl Handler for CreditReturn {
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
                Err(_) => Outcome::Retry("return_credit_failed"),
            }
        })
    }
}

impl CreditReturn {
    async fn run(&self, db: &mut Db, execution: &Execution, args: Value) -> Result<()> {
        let scope = execution.scope().ok_or(R::Unauthorized)?;
        if scope.principal() != Some(PRINCIPAL) {
            return Err(R::Unauthorized);
        }
        let company = args["company_id"].as_i64().ok_or(R::InvalidOption)?;
        let id = args["sales_return_id"].as_i64().ok_or(R::InvalidOption)?;
        let owner = &self.receivables;
        let client = db.get_mut().await.map_err(Error::from)?;
        let credited = async {
            let mut tx = owner
                .write(
                    &mut *client,
                    scope,
                    company,
                    MANAGE_DOCUMENTS,
                    "finance.receivables.credit_sales_return",
                )
                .await?;
            execution.fence(tx.sql()).await?;
            let document = owner
                .credit_return_on(&mut tx, scope, company, id, &json!({}))
                .await?;
            tx.commit().await?;
            Ok::<_, R>(document)
        }
        .await;
        match credited {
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
                        "Grant the order worker permission to prepare credit notes.".into()
                    }
                    other => other.to_string(),
                };
                let mut tx = owner
                    .write(
                        &mut *client,
                        scope,
                        company,
                        MANAGE_DOCUMENTS,
                        "finance.receivables.return_credit_waiting",
                    )
                    .await?;
                execution.fence(tx.sql()).await?;
                let old = store::find(tx.sql(), RETURNS, scope.tenant(), company, Some(id))
                    .await?
                    .ok_or(Error::NotFound)?;
                if old["document_id"].is_null()
                    && old["status"] == "received"
                    && old["waiting_reason"] != "Waiting for all return lines."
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
                                RETURNS,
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
