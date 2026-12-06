//! Credit-settlement context lookup and historical pinned document drill-down.
use super::{cash_controls, id, report_pins};
use crate::{invalid, Document, Error, Payment, ReceivableError, Receivables, Result, Scope, VIEW};
use bilibi_agent_api::OperationClient;
use bilibi_finance_ledger::{MinorUnits, Money};
use jiff::civil::Date;
use serde_json::{json, Value};

impl Receivables {
    pub(crate) async fn credit_context(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        bilibi_company::authorize_work_target(c, s, company, VIEW)
            .await
            .map_err(crate::refusal)?;
        let credit = id(input, "credit_document_id")?;
        let source: Value = c
            .query_opt(
                "SELECT to_jsonb(d) FROM finance_receivables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$3 AND d.kind='opening_credit'",
                &[&s.tenant(), &company, &credit],
            )
            .await?
            .ok_or_else(|| invalid("credit_document_id", "must identify a customer credit"))?
            .get(0);
        let search = input["search"].as_str().unwrap_or("");
        let after = input["after_id"].as_i64().unwrap_or(0);
        let rows = c
            .query(
                "SELECT (to_jsonb(d)-'print_facts')||jsonb_build_object('available',finance_receivables_residual($1,$2,d.id,'infinity'::date,9223372036854775807,9223372036854775807)) FROM finance_receivables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.customer_id::text=$3 AND d.currency_code=$4 AND d.kind='invoice' AND d.status='issued' AND d.id>$5 AND (strpos(lower(COALESCE(d.document_reference,'')),lower($6))>0) AND NOT EXISTS(SELECT 1 FROM finance_receivables_opening_items i JOIN finance_receivables_opening_decisions x ON x.replaces_batch_id=i.batch_id AND x.tenant_id=$1 AND x.company_id=$2 WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id) AND finance_receivables_residual($1,$2,d.id,'infinity'::date,9223372036854775807,9223372036854775807)>0 ORDER BY d.id LIMIT 101",
                &[
                    &s.tenant(),
                    &company,
                    &source["customer_id"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| source["customer_id"].to_string()),
                    &source["currency_code"].as_str().ok_or(Error::Internal)?,
                    &after,
                    &search,
                ],
            )
            .await?;
        let more = rows.len() > 100;
        let targets: Vec<Value> = rows.into_iter().take(100).map(|r| r.get(0)).collect();
        let next = more
            .then(|| targets.last().map(|r| r["id"].clone()))
            .flatten();
        let control = source["receivable_account_id"]
            .as_i64()
            .ok_or(Error::Internal)?;
        let cash_controls = cash_controls(c, s, company).await?;
        let accounts = self
            .ledger
            .list_accounts_on(c, s, company)
            .await?
            .into_iter()
            .filter(|a| {
                a.postable()
                    && a.account_type == bilibi_finance_ledger::AccountType::Asset
                    && a.id != control
                    && !cash_controls.contains(&a.id)
            })
            .collect::<Vec<_>>();
        let book = self.ledger.get_book_on(c, s, company).await?;
        Ok(
            json!({"source":source,"targets":targets,"next_after_id":next,"cash_accounts":accounts,"book":book}),
        )
    }

    // A record drill-down replays the report tuple; its current remaining
    // amount must never replace the historical figure a person followed.
    pub(crate) async fn document_at_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        s: &Scope,
        company: i64,
        document: i64,
        input: &Value,
    ) -> Result<Value> {
        let day: Date = input["as_of"]
            .as_str()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| invalid("as_of", "must be YYYY-MM-DD"))?;
        bilibi_company::authorize_work_target(client, s, company, VIEW)
            .await
            .map_err(crate::refusal)?;
        let book_units = self
            .ledger
            .get_book_on(client, s, company)
            .await?
            .minor_units;
        let (entry, batch, settlement) = report_pins(
            client,
            s,
            company,
            (
                input["through_entry_number"].as_i64(),
                input["through_opening_batch_id"].as_i64(),
                input["through_settlement_number"].as_i64(),
            ),
            day,
        )
        .await?;
        let day_text = day.to_string();
        let residual_row = client
            .query_opt(
                "SELECT CASE WHEN d.issue_date<=$3::text::date AND d.ledger_entry_number<=$4 AND NOT EXISTS(SELECT 1 FROM finance_receivables_opening_items i JOIN finance_receivables_opening_batches b ON b.tenant_id=$1 AND b.company_id=$2 AND b.id=i.batch_id WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id AND (b.conversion_date>$3::text::date OR b.id>$5 OR EXISTS(SELECT 1 FROM finance_receivables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.batch_id=b.id AND x.effective_date>$3::text::date) OR EXISTS(SELECT 1 FROM finance_receivables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.replaces_batch_id=b.id AND x.batch_id<=$5 AND x.effective_date<=$3::text::date))) THEN finance_receivables_residual($1,$2,d.id,$3::text::date,$4,$6) ELSE 0 END,
                        CASE WHEN d.issue_date<=$3::text::date AND d.ledger_entry_number<=$4 AND NOT EXISTS(SELECT 1 FROM finance_receivables_opening_items i JOIN finance_receivables_opening_batches b ON b.tenant_id=$1 AND b.company_id=$2 AND b.id=i.batch_id WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id AND (b.conversion_date>$3::text::date OR b.id>$5 OR EXISTS(SELECT 1 FROM finance_receivables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.batch_id=b.id AND x.effective_date>$3::text::date) OR EXISTS(SELECT 1 FROM finance_receivables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.replaces_batch_id=b.id AND x.batch_id<=$5 AND x.effective_date<=$3::text::date))) THEN finance_receivables_functional_residual($1,$2,d.id,$3::text::date,$4,$6) ELSE 0 END
                 FROM finance_receivables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$7 AND d.kind IN ('invoice','opening_credit') AND d.status='issued' AND d.issue_date<=$3::text::date AND d.ledger_entry_number<=$4 AND NOT EXISTS(SELECT 1 FROM finance_receivables_opening_items i JOIN finance_receivables_opening_batches b ON b.tenant_id=$1 AND b.company_id=$2 AND b.id=i.batch_id WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id AND (b.conversion_date>$3::text::date OR b.id>$5 OR EXISTS(SELECT 1 FROM finance_receivables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.batch_id=b.id AND x.effective_date>$3::text::date)))",
                &[&s.tenant(), &company, &day_text, &entry, &batch, &settlement, &document],
            )
            .await
            .map_err(Error::from)?
            .ok_or(ReceivableError::DocumentNotFound)?;
        let amount_dec: rust_decimal::Decimal = residual_row.get(0);
        let func_dec: rust_decimal::Decimal = residual_row.get(1);
        let doc = crate::documents::read(client, s.tenant(), company, document).await?;
        let txn_units =
            MinorUnits::new(i64::from(doc.currency_minor_units)).ok_or(Error::Internal)?;
        let mut record = json!(doc);
        let amount =
            Money::new(amount_dec, txn_units).map_err(|e| invalid("document_id", e.to_string()))?;
        let func_amount =
            Money::new(func_dec, book_units).map_err(|e| invalid("document_id", e.to_string()))?;
        let events: Vec<Value> = client
            .query(
                "SELECT to_jsonb(e)-'review' FROM finance_receivables_settlements e WHERE e.tenant_id=$1 AND e.company_id=$2 AND (e.credit_document_id=$3 OR e.target_document_id=$3) AND e.effective_date<=$4::text::date AND e.settlement_number<=$5 AND (e.entry_number IS NULL OR e.entry_number<=$6) ORDER BY e.settlement_number",
                &[&s.tenant(), &company, &document, &day_text, &settlement, &entry],
            )
            .await
            .map_err(Error::from)?
            .iter()
            .map(|r| r.get(0))
            .collect();
        let mut receipts: Vec<Payment> = client
            .query(
                &format!("{} AND p.payment_date<=$4::text::date AND p.ledger_entry_number<=$5 AND EXISTS(SELECT 1 FROM finance_receivables_allocations a WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.payment_id=p.id AND a.document_id=$3) ORDER BY p.id", crate::posting::PAYMENT_READ),
                &[&s.tenant(), &company, &document, &day_text, &entry],
            )
            .await
            .map_err(Error::from)?
            .into_iter()
            .map(|row| crate::store::decode(row.get(0)).map_err(ReceivableError::from))
            .collect::<Result<Vec<_>>>()?;
        for receipt in &mut receipts {
            if receipt.reversal.as_ref().is_some_and(|reversal| {
                reversal.reversal_date.as_str() > day_text.as_str()
                    || reversal.ledger_entry_number > entry
            }) {
                receipt.reversal = None;
            }
        }
        let credits: Vec<Document> = client
            .query(
                &format!("{} AND d.credited_document_id=$3 AND d.status='issued' AND d.issue_date<=$4::text::date AND d.ledger_entry_number<=$5 ORDER BY d.id", crate::documents::READ),
                &[&s.tenant(), &company, &document, &day_text, &entry],
            )
            .await
            .map_err(Error::from)?
            .into_iter()
            .map(|row| crate::store::decode(row.get(0)).map_err(ReceivableError::from))
            .collect::<Result<Vec<_>>>()?;
        if let Some(write_offs) = record["write_offs"].as_array_mut() {
            write_offs.retain_mut(|write_off| {
                if write_off["entry_date"]
                    .as_str()
                    .is_none_or(|date| date > day_text.as_str())
                {
                    return false;
                }
                if let Some(events) = write_off["events"].as_array_mut() {
                    events.retain(|event| {
                        event["effective_date"]
                            .as_str()
                            .is_some_and(|date| date <= day_text.as_str())
                            && event["ledger_entry_number"]
                                .as_i64()
                                .is_some_and(|number| number <= entry)
                    });
                    return !events.is_empty();
                }
                false
            });
        }
        if record["opening"].is_object() {
            let opening_batch = record["opening"]["batch_id"].as_i64();
            record["opening"]["replaced_by_batch_id"] = match opening_batch {
                Some(opening_batch) => client
                    .query_opt("SELECT batch_id FROM finance_receivables_opening_decisions WHERE tenant_id=$1 AND company_id=$2 AND replaces_batch_id=$3 AND batch_id<=$4 AND effective_date<=$5::text::date", &[&s.tenant(), &company, &opening_batch, &batch, &day_text])
                    .await
                    .map_err(Error::from)?
                    .map_or(Value::Null, |row| json!(row.get::<_, i64>(0))),
                None => Value::Null,
            };
        }
        let contra_settlements: Vec<Value> = client
            .query(
                "SELECT jsonb_build_object('id',cs.id,'contra_id',cs.contra_id,'contra_number',cs.contra_number,'contra_reference',cs.contra_reference,'contra_date',cs.contra_date::text,'document_id',cs.document_id,'customer_id',cs.customer_id,'currency_code',cs.currency_code,'currency_minor_units',cs.currency_minor_units,'functional_currency_code',cs.functional_currency_code,'amount',cs.amount::text,'functional_settled_amount',cs.functional_settled_amount::text,'ledger_entry_id',cs.ledger_entry_id,'ledger_entry_number',cs.ledger_entry_number,'reversed',cr.id IS NOT NULL,'reversal_date',cr.reversal_date::text,'reversal_reason',cr.reason,'reversal_entry_id',cr.ledger_entry_id,'reversal_entry_number',cr.ledger_entry_number) FROM finance_receivables_contra_settlements cs LEFT JOIN finance_receivables_contra_reversals cr ON cr.contra_settlement_id=cs.id AND cr.tenant_id=$1 AND cr.company_id=$2 AND cr.reversal_date<=$4::text::date AND cr.ledger_entry_number<=$5 WHERE cs.tenant_id=$1 AND cs.company_id=$2 AND cs.document_id=$3 AND cs.contra_date<=$4::text::date AND cs.ledger_entry_number<=$5 ORDER BY cs.contra_date, cs.id",
                &[&s.tenant(), &company, &document, &day_text, &entry],
            )
            .await
            .map_err(Error::from)?
            .into_iter()
            .map(|r| r.get(0))
            .collect();
        record["settlements"] = json!(events);
        record["contra_settlements"] = json!(contra_settlements);
        record["outstanding"] = json!(amount);
        record["functional_outstanding"] = json!(func_amount);
        record["receipts"] = json!(receipts);
        record["credits"] = json!(credits);
        record["balance_pins"] = json!({"as_of":day_text,"through_entry_number":entry,"through_opening_batch_id":batch,"through_settlement_number":settlement});
        Ok(record)
    }
}
