//! Company-scoped analytical dimensions, dimension values, and account-range or
//! account-kind requirement rules (configuration catalog and rule evaluator).
//!
//! Dimensions (such as `cost_center`, `department`, or `project`) and their
//! values are permanent company configuration: codes never change and rows are
//! deactivated rather than deleted. Rules configure whether an active dimension
//! is `required`, `optional`, or `forbidden` for matching accounts (either by
//! `AccountType` or by an inclusive account code range). All three tables are
//! exported in [`crate::Ledger::evidence_page`], and
//! [`Ledger::validate_line_dimensions`] exposes a standalone catalog validator.
//!
//! Posting stores one value of each dimension on a journal line and on the
//! entry line it becomes. [`crate::entries`] checks the catalog in the same
//! transaction as the post. A reversal copies the stored tags and does not
//! re-check them.
mod assignments;
mod evaluator;
mod operations;
mod schemas;
mod slice;
mod store;
mod types;
mod validation;

pub(crate) use assignments::{
    enforce as enforce_line_dimensions, for_entries as entry_line_dimensions,
    for_journals as journal_line_dimensions, insert_entry_lines, insert_journal_lines, tags_of,
    TaggedLine,
};
pub use evaluator::{
    evaluate_account_rules, parse_dimension_tags, validate_line_dimensions_pure,
    AccountDimensionRequirement, LineDimensionTag,
};
pub(crate) use evaluator::{evaluate_for_account_on, validate_line_dimensions_on};
pub use schemas::with_dimensions;
pub(crate) use slice::{
    entries_of as entries_by_dimension, trial_balance_of as trial_balance_by_dimension,
    ResolvedSlice,
};
pub use slice::{
    DimensionAccountTotal, DimensionColumn, DimensionRef, DimensionSlice, DimensionTotals,
    DimensionTrialBalance, DimensionTrialRow, DimensionView, SliceSummary, TrialFigures, ValueRef,
    ViewSummary, MAX_SLICE_VALUES, NO_VALUE,
};
pub(crate) use store::{
    find_dimension, find_dimension_by_code, find_rule, find_value, list_dimensions, list_rules,
    list_values,
};
pub use types::{
    Dimension, DimensionChange, DimensionRequirement, DimensionRule, DimensionRuleChange,
    DimensionRuleTarget, DimensionSummary, DimensionValue, DimensionValueChange,
    LineDimensionAssignment, NewDimension, NewDimensionRule, NewDimensionValue,
    DEFAULT_RULE_PRIORITY,
};
pub(crate) use validation::{
    validate_dimension_change, validate_new_dimension, validate_new_rule, validate_new_value,
    validate_rule_change, validate_value_change,
};
use validation::{
    ValidDimension, ValidDimensionChange, ValidDimensionRule, ValidDimensionRuleChange,
    ValidDimensionValue, ValidDimensionValueChange,
};

use crate::{
    accounts, agent_operations, join, people, AccountType, Ledger, LedgerError, Result,
    MANAGE_DIMENSIONS, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Db, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

fn dimension_change(id: i64, old: Value, new: Value) -> Change {
    Change {
        kind: "finance.ledger.dimension".into(),
        id,
        old,
        new,
    }
}

fn value_change(id: i64, old: Value, new: Value) -> Change {
    Change {
        kind: "finance.ledger.dimension_value".into(),
        id,
        old,
        new,
    }
}

fn rule_change(id: i64, old: Value, new: Value) -> Change {
    Change {
        kind: "finance.ledger.dimension_rule".into(),
        id,
        old,
        new,
    }
}

impl Ledger {
    /// Lists the company's analytical dimensions in code order (`finance.ledger.view`).
    pub async fn list_dimensions(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        active_only: bool,
    ) -> Result<Vec<Dimension>> {
        let client = db.get().await.map_err(Error::from)?;
        self.list_dimensions_on(&**client, scope, company_id, active_only)
            .await
    }

    /// Authorized [`Ledger::list_dimensions`] on the caller's connection.
    pub async fn list_dimensions_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        active_only: bool,
    ) -> Result<Vec<Dimension>> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        list_dimensions(client, scope.tenant(), company_id, active_only).await
    }

    /// Reads one analytical dimension of the company (`finance.ledger.view`).
    pub async fn get_dimension(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        dimension_id: i64,
    ) -> Result<Dimension> {
        let client = db.get().await.map_err(Error::from)?;
        agent_operations::authorize_on(&**client, scope, company_id, VIEW).await?;
        find_dimension(&**client, scope.tenant(), company_id, dimension_id)
            .await?
            .ok_or(LedgerError::DimensionNotFound)
    }

    /// Creates a company analytical dimension (`finance.ledger.dimensions.manage`).
    pub async fn create_dimension(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewDimension,
    ) -> Result<Dimension> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_DIMENSIONS],
                "finance.ledger.create_dimension",
            )
            .await?;
        let created = Self::create_dimension_on(&mut tx, scope, company_id, new).await?;
        tx.commit().await?;
        Ok(created)
    }

    pub(crate) async fn create_dimension_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewDimension,
    ) -> Result<Dimension> {
        join(tx, scope, company_id, MANAGE_DIMENSIONS).await?;
        let tenant = scope.tenant();
        let valid = validate_new_dimension(tx.sql(), tenant, company_id, new)
            .await?
            .map_err(LedgerError::Invalid)?;
        let (actor, impersonator) = people(scope);
        let created = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let row = store::insert_dimension(
                        sql,
                        tenant,
                        company_id,
                        actor,
                        impersonator,
                        &valid,
                    )
                    .await?;
                    let change = dimension_change(row.id, Value::Null, json!(&row));
                    Ok((row, vec![change]))
                })
            })
            .await?;
        Ok(created)
    }

    /// Updates a dimension's label, description, or active state
    /// (`finance.ledger.dimensions.manage`). Code never changes.
    pub async fn update_dimension(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        dimension_id: i64,
        change: &DimensionChange,
    ) -> Result<Dimension> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_DIMENSIONS],
                "finance.ledger.update_dimension",
            )
            .await?;
        let updated =
            Self::update_dimension_on(&mut tx, scope, company_id, dimension_id, change).await?;
        tx.commit().await?;
        Ok(updated)
    }

    pub(crate) async fn update_dimension_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        dimension_id: i64,
        change: &DimensionChange,
    ) -> Result<Dimension> {
        join(tx, scope, company_id, MANAGE_DIMENSIONS).await?;
        let tenant = scope.tenant();
        let current = find_dimension(tx.sql(), tenant, company_id, dimension_id)
            .await?
            .ok_or(LedgerError::DimensionNotFound)?;
        let valid = validate_dimension_change(&current, change).map_err(LedgerError::Invalid)?;
        let before = json!(&current);
        let updated = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let row =
                        store::update_dimension(sql, tenant, company_id, dimension_id, &valid)
                            .await?;
                    let audit = dimension_change(row.id, before, json!(&row));
                    Ok((row, vec![audit]))
                })
            })
            .await?;
        Ok(updated)
    }

    /// Deactivates a dimension (`finance.ledger.dimensions.manage`) without
    /// deleting its values or rules. A deactivated dimension is not offered
    /// on a new posting. A reversal keeps the values the original line stored.
    pub async fn deactivate_dimension(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        dimension_id: i64,
    ) -> Result<Dimension> {
        self.update_dimension(
            db,
            scope,
            company_id,
            dimension_id,
            &DimensionChange {
                is_active: Some(false),
                ..DimensionChange::default()
            },
        )
        .await
    }

    /// Lists values for one analytical dimension (`finance.ledger.view`).
    pub async fn list_dimension_values(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        dimension_id: i64,
        active_only: bool,
    ) -> Result<Vec<DimensionValue>> {
        let client = db.get().await.map_err(Error::from)?;
        self.list_dimension_values_on(&**client, scope, company_id, dimension_id, active_only)
            .await
    }

    /// Authorized [`Ledger::list_dimension_values`] on the caller's connection.
    pub async fn list_dimension_values_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        dimension_id: i64,
        active_only: bool,
    ) -> Result<Vec<DimensionValue>> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        if find_dimension(client, scope.tenant(), company_id, dimension_id)
            .await?
            .is_none()
        {
            return Err(LedgerError::DimensionNotFound);
        }
        list_values(
            client,
            scope.tenant(),
            company_id,
            dimension_id,
            active_only,
        )
        .await
    }

    /// Reads one dimension value (`finance.ledger.view`).
    pub async fn get_dimension_value(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        value_id: i64,
    ) -> Result<DimensionValue> {
        let client = db.get().await.map_err(Error::from)?;
        agent_operations::authorize_on(&**client, scope, company_id, VIEW).await?;
        find_value(&**client, scope.tenant(), company_id, value_id)
            .await?
            .ok_or(LedgerError::DimensionValueNotFound)
    }

    /// Creates a value under an active dimension (`finance.ledger.dimensions.manage`).
    pub async fn create_dimension_value(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewDimensionValue,
    ) -> Result<DimensionValue> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_DIMENSIONS],
                "finance.ledger.create_dimension_value",
            )
            .await?;
        let created = Self::create_dimension_value_on(&mut tx, scope, company_id, new).await?;
        tx.commit().await?;
        Ok(created)
    }

    pub(crate) async fn create_dimension_value_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewDimensionValue,
    ) -> Result<DimensionValue> {
        join(tx, scope, company_id, MANAGE_DIMENSIONS).await?;
        let tenant = scope.tenant();
        let valid = validate_new_value(tx.sql(), tenant, company_id, new)
            .await?
            .map_err(LedgerError::Invalid)?;
        let (actor, impersonator) = people(scope);
        let created = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let row =
                        store::insert_value(sql, tenant, company_id, actor, impersonator, &valid)
                            .await?;
                    let change = value_change(row.id, Value::Null, json!(&row));
                    Ok((row, vec![change]))
                })
            })
            .await?;
        Ok(created)
    }

    /// Updates a dimension value's label, description, or active state
    /// (`finance.ledger.dimensions.manage`). Code never changes.
    pub async fn update_dimension_value(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        value_id: i64,
        change: &DimensionValueChange,
    ) -> Result<DimensionValue> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_DIMENSIONS],
                "finance.ledger.update_dimension_value",
            )
            .await?;
        let updated =
            Self::update_dimension_value_on(&mut tx, scope, company_id, value_id, change).await?;
        tx.commit().await?;
        Ok(updated)
    }

    pub(crate) async fn update_dimension_value_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        value_id: i64,
        change: &DimensionValueChange,
    ) -> Result<DimensionValue> {
        join(tx, scope, company_id, MANAGE_DIMENSIONS).await?;
        let tenant = scope.tenant();
        let current = find_value(tx.sql(), tenant, company_id, value_id)
            .await?
            .ok_or(LedgerError::DimensionValueNotFound)?;
        let valid = validate_value_change(&current, change).map_err(LedgerError::Invalid)?;
        let before = json!(&current);
        let updated = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let row =
                        store::update_value(sql, tenant, company_id, value_id, &valid).await?;
                    let audit = value_change(row.id, before, json!(&row));
                    Ok((row, vec![audit]))
                })
            })
            .await?;
        Ok(updated)
    }

    /// Deactivates a dimension value (`finance.ledger.dimensions.manage`)
    /// without deleting the row. A deactivated value cannot be chosen on a
    /// new posting. A reversal keeps a value that was active when the
    /// original line posted.
    pub async fn deactivate_dimension_value(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        value_id: i64,
    ) -> Result<DimensionValue> {
        self.update_dimension_value(
            db,
            scope,
            company_id,
            value_id,
            &DimensionValueChange {
                is_active: Some(false),
                ..DimensionValueChange::default()
            },
        )
        .await
    }

    /// Lists dimension rules for the company, optionally filtered to one
    /// dimension (`finance.ledger.view`).
    pub async fn list_dimension_rules(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        dimension_id: Option<i64>,
    ) -> Result<Vec<DimensionRule>> {
        let client = db.get().await.map_err(Error::from)?;
        self.list_dimension_rules_on(&**client, scope, company_id, dimension_id)
            .await
    }

    /// Authorized [`Ledger::list_dimension_rules`] on the caller's connection.
    pub async fn list_dimension_rules_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        dimension_id: Option<i64>,
    ) -> Result<Vec<DimensionRule>> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        if let Some(dim_id) = dimension_id {
            if find_dimension(client, scope.tenant(), company_id, dim_id)
                .await?
                .is_none()
            {
                return Err(LedgerError::DimensionNotFound);
            }
        }
        list_rules(client, scope.tenant(), company_id, dimension_id).await
    }

    /// Creates a dimension requirement rule (`finance.ledger.dimensions.manage`).
    pub async fn create_dimension_rule(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewDimensionRule,
    ) -> Result<DimensionRule> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_DIMENSIONS],
                "finance.ledger.create_dimension_rule",
            )
            .await?;
        let created = Self::create_dimension_rule_on(&mut tx, scope, company_id, new).await?;
        tx.commit().await?;
        Ok(created)
    }

    pub(crate) async fn create_dimension_rule_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewDimensionRule,
    ) -> Result<DimensionRule> {
        join(tx, scope, company_id, MANAGE_DIMENSIONS).await?;
        let tenant = scope.tenant();
        let valid = validate_new_rule(tx.sql(), tenant, company_id, new)
            .await?
            .map_err(LedgerError::Invalid)?;
        let (actor, impersonator) = people(scope);
        let created = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let row =
                        store::insert_rule(sql, tenant, company_id, actor, impersonator, &valid)
                            .await?;
                    let change = rule_change(row.id, Value::Null, json!(&row));
                    Ok((row, vec![change]))
                })
            })
            .await?;
        Ok(created)
    }

    /// Updates a dimension rule's target, requirement, or priority
    /// (`finance.ledger.dimensions.manage`).
    pub async fn update_dimension_rule(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        rule_id: i64,
        change: &DimensionRuleChange,
    ) -> Result<DimensionRule> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_DIMENSIONS],
                "finance.ledger.update_dimension_rule",
            )
            .await?;
        let updated =
            Self::update_dimension_rule_on(&mut tx, scope, company_id, rule_id, change).await?;
        tx.commit().await?;
        Ok(updated)
    }

    pub(crate) async fn update_dimension_rule_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        rule_id: i64,
        change: &DimensionRuleChange,
    ) -> Result<DimensionRule> {
        join(tx, scope, company_id, MANAGE_DIMENSIONS).await?;
        let tenant = scope.tenant();
        let current = find_rule(tx.sql(), tenant, company_id, rule_id)
            .await?
            .ok_or(LedgerError::DimensionRuleNotFound)?;
        let valid = validate_rule_change(tx.sql(), tenant, company_id, &current, change)
            .await?
            .map_err(LedgerError::Invalid)?;
        let before = json!(&current);
        let updated = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let row = store::update_rule(sql, tenant, company_id, rule_id, &valid).await?;
                    let audit = rule_change(row.id, before, json!(&row));
                    Ok((row, vec![audit]))
                })
            })
            .await?;
        Ok(updated)
    }

    /// Deletes a dimension requirement rule (`finance.ledger.dimensions.manage`).
    pub async fn delete_dimension_rule(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        rule_id: i64,
    ) -> Result<DimensionRule> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_DIMENSIONS],
                "finance.ledger.delete_dimension_rule",
            )
            .await?;
        let deleted = Self::delete_dimension_rule_on(&mut tx, scope, company_id, rule_id).await?;
        tx.commit().await?;
        Ok(deleted)
    }

    pub(crate) async fn delete_dimension_rule_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        rule_id: i64,
    ) -> Result<DimensionRule> {
        join(tx, scope, company_id, MANAGE_DIMENSIONS).await?;
        let tenant = scope.tenant();
        let current = find_rule(tx.sql(), tenant, company_id, rule_id)
            .await?
            .ok_or(LedgerError::DimensionRuleNotFound)?;
        let before = json!(&current);
        let deleted = current.clone();
        tx.mutate(move |sql| {
            Box::pin(async move {
                store::delete_rule(sql, tenant, company_id, rule_id).await?;
                let audit = rule_change(rule_id, before, Value::Null);
                Ok(((), vec![audit]))
            })
        })
        .await?;
        Ok(deleted)
    }

    /// Evaluates every active analytical dimension's effective requirement
    /// (`required`, `optional`, or `forbidden`) for an account
    /// (`finance.ledger.view`).
    pub async fn account_dimension_requirements(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        account_id: i64,
    ) -> Result<Vec<AccountDimensionRequirement>> {
        let client = db.get().await.map_err(Error::from)?;
        agent_operations::authorize_on(&**client, scope, company_id, VIEW).await?;
        let account = accounts::find(&**client, scope.tenant(), company_id, account_id)
            .await?
            .ok_or(LedgerError::AccountNotFound)?;
        evaluate_for_account_on(
            &**client,
            scope.tenant(),
            company_id,
            &account.code,
            account.account_type,
        )
        .await
    }

    /// Returns the active analytical dimensions configured as required for
    /// `account_id` (`finance.ledger.view`). Posting checks the same rules
    /// when a line is recorded.
    pub async fn required_dimensions_for_account(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        account_id: i64,
    ) -> Result<Vec<AccountDimensionRequirement>> {
        Ok(self
            .account_dimension_requirements(db, scope, company_id, account_id)
            .await?
            .into_iter()
            .filter(|req| req.requirement == DimensionRequirement::Required)
            .collect())
    }

    /// Evaluates candidate analytical dimension tags against the company's
    /// active dimensions, active values, and account rules
    /// (`finance.ledger.view`). Posting runs the same check and stores the
    /// tags on the line. A reversal copies the stored identifiers without
    /// asking again.
    pub async fn validate_line_dimensions(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        account_id: i64,
        tags: &[LineDimensionTag],
    ) -> Result<()> {
        let client = db.get().await.map_err(Error::from)?;
        agent_operations::authorize_on(&**client, scope, company_id, VIEW).await?;
        let account = accounts::find(&**client, scope.tenant(), company_id, account_id)
            .await?
            .ok_or(LedgerError::AccountNotFound)?;
        validate_line_dimensions_on(&**client, scope.tenant(), company_id, &account, tags).await
    }
}
