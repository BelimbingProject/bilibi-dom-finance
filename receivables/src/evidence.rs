//! Frozen auditor export mirroring Bilimbi `Finance.Receivables.Evidence`.
//! Dates and UTC instants follow Ledger.Evidence; decimals retain exact SQL text.
use crate::evidence_datasets::DATASETS;
use crate::{authorize, ReceivableError, Receivables, Result, VIEW};
use bilibi_database::Db;
use bilibi_database::Error;
use bilibi_tenancy::Scope;
use serde::Serialize;
use serde_json::Value;

const ISO: &str = "YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"";

/// Positional rows in precisely the order of `fields`; `next` is the last ID
/// when the page is full, even if a subsequent page will be empty.
#[derive(Clone, Debug, Serialize)]
pub struct EvidencePage {
    pub fields: Vec<&'static str>,
    pub rows: Vec<Vec<Value>>,
    pub next: Option<i64>,
}

fn column(dataset: &str, field: &str) -> String {
    if field.ends_with("_at") {
        if dataset.starts_with("contra_") {
            format!("to_char(r.{field} AT TIME ZONE 'UTC','{ISO}')")
        } else {
            format!("to_char(r.{field},'{ISO}')")
        }
    } else if field.ends_with("_date") {
        format!("to_char(r.{field},'YYYY-MM-DD')")
    } else if matches!(
        field,
        "quantity"
            | "unit_price"
            | "amount"
            | "settled_amount"
            | "cash_received"
            | "discount_amount"
            | "discount_total"
            | "rate"
            | "exchange_rate"
            | "deposit_exchange_rate"
            | "invoice_exchange_rate"
            | "tax_rate"
            | "tax_amount"
            | "taxable_amount"
            | "functional_tax_amount"
            | "functional_taxable_amount"
            | "subtotal"
            | "tax_total"
            | "total"
            | "functional_subtotal"
            | "functional_tax_total"
            | "functional_total"
            | "functional_settled_amount"
            | "functional_deposit_amount"
            | "functional_amount"
            | "functional_discount_total"
            | "functional_cash_received"
            | "functional_discount_amount"
            | "realized_fx_gain_loss"
            | "transaction_original_total"
            | "transaction_outstanding"
            | "functional_original_total"
            | "functional_outstanding"
            | "target_functional_amount"
    ) {
        format!("r.{field}::text")
    } else {
        format!("r.{field}")
    }
}

impl Receivables {
    /// Every owned evidence dataset, sorted by name.
    pub fn evidence_datasets() -> Vec<&'static str> {
        let mut names: Vec<_> = DATASETS.iter().map(|(name, _, _)| *name).collect();
        names.sort_unstable();
        names
    }

    /// A live, ID-ordered page requiring receivables VIEW. Separate pages do
    /// not share a snapshot. Limit defaults to 500 and must be 1..=500; after
    /// defaults to zero and must be nonnegative. Unknown datasets and invalid
    /// options return `InvalidOption`, after authorization.
    pub async fn evidence_page(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        dataset: &str,
        limit: Option<i64>,
        after: Option<i64>,
    ) -> Result<EvidencePage> {
        let client = db.get().await.map_err(Error::from)?;
        self.evidence_page_on(&**client, scope, company_id, dataset, limit, after)
            .await
    }

    /// Authorized evidence on the caller's snapshot; never opens another connection.
    pub async fn evidence_page_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        dataset: &str,
        limit: Option<i64>,
        after: Option<i64>,
    ) -> Result<EvidencePage> {
        authorize(client, scope, company_id, VIEW).await?;
        let limit = limit.unwrap_or(500);
        let after = after.unwrap_or(0);
        let (_, table, fields) = DATASETS
            .iter()
            .find(|(name, _, _)| *name == dataset)
            .ok_or(ReceivableError::InvalidOption)?;
        if !(1..=500).contains(&limit) || after < 0 {
            return Err(ReceivableError::InvalidOption);
        }
        // All identifiers come exclusively from the private frozen catalog.
        let select = fields
            .iter()
            .map(|field| {
                if dataset == "customer" && matches!(*field, "code" | "name") {
                    "NULL::text".into()
                } else if matches!(dataset, "sales_delivery" | "sales_return" | "counter_sale")
                    && *field == "attempted_at"
                {
                    format!("to_char(timezone('UTC',r.attempted_at),'{ISO}')")
                } else {
                    column(dataset, field)
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        let records = client.query(
            &format!("SELECT json_build_array({select}) FROM {table} r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id>$3 ORDER BY r.id LIMIT $4"),
            &[&scope.tenant(), &company_id, &after, &limit],
        ).await.map_err(Error::from)?;
        let mut rows: Vec<Vec<Value>> = records
            .iter()
            .map(|row| {
                let Value::Array(values) = row.get::<_, Value>(0) else {
                    unreachable!("json_build_array always returns an array")
                };
                values
            })
            .collect();
        if dataset == "customer" {
            let at = |field| {
                fields
                    .iter()
                    .position(|f| *f == field)
                    .expect("customer evidence field")
            };
            for row in &mut rows {
                let kind = row[at("record_kind")].as_str().ok_or(Error::Internal)?;
                let id = row[at("record_id")]
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or(Error::Internal)?;
                let party = bilibi_finance_ledger::PartyLinks::new(&self.parties)
                    .summary(client, scope, kind, id)
                    .await?;
                row[at("code")] = serde_json::json!(party.code);
                row[at("name")] = serde_json::json!(party.name);
            }
        }
        let next = (rows.len() as i64 == limit)
            .then(|| {
                rows.last()
                    .and_then(|row| row.first())
                    .and_then(Value::as_i64)
            })
            .flatten();
        Ok(EvidencePage {
            fields: fields.to_vec(),
            rows,
            next,
        })
    }
}
