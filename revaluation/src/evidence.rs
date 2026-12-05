//! One ID-ordered page of one of this module's tables, with a frozen field
//! list, for the auditor's pack. Dates are `YYYY-MM-DD`, instants ISO 8601
//! UTC and amounts the column's exact text.
use crate::{Result, RevaluationError};
use serde::Serialize;
use serde_json::Value;
use tokio_postgres::GenericClient;

const DATASETS: &[(&str, &str, &[&str])] = &[
    (
        "run",
        "finance_revaluation_runs",
        &[
            "id",
            "tenant_id",
            "company_id",
            "valuation_date",
            "rate_type",
            "auto_reverse",
            "reversal_date",
            "currency_code",
            "minor_units",
            "through_entry_number",
            "gain_account_id",
            "loss_account_id",
            "functional_gain",
            "functional_loss",
            "entry_id",
            "entry_number",
            "reversal_entry_id",
            "reversal_entry_number",
            "recorded_by_user_id",
            "recorded_by_impersonator_id",
            "recorded_at",
        ],
    ),
    (
        "run_line",
        "finance_revaluation_run_lines",
        &[
            "id",
            "tenant_id",
            "company_id",
            "run_id",
            "line_number",
            "source_kind",
            "source_id",
            "source_label",
            "account_id",
            "currency_code",
            "foreign_amount",
            "carrying_amount",
            "closing_rate",
            "rate_id",
            "already_booked",
            "gain_loss",
        ],
    ),
    (
        "settings",
        "finance_revaluation_settings",
        &[
            "id",
            "tenant_id",
            "company_id",
            "gain_account_id",
            "loss_account_id",
            "updated_by_user_id",
            "updated_by_impersonator_id",
            "updated_at",
        ],
    ),
];

/// Positional rows in exactly the order of `fields`. `next` is the last id
/// when the page is full.
#[derive(Clone, Debug, Serialize)]
pub struct EvidencePage {
    pub fields: Vec<&'static str>,
    pub rows: Vec<Vec<Value>>,
    pub next: Option<i64>,
}

pub(crate) fn datasets() -> Vec<&'static str> {
    DATASETS.iter().map(|(name, _, _)| *name).collect()
}

pub(crate) async fn page(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    dataset: &str,
    limit: Option<i64>,
    after: Option<i64>,
) -> Result<EvidencePage> {
    let limit = limit.unwrap_or(500);
    let after = after.unwrap_or(0);
    let (_, table, fields) = DATASETS
        .iter()
        .find(|(name, _, _)| *name == dataset)
        .ok_or(RevaluationError::InvalidOption)?;
    if !(1..=500).contains(&limit) || after < 0 {
        return Err(RevaluationError::InvalidOption);
    }
    let columns = fields
        .iter()
        .map(|field| match *field {
            "valuation_date" | "reversal_date" => format!("to_char(r.{field},'YYYY-MM-DD')"),
            "recorded_at" | "updated_at" => {
                format!("to_char(r.{field},'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')")
            }
            "functional_gain" | "functional_loss" | "foreign_amount" | "carrying_amount"
            | "closing_rate" | "already_booked" | "gain_loss" => format!("r.{field}::text"),
            other => format!("r.{other}"),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let rows: Vec<Vec<Value>> = client
        .query(
            &format!(
                "SELECT json_build_array({columns}) FROM {table} r \
                 WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id>$3 \
                 ORDER BY r.id LIMIT $4"
            ),
            &[&tenant, &company, &after, &limit],
        )
        .await?
        .iter()
        .map(|row| match row.get::<_, Value>(0) {
            Value::Array(values) => values,
            other => vec![other],
        })
        .collect();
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
