//! Persist and load line-level analytical dimension assignments, and check a
//! batch of posting lines against the catalog.
use super::{evaluator::validate_tagged_lines_pure, store, LineDimensionTag};
use crate::{AccountType, FieldError, LedgerError, LineDimensionAssignment};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Error, Result};

fn persisted(error: LedgerError) -> Error {
    match error {
        LedgerError::Failed(error) => error,
        _ => Error::Internal,
    }
}
use serde_json::{json, Value};
use std::collections::BTreeMap;
use tokio_postgres::GenericClient;

/// One posting line's account and the tags the caller asked to store.
pub(crate) struct TaggedLine<'a> {
    pub account_code: &'a str,
    pub account_type: AccountType,
    pub tags: &'a [LineDimensionTag],
}

/// Checks every line against the company's catalog. An empty tag list with no
/// active dimension is accepted without further reads.
pub(crate) async fn enforce(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    lines: &[TaggedLine<'_>],
) -> Result<Vec<FieldError>> {
    let any_tags = lines.iter().any(|line| !line.tags.is_empty());
    let dimensions = store::list_dimensions(client, tenant, company_id, false)
        .await
        .map_err(persisted)?;
    if !any_tags && !dimensions.iter().any(|dimension| dimension.is_active) {
        return Ok(Vec::new());
    }
    let rules = store::list_rules(client, tenant, company_id, None)
        .await
        .map_err(persisted)?;
    let value_ids: Vec<i64> = lines
        .iter()
        .flat_map(|line| line.tags.iter().map(|tag| tag.value_id))
        .collect();
    let values = store::list_values_by_ids(client, tenant, company_id, &value_ids)
        .await
        .map_err(persisted)?;
    Ok(validate_tagged_lines_pure(
        &dimensions,
        &values,
        &rules,
        lines,
    ))
}

pub(crate) async fn insert_entry_lines(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    lines: &[(i64, &[LineDimensionTag])],
) -> Result<Vec<Change>> {
    insert_batch(
        client,
        tenant,
        company_id,
        "finance_ledger_entry_line_dimensions",
        "entry_line_id",
        "finance.ledger.entry_line_dimension",
        lines,
    )
    .await
}

pub(crate) async fn insert_journal_lines(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    lines: &[(i64, &[LineDimensionTag])],
) -> Result<Vec<Change>> {
    insert_batch(
        client,
        tenant,
        company_id,
        "finance_ledger_journal_line_dimensions",
        "journal_line_id",
        "finance.ledger.journal_line_dimension",
        lines,
    )
    .await
}

async fn insert_batch(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    table: &str,
    line_column: &str,
    kind: &str,
    lines: &[(i64, &[LineDimensionTag])],
) -> Result<Vec<Change>> {
    let total: usize = lines.iter().map(|(_, tags)| tags.len()).sum();
    if total == 0 {
        return Ok(Vec::new());
    }
    let mut line_ids = Vec::with_capacity(total);
    let mut dimension_ids = Vec::with_capacity(total);
    let mut value_ids = Vec::with_capacity(total);
    for &(line_id, tags) in lines {
        for tag in tags {
            line_ids.push(line_id);
            dimension_ids.push(tag.dimension_id);
            value_ids.push(tag.value_id);
        }
    }
    let rows = client
        .query(
            &format!(
                "INSERT INTO {table}(tenant_id,company_id,{line_column},dimension_id,dimension_value_id) \
                 SELECT $1,$2,t.line_id,t.dimension_id,t.dimension_value_id \
                 FROM UNNEST($3::bigint[],$4::bigint[],$5::bigint[]) \
                   AS t(line_id,dimension_id,dimension_value_id) \
                 RETURNING id,{line_column},dimension_id,dimension_value_id"
            ),
            &[&tenant, &company_id, &line_ids, &dimension_ids, &value_ids],
        )
        .await
        .map_err(Error::from)?;
    let mut changes = Vec::with_capacity(rows.len());
    for row in rows {
        let id: i64 = row.get(0);
        let line_id: i64 = row.get(1);
        let dimension_id: i64 = row.get(2);
        let value_id: i64 = row.get(3);
        changes.push(Change {
            kind: kind.into(),
            id,
            old: Value::Null,
            new: json!({
                line_column: line_id,
                "dimension_id": dimension_id,
                "dimension_value_id": value_id,
            }),
        });
    }
    Ok(changes)
}

/// Assignments for the given entries, keyed by `(entry_id, line_number)`.
pub(crate) async fn for_entries(
    client: &dyn OperationClient,
    tenant: i64,
    entry_ids: &[i64],
) -> Result<BTreeMap<(i64, i32), Vec<LineDimensionAssignment>>> {
    load(
        client,
        tenant,
        entry_ids,
        "finance_ledger_entry_lines",
        "finance_ledger_entry_line_dimensions",
        "entry_line_id",
        "entry_id",
    )
    .await
}

/// Assignments for the given journals, keyed by `(journal_id, line_number)`.
pub(crate) async fn for_journals(
    client: &dyn OperationClient,
    tenant: i64,
    journal_ids: &[i64],
) -> Result<BTreeMap<(i64, i32), Vec<LineDimensionAssignment>>> {
    load(
        client,
        tenant,
        journal_ids,
        "finance_ledger_journal_lines",
        "finance_ledger_journal_line_dimensions",
        "journal_line_id",
        "journal_id",
    )
    .await
}

async fn load(
    client: &dyn OperationClient,
    tenant: i64,
    parent_ids: &[i64],
    lines: &str,
    assignments: &str,
    line_column: &str,
    parent_column: &str,
) -> Result<BTreeMap<(i64, i32), Vec<LineDimensionAssignment>>> {
    if parent_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows = client
        .query(
            &format!(
                "SELECT l.{parent_column} AS parent_id, l.line_number, \
                        a.dimension_id, a.dimension_value_id AS value_id, \
                        d.code AS dimension_code, d.name AS dimension_name, \
                        v.code AS value_code, v.name AS value_name \
                 FROM {lines} l \
                 CROSS JOIN LATERAL ( \
                     SELECT x.dimension_id, x.dimension_value_id FROM {assignments} x \
                     WHERE x.{line_column} = l.id AND x.company_id = l.company_id \
                       AND x.tenant_id = $1 OFFSET 0) a \
                 JOIN finance_ledger_dimensions d \
                   ON d.id = a.dimension_id AND d.company_id = l.company_id \
                 JOIN finance_ledger_dimension_values v \
                   ON v.id = a.dimension_value_id AND v.dimension_id = a.dimension_id \
                  AND v.company_id = l.company_id \
                 WHERE l.tenant_id = $1 AND l.{parent_column} = ANY($2) \
                 ORDER BY l.{parent_column}, l.line_number, d.code"
            ),
            &[&tenant, &parent_ids],
        )
        .await?;
    let mut grouped = BTreeMap::new();
    for row in rows {
        let key = (row.get("parent_id"), row.get("line_number"));
        grouped
            .entry(key)
            .or_insert_with(Vec::new)
            .push(LineDimensionAssignment {
                dimension_id: row.get("dimension_id"),
                value_id: row.get("value_id"),
                dimension_code: row.get("dimension_code"),
                dimension_name: row.get("dimension_name"),
                value_code: row.get("value_code"),
                value_name: row.get("value_name"),
            });
    }
    Ok(grouped)
}

/// The tags a reversal copies: identifiers only.
pub(crate) fn tags_of(assignments: &[LineDimensionAssignment]) -> Vec<LineDimensionTag> {
    assignments
        .iter()
        .map(|assignment| LineDimensionTag {
            dimension_id: assignment.dimension_id,
            value_id: assignment.value_id,
        })
        .collect()
}
