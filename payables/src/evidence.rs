//! Bilimbi.Finance.Payables.Evidence: frozen exports of this module's own tables.
use crate::evidence_datasets::DATASETS;
use crate::*;
use bilibi_database::Db;
use bilibi_database::Error;
use serde::Serialize;
use serde_json::Value;
use tokio_postgres::GenericClient;

const DEFAULT_LIMIT: i64 = 500;
const MAX_LIMIT: i64 = 500;
const ISO: &str = "YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"";

/// One page: the explicit fields, the rows and the cursor of the next page
/// (the last row's id when the page was full).
#[derive(Clone, Debug, Serialize)]
pub struct EvidencePage {
    pub fields: Vec<&'static str>,
    pub rows: Vec<Value>,
    pub next: Option<i64>,
}

/// Every dataset's name, sorted.
pub(crate) fn datasets() -> Vec<&'static str> {
    DATASETS.iter().map(|(name, _, _)| *name).collect()
}

/// A field as the export writes it.
fn column(dataset: &str, field: &str) -> String {
    if field.ends_with("_at") {
        if dataset.starts_with("payment_batch")
            || dataset.starts_with("contra_")
            || dataset == "match_review"
        {
            format!("to_char(r.{field} AT TIME ZONE 'UTC','{ISO}') AS {field}")
        } else {
            format!("to_char(r.{field},'{ISO}') AS {field}")
        }
    } else if field.ends_with("_date") {
        format!("to_char(r.{field},'YYYY-MM-DD') AS {field}")
    } else if matches!(
        field,
        "amount"
            | "total"
            | "total_amount"
            | "total_net"
            | "total_tax"
            | "rate"
            | "old_rate"
            | "new_rate"
            | "taxable_amount"
            | "tax_amount"
            | "quantity"
            | "quantity_tolerance"
            | "price_tolerance"
            | "old_quantity_tolerance"
            | "new_quantity_tolerance"
            | "old_price_tolerance"
            | "new_price_tolerance"
            | "billed_quantity"
            | "billed_unit_price"
            | "previously_billed_quantity"
            | "already_billed_quantity"
            | "ordered_quantity"
            | "ordered_unit_price"
            | "received_quantity"
            | "rejected_quantity"
            | "advance_exchange_rate"
            | "bill_exchange_rate"
            | "functional_advance_amount"
            | "functional_settled_amount"
            | "unit_price"
            | "exchange_rate"
            | "functional_total_net"
            | "functional_total_tax"
            | "functional_total"
            | "functional_amount"
            | "functional_total_amount"
            | "functional_taxable_amount"
            | "functional_tax_amount"
            | "functional_booking_amount"
            | "functional_settlement_amount"
            | "functional_outstanding"
            | "functional_credit_amount"
            | "functional_target_amount"
            | "functional_cash_amount"
            | "realized_fx_gain_loss"
    ) {
        format!("r.{field}::text AS {field}")
    } else {
        format!("r.{field}")
    }
}

/// One page of `dataset` for the company: `InvalidOption` for an unknown
/// dataset, a limit outside 1 to 500, or a negative cursor.
pub(crate) async fn page(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    dataset: &str,
    limit: Option<i64>,
    after: Option<i64>,
) -> Result<EvidencePage> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    let after = after.unwrap_or(0);
    let (_, table, fields) = DATASETS
        .iter()
        .find(|(name, _, _)| *name == dataset)
        .ok_or(PayablesError::InvalidOption)?;
    if !(1..=MAX_LIMIT).contains(&limit) || after < 0 {
        return Err(PayablesError::InvalidOption);
    }
    let select: Vec<String> = fields
        .iter()
        .map(|field| {
            if (dataset == "vendor" && matches!(*field, "code" | "name"))
                || (matches!(dataset, "payment" | "payment_request") && *field == "party_code")
            {
                format!("NULL::text AS {field}")
            } else {
                column(dataset, field)
            }
        })
        .collect();
    let row = client
        .query_one(
            &format!(
                "SELECT COALESCE(json_agg(t ORDER BY t.id),'[]'::json) FROM (SELECT {} FROM {table} r \
                 WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id > $3 ORDER BY r.id LIMIT $4) t",
                select.join(",")
            ),
            &[&tenant, &company_id, &after, &limit],
        )
        .await
        .map_err(Error::from)?;
    let rows: Vec<Value> = match row.get::<_, Value>(0) {
        Value::Array(rows) => rows,
        _ => Vec::new(),
    };
    let next = (rows.len() as i64 == limit)
        .then(|| rows.last().and_then(|row| row["id"].as_i64()))
        .flatten();
    Ok(EvidencePage {
        fields: fields.to_vec(),
        rows,
        next,
    })
}

impl Payables {
    pub fn evidence_datasets(&self) -> Vec<&'static str> {
        datasets()
    }
    pub async fn evidence_page(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        dataset: &str,
        limit: Option<i64>,
        after: Option<i64>,
    ) -> Result<EvidencePage> {
        let c = db.get().await.map_err(Error::from)?;
        self.evidence_page_on(&**c, s, company, dataset, limit, after)
            .await
    }

    /// Authorized evidence on the caller's snapshot; never opens another connection.
    pub async fn evidence_page_on(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        s: &Scope,
        company: i64,
        dataset: &str,
        limit: Option<i64>,
        after: Option<i64>,
    ) -> Result<EvidencePage> {
        authorize(c, s, company, VIEW).await?;
        let mut page = page(c, s.tenant(), company, dataset, limit, after).await?;
        if dataset == "vendor" {
            for row in &mut page.rows {
                let vendor = self
                    .vendor_read_on(c, s, company, row["id"].as_i64().ok_or(Error::Internal)?)
                    .await?;
                row["code"] = serde_json::json!(vendor.code);
                row["name"] = serde_json::json!(vendor.party.name);
            }
        }
        if matches!(dataset, "payment" | "payment_request") {
            for row in &mut page.rows {
                let id = row["id"].as_i64().ok_or(Error::Internal)?;
                let code = if dataset == "payment" {
                    crate::payments::payment(c, s.tenant(), company, id)
                        .await?
                        .party_code
                } else {
                    crate::payments::request(c, s.tenant(), company, id)
                        .await?
                        .party_code
                };
                row["party_code"] = serde_json::json!(code);
            }
        }
        Ok(page)
    }
}
