//! What a document's record page says needs attention, and how to fix it in place.
use super::*;
use crate::{Attention, DocumentView};
use bilibi_ui::Button;

/// A line on the page with a link to where it is acted on.
#[derive(Template)]
#[template(
    source = r#"{{ text }} <a href="{{ href }}" class="text-action underline">{{ link }}</a>"#,
    ext = "html"
)]
struct WithLink<'a> {
    text: &'a str,
    href: &'a str,
    link: &'a str,
}

/// A posting or reversal that needs attention is retried in place on this
/// document's page, or links to Posting accounts when setup is incomplete.
pub(super) fn attention(
    flag: Attention,
    d: &DocumentView,
    can_retry: bool,
    linked_note: Option<&super::linked_note::Target>,
) -> Result<(&'static str, Html)> {
    let (key, mut message) = attention_text(flag);
    let sandbox = d.document.environment == "sandbox";
    // Why the last try failed, in the words the posting recorded.
    let why = |event: &str| {
        d.events
            .iter()
            .rev()
            .find(|e| e.event == event)
            .and_then(|e| e.reason.clone())
    };
    let mut action: Option<(&'static str, &'static str, &'static str)> = match flag {
        Attention::Unposted | Attention::PostingFailed if can_retry => {
            Some(("einvoice-retry-posting", "retry_posting", "Post again"))
        }
        Attention::Unreversed | Attention::ReversalFailed if can_retry => Some((
            "einvoice-retry-reversal",
            "retry_reversal",
            "Reverse the entry",
        )),
        Attention::RejectionRequested => match linked_note {
            Some(super::linked_note::Target::Standalone) => Some((
                "einvoice-attention-linked-note",
                "open_linked_note",
                "Linked note",
            )),
            _ => None,
        },
        _ => None,
    };
    let mut link: Option<(String, &'static str)> = match flag {
        Attention::RejectionRequested => linked_note
            .and_then(|target| target.href().map(|href| (href.to_owned(), target.label()))),
        _ => None,
    };
    match flag {
        Attention::PostingFailed => {
            if let Some(reason) = why("posting_failed") {
                // Accounts not chosen yet are chosen on the setup page.
                if reason.starts_with("Choose the ") {
                    action = None;
                    link = Some((
                        format!(
                            "/finance/einvoice/setup#{}",
                            super::posting_accounts::ANCHOR
                        ),
                        "Choose accounts",
                    ));
                }
                message = format!("Valid, but not in the books yet. {reason}");
            }
        }
        Attention::Unreversed if sandbox => {
            message = "This sandbox e-invoice was posted to the books.".into();
        }
        Attention::ReversalFailed => {
            if let Some(reason) = why("reversal_failed") {
                message = if sandbox {
                    reason
                } else {
                    format!("Cancelled, journal entry not reversed yet: {reason}")
                };
            } else if sandbox {
                message = "This sandbox entry still needs reversing.".into();
            }
        }
        _ => {}
    }
    let html = if let Some((href, label)) = link {
        render(WithLink {
            text: &message,
            href: &href,
            link: label,
        })?
    } else if let Some((id, event, label)) = action {
        let mut out = Html::text(&message);
        out.push(&Html::text(" "));
        out.push(&render(Button {
            id,
            event,
            button_type: "button",
            body: Html::text(label),
            ..Button::default()
        })?);
        out
    } else {
        Html::text(&message)
    };
    Ok((key, html))
}

fn attention_text(flag: Attention) -> (&'static str, String) {
    let authority = Einvoice::authority();
    match flag {
        Attention::Overdue => (
            "overdue",
            format!(
                "Not submitted within {} hours of the authority becoming unavailable; the submission keeps retrying.",
                authority.outage_notice_hours()
            ),
        ),
        Attention::RejectionRequested => (
            "rejection_requested",
            format!(
                "The buyer requested rejection. You may cancel within the {}-hour window or issue the appropriate credit, debit or refund note e-Invoice linked to the original.",
                authority.cancellation_window_hours()
            ),
        ),
        Attention::Unposted => ("unposted", "Valid, but not in the books yet.".into()),
        Attention::PostingFailed => (
            "posting_failed",
            "Valid, but not in the books yet.".into(),
        ),
        Attention::Unreversed => (
            "unreversed",
            "Cancelled, but its journal entry is not reversed yet.".into(),
        ),
        Attention::ReversalFailed => (
            "reversal_failed",
            "Cancelled, but its journal entry is not reversed yet.".into(),
        ),
    }
}
