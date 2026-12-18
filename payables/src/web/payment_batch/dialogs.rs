//! Export, confirmation upload and cancellation dialogs for `BatchPage`.
use super::super::{company, format as f, render, Pages, Written};
use crate::{
    BatchConfirmationInput, BatchConfirmationOutcome, BatchConfirmationPreview, BatchExportPreview,
    PayablesError, PaymentBatch,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::MinorUnits;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Alert, Button, ButtonVariant, Facts, Field, Html, InputKind, Modal, ModalWidth,
    StatusKind, UploadSpec, Uploads,
};
use data_encoding::BASE64;
use serde_json::{json, Value};

const CONFIRM_UPLOAD: &str = "confirmation";
const MAX_CONFIRM_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dialog {
    Export,
    Confirm,
    Cancel,
}

struct HeldConfirmation {
    file_name: String,
    content_type: String,
    bytes: Vec<u8>,
    preview: BatchConfirmationPreview,
}

pub(super) struct BatchDialogs {
    dialog: Option<Dialog>,
    export_preview: Option<BatchExportPreview>,
    held_confirmation: Option<HeldConfirmation>,
    cancel_reason: String,
    dialog_error: Option<String>,
    uploads: Uploads,
}

pub(super) enum DialogOutcome {
    Stay,
    Completed(String),
    Changed,
}

impl BatchDialogs {
    pub(super) fn new() -> Self {
        Self {
            dialog: None,
            export_preview: None,
            held_confirmation: None,
            cancel_reason: String::new(),
            dialog_error: None,
            uploads: Uploads::new([UploadSpec::new(CONFIRM_UPLOAD, MAX_CONFIRM_BYTES).accept([
                ".csv",
                ".txt",
                ".xml",
                ".json",
                "text/csv",
                "text/plain",
                "application/xml",
                "text/xml",
                "application/json",
            ])]),
        }
    }

    pub(super) fn uploads_mut(&mut self) -> &mut Uploads {
        &mut self.uploads
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.dialog_error.as_deref()
    }

    fn reset(&mut self) {
        self.dialog = None;
        self.export_preview = None;
        self.held_confirmation = None;
        self.dialog_error = None;
        self.cancel_reason.clear();
        self.uploads.clear(CONFIRM_UPLOAD);
    }

    pub(super) fn render(
        &self,
        b: &PaymentBatch,
        units: Option<MinorUnits>,
    ) -> Result<Option<Html>> {
        let Some(kind) = self.dialog else {
            return Ok(None);
        };
        let alert = match &self.dialog_error {
            Some(text) => render(Alert {
                kind: StatusKind::Error,
                id: "batch-dialog-alert",
                class: "",
                body: Html::text(text),
            })?,
            None => Html::EMPTY,
        };
        let modal = match kind {
            Dialog::Export => self.render_export(alert, units)?,
            Dialog::Confirm => self.render_confirm(b, alert, units)?,
            Dialog::Cancel => self.render_cancel(alert)?,
        };
        Ok(Some(modal))
    }

    fn render_export(&self, alert: Html, units: Option<MinorUnits>) -> Result<Html> {
        let mut buttons = render(Button {
            id: "batch-export-cancel",
            button_type: "button",
            event: "close_dialog",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        let preview_html = if let Some(p) = &self.export_preview {
            buttons.push(&render(Button {
                id: "batch-export-submit",
                button_type: "button",
                event: "export_payment_batch",
                variant: ButtonVariant::Primary,
                working: "Exporting…",
                body: Html::text("Export payment file"),
                ..Button::default()
            })?);
            let facts = render(Facts {
                id: "batch-export-preview-facts",
                items: vec![
                    f::fact("File name", &p.file_name),
                    f::fact("Format", &p.format_display_name),
                    f::fact("Payments", &p.item_count.to_string()),
                    f::fact(
                        "Total amount",
                        &format!("{} {}", p.total_amount.display(units), p.currency_code),
                    ),
                    f::fact("Size", &format!("{} bytes", p.byte_size)),
                ],
            })?;
            render(ExportPreviewBody {
                facts,
                snippet: p.preview_lines.join("\n"),
            })?
        } else {
            Html::EMPTY
        };
        render(Modal {
            id: "batch-export-modal",
            title: "Export payment file",
            description: "Generates and retains the payment file for this batch so you can send it to your bank.",
            cancel_event: "close_dialog",
            width: ModalWidth::Wide,
            body: render(DialogStack {
                alert,
                content: preview_html,
                actions: f::actions(buttons)?,
            })?,
            ..Modal::default()
        })
    }

    fn render_confirm(
        &self,
        b: &PaymentBatch,
        alert: Html,
        units: Option<MinorUnits>,
    ) -> Result<Html> {
        let body = if let Some(held) = &self.held_confirmation {
            let p = &held.preview;
            let mut fact_items = vec![
                f::fact("File", &p.file_name),
                f::fact(
                    "Accepted",
                    &format!(
                        "{} ({} {})",
                        p.accepted_count,
                        p.accepted_amount.display(units),
                        p.currency_code
                    ),
                ),
                f::fact(
                    "Rejected",
                    &format!(
                        "{} ({} {})",
                        p.rejected_count,
                        p.rejected_amount.display(units),
                        p.currency_code
                    ),
                ),
            ];
            if p.pending_count > 0 {
                fact_items.push(f::fact(
                    "Remaining pending",
                    &format!(
                        "{} ({} {})",
                        p.pending_count,
                        p.pending_amount.display(units),
                        p.currency_code
                    ),
                ));
            }
            let facts = render(Facts {
                id: "batch-confirm-preview-facts",
                items: fact_items,
            })?;
            let mut rows = Vec::with_capacity(p.items.len());
            for item in &p.items {
                let status = match item.outcome {
                    BatchConfirmationOutcome::Accepted => "accepted",
                    BatchConfirmationOutcome::Rejected => "rejected",
                };
                let note = match (&item.bank_reference, &item.detail) {
                    (Some(r), Some(d)) => format!("{r} · {d}"),
                    (Some(r), None) => r.clone(),
                    (None, Some(d)) => d.clone(),
                    (None, None) => "—".into(),
                };
                rows.push(ConfirmPreviewRow {
                    line_number: item.line_number,
                    party_name: item.party_name.clone(),
                    payment_number: item.payment_number,
                    amount: format!("{} {}", item.amount.display(units), p.currency_code),
                    status: f::batch_item_status(status)?,
                    note,
                });
            }
            let mut buttons = render(Button {
                id: "batch-confirm-choose-another",
                button_type: "button",
                event: "choose_another_confirmation",
                body: Html::text("Choose another file"),
                ..Button::default()
            })?;
            buttons.push(&render(Button {
                id: "batch-confirm-cancel",
                button_type: "button",
                event: "close_dialog",
                body: Html::text("Cancel"),
                ..Button::default()
            })?);
            buttons.push(&render(Button {
                id: "batch-confirm-submit",
                button_type: "button",
                event: "confirm_payment_batch",
                variant: ButtonVariant::Primary,
                working: "Applying…",
                body: Html::text("Apply confirmation"),
                ..Button::default()
            })?);
            render(ConfirmReviewStep {
                alert,
                facts,
                rows,
                actions: f::actions(buttons)?,
            })?
        } else {
            let pending_in_batch =
                b.item_count - b.accepted_count.unwrap_or(0) - b.rejected_count.unwrap_or(0);
            let upload = render(
                self.uploads
                    .input(CONFIRM_UPLOAD, "batch-confirm-file")
                    .label("Bank confirmation file")
                    .hint(format!(
                        "Upload the {} return file for the {} unconfirmed payment(s). Unlisted lines stay pending.",
                        b.format_display_name, pending_in_batch
                    ))
                    .wrapper_class("mb-0"),
            )?;
            let mut buttons = render(Button {
                id: "batch-confirm-cancel",
                button_type: "button",
                event: "close_dialog",
                body: Html::text("Cancel"),
                ..Button::default()
            })?;
            buttons.push(&render(Button {
                id: "batch-confirm-preview",
                button_type: "submit",
                variant: ButtonVariant::Primary,
                working: "Reading…",
                body: Html::text("Review confirmation"),
                ..Button::default()
            })?);
            render(ConfirmUploadStep {
                alert,
                upload,
                actions: f::actions(buttons)?,
            })?
        };
        render(Modal {
            id: "batch-confirm-modal",
            title: "Import bank confirmation",
            description: "Records the bank's accepted and rejected outcomes. Rejected payments are released so they can be reversed or re-batched.",
            cancel_event: "close_dialog",
            width: ModalWidth::Wide,
            body,
            ..Modal::default()
        })
    }

    fn render_cancel(&self, alert: Html) -> Result<Html> {
        let reason = render(
            Field::in_form("cancel", "reason")
                .id("batch-cancel-reason")
                .kind(InputKind::Textarea)
                .label("Reason (1 to 500 characters)")
                .value(self.cancel_reason.clone())
                .attr("maxlength", "500")
                .wrapper_class("mb-0")
                .required(),
        )?;
        let mut buttons = render(Button {
            id: "batch-cancel-keep",
            button_type: "button",
            event: "close_dialog",
            body: Html::text("Keep batch"),
            ..Button::default()
        })?;
        buttons.push(&render(Button {
            id: "batch-cancel-submit",
            button_type: "submit",
            variant: ButtonVariant::Danger,
            working: "Cancelling…",
            body: Html::text("Cancel batch"),
            ..Button::default()
        })?);
        render(Modal {
            id: "batch-cancel-modal",
            title: "Cancel this payment batch",
            description: "Marks the batch cancelled and releases its supplier payments so they can be reversed or placed in another batch. It cannot be undone.",
            cancel_event: "close_dialog",
            width: ModalWidth::Narrow,
            body: render(CancelForm {
                alert,
                reason,
                actions: f::actions(buttons)?,
            })?,
            ..Modal::default()
        })
    }

    pub(super) async fn handle_event(
        &mut self,
        pages: &Pages,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        batch_id: i64,
        can_batch: bool,
        event: &str,
        v: &Value,
    ) -> Result<DialogOutcome> {
        match event {
            "close_dialog" => {
                self.reset();
                return Ok(DialogOutcome::Stay);
            }
            "choose_another_confirmation" => {
                self.held_confirmation = None;
                self.dialog_error = None;
                self.uploads.clear(CONFIRM_UPLOAD);
                return Ok(DialogOutcome::Stay);
            }
            "cancel_edit" => {
                let values = params::form_values_checked(v, "cancel", params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?;
                if let Some(reason) = values.get("reason") {
                    self.cancel_reason = reason.clone();
                }
                return Ok(DialogOutcome::Stay);
            }
            "open_export" => {
                if !can_batch {
                    return Ok(DialogOutcome::Stay);
                }
                self.reset();
                self.dialog = Some(Dialog::Export);
                let Some(company) = company(scope) else {
                    self.dialog_error = Some("Choose a company first.".into());
                    return Ok(DialogOutcome::Stay);
                };
                match pages
                    .payables
                    .preview_payment_batch_export(db, scope, company, batch_id)
                    .await
                {
                    Ok(preview) => self.export_preview = Some(preview),
                    Err(err) => {
                        self.dialog_error = Some(batch_error_message("The export preview", err)?);
                    }
                }
                return Ok(DialogOutcome::Stay);
            }
            "open_confirm" => {
                if !can_batch {
                    return Ok(DialogOutcome::Stay);
                }
                self.reset();
                self.dialog = Some(Dialog::Confirm);
                return Ok(DialogOutcome::Stay);
            }
            "open_cancel" => {
                if !can_batch {
                    return Ok(DialogOutcome::Stay);
                }
                self.reset();
                self.dialog = Some(Dialog::Cancel);
                return Ok(DialogOutcome::Stay);
            }
            "preview_confirmation" => {
                if !can_batch {
                    self.dialog_error =
                        Some("You do not have permission to confirm payment batches.".into());
                    return Ok(DialogOutcome::Stay);
                }
                if self.uploads.in_progress(CONFIRM_UPLOAD) {
                    self.dialog_error =
                        Some("Wait for the confirmation file upload to finish.".into());
                    return Ok(DialogOutcome::Stay);
                }
                let Some(uploaded) = self.uploads.consume(CONFIRM_UPLOAD).pop() else {
                    self.dialog_error = Some("Choose the bank confirmation file first.".into());
                    return Ok(DialogOutcome::Stay);
                };
                let Some(company) = company(scope) else {
                    self.dialog_error = Some("Choose a company first.".into());
                    return Ok(DialogOutcome::Stay);
                };
                let input = BatchConfirmationInput {
                    file_name: uploaded.name.clone(),
                    content_type: (!uploaded.content_type.trim().is_empty())
                        .then(|| uploaded.content_type.clone()),
                    bytes: uploaded.bytes.clone(),
                };
                match pages
                    .payables
                    .preview_payment_batch_confirmation(db, scope, company, batch_id, &input)
                    .await
                {
                    Ok(preview) => {
                        self.dialog_error = None;
                        self.held_confirmation = Some(HeldConfirmation {
                            file_name: uploaded.name,
                            content_type: preview.content_type.clone(),
                            bytes: uploaded.bytes,
                            preview,
                        });
                    }
                    Err(err) => {
                        self.dialog_error =
                            Some(batch_error_message("The confirmation file", err)?);
                    }
                }
                return Ok(DialogOutcome::Stay);
            }
            "export_payment_batch" | "confirm_payment_batch" | "cancel_payment_batch" => {}
            _ => return Err(Error::Invalid),
        }

        let Some(company) = company(scope) else {
            self.dialog_error = Some("Choose a company first.".into());
            return Ok(DialogOutcome::Stay);
        };
        let (contract, input, doing, success) = match event {
            "export_payment_batch" => (
                "finance.payables.payment_batch.export",
                json!({"company_id": company, "batch_id": batch_id}),
                "The export",
                "Payment file exported and ready to download.",
            ),
            "confirm_payment_batch" => {
                let Some(held) = &self.held_confirmation else {
                    self.dialog_error = Some("Choose and review a confirmation file first.".into());
                    return Ok(DialogOutcome::Stay);
                };
                (
                    "finance.payables.payment_batch.confirm",
                    json!({
                        "company_id": company,
                        "batch_id": batch_id,
                        "file_name": held.file_name,
                        "content_type": held.content_type,
                        "content_base64": BASE64.encode(&held.bytes),
                    }),
                    "The confirmation import",
                    "Bank confirmation recorded.",
                )
            }
            _ => {
                let values = params::form_values_checked(v, "cancel", params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?;
                if let Some(reason) = values.get("reason") {
                    self.cancel_reason = reason.clone();
                }
                (
                    "finance.payables.payment_batch.cancel",
                    json!({
                        "company_id": company,
                        "batch_id": batch_id,
                        "reason": self.cancel_reason.trim(),
                    }),
                    "Cancelling the batch",
                    "Payment batch cancelled.",
                )
            }
        };

        match pages
            .write(db, scope, credential, event, contract, input)
            .await?
        {
            Written::Done(_) => {
                self.reset();
                Ok(DialogOutcome::Completed(success.to_owned()))
            }
            Written::Forbidden => {
                self.dialog_error = Some("You do not have permission to do that.".into());
                Ok(DialogOutcome::Stay)
            }
            Written::Changed => {
                self.dialog_error = Some(format!(
                    "{doing} did not go through because the batch changed. Reload the page and try again."
                ));
                Ok(DialogOutcome::Changed)
            }
            Written::Fields(fields) => {
                self.dialog_error = Some(f::refused(doing, &fields));
                Ok(DialogOutcome::Stay)
            }
        }
    }
}

fn batch_error_message(doing: &str, err: PayablesError) -> Result<String> {
    match err {
        PayablesError::Failed(e)
        | PayablesError::Ledger(bilibi_finance_ledger::LedgerError::Failed(e)) => Err(e),
        PayablesError::Unauthorized
        | PayablesError::Ledger(bilibi_finance_ledger::LedgerError::Unauthorized) => {
            Ok("You do not have permission to do that.".into())
        }
        PayablesError::CompanyArchived
        | PayablesError::Ledger(bilibi_finance_ledger::LedgerError::CompanyArchived) => {
            Ok("This company is archived.".into())
        }
        PayablesError::Invalid(fields) => {
            let text = fields
                .into_iter()
                .map(|fe| fe.message)
                .collect::<Vec<_>>()
                .join(" ");
            Ok(format!("{doing} could not be read: {text}"))
        }
        other => Ok(format!("{doing} did not go through: {other}")),
    }
}

#[derive(Template)]
#[template(
    source = r#"<div class="mt-4 space-y-4">{{ alert|safe }}{{ content|safe }}{{ actions|safe }}</div>"#,
    ext = "html"
)]
struct DialogStack {
    alert: Html,
    content: Html,
    actions: Html,
}

#[derive(Template)]
#[template(
    source = r#"<div class="space-y-3">{{ facts|safe }}{% if !snippet.is_empty() %}<div class="space-y-1"><div class="text-xs font-medium text-ink-muted">File preview</div><pre id="batch-export-preview-snippet" class="max-h-48 overflow-auto bg-surface-sunken p-3 text-xs text-ink">{{ snippet }}</pre></div>{% endif %}</div>"#,
    ext = "html"
)]
struct ExportPreviewBody {
    facts: Html,
    snippet: String,
}

#[derive(Template)]
#[template(
    source = r#"<form id="batch-confirm-upload-form" data-event="preview_confirmation" class="mt-4 space-y-4">{{ alert|safe }}{{ upload|safe }}{{ actions|safe }}</form>"#,
    ext = "html"
)]
struct ConfirmUploadStep {
    alert: Html,
    upload: Html,
    actions: Html,
}

struct ConfirmPreviewRow {
    line_number: i32,
    party_name: String,
    payment_number: i64,
    amount: String,
    status: Html,
    note: String,
}

#[derive(Template)]
#[template(
    source = r#"<div class="mt-4 space-y-4">{{ alert|safe }}{{ facts|safe }}<div id="batch-confirm-preview-rows" class="max-h-60 divide-y divide-line overflow-y-auto border-y border-line">{% for row in rows %}<div class="flex flex-wrap items-center justify-between gap-3 px-3 py-2"><div class="min-w-0 flex-1"><div class="font-medium text-ink-strong">#{{ row.line_number }} · {{ row.party_name }} (Payment #{{ row.payment_number }})</div><div class="text-xs text-ink-muted">{{ row.note }}</div></div><div class="flex shrink-0 items-center gap-3"><span class="tabular-nums font-medium text-ink-strong">{{ row.amount }}</span>{{ row.status|safe }}</div></div>{% endfor %}</div>{{ actions|safe }}</div>"#,
    ext = "html"
)]
struct ConfirmReviewStep {
    alert: Html,
    facts: Html,
    rows: Vec<ConfirmPreviewRow>,
    actions: Html,
}

#[derive(Template)]
#[template(
    source = r#"<form id="batch-cancel-form" data-event="cancel_edit" data-change data-submit-event="cancel_payment_batch" class="mt-4 space-y-4">{{ alert|safe }}{{ reason|safe }}{{ actions|safe }}</form>"#,
    ext = "html"
)]
struct CancelForm {
    alert: Html,
    reason: Html,
    actions: Html,
}
