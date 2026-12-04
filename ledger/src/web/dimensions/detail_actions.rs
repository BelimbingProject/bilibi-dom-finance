//! Write submissions and form-draft handling for `/finance/ledger/dimensions/{id}`.
use super::detail::DimensionDetail;
use super::dialogs::ValueDraft;
use crate::web::{Failure, DENIED};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{params, CommitStatus};
use serde_json::{json, Value};

impl DimensionDetail {
    pub(super) async fn save_dimension_field(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let get = |k: &str| value.get(k).and_then(Value::as_str);
        let field = get("field").unwrap_or_default();
        if !matches!(field, "name" | "description") {
            return Err(Error::Invalid);
        }
        let submitted = get("value").unwrap_or_default();
        let mut input = json!({"dimension_id": self.id});
        if field == "description" && submitted.trim().is_empty() {
            input["clear_description"] = json!(true);
        } else {
            input[field] = json!(submitted.trim());
        }
        let key = format!("dim-{field}");
        let label = if field == "name" {
            "label"
        } else {
            "description"
        };
        let status = match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "save_dimension_field",
                "finance.ledger.dimension.update",
                input,
            )
            .await?
        {
            Ok(_) => CommitStatus::Saved,
            Err(Failure::Denied) => CommitStatus::Error(DENIED.into()),
            Err(Failure::Refused(refusal)) => {
                let reasons: Vec<String> = refusal.fields.into_values().flatten().collect();
                let refs: Vec<&str> = reasons.iter().map(String::as_str).collect();
                CommitStatus::refusal(label, submitted, &refs)
            }
            Err(failure) => CommitStatus::Error(failure.text("The analytical dimension")),
        };
        self.statuses.put(key, status);
        Ok(())
    }

    pub(super) async fn toggle_dimension(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let record = value
            .get("record")
            .and_then(Value::as_str)
            .ok_or(Error::Invalid)?;
        let (_, active_str) = record.split_once(':').ok_or(Error::Invalid)?;
        let is_active: bool = active_str.parse().map_err(|_| Error::Invalid)?;
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "toggle_dimension",
                "finance.ledger.dimension.update",
                json!({"dimension_id": self.id, "is_active": is_active}),
            )
            .await?
        {
            Ok(_) => self.flash.success(if is_active {
                "Analytical dimension activated."
            } else {
                "Analytical dimension deactivated."
            }),
            Err(failure) => self.flash.error(failure.text("The analytical dimension")),
        }
        Ok(())
    }

    pub(super) async fn create_value(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let posted = params::form_values_checked(value, "value", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        let field = |k: &str| posted.get(k).map_or("", String::as_str).trim().to_owned();
        let mut draft = ValueDraft {
            code: field("code"),
            name: field("name"),
            description: field("description"),
            refusal: Default::default(),
            notice: String::new(),
        };
        let mut input = json!({
            "dimension_id": self.id,
            "code": draft.code,
            "name": draft.name,
        });
        if !draft.description.is_empty() {
            input["description"] = json!(draft.description);
        }
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "create_dimension_value",
                "finance.ledger.dimension.value.create",
                input,
            )
            .await?
        {
            Ok(_) => {
                self.flash.success(format!("Added value {}.", draft.code));
                self.value_draft = None;
            }
            Err(Failure::Refused(refusal)) => {
                draft.refusal = refusal;
                self.value_draft = Some(draft);
            }
            Err(failure) => {
                draft.notice = failure.text("The dimension value");
                self.value_draft = Some(draft);
            }
        }
        Ok(())
    }

    pub(super) async fn save_value_field(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let get = |k: &str| value.get(k).and_then(Value::as_str);
        let field = get("field").unwrap_or_default();
        if !matches!(field, "name" | "description") {
            return Err(Error::Invalid);
        }
        let id: i64 = get("id")
            .and_then(|s| s.parse().ok())
            .ok_or(Error::Invalid)?;
        let submitted = get("value").unwrap_or_default();
        let mut input = json!({"value_id": id});
        if field == "description" && submitted.trim().is_empty() {
            input["clear_description"] = json!(true);
        } else {
            input[field] = json!(submitted.trim());
        }
        let key = format!("val-{id}-{field}");
        let label = if field == "name" {
            "label"
        } else {
            "description"
        };
        let status = match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "save_dimension_value_field",
                "finance.ledger.dimension.value.update",
                input,
            )
            .await?
        {
            Ok(_) => CommitStatus::Saved,
            Err(Failure::Denied) => CommitStatus::Error(DENIED.into()),
            Err(Failure::Refused(refusal)) => {
                let reasons: Vec<String> = refusal.fields.into_values().flatten().collect();
                let refs: Vec<&str> = reasons.iter().map(String::as_str).collect();
                CommitStatus::refusal(label, submitted, &refs)
            }
            Err(failure) => CommitStatus::Error(failure.text("The dimension value")),
        };
        self.statuses.put(key, status);
        Ok(())
    }

    pub(super) async fn toggle_value(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let record = value
            .get("record")
            .and_then(Value::as_str)
            .ok_or(Error::Invalid)?;
        let (id_str, active_str) = record.split_once(':').ok_or(Error::Invalid)?;
        let id: i64 = id_str.parse().map_err(|_| Error::Invalid)?;
        let is_active: bool = active_str.parse().map_err(|_| Error::Invalid)?;
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "toggle_dimension_value",
                "finance.ledger.dimension.value.update",
                json!({"value_id": id, "is_active": is_active}),
            )
            .await?
        {
            Ok(_) => self.flash.success(if is_active {
                "Dimension value activated."
            } else {
                "Dimension value deactivated."
            }),
            Err(failure) => self.flash.error(failure.text("The dimension value")),
        }
        Ok(())
    }

    pub(super) fn read_rule_draft(&mut self, value: &Value) -> Result<()> {
        let Some(draft) = self.rule_draft.as_mut() else {
            return Ok(());
        };
        let posted = params::form_values_checked(value, "rule", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        let get = |k: &str| posted.get(k).map(String::as_str);
        if let Some(mode) = get("target_mode") {
            let next_mode = mode.trim().to_owned();
            if next_mode != draft.target_mode {
                draft.target_mode = next_mode;
                draft.refusal = Default::default();
                draft.notice.clear();
            }
        }
        if let Some(v) = get("account_kind") {
            draft.account_kind = v.trim().to_owned();
        }
        if let Some(v) = get("account_code_from") {
            draft.account_code_from = v.trim().to_owned();
        }
        if let Some(v) = get("account_code_to") {
            draft.account_code_to = v.trim().to_owned();
        }
        if let Some(v) = get("requirement") {
            draft.requirement = v.trim().to_owned();
        }
        if let Some(v) = get("priority") {
            draft.priority = v.trim().to_owned();
        }
        Ok(())
    }

    pub(super) async fn submit_rule(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
        is_edit: bool,
    ) -> Result<()> {
        self.read_rule_draft(value)?;
        let Some(mut draft) = self.rule_draft.take() else {
            return Ok(());
        };
        draft.refusal = Default::default();
        draft.notice.clear();
        let priority: Value = match draft.priority.parse::<i64>() {
            Ok(n) => json!(n),
            Err(_) => json!(draft.priority),
        };
        let mut input = if is_edit {
            let Some(rule_id) = draft.editing_id else {
                return Ok(());
            };
            json!({
                "rule_id": rule_id,
                "requirement": draft.requirement,
                "priority": priority,
            })
        } else {
            json!({
                "dimension_id": self.id,
                "requirement": draft.requirement,
                "priority": priority,
            })
        };
        if draft.target_mode == "account_kind" {
            input["account_kind"] = json!(draft.account_kind);
        } else {
            input["account_code_from"] = json!(draft.account_code_from);
            input["account_code_to"] = json!(draft.account_code_to);
        }
        let (event, contract) = if is_edit {
            (
                "update_dimension_rule",
                "finance.ledger.dimension.rule.update",
            )
        } else {
            (
                "create_dimension_rule",
                "finance.ledger.dimension.rule.create",
            )
        };
        match self
            .pages
            .submit(db, scope, credential, event, contract, input)
            .await?
        {
            Ok(_) => {
                self.flash.success(if is_edit {
                    "Account rule updated."
                } else {
                    "Account rule added."
                });
            }
            Err(Failure::Refused(refusal)) => {
                draft.refusal = refusal;
                self.rule_draft = Some(draft);
            }
            Err(failure) => {
                draft.notice = failure.text("The account rule");
                self.rule_draft = Some(draft);
            }
        }
        Ok(())
    }

    pub(super) async fn delete_rule(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        let Some(rule) = self.deleting_rule.take() else {
            return Ok(());
        };
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "delete_dimension_rule",
                "finance.ledger.dimension.rule.delete",
                json!({"rule_id": rule.id}),
            )
            .await?
        {
            Ok(_) => self.flash.success("Account rule deleted."),
            Err(failure) => self.flash.error(failure.text("The account rule")),
        }
        Ok(())
    }
}
