//! Templates and flash helpers for `BillLive` dialogs and sections.
use super::super::{format as f, Written};
use crate::{Document, PayablesError};
use askama::Template;
use bilibi_ui::{ButtonVariant, Field, FlashMap, Html, StatusKind};
use serde_json::Value;

pub(super) fn exception_flash(written: Written) -> (StatusKind, String) {
    match written {
        Written::Done(_) => (
            StatusKind::Success,
            "Match exceptions approved; the bill may now be posted.".into(),
        ),
        Written::Forbidden => (
            StatusKind::Error,
            f::refusal("approve_exception", PayablesError::Unauthorized),
        ),
        Written::Changed => (
            StatusKind::Error,
            "The exceptions could not be approved. Please try again.".into(),
        ),
        Written::Fields(fields) if fields.contains_key("reason") => (
            StatusKind::Error,
            f::refusal(
                "approve_exception",
                PayablesError::Invalid(vec![bilibi_finance_ledger::FieldError::new(
                    "reason",
                    "can't be blank",
                )]),
            ),
        ),
        Written::Fields(fields) => {
            let base = fields
                .get("base")
                .and_then(|messages| messages.first())
                .map(String::as_str)
                .unwrap_or("");
            let error = match base {
                "The bill is not held" => PayablesError::NotHeld,
                "The bill's match exceptions are already approved" => {
                    PayablesError::AlreadyApproved
                }
                "The bill was held again since; review the new figures" => PayablesError::StaleHold,
                "Someone else must approve this, because you prepared it or acted for the person who did." => {
                    PayablesError::Ledger(bilibi_finance_ledger::LedgerError::SamePerson)
                }
                "This company is archived and read-only" => PayablesError::CompanyArchived,
                "Invalid option" => PayablesError::InvalidOption,
                "Not found" => PayablesError::DocumentNotFound,
                "Access denied" => PayablesError::Unauthorized,
                _ => {
                    return (
                        StatusKind::Error,
                        if base.is_empty() {
                            "The exceptions could not be approved. Please try again.".into()
                        } else {
                            format!("The exceptions could not be approved ({base}).")
                        },
                    );
                }
            };
            (StatusKind::Error, f::refusal("approve_exception", error))
        }
    }
}

/// What approving did: it posts in the same press, and says why when it
/// could not (`NotPosted`, as the contract answers it).
pub(super) fn approved(d: Option<&Document>, not_posted: &Value) -> (StatusKind, String) {
    let kind = d.map_or("Bill", |d| f::kind(&d.document_type));
    match not_posted["reason"].as_str() {
        None => match d.and_then(|d| d.document_number) {
            Some(number) => (
                StatusKind::Success,
                format!("{kind} approved and posted as #{number}."),
            ),
            None => (StatusKind::Success, format!("{kind} approved.")),
        },
        Some("match") => (
            StatusKind::Warning,
            format!("{kind} approved. It differs from its purchase order, so it is not posted yet. Press Post to see the differences."),
        ),
        Some("permission") => (
            StatusKind::Success,
            format!("{kind} approved. Someone who may post bills can post it now."),
        ),
        Some(_) => (
            StatusKind::Warning,
            format!(
                "{kind} approved, but not posted. {}",
                not_posted["message"].as_str().unwrap_or_default()
            ),
        ),
    }
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% import "feedback.html" as feedback %}{% call feedback::flash_group(messages=flash) %}{% endcall %}{% call ui::page(id="payables-bill", variant=bilibi_ui::PageVariant::Detail) %}{{ missing|safe }}{% endcall %}"#,
    ext = "html"
)]
pub(super) struct Missing<'a> {
    pub flash: FlashMap<'a>,
    pub missing: Html,
}

#[derive(Template)]
#[template(
    source = r#"<a href="/finance/payables/bills/{{ record }}" class="text-action hover:underline">Bill #{{ record }}</a>"#,
    ext = "html"
)]
pub(super) struct Corrects {
    pub record: i64,
}

#[derive(Template)]
#[template(path = "bill_attention.html")]
pub(super) struct Attention {
    pub review_needed: bool,
    pub approved: bool,
    pub has_match: bool,
    pub exceptions: Vec<ExceptionView>,
    pub reviews: Vec<String>,
}

pub(super) struct ExceptionView {
    pub line: i32,
    pub code: String,
    pub detail: String,
}

#[derive(Template)]
#[template(
    source = r#"{% for detail in details %}{% if !compact || loop.first %}<span class="block text-xs text-ink">{{ detail }}</span>{% endif %}{% endfor %}"#,
    ext = "html"
)]
pub(super) struct MatchResult<'a> {
    pub details: Vec<&'a str>,
    pub compact: bool,
}

#[derive(Template)]
#[template(path = "bill_dialog.html")]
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
    reason_field: Field,
}

impl DialogView {
    pub(super) fn new(kind: &str, reason: &str) -> Self {
        let exception = kind == "approve-exception";
        let base = format!("payables-bill-{kind}");
        Self {
            modal_id: format!("{base}-modal"),
            form_id: format!("{base}-form"),
            close_id: format!("{base}-close"),
            confirm_id: format!("{base}-confirm"),
            title: if exception {
                "Approve the match exceptions"
            } else {
                "Void this document"
            },
            description: if exception {
                "The bill may then be posted over the exceptions its last hold recorded. The approval is kept with your name and the reason."
            } else {
                "The document stays on record as voided and cannot be approved or posted; it cannot be undone."
            },
            event: if exception {
                "approve_exception"
            } else {
                "void"
            },
            cancel: if exception {
                "Keep held"
            } else {
                "Keep document"
            },
            confirm: if exception {
                "Approve exceptions"
            } else {
                "Void document"
            },
            working: if exception {
                "Approving…"
            } else {
                "Voiding…"
            },
            variant: if exception {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Danger
            },
            reason_field: Field::in_form("dialog", "reason")
                .id(format!("{base}-reason"))
                .kind(bilibi_ui::InputKind::Textarea)
                .label("Reason (1 to 500 characters)")
                .value(reason)
                .attr("maxlength", "500")
                .required(),
        }
    }
}
