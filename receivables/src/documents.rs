//! Bilimbi Receivables.Documents, NR1: unnumbered drafts with whole-line
//! replacement, tax rounded per line, and a kept discard (never deletion).
mod calculation;
pub(crate) mod parts;

use self::calculation::{apply_functional_taxes, calculate, stored_money};
use crate::{
    authorize, invalid,
    store::{self, CUSTOMERS, DOCUMENTS, LINES, SERIES, SETUPS, TAX, TAX_LINES},
    validation as v, Document, DocumentQuery, ReceivableError as R, Receivables, Result,
    MANAGE_CUSTOMERS, MANAGE_DOCUMENTS, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_ledger::Money;
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};

#[derive(Clone, Copy)]
pub(super) enum DraftSource<'a> {
    Ordinary,
    Delivery(i64),
    Return(&'a [Value]),
    CounterCredit(&'a Document),
}

pub(super) struct Prepared {
    pub before: Option<Value>,
    pub after: Value,
    pub replacement: Option<(Vec<Value>, Vec<Value>)>,
    pub tax_updates: Vec<(Value, Value)>,
    pub facts: Value,
}

// A single statement gives headers and children the same MVCC snapshot.
pub(crate) const READ: &str = "SELECT to_jsonb(d) || jsonb_build_object(
 'sales_order',(SELECT to_jsonb(o) || jsonb_build_object('currency_code',o.facts->>'currency_code','quotation_id',CASE WHEN jsonb_typeof(o.facts->'quotation_id')='number' THEN (o.facts->>'quotation_id')::bigint ELSE NULL END) FROM finance_receivables_sales_orders o WHERE o.tenant_id=$1 AND o.company_id=$2 AND o.document_id=d.id),
 'sales_delivery',(SELECT to_jsonb(sd) || jsonb_build_object('currency_code',o.facts->>'currency_code','order_status',o.status,'quotation_id',CASE WHEN jsonb_typeof(o.facts->'quotation_id')='number' THEN (o.facts->>'quotation_id')::bigint ELSE NULL END) FROM finance_receivables_sales_deliveries sd LEFT JOIN finance_receivables_sales_orders o ON o.tenant_id=sd.tenant_id AND o.company_id=sd.company_id AND o.order_id=sd.order_id WHERE sd.tenant_id=$1 AND sd.company_id=$2 AND sd.document_id=d.id),
 'sales_return',(SELECT to_jsonb(sr) || jsonb_build_object('document_ids',ARRAY(SELECT c.document_id FROM finance_receivables_return_credits c WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.sales_return_id=sr.id ORDER BY c.id),'currency_code',sr.facts->>'currency_code','order_status',o.status) FROM finance_receivables_return_credits rc JOIN finance_receivables_sales_returns sr ON sr.tenant_id=rc.tenant_id AND sr.company_id=rc.company_id AND sr.id=rc.sales_return_id LEFT JOIN finance_receivables_sales_orders o ON o.tenant_id=sr.tenant_id AND o.company_id=sr.company_id AND o.order_id=sr.order_id WHERE sr.tenant_id=$1 AND sr.company_id=$2 AND rc.document_id=d.id),
 'settlements',COALESCE((SELECT jsonb_agg(to_jsonb(e)-'review' ORDER BY e.settlement_number) FROM finance_receivables_settlements e WHERE e.tenant_id=$1 AND e.company_id=$2 AND (e.credit_document_id=d.id OR e.target_document_id=d.id)),'[]'::jsonb),
 'opening',(SELECT i.source_facts || jsonb_build_object('source_reference',b.source_reference,'conversion_date',b.conversion_date::text,'batch_id',b.id,'replaced_by_batch_id',(SELECT x.batch_id FROM finance_receivables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.replaces_batch_id=b.id)) FROM finance_receivables_opening_items i JOIN finance_receivables_opening_batches b ON b.id=i.batch_id AND b.tenant_id=$1 AND b.company_id=$2 WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id),
 'write_offs',COALESCE((SELECT jsonb_agg(to_jsonb(w) || jsonb_build_object('functional_amount',COALESCE((SELECT e.functional_amount FROM finance_receivables_write_off_events e WHERE e.write_off_id=w.id AND e.tenant_id=$1 AND e.company_id=$2 AND e.event='approved' ORDER BY e.id DESC LIMIT 1),w.functional_amount),'events',COALESCE((SELECT jsonb_agg(to_jsonb(e) ORDER BY e.id) FROM finance_receivables_write_off_events e WHERE e.write_off_id=w.id AND e.tenant_id=$1 AND e.company_id=$2),'[]'::jsonb)) ORDER BY w.id) FROM finance_receivables_write_offs w WHERE w.document_id=d.id AND w.tenant_id=$1 AND w.company_id=$2),'[]'::jsonb),
 'contra_settlements',COALESCE((SELECT jsonb_agg(jsonb_build_object('id',cs.id,'contra_id',cs.contra_id,'contra_number',cs.contra_number,'contra_reference',cs.contra_reference,'contra_date',cs.contra_date::text,'document_id',cs.document_id,'customer_id',cs.customer_id,'currency_code',cs.currency_code,'currency_minor_units',cs.currency_minor_units,'functional_currency_code',cs.functional_currency_code,'amount',cs.amount::text,'functional_settled_amount',cs.functional_settled_amount::text,'ledger_entry_id',cs.ledger_entry_id,'ledger_entry_number',cs.ledger_entry_number,'reversed',cr.id IS NOT NULL,'reversal_date',cr.reversal_date::text,'reversal_reason',cr.reason,'reversal_entry_id',cr.ledger_entry_id,'reversal_entry_number',cr.ledger_entry_number) ORDER BY cs.contra_date, cs.id) FROM finance_receivables_contra_settlements cs LEFT JOIN finance_receivables_contra_reversals cr ON cr.contra_settlement_id=cs.id AND cr.tenant_id=$1 AND cr.company_id=$2 WHERE cs.tenant_id=$1 AND cs.company_id=$2 AND cs.document_id=d.id),'[]'::jsonb),
 'outstanding',CASE WHEN EXISTS(SELECT 1 FROM finance_receivables_opening_items i JOIN finance_receivables_opening_decisions x ON x.replaces_batch_id=i.batch_id AND x.tenant_id=$1 AND x.company_id=$2 WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id) THEN 0 WHEN d.kind IN ('invoice','opening_credit') AND d.status='issued' THEN finance_receivables_outstanding(d.id) ELSE NULL END,
 'functional_outstanding',CASE WHEN EXISTS(SELECT 1 FROM finance_receivables_opening_items i JOIN finance_receivables_opening_decisions x ON x.replaces_batch_id=i.batch_id AND x.tenant_id=$1 AND x.company_id=$2 WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id) THEN 0 WHEN d.kind IN ('invoice','opening_credit') AND d.status='issued' THEN finance_receivables_functional_outstanding(d.id) ELSE NULL END,
 'lines',COALESCE((SELECT jsonb_agg(to_jsonb(l) ORDER BY line_number) FROM finance_receivables_document_lines l WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.document_id=d.id),'[]'::jsonb),
 'tax_lines',COALESCE((SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM finance_receivables_document_tax_lines t WHERE t.tenant_id=$1 AND t.company_id=$2 AND t.document_id=d.id),'[]'::jsonb))
 FROM finance_receivables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2";

impl Receivables {
    pub async fn create_draft(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
        attrs: &Value,
    ) -> Result<Document> {
        self.save_draft(db, scope, company, None, attrs).await
    }
    pub async fn update_draft(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<Document> {
        self.save_draft(db, scope, company, Some(id), attrs).await
    }
    pub async fn discard_draft(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Document> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                MANAGE_DOCUMENTS,
                "finance.receivables.discard_draft",
            )
            .await?;
        let document = self.discard_draft_on(&mut tx, scope, company, id).await?;
        tx.commit().await?;
        Ok(document)
    }

    pub(super) async fn discard_draft_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Document> {
        self.join(tx.sql(), scope, company, MANAGE_DOCUMENTS)
            .await?;
        let tenant = scope.tenant();
        let old = draft(tx.sql(), tenant, company, id).await?;
        let linked_return = crate::returns::linked_return(tx.sql(), tenant, company, id).await?;
        let mut data = old.clone();
        data["status"] = json!("discarded");
        data["discarded_by_user_id"] = json!(scope.user());
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                store::save(
                    sql,
                    DOCUMENTS,
                    tenant,
                    company,
                    Some(old),
                    data,
                    &mut changes,
                )
                .await?;
                if let Some(old) = linked_return.filter(|row| row["document_id"].is_number()) {
                    let mut after = old.clone();
                    after["document_id"] = Value::Null;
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
                }
                Ok(((), changes))
            })
        })
        .await?;
        let document = read(tx.sql(), tenant, company, id).await?;
        Ok(document)
    }
    pub async fn get_document(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Document> {
        let client = db.get().await.map_err(Error::from)?;
        self.get_document_on(&**client, scope, company, id).await
    }
    /// Read on the caller's database unit, with the same authorization as `get_document`.
    pub async fn get_document_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Document> {
        self.authorize_on(client, scope, company, VIEW).await?;
        read(client, scope.tenant(), company, id).await
    }
    pub async fn list_documents(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        query: &DocumentQuery,
    ) -> Result<Vec<Document>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company, VIEW).await?;
        let (limit, after) = query.page.bounds()?;
        if query
            .kind
            .as_deref()
            .is_some_and(|s| !["invoice", "credit_note", "opening_credit"].contains(&s))
            || query
                .status
                .as_deref()
                .is_some_and(|s| !["draft", "issued", "discarded"].contains(&s))
            || query.customer_id.is_some_and(|id| id <= 0)
            || query
                .source
                .as_deref()
                .is_some_and(|source| !matches!(source, "ordinary" | "opening" | "sales_order"))
        {
            return Err(R::InvalidOption);
        }
        let sql = format!(
            "{READ} AND d.id>$3 AND ($4::text IS NULL OR d.kind=$4) AND ($5::text IS NULL OR d.status=$5) AND ($6::bigint IS NULL OR d.customer_id=$6) AND ($8::text IS NULL OR finance_receivables_document_source($1,$2,d.id)=$8) ORDER BY d.id LIMIT $7"
        );
        client
            .query(
                &sql,
                &[
                    &scope.tenant(),
                    &company,
                    &after,
                    &query.kind,
                    &query.status,
                    &query.customer_id,
                    &limit,
                    &query.source,
                ],
            )
            .await
            .map_err(Error::from)?
            .into_iter()
            .map(|r| store::decode(r.get(0)).map_err(R::from))
            .collect()
    }

    async fn save_draft(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: Option<i64>,
        attrs: &Value,
    ) -> Result<Document> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                MANAGE_DOCUMENTS,
                if id.is_some() {
                    "finance.receivables.update_draft"
                } else {
                    "finance.receivables.create_draft"
                },
            )
            .await?;
        let result = self
            .save_draft_on(&mut tx, scope, company, id, attrs)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(super) async fn prepare_draft(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        id: Option<i64>,
        attrs: &Value,
    ) -> Result<Prepared> {
        self.prepare_part(client, scope, company, id, attrs, DraftSource::Ordinary)
            .await
    }

    pub(super) async fn prepare_part(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        id: Option<i64>,
        attrs: &Value,
        source: DraftSource<'_>,
    ) -> Result<Prepared> {
        self.join(client, scope, company, MANAGE_DOCUMENTS).await?;
        let tenant = scope.tenant();
        // A draft is prepared under Receivables' own capability, so a person
        // without ledger view (the sales workflow) can prepare one. The ledger
        // answers the book's currency and the chart for validation only.
        let book = self
            .ledger
            .book_figures_on(client, scope, company, MANAGE_DOCUMENTS)
            .await?;
        let setup = store::find(client, SETUPS, tenant, company, None)
            .await?
            .ok_or(R::NotConfigured)?;
        let chart = self
            .ledger
            .list_accounts_for_on(client, scope, company, MANAGE_DOCUMENTS)
            .await?;
        let old = if let Some(id) = id {
            Some(draft(client, tenant, company, id).await?)
        } else {
            None
        };
        let mut fields = vec![
            "series_id",
            "customer_id",
            "cash_discount_term_id",
            "currency_code",
            "exchange_rate",
            "rate_type",
            "issue_date",
            "due_date",
            "description",
        ];
        if id.is_none() {
            fields.push("kind");
            fields.push("source_kind");
            fields.push("source_id");
        }
        let defaults = json!({"status":"draft","currency_code":book.currency_code,"currency_minor_units":i16::from(book.minor_units.get()),"functional_currency_code":book.currency_code,"exchange_rate":"1","rate_type":null,"subtotal":"0","tax_total":"0","total":"0","functional_subtotal":"0","functional_tax_total":"0","functional_total":"0","cash_discount_term_id":null});
        let mut data = v::merge(Some(old.as_ref().unwrap_or(&defaults)), attrs, &fields)?;
        v::choice(&mut data, "kind", Self::document_kinds())?;
        if data["kind"] == "credit_note" {
            data = v::merge(Some(&data), attrs, &["credited_document_id"])?;
            v::integer(&mut data, "credited_document_id", true)?;
        }
        if let Some(old) = old.as_ref() {
            let doc_id = old["id"].as_i64().ok_or(Error::Internal)?;
            if data["kind"] == "credit_note"
                && (!attrs["lines"].is_null()
                    || ["credited_document_id", "customer_id", "currency_code"]
                        .iter()
                        .any(|key| data[*key] != old[*key]))
                && crate::returns::linked_return(client, tenant, company, doc_id)
                    .await?
                    .is_some()
            {
                return Err(invalid(
                    "lines",
                    "Delete this draft and raise it again to change the return credit's invoice or lines.",
                ));
            }
        }
        if id.is_none() {
            if data["kind"] != "invoice"
                && (data["source_kind"].as_str().is_some() || !data["source_id"].is_null())
            {
                return Err(invalid("source_kind", "is invalid"));
            }
            match data["source_kind"].as_str() {
                None => {
                    if data["source_id"].as_i64().is_some() {
                        return Err(invalid("source_kind", "can't be blank"));
                    }
                    data["source_kind"] = Value::Null;
                    data["source_id"] = Value::Null;
                }
                Some("commerce/quotation" | "commerce/sales_order") => {
                    v::integer(&mut data, "source_id", true)?;
                    crate::billing::prepare_source(client, tenant, company, &data).await?;
                }
                Some(_) => return Err(invalid("source_kind", "is invalid")),
            }
        }
        if data["series_id"].as_i64().is_none() && id.is_none() {
            let kind = data["kind"].as_str().unwrap_or("");
            let series = client
                .query_opt(
                    "SELECT id FROM finance_receivables_series WHERE tenant_id=$1 AND company_id=$2 AND kind=$3 AND active ORDER BY id LIMIT 1",
                    &[&tenant, &company, &kind],
                )
                .await?;
            let Some(series) = series else {
                return Err(invalid("series_id", "is not a series of this company"));
            };
            data["series_id"] = json!(series.get::<_, i64>(0));
        }
        let record_kind = attrs.get("customer_record_kind").and_then(Value::as_str);
        let record_id = attrs.get("customer_record_id").and_then(Value::as_i64);
        if data["customer_id"].as_i64().is_none() && id.is_none() {
            if let (Some(kind), Some(record_id)) = (record_kind, record_id) {
                if !matches!(kind, "company" | "person") {
                    return Err(invalid("customer_record_kind", "is invalid"));
                }
                if let Some(found) = client
                    .query_opt(
                        "SELECT id FROM finance_receivables_customers WHERE tenant_id=$1 AND company_id=$2 AND record_kind=$3 AND record_id=$4",
                        &[&tenant, &company, &kind, &record_id.to_string()],
                    )
                    .await?
                {
                    data["customer_id"] = json!(found.get::<_, i64>(0));
                }
            }
        }
        let pending_customer = data["customer_id"].as_i64().is_none() && id.is_none();
        if !pending_customer {
            v::integer(&mut data, "customer_id", true)?;
        }
        v::integer(&mut data, "series_id", true)?;
        v::text(&mut data, "description", false, 500)?;
        v::date(&mut data, "issue_date")?;
        v::date(&mut data, "due_date")?;
        if let (Some(issue), Some(due)) = (data["issue_date"].as_str(), data["due_date"].as_str()) {
            if due < issue {
                return Err(invalid("due_date", "cannot be before the issue date"));
            }
        }
        let series = store::find(client, SERIES, tenant, company, data["series_id"].as_i64())
            .await?
            .ok_or_else(|| invalid("series_id", "is not a series of this company"))?;
        if series["kind"] != data["kind"] {
            return Err(invalid(
                "series_id",
                format!(
                    "does not number {} documents",
                    data["kind"].as_str().expect("kind")
                ),
            ));
        }
        if series["active"] != true {
            return Err(invalid("series_id", "is an inactive series"));
        }
        let customer = if pending_customer {
            let kind = record_kind.ok_or_else(|| invalid("customer_id", "can't be blank"))?;
            let record_id = record_id.ok_or_else(|| invalid("customer_id", "can't be blank"))?;
            if !matches!(kind, "company" | "person") {
                return Err(invalid("customer_record_kind", "is invalid"));
            }
            // A draft that would create its customer runs the same checks as
            // the customer write: a preview must not say yes where the commit
            // would refuse, and it must not read a party it is not allowed to.
            self.join(client, scope, company, MANAGE_CUSTOMERS).await?;
            let target = self
                .prepare_target(
                    client,
                    scope,
                    company,
                    &json!({"record_kind": kind, "record_id": record_id}),
                )
                .await?;
            let party = target
                .party
                .ok_or_else(|| invalid("customer_id", "can't be blank"))?;
            if !party.active() {
                return Err(invalid(
                    "customer_id",
                    format!(
                        "This {} is {}, so it cannot be invoiced",
                        if kind == "person" {
                            "person"
                        } else {
                            "company"
                        },
                        party.status.as_str()
                    ),
                ));
            }
            json!({"active": true, "cash_discount_term_id": null})
        } else {
            store::find(
                client,
                CUSTOMERS,
                tenant,
                company,
                data["customer_id"].as_i64(),
            )
            .await?
            .ok_or_else(|| invalid("customer_id", "is not a customer of this company"))?
        };
        let mut credited_doc: Option<Value> = None;
        if data["kind"] == "invoice" {
            // A new invoice needs an active customer and Core party; a credit
            // note may name any customer.
            if !pending_customer {
                Self::invoiceable(&self.customer(client, scope, customer.clone()).await?)?;
            }
            let clear_term = attrs
                .get("clear_cash_discount_term")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if clear_term {
                if attrs
                    .get("cash_discount_term_id")
                    .is_some_and(|v| !v.is_null())
                {
                    return Err(invalid(
                        "cash_discount_term_id",
                        "cannot be set when clear_cash_discount_term is true",
                    ));
                }
                data["cash_discount_term_id"] = Value::Null;
            } else if id.is_none() && attrs.get("cash_discount_term_id").is_none() {
                if let Some(default_term) = customer["cash_discount_term_id"].as_i64() {
                    if crate::cash_discounts::validate_active_term(
                        client,
                        tenant,
                        company,
                        default_term,
                        "cash_discount_term_id",
                    )
                    .await
                    .is_ok()
                    {
                        data["cash_discount_term_id"] = json!(default_term);
                    }
                }
            }
            if let Some(term_id) = v::integer(&mut data, "cash_discount_term_id", false)? {
                crate::cash_discounts::validate_active_term(
                    client,
                    tenant,
                    company,
                    term_id,
                    "cash_discount_term_id",
                )
                .await?;
            }
        }
        if data["kind"] == "credit_note" {
            if attrs
                .get("cash_discount_term_id")
                .is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()))
            {
                return Err(invalid(
                    "cash_discount_term_id",
                    "only invoices can have a cash discount term",
                ));
            }
            data["cash_discount_term_id"] = Value::Null;
            let credited = store::find(
                client,
                DOCUMENTS,
                tenant,
                company,
                data["credited_document_id"].as_i64(),
            )
            .await?;
            let Some(credited) = credited.filter(|d| {
                d["kind"] == "invoice"
                    && d["status"] == "issued"
                    && d["customer_id"] == data["customer_id"]
            }) else {
                return Err(invalid(
                    "credited_document_id",
                    "is not an issued invoice of this customer",
                ));
            };
            credited_doc = Some(credited);
        }
        let default_currency = credited_doc
            .as_ref()
            .and_then(|d| d["currency_code"].as_str())
            .or_else(|| old.as_ref().and_then(|o| o["currency_code"].as_str()))
            .unwrap_or(&book.currency_code);
        let raw_currency = attrs.get("currency_code").or_else(|| {
            if credited_doc.is_some() && id.is_none() {
                None
            } else {
                old.as_ref().map(|o| &o["currency_code"])
            }
        });
        let saved_currency = credited_doc.as_ref().or(old.as_ref()).and_then(|record| {
            Some((
                record["currency_code"].as_str()?,
                record["currency_minor_units"].as_i64()?,
            ))
        });
        let resolved_currency = self
            .resolve_currency_with_saved(
                client,
                scope,
                raw_currency,
                default_currency,
                &book.currency_code,
                book.minor_units,
                "currency_code",
                saved_currency,
            )
            .await?;
        if let Some(ref credited) = credited_doc {
            let inv_currency = credited["currency_code"].as_str().unwrap_or("");
            if resolved_currency.code != inv_currency {
                return Err(invalid(
                    "currency_code",
                    format!("must match the credited invoice's currency ({inv_currency})"),
                ));
            }
        }
        let txn_units = resolved_currency.minor_units;
        let currency_unchanged = old
            .as_ref()
            .and_then(|o| o["currency_code"].as_str())
            .is_some_and(|c| c == resolved_currency.code);
        let parsed_rate =
            crate::fx::parse_exchange_rate(attrs.get("exchange_rate"), "exchange_rate")?;
        let parsed_rate_type = crate::fx::parse_rate_type(attrs.get("rate_type"), "rate_type")?;
        let (explicit_rate, explicit_rate_type) =
            if parsed_rate.is_some() || parsed_rate_type.is_some() {
                (parsed_rate, parsed_rate_type)
            } else if currency_unchanged {
                let old_ref = old.as_ref().expect("existing draft");
                if old_ref["rate_type"].is_null() && !old_ref["exchange_rate"].is_null() {
                    (
                        Some(store::decode::<Decimal>(old_ref["exchange_rate"].clone())?),
                        None,
                    )
                } else {
                    (None, old_ref["rate_type"].as_str().map(str::to_owned))
                }
            } else {
                (None, None)
            };
        let issue_date_parsed = data["issue_date"]
            .as_str()
            .and_then(|d| d.parse::<jiff::civil::Date>().ok());
        let resolved_rate = self
            .resolve_draft_rate(
                client,
                scope,
                company,
                &resolved_currency.code,
                &book.currency_code,
                explicit_rate,
                explicit_rate_type,
                issue_date_parsed,
            )
            .await?;
        let before = if let Some(id) = id {
            Some(read(client, tenant, company, id).await?)
        } else {
            None
        };
        let credited = credited_doc.as_ref().and_then(|d| d["id"].as_i64());
        let order = match source {
            DraftSource::Delivery(order) => Some(order),
            _ => before
                .as_ref()
                .and_then(|d| d.sales_delivery.as_ref())
                .map(|d| d.order_id),
        };
        let positions = if let DraftSource::Return(quantities) = source {
            Some(
                quantities
                    .iter()
                    .map(|line| {
                        line["invoice_line_number"]
                            .as_u64()
                            .and_then(|n| usize::try_from(n).ok())
                            .ok_or(Error::Internal)
                    })
                    .collect::<std::result::Result<Vec<_>, _>>()?,
            )
        } else {
            None
        };
        let whole = match (source, credited, order) {
            (DraftSource::CounterCredit(_), _, _) => None,
            (_, Some(invoice), _) => Some(
                parts::invoice_whole(client, tenant, company, invoice, id, positions.is_some())
                    .await?,
            ),
            (_, None, Some(order)) => {
                Some(parts::of_order(client, tenant, company, order, id, txn_units.places()).await?)
            }
            (_, None, None) => None,
        };
        let mut tax_updates = Vec::new();
        let mut computed_func_tax = Money::ZERO;
        // None preserves the stored lines AND their frozen tax/account snapshots.
        let replacement = if let DraftSource::CounterCredit(invoice) = source {
            if id.is_some() || credited != Some(invoice.id) {
                return Err(invalid(
                    "credited_document_id",
                    "Check the invoice for this counter credit.",
                ));
            }
            let lines = invoice
                .lines
                .iter()
                .map(|line| {
                    let mut snapshot = json!(line);
                    snapshot["dimensions"] = json!(line.dimensions);
                    snapshot
                })
                .collect();
            let mut taxes: Vec<_> = invoice.tax_lines.iter().map(|tax| json!(tax)).collect();
            computed_func_tax = apply_functional_taxes(
                &mut taxes,
                &resolved_currency.code,
                &book.currency_code,
                resolved_rate.exchange_rate,
                txn_units,
                book.minor_units,
            )?;
            data["subtotal"] = json!(invoice.subtotal);
            data["tax_total"] = json!(invoice.tax_total);
            data["total"] = json!(invoice.total);
            Some((lines, taxes))
        } else if !attrs["lines"].is_null() || id.is_none() {
            let tax_codes = store::list(client, TAX, tenant, company).await?;
            let lines_in = map_tax(&attrs["lines"], &tax_codes)?;
            let (lines, mut taxes, subtotal, tax_total, total) = calculate(
                &lines_in,
                &setup,
                &chart,
                &tax_codes,
                txn_units,
                whole.as_ref(),
                positions.as_deref(),
            )?;
            computed_func_tax = apply_functional_taxes(
                &mut taxes,
                &resolved_currency.code,
                &book.currency_code,
                resolved_rate.exchange_rate,
                txn_units,
                book.minor_units,
            )?;
            data["subtotal"] = json!(subtotal);
            data["tax_total"] = json!(tax_total);
            data["total"] = json!(total);
            Some((lines, taxes))
        } else if !currency_unchanged {
            let prev = before.as_ref().expect("existing document");
            let rebuilt_inputs = calculation::rebuilt_inputs(&prev.lines);
            let tax_codes = store::list(client, TAX, tenant, company).await?;
            let (lines, mut taxes, subtotal, tax_total, total) = calculate(
                &Value::Array(rebuilt_inputs),
                &setup,
                &chart,
                &tax_codes,
                txn_units,
                whole.as_ref(),
                positions.as_deref(),
            )?;
            computed_func_tax = apply_functional_taxes(
                &mut taxes,
                &resolved_currency.code,
                &book.currency_code,
                resolved_rate.exchange_rate,
                txn_units,
                book.minor_units,
            )?;
            data["subtotal"] = json!(subtotal);
            data["tax_total"] = json!(tax_total);
            data["total"] = json!(total);
            Some((lines, taxes))
        } else {
            let old_ref = old.as_ref().expect("existing draft");
            data["subtotal"] = old_ref["subtotal"].clone();
            data["tax_total"] = old_ref["tax_total"].clone();
            data["total"] = old_ref["total"].clone();
            if let Some(doc_id) = id {
                let existing_rows = client
                    .query(
                        "SELECT to_jsonb(t) FROM finance_receivables_document_tax_lines t WHERE tenant_id=$1 AND company_id=$2 AND document_id=$3 ORDER BY id",
                        &[&tenant, &company, &doc_id],
                    )
                    .await?;
                let before_taxes: Vec<Value> =
                    existing_rows.into_iter().map(|r| r.get(0)).collect();
                let mut after_taxes = before_taxes.clone();
                computed_func_tax = apply_functional_taxes(
                    &mut after_taxes,
                    &resolved_currency.code,
                    &book.currency_code,
                    resolved_rate.exchange_rate,
                    txn_units,
                    book.minor_units,
                )?;
                for (b, a) in before_taxes.into_iter().zip(after_taxes) {
                    if a != b {
                        tax_updates.push((b, a));
                    }
                }
            }
            None
        };
        let subtotal = stored_money(&data["subtotal"], txn_units)?;
        let tax_total = stored_money(&data["tax_total"], txn_units)?;
        let total = stored_money(&data["total"], txn_units)?;
        let (func_sub, func_tax, func_tot) = if resolved_currency.code == book.currency_code {
            (subtotal, tax_total, total)
        } else if let Some(rate) = resolved_rate.exchange_rate {
            if total.is_zero() {
                (Money::ZERO, Money::ZERO, Money::ZERO)
            } else {
                crate::fx::convert_document_totals(
                    subtotal,
                    total,
                    computed_func_tax,
                    rate,
                    book.minor_units,
                )?
            }
        } else {
            (Money::ZERO, Money::ZERO, Money::ZERO)
        };
        data["currency_code"] = json!(resolved_currency.code);
        data["currency_minor_units"] = json!(i16::from(txn_units.get()));
        data["functional_currency_code"] = json!(book.currency_code);
        data["exchange_rate"] = json!(resolved_rate.exchange_rate);
        data["rate_type"] = json!(resolved_rate.rate_type);
        data["functional_subtotal"] = json!(func_sub);
        data["functional_tax_total"] = json!(func_tax);
        data["functional_total"] = json!(func_tot);
        let accounts: Vec<_> = chart
            .into_iter()
            .filter(|a| {
                replacement.as_ref().is_some_and(|(lines, taxes)| {
                    lines
                        .iter()
                        .chain(taxes)
                        .any(|line| line["account_id"].as_i64() == Some(a.id))
                })
            })
            .collect();
        Ok(Prepared {
            before: old,
            after: data,
            replacement,
            tax_updates,
            // Normalized replacement lines already bind any defaults used.
            // Header-only edits never depend on the setup's account choices.
            facts: json!({"book":book,"accounts":accounts,"series":series,"customer":customer,"document":before}),
        })
    }

    pub(super) async fn save_draft_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: Option<i64>,
        attrs: &Value,
    ) -> Result<Document> {
        self.save_part_on(tx, scope, company, id, attrs, DraftSource::Ordinary)
            .await
    }

    pub(super) async fn save_part_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: Option<i64>,
        attrs: &Value,
        source: DraftSource<'_>,
    ) -> Result<Document> {
        let mut attrs = attrs.clone();
        if id.is_none() && attrs.get("customer_id").and_then(Value::as_i64).is_none() {
            if let (Some(kind), Some(record_id)) = (
                attrs.get("customer_record_kind").and_then(Value::as_str),
                attrs.get("customer_record_id").and_then(Value::as_i64),
            ) {
                if !matches!(kind, "company" | "person") {
                    return Err(invalid("customer_record_kind", "is invalid"));
                }
                let existing = tx
                    .sql()
                    .query_opt(
                        "SELECT id FROM finance_receivables_customers WHERE tenant_id=$1 AND company_id=$2 AND record_kind=$3 AND record_id=$4",
                        &[&scope.tenant(), &company, &kind, &record_id.to_string()],
                    )
                    .await
                    .map_err(Error::from)?;
                let customer_id = if let Some(row) = existing {
                    row.get(0)
                } else {
                    self.save_customer_on(
                        tx,
                        scope,
                        company,
                        None,
                        &json!({"record_kind": kind, "record_id": record_id}),
                    )
                    .await?
                    .id
                };
                attrs["customer_id"] = json!(customer_id);
            }
        }
        let Prepared {
            before: old,
            after: data,
            replacement,
            tax_updates,
            ..
        } = self
            .prepare_part(tx.sql(), scope, company, id, &attrs, source)
            .await?;
        let currency_code = data["currency_code"].as_str().unwrap_or("").to_owned();
        let book_currency = data["functional_currency_code"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let currency_changed = old
            .as_ref()
            .and_then(|record| record["currency_code"].as_str())
            != Some(currency_code.as_str());
        let inherited_credit = data["kind"] == "credit_note";
        if currency_changed && !inherited_credit {
            self.mark_currency_used(tx, scope, &currency_code, &book_currency)
                .await?;
        }
        let tenant = scope.tenant();
        let id = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let mut changes = Vec::new();
                    let new = store::save(sql, DOCUMENTS, tenant, company, old, data, &mut changes)
                        .await?;
                    let id = new["id"].as_i64().ok_or(Error::Internal)?;
                    if let Some((lines, taxes)) = replacement {
                        store::delete_children(sql, LINES, tenant, company, id, &mut changes)
                            .await?;
                        store::delete_children(sql, TAX_LINES, tenant, company, id, &mut changes)
                            .await?;
                        for (table, rows) in [(LINES, lines), (TAX_LINES, taxes)] {
                            for mut row in rows {
                                row["document_id"] = json!(id);
                                store::save(sql, table, tenant, company, None, row, &mut changes)
                                    .await?;
                            }
                        }
                    } else {
                        for (old_tax, new_tax) in tax_updates {
                            store::save(
                                sql,
                                TAX_LINES,
                                tenant,
                                company,
                                Some(old_tax),
                                new_tax,
                                &mut changes,
                            )
                            .await?;
                        }
                    }
                    Ok((id, changes))
                })
            })
            .await?;
        let result = read(tx.sql(), tenant, company, id).await?;
        Ok(result)
    }
}

/// A Commerce line may name a tax code and rate instead of a Finance id.
/// A code and rate that match an active Finance tax code, in that code's own
/// case, are kept. A code or rate with no match refuses the draft.
fn stored_rate(value: &Value) -> Option<Decimal> {
    match value {
        Value::String(text) => text.parse().ok(),
        Value::Number(number) => number.to_string().parse().ok(),
        _ => None,
    }
}

fn map_tax(lines: &Value, codes: &[Value]) -> Result<Value> {
    let Some(rows) = lines.as_array() else {
        return Ok(lines.clone());
    };
    let mut mapped = Vec::with_capacity(rows.len());
    for line in rows {
        let mut line = line.clone();
        if line.get("tax_code_id").and_then(Value::as_i64).is_none() {
            let code = line
                .get("tax_code")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|code| !code.is_empty());
            let wanted = match line.get("tax_rate") {
                None | Some(Value::Null) => None,
                Some(Value::String(text)) if text.trim().is_empty() => None,
                Some(value) => {
                    Some(stored_rate(value).ok_or_else(|| invalid("tax_rate", "is invalid"))?)
                }
            };
            if code.is_some() || wanted.is_some() {
                let found = codes.iter().find(|candidate| {
                    candidate["active"] == true
                        && code.is_some_and(|code| candidate["code"].as_str() == Some(code))
                        && wanted.is_none_or(|rate| stored_rate(&candidate["rate"]) == Some(rate))
                });
                let Some(id) = found.and_then(|candidate| candidate["id"].as_i64()) else {
                    return Err(invalid("tax_code", "is invalid"));
                };
                line["tax_code_id"] = json!(id);
            }
        }
        if let Some(object) = line.as_object_mut() {
            object.remove("tax_code");
            object.remove("tax_rate");
        }
        mapped.push(line);
    }
    Ok(Value::Array(mapped))
}

pub(super) async fn draft(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<Value> {
    let document = store::find(client, DOCUMENTS, tenant, company, Some(id))
        .await?
        .ok_or(R::DocumentNotFound)?;
    if document["status"] != "draft" {
        return Err(R::NotADraft);
    }
    Ok(document)
}
pub(crate) async fn read(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<Document> {
    let row = client
        .query_opt(&format!("{READ} AND d.id=$3"), &[&tenant, &company, &id])
        .await?
        .ok_or(R::DocumentNotFound)?;
    Ok(store::decode(row.get(0))?)
}
