//! Persist and load line-level analytical dimension assignments, and check a
//! batch of posting lines against the catalog.
use super::{store, validate_line_dimensions_pure, LineDimensionTag};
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
    let mut errors = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if let Err(found) = validate_line_dimensions_pure(
            &dimensions,
            &values,
            &rules,
            line.account_code,
            line.account_type,
            line.tags,
        ) {
            errors.extend(found.into_iter().map(|error| error.on_line(index + 1)));
        }
    }
    Ok(errors)
}

pub(crate) async fn insert_entry_line(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    entry_line_id: i64,
    tags: &[LineDimensionTag],
) -> Result<Vec<Change>> {
    insert(
        client,
        tenant,
        company_id,
        "finance_ledger_entry_line_dimensions",
        "entry_line_id",
        "finance.ledger.entry_line_dimension",
        entry_line_id,
        tags,
    )
    .await
}

pub(crate) async fn insert_journal_line(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    journal_line_id: i64,
    tags: &[LineDimensionTag],
) -> Result<Vec<Change>> {
    insert(
        client,
        tenant,
        company_id,
        "finance_ledger_journal_line_dimensions",
        "journal_line_id",
        "finance.ledger.journal_line_dimension",
        journal_line_id,
        tags,
    )
    .await
}

async fn insert(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    table: &str,
    line_column: &str,
    kind: &str,
    line_id: i64,
    tags: &[LineDimensionTag],
) -> Result<Vec<Change>> {
    let mut changes = Vec::new();
    for tag in tags {
        let row = client
            .query_one(
                &format!(
                    "INSERT INTO {table}(tenant_id,company_id,{line_column},dimension_id,dimension_value_id) \
                     VALUES($1,$2,$3,$4,$5) RETURNING id"
                ),
                &[
                    &tenant,
                    &company_id,
                    &line_id,
                    &tag.dimension_id,
                    &tag.value_id,
                ],
            )
            .await
            .map_err(Error::from)?;
        let id: i64 = row.get(0);
        changes.push(Change {
            kind: kind.into(),
            id,
            old: Value::Null,
            new: json!({
                line_column: line_id,
                "dimension_id": tag.dimension_id,
                "dimension_value_id": tag.value_id,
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
                 FROM {assignments} a \
                 JOIN {lines} l ON l.id = a.{line_column} AND l.company_id = a.company_id \
                 JOIN finance_ledger_dimensions d \
                   ON d.id = a.dimension_id AND d.company_id = a.company_id \
                 JOIN finance_ledger_dimension_values v \
                   ON v.id = a.dimension_value_id AND v.dimension_id = a.dimension_id \
                  AND v.company_id = a.company_id \
                 WHERE a.tenant_id = $1 AND l.{parent_column} = ANY($2) \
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
