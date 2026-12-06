//! Dialogs for a supplier prepayment advance: allocate to posted bills,
//! reverse an unallocated advance, and reverse an allocation.
use super::super::{format as f, fx, render};
use super::{AdvancePage, Dialog};
use crate::Prepayment;
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{dates, MinorUnits};
use bilibi_ui::{
    error_sentence, Alert, Button, ButtonVariant, ErrorSummary, Field, Form, Html, InputKind,
    Modal, ModalWidth, StatusKind,
};
use std::collections::BTreeMap;

impl AdvancePage {
    pub(super) fn render_dialog(
        &self,
        p: &Prepayment,
        txn_units: Option<MinorUnits>,
    ) -> Result<Option<Html>> {
        let Some(dialog) = &self.dialog else {
            return Ok(None);
        };
        let html = match dialog {
            Dialog::Allocate {
                allocation_date,
                reference,
                description,
                amounts,
                doc_ids,
                errors,
                notice,
            } => {
                let mut body = Html::EMPTY;
                if let Some(n) = notice {
                    body.push(&render(Alert {
                        id: "payables-advance-alloc-notice",
                        kind: StatusKind::Error,
                        class: "mb-3",
                        body: Html::text(n),
                    })?);
                }
                let field_err = |k: &str, label: &str| -> Vec<String> {
                    errors
                        .get(k)
                        .into_iter()
                        .flatten()
                        .map(|m| error_sentence(label, m))
                        .collect()
                };
                let mut summary = ErrorSummary::new("payables-advance-alloc-errors");
                let mut has_summary = false;
                let mut alerts = Vec::new();
                for (path, msgs) in errors {
                    let mapped: Option<(String, String)> = match path.as_str() {
                        "allocation_date" => Some((
                            "payables-advance-alloc-date".into(),
                            "Allocation date".into(),
                        )),
                        "allocations" => {
                            Some(("payables-advance-alloc-bills".into(), "Allocations".into()))
                        }
                        "reference" => Some((
                            "payables-advance-alloc-reference".into(),
                            "Reference".into(),
                        )),
                        "description" => Some((
                            "payables-advance-alloc-description".into(),
                            "Description".into(),
                        )),
                        other => other
                            .strip_prefix("allocations.")
                            .and_then(|r| r.split_once('.'))
                            .and_then(|(idx_str, field)| {
                                idx_str
                                    .parse::<usize>()
                                    .ok()
                                    .and_then(|i| doc_ids.get(i))
                                    .map(|&doc_id| {
                                        let bill_short = self.bill_short_label(doc_id);
                                        let label = if field == "amount" {
                                            format!("Amount for {bill_short}")
                                        } else {
                                            bill_short
                                        };
                                        (format!("payables-advance-alloc-bill-{doc_id}"), label)
                                    })
                            }),
                    };
                    match mapped {
                        Some((el, label)) => {
                            for m in msgs {
                                summary.push(el.as_str(), error_sentence(&label, m));
                                has_summary = true;
                            }
                        }
                        None => {
                            for m in msgs {
                                alerts.push(f::alert_sentence(path, m));
                            }
                        }
                    }
                }
                if has_summary {
                    body.push(&render(summary)?);
                }
                if !alerts.is_empty() {
                    body.push(&render(Alert {
                        id: "payables-advance-alloc-base-error",
                        kind: StatusKind::Error,
                        class: "mb-3",
                        body: Html::text(&alerts.join(" ")),
                    })?);
                }
                let rem_display = format!(
                    "Remaining to allocate: {} {}",
                    fx::display_amount(p.remaining_amount, txn_units),
                    p.currency_code
                );
                body.push(&render(Alert {
                    id: "payables-advance-alloc-remaining",
                    kind: StatusKind::Info,
                    class: "mb-3",
                    body: Html::text(&rem_display),
                })?);

                if self.open_bills.is_empty() {
                    body.push(&render(Alert {
                        id: "payables-advance-alloc-no-bills",
                        kind: StatusKind::Warning,
                        class: "mb-3",
                        body: Html::text(&format!(
                            "No open posted {} bills found for {}.",
                            p.currency_code, p.party_name
                        )),
                    })?);
                    let close = render(Button {
                        id: "payables-advance-alloc-close",
                        button_type: "button",
                        event: "close_dialog",
                        body: Html::text("Close"),
                        ..Button::default()
                    })?;
                    return Ok(Some(render(Modal {
                        id: "advance-allocate-modal",
                        title: &format!("Allocate advance #{}", p.prepayment_number),
                        description: &format!("Apply open balance to {} bills.", p.party_name),
                        cancel_event: "close_dialog",
                        width: ModalWidth::Wide,
                        body: render(ModalBodyWithActions {
                            body,
                            actions: f::actions(close)?,
                        })?,
                        ..Modal::default()
                    })?));
                }

                body.push(&render(
                    Field::in_form("alloc", "allocation_date")
                        .id("payables-advance-alloc-date")
                        .label("Allocation date")
                        .kind(InputKind::Date)
                        .value(allocation_date)
                        .required()
                        .errors(field_err("allocation_date", "Allocation date")),
                )?);
                let mut bill_fields = Html::EMPTY;
                for b in &self.open_bills {
                    let val = amounts.get(&b.id).map(String::as_str).unwrap_or("");
                    let bill_short = format!("Bill {}", f::number(b.number));
                    let bill_label = format!(
                        "{}{} — issued {} (outstanding {} {})",
                        bill_short,
                        b.party_number
                            .as_deref()
                            .map(|n| format!(" ({n})"))
                            .unwrap_or_default(),
                        dates::display(b.issue_date),
                        fx::display_amount(b.outstanding, txn_units),
                        p.currency_code,
                    );
                    let mut bill_errors = Vec::new();
                    for (idx, &doc_id) in doc_ids.iter().enumerate() {
                        if doc_id == b.id {
                            bill_errors.extend(field_err(
                                &format!("allocations.{idx}.amount"),
                                &format!("Amount for {bill_short}"),
                            ));
                            bill_errors.extend(field_err(
                                &format!("allocations.{idx}.document_id"),
                                &bill_short,
                            ));
                        }
                    }
                    bill_fields.push(&render(
                        Field::in_form("alloc", &format!("bill_{}", b.id))
                            .id(format!("payables-advance-alloc-bill-{}", b.id))
                            .label(&bill_label)
                            .value(val)
                            .placeholder("0.00")
                            .attr("inputmode", "decimal")
                            .errors(bill_errors),
                    )?);
                }
                body.push(&render(BillsGroup {
                    id: "payables-advance-alloc-bills",
                    fields: bill_fields,
                })?);
                body.push(&render(
                    Field::in_form("alloc", "reference")
                        .id("payables-advance-alloc-reference")
                        .label("Reference")
                        .value(reference)
                        .attr("maxlength", "100")
                        .errors(field_err("reference", "Reference")),
                )?);
                body.push(&render(
                    Field::in_form("alloc", "description")
                        .id("payables-advance-alloc-description")
                        .label("Description")
                        .value(description)
                        .attr("maxlength", "500")
                        .errors(field_err("description", "Description")),
                )?);

                let mut actions = render(Button {
                    id: "payables-advance-alloc-cancel",
                    button_type: "button",
                    event: "close_dialog",
                    body: Html::text("Cancel"),
                    ..Button::default()
                })?;
                actions.push(&render(Button {
                    id: "payables-advance-alloc-save",
                    button_type: "submit",
                    variant: ButtonVariant::Primary,
                    working: "Allocating…",
                    body: Html::text("Allocate"),
                    ..Button::default()
                })?);
                render(Modal {
                    id: "advance-allocate-modal",
                    title: &format!("Allocate advance #{}", p.prepayment_number),
                    description: &format!(
                        "Apply open balance to posted {} bills for {}.",
                        p.currency_code, p.party_name
                    ),
                    cancel_event: "close_dialog",
                    width: ModalWidth::Wide,
                    body: Form {
                        id: "payables-advance-alloc-form",
                        event: "alloc_form_edit",
                        change: true,
                        class: "mt-4",
                        body,
                        actions: f::actions(actions)?,
                    }
                    .submit_event("save_advance_allocation")
                    .map_err(|_| Error::Internal)?,
                    ..Modal::default()
                })?
            }
            Dialog::ReverseAdvance {
                reversal_date,
                reason,
                errors,
                notice,
            } => self.render_reverse_modal(
                "advance-reverse-modal",
                &format!("Reverse advance #{}", p.prepayment_number),
                "Reverse this unallocated supplier advance and its journal entry.",
                "reverse_advance",
                reversal_date,
                reason,
                errors,
                notice.as_deref(),
            )?,
            Dialog::ReverseAllocation {
                allocation_number,
                reversal_date,
                reason,
                errors,
                notice,
                ..
            } => self.render_reverse_modal(
                "advance-alloc-reverse-modal",
                &format!("Reverse allocation #{allocation_number}"),
                "Reverse this allocation and restore both the advance balance and the bill balance.",
                "reverse_advance_allocation",
                reversal_date,
                reason,
                errors,
                notice.as_deref(),
            )?,
        };
        Ok(Some(html))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_reverse_modal(
        &self,
        modal_id: &str,
        title: &str,
        description: &str,
        submit_event: &str,
        reversal_date: &str,
        reason: &str,
        errors: &BTreeMap<String, Vec<String>>,
        notice: Option<&str>,
    ) -> Result<Html> {
        let mut body = Html::EMPTY;
        let summary_id = format!("{modal_id}-errors");
        let date_id = format!("{modal_id}-date");
        let reason_id = format!("{modal_id}-reason");
        let mut summary = ErrorSummary::new(&summary_id);
        let mut has_summary = false;
        let mut alerts = Vec::new();
        for (path, msgs) in errors {
            let mapped = match path.as_str() {
                "reversal_date" => Some((date_id.as_str(), "Reversal date")),
                "reason" => Some((reason_id.as_str(), "Reason")),
                _ => None,
            };
            match mapped {
                Some((el, label)) => {
                    for m in msgs {
                        summary.push(el, error_sentence(label, m));
                        has_summary = true;
                    }
                }
                None => {
                    for m in msgs {
                        alerts.push(f::alert_sentence(path, m));
                    }
                }
            }
        }
        if has_summary {
            body.push(&render(summary)?);
        }
        if let Some(n) = notice {
            body.push(&render(Alert {
                id: &format!("{modal_id}-notice"),
                kind: StatusKind::Error,
                class: "mb-3",
                body: Html::text(n),
            })?);
        }
        if !alerts.is_empty() {
            body.push(&render(Alert {
                id: &format!("{modal_id}-base"),
                kind: StatusKind::Error,
                class: "mb-3",
                body: Html::text(&alerts.join(" ")),
            })?);
        }
        let field_err = |k: &str, label: &str| -> Vec<String> {
            errors
                .get(k)
                .into_iter()
                .flatten()
                .map(|m| error_sentence(label, m))
                .collect()
        };
        body.push(&render(
            Field::in_form("rev", "reversal_date")
                .id(format!("{modal_id}-date"))
                .label("Reversal date")
                .kind(InputKind::Date)
                .value(reversal_date)
                .required()
                .errors(field_err("reversal_date", "Reversal date")),
        )?);
        body.push(&render(
            Field::in_form("rev", "reason")
                .id(format!("{modal_id}-reason"))
                .label("Reason")
                .value(reason)
                .required()
                .attr("maxlength", "500")
                .errors(field_err("reason", "Reason")),
        )?);
        let mut actions = render(Button {
            id: &format!("{modal_id}-cancel"),
            button_type: "button",
            event: "close_dialog",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: &format!("{modal_id}-confirm"),
            button_type: "submit",
            variant: ButtonVariant::Danger,
            working: "Reversing…",
            body: Html::text("Reverse"),
            ..Button::default()
        })?);
        render(Modal {
            id: modal_id,
            title,
            description,
            cancel_event: "close_dialog",
            width: ModalWidth::Narrow,
            body: Form {
                id: &format!("{modal_id}-form"),
                event: "rev_form_edit",
                change: true,
                class: "mt-4",
                body,
                actions: f::actions(actions)?,
            }
            .submit_event(submit_event)
            .map_err(|_| Error::Internal)?,
            ..Modal::default()
        })
    }
}

#[derive(Template)]
#[template(
    source = r#"<div id="{{ id }}" class="space-y-3">{{ fields|safe }}</div>"#,
    ext = "html"
)]
struct BillsGroup {
    id: &'static str,
    fields: Html,
}

#[derive(Template)]
#[template(
    source = r#"<div class="mt-4">{{ body|safe }}<div class="mt-4">{{ actions|safe }}</div></div>"#,
    ext = "html"
)]
struct ModalBodyWithActions {
    body: Html,
    actions: Html,
}
