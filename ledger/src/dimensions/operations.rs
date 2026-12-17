//! Reviewed agent and HTTP operations for analytical dimensions, dimension
//! values, and account-range/account-kind rules (`finance.ledger.dimension.*`).
use super::{
    self as dim, store, AccountType, DimensionChange, DimensionRequirement, DimensionRuleChange,
    DimensionRuleTarget, DimensionValueChange, LineDimensionTag, NewDimension, NewDimensionRule,
    NewDimensionValue, DEFAULT_RULE_PRIORITY,
};
use crate::{
    accounts,
    agent_operations::{authorize_on, fence, invalid},
    join, FieldError, Ledger, LedgerError, Result, MANAGE_DIMENSIONS, MODULE, VIEW,
};
use bilibi_agent_api::{
    CreatedRecord, OperationClient, OperationFuture, ReadHandler, WriteHandler,
};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

fn id(input: &Value, field: &str) -> Result<i64> {
    input[field]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or(LedgerError::InvalidOption)
}
fn text<'a>(input: &'a Value, field: &str) -> Result<&'a str> {
    input[field].as_str().ok_or(LedgerError::InvalidOption)
}
fn opt_text(input: &Value, field: &str) -> Option<String> {
    input[field].as_str().map(str::to_owned)
}

fn opt_description_change(input: &Value) -> Result<Option<Option<String>>> {
    if input["clear_description"].as_bool() == Some(true) {
        if input.get("description").is_some_and(|v| !v.is_null()) {
            return Err(LedgerError::Invalid(vec![FieldError::new(
                "description",
                "cannot be set with clear_description",
            )]));
        }
        Ok(Some(None))
    } else {
        Ok(input
            .get("description")
            .and_then(Value::as_str)
            .map(|s| Some(s.to_owned())))
    }
}

fn parse_rule_target(input: &Value) -> Result<DimensionRuleTarget> {
    let kind = input.get("account_kind").and_then(Value::as_str);
    let from = input.get("account_code_from").and_then(Value::as_str);
    let to = input.get("account_code_to").and_then(Value::as_str);
    match (kind, from, to) {
        (Some(k), None, None) => {
            let account_kind = AccountType::parse(k).ok_or_else(|| {
                LedgerError::Invalid(vec![FieldError::new(
                    "account_kind",
                    "must be one of asset, liability, equity, income, or expense",
                )])
            })?;
            Ok(DimensionRuleTarget::AccountKind { account_kind })
        }
        (None, Some(f), Some(t)) => Ok(DimensionRuleTarget::AccountCodeRange {
            account_code_from: f.to_owned(),
            account_code_to: t.to_owned(),
        }),
        (Some(_), _, _) => Err(LedgerError::Invalid(vec![FieldError::new(
            "account_kind",
            "cannot be set together with an account code range",
        )])),
        (None, Some(_), None) => Err(LedgerError::Invalid(vec![FieldError::new(
            "account_code_to",
            "can't be blank",
        )])),
        (None, None, Some(_)) => Err(LedgerError::Invalid(vec![FieldError::new(
            "account_code_from",
            "can't be blank",
        )])),
        (None, None, None) => Err(LedgerError::Invalid(vec![FieldError::new(
            "base",
            "set either account_kind or both account_code_from and account_code_to",
        )])),
    }
}

fn parse_requirement(input: &Value) -> Result<DimensionRequirement> {
    DimensionRequirement::parse(text(input, "requirement")?).ok_or_else(|| {
        LedgerError::Invalid(vec![FieldError::new(
            "requirement",
            "must be required, optional, or forbidden",
        )])
    })
}

fn parse_priority(input: &Value) -> Result<Option<i32>> {
    match input.get("priority") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| {
                LedgerError::Invalid(vec![FieldError::new(
                    "priority",
                    "must be a whole number between 1 and 10000",
                )])
            }),
    }
}

fn new_dimension(input: &Value) -> Result<NewDimension> {
    Ok(NewDimension {
        code: text(input, "code")?.into(),
        name: text(input, "name")?.into(),
        description: opt_text(input, "description"),
        is_active: input["is_active"].as_bool().unwrap_or(true),
    })
}

fn dimension_change(input: &Value) -> Result<DimensionChange> {
    Ok(DimensionChange {
        name: opt_text(input, "name"),
        description: opt_description_change(input)?,
        is_active: input["is_active"].as_bool(),
    })
}

fn new_value(input: &Value) -> Result<NewDimensionValue> {
    Ok(NewDimensionValue {
        dimension_id: id(input, "dimension_id")?,
        code: text(input, "code")?.into(),
        name: text(input, "name")?.into(),
        description: opt_text(input, "description"),
        is_active: input["is_active"].as_bool().unwrap_or(true),
    })
}

fn value_change(input: &Value) -> Result<DimensionValueChange> {
    Ok(DimensionValueChange {
        name: opt_text(input, "name"),
        description: opt_description_change(input)?,
        is_active: input["is_active"].as_bool(),
    })
}

fn new_rule(input: &Value) -> Result<NewDimensionRule> {
    Ok(NewDimensionRule {
        dimension_id: id(input, "dimension_id")?,
        target: parse_rule_target(input)?,
        requirement: parse_requirement(input)?,
        priority: parse_priority(input)?.unwrap_or(DEFAULT_RULE_PRIORITY),
    })
}

fn rule_change(input: &Value) -> Result<DimensionRuleChange> {
    let has_target = input.get("account_kind").is_some_and(|v| !v.is_null())
        || input.get("account_code_from").is_some_and(|v| !v.is_null())
        || input.get("account_code_to").is_some_and(|v| !v.is_null());
    let target = if has_target {
        Some(parse_rule_target(input)?)
    } else {
        None
    };
    let requirement = match input.get("requirement") {
        None | Some(Value::Null) => None,
        Some(_) => Some(parse_requirement(input)?),
    };
    Ok(DimensionRuleChange {
        target,
        requirement,
        priority: parse_priority(input)?,
    })
}

fn parse_tags(input: &Value) -> Result<Option<Vec<LineDimensionTag>>> {
    let Some(raw) = input.get("tags") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let arr = raw.as_array().ok_or(LedgerError::InvalidOption)?;
    let mut tags = Vec::with_capacity(arr.len());
    for item in arr {
        tags.push(LineDimensionTag {
            dimension_id: id(item, "dimension_id")?,
            value_id: id(item, "value_id")?,
        });
    }
    Ok(Some(tags))
}

#[derive(Clone, Copy)]
pub(super) enum Write {
    CreateDimension,
    UpdateDimension,
    CreateValue,
    UpdateValue,
    CreateRule,
    UpdateRule,
    DeleteRule,
}

impl Write {
    fn consequence(self) -> &'static str {
        match self {
            Self::CreateDimension => {
                "Create a company analytical dimension; its code is permanent and it is never deleted."
            }
            Self::UpdateDimension => {
                "Change the analytical dimension's label, description or active state; its code and historical references remain intact."
            }
            Self::CreateValue => {
                "Add a permanent code value under this analytical dimension."
            }
            Self::UpdateValue => {
                "Change the dimension value's label, description or active state. Values are never deleted. Deactivating a value stops it being chosen on a new posting. A reversal keeps a value that was active when the original line posted."
            }
            Self::CreateRule => {
                "Add an account-type or account-code-range rule marking this dimension required, optional or forbidden. The rule is checked when a line posts."
            }
            Self::UpdateRule => {
                "Change this dimension rule's target, requirement or priority. The rule is checked when a line posts."
            }
            Self::DeleteRule => {
                "Remove this dimension rule. An account with no matching rule is optional when a line posts."
            }
        }
    }

    async fn review(
        self,
        client: &dyn OperationClient,
        scope: &Scope,
        input: &Value,
    ) -> Result<Value> {
        let company = crate::company_input::ledger_target(scope, input)?;
        authorize_on(client, scope, company, MANAGE_DIMENSIONS).await?;
        let row = client
            .query_opt(
                "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE NOWAIT",
                &[&scope.tenant(), &company],
            )
            .await?
            .ok_or(LedgerError::CompanyNotFound)?;
        if row.get::<_, String>(0) == "archived" {
            return Err(LedgerError::CompanyArchived);
        }
        let tenant = scope.tenant();
        let changes = match self {
            Self::CreateDimension => {
                let valid =
                    dim::validate_new_dimension(client, tenant, company, &new_dimension(input)?)
                        .await?
                        .map_err(LedgerError::Invalid)?;
                json!({
                    "before": Value::Null,
                    "after": {
                        "company_id": company,
                        "code": valid.code,
                        "name": valid.name,
                        "description": valid.description,
                        "is_active": valid.is_active,
                    }
                })
            }
            Self::UpdateDimension => {
                let dim_id = id(input, "dimension_id")?;
                let current = dim::find_dimension(client, tenant, company, dim_id)
                    .await?
                    .ok_or(LedgerError::DimensionNotFound)?;
                let valid = dim::validate_dimension_change(&current, &dimension_change(input)?)
                    .map_err(LedgerError::Invalid)?;
                json!({
                    "before": current,
                    "after": {
                        "id": current.id,
                        "code": current.code,
                        "name": valid.name,
                        "description": valid.description,
                        "is_active": valid.is_active,
                    }
                })
            }
            Self::CreateValue => {
                let valid = dim::validate_new_value(client, tenant, company, &new_value(input)?)
                    .await?
                    .map_err(LedgerError::Invalid)?;
                json!({
                    "before": Value::Null,
                    "after": {
                        "company_id": company,
                        "dimension_id": valid.dimension_id,
                        "code": valid.code,
                        "name": valid.name,
                        "description": valid.description,
                        "is_active": valid.is_active,
                    }
                })
            }
            Self::UpdateValue => {
                let value_id = id(input, "value_id")?;
                let current = dim::find_value(client, tenant, company, value_id)
                    .await?
                    .ok_or(LedgerError::DimensionValueNotFound)?;
                let valid = dim::validate_value_change(&current, &value_change(input)?)
                    .map_err(LedgerError::Invalid)?;
                json!({
                    "before": current,
                    "after": {
                        "id": current.id,
                        "dimension_id": current.dimension_id,
                        "code": current.code,
                        "name": valid.name,
                        "description": valid.description,
                        "is_active": valid.is_active,
                    }
                })
            }
            Self::CreateRule => {
                let valid = dim::validate_new_rule(client, tenant, company, &new_rule(input)?)
                    .await?
                    .map_err(LedgerError::Invalid)?;
                json!({
                    "before": Value::Null,
                    "after": {
                        "company_id": company,
                        "dimension_id": valid.dimension_id,
                        "account_kind": valid.account_kind,
                        "account_code_from": valid.account_code_from,
                        "account_code_to": valid.account_code_to,
                        "requirement": valid.requirement,
                        "priority": valid.priority,
                    }
                })
            }
            Self::UpdateRule => {
                let rule_id = id(input, "rule_id")?;
                let current = dim::find_rule(client, tenant, company, rule_id)
                    .await?
                    .ok_or(LedgerError::DimensionRuleNotFound)?;
                let valid = dim::validate_rule_change(
                    client,
                    tenant,
                    company,
                    &current,
                    &rule_change(input)?,
                )
                .await?
                .map_err(LedgerError::Invalid)?;
                json!({
                    "before": current,
                    "after": {
                        "id": current.id,
                        "dimension_id": current.dimension_id,
                        "account_kind": valid.account_kind,
                        "account_code_from": valid.account_code_from,
                        "account_code_to": valid.account_code_to,
                        "requirement": valid.requirement,
                        "priority": valid.priority,
                    }
                })
            }
            Self::DeleteRule => {
                let rule_id = id(input, "rule_id")?;
                let current = dim::find_rule(client, tenant, company, rule_id)
                    .await?
                    .ok_or(LedgerError::DimensionRuleNotFound)?;
                json!({
                    "before": current,
                    "after": Value::Null,
                })
            }
        };
        Ok(json!({
            "action": self.consequence(),
            "company_id": company,
            "changes": changes,
        }))
    }
}

impl WriteHandler for Write {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        let kind = match self {
            Self::CreateDimension => "finance.ledger.dimension",
            Self::CreateValue => "finance.ledger.dimension_value",
            Self::CreateRule => "finance.ledger.dimension_rule",
            _ => return None,
        };
        Some(CreatedRecord {
            kind,
            id_pointer: "/record/id",
        })
    }
    fn in_import_picker(&self) -> bool {
        false
    }

    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let review = self.review(client, scope, input).await.map_err(invalid)?;
            fence(
                client,
                &json!({"action": self.consequence(), "input": input, "review": review}),
                false,
            )
            .await?;
            Ok(review.into())
        })
    }

    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = crate::company_input::ledger_target(scope, input).map_err(invalid)?;
            join(tx, scope, company, MANAGE_DIMENSIONS)
                .await
                .map_err(invalid)?;
            let review = self.review(tx.sql(), scope, input).await.map_err(invalid)?;
            fence(
                tx.sql(),
                &json!({"action": self.consequence(), "input": input, "review": review}),
                true,
            )
            .await?;
            let record = match self {
                Self::CreateDimension => json!(Ledger::create_dimension_on(
                    tx,
                    scope,
                    company,
                    &new_dimension(input).map_err(invalid)?,
                )
                .await
                .map_err(invalid)?),
                Self::UpdateDimension => json!(Ledger::update_dimension_on(
                    tx,
                    scope,
                    company,
                    id(input, "dimension_id").map_err(invalid)?,
                    &dimension_change(input).map_err(invalid)?,
                )
                .await
                .map_err(invalid)?),
                Self::CreateValue => json!(Ledger::create_dimension_value_on(
                    tx,
                    scope,
                    company,
                    &new_value(input).map_err(invalid)?,
                )
                .await
                .map_err(invalid)?),
                Self::UpdateValue => json!(Ledger::update_dimension_value_on(
                    tx,
                    scope,
                    company,
                    id(input, "value_id").map_err(invalid)?,
                    &value_change(input).map_err(invalid)?,
                )
                .await
                .map_err(invalid)?),
                Self::CreateRule => json!(Ledger::create_dimension_rule_on(
                    tx,
                    scope,
                    company,
                    &new_rule(input).map_err(invalid)?,
                )
                .await
                .map_err(invalid)?),
                Self::UpdateRule => json!(Ledger::update_dimension_rule_on(
                    tx,
                    scope,
                    company,
                    id(input, "rule_id").map_err(invalid)?,
                    &rule_change(input).map_err(invalid)?,
                )
                .await
                .map_err(invalid)?),
                Self::DeleteRule => json!(Ledger::delete_dimension_rule_on(
                    tx,
                    scope,
                    company,
                    id(input, "rule_id").map_err(invalid)?,
                )
                .await
                .map_err(invalid)?),
            };
            Ok(json!({"record": record, "path": Value::Null}).into())
        })
    }
}

#[derive(Clone, Copy)]
pub(super) enum Read {
    ListDimensions,
    GetDimension,
    ListValues,
    ListRules,
    Evaluate,
}

impl ReadHandler for Read {
    fn owner(&self) -> &'static str {
        MODULE
    }

    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = crate::company_input::ledger_target(scope, input).map_err(invalid)?;
            authorize_on(client, scope, company, VIEW)
                .await
                .map_err(invalid)?;
            let tenant = scope.tenant();
            let result = match self {
                Self::ListDimensions => {
                    let active_only = input["active_only"].as_bool().unwrap_or(false);
                    let records =
                        store::list_dimension_summaries(client, tenant, company, active_only)
                            .await
                            .map_err(invalid)?;
                    json!({"records": records})
                }
                Self::GetDimension => {
                    let dim_id = id(input, "dimension_id").map_err(invalid)?;
                    let dimension = dim::find_dimension(client, tenant, company, dim_id)
                        .await
                        .map_err(invalid)?
                        .ok_or(LedgerError::DimensionNotFound)
                        .map_err(invalid)?;
                    let values = dim::list_values(client, tenant, company, dim_id, false)
                        .await
                        .map_err(invalid)?;
                    let rules = dim::list_rules(client, tenant, company, Some(dim_id))
                        .await
                        .map_err(invalid)?;
                    json!({
                        "dimension": dimension,
                        "values": values,
                        "rules": rules,
                    })
                }
                Self::ListValues => {
                    let dim_id = id(input, "dimension_id").map_err(invalid)?;
                    if dim::find_dimension(client, tenant, company, dim_id)
                        .await
                        .map_err(invalid)?
                        .is_none()
                    {
                        return Err(invalid(LedgerError::DimensionNotFound));
                    }
                    let active_only = input["active_only"].as_bool().unwrap_or(false);
                    let records = dim::list_values(client, tenant, company, dim_id, active_only)
                        .await
                        .map_err(invalid)?;
                    json!({"records": records})
                }
                Self::ListRules => {
                    let dim_id = match input.get("dimension_id") {
                        None | Some(Value::Null) => None,
                        Some(_) => Some(id(input, "dimension_id").map_err(invalid)?),
                    };
                    if let Some(d) = dim_id {
                        if dim::find_dimension(client, tenant, company, d)
                            .await
                            .map_err(invalid)?
                            .is_none()
                        {
                            return Err(invalid(LedgerError::DimensionNotFound));
                        }
                    }
                    let records = dim::list_rules(client, tenant, company, dim_id)
                        .await
                        .map_err(invalid)?;
                    json!({"records": records})
                }
                Self::Evaluate => {
                    let (account_id, account_code, account_type) =
                        if input.get("account_id").is_some_and(|v| !v.is_null()) {
                            let acc_id = id(input, "account_id").map_err(invalid)?;
                            let acc = accounts::find(client, tenant, company, acc_id)
                                .await
                                .map_err(|e| invalid(LedgerError::Failed(e)))?
                                .ok_or(LedgerError::AccountNotFound)
                                .map_err(invalid)?;
                            (Some(acc.id), acc.code, acc.account_type)
                        } else {
                            let code = text(input, "account_code")
                                .map_err(invalid)?
                                .trim()
                                .to_owned();
                            if code.is_empty() {
                                return Err(invalid(LedgerError::Invalid(vec![FieldError::new(
                                    "account_code",
                                    "can't be blank",
                                )])));
                            }
                            let kind =
                                AccountType::parse(text(input, "account_type").map_err(invalid)?)
                                    .ok_or_else(|| {
                                    invalid(LedgerError::Invalid(vec![FieldError::new(
                                    "account_type",
                                    "must be one of asset, liability, equity, income, or expense",
                                )]))
                                })?;
                            (None, code, kind)
                        };
                    let requirements = dim::evaluate_for_account_on(
                        client,
                        tenant,
                        company,
                        &account_code,
                        account_type,
                    )
                    .await
                    .map_err(invalid)?;
                    let validation = if let Some(tags) = parse_tags(input).map_err(invalid)? {
                        let dimensions = store::list_dimensions(client, tenant, company, false)
                            .await
                            .map_err(invalid)?;
                        let value_ids = tags.iter().map(|tag| tag.value_id).collect::<Vec<_>>();
                        let values = store::list_values_by_ids(client, tenant, company, &value_ids)
                            .await
                            .map_err(invalid)?;
                        let rules = store::list_rules(client, tenant, company, None)
                            .await
                            .map_err(invalid)?;
                        match dim::validate_line_dimensions_pure(
                            &dimensions,
                            &values,
                            &rules,
                            &account_code,
                            account_type,
                            &tags,
                        ) {
                            Ok(()) => json!({"valid": true, "errors": []}),
                            Err(errors) => json!({
                                "valid": false,
                                "errors": errors.iter().map(|e| e.message.as_str()).collect::<Vec<_>>(),
                            }),
                        }
                    } else {
                        Value::Null
                    };
                    json!({
                        "account_id": account_id,
                        "account_code": account_code,
                        "account_type": account_type,
                        "requirements": requirements,
                        "validation": validation,
                    })
                }
            };
            Ok(result.into())
        })
    }
}
