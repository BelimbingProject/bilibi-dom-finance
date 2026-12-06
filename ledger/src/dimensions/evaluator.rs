//! Catalog rule evaluation and candidate dimension-tag validation.
//!
//! Pure helpers (`evaluate_account_rules`, `validate_line_dimensions_pure`)
//! evaluate account-kind and account-code-range rules deterministically; the
//! DB-backed helpers (`evaluate_for_account_on`, `validate_line_dimensions_on`)
//! load the company's catalog on a supplied `OperationClient`. Posting calls
//! the same checks inside the ledger write. [`parse_dimension_tags`] reads the
//! tag list a contract or a sibling record stores.
use super::{store, Dimension, DimensionRequirement, DimensionRule, DimensionValue};
use crate::{Account, AccountType, FieldError, LedgerError, Result};
use bilibi_agent_api::OperationClient;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Reads `dimensions` from a contract or a stored line. Missing and null are
/// no tags. Anything else must be a list of `{dimension_id, value_id}`.
pub fn parse_dimension_tags(
    value: Option<&Value>,
) -> std::result::Result<Vec<LineDimensionTag>, &'static str> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut tags = Vec::with_capacity(items.len());
            for item in items {
                let dimension_id = item
                    .get("dimension_id")
                    .and_then(Value::as_i64)
                    .filter(|id| *id > 0);
                let value_id = item
                    .get("value_id")
                    .and_then(Value::as_i64)
                    .filter(|id| *id > 0);
                let (Some(dimension_id), Some(value_id)) = (dimension_id, value_id) else {
                    return Err("each tag names a dimension and a value");
                };
                tags.push(LineDimensionTag {
                    dimension_id,
                    value_id,
                });
            }
            Ok(tags)
        }
        Some(_) => Err("must be a list of dimension values"),
    }
}

/// One candidate analytical dimension tag passed to the catalog validator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LineDimensionTag {
    pub dimension_id: i64,
    pub value_id: i64,
}

/// The effective requirement of one active analytical dimension for an account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AccountDimensionRequirement {
    pub dimension_id: i64,
    pub dimension_code: String,
    pub dimension_name: String,
    pub requirement: DimensionRequirement,
    pub matched_rule_id: Option<i64>,
    pub matched_rule_priority: Option<i32>,
    pub matched_by: Option<&'static str>,
}

fn rule_matches(rule: &DimensionRule, account_code: &str, account_type: AccountType) -> bool {
    if let Some(kind) = rule.account_kind {
        return kind == account_type;
    }
    if let (Some(from), Some(to)) = (
        rule.account_code_from.as_deref(),
        rule.account_code_to.as_deref(),
    ) {
        return from <= account_code && account_code <= to;
    }
    false
}

fn specificity(rule: &DimensionRule) -> u8 {
    if rule.account_code_from.is_some() {
        1
    } else {
        0
    }
}

fn requirements_from(
    active_dims: &[&Dimension],
    rules_by_dim: &HashMap<i64, Vec<&DimensionRule>>,
    account_code: &str,
    account_type: AccountType,
) -> Vec<AccountDimensionRequirement> {
    active_dims
        .iter()
        .map(|dim| {
            let best = rules_by_dim
                .get(&dim.id)
                .into_iter()
                .flatten()
                .copied()
                .filter(|rule| rule_matches(rule, account_code, account_type))
                .max_by_key(|rule| (rule.priority, specificity(rule), rule.id));
            match best {
                Some(rule) => AccountDimensionRequirement {
                    dimension_id: dim.id,
                    dimension_code: dim.code.clone(),
                    dimension_name: dim.name.clone(),
                    requirement: rule.requirement,
                    matched_rule_id: Some(rule.id),
                    matched_rule_priority: Some(rule.priority),
                    matched_by: Some(if rule.account_code_from.is_some() {
                        "account_code_range"
                    } else {
                        "account_kind"
                    }),
                },
                None => AccountDimensionRequirement {
                    dimension_id: dim.id,
                    dimension_code: dim.code.clone(),
                    dimension_name: dim.name.clone(),
                    requirement: DimensionRequirement::Optional,
                    matched_rule_id: None,
                    matched_rule_priority: None,
                    matched_by: None,
                },
            }
        })
        .collect()
}

/// Evaluates every active dimension's effective requirement for an account
/// given a company's dimensions and rules.
///
/// Inactive dimensions are omitted from evaluated requirements.
/// When both an account-kind rule and an account-code-range rule match the
/// same account for a dimension, the higher priority wins; at equal priority,
/// the more specific account-code-range rule wins. When no rule matches, the
/// dimension defaults to `Optional`.
pub fn evaluate_account_rules(
    dimensions: &[Dimension],
    rules: &[DimensionRule],
    account_code: &str,
    account_type: AccountType,
) -> Vec<AccountDimensionRequirement> {
    let mut active_dims: Vec<&Dimension> = dimensions.iter().filter(|d| d.is_active).collect();
    active_dims.sort_by(|a, b| a.code.cmp(&b.code));

    let mut rules_by_dim: HashMap<i64, Vec<&DimensionRule>> = HashMap::new();
    for rule in rules {
        rules_by_dim
            .entry(rule.dimension_id)
            .or_default()
            .push(rule);
    }

    requirements_from(&active_dims, &rules_by_dim, account_code, account_type)
}

struct CatalogIndex<'a> {
    dims_by_id: HashMap<i64, &'a Dimension>,
    values_by_id: HashMap<i64, &'a DimensionValue>,
    active_dims: Vec<&'a Dimension>,
    rules_by_dim: HashMap<i64, Vec<&'a DimensionRule>>,
}

impl<'a> CatalogIndex<'a> {
    fn new(
        dimensions: &'a [Dimension],
        values: &'a [DimensionValue],
        rules: &'a [DimensionRule],
    ) -> Self {
        let dims_by_id = dimensions.iter().map(|d| (d.id, d)).collect();
        let values_by_id = values.iter().map(|v| (v.id, v)).collect();
        let mut active_dims: Vec<&Dimension> = dimensions.iter().filter(|d| d.is_active).collect();
        active_dims.sort_by(|a, b| a.code.cmp(&b.code));
        let mut rules_by_dim: HashMap<i64, Vec<&DimensionRule>> = HashMap::new();
        for rule in rules {
            rules_by_dim
                .entry(rule.dimension_id)
                .or_default()
                .push(rule);
        }
        Self {
            dims_by_id,
            values_by_id,
            active_dims,
            rules_by_dim,
        }
    }

    fn requirements_for(
        &self,
        account_code: &str,
        account_type: AccountType,
    ) -> Vec<AccountDimensionRequirement> {
        requirements_from(
            &self.active_dims,
            &self.rules_by_dim,
            account_code,
            account_type,
        )
    }

    fn validate_line(
        &self,
        account_code: &str,
        requirements: &[AccountDimensionRequirement],
        tags: &[LineDimensionTag],
    ) -> std::result::Result<(), Vec<FieldError>> {
        let mut errors = Vec::new();
        let mut seen_dims = HashSet::new();
        let mut tagged_dims = BTreeMap::new();

        for tag in tags {
            if !seen_dims.insert(tag.dimension_id) {
                let label = self
                    .dims_by_id
                    .get(&tag.dimension_id)
                    .map(|d| d.name.as_str())
                    .unwrap_or("dimension");
                errors.push(FieldError::new(
                    "dimensions",
                    format!("{label} can only be tagged once per line"),
                ));
                continue;
            }
            let Some(dim) = self.dims_by_id.get(&tag.dimension_id) else {
                errors.push(FieldError::new(
                    "dimensions",
                    format!("dimension #{} was not found", tag.dimension_id),
                ));
                continue;
            };
            if !dim.is_active {
                errors.push(FieldError::new(
                    "dimensions",
                    format!("{} is inactive", dim.name),
                ));
                continue;
            }
            let Some(val) = self.values_by_id.get(&tag.value_id) else {
                errors.push(FieldError::new(
                    "dimensions",
                    format!("value #{} for {} was not found", tag.value_id, dim.name),
                ));
                continue;
            };
            if val.dimension_id != dim.id {
                errors.push(FieldError::new(
                    "dimensions",
                    format!("value {} does not belong to {}", val.code, dim.name),
                ));
                continue;
            }
            if !val.is_active {
                errors.push(FieldError::new(
                    "dimensions",
                    format!("{} value {} is inactive", dim.name, val.code),
                ));
                continue;
            }
            tagged_dims.insert(dim.id, val);
        }

        for req in requirements {
            match req.requirement {
                DimensionRequirement::Required => {
                    if !tagged_dims.contains_key(&req.dimension_id) {
                        errors.push(FieldError::new(
                            "dimensions",
                            format!(
                                "{} is required for account {account_code}",
                                req.dimension_name
                            ),
                        ));
                    }
                }
                DimensionRequirement::Forbidden => {
                    if tagged_dims.contains_key(&req.dimension_id) {
                        errors.push(FieldError::new(
                            "dimensions",
                            format!(
                                "{} is forbidden for account {account_code}",
                                req.dimension_name
                            ),
                        ));
                    }
                }
                DimensionRequirement::Optional => {}
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// Validates a line's analytical dimension tags purely from in-memory catalog
/// snapshots. Returns `Ok(())` when valid or `Err(errors)` listing every
/// refusal.
pub fn validate_line_dimensions_pure(
    dimensions: &[Dimension],
    values: &[DimensionValue],
    rules: &[DimensionRule],
    account_code: &str,
    account_type: AccountType,
    tags: &[LineDimensionTag],
) -> std::result::Result<(), Vec<FieldError>> {
    let index = CatalogIndex::new(dimensions, values, rules);
    let requirements = index.requirements_for(account_code, account_type);
    index.validate_line(account_code, &requirements, tags)
}

/// Validates every line in a batch using one shared catalog index and cached
/// per-account rule evaluation.
pub(super) fn validate_tagged_lines_pure(
    dimensions: &[Dimension],
    values: &[DimensionValue],
    rules: &[DimensionRule],
    lines: &[super::TaggedLine<'_>],
) -> Vec<FieldError> {
    let index = CatalogIndex::new(dimensions, values, rules);
    let mut cached: HashMap<(&str, AccountType), Vec<AccountDimensionRequirement>> = HashMap::new();
    let mut errors = Vec::new();
    for (pos, line) in lines.iter().enumerate() {
        let requirements = cached
            .entry((line.account_code, line.account_type))
            .or_insert_with(|| index.requirements_for(line.account_code, line.account_type));
        if let Err(found) = index.validate_line(line.account_code, requirements, line.tags) {
            errors.extend(found.into_iter().map(|error| error.on_line(pos + 1)));
        }
    }
    errors
}

pub(crate) async fn evaluate_for_account_on(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    account_code: &str,
    account_type: AccountType,
) -> Result<Vec<AccountDimensionRequirement>> {
    let dimensions = store::list_dimensions(client, tenant, company_id, true).await?;
    let rules = store::list_rules(client, tenant, company_id, None).await?;
    Ok(evaluate_account_rules(
        &dimensions,
        &rules,
        account_code,
        account_type,
    ))
}

pub(crate) async fn validate_line_dimensions_on(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    account: &Account,
    tags: &[LineDimensionTag],
) -> Result<()> {
    let dimensions = store::list_dimensions(client, tenant, company_id, false).await?;
    let rules = store::list_rules(client, tenant, company_id, None).await?;
    // Short-circuit: if there are no active dimensions and no tags were passed, nothing to check.
    if tags.is_empty() && !dimensions.iter().any(|d| d.is_active) {
        return Ok(());
    }
    let value_ids = tags.iter().map(|tag| tag.value_id).collect::<Vec<_>>();
    let values = store::list_values_by_ids(client, tenant, company_id, &value_ids).await?;
    validate_line_dimensions_pure(
        &dimensions,
        &values,
        &rules,
        &account.code,
        account.account_type,
        tags,
    )
    .map_err(LedgerError::Invalid)
}
