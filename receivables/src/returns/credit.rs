//! Return credit note review, draft preparation, and queue worker.
use super::{header, return_snapshot, RETURNS, RETURN_JOB_SERVICE, RETURN_WORKER};
use crate::{
    documents, invalid, orders::PRINCIPAL, store, Document, ReceivableError as R, Receivables,
    Result, MANAGE_DOCUMENTS, MODULE,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_ledger::LedgerError;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_queue::{
    Execution, Handler, HandlerBinding, HandlerFuture, Outcome, Worker, HANDLERS, WORKERS,
};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::BTreeSet, sync::Arc};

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

        let book = self
            .ledger
            .book_figures_on(client, scope, company, MANAGE_DOCUMENTS)
            .await?;
        let setup = store::find(client, store::SETUPS, tenant, company, None)
            .await?
            .ok_or(R::NotConfigured)?;
        let chart = self
            .ledger
            .list_accounts_for_on(client, scope, company, MANAGE_DOCUMENTS)
            .await?;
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
        let mut returned_order_lines = BTreeSet::new();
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
                returned_order_lines.insert(l.order_line_number);
                lines.push(json!({
                    "description": l.description,
                    "quantity": l.quantity,
                    "unit_price": l.unit_price,
                    "price_includes_tax": l.price_includes_tax,
                    "tax_code": l.tax_code,
                    "tax_rate": l.tax_rate,
                }));
            }
        }

        let credited_doc = self
            .resolve_credited_invoice(
                client,
                tenant,
                company,
                customer_id,
                ret.order_id,
                &ret.order_number,
                &returned_order_lines,
                attrs.get("credited_document_id").and_then(Value::as_i64),
            )
            .await?;

        let inv_currency = credited_doc["currency_code"]
            .as_str()
            .ok_or(Error::Internal)?;
        if inv_currency != ret.currency_code {
            return Err(invalid(
                "currency_code",
                format!("must match the credited invoice's currency ({inv_currency})"),
            ));
        }

        let invoice_id = credited_doc["id"].as_i64().ok_or(Error::Internal)?;
        let counter_invoice = if crate::counter::undo_return(
            client,
            tenant,
            company,
            ret.order_id,
            ret.return_id,
            invoice_id,
        )
        .await?
        {
            let invoice = documents::read(client, tenant, company, invoice_id).await?;
            crate::commerce_invoice::verify_lines(
                &json!(lines),
                &invoice,
                crate::commerce_invoice::LineOrder::Unordered,
            )?;
            Some(invoice)
        } else {
            // Commerce publishes the return and Undo under different subjects.
            // Its generated reference can defer automatic drafting, never
            // authorize a reversal. Retry remains available for an ordinary return.
            if scope.principal() == Some(PRINCIPAL)
                && row["facts"]["reference"] == format!("Undo counter sale #{}", ret.order_number)
            {
                return Err(invalid(
                    "sales_return_id",
                    "Wait for the counter sale reversal or retry if this is an ordinary return.",
                ));
            }
            None
        };
        let codes = store::list(client, store::TAX, tenant, company).await?;
        if counter_invoice.is_none() {
            for line in &mut lines {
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
        } else if credited_doc["rate_type"].is_null() && !credited_doc["exchange_rate"].is_null() {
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
        let resolved_currency = self
            .resolve_currency_with_saved(
                client,
                scope,
                Some(&json!(inv_currency)),
                &book.currency_code,
                &book.currency_code,
                book.minor_units,
                "currency_code",
                Some((
                    inv_currency,
                    credited_doc["currency_minor_units"]
                        .as_i64()
                        .unwrap_or(i64::from(book.minor_units.get())),
                )),
            )
            .await?;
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
            "sales_return": row,
            "credited_invoice": credited_doc,
            "counter_invoice_id": counter_invoice.as_ref().map(|invoice| invoice.id),
            "book": book,
            "setup": setup,
            "exchange_rate": draft_rate.exchange_rate.map(|r| r.to_string()),
            "rate_type": draft_rate.rate_type,
            "chart": chart,
            "codes": codes,
            "series": eligible[0],
            "customer": customer,
            "attrs": draft_attrs,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn resolve_credited_invoice(
        &self,
        client: &dyn OperationClient,
        tenant: i64,
        company: i64,
        customer_id: i64,
        order_id: i64,
        order_number: &str,
        returned_order_lines: &BTreeSet<i32>,
        explicit_invoice_id: Option<i64>,
    ) -> Result<Value> {
        if let Some(invoice_id) = explicit_invoice_id {
            let doc = store::find(client, store::DOCUMENTS, tenant, company, Some(invoice_id))
                .await?
                .filter(|d| {
                    d["kind"] == "invoice"
                        && d["status"] == "issued"
                        && d["customer_id"] == customer_id
                })
                .ok_or_else(|| {
                    invalid(
                        "credited_document_id",
                        "is not an issued invoice of this customer",
                    )
                })?;
            return Ok(doc);
        }

        // Collect all issued invoices linked to this sales order (either via a
        // delivery or directly via the sales_orders link).
        let candidates = client
            .query(
                "SELECT DISTINCT to_jsonb(d) AS doc, sd.id AS sales_delivery_id, d.id \
                 FROM finance_receivables_documents d \
                 LEFT JOIN finance_receivables_sales_deliveries sd \
                   ON sd.tenant_id=d.tenant_id AND sd.company_id=d.company_id AND sd.document_id=d.id \
                 WHERE d.tenant_id=$1 AND d.company_id=$2 \
                   AND d.kind='invoice' AND d.status='issued' AND d.customer_id=$3 \
                   AND EXISTS (SELECT 1 FROM finance_receivables_sale_invoices i
                    WHERE i.tenant_id=d.tenant_id AND i.company_id=d.company_id AND i.document_id=d.id
                      AND i.order_id=$4 AND i.matches_order) \
                 ORDER BY d.id ASC",
                &[&tenant, &company, &customer_id, &order_id],
            )
            .await?;

        if candidates.is_empty() {
            return Err(invalid(
                "credited_document_id",
                format!(
                    "wait for an issued invoice for sales order {order_number} before preparing a credit note, or choose an invoice on Retry"
                ),
            ));
        }
        if candidates.len() == 1 {
            return Ok(candidates[0].get::<_, Value>(0));
        }

        // Multiple issued invoices exist for the order: auto-link only if
        // exactly one issued invoice covers all returned order lines.
        let mut covering = Vec::new();
        for candidate in &candidates {
            let doc: Value = candidate.get(0);
            let sales_delivery_id: Option<i64> = candidate.get(1);
            let covers = if let Some(sd_id) = sales_delivery_id {
                let delivered_lines: BTreeSet<i32> = client
                    .query(
                        "SELECT DISTINCT (payload->'lines'->0->>'order_line_number')::integer \
                         FROM finance_receivables_sales_delivery_parts \
                         WHERE tenant_id=$1 AND company_id=$2 AND sales_delivery_id=$3",
                        &[&tenant, &company, &sd_id],
                    )
                    .await?
                    .into_iter()
                    .filter_map(|r| r.get::<_, Option<i32>>(0))
                    .collect();
                returned_order_lines.is_subset(&delivered_lines)
            } else {
                // Linked directly to the whole order.
                true
            };
            if covers {
                covering.push(doc);
            }
        }
        if covering.len() == 1 {
            return Ok(covering.into_iter().next().expect("one covering invoice"));
        }
        Err(invalid(
            "credited_document_id",
            format!(
                "multiple issued invoices exist for sales order {order_number}; choose the invoice to credit on Retry"
            ),
        ))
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
        if let Some(document) = old["document_id"].as_i64() {
            return documents::read(tx.sql(), scope.tenant(), company, document).await;
        }
        let draft_attrs = review["attrs"].clone();
        let counter_invoice = if let Some(invoice) = review["counter_invoice_id"].as_i64() {
            Some(documents::read(tx.sql(), scope.tenant(), company, invoice).await?)
        } else {
            None
        };
        let source = counter_invoice.as_ref().map_or(
            documents::DraftSource::Ordinary,
            documents::DraftSource::CounterCredit,
        );
        let draft = self
            .save_part_on(tx, scope, company, None, &draft_attrs, source)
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
        Ok(draft)
    }

    /// Creates at most one draft credit note per received Commerce sales return.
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
