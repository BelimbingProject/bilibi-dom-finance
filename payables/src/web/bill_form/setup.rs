//! What a company must have before a bill can be recorded, said plainly in the
//! dialog: what is missing, who can put it right and where. The Invoices list
//! says the same for its own first invoice (`receivables/src/web/documents/readiness.rs`).
//! Each step names the place to fix it only for a person who holds what that
//! place needs; everyone else is told whom to ask.
use super::{render, Pages};
use crate::{PayablesError, MANAGE_SETTINGS};
use bilibi_database::{Db, Result};
use bilibi_finance_ledger::{Book, LedgerError, MANAGE_ACCOUNTS};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Alert, Button, ButtonVariant, EmptyState, Form, Html, RecordLink, SectionHeading, StatusKind,
};

/// One thing the company still has to set up.
pub(in crate::web) struct Step {
    id: &'static str,
    title: &'static str,
    /// What is missing, and whom to ask when the person cannot fix it.
    detail: String,
    /// The button's words and where it goes, only for a person who may fix it.
    go: Option<(&'static str, String)>,
}

/// Why the dialog shows no form.
pub(super) enum Stop {
    /// One sentence under a title.
    Said {
        title: &'static str,
        why: &'static str,
    },
    /// Setup the form cannot work without.
    Setup(Vec<Step>),
}

impl Stop {
    /// A reason with the dialog's usual title.
    pub(super) fn said(why: &'static str) -> Self {
        Self::Said {
            title: "Nothing to record here",
            why,
        }
    }

    /// The dialog body: the reason, and always a way out (`close`).
    pub(super) fn body(&self, close: Html) -> Result<Html> {
        match self {
            Self::Said { title, why } => {
                let mut body =
                    render(EmptyState::missing(*title, *why).id("payables-record-unavailable"))?;
                body.push(&super::f::actions(close)?);
                Ok(body)
            }
            Self::Setup(steps) => checklist(steps, close),
        }
    }
}

fn checklist(steps: &[Step], close: Html) -> Result<Html> {
    let mut body = render(
        EmptyState::missing(
            "Set up before recording a bill",
            if steps.len() == 1 {
                "One step is left before a bill can be recorded for this company."
            } else {
                "A few steps are left before a bill can be recorded for this company."
            },
        )
        .id("payables-record-unavailable"),
    )?;
    let mut first = true;
    let mut cards = Html::EMPTY;
    for step in steps {
        // The first step a person can fix themselves is the one to do next.
        let action = match &step.go {
            Some((label, href)) => render(Button {
                id: step.id,
                href,
                variant: if std::mem::take(&mut first) {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::default()
                },
                body: Html::text(label),
                ..Button::default()
            })?,
            None => Html::EMPTY,
        };
        cards.push(&render(Alert {
            kind: StatusKind::Warning,
            id: "",
            class: "",
            body: render(SectionHeading {
                title: step.title,
                description: &step.detail,
                actions: action,
                ..SectionHeading::default()
            })?,
        })?);
    }
    body.push(&render(Form {
        id: "payables-record-setup",
        event: "cancel_record",
        body: cards,
        actions: super::f::actions(close)?,
        ..Form::default()
    })?);
    Ok(body)
}

/// A step that does not stop a bill being recorded but will stop it being
/// approved or posted, shown above the form or above a draft bill. `id` is the
/// alert's element id.
pub(in crate::web) fn heads_up(id: &'static str, steps: &[Step]) -> Result<Html> {
    if steps.is_empty() {
        return Ok(Html::EMPTY);
    }
    let mut body = Html::EMPTY;
    for (at, step) in steps.iter().enumerate() {
        if at > 0 {
            body.push(&Html::text(" "));
        }
        body.push(&Html::text(&step.detail));
        if let Some((label, href)) = &step.go {
            body.push(&Html::text(" "));
            body.push(&render(RecordLink {
                workspace: false,
                kind: "",
                record_id: "",
                href,
                class: "font-medium underline underline-offset-2 hover:no-underline",
                body: Html::text(label),
            })?);
        }
    }
    render(Alert {
        kind: StatusKind::Warning,
        id,
        class: "mb-2",
        body,
    })
}

/// Whether the company's book is open, not open yet, or could not be checked.
pub(super) enum BookCheck {
    Open(Book),
    NotOpen,
    Stop(Stop),
}

/// Whether the company has a supplier a bill can use right now.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Suppliers {
    Usable,
    None,
    NoneUsable,
}

/// The company's book, or why a bill cannot be recorded yet. A book that is
/// not open, a book this person may not read and a read that failed are three
/// different answers: each says something different to do next.
pub(super) async fn book(
    pages: &Pages,
    db: &mut Db,
    scope: &Scope,
    company: i64,
) -> Result<BookCheck> {
    match pages.ledger.get_book(db, scope, company).await {
        Ok(book) => Ok(BookCheck::Open(book)),
        Err(LedgerError::BookNotOpen) => Ok(BookCheck::NotOpen),
        Err(LedgerError::Unauthorized | LedgerError::CompanyNotFound) => {
            Ok(BookCheck::Stop(Stop::Said {
                title: "You cannot read this company's books",
                why: "A bill is recorded in the company's books, and your access does not let you read them. Ask an administrator to check your access; the Finance role gives it.",
            }))
        }
        Err(_) => Ok(BookCheck::Stop(Stop::Said {
            title: "The company's setup could not be checked",
            why: "Something went wrong while reading the company's books. Close this and try again. If it keeps happening, tell an administrator.",
        })),
    }
}

fn book_step(company: i64, can: bool) -> Step {
    Step {
        id: "payables-record-setup-book",
        title: "Company book",
        detail: format!(
            "This company's book is not open yet, and a bill is recorded in the book's currency. {}",
            if can {
                "Open it first."
            } else {
                "Ask a person with the Finance role to open it."
            }
        ),
        go: can.then(|| ("Open the book", format!("/finance/ledger/books/{company}"))),
    }
}

/// What a new bill still needs: the book, the chart and an active supplier
/// stop it being recorded; the Payables setup stops it being approved or
/// posted. Returns `(stops recording, stops approval and posting)`.
pub(super) async fn needed(
    pages: &Pages,
    db: &mut Db,
    scope: &Scope,
    company: i64,
    no_book: bool,
    no_accounts: bool,
    suppliers: Suppliers,
) -> Result<(Vec<Step>, Vec<Step>)> {
    let mut stops = Vec::new();
    if no_book || no_accounts {
        let can = pages.holds(db, scope, MANAGE_ACCOUNTS).await?;
        if no_book {
            stops.push(book_step(company, can));
        }
        if no_accounts {
            stops.push(Step {
                id: "payables-record-setup-chart",
                title: "Chart of accounts",
                detail: format!(
                    "No account is ready for a bill's lines yet. {}",
                    if can {
                        "Add an expense or asset account, or apply a starter chart."
                    } else {
                        "Ask a person with the Finance role to add an expense or asset account."
                    }
                ),
                go: can.then(|| {
                    (
                        "Open the chart of accounts",
                        "/finance/ledger/accounts".into(),
                    )
                }),
            });
        }
    }
    let can_settings = pages.holds(db, scope, MANAGE_SETTINGS).await?;
    match suppliers {
        Suppliers::Usable => {}
        Suppliers::None => {
            stops.push(Step {
                id: "payables-record-setup-supplier",
                title: "Supplier",
                detail: format!(
                    "There is no supplier yet. {}",
                    if can_settings {
                        "Add the supplier this bill is from."
                    } else {
                        "Ask a person with the Finance role to add the supplier this bill is from."
                    }
                ),
                go: can_settings.then(|| ("Add a supplier", "/finance/payables/vendors".into())),
            });
        }
        Suppliers::NoneUsable => {
            stops.push(Step {
                id: "payables-record-setup-supplier",
                title: "Supplier",
                detail: format!(
                    "None of this company's suppliers can be billed yet: each is inactive or linked to an unavailable company or contact. {}",
                    if can_settings {
                        "Activate one or add another supplier."
                    } else {
                        "Ask a person with the Finance role to activate one or add another supplier."
                    }
                ),
                go: can_settings.then(|| ("Open suppliers", "/finance/payables/vendors".into())),
            });
        }
    }
    let mut soon = Vec::new();
    if let Some(step) = payables_step(pages, db, scope, company, can_settings).await? {
        soon.push(step);
    }
    // The setup is one list: when the form is stopped anyway, the person
    // sees every step still open in one place.
    if !stops.is_empty() {
        stops.append(&mut soon);
    }
    Ok((stops, soon))
}

/// The Payables setup step while the company has none: without it a bill can
/// be recorded but not approved or posted (the approval is refused up front,
/// `documents::require_setup`). Only the missing setup itself counts: a refused
/// or failed read says nothing about it.
pub(in crate::web) async fn payables_step(
    pages: &Pages,
    db: &Db,
    scope: &Scope,
    company: i64,
    can_settings: bool,
) -> Result<Option<Step>> {
    if !matches!(
        pages.payables.get_settings(db, scope, company).await,
        Err(PayablesError::PayablesNotConfigured)
    ) {
        return Ok(None);
    }
    Ok(Some(Step {
        id: "payables-record-setup-payables",
        title: "Payables settings",
        detail: format!(
            "Payables is not set up yet, so a bill cannot be approved or posted to the books. {}",
            if can_settings {
                "Choose the account that holds what you owe suppliers."
            } else {
                "Ask a person with the Finance role to choose the account that holds what you owe suppliers."
            }
        ),
        go: can_settings.then(|| ("Open Payables settings", super::super::SETUP.into())),
    }))
}
