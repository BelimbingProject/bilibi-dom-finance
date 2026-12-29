//! Page header, live-update warning, and refusal views for management reports
//! and account activity drill-down.
use super::activity::window;
use super::figures::{narrowing_text, render, text, type_label, view_words, Report};
use super::PATH;
use crate::ReportsError;
use askama::Template;
use bilibi_database::Result;
use bilibi_finance_ledger::LedgerError;
use bilibi_ui::{params, Alert, BackLink, Button, EmptyState, Html, StatusKind};
use std::collections::HashMap;

pub(super) fn header(
    report: Option<&Report>,
    activity: bool,
    pinned: bool,
    query: &HashMap<String, String>,
    auditor_pack: Option<&str>,
    can_issue: bool,
) -> Result<Html> {
    let mut subtitle = Html::EMPTY;
    let mut actions = Html::EMPTY;
    let mut title = "Reports".to_owned();
    let mut back = Html::EMPTY;
    let mut account_id = None;
    if activity {
        title = "Account entries".into();
        back = render(BackLink {
            href: PATH,
            title: "Reports",
            ..BackLink::default()
        })?;
        if let Some(Report::Activity(a)) = report {
            title = format!("{} · {}", a.account.name, a.account.code);
            account_id = Some(a.account.id.to_string());
            subtitle.push(&Html::text(&format!(
                "{} · {} · {}",
                type_label(a.account.account_type),
                window(a),
                a.currency_code
            )));
            if let Some(view) = &a.dimensions {
                subtitle.push(&text(
                    "activity-dimensions",
                    &format!(" · {}", view_words(view)),
                    false,
                )?);
            }
            if query.get("closing").is_some_and(|v| v == "excluded") {
                subtitle.push(&text(
                    "activity-closing",
                    " · year-end closing entries left out",
                    false,
                )?);
            }
        }
    } else if let Some(header) = report.and_then(Report::header) {
        subtitle = text(
            "report-currency",
            &format!(
                "{} · Management reports, not audited statements.",
                header.currency_code
            ),
            false,
        )?;
        if pinned {
            subtitle.push(&Html::text(" · figures frozen"));
        }
        if let Some(note) = report
            .and_then(Report::header)
            .and_then(|h| h.dimensions.as_ref())
        {
            subtitle.push(&text(
                "report-dimensions-note",
                &format!(" · {}", narrowing_text(note)),
                false,
            )?);
        }
        for (format, label, id) in [
            ("pdf", "Print", "report-pdf"),
            ("save", "Save a copy", "report-save"),
            ("csv", "Export spreadsheet", "report-csv"),
        ] {
            let mut params = query.clone();
            params.insert("format".into(), format.into());
            actions.push(&render(Button {
                id,
                href: &params::address("/finance/reports/export", &params),
                body: Html::text(label),
                ..Button::default()
            })?);
        }
        // The shared button has no patch-link variant. A page event changes
        // only URL/read state, retaining the mounted page just as patch does.
        actions.push(&render(Button {
            id: "export-auditor-pack",
            event: "export_auditor_pack",
            button_type: "button",
            body: Html::text("Auditor pack"),
            ..Button::default()
        })?);
        if let Some(artifact) = auditor_pack {
            actions.push(&render(Button {
                id: "download-auditor-pack",
                href: &format!("/finance/reports/auditor-packs/{artifact}"),
                body: Html::text("Download auditor pack"),
                ..Button::default()
            })?);
        }
        if can_issue && !matches!(report, Some(Report::Overview(_))) {
            actions.push(&render(Button {
                id: "issue-snapshot",
                event: "open_issue_snapshot",
                button_type: "button",
                body: Html::text("Issue snapshot"),
                ..Button::default()
            })?);
        }
        if pinned {
            actions.push(&render(Button {
                id: "unpin-report",
                event: "unpin",
                button_type: "button",
                body: Html::text("Show latest figures"),
                ..Button::default()
            })?);
        }
    }
    // Bilimbi shows only the back link above a refused account's empty state.
    let missing = activity && !matches!(report, Some(Report::Activity(_)));
    let title_actions = Html::EMPTY;
    // Back is the header's last action, as on every record page; it stands
    // alone only when there is no header to hold it.
    let back = if missing {
        back
    } else {
        actions.push(&back);
        Html::EMPTY
    };
    render(HeaderView {
        title: &title,
        subtitle,
        title_actions,
        actions,
        back,
        account_id: account_id.as_deref(),
        missing,
    })
}

pub(super) fn live_warning() -> Result<Html> {
    render(Alert {
        id: "report-live-warning",
        kind: StatusKind::Warning,
        body: Html::text("Live updates are off. Reload to see the latest figures."),
        ..Alert::default()
    })
}

pub(super) fn refusal(
    error: &ReportsError,
    activity: bool,
    comparative: bool,
    open_book: Option<&str>,
) -> Result<Html> {
    let reasons = match error {
        ReportsError::Ledger(LedgerError::Invalid(fields)) if comparative => fields
            .iter()
            .map(|field| field.message.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    };
    let state = match error {
        ReportsError::Unauthorized => EmptyState::forbidden("view the ledger"),
        ReportsError::BookNotOpen => {
            let state = EmptyState::missing(
                "The ledger is not open",
                "Reports read the company's book, which has not been opened yet.",
            );
            match open_book {
                Some(href) => state.action(render(Button {
                    id: "report-open-book",
                    href,
                    body: Html::text("Open the book"),
                    ..Button::default()
                })?),
                None => state,
            }
        }
        _ if activity => EmptyState::missing(
            "Account not found",
            "This company's chart has no such account, or the link's options are not valid.",
        ),
        _ if !reasons.is_empty() => {
            EmptyState::missing("These figures cannot be shown", &reasons)
        }
        _ => EmptyState::missing(
            "These figures cannot be shown",
            "The company or the report options could not be read. Choose another period or reload the page.",
        ),
    };
    render(state.id(if activity {
        "activity-refusal"
    } else {
        "report-refusal"
    }))
}

#[derive(Template)]
#[template(path = "header.html")]
struct HeaderView<'a> {
    title: &'a str,
    subtitle: Html,
    title_actions: Html,
    actions: Html,
    back: Html,
    account_id: Option<&'a str>,
    missing: bool,
}
