//! Use the ordinary document and ledger posting paths. The receipt IDs and
//! completion marker commit with the postings, never before or after them.
use super::positive;
use crate::{documents, invalid, orders, store, Document, Receivables, Result};
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::{MinorUnits, Money};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

fn money(raw: &Value, units: MinorUnits) -> Result<Money> {
    Money::parse(raw.as_str().ok_or(Error::Invalid)?, units)
        .map_err(|_| invalid("amount", "Check the counter payment amount."))
}

fn verify(doc: &Document, sale: &Value) -> Result<MinorUnits> {
    let units = MinorUnits::new(i64::from(doc.currency_minor_units)).ok_or(Error::Internal)?;
    if !matches!(doc.status.as_str(), "draft" | "issued")
        || sale["currency_code"] != doc.currency_code
        || money(&sale["total"], units)? != doc.total
        || money(&sale["subtotal"], units)? != doc.subtotal
        || money(&sale["tax_total"], units)? != doc.tax_total
    {
        return Err(invalid(
            "document",
            "Compare the invoice and return totals with the counter receipt.",
        ));
    }
    Ok(units)
}

async fn live_link(
    tx: &mut MutationTransaction<'_>,
    table: store::Table,
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<Option<i64>> {
    let old = store::find(tx.sql(), table, tenant, company, Some(id))
        .await?
        .ok_or(Error::NotFound)?;
    let Some(document) = old["document_id"].as_i64() else {
        return Ok(None);
    };
    if documents::read(tx.sql(), tenant, company, document)
        .await?
        .status
        != "discarded"
    {
        return Ok(Some(document));
    }
    let mut new = old.clone();
    new["document_id"] = Value::Null;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let mut changes = vec![];
            store::save(sql, table, tenant, company, Some(old), new, &mut changes).await?;
            Ok(((), changes))
        })
    })
    .await?;
    Ok(None)
}

impl Receivables {
    pub(super) async fn settle_counter(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        row: &mut Value,
    ) -> Result<()> {
        let tenant = scope.tenant();
        let order = positive(row, "order_id")?;
        let delivery = positive(row, "delivery_id")?;
        let sale = &row["posted"];
        if sale.is_null() {
            return Err(Error::NotFound.into());
        }
        let source=tx.sql().query_opt(
            "SELECT d.id, o.facts,
                    (SELECT jsonb_agg(p.payload->'lines'->0 ORDER BY p.part_index)
                     FROM finance_receivables_sales_order_parts p
                     WHERE p.tenant_id=$1 AND p.company_id=$2 AND p.sales_order_id=o.id)
             FROM finance_receivables_sales_deliveries d
             JOIN finance_receivables_sales_orders o USING(tenant_id,company_id,order_id)
             WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.order_id=$3 AND d.delivery_id=$4
             AND o.status='confirmed' AND d.part_count=o.part_count
             AND (SELECT count(*) FROM finance_receivables_sales_delivery_parts p
                  WHERE p.tenant_id=$1 AND p.company_id=$2 AND p.sales_delivery_id=d.id)=d.part_count
             AND (SELECT count(*) FROM finance_receivables_sales_order_parts p
                  WHERE p.tenant_id=$1 AND p.company_id=$2 AND p.sales_order_id=o.id)=o.part_count",
             &[&tenant,&company,&order,&delivery]).await.map_err(Error::from)?.ok_or(Error::NotFound)?;
        let facts: Value = source.get(1);
        for key in [
            "customer_kind",
            "customer_id",
            "currency_code",
            "total",
            "subtotal",
            "tax_total",
        ] {
            if facts[key] != sale[key]
                || (!row["undone"].is_null() && row["undone"][key] != sale[key])
            {
                return Err(invalid(
                    "order",
                    "Compare the counter receipt with the confirmed sale.",
                ));
            }
        }
        let direct = orders::direct_invoice_id_on(tx.sql(), tenant, company, order).await?;
        let linked = live_link(
            tx,
            crate::deliveries::DELIVERIES,
            tenant,
            company,
            source.get(0),
        )
        .await?;
        if direct.is_some() && linked.is_some() {
            return Err(invalid(
                "invoice",
                "Check both invoices for this order before allocating payments.",
            ));
        }
        let source_line_facts: Value = source.get(2);
        let mut invoice = match linked.or(direct) {
            Some(id) => documents::read(tx.sql(), tenant, company, id).await?,
            None => {
                self.invoice_delivery_on(tx, scope, company, Some(source.get(0)), None, &json!({}))
                    .await?
            }
        };
        let units = verify(&invoice, sale)?;
        let mut source = facts;
        source["lines"] = source_line_facts;
        crate::commerce_invoice::verify_invoice(
            tx.sql(),
            tenant,
            company,
            &source,
            &invoice,
            crate::commerce_invoice::LineOrder::Unordered,
        )
        .await?;
        if invoice.status == "draft" {
            invoice = self
                .issue_document_on(tx, scope, company, invoice.id, &json!({}))
                .await?;
        }
        if row["invoice_id"].is_null() {
            let ids = self
                .counter_payments(tx, scope, company, &invoice, row, units)
                .await?;
            row["payment_ids"] = json!(ids);
            row["invoice_id"] = json!(invoice.id);
        } else if row["invoice_id"] != invoice.id {
            return Err(Error::Conflict.into());
        }
        if !row["undone"].is_null() {
            let credit = self
                .counter_credit(tx, scope, company, &invoice, row)
                .await?;
            row["credit_id"] = json!(credit.id);
        }
        Ok(())
    }

    async fn counter_payments(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        invoice: &Document,
        row: &Value,
        units: MinorUnits,
    ) -> Result<Vec<i64>> {
        let sale = &row["posted"];
        let tenders = sale["tenders"].as_array().ok_or(Error::Invalid)?;
        if tenders.is_empty() {
            return Ok(vec![]);
        }
        let tenant = scope.tenant();
        if tenders.len() > 10 || money(&sale["paid_total"], units)? != invoice.total {
            return Err(invalid(
                "amount",
                "Check the total paid on the counter receipt.",
            ));
        }
        // An old sale may have been settled manually before event replay.
        // Never turn an unrelated receipt into a reversible counter payment.
        if invoice.outstanding!=Some(invoice.total) || tx.sql().query_opt(
            "SELECT 1 FROM finance_receivables_documents d
             WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.credited_document_id=$3 AND d.status<>'discarded'
             AND NOT EXISTS (SELECT 1 FROM finance_receivables_sales_returns r
                 WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.document_id=d.id AND r.return_id=$4)
             LIMIT 1",&[&tenant,&company,&invoice.id,&row["undone"]["return_id"].as_i64()]).await.map_err(Error::from)?.is_some(){
            return Err(invalid("invoice","Review existing receipts and credits against this sale."))
        }
        let setup = store::find(tx.sql(), store::SETUPS, tenant, company, None)
            .await?
            .ok_or(Error::NotFound)?;
        let series=tx.sql().query_opt(
            "SELECT id FROM finance_receivables_series WHERE tenant_id=$1 AND company_id=$2 AND kind='payment' AND active ORDER BY id LIMIT 1",
            &[&tenant,&company]).await.map_err(Error::from)?.ok_or_else(||invalid("series","Add a receipt series in Receivables settings."))?.get::<_,i64>(0);
        let mut ids = vec![];
        let mut remaining = invoice.total;
        let mut change = money(&sale["change_due"], units)?;
        for (index, tender) in tenders.iter().enumerate() {
            let method = tender["method"].as_str().ok_or(Error::Invalid)?;
            let field = match method {
                "cash" => "counter_cash_account_id",
                "card" => "counter_card_account_id",
                "qr" => "counter_qr_account_id",
                _ => return Err(Error::Invalid.into()),
            };
            let amount = money(&tender["amount"], units)?;
            let back = money(&tender["change_amount"], units)?;
            let given = money(&tender["tendered_amount"], units)?;
            if tender["line_number"] != index + 1
                || !amount.is_positive()
                || amount > remaining
                || back < Money::ZERO
                || back > change
                || (method != "cash" && !back.is_zero())
                || given - back != amount
            {
                return Err(invalid(
                    "tenders",
                    "Check the amounts and change on the counter receipt.",
                ));
            }
            remaining = remaining - amount;
            change = change - back;
            let account = setup[field].as_i64().ok_or_else(|| {
                invalid(
                    field,
                    match method {
                        "cash" => "Choose the counter cash account in Receivables settings.",
                        "card" => "Choose the counter card account in Receivables settings.",
                        _ => "Choose the counter QR account in Receivables settings.",
                    },
                )
            })?;
            let amount = amount.amount().to_string();
            let payment=self.record_payment_on(tx,scope,company,&json!({
                "series_id":series,"payment_date":row["sale_date"],"customer_id":invoice.customer_id,
                "amount":amount,"deposit_account_id":account,"currency_code":invoice.currency_code,
                "reference":tender["reference"],
                "description":format!("Counter sale {} · {method}",sale["order_number"].as_str().unwrap_or_default()),
                "allocations":[{"document_id":invoice.id,"amount":amount}]
            })).await?;
            ids.push(payment.id);
        }
        if !remaining.is_zero() || !change.is_zero() {
            return Err(invalid(
                "tenders",
                "Compare payment and change with the counter receipt.",
            ));
        }
        Ok(ids)
    }

    async fn counter_credit(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        invoice: &Document,
        row: &Value,
    ) -> Result<Document> {
        let tenant = scope.tenant();
        let undo = &row["undone"];
        let order = positive(row, "order_id")?;
        if undo["tenders"] != row["posted"]["tenders"] {
            return Err(Error::Conflict.into());
        }
        let returned=tx.sql().query_opt(
            "SELECT id FROM finance_receivables_sales_returns r WHERE tenant_id=$1 AND company_id=$2
             AND order_id=$3 AND return_id=$4 AND status='received'
             AND (SELECT count(*) FROM finance_receivables_sales_return_parts p
                WHERE p.tenant_id=$1 AND p.company_id=$2 AND p.sales_return_id=r.id)=r.part_count",
            &[&tenant,&company,&order,&positive(undo,"return_id")?]).await.map_err(Error::from)?.ok_or(Error::NotFound)?;
        let id: i64 = returned.get(0);
        if tx.sql().query_opt(
            "SELECT 1 FROM finance_receivables_documents d WHERE tenant_id=$1 AND company_id=$2
             AND credited_document_id=$3 AND status<>'discarded' AND NOT EXISTS (
                SELECT 1 FROM finance_receivables_sales_returns r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=$4 AND r.document_id=d.id)
             LIMIT 1",&[&tenant,&company,&invoice.id,&id]).await.map_err(Error::from)?.is_some(){
            return Err(invalid("credit","Review existing credit notes against the return."))
        }
        for payment in row["payment_ids"].as_array().ok_or(Error::Internal)? {
            let payment_id = payment.as_i64().ok_or(Error::Internal)?;
            match self
                .reverse_payment_on(
                    tx,
                    scope,
                    company,
                    payment_id,
                    &json!({
                        "reversal_date":row["undo_date"],"reason":"Counter sale undone"
                    }),
                )
                .await
            {
                Ok(_) | Err(crate::ReceivableError::AlreadyReversed) => {}
                Err(e) => return Err(e),
            }
        }
        live_link(tx, crate::returns::RETURNS, tenant, company, id).await?;
        let credit = self
            .credit_return_on(
                tx,
                scope,
                company,
                id,
                &json!({"credited_document_id":invoice.id}),
            )
            .await?;
        verify(&credit, undo)?;
        verify_credit(&credit, invoice)?;
        if credit.status == "issued" {
            return Ok(credit);
        }
        self.issue_document_on(
            tx,
            scope,
            company,
            credit.id,
            &json!({"exchange_rate": invoice.exchange_rate.map(|rate| rate.to_string())}),
        )
        .await
    }
}

pub(crate) fn verify_credit(credit: &Document, invoice: &Document) -> Result<()> {
    if !same_credit_lines(credit, invoice)
        || credit.tax_lines.len() != invoice.tax_lines.len()
        || credit
            .tax_lines
            .iter()
            .zip(&invoice.tax_lines)
            .any(|(c, i)| {
                c.tax_code_id != i.tax_code_id
                    || c.tax_code != i.tax_code
                    || c.tax_rate != i.tax_rate
                    || c.tariff_code != i.tariff_code
                    || c.account_id != i.account_id
                    || c.taxable_amount != i.taxable_amount
                    || c.tax_amount != i.tax_amount
            })
        || credit.exchange_rate != invoice.exchange_rate
        || credit.credited_document_id != Some(invoice.id)
        || credit.customer_id != invoice.customer_id
        || credit.kind != "credit_note"
    {
        return Err(invalid(
            "credit",
            "Check which invoice the sales return credits.",
        ));
    }
    Ok(())
}

fn same_credit_lines(credit: &Document, invoice: &Document) -> bool {
    if credit.lines.len() != invoice.lines.len() {
        return false;
    }
    let mut remaining: Vec<_> = invoice.lines.iter().collect();
    for line in credit.lines.iter().rev() {
        let mut candidate = line.clone();
        let Some(index) = remaining.iter().rposition(|original| {
            if !crate::records::same_dimensions(&line.dimensions, &original.dimensions) {
                return false;
            }
            candidate.dimensions.clone_from(&original.dimensions);
            candidate.line_number = original.line_number;
            &candidate == *original
        }) else {
            return false;
        };
        remaining.swap_remove(index);
    }
    true
}
