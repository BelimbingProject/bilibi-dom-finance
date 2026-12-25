//! BillLive and BillsLive's labels, numeric normalization and refusal copy.
use crate::{Document, MatchEvent, PayablesError, Tolerance, ToleranceKind};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::{DisplayContext, Format, Precision};
use bilibi_finance_ledger::LedgerError;
use bilibi_ui::{Badge, BadgeKind, Html};
use rust_decimal::Decimal;

pub(super) fn kind(document_type: &str) -> &'static str {
    if document_type == "opening_credit" {
        "Supplier credit"
    } else if document_type == "bill" {
        "Bill"
    } else {
        "Debit note"
    }
}
pub(super) fn opening_item_kind(kind: &str) -> &str {
    match kind {
        "supplier_credit" => "Supplier credit",
        "bill" => "Bill",
        _ => kind,
    }
}
pub(super) fn number(number: Option<i64>) -> String {
    number.map_or_else(|| "—".into(), |n| format!("#{n}"))
}
/// Document number with a short kind prefix for non-bills (`#28`, `DN #3`,
/// `Credit #1`) so interleaved sequences on the Bills list read clearly.
pub(super) fn typed_number(document_type: &str, number: Option<i64>) -> String {
    let Some(n) = number else {
        return "—".into();
    };
    match document_type {
        "debit_note" => format!("DN #{n}"),
        "opening_credit" => format!("Credit #{n}"),
        _ => format!("#{n}"),
    }
}
pub(super) fn quantity(n: Decimal) -> String {
    let n = n.normalize();
    bilibi_locale::money(n, n.scale())
}
pub(super) fn decimal(n: Option<Decimal>) -> String {
    n.map_or_else(|| "—".into(), quantity)
}
pub(super) fn optional(text: &Option<String>) -> &str {
    text.as_deref().unwrap_or("—")
}
pub(super) fn status(status: &str) -> Result<Html> {
    badge(
        status,
        match status {
            "posted" => BadgeKind::Success,
            "held" => BadgeKind::Warning,
            "voided" => BadgeKind::Danger,
            _ => BadgeKind::Neutral,
        },
        true,
    )
}
pub(super) fn match_label(status: &str) -> &'static str {
    match status {
        "pending" => "not yet matched",
        "held" => "held",
        "exception_approved" => "exception approved",
        "matched" => "matched",
        "posted_with_exceptions" => "posted with exceptions",
        "review_needed" => "review needed",
        _ => "—",
    }
}
pub(super) fn match_badge(status: &str, prefix: &str) -> Result<Html> {
    badge(
        &format!("{prefix}{}", match_label(status)),
        match status {
            "held" | "posted_with_exceptions" | "review_needed" => BadgeKind::Warning,
            "matched" => BadgeKind::Success,
            _ => BadgeKind::Neutral,
        },
        true,
    )
}
pub(super) fn badge(text: &str, kind: BadgeKind, dot: bool) -> Result<Html> {
    super::render(Badge {
        kind,
        dot,
        class: "",
        body: Html::text(text),
    })
}
pub(super) fn last_match(d: &Document) -> Option<&MatchEvent> {
    d.match_events
        .iter()
        .rev()
        .find(|e| e.event != "exception_approved")
}
pub(super) fn exceptions(e: &MatchEvent) -> usize {
    e.lines.iter().map(|l| l.exceptions.len()).sum()
}
pub(super) fn tolerance(t: &Option<Tolerance>) -> String {
    match t {
        None => "exact".into(),
        Some(t) => format!(
            "{}{}",
            t.value.normalize(),
            if t.kind == ToleranceKind::Percent {
                "%"
            } else {
                ""
            }
        ),
    }
}

// Payables' PostgreSQL JSON timestamps have no offset; schema stamps UTC.
// Never interpret them in the browser's zone or silently replace a bad value.
pub(super) fn timestamp(at: &str) -> Result<jiff::Timestamp> {
    match at.parse::<jiff::Timestamp>() {
        Ok(ts) => Ok(ts),
        Err(_) => at
            .parse::<jiff::civil::DateTime>()
            .map_err(|_| Error::Internal)?
            .to_zoned(jiff::tz::TimeZone::UTC)
            .map_err(|_| Error::Internal)
            .map(|z| z.timestamp()),
    }
}

pub(super) fn time(display: &DisplayContext, id: &str, at: &str) -> Result<Html> {
    instant(display, id, at, Format::DateTime, "datetime")
}

/// The day of an instant, where a narrow cell has no room for the clock.
pub(super) fn day(display: &DisplayContext, id: &str, at: &str) -> Result<Html> {
    instant(display, id, at, Format::Date, "date")
}

fn instant(
    display: &DisplayContext,
    id: &str,
    at: &str,
    format: Format,
    format_name: &'static str,
) -> Result<Html> {
    let r = display.render(timestamp(at)?, format, Precision::Second);
    super::render(Time {
        format: format_name,
        element_id: id,
        iso: r.iso,
        text: r.text,
        company: r.company,
        utc: r.utc,
        mode: r.mode.as_str(),
    })
}

#[derive(Template)]
#[template(
    source = r#"<time id="{{ element_id }}" datetime="{{ iso }}" data-format="{{ format }}" data-precision="second" data-mode="{{ mode }}" data-text-company="{{ company }}" data-text-utc="{{ utc }}" data-follow-shell="true" data-hook="DateTime" class="tabular-nums">{{ text }}</time>"#,
    ext = "html"
)]
struct Time<'a> {
    format: &'static str,
    element_id: &'a str,
    iso: String,
    text: String,
    company: String,
    utc: String,
    mode: &'static str,
}

pub(super) fn refusal(action: &str, error: PayablesError) -> String {
    use PayablesError::*;
    // The ledger's own access and archive refusals read as the page's
    // (Bilimbi's ledger answers the same `:unauthorized`/`:company_archived`).
    let error = match error {
        Ledger(LedgerError::Unauthorized) => Unauthorized,
        Ledger(LedgerError::CompanyArchived) => CompanyArchived,
        other => other,
    };
    match (action, &error) {
        ("approve", NotDraft) => "Only a draft can be approved.".into(),
        ("approve", Ledger(LedgerError::SamePerson)) => "Someone else must approve this because the company requires separation of duties. For a one-person company, change the approval setting on Bookkeeping controls.".into(),
        ("approve", Unauthorized) => bilibi_ui::forbidden("approve documents"),
        ("post", NotApproved) => "Only an approved or held document can be posted.".into(),
        ("post", AlreadyPosted) => "This bill is already posted.".into(),
        ("post", Unauthorized) => bilibi_ui::forbidden("post documents"),
        ("approve" | "post", CompanyArchived) => "This company is archived.".into(),
        ("post", PayablesNotConfigured) => "Set the payable account in the payables settings first.".into(),
        ("post", ExceedsOutstanding) => "The debit note exceeds what is still owed on its bill.".into(),
        ("post", ExceedsBilledQuantity) => "The debit note takes back more than its bill billed on an order line.".into(),
        ("post", Ledger(LedgerError::Invalid(_))) => "The ledger refused the entry; check the accounts.".into(),
        ("approve_exception", NotHeld) => "Only a held bill has exceptions to approve.".into(),
        ("approve_exception", AlreadyApproved) => "These exceptions are already approved.".into(),
        ("approve_exception", StaleHold) => "The bill was matched again since this page loaded. Review the new figures and approve again.".into(),
        ("approve_exception", Ledger(LedgerError::SamePerson)) => "Someone else must approve these exceptions because the company requires separation of duties. For a one-person company, change the approval setting on Bookkeeping controls.".into(),
        ("approve_exception", Unauthorized) => bilibi_ui::forbidden("approve match exceptions"),
        ("void", NotVoidable) => "Only a draft, approved, or held document can be voided.".into(),
        ("void", Unauthorized) => bilibi_ui::forbidden("void documents"),
        ("approve_exception" | "void", Invalid(_)) => "Give a reason of 1 to 500 characters.".into(),
        _ => {
            let verb = match action {
                "approve" => "The document could not be approved",
                "post" => "The document could not be posted",
                "void" => "The document could not be voided",
                _ => "The exceptions could not be approved",
            };
            // Database failures may contain SQL or internals; never expose them.
            match error {
                Failed(_) | Ledger(LedgerError::Failed(_)) => format!("{verb}. Please try again."),
                other => format!("{verb} ({other})."),
            }
        }
    }
}

pub(super) fn request_status(status: &str) -> Result<Html> {
    let (label, kind) = match status {
        "submitted" => ("waiting for approval", BadgeKind::Neutral),
        "posted" => ("paid", BadgeKind::Success),
        "rejected" => ("rejected", BadgeKind::Danger),
        other => (other, BadgeKind::Neutral),
    };
    badge(label, kind, true)
}

pub(super) fn batch_status(
    status: &str,
    accepted: Option<i32>,
    rejected: Option<i32>,
) -> Result<Html> {
    match (status, accepted, rejected) {
        ("confirmed", Some(acc), Some(rej)) if rej > 0 => badge(
            &format!("confirmed · {acc} accepted, {rej} rejected"),
            BadgeKind::Warning,
            true,
        ),
        ("confirmed", _, _) => badge("confirmed", BadgeKind::Success, true),
        ("exported", Some(acc), Some(rej)) if acc > 0 || rej > 0 => badge(
            &format!("exported · {acc} accepted, {rej} rejected"),
            BadgeKind::Warning,
            true,
        ),
        ("exported", _, _) => badge("exported", BadgeKind::Warning, true),
        ("cancelled", _, _) => badge("cancelled", BadgeKind::Danger, true),
        ("draft", _, _) => badge("draft", BadgeKind::Neutral, true),
        (other, _, _) => badge(other, BadgeKind::Neutral, true),
    }
}

pub(super) fn batch_item_status(status: &str) -> Result<Html> {
    let (label, kind) = match status {
        "accepted" => ("accepted", BadgeKind::Success),
        "rejected" => ("rejected", BadgeKind::Danger),
        "exported" => ("exported", BadgeKind::Warning),
        "cancelled" => ("cancelled", BadgeKind::Neutral),
        "pending" => ("pending", BadgeKind::Neutral),
        other => (other, BadgeKind::Neutral),
    };
    badge(label, kind, true)
}

pub(super) fn fact(title: &'static str, value: &str) -> bilibi_ui::Fact<'static> {
    bilibi_ui::Fact {
        title,
        value: Html::text(value),
        ..bilibi_ui::Fact::default()
    }
}

/// Who did it and, when known, when: `Ana Lim · 20 Oct 2026, 09:30`.
pub(super) fn actor_at(
    display: &DisplayContext,
    people: &bilibi_finance_ledger::People,
    actor: Option<i64>,
    impersonator: Option<i64>,
    at: Option<&str>,
    element: &str,
    separator: &str,
) -> Result<Html> {
    let mut value = Html::text(&people.who(actor, impersonator));
    if let Some(at) = at {
        value.push(&Html::text(separator));
        value.push(&time(display, element, at)?);
    }
    Ok(value)
}

/// The owner's refusal in the words a person acts on. Its own wording stays
/// when this page has no better.
pub(super) fn refused(
    action: &str,
    fields: &std::collections::BTreeMap<String, Vec<String>>,
) -> String {
    let message = fields
        .values()
        .flatten()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    if message.is_empty() {
        return format!("{action} did not go through. Try again.");
    }
    format!("{action} did not go through: {message}")
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="flex w-full flex-wrap justify-end gap-2">{{ buttons|safe }}</div>"#,
    ext = "html"
)]
struct ActionRow {
    buttons: Html,
}
/// Shared form actions: Cancel followed by the primary action at the row end.
pub(super) fn actions(buttons: Html) -> Result<Html> {
    Html::render(&ActionRow { buttons }).map_err(|_| Error::Internal)
}

pub(super) fn alert_sentence(path: &str, message: &str) -> String {
    if path == "base" || message.starts_with(char::is_uppercase) {
        return message.to_owned();
    }
    let label = match path {
        "realized_fx_gain_account_id" => "Realized FX gain account".to_owned(),
        "realized_fx_loss_account_id" => "Realized FX loss account".to_owned(),
        "prepayment_id" => "Advance".to_owned(),
        "allocation_id" => "Allocation".to_owned(),
        other => {
            let segment = other.rsplit('.').next().unwrap_or(other);
            let stripped = segment.strip_suffix("_id").unwrap_or(segment);
            let words = stripped.replace('_', " ");
            let mut chars = words.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => "Field".to_owned(),
            }
        }
    };
    bilibi_ui::error_sentence(&label, message)
}
