//! Validation for analytical dimensions, dimension values, and account rules.
use super::{
    store, Dimension, DimensionChange, DimensionRequirement, DimensionRule, DimensionRuleChange,
    DimensionRuleTarget, DimensionValue, DimensionValueChange, NewDimension, NewDimensionRule,
    NewDimensionValue,
};
use crate::{AccountType, FieldError, Result};
use bilibi_agent_api::OperationClient;

const DIM_CODE_MAX: usize = 32;
const DIM_NAME_MAX: usize = 100;
const VAL_CODE_MAX: usize = 50;
const VAL_NAME_MAX: usize = 150;
const ACCOUNT_CODE_MAX: usize = 50;
const DESCRIPTION_MAX: usize = 500;
const PRIORITY_MIN: i32 = 1;
const PRIORITY_MAX: i32 = 10_000;

pub(crate) struct ValidDimension {
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
}

pub(crate) struct ValidDimensionChange {
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
}

pub(crate) struct ValidDimensionValue {
    pub dimension_id: i64,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
}

pub(crate) struct ValidDimensionValueChange {
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
}

pub(crate) struct ValidDimensionRule {
    pub dimension_id: i64,
    pub account_kind: Option<AccountType>,
    pub account_code_from: Option<String>,
    pub account_code_to: Option<String>,
    pub requirement: DimensionRequirement,
    pub priority: i32,
}

pub(crate) struct ValidDimensionRuleChange {
    pub account_kind: Option<AccountType>,
    pub account_code_from: Option<String>,
    pub account_code_to: Option<String>,
    pub requirement: DimensionRequirement,
    pub priority: i32,
}

fn clean_opt(
    value: Option<&str>,
    field: &'static str,
    max: usize,
    errors: &mut Vec<FieldError>,
) -> Option<String> {
    let trimmed = value.map(str::trim).filter(|s| !s.is_empty())?;
    if trimmed.chars().count() > max {
        errors.push(FieldError::new(
            field,
            format!("should be at most {max} character(s)"),
        ));
    }
    Some(trimmed.to_owned())
}

fn clean_name(raw: &str, max: usize, errors: &mut Vec<FieldError>) -> String {
    let name = raw.trim().to_owned();
    if name.is_empty() {
        errors.push(FieldError::new("name", "can't be blank"));
    } else if name.chars().count() > max {
        errors.push(FieldError::new(
            "name",
            format!("should be at most {max} character(s)"),
        ));
    }
    name
}

fn valid_dimension_code(raw: &str) -> std::result::Result<String, FieldError> {
    let code = raw.trim().to_ascii_lowercase();
    if code.is_empty() {
        return Err(FieldError::new("code", "can't be blank"));
    }
    let bytes = code.as_bytes();
    let ok = code.len() <= DIM_CODE_MAX
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
    if !ok {
        return Err(FieldError::new(
            "code",
            "must start with a lowercase letter and use only lowercase letters, digits, hyphens and underscores (at most 32 characters)",
        ));
    }
    Ok(code)
}

fn valid_value_code(raw: &str) -> std::result::Result<String, FieldError> {
    let code = raw.trim().to_owned();
    if code.is_empty() {
        return Err(FieldError::new("code", "can't be blank"));
    }
    let bytes = code.as_bytes();
    let ok = code.len() <= VAL_CODE_MAX
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    if !ok {
        return Err(FieldError::new(
            "code",
            "must start with a letter or digit and use only letters, digits, periods, hyphens and underscores (at most 50 characters)",
        ));
    }
    Ok(code)
}

pub(crate) async fn validate_new_dimension(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    new: &NewDimension,
) -> Result<std::result::Result<ValidDimension, Vec<FieldError>>> {
    let mut errors = Vec::new();
    let code = match valid_dimension_code(&new.code) {
        Ok(code) => {
            if store::find_dimension_by_code(client, tenant, company_id, &code)
                .await?
                .is_some()
            {
                errors.push(FieldError::new("code", "has already been taken"));
            }
            code
        }
        Err(error) => {
            errors.push(error);
            String::new()
        }
    };
    let name = clean_name(&new.name, DIM_NAME_MAX, &mut errors);
    let description = clean_opt(
        new.description.as_deref(),
        "description",
        DESCRIPTION_MAX,
        &mut errors,
    );
    Ok(if errors.is_empty() {
        Ok(ValidDimension {
            code,
            name,
            description,
            is_active: new.is_active,
        })
    } else {
        Err(errors)
    })
}

pub(crate) fn validate_dimension_change(
    current: &Dimension,
    change: &DimensionChange,
) -> std::result::Result<ValidDimensionChange, Vec<FieldError>> {
    let mut errors = Vec::new();
    let name = match &change.name {
        Some(raw) => clean_name(raw, DIM_NAME_MAX, &mut errors),
        None => current.name.clone(),
    };
    let description = match &change.description {
        Some(Some(raw)) => clean_opt(
            Some(raw.as_str()),
            "description",
            DESCRIPTION_MAX,
            &mut errors,
        ),
        Some(None) => None,
        None => current.description.clone(),
    };
    let is_active = change.is_active.unwrap_or(current.is_active);
    if !errors.is_empty() {
        return Err(errors);
    }
    if name == current.name && description == current.description && is_active == current.is_active
    {
        return Err(vec![FieldError::new("base", "no changes were requested")]);
    }
    Ok(ValidDimensionChange {
        name,
        description,
        is_active,
    })
}

pub(crate) async fn validate_new_value(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    new: &NewDimensionValue,
) -> Result<std::result::Result<ValidDimensionValue, Vec<FieldError>>> {
    let mut errors = Vec::new();
    let dimension = store::find_dimension(client, tenant, company_id, new.dimension_id).await?;
    match dimension {
        None => errors.push(FieldError::new("dimension_id", "was not found")),
        Some(ref dim) if !dim.is_active => {
            errors.push(FieldError::new("dimension_id", "is inactive"));
        }
        Some(_) => {}
    }
    let code = match valid_value_code(&new.code) {
        Ok(code) => {
            if dimension.is_some()
                && store::find_value_by_code_ci(client, tenant, company_id, new.dimension_id, &code)
                    .await?
                    .is_some()
            {
                errors.push(FieldError::new("code", "has already been taken"));
            }
            code
        }
        Err(error) => {
            errors.push(error);
            String::new()
        }
    };
    let name = clean_name(&new.name, VAL_NAME_MAX, &mut errors);
    let description = clean_opt(
        new.description.as_deref(),
        "description",
        DESCRIPTION_MAX,
        &mut errors,
    );
    Ok(if errors.is_empty() {
        Ok(ValidDimensionValue {
            dimension_id: new.dimension_id,
            code,
            name,
            description,
            is_active: new.is_active,
        })
    } else {
        Err(errors)
    })
}

pub(crate) fn validate_value_change(
    current: &DimensionValue,
    change: &DimensionValueChange,
) -> std::result::Result<ValidDimensionValueChange, Vec<FieldError>> {
    let mut errors = Vec::new();
    let name = match &change.name {
        Some(raw) => clean_name(raw, VAL_NAME_MAX, &mut errors),
        None => current.name.clone(),
    };
    let description = match &change.description {
        Some(Some(raw)) => clean_opt(
            Some(raw.as_str()),
            "description",
            DESCRIPTION_MAX,
            &mut errors,
        ),
        Some(None) => None,
        None => current.description.clone(),
    };
    let is_active = change.is_active.unwrap_or(current.is_active);
    if !errors.is_empty() {
        return Err(errors);
    }
    if name == current.name && description == current.description && is_active == current.is_active
    {
        return Err(vec![FieldError::new("base", "no changes were requested")]);
    }
    Ok(ValidDimensionValueChange {
        name,
        description,
        is_active,
    })
}

fn validate_priority(priority: i32, errors: &mut Vec<FieldError>) {
    if !(PRIORITY_MIN..=PRIORITY_MAX).contains(&priority) {
        errors.push(FieldError::new(
            "priority",
            format!("must be between {PRIORITY_MIN} and {PRIORITY_MAX}"),
        ));
    }
}

fn validate_target(
    target: &DimensionRuleTarget,
    errors: &mut Vec<FieldError>,
) -> (Option<AccountType>, Option<String>, Option<String>) {
    match target {
        DimensionRuleTarget::AccountKind { account_kind } => (Some(*account_kind), None, None),
        DimensionRuleTarget::AccountCodeRange {
            account_code_from,
            account_code_to,
        } => {
            let from = account_code_from.trim().to_owned();
            let to = account_code_to.trim().to_owned();
            if from.is_empty() {
                errors.push(FieldError::new("account_code_from", "can't be blank"));
            } else if from.chars().count() > ACCOUNT_CODE_MAX {
                errors.push(FieldError::new(
                    "account_code_from",
                    format!("should be at most {ACCOUNT_CODE_MAX} character(s)"),
                ));
            }
            if to.is_empty() {
                errors.push(FieldError::new("account_code_to", "can't be blank"));
            } else if to.chars().count() > ACCOUNT_CODE_MAX {
                errors.push(FieldError::new(
                    "account_code_to",
                    format!("should be at most {ACCOUNT_CODE_MAX} character(s)"),
                ));
            }
            if !from.is_empty() && !to.is_empty() && from.as_str() > to.as_str() {
                errors.push(FieldError::new(
                    "account_code_to",
                    "must be greater than or equal to the starting account code",
                ));
            }
            (None, Some(from), Some(to))
        }
    }
}

fn check_rule_conflicts(
    existing: &[DimensionRule],
    skip_id: Option<i64>,
    account_kind: Option<AccountType>,
    from: Option<&str>,
    to: Option<&str>,
    errors: &mut Vec<FieldError>,
) {
    for rule in existing {
        if Some(rule.id) == skip_id {
            continue;
        }
        if let Some(kind) = account_kind {
            if rule.account_kind == Some(kind) {
                errors.push(FieldError::new(
                    "account_kind",
                    format!(
                        "already has a rule for {} accounts in this dimension",
                        kind.as_str()
                    ),
                ));
                return;
            }
        } else if let (Some(new_from), Some(new_to), Some(old_from), Some(old_to)) = (
            from,
            to,
            rule.account_code_from.as_deref(),
            rule.account_code_to.as_deref(),
        ) {
            if old_from <= new_to && new_from <= old_to {
                errors.push(FieldError::new(
                    "account_code_from",
                    format!("overlaps existing range {old_from} to {old_to}"),
                ));
                return;
            }
        }
    }
}

pub(crate) async fn validate_new_rule(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    new: &NewDimensionRule,
) -> Result<std::result::Result<ValidDimensionRule, Vec<FieldError>>> {
    let mut errors = Vec::new();
    let dimension = store::find_dimension(client, tenant, company_id, new.dimension_id).await?;
    match dimension {
        None => errors.push(FieldError::new("dimension_id", "was not found")),
        Some(ref dim) if !dim.is_active => {
            errors.push(FieldError::new("dimension_id", "is inactive"));
        }
        Some(_) => {}
    }
    let (account_kind, account_code_from, account_code_to) =
        validate_target(&new.target, &mut errors);
    validate_priority(new.priority, &mut errors);
    if errors.is_empty() {
        let existing =
            store::list_rules(client, tenant, company_id, Some(new.dimension_id)).await?;
        check_rule_conflicts(
            &existing,
            None,
            account_kind,
            account_code_from.as_deref(),
            account_code_to.as_deref(),
            &mut errors,
        );
    }
    Ok(if errors.is_empty() {
        Ok(ValidDimensionRule {
            dimension_id: new.dimension_id,
            account_kind,
            account_code_from,
            account_code_to,
            requirement: new.requirement,
            priority: new.priority,
        })
    } else {
        Err(errors)
    })
}

pub(crate) async fn validate_rule_change(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    current: &DimensionRule,
    change: &DimensionRuleChange,
) -> Result<std::result::Result<ValidDimensionRuleChange, Vec<FieldError>>> {
    let mut errors = Vec::new();
    let target = change.target.clone().unwrap_or_else(|| current.target());
    let (account_kind, account_code_from, account_code_to) = validate_target(&target, &mut errors);
    let requirement = change.requirement.unwrap_or(current.requirement);
    let priority = change.priority.unwrap_or(current.priority);
    validate_priority(priority, &mut errors);
    if errors.is_empty() {
        if account_kind == current.account_kind
            && account_code_from == current.account_code_from
            && account_code_to == current.account_code_to
            && requirement == current.requirement
            && priority == current.priority
        {
            errors.push(FieldError::new("base", "no changes were requested"));
        } else {
            let existing =
                store::list_rules(client, tenant, company_id, Some(current.dimension_id)).await?;
            check_rule_conflicts(
                &existing,
                Some(current.id),
                account_kind,
                account_code_from.as_deref(),
                account_code_to.as_deref(),
                &mut errors,
            );
        }
    }
    Ok(if errors.is_empty() {
        Ok(ValidDimensionRuleChange {
            account_kind,
            account_code_from,
            account_code_to,
            requirement,
            priority,
        })
    } else {
        Err(errors)
    })
}
