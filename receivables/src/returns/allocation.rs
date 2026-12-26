//! Allocate in invoice order, preferring invoices with an open balance.
//! A delivery's first line need not be the first line of its order.
use super::ReturnSnapshot;
use crate::{store, Result};
use bilibi_agent_api::OperationClient;
use bilibi_database::Error;
use rust_decimal::Decimal;
use serde_json::{json, Value};

pub(super) const CREDITS: store::Table = store::Table {
    name: "finance_receivables_return_credits",
    kind: "finance.receivables.return_credit",
    columns: &["sales_return_id", "document_id", "quantities"],
    timestamps: false,
};

pub(super) struct Candidate {
    pub invoice: Value,
    billed: Vec<tokio_postgres::Row>,
}

pub(super) async fn candidates(
    client: &dyn OperationClient,
    tenant: i64,
    customer: i64,
    ret: &ReturnSnapshot,
    explicit: Option<i64>,
) -> Result<Vec<Candidate>> {
    // Delivery drafts are editable. Cap each position by both the delivery
    // and the issued line. Whole-order invoices follow order line numbers.
    let rows = client.query(
        "WITH invoices AS (
           SELECT d.*, finance_receivables_outstanding(d.id) AS due
           FROM finance_receivables_documents d
           WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.customer_id=$3
             AND d.kind='invoice' AND d.status='issued' AND d.currency_code=$5
             AND ($6::bigint IS NULL OR d.id=$6)
             AND EXISTS (SELECT 1 FROM finance_receivables_sale_invoices i
                 WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id
                   AND i.order_id=$4 AND i.matches_order)
         ), taken AS (
           SELECT n.credited_document_id,
                  CASE WHEN q.invoice_line_number IS NULL THEN q.order_line_number END AS order_line_number,
                  q.invoice_line_number, sum(q.quantity) AS quantity
           FROM invoices i JOIN finance_receivables_documents n ON n.credited_document_id=i.id
             AND n.tenant_id=$1 AND n.company_id=$2 AND n.status<>'discarded'
           JOIN finance_receivables_return_credits c ON c.document_id=n.id
             AND c.tenant_id=$1 AND c.company_id=$2
           CROSS JOIN LATERAL jsonb_to_recordset(c.quantities) q(order_line_number integer,invoice_line_number integer,quantity numeric)
           GROUP BY 1,2,3
         ), billed AS (
           SELECT i.id, l.line_number, l.description, l.unit_price, l.price_includes_tax,
                  tax.tax_code, coalesce(l.tax_rate,0) AS rate, l.account_id, l.tariff_code,
                  CASE WHEN s.id IS NULL THEN l.line_number ELSE
                      (p.payload->'lines'->0->>'order_line_number')::integer END AS original,
                  least(l.quantity,(p.payload->'lines'->0->>'quantity')::numeric) AS quantity
           FROM invoices i JOIN finance_receivables_document_lines l ON l.document_id=i.id
             AND l.tenant_id=$1 AND l.company_id=$2
           LEFT JOIN finance_receivables_document_tax_lines tax ON tax.document_id=i.id
             AND tax.tenant_id=$1 AND tax.company_id=$2 AND tax.tax_code_id=l.tax_code_id
             AND tax.tariff_code=l.tariff_code
           LEFT JOIN finance_receivables_sales_deliveries s ON s.document_id=i.id
             AND s.tenant_id=$1 AND s.company_id=$2 AND s.order_id=$4
           LEFT JOIN finance_receivables_sales_delivery_parts p ON p.sales_delivery_id=s.id
             AND p.tenant_id=$1 AND p.company_id=$2 AND p.part_index=l.line_number
         )
         SELECT to_jsonb(i), b.original, greatest(b.quantity-coalesce(exact.quantity,0),0), coalesce(legacy.quantity,0),
                b.description,b.unit_price,b.price_includes_tax,b.tax_code,b.rate,b.account_id,b.tariff_code,b.line_number
         FROM billed b JOIN invoices i USING(id)
         LEFT JOIN taken exact ON exact.credited_document_id=i.id
           AND exact.invoice_line_number=b.line_number
         LEFT JOIN taken legacy ON legacy.credited_document_id=i.id AND legacy.order_line_number=b.original
           AND legacy.invoice_line_number IS NULL
         WHERE b.original IS NOT NULL
         ORDER BY (i.due=i.total) DESC, (i.due>0) DESC, i.id, b.line_number",
        &[&tenant,&ret.company_id,&customer,&ret.order_id,&ret.currency_code,&explicit],
    ).await?;
    let mut candidates: Vec<Candidate> = Vec::new();
    for row in rows {
        let invoice: Value = row.get(0);
        if candidates
            .last()
            .is_none_or(|candidate| candidate.invoice["id"] != invoice["id"])
        {
            candidates.push(Candidate {
                invoice,
                billed: Vec::new(),
            });
        }
        candidates
            .last_mut()
            .ok_or(Error::Internal)?
            .billed
            .push(row);
    }
    Ok(candidates)
}

impl Candidate {
    pub(super) fn allocate(
        &self,
        requested: &mut [(i32, Decimal, Value)],
    ) -> (Vec<Value>, Vec<Value>) {
        let mut lines = Vec::new();
        let mut quantities = Vec::new();
        let mut used = std::collections::BTreeMap::new();
        for row in &self.billed {
            let original: i32 = row.get(1);
            let mut available: Decimal = row.get(2);
            let taken = used
                .entry(original)
                .or_insert_with(|| row.get::<_, Decimal>(3));
            let prior = available.min(*taken);
            available -= prior;
            *taken -= prior;
            for (number, remaining, line) in &mut *requested {
                if original != *number || remaining.is_zero() || available.is_zero() {
                    continue;
                }
                let code = line["tax_code"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("NONE"));
                if line["description"].as_str().map(str::trim) != Some(row.get::<_, &str>(4))
                    || line["unit_price"]
                        .as_str()
                        .and_then(|s| s.parse::<Decimal>().ok())
                        != Some(row.get(5))
                    || line["price_includes_tax"] != row.get::<_, bool>(6)
                    || code != row.get::<_, Option<&str>>(7)
                    || line["tax_rate"]
                        .as_str()
                        .and_then(|s| s.parse::<Decimal>().ok())
                        != Some(row.get(8))
                {
                    continue;
                }
                let qty = available.min(*remaining);
                available -= qty;
                *remaining -= qty;
                let mut part = line.clone();
                part["account_id"] = json!(row.get::<_, i64>(9));
                part["tariff_code"] = json!(row.get::<_, &str>(10));
                part["quantity"] = json!(qty.to_string());
                lines.push(part);
                quantities.push(json!({"order_line_number":original,"quantity":qty.to_string(),"invoice_line_number":row.get::<_, i32>(11)}));
            }
        }
        (lines, quantities)
    }
}
