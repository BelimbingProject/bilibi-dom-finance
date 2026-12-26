//! The export contract (Bilimbi `Ledger.Evidence`): one ID-ordered page of
//! one of the ledger's tables with an explicit, frozen field list, for the
//! auditor's pack. An owned export contract, not permission to consume the
//! tables: a sibling reads it through [`crate::Ledger::evidence_page`] only.
//! Dates are `YYYY-MM-DD`, instants ISO 8601 UTC and amounts the column's
//! exact text (`100.0000`).
#[path = "evidence_datasets.rs"]
mod datasets;

use crate::LedgerError;
use bilibi_database::Error;
use datasets::DATASETS;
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
fn column(table: &str, field: &str) -> String {
    let utc_tz = matches!(
        table,
        "finance_ledger_exchange_rate_types"
            | "finance_ledger_exchange_rates"
            | "finance_ledger_dimensions"
            | "finance_ledger_dimension_values"
            | "finance_ledger_dimension_rules"
            | "finance_ledger_inventory_mappings"
            | "finance_ledger_inventory_mapping_changes"
            | "finance_ledger_inventory_batches"
            | "finance_ledger_inventory_events"
            | "finance_ledger_wip_relief_events"
            | "finance_ledger_contras"
            | "finance_ledger_contra_reversals"
    );
    if field.ends_with("_at") {
        if utc_tz {
            format!("to_char(r.{field} AT TIME ZONE 'UTC','{ISO}') AS {field}")
        } else {
            format!("to_char(r.{field},'{ISO}') AS {field}")
        }
    } else if field.ends_with("_date") {
        format!("to_char(r.{field},'YYYY-MM-DD') AS {field}")
    } else if matches!(
        field,
        "debit"
            | "credit"
            | "transaction_debit"
            | "transaction_credit"
            | "rate"
            | "exchange_rate"
            | "quantity"
            | "unit_cost"
            | "amount"
            | "relieved_amount"
            | "total_debit"
            | "total_credit"
            | "raw_net_amount"
            | "functional_receivable_amount"
            | "functional_payable_amount"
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
) -> Result<EvidencePage, LedgerError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    let after = after.unwrap_or(0);
    let (_, table, fields) = DATASETS
        .iter()
        .find(|(name, _, _)| *name == dataset)
        .ok_or(LedgerError::InvalidOption)?;
    if !(1..=MAX_LIMIT).contains(&limit) || after < 0 {
        return Err(LedgerError::InvalidOption);
    }
    let select: Vec<String> = fields.iter().map(|field| column(table, field)).collect();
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
