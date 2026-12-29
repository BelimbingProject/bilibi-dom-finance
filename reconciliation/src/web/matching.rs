//! Mirrors Bilimbi `Finance.Reconciliation.Web.MatchingLive`: the statement
//! lines with no standing match beside the ledger entries on the account with
//! none, each line's suggested entry, and a form that matches whatever is
//! ticked on both sides, one or many each. Standing matches are listed and
//! unmatched with a reason through the shared operations. The dialog holds
//! the match ID so the browser only has to send the reason.
use super::{
    clear_flash, company, denied, event_type, flash_map, format::told, fx, record_id, render,
    Follow, Pages,
};
use crate::{
    BankAccount, CurrencyMismatchItem, LedgerItem, Match, MatchStatus, NewMatch, OpeningItem,
    PageOptions, StatementLineItem, IMPORT_STATEMENTS, MANAGE_MATCHES,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::{Format, Precision};
use bilibi_finance_ledger::{EntryLink, MinorUnits, Money};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::*, params, BackLink, BuiltinColumn, Button, ButtonVariant, Cell, EmptyState, Field,
    FilterToolbar, FlashMap, FlexRow, FlexTable, Header, Html, IconButton, IconKind, Instant,
    ListColumns, RowMode, StatusKind, TableEmpty, ToolbarControl,
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

const INDEX: &str = "/finance/reconciliation";

fn unmatch_message(error: bilibi_agent_api::Error) -> Result<String> {
    use crate::ReconciliationError as E;
    use bilibi_agent_api::Error as C;
    match error {
        C::Backend(
            error @ (Error::Unauthorized | Error::StepUpRequired { .. } | Error::Internal),
        ) => Err(error),
        C::Forbidden | C::Backend(Error::Forbidden) => Ok(denied()),
        C::NotFound | C::Backend(Error::NotFound) => Ok("The company could not be found.".into()),
        C::Backend(Error::Conflict) => Ok(bilibi_ui::stale_record().into()),
        C::Backend(error) => Err(error),
        C::InvalidInput(fields) => {
            if let Some(messages) = fields.get("reason") {
                let errors = messages
                    .iter()
                    .map(|message| crate::FieldError::new("reason", message.clone()))
                    .collect();
                return Ok(super::format::refusal(&E::Invalid(errors)));
            }
            let base = fields
                .get("base")
                .and_then(|messages| messages.first())
                .map(String::as_str)
                .unwrap_or("");
            Ok(if base == "This company is archived and read-only" {
                "The company is archived; nothing can be changed.".into()
            } else if base.is_empty() {
                "Something went wrong. Reload the page and try again.".into()
            } else {
                base.to_owned()
            })
        }
        _ => Ok("Something went wrong. Reload the page and try again.".into()),
    }
}

/// What the page last read through the facade.
struct Loaded {
    account: BankAccount,
    lines: Vec<StatementLineItem>,
    entries: Vec<LedgerItem>,
    opening_items: Vec<OpeningItem>,
    currency_mismatches: Vec<CurrencyMismatchItem>,
    suggestions: BTreeMap<i64, LedgerItem>,
    group_suggestions: BTreeMap<i64, Vec<LedgerItem>>,
    /// Standing matches, newest first.
    matches: Vec<Match>,
    account_units: MinorUnits,
    book_units: MinorUnits,
    can_match: bool,
    /// Whether any statement was ever imported: with none, an empty lines
    /// list is not "every line matched" but "nothing to match yet".
    has_statements: bool,
    can_import: bool,
}

pub(super) struct Matching {
    pages: Pages,
    id: i64,
    loaded: Option<Loaded>,
    lines_columns: ListColumns,
    entries_columns: ListColumns,
    matches_columns: ListColumns,
    selected_lines: BTreeSet<i64>,
    selected_entries: BTreeSet<i64>,
    /// Search of the lines and entries already loaded. Both sides stay on screen.
    line_find: String,
    entry_find: String,
    note: String,
    /// The match the unmatch dialog is open for: its id and number.
    unmatching: Option<(i64, i64)>,
    reason: String,
    flash: Option<(StatusKind, String)>,
    redirect: Option<String>,
    follow: Follow,
    opening_match: super::opening_match::OpeningMatch,
}

fn columns(id: &str, values: &[(&str, &str)]) -> Result<ListColumns> {
    ListColumns::mount(
        id,
        values
            .iter()
            .map(|(key, label)| match *key {
                // Bilimbi's selection column has no heading.
                "select" => BuiltinColumn {
                    short_label: String::new(),
                    ..BuiltinColumn::new(key, label)
                },
                "amount" => BuiltinColumn::new(key, label).right(),
                _ => BuiltinColumn::new(key, label),
            })
            .collect(),
    )
    .map_err(|_| Error::Internal)
}

#[derive(Template)]
#[template(path = "matching.html")]
struct View<'a> {
    header: Html,
    flash: FlashMap<'a>,
    can_match: bool,
    forbidden: Html,
    currency_mismatches: Html,
    line_count: Option<usize>,
    entry_count: Option<usize>,
    match_count: Option<usize>,
    lines: Html,
    entries: Html,
    opening_match: Html,
    matches: Html,
    selected_lines: usize,
    selected_entries: usize,
    lines_sum: String,
    entries_sum: String,
    note: Field,
    unmatching: Option<UnmatchView>,
}
struct UnmatchView {
    title: String,
    reason: Field,
}

/// Bilimbi's bare selection checkbox, which the match form reads through
/// `form=`: FlexTable carries forms of its own, which cannot nest in one.
#[derive(Template)]
#[template(
    source = r#"<label class="-mx-1 -my-1 inline-flex size-10 cursor-pointer items-center justify-center pointer-coarse:-my-2"><input type="checkbox" form="matching-form" name="{{ name }}" value="{{ value }}" id="{{ dom_id }}"{% if checked %} checked{% endif %} aria-label="{{ label }}" class="size-4" /></label>"#,
    ext = "html"
)]
struct Select<'a> {
    name: &'a str,
    value: i64,
    dom_id: String,
    checked: bool,
    label: String,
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

struct SuggestedEntry {
    /// The entry in its own words, linked to its journal.
    journal: Html,
    date: String,
    /// Each entry's amount when the suggestion is several entries. A single
    /// entry already shows that amount in the line's Amount column.
    amount: String,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% if !entries.is_empty() %}<span class="inline-flex items-center gap-2"><span id="line-{{ line }}-suggestion" class="flex flex-col">{% for entry in entries %}<span>{{ entry.journal|safe }} · <span class="whitespace-nowrap">{{ entry.date }}</span>{% if !entry.amount.is_empty() %} · <span class="whitespace-nowrap tabular-nums">{{ entry.amount }}</span>{% endif %}</span>{% endfor %}</span>{% if accept %}{% call ui::button(id=accept_id, button_type="button", event="accept", name="line", value=line.to_string()) %}Match{% endcall %}{% endif %}</span>{% endif %}"#,
    ext = "html"
)]
struct Suggested {
    line: i64,
    entries: Vec<SuggestedEntry>,
    accept: bool,
    accept_id: String,
}

/// A ledger entry as its journal's link ("Journal 12"), so a person can open
/// what was posted.
fn journal(entry: Option<&LedgerItem>) -> Result<Html> {
    EntryLink::html(entry.map(|e| e.entry_id), entry.map(|e| e.entry_number))
}

/// The entries a line's Match button would record: the one-entry suggestion,
/// or the several that sum to the line.
fn suggested_entries(loaded: &Loaded, line: i64) -> Result<Vec<SuggestedEntry>> {
    let entries = loaded
        .suggestions
        .get(&line)
        .map(|entry| vec![entry.clone()])
        .or_else(|| loaded.group_suggestions.get(&line).cloned())
        .unwrap_or_default();
    let show_amount = entries.len() > 1;
    entries
        .iter()
        .map(|entry| {
            Ok(SuggestedEntry {
                journal: EntryLink::named(entry.entry_id, &entry.description)?,
                date: bilibi_finance_ledger::dates::display(entry.entry_date),
                amount: if show_amount {
                    fx::format_amount(
                        entry.amount,
                        Some(loaded.account_units),
                        &loaded.account.currency_code,
                    )
                } else {
                    String::new()
                },
            })
        })
        .collect()
}

/// Whether a loaded line or entry matches the search already on the page.
fn find_hit(
    query: &str,
    description: &str,
    reference: Option<&str>,
    amount: Money,
    units: MinorUnits,
) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let plain = amount.shown(units);
    let digits = query.replace([',', ' '], "");
    description.to_lowercase().contains(&query)
        || reference.unwrap_or("").to_lowercase().contains(&query)
        || plain.contains(&query)
        || (!digits.is_empty() && plain.contains(&digits))
}

fn find_box(
    id: &'static str,
    input: &'static str,
    event: &'static str,
    label: &'static str,
    value: &str,
) -> Result<Html> {
    let mut toolbar = FilterToolbar::new(
        id,
        vec![ToolbarControl::search(
            input,
            "search",
            label,
            value,
            "Description, reference or amount",
        )],
    );
    toolbar.event = event;
    toolbar.class = "px-5 pt-3";
    render(toolbar)
}

fn described(text: &str, reference: Option<&str>, mode: RowMode) -> Result<Html> {
    render(Described {
        text,
        reference: reference.filter(|_| mode != RowMode::Compact),
    })
}

fn plural(count: usize, singular: &'static str, plural: &'static str) -> &'static str {
    if count == 1 {
        singular
    } else {
        plural
    }
}

/// A posted value in full (a 500-character reason or note can take 2 KiB,
/// past `form_values`' limit); the facade bounds it.
fn text(v: &serde_json::Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_owned()
}

/// The positive ids of a `name[]` list the form posted.
fn ids(v: &serde_json::Value, key: &str) -> BTreeSet<i64> {
    v[key]
        .as_array()
        .map(|values| {
            values
                .iter()
                .filter_map(|v| v.as_str().and_then(|s| s.parse().ok()))
                .filter(|id| *id > 0)
                .collect()
        })
        .unwrap_or_default()
}

impl Matching {
    pub(super) fn new(pages: &Pages, id: i64) -> Result<Self> {
        Ok(Self {
            pages: pages.clone(),
            id,
            loaded: None,
            lines_columns: columns(
                "unmatched-lines-table",
                &[
                    ("select", "Select"),
                    ("date", "Date"),
                    ("description", "Description"),
                    ("amount", "Amount"),
                    ("suggested", "Suggested"),
                ],
            )?,
            entries_columns: columns(
                "unmatched-entries-table",
                &[
                    ("select", "Select"),
                    ("entry", "Entry"),
                    ("date", "Date"),
                    ("description", "Description"),
                    ("amount", "Amount"),
                ],
            )?,
            matches_columns: columns(
                "standing-matches-table",
                &[
                    ("match", "Match"),
                    ("lines", "Statement lines"),
                    ("entries", "Entries"),
                    ("amount", "Amount"),
                    ("note", "Note"),
                    ("matched", "Matched"),
                ],
            )?,
            selected_lines: BTreeSet::new(),
            selected_entries: BTreeSet::new(),
            line_find: String::new(),
            entry_find: String::new(),
            note: String::new(),
            unmatching: None,
            reason: String::new(),
            flash: None,
            redirect: None,
            follow: Follow::default(),
            opening_match: super::opening_match::OpeningMatch::new(id),
        })
    }
    pub(super) fn follow(mut self, follow: Follow) -> Self {
        self.follow = follow;
        self
    }

    /// Bilimbi `load`: the account and what stands unmatched on it, or a
    /// redirect to the bank accounts with the refusal.
    async fn load(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        let company = company(scope)?;
        let r = &self.pages.reconciliation;
        let (account, _, account_units) = match self.pages.bank_account(db, scope, self.id).await? {
            Ok(read) => read,
            Err(e) => {
                self.flash = Some((StatusKind::Error, e));
                self.redirect = Some(INDEX.into());
                return Ok(());
            }
        };
        let read = self.pages.unmatched(db, scope, self.id).await?;
        let unmatched = match read {
            Ok(read) => read,
            Err(e) => {
                self.flash = Some((StatusKind::Error, e));
                self.redirect = Some(INDEX.into());
                return Ok(());
            }
        };
        let mut matches = vec![];
        loop {
            let after = matches.last().map(|m: &Match| m.id);
            let page = r
                .list_matches(
                    db,
                    scope,
                    company,
                    self.id,
                    &PageOptions {
                        limit: Some(500),
                        after,
                    },
                )
                .await;
            match told(page)? {
                Ok(page) => {
                    let done = page.len() < 500;
                    matches.extend(page);
                    if done {
                        break;
                    }
                }
                Err(_) => {
                    matches.clear();
                    break;
                }
            }
        }
        matches.retain(|m| m.status == MatchStatus::Matched);
        matches.reverse();
        let book = self.pages.book_currency(db, scope).await;
        let book_units = book
            .as_ref()
            .map(|b| b.minor_units)
            .unwrap_or_else(|| MinorUnits::new(2).unwrap());
        let has_statements = !unmatched.lines.is_empty()
            || match told(
                r.list_statements(
                    db,
                    scope,
                    company,
                    self.id,
                    &PageOptions {
                        limit: Some(1),
                        after: None,
                    },
                )
                .await,
            )? {
                Ok(statements) => !statements.is_empty(),
                // Unreadable here means unknown: keep the matched wording.
                Err(_) => true,
            };
        let lines: BTreeSet<i64> = unmatched.lines.iter().map(|l| l.line.id).collect();
        let entries: BTreeSet<i64> = unmatched.entries.iter().map(|e| e.entry_id).collect();
        self.selected_lines.retain(|id| lines.contains(id));
        self.selected_entries.retain(|id| entries.contains(id));
        self.loaded = Some(Loaded {
            account,
            lines: unmatched.lines,
            entries: unmatched.entries,
            opening_items: unmatched.opening_items,
            currency_mismatches: unmatched.currency_mismatches,
            suggestions: unmatched.suggestions,
            group_suggestions: unmatched.group_suggestions,
            matches,
            account_units,
            book_units,
            can_match: self.pages.allowed(db, scope, MANAGE_MATCHES).await?,
            has_statements,
            can_import: self.pages.allowed(db, scope, IMPORT_STATEMENTS).await?,
        });
        Ok(())
    }

    /// Bilimbi `match`: the facade, a flash either way, then a fresh read.
    async fn record(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        new: NewMatch,
    ) -> Result<()> {
        let mut input = serde_json::json!({
            "bank_account_id": self.id,
            "statement_line_ids": new.statement_line_ids,
            "entry_ids": new.entry_ids,
        });
        if let Some(note) = new.note {
            input["note"] = serde_json::json!(note);
        }
        match self
            .pages
            .write(
                db,
                scope,
                credential,
                event,
                "finance.reconciliation.match.create",
                input,
            )
            .await?
        {
            super::Written::Done(record) => {
                let number = record["match_number"].as_i64().unwrap_or_default();
                let lines = record["statement_line_count"].as_u64().unwrap_or_else(|| {
                    record["statement_line_ids"].as_array().map_or(0, Vec::len) as u64
                }) as usize;
                let entries = record["entry_count"]
                    .as_u64()
                    .unwrap_or_else(|| record["entries"].as_array().map_or(0, Vec::len) as u64)
                    as usize;
                self.flash = Some((
                    StatusKind::Success,
                    format!(
                        "Match {number} made: {lines} statement {} with {entries} {}.",
                        plural(lines, "line", "lines"),
                        plural(entries, "entry", "entries")
                    ),
                ));
                self.selected_lines.clear();
                self.selected_entries.clear();
                self.note.clear();
            }
            super::Written::Invalid(fields) => {
                self.flash = Some((StatusKind::Error, super::written_errors(fields)));
            }
            super::Written::Missing => {
                self.flash = Some((
                    StatusKind::Error,
                    "The bank account no longer exists.".into(),
                ));
            }
            super::Written::Refused(e) => {
                self.flash = Some((StatusKind::Error, e));
            }
        }
        self.load(db, scope).await
    }

    /// Bilimbi `authorize_event` for the match capability: refused, the page
    /// says so and nothing else happens.
    async fn may_match(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<bool> {
        let allowed = self.pages.allowed(db, scope, MANAGE_MATCHES).await?;
        if !allowed {
            self.flash = Some((StatusKind::Error, denied()));
        }
        Ok(allowed)
    }

    fn apply_selection(&mut self, v: &serde_json::Value) {
        let posted_lines = ids(v, "lines[]");
        let posted_entries = ids(v, "entries[]");
        if let Some(loaded) = &self.loaded {
            let units = loaded.account_units;
            let line_find = self.line_find.as_str();
            let entry_find = self.entry_find.as_str();
            self.selected_lines.retain(|id| {
                loaded.lines.iter().any(|item| {
                    item.line.id == *id
                        && !find_hit(
                            line_find,
                            &item.line.description,
                            item.line.reference.as_deref(),
                            item.line.amount,
                            units,
                        )
                })
            });
            self.selected_entries.retain(|id| {
                loaded.entries.iter().any(|entry| {
                    entry.entry_id == *id
                        && !find_hit(
                            entry_find,
                            &entry.description,
                            entry.reference.as_deref(),
                            entry.amount,
                            units,
                        )
                })
            });
            self.selected_lines.extend(
                posted_lines
                    .into_iter()
                    .filter(|id| loaded.lines.iter().any(|item| item.line.id == *id)),
            );
            self.selected_entries.extend(
                posted_entries
                    .into_iter()
                    .filter(|id| loaded.entries.iter().any(|entry| entry.entry_id == *id)),
            );
        } else {
            self.selected_lines.clear();
            self.selected_entries.clear();
        }
        self.note = text(v, "note");
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &serde_json::Value,
    ) -> Result<()> {
        match event_type(v)? {
            event @ ("opening_match_change"
            | "preview_opening_match"
            | "commit_opening_match"
            | "cancel_opening_match") => {
                let Some(loaded) = &self.loaded else {
                    return Ok(());
                };
                let items = loaded.opening_items.clone();
                let lines = loaded.lines.clone();
                if self
                    .opening_match
                    .event(
                        db,
                        &self.pages,
                        scope,
                        credential,
                        event,
                        v,
                        (&items, &lines),
                    )
                    .await?
                {
                    self.flash = Some((
                        StatusKind::Success,
                        "Opening item matched without another ledger entry.".into(),
                    ));
                    self.load(db, scope).await?;
                }
            }
            "clear-flash" => clear_flash(&mut self.flash, v),
            grid @ ("lines_grid" | "entries_grid" | "matches_grid") => {
                let columns = match grid {
                    "lines_grid" => &mut self.lines_columns,
                    "entries_grid" => &mut self.entries_columns,
                    _ => &mut self.matches_columns,
                };
                columns.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "find_lines" | "find_entries" => {
                let values = params::form_values_checked(v, "filters", params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?;
                let query = values.get("search").cloned().unwrap_or_default();
                if event_type(v)? == "find_lines" {
                    self.line_find = query;
                } else {
                    self.entry_find = query;
                }
            }
            "select" => {
                self.apply_selection(v);
            }
            "match" => {
                self.apply_selection(v);
                let new = NewMatch {
                    statement_line_ids: self.selected_lines.iter().copied().collect(),
                    entry_ids: self.selected_entries.iter().copied().collect(),
                    note: Some(self.note.clone()),
                };
                self.record(db, scope, credential, "match", new).await?;
            }
            "accept" => {
                if self.may_match(db, scope).await? {
                    let line = params::positive_id(v["line"].as_str()).unwrap_or(0);
                    let entry_ids = self.loaded.as_ref().and_then(|l| {
                        l.suggestions
                            .get(&line)
                            .map(|entry| vec![entry.entry_id])
                            .or_else(|| {
                                l.group_suggestions.get(&line).map(|entries| {
                                    entries.iter().map(|entry| entry.entry_id).collect()
                                })
                            })
                            .filter(|ids: &Vec<i64>| !ids.is_empty())
                    });
                    match entry_ids {
                        None => {
                            self.flash = Some((
                                StatusKind::Error,
                                "That suggestion is no longer available.".into(),
                            ))
                        }
                        Some(entry_ids) => {
                            let new = NewMatch {
                                statement_line_ids: vec![line],
                                entry_ids,
                                note: Some("Suggested match".into()),
                            };
                            self.record(db, scope, credential, "accept", new).await?;
                        }
                    }
                }
            }
            "unmatching" => {
                // Only a match this page shows; never an id of the browser's choosing.
                let id = record_id(v);
                self.unmatching = self
                    .loaded
                    .as_ref()
                    .and_then(|l| l.matches.iter().find(|m| Some(m.id) == id))
                    .map(|m| (m.id, m.match_number));
                self.reason.clear();
            }
            "cancel_unmatch" => self.unmatching = None,
            "unmatch_change" => self.reason = text(v, "unmatch[reason]"),
            "unmatch" => {
                self.reason = text(v, "unmatch[reason]");
                let Some((match_id, _)) = self.unmatching else {
                    return Ok(());
                };
                if !self.may_match(db, scope).await? {
                    return Ok(());
                }
                let is_opening = self
                    .loaded
                    .as_ref()
                    .and_then(|l| l.matches.iter().find(|m| m.id == match_id))
                    .is_some_and(|m| !m.opening_items.is_empty());
                if is_opening {
                    let call = bilibi_agent_api::page::Call {
                        scope,
                        credential,
                        service: super::PAGES,
                        event: "unmatch",
                        contract: "finance.reconciliation.opening.unmatch",
                    };
                    let result=self.pages.contracts.submit(db, &call, serde_json::json!({"company_id":company(scope)?,"match_id":match_id,"reason":self.reason})).await;
                    match result {
                        Ok(_) => {
                            self.flash =
                                Some((StatusKind::Success, "Opening item unmatched.".into()));
                            self.unmatching = None;
                            self.load(db, scope).await?;
                        }
                        Err(e) => {
                            self.flash = Some((
                                StatusKind::Error,
                                match e {
                                    bilibi_agent_api::Error::InvalidInput(fields) => fields
                                        .values()
                                        .flatten()
                                        .cloned()
                                        .collect::<Vec<_>>()
                                        .join(" "),
                                    _ => "The opening item could not be unmatched.".into(),
                                },
                            ));
                        }
                    }
                    return Ok(());
                }
                let call = bilibi_agent_api::page::Call {
                    scope,
                    credential,
                    service: super::PAGES,
                    event: "unmatch",
                    contract: "finance.reconciliation.match.unmatch",
                };
                let result = self
                    .pages
                    .contracts
                    .submit(
                        db,
                        &call,
                        serde_json::json!({
                            "company_id": company(scope)?,
                            "match_id": match_id,
                            "reason": self.reason,
                        }),
                    )
                    .await;
                match result {
                    Ok(value) => {
                        let message = match value["result"]["record"]["match_number"].as_i64() {
                            Some(number) => format!(
                                "Match {number} unmatched; its lines and entries are free again."
                            ),
                            None => {
                                "The match was undone. You can match the lines and entries again."
                                    .into()
                            }
                        };
                        self.flash = Some((StatusKind::Success, message));
                        self.unmatching = None;
                        self.load(db, scope).await?;
                    }
                    Err(error) => self.flash = Some((StatusKind::Error, unmatch_message(error)?)),
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    fn table(
        columns: &ListColumns,
        event: &'static str,
        rows: Vec<FlexRow>,
        actions: bool,
        empty: EmptyState,
        phone: &[&str],
    ) -> Result<Html> {
        let mut table = FlexTable::new(&columns.id, columns.flex_columns(), rows);
        table.event = event;
        table.framed = false;
        table.actions = actions;
        table.zoom = columns.zoom;
        table.suggestions = columns.flex_suggestions();
        table.empty = Some(TableEmpty::State(empty));
        let table = if phone.is_empty() {
            table
        } else {
            table.phone_columns(phone)
        };
        render(table)
    }

    async fn body(&self, db: &bilibi_database::Db, scope: &Scope) -> Result<String> {
        let Some(l) = &self.loaded else {
            // Out of reach: the live page redirects with the refusal.
            return render(EmptyState::missing(
                "Bank account unavailable",
                self.flash.as_ref().map_or("", |(_, e)| e.as_str()),
            ))
            .map(|html| html.as_str().to_owned());
        };
        let account_units = l.account_units;
        let book_units = l.book_units;
        let foreign = l.account.is_foreign();
        let display = self.pages.display(db, scope).await?;

        let mode = self.lines_columns.mode();
        let mut rows = vec![];
        for item in &l.lines {
            let line = &item.line;
            if !find_hit(
                &self.line_find,
                &line.description,
                line.reference.as_deref(),
                line.amount,
                account_units,
            ) {
                continue;
            }
            let date = line.line_date.to_string();
            let select = if l.can_match {
                render(Select {
                    name: "lines[]",
                    value: line.id,
                    dom_id: format!("line-{}-select", line.id),
                    checked: self.selected_lines.contains(&line.id),
                    label: format!("Select statement line {}", line.description),
                })?
            } else {
                Html::EMPTY
            };
            let mut row = FlexRow::new(line.id.to_string())
                .slot("select", select)
                .cell(
                    "date",
                    Cell::date(&date, &bilibi_finance_ledger::dates::display_text(&date)),
                )
                .slot(
                    "date",
                    super::nowrap(&bilibi_finance_ledger::dates::display_text(&date))?,
                )
                .cell("description", Cell::text(&line.description))
                .slot(
                    "description",
                    described(&line.description, line.reference.as_deref(), mode)?,
                )
                .cell(
                    "amount",
                    Cell::text(fx::format_amount(
                        line.amount,
                        Some(account_units),
                        &l.account.currency_code,
                    )),
                )
                .slot(
                    "suggested",
                    render(Suggested {
                        line: line.id,
                        entries: suggested_entries(l, line.id)?,
                        accept: l.can_match,
                        accept_id: format!("line-{}-accept", line.id),
                    })?,
                );
            row.dom_id = Some(format!("line-{}", line.id));
            rows.push(row);
        }
        let lines_empty = if !l.lines.is_empty() && !self.line_find.trim().is_empty() {
            EmptyState::missing(
                "No statement lines match",
                "Change the search. Every unmatched line is still loaded.",
            )
        } else if l.has_statements {
            EmptyState::missing(
                "Every statement line is matched",
                "Import the next statement to continue.",
            )
        } else {
            let empty = EmptyState::missing(
                "No statement lines yet",
                "Import a statement for this bank account, then match its lines here.",
            );
            if l.can_import {
                let href = format!(
                    "/finance/reconciliation/accounts/{}?do=import",
                    l.account.id
                );
                empty.action(render(Button {
                    id: "matching-import-statement",
                    href: &href,
                    variant: ButtonVariant::Primary,
                    body: Html::text("Import statement"),
                    ..Button::default()
                })?)
            } else {
                empty
            }
        };
        let lines = Self::table(
            &self.lines_columns,
            "lines_grid",
            rows,
            false,
            lines_empty,
            &["description", "date", "amount", "suggested", "select"],
        )?;
        let lines = if l.lines.is_empty() && self.line_find.is_empty() {
            lines
        } else {
            let mut html = find_box(
                "matching-lines-find",
                "matching-lines-search",
                "find_lines",
                "Search statement lines",
                &self.line_find,
            )?;
            html.push(&lines);
            html
        };

        let mode = self.entries_columns.mode();
        let mut rows = vec![];
        for entry in &l.entries {
            if !find_hit(
                &self.entry_find,
                &entry.description,
                entry.reference.as_deref(),
                entry.amount,
                account_units,
            ) {
                continue;
            }
            let date = entry.entry_date.to_string();
            let select = if l.can_match {
                render(Select {
                    name: "entries[]",
                    value: entry.entry_id,
                    dom_id: format!("entry-{}-select", entry.entry_id),
                    checked: self.selected_entries.contains(&entry.entry_id),
                    label: format!("Select entry {}", entry.entry_number),
                })?
            } else {
                Html::EMPTY
            };
            let mut row = FlexRow::new(entry.entry_id.to_string())
                .slot("select", select)
                .cell("entry", Cell::text(entry.entry_number.to_string()))
                .slot("entry", journal(Some(entry))?)
                .cell(
                    "date",
                    Cell::date(&date, &bilibi_finance_ledger::dates::display_text(&date)),
                )
                .slot(
                    "date",
                    super::nowrap(&bilibi_finance_ledger::dates::display_text(&date))?,
                )
                .cell("description", Cell::text(&entry.description))
                .slot(
                    "description",
                    described(&entry.description, entry.reference.as_deref(), mode)?,
                )
                .cell(
                    "amount",
                    Cell::text(fx::format_amount_pair(
                        entry.amount,
                        Some(account_units),
                        &entry.currency_code,
                        entry.functional_amount,
                        Some(book_units),
                        &l.account.book_currency_code,
                        true,
                    )),
                );
            row.dom_id = Some(format!("entry-{}", entry.entry_id));
            rows.push(row);
        }
        let entries_empty = if !l.entries.is_empty() && !self.entry_find.trim().is_empty() {
            EmptyState::missing(
                "No entries match",
                "Change the search. Every unmatched entry is still loaded.",
            )
        } else {
            EmptyState::missing(
                "Every entry on this account is matched",
                "Entries posted to the bank account appear here until a statement line matches them.",
            )
        };
        let entries = Self::table(
            &self.entries_columns,
            "entries_grid",
            rows,
            false,
            entries_empty,
            &["description", "entry", "date", "amount", "select"],
        )?;
        let entries = if l.entries.is_empty() && self.entry_find.is_empty() {
            entries
        } else {
            let mut html = find_box(
                "matching-entries-find",
                "matching-entries-search",
                "find_entries",
                "Search ledger entries",
                &self.entry_find,
            )?;
            html.push(&entries);
            html
        };

        let mut rows = vec![];
        for m in &l.matches {
            let (total, total_func) = m.amounts();
            let amount_text = if foreign {
                format!(
                    "{} ({})",
                    fx::format_decimal(total, Some(account_units), &l.account.currency_code),
                    fx::format_decimal(total_func, Some(book_units), &l.account.book_currency_code)
                )
            } else {
                fx::format_decimal(total, Some(account_units), &l.account.currency_code)
            };
            let time = display.render(m.matched_at, Format::DateTime, Precision::Minute);
            let mut journals = Html::EMPTY;
            for (i, e) in m.entries.iter().enumerate() {
                if i > 0 {
                    journals.push(&Html::text(", "));
                }
                journals.push(&journal(Some(e))?);
            }
            for i in &m.opening_items {
                if !journals.is_empty() {
                    journals.push(&Html::text(", "));
                }
                journals.push(&Html::text(&format!("Opening item #{}", i.source_id)));
            }
            let mut row = FlexRow::new(m.id.to_string())
                .cell("match", Cell::text(format!("#{}", m.match_number)))
                .cell("lines", Cell::text(m.statement_line_ids.len().to_string()))
                .cell(
                    "entries",
                    Cell::text(
                        m.entries
                            .iter()
                            .map(|e| e.entry_number.to_string())
                            .chain(
                                m.opening_items
                                    .iter()
                                    .map(|i| format!("Opening #{}", i.source_id)),
                            )
                            .collect::<Vec<_>>()
                            .join(", "),
                    ),
                )
                .slot("entries", journals)
                .cell("amount", Cell::text(amount_text))
                .cell("note", Cell::text(m.note.clone().unwrap_or_default()))
                .cell(
                    "matched",
                    Cell::instant(Instant::new(
                        &time.iso,
                        &time.text,
                        &time.company,
                        &time.utc,
                        time.mode.as_str(),
                    )),
                );
            row.dom_id = Some(format!("match-{}", m.id));
            if l.can_match {
                let label = format!("Unmatch match {}", m.match_number);
                row.actions = render(IconButton {
                    id: &format!("match-{}-unmatch", m.id),
                    kind: IconKind::Danger,
                    event: "unmatching",
                    name: "id",
                    value: &m.id.to_string(),
                    ..IconButton::new("link-slash", &label)
                })?;
            }
            rows.push(row);
        }
        let matches = Self::table(
            &self.matches_columns,
            "matches_grid",
            rows,
            l.can_match && !l.matches.is_empty(),
            EmptyState::missing(
                "No matches yet",
                "Lines matched above are listed here and can be unmatched with a reason.",
            ),
            &[],
        )?;

        let sum = |items: Vec<Decimal>| {
            if foreign {
                fx::format_decimal(
                    items.into_iter().sum(),
                    Some(account_units),
                    &l.account.currency_code,
                )
            } else {
                bilibi_finance_ledger::Money::display_decimal(
                    items.into_iter().sum(),
                    account_units,
                )
            }
        };
        let back = format!("/finance/reconciliation/accounts/{}", l.account.id);
        let header = render(Header {
            title: Html::text(&format!("{}: matching", l.account.name)),
            subtitle: "Match each bank line to what is in the books.",
            title_actions: fx::currency_badge(&l.account.currency_code, foreign)?,
            actions: render(BackLink {
                href: &back,
                id: "matching-back",
                title: &l.account.name,
                ..BackLink::default()
            })?,
        })?;
        View {
            header,
            flash: flash_map(&self.flash),
            can_match: l.can_match,
            forbidden: if l.can_match {
                Html::EMPTY
            } else {
                render(EmptyState::forbidden("match statement lines").id("matching-forbidden"))?
            },
            currency_mismatches: fx::currency_mismatch_alert(
                "matching-currency-mismatches",
                &l.account.currency_code,
                &l.currency_mismatches,
            )?,
            line_count: Some(l.lines.len()),
            entry_count: Some(l.entries.len()),
            match_count: Some(l.matches.len()),
            lines,
            entries,
            opening_match: {
                let mut html = self.opening_match.body(
                    &l.opening_items,
                    &l.lines,
                    account_units,
                    &l.account.currency_code,
                    l.can_match,
                )?;
                html.push(&self.opening_match.modal().await?);
                html
            },
            matches,
            selected_lines: self.selected_lines.len(),
            selected_entries: self.selected_entries.len(),
            lines_sum: sum(l
                .lines
                .iter()
                .filter(|i| self.selected_lines.contains(&i.line.id))
                .map(|i| i.line.amount.amount())
                .collect()),
            entries_sum: sum(l
                .entries
                .iter()
                .filter(|e| self.selected_entries.contains(&e.entry_id))
                .map(|e| e.amount.amount())
                .collect()),
            note: Field::named("note")
                .id("match-note")
                .label("Note")
                .value(&self.note)
                .attr("maxlength", "500")
                .wrapper_class("mb-0 grow"),
            unmatching: self.unmatching.map(|(_, number)| UnmatchView {
                title: format!("Unmatch match {number}"),
                reason: Field::in_form("unmatch", "reason")
                    .id("unmatch-reason")
                    .label("Reason")
                    .value(&self.reason)
                    .attr("maxlength", "500")
                    .required(),
            }),
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

impl LiveState<Scope, Error> for Matching {
    fn subscriptions(&mut self) -> Vec<Subscription> {
        self.follow.subscriptions()
    }
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut notice = None;
            match request.input {
                // The mount's first read, or a posting on the account, which
                // changes the ledger side.
                LiveInput::Refresh | LiveInput::Params(_) => {
                    self.follow.posted();
                    self.load(request.db, request.scope).await?
                }
                LiveInput::Event(v) => {
                    if v["type"] == "clear-flash" {
                        self.event(request.db, request.scope, request.credential, v)
                            .await?;
                    } else {
                        let shown = self.flash.take();
                        let done = self
                            .event(request.db, request.scope, request.credential, v)
                            .await;
                        notice = self.flash.clone();
                        self.flash = notice.clone().or(shown);
                        done?;
                    }
                }
            }
            if let Some(redirect) = self.redirect.take() {
                return Ok(LiveBody {
                    redirect: Some(redirect),
                    flash: self.flash.take(),
                    ..Default::default()
                });
            }
            Ok(LiveBody {
                html: self.body(request.db, request.scope).await?,
                notice,
                ..Default::default()
            })
        })
    }
}
