//! Mirrors Bilimbi `Finance.Reconciliation.Web.ReconciliationLive`: the
//! statement balance, the book balance, the items that explain the
//! difference, and the difference itself. An open reconciliation reads its
//! figures now, follows the ledger's postings, lets a statement line the books
//! lack be posted as a bank charge or interest, or recorded where it belongs
//! (a receipt for money in, a payment for money out, each in its own module's
//! form through `MoneySeen`), and is finalised once the difference is zero or
//! abandoned with a reason; finalising while statement lines are not in the
//! books asks for a reason first. A finalised one shows the figures and items
//! it was finalised with, which never change. Every write is a facade call
//! that re-asks its capability.
use super::{clear_flash, company, event_type, flash_map, format::told, fx, render, Follow, Pages};
use crate::{
    BankAccount, BankReconciliation, Figures, ItemKind, ReconciliationStatus,
    FINALISE_RECONCILIATIONS, MANAGE_MATCHES, MANAGE_RECONCILIATIONS, POST_STATEMENT_LINES,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::{Format, Precision};
use bilibi_finance_ledger::{MinorUnits, POST_ENTRIES};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::*, params, Alert, BackLink, Badge, BadgeKind, BuiltinColumn, Button, ButtonVariant, Cell,
    EmptyState, Fact, Facts, Field, FlashMap, FlexRow, FlexTable, Header, Html, IconButton,
    IconKind, Instant, ListColumns, RowMode, StatusKind, TableEmpty,
};
mod elsewhere;
mod post_dialog;
use elsewhere::{PAYMENTS, RECEIPTS};

pub(super) struct Detail {
    pages: Pages,
    id: i64,
    report: Option<BankReconciliation>,
    account: Option<BankAccount>,
    refusal: Option<String>,
    can_finalise: bool,
    can_abandon: bool,
    can_post: bool,
    can_match: bool,
    can_receive: bool,
    can_pay: bool,
    abandoning: bool,
    reason: String,
    /// The Finalise dialog, open while statement lines are not in the books.
    finalising: bool,
    finalise_reason: String,
    finalise_refusal: Option<String>,
    /// Foreign-currency charge/interest posting dialog (rate & functional preview).
    post_dialog: Option<post_dialog::PostDialog>,
    /// A statement line and the entry another page posted for it, as the
    /// address the person came back to named them; matched once on arrival.
    returned: Option<(i64, i64)>,
    items: ListColumns,
    events: ListColumns,
    flash: Option<(StatusKind, String)>,
    follow: Follow,
}

#[derive(Template)]
#[template(path = "reconciliation.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    back: Html,
    refusal: Html,
    record: Option<RecordView>,
}
struct RecordView {
    id: i64,
    header: Html,
    figures: Html,
    controls: Html,
    items: Option<(Option<usize>, Html)>,
    events: Html,
    abandon: Option<Field>,
    finalise: Option<FinaliseView>,
    post_modal: Html,
}
struct FinaliseView {
    title: String,
    description: String,
    refusal: Html,
    /// A separation-of-duties refusal links where the requirement is set.
    controls: bool,
    reason: Field,
}

#[derive(Template)]
#[template(
    source = r#"<span class="tabular-nums">{{ text }}</span>{% if let Some(badge) = badge %} {{ badge|safe }}{% endif %}"#,
    ext = "html"
)]
struct Figure {
    text: String,
    badge: Option<Html>,
}

#[derive(Template)]
#[template(
    source = r#"{% if !mismatch.is_empty() %}<div class="mt-4">{{ mismatch|safe }}</div>{% endif %}{% if let Some(forbidden) = forbidden %}<div class="mt-4">{{ forbidden|safe }}</div>{% endif %}"#,
    ext = "html"
)]
struct Controls {
    mismatch: Html,
    forbidden: Option<Html>,
}

#[derive(Template)]
#[template(
    source = r#"{{ text }}{% if let Some(reference) = reference %}<span class="block text-xs text-ink-muted">{{ reference }}</span>{% endif %}"#,
    ext = "html"
)]
struct Described<'a> {
    text: &'a str,
    reference: Option<&'a str>,
}

fn kind_label(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::StatementLine => "On the statement, not in the books",
        ItemKind::Entry => "In the books, not on the statement",
        ItemKind::Timing => "Matched, cleared after the statement date",
        ItemKind::OpeningItem => "Opening item not yet cleared",
    }
}

/// A reconciliation's status as a page names it.
pub(super) fn status_label(status: ReconciliationStatus) -> &'static str {
    match status {
        ReconciliationStatus::Open => "Open",
        ReconciliationStatus::Finalised => "Finalised",
        ReconciliationStatus::Abandoned => "Abandoned",
    }
}

fn event_label(action: &str) -> &str {
    match action {
        "opened" => "Opened",
        "finalised" => "Finalised",
        "abandoned" => "Abandoned",
        other => other,
    }
}

/// "1 statement line not in the books", "4 statement lines not in the books".
fn not_in_books(count: usize) -> String {
    format!(
        "{count} statement line{} not in the books",
        if count == 1 { "" } else { "s" }
    )
}

fn badge(kind: BadgeKind, text: &str) -> Result<Html> {
    render(Badge {
        kind,
        dot: false,
        class: "",
        body: Html::text(text),
    })
}

fn columns(id: &str, values: &[(&str, &str)]) -> Result<ListColumns> {
    ListColumns::mount(
        id,
        values
            .iter()
            .map(|(key, label)| {
                let column = BuiltinColumn::new(key, label);
                if *key == "amount" {
                    column.right()
                } else {
                    column
                }
            })
            .collect(),
    )
    .map_err(|_| Error::Internal)
}

impl Detail {
    pub(super) fn new(pages: &Pages, id: i64) -> Result<Self> {
        Ok(Self {
            pages: pages.clone(),
            id,
            report: None,
            account: None,
            refusal: None,
            can_finalise: false,
            can_abandon: false,
            can_post: false,
            can_match: false,
            can_receive: false,
            can_pay: false,
            abandoning: false,
            reason: String::new(),
            finalising: false,
            finalise_reason: String::new(),
            finalise_refusal: None,
            post_dialog: None,
            returned: None,
            items: columns(
                "reconciliation-items-table",
                &[
                    ("kind", "Kind"),
                    ("date", "Date"),
                    ("description", "Description"),
                    ("amount", "Amount"),
                ],
            )?,
            events: columns(
                "reconciliation-events-table",
                &[
                    ("event", "Event"),
                    ("by", "By"),
                    ("when", "When"),
                    ("reason", "Reason"),
                ],
            )?,
            flash: None,
            follow: Follow::default(),
        })
    }
    pub(super) fn follow(mut self, follow: Follow) -> Self {
        self.follow = follow;
        self
    }
    /// Bilimbi `load`: the reconciliation and its bank account, or the
    /// refusal the page shows in their place.
    async fn load(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        let read = match self.pages.reconciliation(db, scope, self.id).await? {
            Ok(report) => match self
                .pages
                .bank_account(db, scope, report.bank_account_id)
                .await?
            {
                Ok((account, _, _)) => Ok((report, account)),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };
        match read {
            Ok((report, account)) => {
                self.report = Some(report);
                self.account = Some(account);
                self.refusal = None;
                self.can_finalise = self
                    .pages
                    .allowed(db, scope, FINALISE_RECONCILIATIONS)
                    .await?;
                self.can_abandon = self
                    .pages
                    .allowed(db, scope, MANAGE_RECONCILIATIONS)
                    .await?;
                self.can_post = self.pages.allowed(db, scope, POST_STATEMENT_LINES).await?
                    && self.pages.allowed(db, scope, POST_ENTRIES).await?;
                self.can_match = self.pages.allowed(db, scope, MANAGE_MATCHES).await?;
                self.can_receive = self.pages.allowed(db, scope, RECEIPTS.1).await?;
                self.can_pay = self.pages.allowed(db, scope, PAYMENTS.1).await?;
            }
            Err(e) => {
                self.report = None;
                self.account = None;
                self.refusal = Some(e);
            }
        }
        Ok(())
    }

    /// Bilimbi `authorize_event`: refused, the page says so and nothing else
    /// happens.
    async fn may(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
        capabilities: &[&str],
    ) -> Result<bool> {
        for capability in capabilities {
            if !self.pages.allowed(db, scope, capability).await? {
                self.flash = Some((StatusKind::Error, super::DENIED.into()));
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Handles one event; whether the reconciliation is to be read again.
    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &serde_json::Value,
    ) -> Result<bool> {
        match event_type(v)? {
            "clear-flash" => {
                clear_flash(&mut self.flash, v);
                Ok(false)
            }
            grid @ ("items_grid" | "events_grid") => {
                let columns = if grid == "items_grid" {
                    &mut self.items
                } else {
                    &mut self.events
                };
                columns.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                Ok(false)
            }
            "finalising" => {
                self.finalising = true;
                self.finalise_reason.clear();
                self.finalise_refusal = None;
                self.flash = None;
                Ok(false)
            }
            "cancel_finalise" => {
                self.finalising = false;
                Ok(false)
            }
            "finalise_change" => {
                self.finalise_reason = v["finalise[reason]"].as_str().unwrap_or_default().into();
                Ok(false)
            }
            "finalise" => {
                if let Some(reason) = v["finalise[reason]"].as_str() {
                    self.finalise_reason = reason.into();
                }
                let mut input = serde_json::json!({"reconciliation_id": self.id});
                if self.finalising {
                    input["reason"] = serde_json::json!(self.finalise_reason);
                }
                match self
                    .pages
                    .write(
                        db,
                        scope,
                        credential,
                        "finalise",
                        "finance.reconciliation.reconciliation.finalise",
                        input,
                    )
                    .await?
                {
                    super::Written::Done(record) => {
                        let number = record["reconciliation_number"].as_i64().unwrap_or_default();
                        self.finalising = false;
                        self.flash = Some((
                            StatusKind::Success,
                            format!(
                                "Reconciliation {number} finalised; its figures are now fixed."
                            ),
                        ));
                    }
                    super::Written::Invalid(fields) => {
                        let lines_not_in_books = fields
                            .iter()
                            .find(|f| f.field == "lines_not_in_books")
                            .map(|f| f.message.clone());
                        if let Some(msg) = lines_not_in_books {
                            self.finalise_refusal = self.finalising.then_some(msg);
                            self.finalising = true;
                        } else {
                            let msg = super::written_errors(fields);
                            if self.finalising {
                                self.finalise_refusal = Some(msg);
                            } else {
                                self.flash = Some((StatusKind::Error, msg));
                            }
                        }
                    }
                    super::Written::Missing => {
                        let msg = "The reconciliation no longer exists.".to_owned();
                        if self.finalising {
                            self.finalise_refusal = Some(msg);
                        } else {
                            self.flash = Some((StatusKind::Error, msg));
                        }
                    }
                    super::Written::Refused(msg) => {
                        if self.finalising {
                            self.finalise_refusal = Some(msg);
                        } else {
                            self.flash = Some((StatusKind::Error, msg));
                        }
                    }
                }
                Ok(true)
            }
            kind @ ("post_charge" | "post_interest") => {
                if !self
                    .may(db, scope, &[POST_STATEMENT_LINES, POST_ENTRIES])
                    .await?
                {
                    return Ok(false);
                }
                let line = params::positive_id(v["line"].as_str()).unwrap_or(0);
                let post_kind = if kind == "post_charge" {
                    "charge"
                } else {
                    "interest"
                };
                if let (Some(account), Some(figures)) = (
                    self.account.as_ref().filter(|a| a.is_foreign()),
                    self.report.as_ref().and_then(|r| r.figures.as_ref()),
                ) {
                    if let Some(item) = figures
                        .items
                        .iter()
                        .find(|i| i.statement_line_id == Some(line))
                    {
                        self.post_dialog = post_dialog::PostDialog::open(
                            db,
                            &self.pages,
                            scope,
                            account,
                            item,
                            post_kind,
                            figures.minor_units,
                            figures.book_minor_units,
                        )
                        .await;
                        self.flash = None;
                        return Ok(false);
                    }
                }
                let result = self
                    .pages
                    .write(
                        db,
                        scope,
                        credential,
                        kind,
                        "finance.reconciliation.statement_line.post",
                        serde_json::json!({
                            "statement_line_id": line,
                            "kind": post_kind,
                        }),
                    )
                    .await?;
                self.flash = Some(match result {
                    super::Written::Done(record) => (
                        StatusKind::Success,
                        record["entry"]["entry_number"]
                            .as_i64()
                            .map(|number| format!("Posted as entry {number} and matched."))
                            .unwrap_or_else(|| "Posted and matched.".into()),
                    ),
                    super::Written::Invalid(errors) => (
                        StatusKind::Error,
                        errors
                            .into_iter()
                            .map(|error| error.message)
                            .collect::<Vec<_>>()
                            .join(" "),
                    ),
                    super::Written::Missing => (
                        StatusKind::Error,
                        "The statement line no longer exists.".into(),
                    ),
                    super::Written::Refused(message) => (StatusKind::Error, message),
                });
                Ok(true)
            }
            "post_line_change" => {
                if let Some(dialog) = &mut self.post_dialog {
                    if let Some(rate) = v["post_line[exchange_rate]"].as_str() {
                        dialog.rate = rate.to_owned();
                    }
                    if let Some(desc) = v["post_line[description]"].as_str() {
                        dialog.description = desc.to_owned();
                    }
                    dialog.error = None;
                }
                Ok(false)
            }
            "cancel_post_line" => {
                self.post_dialog = None;
                Ok(false)
            }
            "confirm_post_line" => {
                if !self
                    .may(db, scope, &[POST_STATEMENT_LINES, POST_ENTRIES])
                    .await?
                {
                    return Ok(false);
                }
                if let Some(dialog) = &mut self.post_dialog {
                    if let Some(rate) = v["post_line[exchange_rate]"].as_str() {
                        dialog.rate = rate.to_owned();
                    }
                    if let Some(desc) = v["post_line[description]"].as_str() {
                        dialog.description = desc.to_owned();
                    }
                }
                let Some(dialog) = self.post_dialog.as_ref() else {
                    return Ok(false);
                };
                let line_id = dialog.line_id;
                let post = match dialog.to_post_line() {
                    Ok(post) => post,
                    Err(msg) => {
                        if let Some(d) = &mut self.post_dialog {
                            d.error = Some(msg);
                        }
                        return Ok(false);
                    }
                };
                let result = self
                    .pages
                    .write(
                        db,
                        scope,
                        credential,
                        "confirm_post_line",
                        "finance.reconciliation.statement_line.post",
                        {
                            let mut input = serde_json::json!({
                                "statement_line_id": line_id,
                                "kind": post.kind,
                            });
                            if let Some(desc) = post.description {
                                input["description"] = serde_json::json!(desc);
                            }
                            if let Some(rate) = post.exchange_rate {
                                input["exchange_rate"] =
                                    serde_json::json!(rate.normalize().to_string());
                            }
                            input
                        },
                    )
                    .await?;
                match result {
                    super::Written::Done(record) => {
                        let entry_num = record["entry"]["entry_number"]
                            .as_i64()
                            .map(|n| format!("entry {n}"))
                            .unwrap_or_else(|| "a ledger entry".into());
                        self.post_dialog = None;
                        self.flash = Some((
                            StatusKind::Success,
                            format!("Posted as {entry_num} and matched."),
                        ));
                        Ok(true)
                    }
                    super::Written::Invalid(fields) => {
                        let msg = fields
                            .into_iter()
                            .map(|error| error.message)
                            .collect::<Vec<_>>()
                            .join(" ");
                        if let Some(d) = &mut self.post_dialog {
                            d.error = Some(msg);
                        }
                        Ok(false)
                    }
                    super::Written::Missing => {
                        if let Some(d) = &mut self.post_dialog {
                            d.error = Some("The statement line no longer exists.".into());
                        }
                        Ok(false)
                    }
                    super::Written::Refused(msg) => {
                        if let Some(d) = &mut self.post_dialog {
                            d.error = Some(msg);
                        }
                        Ok(false)
                    }
                }
            }
            "abandoning" => {
                self.abandoning = true;
                self.reason.clear();
                Ok(false)
            }
            "cancel_abandon" => {
                self.abandoning = false;
                Ok(false)
            }
            "abandon_change" => {
                self.reason = v["abandon[reason]"].as_str().unwrap_or_default().into();
                Ok(false)
            }
            "abandon" => {
                self.reason = v["abandon[reason]"].as_str().unwrap_or_default().into();
                match self
                    .pages
                    .write(
                        db,
                        scope,
                        credential,
                        "abandon",
                        "finance.reconciliation.reconciliation.abandon",
                        serde_json::json!({
                            "reconciliation_id": self.id,
                            "reason": self.reason,
                        }),
                    )
                    .await?
                {
                    super::Written::Done(_) => {
                        self.flash =
                            Some((StatusKind::Info, "The reconciliation was abandoned.".into()));
                        self.abandoning = false;
                        Ok(true)
                    }
                    super::Written::Invalid(fields) => {
                        self.flash = Some((StatusKind::Error, super::written_errors(fields)));
                        Ok(false)
                    }
                    super::Written::Missing => {
                        self.flash = Some((
                            StatusKind::Error,
                            "The reconciliation no longer exists.".into(),
                        ));
                        Ok(false)
                    }
                    super::Written::Refused(e) => {
                        self.flash = Some((StatusKind::Error, e));
                        Ok(false)
                    }
                }
            }
            _ => Err(Error::Invalid),
        }
    }

    async fn body(&self, db: &bilibi_database::Db, scope: &Scope) -> Result<String> {
        let (back_href, back_title) = self.account.as_ref().map_or_else(
            || {
                (
                    "/finance/reconciliation".to_owned(),
                    "Bank accounts".to_owned(),
                )
            },
            |a| {
                (
                    format!("/finance/reconciliation/accounts/{}", a.id),
                    a.name.clone(),
                )
            },
        );
        let back = render(BackLink {
            href: &back_href,
            id: "reconciliation-back",
            title: &back_title,
            ..BackLink::default()
        })?;
        let mut view = View {
            flash: flash_map(&self.flash),
            back: if self.report.is_none() {
                back.clone()
            } else {
                Html::EMPTY
            },
            refusal: match &self.refusal {
                Some(reason) => render(
                    EmptyState::missing("Reconciliation unavailable", reason)
                        .id("reconciliation-refusal"),
                )?,
                None => Html::EMPTY,
            },
            record: None,
        };
        let (Some(report), Some(account)) = (&self.report, &self.account) else {
            return view.render().map_err(|_| Error::Internal);
        };
        let open = report.status == ReconciliationStatus::Open;
        let figures = report.figures.as_ref();
        let foreign = account.is_foreign();
        let minor_units = figures.map_or_else(|| MinorUnits::new(2).unwrap(), |f| f.minor_units);
        let book_minor_units =
            figures.map_or_else(|| MinorUnits::new(2).unwrap(), |f| f.book_minor_units);
        let units = minor_units.get();
        let currency = figures.map_or(account.currency_code.as_str(), |f| f.currency_code.as_str());
        let book_currency = figures.map_or(account.book_currency_code.as_str(), |f| {
            f.book_currency_code.as_str()
        });

        let mut title_actions = badge(
            match report.status {
                ReconciliationStatus::Open => BadgeKind::Warning,
                ReconciliationStatus::Finalised => BadgeKind::Success,
                ReconciliationStatus::Abandoned => BadgeKind::Neutral,
            },
            status_label(report.status),
        )?;
        if foreign {
            title_actions.push(&fx::currency_badge(currency, true)?);
        }

        let mut facts = vec![Fact {
            title: "Balance per statement",
            id: "figure-statement-balance",
            value: render(Figure {
                text: fx::format_amount(report.statement_balance, Some(minor_units), currency),
                badge: None,
            })?,
        }];
        if let Some(f) = figures {
            facts.push(Fact {
                title: "Balance per books",
                id: "figure-book-balance",
                value: render(Figure {
                    text: fx::format_amount(f.book_balance, Some(minor_units), currency),
                    badge: None,
                })?,
            });
            if foreign {
                facts.push(Fact {
                    title: "Book balance (functional)",
                    id: "figure-functional-book-balance",
                    value: render(Figure {
                        text: fx::format_amount(
                            f.functional_book_balance,
                            Some(book_minor_units),
                            book_currency,
                        ),
                        badge: None,
                    })?,
                });
            }
            // A zero difference is not the whole story: statement lines the
            // books do not have explain it too, so their count is said here.
            let waiting = f.lines_not_in_books();
            facts.push(Fact {
                title: "Difference",
                id: "figure-difference",
                value: render(Figure {
                    text: fx::format_amount(f.difference, Some(minor_units), currency),
                    badge: Some(if !f.difference.is_zero() {
                        badge(BadgeKind::Warning, "Not explained yet")?
                    } else if waiting > 0 {
                        badge(BadgeKind::Warning, &not_in_books(waiting))?
                    } else {
                        badge(BadgeKind::Success, "Every statement line is in the books")?
                    }),
                })?,
            });
        }
        let figures_html = render(Facts {
            id: "reconciliation-facts",
            items: facts,
        })?;
        let has_mismatches = figures.is_some_and(|f| !f.currency_mismatches.is_empty());
        let unexplained = figures.is_none_or(|f| !f.difference.is_zero());
        let waiting = figures.map_or(0, Figures::lines_not_in_books);
        let controls = render(Controls {
            mismatch: match figures {
                Some(f) => fx::currency_mismatch_alert(
                    "reconciliation-currency-mismatches",
                    &f.currency_code,
                    &f.currency_mismatches,
                )?,
                None => Html::EMPTY,
            },
            forbidden: if open && !self.can_finalise {
                Some(render(
                    EmptyState::forbidden("finalise reconciliations")
                        .id("reconciliation-finalise-forbidden"),
                )?)
            } else {
                None
            },
        })?;

        let items = match figures {
            Some(f) => {
                let mode = self.items.mode();
                let mut rows = vec![];
                for (index, item) in f.items.iter().enumerate() {
                    let date = item.item_date.to_string();
                    let mut row = FlexRow::new((index + 1).to_string())
                        .cell("kind", Cell::text(kind_label(item.kind)))
                        .cell(
                            "date",
                            Cell::date(&date, &bilibi_finance_ledger::dates::display_text(&date)),
                        )
                        .slot(
                            "date",
                            super::nowrap(&bilibi_finance_ledger::dates::display_text(&date))?,
                        )
                        .cell("description", Cell::text(&item.description))
                        .slot(
                            "description",
                            render(Described {
                                text: &item.description,
                                reference: item
                                    .reference
                                    .as_deref()
                                    .filter(|_| mode != RowMode::Compact),
                            })?,
                        )
                        .cell(
                            "amount",
                            Cell::text(if foreign {
                                match item.functional_amount {
                                    Some(func) => fx::format_amount_pair(
                                        item.amount,
                                        Some(minor_units),
                                        currency,
                                        func,
                                        Some(book_minor_units),
                                        book_currency,
                                        true,
                                    ),
                                    None => {
                                        fx::format_amount(item.amount, Some(minor_units), currency)
                                    }
                                }
                            } else {
                                fx::format_amount(item.amount, Some(minor_units), currency)
                            }),
                        );
                    row.dom_id = Some(format!("item-{}", index + 1));
                    if open && item.kind == ItemKind::StatementLine {
                        let line = item.statement_line_id.filter(|_| self.can_post);
                        let negative =
                            item.amount.amount().is_sign_negative() && !item.amount.is_zero();
                        // Local actions on the line: plain icon buttons.
                        let mut actions = Html::EMPTY;
                        for (line, event, icon, label) in [
                            (
                                line.filter(|_| negative),
                                "post_charge",
                                "receipt-percent",
                                "Post as bank charge",
                            ),
                            (
                                line.filter(|_| item.amount.is_positive()),
                                "post_interest",
                                "banknotes",
                                "Post as interest",
                            ),
                        ] {
                            if let Some(line) = line {
                                let label = format!("{label}: {}", item.description);
                                let kind = if event == "post_charge" {
                                    "charge"
                                } else {
                                    "interest"
                                };
                                actions.push(&render(IconButton {
                                    id: &format!("item-{line}-post-{kind}"),
                                    event,
                                    name: "line",
                                    value: &line.to_string(),
                                    ..IconButton::new(icon, &label)
                                })?);
                            }
                        }
                        actions.push(&self.elsewhere(account, item, index + 1, units)?);
                        row.actions = actions;
                    }
                    rows.push(row);
                }
                let mut table = FlexTable::new(&self.items.id, self.items.flex_columns(), rows);
                table.event = "items_grid";
                table.framed = false;
                table.actions = true;
                table.zoom = self.items.zoom;
                table.suggestions = self.items.flex_suggestions();
                table.empty = Some(TableEmpty::State(EmptyState::missing(
                    "Everything is matched",
                    "Every statement line through the end date is matched, and so is every entry.",
                )));
                Some((Some(f.items.len()), render(table)?))
            }
            None => None,
        };

        let display = self.pages.display(db, scope).await?;
        let people = self
            .pages
            .people(
                db,
                scope,
                report
                    .events
                    .iter()
                    .flat_map(|e| [Some(e.recorded_by_user_id), e.recorded_by_impersonator_id]),
            )
            .await?;
        let mut rows = vec![];
        for e in &report.events {
            let time = display.render(e.recorded_at, Format::DateTime, Precision::Second);
            let mut instant = Instant::new(
                &time.iso,
                &time.text,
                &time.company,
                &time.utc,
                time.mode.as_str(),
            );
            instant.precision = "second";
            let by = people.who(Some(e.recorded_by_user_id), e.recorded_by_impersonator_id);
            let mut row = FlexRow::new(e.event_number.to_string())
                .cell("event", Cell::text(event_label(&e.action)))
                .cell("by", Cell::text(by))
                .cell("when", Cell::instant(instant))
                .cell("reason", Cell::text(e.reason.clone().unwrap_or_default()));
            row.dom_id = Some(format!("event-{}", e.event_number));
            rows.push(row);
        }
        let mut table = FlexTable::new(&self.events.id, self.events.flex_columns(), rows);
        table.event = "events_grid";
        table.framed = false;
        table.zoom = self.events.zoom;
        table.suggestions = self.events.flex_suggestions();
        let events = render(table)?;

        let title = format!(
            "Reconciliation {} as of {}",
            report.reconciliation_number,
            bilibi_finance_ledger::dates::display(report.end_date)
        );
        // Back, this account's matching, the local Abandon, then Finalise.
        let mut actions = back;
        if open {
            actions.push(&render(Button {
                id: "reconciliation-matching",
                href: &format!("/finance/reconciliation/accounts/{}/matching", account.id),
                body: Html::text("Match statement lines"),
                ..Button::default()
            })?);
            if self.can_abandon {
                actions.push(&render(IconButton {
                    id: "reconciliation-abandon",
                    kind: IconKind::Danger,
                    event: "abandoning",
                    ..IconButton::new("x-circle", "Abandon this reconciliation")
                })?);
            }
            if self.can_finalise {
                actions.push(&render(Button {
                    id: "reconciliation-finalise",
                    button_type: "button",
                    variant: ButtonVariant::Primary,
                    // Lines not in the books: say so and ask why first.
                    event: if waiting > 0 {
                        "finalising"
                    } else {
                        "finalise"
                    },
                    disabled: unexplained || has_mismatches,
                    working: "Finalising…",
                    body: Html::text("Finalise"),
                    ..Button::default()
                })?);
            }
        }
        view.record = Some(RecordView {
            id: report.id,
            header: render(Header {
                title: Html::text(&title),
                subtitle: if open && has_mismatches {
                    "Reverse or correct entries posted in another currency before finalising."
                } else if open && unexplained {
                    "Finalise once the difference is explained: match or post what is left."
                } else {
                    ""
                },
                title_actions,
                actions,
            })?,
            figures: figures_html,
            controls,
            items,
            events,
            abandon: self.abandoning.then(|| {
                Field::in_form("abandon", "reason")
                    .id("abandon-reason")
                    .label("Reason")
                    .value(&self.reason)
                    .attr("maxlength", "500")
                    .required()
            }),
            finalise: if self.finalising && open && waiting > 0 {
                Some(FinaliseView {
                    title: format!("Finalise with {}?", not_in_books(waiting)),
                    description: format!(
                        "{} on the bank statement but not in the books. You can still finalise. Say why, so whoever reads this later knows.",
                        if waiting == 1 {
                            "1 line is".to_owned()
                        } else {
                            format!("{waiting} lines are")
                        }
                    ),
                    refusal: match &self.finalise_refusal {
                        Some(why) => render(Alert {
                            kind: StatusKind::Error,
                            id: "finalise-refusal",
                            body: Html::text(why),
                            ..Alert::default()
                        })?,
                        None => Html::EMPTY,
                    },
                    controls: self
                        .finalise_refusal
                        .as_deref()
                        .is_some_and(|why| why.contains("separation of duties")),
                    reason: Field::in_form("finalise", "reason")
                        .id("finalise-reason")
                        .label("Reason")
                        .value(&self.finalise_reason)
                        .attr("maxlength", "500")
                        .required(),
                })
            } else {
                None
            },
            post_modal: match &self.post_dialog {
                Some(dialog) => dialog.render_modal()?,
                None => Html::EMPTY,
            },
        });
        view.render().map_err(|_| Error::Internal)
    }
}

impl LiveState<Scope, Error> for Detail {
    fn subscriptions(&mut self) -> Vec<Subscription> {
        self.follow.subscriptions()
    }
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut notice = None;
            let reload = match request.input {
                // The mount's first read, or a posting notice: an open
                // reconciliation follows the books; a finalised one cannot
                // change.
                LiveInput::Refresh => {
                    let posted = self.follow.posted();
                    !posted
                        || self
                            .report
                            .as_ref()
                            .is_none_or(|r| r.status == ReconciliationStatus::Open)
                }
                LiveInput::Params(_) => true,
                LiveInput::Event(v) => {
                    let event = v["type"].as_str();
                    if matches!(event, Some("clear-flash" | "finalising")) {
                        self.event(request.db, request.scope, request.credential, v)
                            .await?
                    } else {
                        let shown = self.flash.take();
                        let prev_refusal = self.finalise_refusal.take();
                        let done = self
                            .event(request.db, request.scope, request.credential, v)
                            .await;
                        notice = self.flash.clone().or_else(|| {
                            self.finalise_refusal
                                .clone()
                                .map(|text| (StatusKind::Error, text))
                        });
                        if self.flash.is_none() && self.finalise_refusal.is_none() {
                            self.flash = shown;
                        }
                        if event != Some("cancel_finalise")
                            && self.finalising
                            && self.finalise_refusal.is_none()
                        {
                            self.finalise_refusal = prev_refusal;
                        }
                        done?
                    }
                }
            };
            if reload {
                self.load(request.db, request.scope).await?;
            }
            if let Some((line, entry)) = self.returned.take() {
                self.match_returned(request.db, request.scope, line, entry)
                    .await?;
                self.load(request.db, request.scope).await?;
            }
            Ok(LiveBody {
                html: self.body(request.db, request.scope).await?,
                notice,
                ..Default::default()
            })
        })
    }
}
