//! Modals, drafts, view DTOs, and formatting helpers for `/finance/ledger/dimensions`.
use super::super::{dialog_actions, error_text, render, Refusal};
use crate::AccountType;
use bilibi_database::{Error, Result};
use bilibi_ui::{
    Alert, Badge, BadgeKind, Button, ButtonVariant, Choice, ConfirmDialog, Field, Form, Html,
    InputKind, Modal, StatusKind,
};
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
pub(super) struct DimensionSummaryRow {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
    pub value_count: i64,
    pub active_value_count: i64,
    pub rule_count: i64,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub created_at: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct DimensionRow {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub created_at: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct DimensionValueRow {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub created_at: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct DimensionRuleRow {
    pub id: i64,
    pub account_kind: Option<String>,
    pub account_code_from: Option<String>,
    pub account_code_to: Option<String>,
    pub requirement: String,
    pub priority: i32,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct DimensionDetailData {
    pub dimension: DimensionRow,
    pub values: Vec<DimensionValueRow>,
    pub rules: Vec<DimensionRuleRow>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct EvaluatedRequirement {
    pub dimension_code: String,
    pub dimension_name: String,
    pub requirement: String,
    pub matched_by: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct EvaluationResult {
    pub account_code: String,
    pub account_type: String,
    pub requirements: Vec<EvaluatedRequirement>,
}

#[derive(Default)]
pub(super) struct DimensionDraft {
    pub code: String,
    pub name: String,
    pub description: String,
    pub refusal: Refusal,
    pub notice: String,
}

#[derive(Default)]
pub(super) struct ValueDraft {
    pub code: String,
    pub name: String,
    pub description: String,
    pub refusal: Refusal,
    pub notice: String,
}

pub(super) struct RuleDraft {
    pub editing_id: Option<i64>,
    pub target_mode: String,
    pub account_kind: String,
    pub account_code_from: String,
    pub account_code_to: String,
    pub requirement: String,
    pub priority: String,
    pub refusal: Refusal,
    pub notice: String,
}

impl RuleDraft {
    pub(super) fn fresh() -> Self {
        Self {
            editing_id: None,
            target_mode: "code_range".into(),
            account_kind: "expense".into(),
            account_code_from: String::new(),
            account_code_to: String::new(),
            requirement: "required".into(),
            priority: "100".into(),
            refusal: Refusal::default(),
            notice: String::new(),
        }
    }

    pub(super) fn from_rule(rule: &DimensionRuleRow) -> Self {
        let (target_mode, account_kind, account_code_from, account_code_to) =
            if let Some(kind) = &rule.account_kind {
                (
                    "account_kind".into(),
                    kind.clone(),
                    String::new(),
                    String::new(),
                )
            } else {
                (
                    "code_range".into(),
                    "expense".into(),
                    rule.account_code_from.clone().unwrap_or_default(),
                    rule.account_code_to.clone().unwrap_or_default(),
                )
            };
        Self {
            editing_id: Some(rule.id),
            target_mode,
            account_kind,
            account_code_from,
            account_code_to,
            requirement: rule.requirement.clone(),
            priority: rule.priority.to_string(),
            refusal: Refusal::default(),
            notice: String::new(),
        }
    }
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="grid gap-3 sm:grid-cols-2">{{ fields|safe }}</div>"#,
    ext = "html"
)]
struct PairRow {
    fields: Html,
}

fn dialog_alert(id: &str, refusal: &Refusal, placed: &[&str], notice: &str) -> Result<Html> {
    let mut messages = refusal.alert(placed);
    if !notice.is_empty() {
        messages.push(notice.to_owned());
    }
    if messages.is_empty() {
        return Ok(Html::EMPTY);
    }
    render(Alert {
        id,
        kind: StatusKind::Error,
        class: "mb-3",
        body: Html::text(&messages.join(" ")),
    })
}

fn field_errors(refusal: &Refusal, field: &str) -> Vec<String> {
    refusal
        .field(field)
        .iter()
        .map(|m| error_text(field, m))
        .collect()
}

fn modal_actions(
    cancel_id: &str,
    submit_id: &str,
    submit_label: &str,
    working: &str,
) -> Result<Html> {
    let mut buttons = render(Button {
        id: cancel_id,
        button_type: "button",
        event: "close_modal",
        body: Html::text("Cancel"),
        ..Button::default()
    })?;
    buttons.push(&render(Button {
        id: submit_id,
        button_type: "submit",
        variant: ButtonVariant::Primary,
        working,
        body: Html::text(submit_label),
        ..Button::default()
    })?);
    dialog_actions(buttons)
}

pub(super) fn requirement_badge(requirement: &str) -> Result<Html> {
    let (kind, label) = match requirement {
        "required" => (BadgeKind::Warning, "Required"),
        "forbidden" => (BadgeKind::Danger, "Forbidden"),
        _ => (BadgeKind::Neutral, "Optional"),
    };
    render(Badge::status(kind, label))
}

pub(super) fn account_type_label(kind: &str) -> &'static str {
    match kind {
        "asset" => "Asset",
        "liability" => "Liability",
        "equity" => "Equity",
        "income" => "Income",
        "expense" => "Expense",
        _ => "Account",
    }
}

pub(super) fn rule_target_label(rule: &DimensionRuleRow) -> String {
    if let Some(kind) = &rule.account_kind {
        format!("Account type: {}", account_type_label(kind))
    } else {
        format!(
            "Account range: {} – {}",
            rule.account_code_from.as_deref().unwrap_or(""),
            rule.account_code_to.as_deref().unwrap_or("")
        )
    }
}

fn modal_description(company_name: &str, detail: &str) -> String {
    let co = company_name.trim_end_matches('.');
    format!("{co}. {detail}")
}

pub(super) fn dimension_modal(company_name: &str, draft: &DimensionDraft) -> Result<Html> {
    let mut body = dialog_alert(
        "dimension-modal-alert",
        &draft.refusal,
        &["code", "name", "description"],
        &draft.notice,
    )?;
    body.push(&render(
        Field::in_form("dimension", "code")
            .id("dimension-code")
            .label("Code")
            .value(&draft.code)
            .required()
            .placeholder("Example: cost_center")
            .hint("Lowercase letters, digits, underscores or hyphens; permanent once created.")
            .errors(field_errors(&draft.refusal, "code")),
    )?);
    body.push(&render(
        Field::in_form("dimension", "name")
            .id("dimension-name")
            .label("Label")
            .value(&draft.name)
            .required()
            .placeholder("Example: Cost center")
            .errors(field_errors(&draft.refusal, "name")),
    )?);
    body.push(&render(
        Field::in_form("dimension", "description")
            .id("dimension-description")
            .label("Description")
            .value(&draft.description)
            .placeholder("Optional")
            .errors(field_errors(&draft.refusal, "description")),
    )?);
    let form = render(Form {
        id: "dimension-form",
        event: "create_dimension",
        change: false,
        class: "mt-4",
        body,
        actions: modal_actions(
            "dimension-cancel",
            "dimension-submit",
            "Create dimension",
            "Creating…",
        )?,
    })?;
    render(Modal {
        id: "dimension-modal",
        title: "Create analytical dimension",
        description: &modal_description(company_name, "Codes are permanent and never deleted."),
        cancel_event: "close_modal",
        body: form,
        ..Modal::default()
    })
}

pub(super) fn value_modal(
    company_name: &str,
    dimension_name: &str,
    draft: &ValueDraft,
) -> Result<Html> {
    let mut body = dialog_alert(
        "dimension-value-modal-alert",
        &draft.refusal,
        &["code", "name", "description"],
        &draft.notice,
    )?;
    body.push(&render(
        Field::in_form("value", "code")
            .id("dimension-value-code")
            .label("Code")
            .value(&draft.code)
            .required()
            .placeholder("Example: CC-100")
            .hint("Letters, digits, periods, hyphens or underscores; permanent once created.")
            .errors(field_errors(&draft.refusal, "code")),
    )?);
    body.push(&render(
        Field::in_form("value", "name")
            .id("dimension-value-name")
            .label("Label")
            .value(&draft.name)
            .required()
            .placeholder("Example: Sales operations")
            .errors(field_errors(&draft.refusal, "name")),
    )?);
    body.push(&render(
        Field::in_form("value", "description")
            .id("dimension-value-description")
            .label("Description")
            .value(&draft.description)
            .placeholder("Optional")
            .errors(field_errors(&draft.refusal, "description")),
    )?);
    let form = render(Form {
        id: "dimension-value-form",
        event: "create_dimension_value",
        change: false,
        class: "mt-4",
        body,
        actions: modal_actions(
            "dimension-value-cancel",
            "dimension-value-submit",
            "Add value",
            "Adding…",
        )?,
    })?;
    render(Modal {
        id: "dimension-value-modal",
        title: &format!("Add value to {dimension_name}"),
        description: &modal_description(
            company_name,
            "Codes are permanent. Values can be deactivated later in the catalog and are not yet stored on postings.",
        ),
        cancel_event: "close_modal",
        body: form,
        ..Modal::default()
    })
}

pub(super) fn rule_modal(
    company_name: &str,
    dimension_name: &str,
    draft: &RuleDraft,
) -> Result<Html> {
    let is_edit = draft.editing_id.is_some();
    let placed: &[&str] = if draft.target_mode == "account_kind" {
        &["account_kind", "requirement", "priority"]
    } else {
        &[
            "account_code_from",
            "account_code_to",
            "requirement",
            "priority",
        ]
    };
    let mut body = dialog_alert(
        "dimension-rule-modal-alert",
        &draft.refusal,
        placed,
        &draft.notice,
    )?;
    body.push(&render(
        Field::in_form("rule", "target_mode")
            .id("dimension-rule-target-mode")
            .label("Applies to")
            .kind(InputKind::Select)
            .value(&draft.target_mode)
            .options(vec![
                Choice::new("Account code range", "code_range"),
                Choice::new("Account type", "account_kind"),
            ]),
    )?);
    if draft.target_mode == "account_kind" {
        let kind_options: Vec<Choice> = AccountType::ALL
            .iter()
            .map(|t| Choice::new(account_type_label(t.as_str()), t.as_str()))
            .collect();
        body.push(&render(
            Field::in_form("rule", "account_kind")
                .id("dimension-rule-kind")
                .label("Account type")
                .kind(InputKind::Select)
                .required()
                .value(&draft.account_kind)
                .options(kind_options)
                .errors(field_errors(&draft.refusal, "account_kind")),
        )?);
    } else {
        let mut pair = render(
            Field::in_form("rule", "account_code_from")
                .id("dimension-rule-from")
                .label("From account code")
                .required()
                .value(&draft.account_code_from)
                .placeholder("Example: 5000")
                .errors(field_errors(&draft.refusal, "account_code_from")),
        )?;
        pair.push(&render(
            Field::in_form("rule", "account_code_to")
                .id("dimension-rule-to")
                .label("To account code")
                .required()
                .value(&draft.account_code_to)
                .placeholder("Example: 5999")
                .errors(field_errors(&draft.refusal, "account_code_to")),
        )?);
        body.push(&render(PairRow { fields: pair })?);
    }
    let mut bottom = render(
        Field::in_form("rule", "requirement")
            .id("dimension-rule-requirement")
            .label("Requirement")
            .kind(InputKind::Select)
            .required()
            .value(&draft.requirement)
            .options(vec![
                Choice::new("Required", "required"),
                Choice::new("Optional", "optional"),
                Choice::new("Forbidden", "forbidden"),
            ])
            .errors(field_errors(&draft.refusal, "requirement")),
    )?;
    bottom.push(&render(
        Field::in_form("rule", "priority")
            .id("dimension-rule-priority")
            .label("Priority")
            .required()
            .value(&draft.priority)
            .placeholder("100")
            .hint("1 to 10000; higher priority wins when two rules match.")
            .errors(field_errors(&draft.refusal, "priority")),
    )?);
    body.push(&render(PairRow { fields: bottom })?);

    let submit_event = if is_edit {
        "update_dimension_rule"
    } else {
        "create_dimension_rule"
    };
    let form = Form {
        id: "dimension-rule-form",
        event: "change_rule_draft",
        change: true,
        class: "mt-4",
        body,
        actions: modal_actions(
            "dimension-rule-cancel",
            "dimension-rule-submit",
            if is_edit { "Save rule" } else { "Add rule" },
            if is_edit { "Saving…" } else { "Adding…" },
        )?,
    }
    .submit_event(submit_event)
    .map_err(|_| Error::Internal)?;
    let title = if is_edit {
        format!("Edit rule for {dimension_name}")
    } else {
        format!("Add rule for {dimension_name}")
    };
    render(Modal {
        id: "dimension-rule-modal",
        title: &title,
        description: &modal_description(
            company_name,
            &format!(
                "Configure whether {dimension_name} is marked required, optional or forbidden for matching accounts (configuration only; not yet enforced on postings)."
            ),
        ),
        cancel_event: "close_modal",
        body: form,
        ..Modal::default()
    })
}

pub(super) fn delete_rule_confirm(
    company_name: &str,
    dimension_name: &str,
    rule: &DimensionRuleRow,
) -> Result<Html> {
    let target = rule_target_label(rule);
    render(ConfirmDialog {
        id: "dimension-rule-delete-confirm",
        consequence: &format!("Delete this rule for {dimension_name}?"),
        detail: &modal_description(
            company_name,
            &format!(
                "{target} ({}) will be removed. Accounts no longer matched by another rule default to optional in rule previews.",
                rule.requirement
            ),
        ),
        confirm: "Delete rule",
        working: "Deleting…",
        confirm_event: "delete_dimension_rule",
        cancel_event: "close_modal",
    })
}
