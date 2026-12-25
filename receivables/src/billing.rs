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
    let id = tx.query_one(
        "INSERT INTO finance_receivables_conversions(tenant_id,company_id,order_id,quotation_id)
         VALUES ($1,$2,$3,$4) RETURNING id",args).await?.get(0);
    Ok(vec![Change {
        kind: "finance.receivables.conversion".into(),
        id,
        old: Value::Null,
        new: json!({"company_id":company,"order_id":order,"quotation_id":quote}),
    }])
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

/// Keep an issued invoice's original source intact. A fresh draft for a
/// released quotation belongs to its replacement order, never the cancelled
/// order. Do not guess when several orders could be the replacement.
pub(super) async fn prepare_source(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    data: &mut Value,
) -> Result<()> {
    let id = data["source_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid("source_id", "is invalid"))?;
    let orders = if data["source_kind"] == "commerce/quotation" {
        let orders = orders_for_quote(client, tenant, company, id).await?;
        if let Some(row) = client
            .query_opt(
                "SELECT released FROM finance_receivables_quotation_invoices
             WHERE tenant_id=$1 AND company_id=$2 AND quotation_id=$3",
                &[&tenant, &company, &id],
            )
            .await?
        {
            if !row.get::<_, bool>(0) {
                return Err(invalid("source_id", "has already been taken"));
            }
            let [replacement] = orders.as_slice() else {
                return Err(invalid(
                    "source_id",
                    "Create the invoice from the replacement sales order.",
                ));
            };
            data["source_kind"] = json!("commerce/sales_order");
            data["source_id"] = json!(replacement);
        }
        orders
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
    id: i64,
) -> Result<()> {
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
    let orders = if kind == "commerce/quotation" {
        if let Some(row) = client
            .query_opt(
                "SELECT document_id FROM finance_receivables_quotation_invoices
                 WHERE tenant_id=$1 AND company_id=$2 AND quotation_id=$3 AND NOT released",
                &[&tenant, &company, &id],
            )
            .await?
        {
            return Ok(Some(row.get(0)));
        }
        orders_for_quote(client, tenant, company, id).await?
    } else {
        vec![id]
    };
    for &order in &orders {
        if let Some(doc) =
            crate::orders::direct_invoice_id_on(client, tenant, company, order).await?
        {
            return Ok(Some(doc));
        }
    }
    let rows=client.query(
        "SELECT s.document_id, o.part_count=s.part_count AND
                (SELECT count(DISTINCT p.payload->'lines'->0->>'order_line_number')
                 FROM finance_receivables_sales_delivery_parts p
                 WHERE p.tenant_id=s.tenant_id AND p.company_id=s.company_id AND p.sales_delivery_id=s.id
                   AND (p.payload->'lines'->0->>'quantity')::numeric =
                       (p.payload->'lines'->0->>'ordered_quantity')::numeric)=o.part_count
         FROM finance_receivables_sales_deliveries s
         JOIN finance_receivables_sales_orders o USING(tenant_id,company_id,order_id)
         JOIN finance_receivables_documents d ON d.tenant_id=s.tenant_id AND d.company_id=s.company_id AND d.id=s.document_id
         WHERE s.tenant_id=$1 AND s.company_id=$2 AND s.order_id=ANY($3) AND d.status<>'discarded' LIMIT 2",
        &[&tenant,&company,&orders]).await?;
    match rows.as_slice() {
        [] => Ok(None),
        [row] if row.get(1) => Ok(Some(row.get(0))),
        _ => Err(invalid(
            "deliveries",
            "Invoice the remaining deliveries separately.",
        )),
    }
}
