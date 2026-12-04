//! Customer statement email dialog on the Receivables aging page.
use super::{Aging, StatementDraft};
use crate::web::{format as f, render};
use bilibi_database::Result;
use bilibi_ui::{Button, ButtonVariant, Field, Form, Html, InputKind, ModalWidth};

impl Aging {
    pub(super) fn statement_dialog(&self, d: &StatementDraft) -> Result<Html> {
        let labels = [
            ("recipient", "Email address"),
            ("subject", "Subject"),
            ("body", "Message"),
        ]
        .into_iter()
        .map(|(key, label)| {
            (
                key.to_owned(),
                format!("statement-mail-{key}"),
                label.to_owned(),
            )
        })
        .collect::<Vec<_>>();
        let mut body = render(d.errors.summary("statement-mail-errors", &labels))?;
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
            body: Html::text("Send statement"),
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
        f::modal(
            "statement-mail-modal",
            "Send statement",
            &format!(
                "{} · {}. A statement will be attached.",
                d.name,
                bilibi_finance_ledger::dates::display_text(&d.as_of)
            ),
            "cancel_statement",
            ModalWidth::Narrow,
            &self.flash,
            form,
        )
    }
}
