//! Customer statement email status, row actions, events and dialog on the Receivables aging page.
use super::{Aging, Customer, CUSTOMERS};
use crate::web::{format as f, render, Written};
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Alert, BadgeKind, Button, ButtonVariant, Field, Form, Html, InputKind, Modal,
    ModalWidth, StatusKind,
};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Clone, Deserialize)]
pub(super) struct LastStatement {
    pub mail_id: i64,
    pub status: String,
    pub recipient: String,
    pub failure_reason: Option<String>,
    pub updated_at: String,
}

pub(super) struct StatementDraft {
    pub customer_id: i64,
    pub name: String,
    pub as_of: String,
    pub values: HashMap<String, String>,
    pub errors: f::Errors,
    pub error: Option<String>,
    pub retry_mail_id: Option<i64>,
    pub last_statement: Option<LastStatement>,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="flex flex-col items-start gap-0.5">{{ name }}{% if !badge.is_empty() %}<div class="flex flex-wrap items-center gap-1.5">{{ badge }}{% if !time.is_empty() %}<span class="text-xs text-ink-muted">{{ time }}</span>{% endif %}</div>{% endif %}</div>"#,
    ext = "html"
)]
struct CustomerStatementCell {
    name: Html,
    badge: Html,
    time: Html,
}

#[derive(askama::Template)]
#[template(
    source = r#"{{ lead }}{% if !recipient.is_empty() && !time.is_empty() %} Last attempt to {{ recipient }} at {{ time }}.{% else if !recipient.is_empty() %} Last recipient: {{ recipient }}.{% else if !time.is_empty() %} Last attempt: {{ time }}.{% endif %}"#,
    ext = "html"
)]
struct PreviousStatementNote<'a> {
    lead: &'a str,
    recipient: &'a str,
    time: Html,
}

impl Aging {
    pub(super) fn customer_cell(&self, c: &Customer) -> Result<Html> {
        let name = f::clamped_link(&format!("{CUSTOMERS}/{}", c.customer_id), &c.name)?;
        let (badge, time) = if let Some(stmt) = &c.last_statement {
            let (kind, label) = match stmt.status.as_str() {
                "queued" => (BadgeKind::Neutral, "Queued"),
                "sent" => (BadgeKind::Success, "Sent"),
                "failed" => (BadgeKind::Danger, "Could not send"),
                "sending" => {
                    if stmt
                        .failure_reason
                        .as_deref()
                        .is_some_and(|s| !s.is_empty())
                    {
                        (BadgeKind::Warning, "Outcome unknown")
                    } else {
                        (BadgeKind::Warning, "Sending")
                    }
                }
                _ => (BadgeKind::Warning, "Outcome unknown"),
            };
            let time = match self.display.as_ref() {
                Some(display) => f::time_minute(
                    display,
                    &format!("receivables-aging-stmt-time-{}", c.customer_id),
                    &stmt.updated_at,
                )
                .unwrap_or(Html::EMPTY),
                None => Html::EMPTY,
            };
            (bilibi_ui::status_badge(kind, label), time)
        } else {
            let badge = match c.statement_status.as_deref() {
                Some("queued") => bilibi_ui::status_badge(BadgeKind::Neutral, "Queued"),
                Some("sent") => bilibi_ui::status_badge(BadgeKind::Success, "Sent"),
                Some("failed") => bilibi_ui::status_badge(BadgeKind::Danger, "Could not send"),
                Some(_) => bilibi_ui::status_badge(BadgeKind::Warning, "Outcome unknown"),
                None => Html::EMPTY,
            };
            (badge, Html::EMPTY)
        };
        if badge.is_empty() {
            return Ok(name);
        }
        render(CustomerStatementCell { name, badge, time })
    }

    pub(super) fn statement_row_action(&self, c: &Customer, held: Decimal) -> Result<Html> {
        if !self.can_send {
            return Ok(Html::EMPTY);
        }
        if let Some(stmt) = c.last_statement.as_ref().filter(|s| s.status == "failed") {
            let mail_id = stmt.mail_id.to_string();
            return render(Button {
                id: &format!("receivables-aging-retry-{}", c.customer_id),
                button_type: "button",
                event: "retry_statement",
                name: "customer_id",
                value: &c.customer_id.to_string(),
                data_key: &mail_id,
                body: Html::text("Retry"),
                ..Button::default()
            });
        }
        let label = if held.is_zero() && c.documents.iter().any(|d| d.days_overdue > 0) {
            "Chase"
        } else {
            "Send statement"
        };
        render(Button {
            id: &format!("receivables-aging-send-{}", c.customer_id),
            button_type: "button",
            event: "ask_statement",
            name: "customer_id",
            value: &c.customer_id.to_string(),
            body: Html::text(label),
            ..Button::default()
        })
    }

    pub(super) fn sync_statement_draft(&mut self) {
        let Some(draft) = &mut self.statement else {
            return;
        };
        if let Some(customer) = self.report.as_ref().and_then(|r| {
            r.customers
                .iter()
                .find(|c| c.customer_id == draft.customer_id)
        }) {
            draft.last_statement = customer.last_statement.clone();
        }
    }

    pub(super) async fn open_statement_draft(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        v: &Value,
        retry: bool,
    ) -> Result<()> {
        self.flash.clear();
        let customer_id = params::positive_id(v["customer_id"].as_str()).ok_or(Error::Invalid)?;
        if !self.can_send
            || !self
                .report
                .as_ref()
                .is_some_and(|r| r.customers.iter().any(|c| c.customer_id == customer_id))
        {
            return Ok(());
        }
        let mut input = json!({"customer_id": customer_id, "as_of": self.as_of});
        let retry_mail_id = if retry {
            let id = params::positive_id(v["key"].as_str()).ok_or(Error::Invalid)?;
            input["retry_mail_id"] = json!(id);
            Some(id)
        } else {
            None
        };
        match self
            .pages
            .read(db, scope, crate::statement_mail::DRAFT, input)
            .await
        {
            Ok(mut data) => {
                let mut values: HashMap<String, String> =
                    serde_json::from_value(data["slots"].take()).map_err(|_| Error::Internal)?;
                values.insert(
                    "recipient".into(),
                    data["recipient"].as_str().unwrap_or("").into(),
                );
                let last_statement: Option<LastStatement> =
                    serde_json::from_value(data["last_statement"].take()).unwrap_or(None);
                let error = retry_mail_id.map(|_| {
                    data["failure_reason"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("The previous statement could not be sent.")
                        .to_owned()
                });
                self.statement = Some(StatementDraft {
                    customer_id,
                    name: data["name"].as_str().ok_or(Error::Internal)?.into(),
                    as_of: self.as_of.clone(),
                    values,
                    errors: f::Errors::default(),
                    error,
                    retry_mail_id,
                    last_statement,
                });
            }
            Err(Error::Refused(message)) => self.flash.set(StatusKind::Error, message),
            Err(Error::Invalid) => self.flash.set(
                StatusKind::Error,
                if retry {
                    "Only a failed statement can be retried."
                } else {
                    "This customer has no open balance on that date."
                },
            ),
            Err(other) => return Err(other),
        }
        Ok(())
    }

    pub(super) async fn submit_statement(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        self.flash.clear();
        let Some(draft) = &mut self.statement else {
            return Ok(());
        };
        draft.errors = f::Errors::default();
        draft.error = None;
        draft.values.remove("confirm_resend_unknown");
        match params::form_values_checked(v, "statement", crate::statement_mail::BODY_LIMIT) {
            Ok(posted) => draft.values.extend(posted),
            Err(too_long) => {
                // Keep every typed value so nothing is lost when one field exceeds the limit.
                if let Some(object) = v.as_object() {
                    for key in ["recipient", "subject", "body", "confirm_resend_unknown"] {
                        if let Some(text) = object
                            .get(&format!("statement[{key}]"))
                            .and_then(Value::as_str)
                        {
                            draft.values.insert(key.into(), text.to_owned());
                        }
                    }
                }
                draft.error = Some(too_long.to_string());
                return Ok(());
            }
        }
        let mut input = json!({
            "customer_id": draft.customer_id,
            "as_of": draft.as_of,
            "recipient": draft.values.get("recipient"),
            "subject": draft.values.get("subject"),
            "body": draft.values.get("body"),
        });
        if draft
            .values
            .get("confirm_resend_unknown")
            .map(String::as_str)
            == Some("true")
        {
            input["confirm_resend_unknown"] = json!(true);
        }
        match self
            .pages
            .write(
                db,
                scope,
                credential,
                "send_statement",
                "finance.receivables.statement.send",
                input,
            )
            .await?
        {
            Written::Done(_) => {
                self.statement = None;
                self.flash
                    .set(StatusKind::Success, "Statement queued for sending.");
            }
            Written::Invalid(mut fields) => {
                let mut general = Vec::new();
                for path in ["base", "customer_id", "as_of", "company_id"] {
                    if let Some(messages) = fields.remove(path) {
                        general.extend(messages);
                    }
                }
                if !general.is_empty() {
                    draft.error = Some(general.join(" "));
                }
                draft.errors = f::Errors(fields);
            }
            Written::Refused(message) => {
                draft.error = Some(message);
            }
        }
        Ok(())
    }

    pub(super) fn statement_dialog(&self, d: &StatementDraft) -> Result<Html> {
        let unknown_previous = d.last_statement.as_ref().filter(|s| s.status == "sending");
        let queued_previous = d.last_statement.as_ref().filter(|s| s.status == "queued");
        let mut labels = vec![
            (
                "recipient".to_owned(),
                "statement-mail-recipient".to_owned(),
                "Email address".to_owned(),
            ),
            (
                "subject".to_owned(),
                "statement-mail-subject".to_owned(),
                "Subject".to_owned(),
            ),
            (
                "body".to_owned(),
                "statement-mail-body".to_owned(),
                "Message".to_owned(),
            ),
        ];
        if unknown_previous.is_some() {
            labels.push((
                "confirm_resend_unknown".to_owned(),
                "statement-mail-confirm_resend_unknown".to_owned(),
                "Confirmation".to_owned(),
            ));
        }
        let mut body = Html::EMPTY;
        if let Some(message) = d.error.as_deref() {
            body.push(&render(Alert {
                id: "statement-mail-alert",
                kind: StatusKind::Error,
                body: Html::text(message),
                ..Alert::default()
            })?);
        }
        if let Some(prev) = unknown_previous {
            let note = previous_note(
                "The previous statement outcome is unknown. It may have arrived. Check with the recipient before sending another.",
                prev,
                self.display.as_ref(),
            )?;
            body.push(&render(Alert {
                id: "statement-mail-unknown-alert",
                kind: StatusKind::Warning,
                body: note,
                ..Alert::default()
            })?);
        } else if let Some(prev) = queued_previous {
            let note = previous_note(
                "A statement is already queued for this customer.",
                prev,
                self.display.as_ref(),
            )?;
            body.push(&render(Alert {
                id: "statement-mail-queued-alert",
                kind: StatusKind::Info,
                body: note,
                ..Alert::default()
            })?);
        }
        body.push(&render(
            d.errors
                .summary("statement-mail-errors", &labels)
                .before("sending"),
        )?);
        if let Some(held) = self
            .report
            .as_ref()
            .and_then(|r| r.deposits_held.get(&d.customer_id))
        {
            body.push(&Html::text(&format!(
                "Deposits held: {} {}",
                self.figures.decimal(*held),
                self.figures.currency
            )));
        }
        for (key, label) in [
            ("recipient", "Email address"),
            ("subject", "Subject"),
            ("body", "Message"),
        ] {
            let mut field = Field::in_form("statement", key)
                .id(format!("statement-mail-{key}"))
                .label(label)
                .value(d.values.get(key).cloned().unwrap_or_default())
                .errors(d.errors.under(key, label))
                .required();
            if key == "body" {
                field = field.kind(InputKind::Textarea);
            }
            body.push(&render(field)?);
        }
        if unknown_previous.is_some() {
            let checked =
                d.values.get("confirm_resend_unknown").map(String::as_str) == Some("true");
            let confirm = Field::in_form("statement", "confirm_resend_unknown")
                .id("statement-mail-confirm_resend_unknown")
                .label("I checked with the recipient and want to send another statement")
                .kind(InputKind::Checkbox)
                .checked(checked)
                .errors(d.errors.under("confirm_resend_unknown", "Confirmation"));
            body.push(&render(confirm)?);
        }
        let mut actions = render(Button {
            id: "statement-mail-cancel",
            button_type: "button",
            event: "cancel_statement",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: "statement-mail-send",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            working: "Sending…",
            body: Html::text(if d.retry_mail_id.is_some() {
                "Retry send"
            } else {
                "Send statement"
            }),
            ..Button::default()
        })?);
        let form = render(Form {
            id: "statement-mail-form",
            event: "send_statement",
            change: false,
            class: "mt-4",
            body,
            actions: f::actions(actions)?,
        })?;
        let title = if d.retry_mail_id.is_some() {
            "Retry statement"
        } else {
            "Send statement"
        };
        render(Modal {
            id: "statement-mail-modal",
            title,
            cancel_event: "cancel_statement",
            width: ModalWidth::Narrow,
            description: &format!(
                "{} · {}",
                d.name,
                bilibi_finance_ledger::dates::display_text(&d.as_of)
            ),
            role: "",
            close_icon: false,
            flash: None,
            body: form,
        })
    }
}

fn previous_note(
    lead: &str,
    prev: &LastStatement,
    display: Option<&DisplayContext>,
) -> Result<Html> {
    let time = match display {
        Some(d) => f::time_minute(d, "statement-mail-previous-time", &prev.updated_at)
            .ok()
            .unwrap_or(Html::EMPTY),
        None => Html::EMPTY,
    };
    render(PreviousStatementNote {
        lead,
        recipient: &prev.recipient,
        time,
    })
}
