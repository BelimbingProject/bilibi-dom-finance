//! Reject and reverse confirmation dialog view for a Payables payment request.
use crate::PaymentRequest;
use askama::Template;
use bilibi_ui::{ButtonVariant, Field, InputKind};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Dialog {
    Reject,
    Reverse,
}

#[derive(Template)]
#[template(path = "payment_dialog.html")]
pub(super) struct DialogView {
    modal_id: String,
    form_id: String,
    close_id: String,
    confirm_id: String,
    title: &'static str,
    description: &'static str,
    event: &'static str,
    cancel: &'static str,
    confirm: &'static str,
    working: &'static str,
    variant: ButtonVariant,
    fields: Vec<Field>,
}

pub(super) fn dialog_view(
    kind: Dialog,
    r: &PaymentRequest,
    date: &str,
    description: &str,
    reason: &str,
) -> DialogView {
    let reverse = kind == Dialog::Reverse;
    let base = if reverse {
        "payables-payment-reverse"
    } else {
        "payables-payment-reject"
    };
    let mut fields = Vec::new();
    if reverse {
        fields.push(
            Field::in_form("dialog", "date")
                .id(format!("{base}-date"))
                .kind(InputKind::Date)
                .label("Reversal date")
                .value(date.to_owned())
                .hint(format!(
                    "Not before {}.",
                    bilibi_finance_ledger::dates::display(r.payment_date)
                ))
                .required(),
        );
        fields.push(
            Field::in_form("dialog", "description")
                .id(format!("{base}-description"))
                .label("Description (optional)")
                .value(description.to_owned())
                .attr("maxlength", "500"),
        );
    } else {
        fields.push(
            Field::in_form("dialog", "reason")
                .id(format!("{base}-reason"))
                .kind(InputKind::Textarea)
                .label("Reason (1 to 500 characters)")
                .value(reason.to_owned())
                .attr("maxlength", "500")
                .required(),
        );
    }
    DialogView {
        modal_id: format!("{base}-modal"),
        form_id: format!("{base}-form"),
        close_id: format!("{base}-close"),
        confirm_id: format!("{base}-confirm"),
        title: if reverse {
            "Reverse this payment"
        } else {
            "Reject this request"
        },
        description: if reverse {
            "Posts the exact opposite entry once, and the bills are owed again from the reversal date. It cannot be undone."
        } else {
            "The request stays on record as rejected and nothing is paid; it cannot be undone."
        },
        event: if reverse {
            "reverse_payment"
        } else {
            "reject_payment"
        },
        cancel: if reverse {
            "Keep payment"
        } else {
            "Keep request"
        },
        confirm: if reverse {
            "Reverse payment"
        } else {
            "Reject request"
        },
        working: if reverse {
            "Reversing…"
        } else {
            "Rejecting…"
        },
        variant: ButtonVariant::Danger,
        fields,
    }
}
