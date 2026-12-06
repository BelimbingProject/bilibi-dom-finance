//! Analytical dimension parsing, catalog/account validation, and
//! dimension-aware opening-balance reconciliation for fixed-asset conversion.
use crate::*;
use bilibi_agent_api::OperationClient;
use bilibi_finance_ledger::{
    validate_line_dimensions_pure, Account, Dimension, DimensionRule, DimensionValue,
    LineDimensionAssignment, LineDimensionTag, MinorUnits, OpeningContext,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const DIMENSION_PREFIX: &str = "dimension:";

pub(super) const HEADER_RULE: &str = "requires header source_id,description,category_revision_id,acquisition_date,in_service_date,cost,accumulated_depreciation,remaining_life_months,residual_value, optional dimension:<code> columns, and 1 to 500 rows directly or up to 10000 rows from staged batches";

/// Returns the lowercased dimension codes after the nine base columns, or `None`
/// if the header is not an opening asset register header.
pub(super) fn header_dimensions(header: &[String]) -> Option<Vec<String>> {
    let base = crate::opening::HEADER;
    if header.len() < base.len()
        || header[..base.len()]
            .iter()
            .map(String::as_str)
            .ne(base.iter().copied())
    {
        return None;
    }
    let mut codes = Vec::new();
    for cell in &header[base.len()..] {
        let code = cell.strip_prefix(DIMENSION_PREFIX)?.trim().to_lowercase();
        if code.is_empty() || codes.contains(&code) {
            return None;
        }
        codes.push(code);
    }
    Some(codes)
}

struct Column {
    dimension: Dimension,
    by_code: HashMap<String, DimensionValue>,
}

pub(super) struct Catalog {
    dimensions: Vec<Dimension>,
    values: Vec<DimensionValue>,
    rules: Vec<DimensionRule>,
    columns: Vec<Column>,
}

pub(super) struct RowDimensions {
    pub tags: Vec<LineDimensionTag>,
    pub assignments: Vec<LineDimensionAssignment>,
}

impl Catalog {
    pub(super) async fn load(
        ledger: &Ledger,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        codes: &[String],
    ) -> Result<Self> {
        let dimensions = ledger.list_dimensions_on(c, s, company, false).await?;
        let rules = ledger.list_dimension_rules_on(c, s, company, None).await?;
        let mut values = Vec::new();
        let mut columns = Vec::with_capacity(codes.len());
        for code in codes {
            let dimension = dimensions
                .iter()
                .find(|d| d.code.eq_ignore_ascii_case(code))
                .cloned()
                .ok_or_else(|| {
                    invalid(
                        "csv",
                        format!(
                            "the header names the dimension {code:?}, which this company does not have"
                        ),
                    )
                })?;
            let dim_values = ledger
                .list_dimension_values_on(c, s, company, dimension.id, false)
                .await?;
            let by_code = dim_values
                .iter()
                .map(|v| (v.code.to_lowercase(), v.clone()))
                .collect();
            values.extend(dim_values);
            columns.push(Column { dimension, by_code });
        }
        Ok(Self {
            dimensions,
            values,
            rules,
            columns,
        })
    }

    pub(super) fn parse_row(&self, row_number: usize, cells: &[&str]) -> Result<RowDimensions> {
        let mut tags = Vec::new();
        let mut assignments = Vec::new();
        for (column, cell) in self.columns.iter().zip(cells) {
            let text = cell.trim();
            if text.is_empty() {
                continue;
            }
            if !column.dimension.is_active {
                return Err(invalid(
                    "csv",
                    format!(
                        "row {row_number}: dimension {:?} is inactive",
                        column.dimension.code
                    ),
                ));
            }
            let value = column.by_code.get(&text.to_lowercase()).ok_or_else(|| {
                invalid(
                    "csv",
                    format!(
                        "row {row_number}: {text:?} is not a value of the dimension {:?}",
                        column.dimension.code
                    ),
                )
            })?;
            if !value.is_active {
                return Err(invalid(
                    "csv",
                    format!(
                        "row {row_number}: {text:?} is an inactive value of the dimension {:?}",
                        column.dimension.code
                    ),
                ));
            }
            tags.push(LineDimensionTag {
                dimension_id: column.dimension.id,
                value_id: value.id,
            });
            assignments.push(LineDimensionAssignment {
                dimension_id: column.dimension.id,
                value_id: value.id,
                dimension_code: column.dimension.code.clone(),
                dimension_name: column.dimension.name.clone(),
                value_code: value.code.clone(),
                value_name: value.name.clone(),
            });
        }
        tags.sort_by_key(|tag| tag.dimension_id);
        assignments.sort_by(|a, b| a.dimension_code.cmp(&b.dimension_code));
        Ok(RowDimensions { tags, assignments })
    }

    pub(super) fn validate_accounts(
        &self,
        row_number: usize,
        tags: &[LineDimensionTag],
        accounts: &[&Account],
    ) -> Result<()> {
        let mut messages = Vec::new();
        for account in accounts {
            if let Err(errors) = validate_line_dimensions_pure(
                &self.dimensions,
                &self.values,
                &self.rules,
                &account.code,
                account.account_type,
                tags,
            ) {
                for error in errors {
                    if !messages.contains(&error.message) {
                        messages.push(error.message);
                    }
                }
            }
        }
        if !messages.is_empty() {
            return Err(invalid(
                "csv",
                format!("row {row_number}: {}", messages.join("; ")),
            ));
        }
        Ok(())
    }
}

pub(super) struct RowBalance {
    pub cost_account_id: i64,
    pub accumulated_account_id: i64,
    pub cost: Money,
    pub accumulated: Money,
    pub assignments: Vec<LineDimensionAssignment>,
}

/// Reconciles register totals against the approved opening entry. When the
/// opening entry carries dimension values on an account, reconciliation also
/// compares per dimension value combination on that account.
pub(super) fn reconcile(
    context: &OpeningContext,
    units: MinorUnits,
    chart: &[Account],
    balances: &BTreeMap<i64, Money>,
    row_balances: &[RowBalance],
) -> Result<Vec<Value>> {
    let mut result = Vec::new();
    for (&account, &total_balance) in balances {
        let code = chart
            .iter()
            .find(|a| a.id == account)
            .map_or("", |a| a.code.as_str());
        let tb_lines: Vec<_> = context
            .entry
            .lines
            .iter()
            .filter(|l| l.account_id == account)
            .collect();
        let tb_dims: BTreeSet<i64> = tb_lines
            .iter()
            .flat_map(|l| l.dimensions.iter().map(|d| d.dimension_id))
            .collect();
        if tb_dims.is_empty() {
            let expected = context
                .balances
                .get(&account)
                .copied()
                .unwrap_or(Money::ZERO);
            if expected != total_balance {
                return Err(invalid(
                    "csv",
                    format!(
                        "account {code}: register balance {} does not reconcile to opening balance {} (difference {})",
                        total_balance.display(units),
                        expected.display(units),
                        (total_balance - expected).display(units)
                    ),
                ));
            }
            result.push(json!({
                "account_id": account,
                "account_code": code,
                "register_balance": total_balance,
                "opening_balance": expected,
                "difference": Money::ZERO,
            }));
            continue;
        }
        let mut labels: HashMap<(i64, i64), LineDimensionAssignment> = HashMap::new();
        let mut tb_by_key: BTreeMap<Vec<(i64, i64)>, Money> = BTreeMap::new();
        for line in tb_lines {
            let mut key: Vec<(i64, i64)> = line
                .dimensions
                .iter()
                .filter(|d| tb_dims.contains(&d.dimension_id))
                .map(|d| {
                    labels
                        .entry((d.dimension_id, d.value_id))
                        .or_insert_with(|| d.clone());
                    (d.dimension_id, d.value_id)
                })
                .collect();
            key.sort_unstable();
            let entry = tb_by_key.entry(key).or_insert(Money::ZERO);
            *entry = Money::new((*entry + (line.debit - line.credit)).amount(), units)
                .map_err(|e| invalid("csv", e.to_string()))?;
        }
        let mut reg_by_key: BTreeMap<Vec<(i64, i64)>, Money> = BTreeMap::new();
        for row in row_balances {
            let mut key: Vec<(i64, i64)> = row
                .assignments
                .iter()
                .filter(|d| tb_dims.contains(&d.dimension_id))
                .map(|d| {
                    labels
                        .entry((d.dimension_id, d.value_id))
                        .or_insert_with(|| d.clone());
                    (d.dimension_id, d.value_id)
                })
                .collect();
            key.sort_unstable();
            if row.cost_account_id == account {
                let entry = reg_by_key.entry(key.clone()).or_insert(Money::ZERO);
                *entry = Money::new((*entry + row.cost).amount(), units)
                    .map_err(|e| invalid("csv", e.to_string()))?;
            }
            if row.accumulated_account_id == account {
                let entry = reg_by_key.entry(key).or_insert(Money::ZERO);
                *entry = Money::new((*entry + (Money::ZERO - row.accumulated)).amount(), units)
                    .map_err(|e| invalid("csv", e.to_string()))?;
            }
        }
        let keys: BTreeSet<Vec<(i64, i64)>> =
            tb_by_key.keys().chain(reg_by_key.keys()).cloned().collect();
        for key in keys {
            let reg_bal = reg_by_key.get(&key).copied().unwrap_or(Money::ZERO);
            let tb_bal = tb_by_key.get(&key).copied().unwrap_or(Money::ZERO);
            let mut dims: Vec<LineDimensionAssignment> = key
                .iter()
                .filter_map(|pair| labels.get(pair).cloned())
                .collect();
            dims.sort_by(|a, b| a.dimension_code.cmp(&b.dimension_code));
            if reg_bal != tb_bal {
                let dim_label = if dims.is_empty() {
                    "no dimension value".to_owned()
                } else {
                    dims.iter()
                        .map(|d| format!("{}: {}", d.dimension_code, d.value_code))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                return Err(invalid(
                    "csv",
                    format!(
                        "account {code} ({dim_label}): register balance {} does not reconcile to opening balance {} (difference {})",
                        reg_bal.display(units),
                        tb_bal.display(units),
                        (reg_bal - tb_bal).display(units)
                    ),
                ));
            }
            result.push(json!({
                "account_id": account,
                "account_code": code,
                "dimensions": dims,
                "register_balance": reg_bal,
                "opening_balance": tb_bal,
                "difference": Money::ZERO,
            }));
        }
    }
    Ok(result)
}
