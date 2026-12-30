//! Modal dialogs on the Document detail page: editing draft lines, emailing an
//! issued invoice, confirming issue/discard, and bad-debt write-offs.
use super::{Document, Editing, Mailing};
use crate::web::{format as f, render};
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_ui::{Button, ButtonVariant, ConfirmDialog, Field, Form, Html, InputKind, ModalWidth};

impl Document {
    pub(super) fn lines_dialog(&self, editing: &Editing) -> Result<Html> {
        let mut body = render(
            editing
                .errors
                .summary("receivables-lines-errors", &editing.lines.labels()),
        )?;
        let (doc_figures, rate) = match &self.record {
            Some(d) => (
                self.figures
                    .for_document(&d.currency_code, d.currency_minor_units),
                d.exchange_rate,
            ),
            None => (self.figures.clone(), None),
        };
        body.push(&editing.lines.body_with_fx(
            &editing.errors,
            &self.accounts,
            &self.tax_codes,
            &doc_figures,
            rate,
            &self.figures,
        )?);
        let mut actions = render(Button {
            id: "receivables-lines-cancel",
            button_type: "button",
            event: "cancel_lines",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: "receivables-lines-save",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            working: "Saving…",
            body: Html::text("Save lines"),
            ..Button::default()
        })?);
        let form = Form {
            id: "receivables-lines-form",
            event: "lines_change",
            change: true,
            class: "mt-4",
            body,
            actions: f::actions(actions)?,
        }
        .submit_event("save_lines")
        .map_err(|_| Error::Internal)?;
        f::modal(
            "receivables-lines",
            "Edit lines",
            "",
            "cancel_lines",
            ModalWidth::Wide,
            &self.flash,
            form,
        )
    }

    pub(super) fn mail_dialog(&self, d: &Mailing) -> Result<Html> {
        let labels = [
            ("recipient", "Email address"),
            ("subject", "Subject"),
            ("body", "Message"),
        ]
        .into_iter()
        .map(|(key, label)| {
            (
                key.to_owned(),
                format!("invoice-mail-{key}"),
                label.to_owned(),
            )
        })
        .collect::<Vec<_>>();
        let mut body = render(d.errors.summary("invoice-mail-errors", &labels))?;
        for (key, label) in [
            ("recipient", "Email address"),
            ("subject", "Subject"),
            ("body", "Message"),
        ] {
            let mut field = Field::in_form("mail", key)
                .id(format!("invoice-mail-{key}"))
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
            id: "invoice-mail-cancel",
            button_type: "button",
            event: "cancel_dialog",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: "invoice-mail-send",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            working: "Sending…",
            body: Html::text("Send invoice"),
            ..Button::default()
        })?);
        let form = render(Form {
            id: "invoice-mail-form",
            event: "send_invoice",
            change: false,
            class: "mt-4",
            body,
            actions: f::actions(actions)?,
        })?;
        f::modal(
            "invoice-mail-modal",
            "Send invoice",
            "The invoice PDF will be attached.",
            "cancel_dialog",
            ModalWidth::Narrow,
            &self.flash,
            form,
        )
    }

    pub(super) fn modal(&self, display: &DisplayContext) -> Result<Option<Html>> {
        if let Some(dialog) = self.write_offs.dialog(
            self.record.as_ref(),
            &self.accounts,
            &self.flash,
            &self.figures,
        )? {
            return Ok(Some(dialog));
        }
        if let Some(mailing) = &self.mailing {
            return Ok(Some(self.mail_dialog(mailing)?));
        }
        if let Some(editing) = &self.editing {
            return Ok(Some(self.lines_dialog(editing)?));
        }
        if let Some(issuing) = &self.issuing {
            return Ok(Some(issuing.dialog(
                &self.figures,
                display,
                "issue",
                "cancel_dialog",
            )?));
        }
        if !self.discarding {
            return Ok(None);
        }
        Ok(Some(render(ConfirmDialog {
            id: "receivables-invoice-discard-confirm",
            consequence: "Discard this draft?",
            detail: "The draft and its lines are kept on record as discarded. It takes no number and posts nothing. This cannot be undone.",
            confirm: "Discard",
            working: "Discarding…",
            confirm_event: "discard",
            cancel_event: "cancel_dialog",
        }
        .destructive())?))
    }
}
