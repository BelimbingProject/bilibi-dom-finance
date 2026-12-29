//! Dialogs for a customer prepayment deposit: allocate to issued invoices,
//! reverse an unallocated deposit, and reverse an allocation.
use super::super::{
    documents::reference,
    format::{self as f, Errors},
    render, SETTINGS,
};
use super::{AllocDraft, Deposit};
use crate::{Document, Prepayment as Record};
use bilibi_database::Result;
use bilibi_ui::{
    Alert, Button, ButtonVariant, Field, Form, Html, InputKind, ModalWidth, StatusKind,
};
use std::collections::HashMap;

impl Deposit {
    pub(super) fn eligible_invoices<'a>(&'a self, p: &Record) -> Vec<&'a Document> {
        let mut open: Vec<&Document> = self
            .documents
            .iter()
            .filter(|d| {
                d.kind == "invoice"
                    && d.status == "issued"
                    && d.currency_code == p.currency_code
                    && d.outstanding.is_some_and(|m| m.is_positive())
            })
            .collect();
        open.sort_by(|a, b| (&a.due_date, a.id).cmp(&(&b.due_date, b.id)));
        open
    }

    pub(super) fn allocate_dialog(&self, p: &Record, draft: &AllocDraft) -> Result<Html> {
        let mut open = self.eligible_invoices(p);
        open.sort_by_key(|invoice| !draft.amounts.contains_key(&invoice.id));
        let txn_fig = f::Figures::for_currency(&p.currency_code, p.currency_minor_units);
        let mut labels = vec![
            (
                "allocation_date".to_owned(),
                "receivables-allocate-allocation_date".to_owned(),
                "Date applied".to_owned(),
            ),
            (
                "reference".to_owned(),
                "receivables-allocate-reference".to_owned(),
                "Reference".to_owned(),
            ),
            (
                "description".to_owned(),
                "receivables-allocate-description".to_owned(),
                "Description".to_owned(),
            ),
            (
                "allocations".to_owned(),
                "deposit-allocate-form".to_owned(),
                "Allocations".to_owned(),
            ),
            (
                "prepayment_id".to_owned(),
                "deposit-allocate-form".to_owned(),
                "Deposit".to_owned(),
            ),
            (
                "realized_fx_gain_account_id".to_owned(),
                "deposit-allocate-form".to_owned(),
                "Realized FX gain account".to_owned(),
            ),
            (
                "realized_fx_loss_account_id".to_owned(),
                "deposit-allocate-form".to_owned(),
                "Realized FX loss account".to_owned(),
            ),
        ];
        for (idx, &doc_id) in draft.doc_ids.iter().enumerate() {
            let inv_ref = self
                .documents
                .iter()
                .find(|d| d.id == doc_id)
                .map_or_else(|| format!("Invoice #{doc_id}"), reference);
            let el = format!("receivables-allocate-inv-{doc_id}");
            labels.push((
                format!("allocations.{idx}.amount"),
                el.clone(),
                format!("Amount for {inv_ref}"),
            ));
            labels.push((format!("allocations.{idx}.document_id"), el, inv_ref));
        }
        let mut fields = render(draft.errors.summary("deposit-allocate-errors", &labels))?;
        let needs_settings = draft.errors.0.contains_key("realized_fx_gain_account_id")
            || draft.errors.0.contains_key("realized_fx_loss_account_id")
            || draft
                .errors
                .0
                .values()
                .flatten()
                .any(|m| m.contains("Receivables settings"));
        if needs_settings {
            let mut text = Html::text("Set the missing account in ");
            text.push(&f::link(SETTINGS, "Receivables settings")?);
            text.push(&Html::text(", then try again."));
            fields.push(&render(Alert {
                kind: StatusKind::Warning,
                id: "deposit-allocate-settings-link",
                body: text,
                ..Alert::default()
            })?);
        }
        fields.push(&render(
            Field::in_form("alloc", "allocation_date")
                .id("receivables-allocate-allocation_date")
                .label("Date applied")
                .kind(InputKind::Date)
                .required()
                .value(&draft.allocation_date)
                .errors(draft.errors.under("allocation_date", "Date applied")),
        )?);
        fields.push(&render(
            Field::in_form("alloc", "reference")
                .id("receivables-allocate-reference")
                .label("Reference")
                .value(&draft.reference)
                .errors(draft.errors.under("reference", "Reference")),
        )?);
        fields.push(&render(
            Field::in_form("alloc", "description")
                .id("receivables-allocate-description")
                .label("Description")
                .value(&draft.description)
                .errors(draft.errors.under("description", "Description")),
        )?);

        if open.is_empty() {
            fields.push(&Html::text(&format!(
                "This customer has no open invoices in {}.",
                p.currency_code
            )));
        } else {
            for inv in &open {
                let inv_ref = reference(inv);
                let owed = inv.outstanding.unwrap_or_default();
                let label = format!(
                    "{} · due {} · owed {} {}",
                    inv_ref,
                    bilibi_finance_ledger::dates::display_text(f::optional(&inv.due_date)),
                    txn_fig.money(owed),
                    p.currency_code,
                );
                let mut inv_errors = Vec::new();
                for (idx, &doc_id) in draft.doc_ids.iter().enumerate() {
                    if doc_id == inv.id {
                        inv_errors.extend(draft.errors.under(
                            &format!("allocations.{idx}.amount"),
                            &format!("Amount for {inv_ref}"),
                        ));
                        inv_errors.extend(
                            draft
                                .errors
                                .under(&format!("allocations.{idx}.document_id"), &inv_ref),
                        );
                    }
                }
                let val = draft.amounts.get(&inv.id).map(String::as_str).unwrap_or("");
                fields.push(&render(
                    Field::in_form("alloc", &format!("inv_{}", inv.id))
                        .id(format!("receivables-allocate-inv-{}", inv.id))
                        .label(&label)
                        .placeholder("0.00")
                        .value(val)
                        .attr("inputmode", "decimal")
                        .errors(inv_errors),
                )?);
            }
        }

        let actions = if open.is_empty() {
            f::actions(render(Button {
                id: "deposit-allocate-cancel",
                button_type: "button",
                variant: ButtonVariant::Secondary,
                event: "cancel_modal",
                body: Html::text("Close"),
                ..Button::default()
            })?)?
        } else {
            let mut btns = render(Button {
                id: "deposit-allocate-cancel",
                button_type: "button",
                variant: ButtonVariant::Secondary,
                event: "cancel_modal",
                body: Html::text("Cancel"),
                ..Button::default()
            })?;
            btns.push(&render(Button {
                id: "deposit-allocate-submit",
                button_type: "submit",
                variant: ButtonVariant::Primary,
                working: "Applying…",
                body: Html::text("Apply deposit"),
                ..Button::default()
            })?);
            f::actions(btns)?
        };
        let form = render(Form {
            id: "deposit-allocate-form",
            event: "save_allocation",
            change: false,
            class: "mt-4",
            body: fields,
            actions,
        })?;
        f::modal(
            "deposit-allocate-modal",
            &format!("Apply {}", p.prepayment_reference),
            &format!(
                "{} {} left to apply.",
                txn_fig.money(p.remaining_amount),
                p.currency_code
            ),
            "cancel_modal",
            ModalWidth::Wide,
            &self.flash,
            form,
        )
    }

    pub(super) fn reverse_deposit_dialog(
        &self,
        p: &Record,
        values: &HashMap<String, String>,
        errors: &Errors,
    ) -> Result<Html> {
        let labels = vec![
            (
                "reversal_date".to_owned(),
                "receivables-reverse-reversal_date".to_owned(),
                "Reversal date".to_owned(),
            ),
            (
                "reason".to_owned(),
                "receivables-reverse-reason".to_owned(),
                "Reason".to_owned(),
            ),
            (
                "prepayment_id".to_owned(),
                "deposit-reverse-form".to_owned(),
                "Deposit".to_owned(),
            ),
        ];
        let mut fields = render(errors.summary("deposit-reverse-errors", &labels))?;
        fields.push(&render(
            Field::in_form("rev", "reversal_date")
                .id("receivables-reverse-reversal_date")
                .label("Reversal date")
                .kind(InputKind::Date)
                .required()
                .value(
                    values
                        .get("reversal_date")
                        .map(String::as_str)
                        .unwrap_or(""),
                )
                .errors(errors.under("reversal_date", "Reversal date")),
        )?);
        fields.push(&render(
            Field::in_form("rev", "reason")
                .id("receivables-reverse-reason")
                .label("Reason")
                .required()
                .value(values.get("reason").map(String::as_str).unwrap_or(""))
                .errors(errors.under("reason", "Reason")),
        )?);
        let mut btns = render(Button {
            id: "deposit-reverse-cancel",
            button_type: "button",
            variant: ButtonVariant::Secondary,
            event: "cancel_modal",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        btns.push(&render(Button {
            id: "deposit-reverse-submit",
            button_type: "submit",
            variant: ButtonVariant::Danger,
            working: "Reversing…",
            body: Html::text("Reverse deposit"),
            ..Button::default()
        })?);
        let form = render(Form {
            id: "deposit-reverse-form",
            event: "reverse_deposit",
            change: false,
            class: "mt-4",
            body: fields,
            actions: f::actions(btns)?,
        })?;
        f::modal(
            "deposit-reverse-modal",
            &format!("Reverse {}", p.prepayment_reference),
            "Posts a mirror ledger entry reversing this unallocated customer deposit.",
            "cancel_modal",
            ModalWidth::Narrow,
            &self.flash,
            form,
        )
    }

    pub(super) fn reverse_alloc_dialog(
        &self,
        alloc_number: i64,
        values: &HashMap<String, String>,
        errors: &Errors,
    ) -> Result<Html> {
        let labels = vec![
            (
                "reversal_date".to_owned(),
                "receivables-alloc-rev-reversal_date".to_owned(),
                "Reversal date".to_owned(),
            ),
            (
                "reason".to_owned(),
                "receivables-alloc-rev-reason".to_owned(),
                "Reason".to_owned(),
            ),
            (
                "allocation_id".to_owned(),
                "deposit-alloc-reverse-form".to_owned(),
                "Allocation".to_owned(),
            ),
        ];
        let mut fields = render(errors.summary("alloc-reverse-errors", &labels))?;
        fields.push(&render(
            Field::in_form("rev", "reversal_date")
                .id("receivables-alloc-rev-reversal_date")
                .label("Reversal date")
                .kind(InputKind::Date)
                .required()
                .value(
                    values
                        .get("reversal_date")
                        .map(String::as_str)
                        .unwrap_or(""),
                )
                .errors(errors.under("reversal_date", "Reversal date")),
        )?);
        fields.push(&render(
            Field::in_form("rev", "reason")
                .id("receivables-alloc-rev-reason")
                .label("Reason")
                .required()
                .value(values.get("reason").map(String::as_str).unwrap_or(""))
                .errors(errors.under("reason", "Reason")),
        )?);
        let mut btns = render(Button {
            id: "deposit-alloc-reverse-cancel",
            button_type: "button",
            variant: ButtonVariant::Secondary,
            event: "cancel_modal",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        btns.push(&render(Button {
            id: "deposit-alloc-reverse-submit",
            button_type: "submit",
            variant: ButtonVariant::Danger,
            working: "Reversing…",
            body: Html::text("Reverse allocation"),
            ..Button::default()
        })?);
        let form = render(Form {
            id: "deposit-alloc-reverse-form",
            event: "reverse_allocation",
            change: false,
            class: "mt-4",
            body: fields,
            actions: f::actions(btns)?,
        })?;
        f::modal(
            "deposit-alloc-reverse-modal",
            &format!("Reverse allocation #{alloc_number}"),
            "Restores both this deposit's remaining balance and the allocated invoices.",
            "cancel_modal",
            ModalWidth::Narrow,
            &self.flash,
            form,
        )
    }
}
