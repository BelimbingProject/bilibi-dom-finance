//! An invoice for the entire order and its deliveries compete under the same company
//! lock. The view also covers invoices recorded before the conversion arrived.
use crate::{invalid, Result};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Error};
use serde_json::{json, Value};
use tokio_postgres::Transaction;

pub(super) async fn conversion(
    tx: &Transaction<'_>,
    tenant: i64,
    company: i64,
    order: i64,
    quotation: &Value,
) -> bilibi_database::Result<Vec<Change>> {
    if quotation.is_null() {
        return Ok(vec![]);
    }
    let quote = quotation
        .as_i64()
        .filter(|q| *q > 0)
        .ok_or(Error::Invalid)?;
    tx.query_opt(
        "SELECT id FROM companies WHERE tenant_id=$1 AND id=$2 FOR NO KEY UPDATE",
        &[&tenant, &company],
    )
    .await?
    .ok_or(Error::NotFound)?;
    let args: &[&(dyn tokio_postgres::types::ToSql + Sync)] = &[&tenant, &company, &order, &quote];
    if let Some(row) = tx
        .query_opt(
            "SELECT quotation_id=$4 FROM finance_receivables_conversions
         WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3",
            args,
        )
        .await?
    {
        return if row.get(0) {
            Ok(vec![])
        } else {
            Err(Error::Conflict)
        };
    }
    let row = tx.query_one(
        "INSERT INTO finance_receivables_conversions(tenant_id,company_id,order_id,quotation_id,billed_document_id)
         VALUES ($1,$2,$3,$4,(
            SELECT d.id FROM finance_receivables_documents d
            WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.source_kind='commerce/quotation'
              AND d.source_id=$4 AND d.status='issued'
              AND NOT EXISTS (
                  SELECT 1 FROM finance_receivables_conversions c
                  WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.quotation_id=$4
              )
         )) RETURNING id,billed_document_id",args).await?;
    let billed_document_id: Option<i64> = row.get(1);
    Ok(vec![Change {
        kind: "finance.receivables.conversion".into(),
        id: row.get(0),
        old: Value::Null,
        new: json!({"company_id":company,"order_id":order,"quotation_id":quote,
                    "billed_document_id":billed_document_id}),
    }])
}

pub(super) async fn bind_issued_quote(
    tx: &Transaction<'_>,
    tenant: i64,
    company: i64,
    quote: i64,
    document: i64,
    changes: &mut Vec<Change>,
) -> bilibi_database::Result<()> {
    if let Some(row) = tx
        .query_opt(
            "UPDATE finance_receivables_conversions c SET billed_document_id=$4
         WHERE tenant_id=$1 AND company_id=$2 AND quotation_id=$3 AND billed_document_id IS NULL
           AND NOT EXISTS (
               SELECT 1 FROM finance_receivables_conversions other
               WHERE other.tenant_id=$1 AND other.company_id=$2 AND other.quotation_id=$3
                 AND other.order_id<>c.order_id
           )
         RETURNING id,order_id",
            &[&tenant, &company, &quote, &document],
        )
        .await?
    {
        let order: i64 = row.get(1);
        let old = json!({"company_id":company,"order_id":order,"quotation_id":quote,"billed_document_id":null});
        let mut new = old.clone();
        new["billed_document_id"] = json!(document);
        changes.push(Change {
            kind: "finance.receivables.conversion".into(),
            id: row.get(0),
            old,
            new,
        });
    }
    Ok(())
}

async fn orders_for_quote(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    quote: i64,
) -> bilibi_database::Result<Vec<i64>> {
    Ok(client
        .query(
            "SELECT order_id FROM finance_receivables_quotation_orders
        WHERE tenant_id=$1 AND company_id=$2 AND quotation_id=$3 AND NOT cancelled ORDER BY order_id",
            &[&tenant, &company, &quote],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

pub(super) async fn prepare_source(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    data: &Value,
) -> Result<()> {
    let id = data["source_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid("source_id", "is invalid"))?;
    let orders = if data["source_kind"] == "commerce/quotation" {
        if client
            .query_opt(
                "SELECT 1 FROM finance_receivables_quotation_invoices
             WHERE tenant_id=$1 AND company_id=$2 AND quotation_id=$3",
                &[&tenant, &company, &id],
            )
            .await?
            .is_some()
        {
            return Err(invalid("source_id", "has already been taken"));
        }
        orders_for_quote(client, tenant, company, id).await?
    } else {
        vec![id]
    };
    for order in orders {
        if crate::orders::order_invoiced_on(client, tenant, company, order).await?
            || crate::orders::order_delivery_invoiced_on(client, tenant, company, order).await?
        {
            return Err(invalid("source_id", "has already been taken"));
        }
    }
    Ok(())
}

pub(super) async fn check_issue(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    draft: &crate::Document,
) -> Result<()> {
    // A Commerce request can arrive first. The order subscriber copies the
    // order and its quotation link together under the same company lock.
    if draft.source_kind.as_deref() == Some("commerce/sales_order") {
        let order = client
            .query_opt(
                "SELECT status FROM finance_receivables_sales_orders
                 WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3",
                &[&tenant, &company, &draft.source_id],
            )
            .await?
            .ok_or_else(|| {
                invalid(
                    "base",
                    "Ask the salesperson to check that the sales order is confirmed in Commerce.",
                )
            })?;
        if order.get::<_, &str>(0) == "cancelled" {
            return Err(invalid(
                "base",
                "Discard this draft because the sales order was cancelled.",
            ));
        }
    }
    let id = draft.id;
    if let Some(row) = client
        .query_opt(
            "SELECT b.document_id FROM finance_receivables_sale_invoices a
         JOIN finance_receivables_sale_invoices b USING (tenant_id,company_id,order_id)
         WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.document_id=$3 AND b.document_id<>$3
         AND NOT (a.partial AND b.partial) ORDER BY b.document_id LIMIT 1",
            &[&tenant, &company, &id],
        )
        .await?
    {
        let other: i64 = row.get(0);
        return Err(invalid(
            "base",
            format!("Review invoice {other} for this sale before issuing another invoice."),
        ));
    }
    Ok(())
}

// A request that lost the race can link to one whole invoice, including a
// single delivery covering every line. Never present a partial as the whole.
pub(super) async fn existing(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    kind: &str,
    id: i64,
) -> Result<Option<i64>> {
    let quote = kind == "commerce/quotation";
    let rows = client.query(
        "WITH own_quote AS (
            SELECT document_id, released FROM finance_receivables_quotation_invoices
            WHERE $4 AND tenant_id=$1 AND company_id=$2 AND quotation_id=$3
         ), orders AS (
            SELECT $3::bigint AS order_id WHERE NOT $4
            UNION ALL
            SELECT order_id FROM finance_receivables_quotation_orders
            WHERE $4 AND tenant_id=$1 AND company_id=$2 AND quotation_id=$3 AND NOT cancelled
              AND NOT EXISTS (SELECT 1 FROM own_quote WHERE released)
         ), candidates AS (
            SELECT document_id, true AS whole, false AS partial FROM own_quote
            UNION ALL
            SELECT i.document_id, CASE WHEN NOT i.partial THEN
                i.matches_order
            ELSE EXISTS (
                SELECT 1 FROM finance_receivables_sales_deliveries s
                JOIN finance_receivables_sales_orders o USING (tenant_id,company_id,order_id)
                WHERE s.tenant_id=$1 AND s.company_id=$2 AND s.order_id=i.order_id
                  AND s.document_id=i.document_id AND o.part_count=s.part_count
                  AND (SELECT count(DISTINCT p.payload->'lines'->0->>'order_line_number')
                       FROM finance_receivables_sales_delivery_parts p
                       WHERE p.tenant_id=s.tenant_id AND p.company_id=s.company_id AND p.sales_delivery_id=s.id
                         AND (p.payload->'lines'->0->>'quantity')::numeric =
                             (p.payload->'lines'->0->>'ordered_quantity')::numeric)=o.part_count
            ) END, i.partial
            FROM finance_receivables_sale_invoices i JOIN orders USING (order_id)
            WHERE i.tenant_id=$1 AND i.company_id=$2
         )
         SELECT document_id, bool_or(whole), bool_and(partial) FROM candidates GROUP BY document_id LIMIT 2",
        &[&tenant,&company,&id,&quote],
    ).await?;
    match rows.as_slice() {
        [] => Ok(None),
        [row] if row.get(1) => Ok(Some(row.get(0))),
        [row] => Err(invalid(
            if row.get::<_, bool>(2) {
                "deliveries"
            } else {
                "invoice"
            },
            "Review the invoice already recorded for this sale.",
        )),
        _ => Err(invalid(
            "invoice",
            "Review the invoices already recorded for this sale.",
        )),
    }
}
