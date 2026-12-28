//! Journals: postings from every source and unposted manual journals.
//! Approved manual journals appear as their posting; waiting journals post nothing.
mod draft;
mod form;

use self::draft::{
    DimensionOffer, DimensionValueOffer, Draft, LineDraft, RateTypeOption, MAX_LINES,
};
use super::{
    event_type, figure, filter_combobox, journal_period::Window, no_company, render, shell,
    source_label, unavailable, view, Failure, Flash, Pages, Read, Refusal,
};
use crate::SUBMIT_JOURNALS;
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::{filter::Outcome, Clock, Mode, PeriodFilter, Preset};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::FILTERS_FORM,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Alert, Badge, BadgeKind, BuiltinColumn, Button, Card, Cell, Choice, ColumnsOutcome,
    CreateButton, EmptyState, Field, Filter, FilterToolbar, FlexRow, FlexTable, Header, Html,
    IconButton, InputKind, ListColumns, ListSpec, ListState, Modal, ModalWidth, PageVariant,
    RecordLink, StatusKind, TableEmpty, ToolbarControl,
};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

pub(super) const INDEX: &str = "/finance/ledger/journals";
const LIMIT: usize = 100;
const FILTER_ID: &str = "ledger-journals-period";
const ALL_DATES: &str = "all";
fn clear_event() -> String {
    format!("period_clear:{FILTER_ID}")
}

const BOOK_UNREADABLE: &str =
    "The company's book could not be read. Reload the page and try again.";

static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        page_sizes: vec![100],
        default_page_size: 100,
        filters: BTreeMap::from([
            (
                "status".into(),
                Filter::one_of(
                    &[
                        "all",
                        "submitted",
                        "posted",
                        "reversed",
                        "reversal",
                        "rejected",
                        "withdrawn",
                    ],
                    "all",
                ),
            ),
            (
                "entered_late".into(),
                Filter::one_of(&["all", "late", "pending", "reviewed"], "all"),
            ),
            ("after".into(), Filter::string("")),
            ("source".into(), Filter::string("")),
            ("account".into(), Filter::string("")),
            ("through".into(), Filter::string("")),
        ]),
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("manual journals list spec")
});

pub(super) struct Journals {
    pages: Pages,
    list: ListState,
    columns: ListColumns,
    loaded_keys: Option<Vec<String>>,
    flash: Flash,
    draft: Option<Draft>,
    currencies: view::CurrencyOptions,
    rate_types: Vec<RateTypeOption>,
    dimension_offers: Vec<DimensionOffer>,
    destination: Option<String>,
    /// A journal named in the address (`correct` or `copy`) whose dialog is
    /// still to open: it is read through the contract on the first update.
    opening: Option<Opening>,
    framed: bool,
    window: Window,
    period: PeriodFilter,
    browser_zone: Option<String>,
    timezone_request: String,
}

/// How an address names an earlier journal to prefill the dialog from.
#[derive(Clone, Copy)]
struct Opening {
    id: i64,
    /// Whether submitting withdraws it (a correction) or it only prefills.
    replaces: bool,
}

impl Opening {
    fn parse(query: &HashMap<String, String>) -> Option<Self> {
        let find = |key: &str| query.get(key).and_then(|v| v.parse::<i64>().ok());
        find("correct")
            .map(|id| Self { id, replaces: true })
            .or_else(|| {
                find("copy").map(|id| Self {
                    id,
                    replaces: false,
                })
            })
    }
}

impl Journals {
    pub(super) fn new(pages: Pages, query: &HashMap<String, String>, framed: bool) -> Result<Self> {
        let columns = vec![
            BuiltinColumn::new("number", "Number"),
            BuiltinColumn::new("date", "Date"),
            BuiltinColumn::new("description", "Description"),
            BuiltinColumn::new("source", "Source"),
            BuiltinColumn::new("status", "Status"),
            BuiltinColumn::new("amount", "Amount").right(),
        ];
        let window = Window::parse(query);
        let clock = Clock {
            timezone: "Etc/UTC".into(),
            // company-day: a placeholder; the first load sets the company's clock.
            today: Timestamp::now().to_zoned(jiff::tz::TimeZone::UTC).date(),
        };
        Ok(Self {
            period: PeriodFilter::new(FILTER_ID, window.widget(&clock), &clock),
            window,
            browser_zone: None,
            timezone_request: Timestamp::now().to_string(),
            pages: pages.clone(),
            list: ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?,
            // A request number matters only while a journal waits, so it is
            // offered in the column picker rather than shown on every row.
            columns: ListColumns::mount("ledger-journals-table", columns)
                .map_err(|_| Error::Internal)?
                .with_record_fields([
                    bilibi_ui::RecordField::new(
                        "request",
                        "Request",
                        bilibi_ui::RecordFieldType::String,
                    ),
                    bilibi_ui::RecordField::new(
                        "recording",
                        "Recording",
                        bilibi_ui::RecordFieldType::String,
                    ),
                    bilibi_ui::RecordField::new(
                        "review",
                        "Late review",
                        bilibi_ui::RecordFieldType::String,
                    ),
                ]),
            flash: Flash::default(),
            loaded_keys: None,
            draft: None,
            currencies: view::CurrencyOptions::default(),
            rate_types: Vec::new(),
            dimension_offers: Vec::new(),
            destination: None,
            opening: Opening::parse(query),
            framed,
        })
    }

    fn filter(&self, key: &str) -> &str {
        self.list.filters.get(key).map_or("", String::as_str)
    }

    async fn view(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<LiveBody> {
        let can_submit = self.pages.allowed(db, scope, SUBMIT_JOURNALS).await?;
        let mut body = Html::EMPTY;
        let mut actions = Html::EMPTY;
        let mut shown = 0;
        if Pages::company(scope).is_none() {
            body.push(&no_company("ledger-journals-no-company")?);
        } else {
            match self.pages.book(db, scope).await? {
                Err(refused) => body.push(&unavailable(
                    "ledger-journals-refused",
                    "manual journals",
                    &refused,
                )?),
                Ok(state) => match state.book {
                    None => {
                        let company = Pages::company(scope).unwrap_or(0);
                        let href = format!(
                            "/finance/ledger/books/{company}?next=/finance/ledger/journals"
                        );
                        body.push(&render(
                            EmptyState::missing(
                                "The book is not open yet",
                                "Open the company's book before you submit a journal.",
                            )
                            .id("ledger-journals-no-book")
                            .action(render(Button {
                                id: "ledger-journals-open-book",
                                href: &href,
                                body: Html::text("Open the book"),
                                ..Button::default()
                            })?),
                        )?);
                    }
                    Some(book) => {
                        if let Some(company) = Pages::company(scope) {
                            if let Some(notice) =
                                self.pages.year_notice_in(db, scope, company).await
                            {
                                body.push(&notice.render("ledger-journals-next-year", None)?);
                            }
                        }
                        if can_submit {
                            let opening = self
                                .pages
                                .read(db, scope, "finance.ledger.opening_balances.get", json!({}))
                                .await?;
                            if !matches!(opening, Read::Found(ref value) if matches!(value["opening"]["status"].as_str(), Some("approved" | "posted")))
                            {
                                actions.push(&render(Button {
                                    id: "ledger-opening-new",
                                    href: super::opening::PATH,
                                    body: Html::text("Opening balances"),
                                    ..Button::default()
                                })?);
                            }
                            actions.push(&render(CreateButton {
                                noun: "Journal",
                                id: "ledger-journal-new",
                                class: "text-xs",
                                event: "new",
                                button_type: "button",
                                ..CreateButton::default()
                            })?);
                        }
                        shown = self.table(db, scope, book.minor_units, &mut body).await?;
                    }
                },
            }
        }
        let mut page = render(Header {
            title: Html::text("Journals"),
            subtitle: "",
            title_actions: bilibi_ui::Html::EMPTY,
            actions,
        })?;
        page.push(&body);
        if let Some(draft) = &self.draft {
            if can_submit {
                let accounts = self.pages.chart(db, scope).await?.unwrap_or_default();
                let rule = self.pages.submission_rule(db, scope).await?;
                let requires_approval = rule.as_ref().is_ok_and(|r| r.requires_approval);
                let form = draft.render_form(
                    &accounts,
                    &self.currencies,
                    &self.rate_types,
                    &self.dimension_offers,
                    &rule,
                )?;
                let (title, description) = match draft.replaces.as_ref() {
                    Some(replaces) => (
                        format!("Correct journal {}", replaces.number),
                        if requires_approval {
                            format!(
                                "Withdraws journal {} and sends this correction for approval.",
                                replaces.number
                            )
                        } else {
                            format!(
                                "Withdraws journal {} and posts this correction in its place.",
                                replaces.number
                            )
                        },
                    ),
                    None => (
                        "New manual journal".into(),
                        "Total debits must equal total credits.".into(),
                    ),
                };
                page.push(&render(Modal {
                    id: "ledger-journal-modal",
                    title: &title,
                    cancel_event: "close_modal",
                    width: ModalWidth::Wide,
                    description: &description,
                    body: form,
                    ..Modal::default()
                })?);
            }
        }
        let mut query = self.list.to_params();
        query.extend(self.window.params());
        if let Some(draft) = &self.draft {
            match &draft.replaces {
                Some(replaces) => query.insert("correct".into(), replaces.id.to_string()),
                None => query.insert("new".into(), "1".into()),
            };
        }
        Ok(LiveBody {
            html: shell("ledger-journals", PageVariant::List, &self.flash, page)?,
            query,
            rows: shown,
            redirect: self.destination.take(),
            ..LiveBody::default()
        })
    }

    async fn clock(&self, db: &bilibi_database::Db, scope: &Scope) -> Result<(Clock, bool)> {
        let display = self.pages.display(db, scope).await?;
        let settled = display.mode != Mode::Local || self.browser_zone.is_some();
        Ok((
            display.clock(self.browser_zone.as_deref(), Timestamp::now()),
            settled,
        ))
    }

    async fn table(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        units: u8,
        body: &mut Html,
    ) -> Result<usize> {
        let (clock, settled) = self.clock(db, scope).await?;
        if let Some(period) = self.window.resolved(&clock) {
            if (self.window.from != Some(period.from) || self.window.to != Some(period.to))
                && (settled || self.window.from.is_none())
            {
                self.list.filters.insert("after".into(), String::new());
                self.window.apply(period);
            }
        }
        self.period.set(self.window.widget(&clock), &clock);
        let mut input = json!({"page_size": LIMIT});
        if let Some(date) = self.window.from {
            input["from"] = json!(date.to_string());
        }
        if let Some(date) = self.window.to {
            input["to"] = json!(date.to_string());
        }
        if self.filter("status") != "all" {
            input["status"] = json!(self.filter("status"));
        }
        match self.filter("entered_late") {
            "late" => input["recording"] = json!("late"),
            "pending" | "reviewed" => input["review"] = json!(self.filter("entered_late")),
            _ => {}
        }
        if !self.filter("source").is_empty() {
            input["source"] = json!(self.filter("source"));
        }
        if let Ok(id) = self.filter("account").parse::<i64>() {
            input["account_id"] = json!(id);
        }
        let search: String = self.list.search.trim().chars().take(100).collect();
        if !search.is_empty() {
            input["search"] = json!(search);
        }
        if let Ok(n) = self.filter("through").parse::<i64>() {
            input["through_entry_number"] = json!(n);
        }
        let cursor: Vec<_> = self.filter("after").split('|').collect();
        if cursor.len() == 3 {
            if let Ok(id) = cursor[1].parse::<i64>() {
                input["after_time"] = json!(cursor[0]);
                input["after_id"] = json!(id);
                input["after_kind"] = json!(cursor[2]);
            }
        }
        let value = match self
            .pages
            .read(db, scope, "finance.ledger.journals.list", input)
            .await?
        {
            Read::Found(value) => value,
            other => {
                body.push(&unavailable("ledger-journals-refused", "journals", &other)?);
                return Ok(0);
            }
        };
        let records: Vec<ListRow> = view::parse(value["records"].clone()).unwrap_or_default();
        let can_post = self.pages.allowed(db, scope, crate::POST_ENTRIES).await?;
        let can_submit = self.pages.allowed(db, scope, SUBMIT_JOURNALS).await?;
        let mut sources = vec![
            Choice::new("All sources", ""),
            Choice::new("Manual", "manual"),
            Choice::new("Opening", "opening"),
        ];
        if let Some(items) = value["sources"].as_array() {
            for item in items {
                if let Some(source) = item.as_str() {
                    sources.push(Choice::new(source_label(source), source));
                }
            }
        }
        let form = self.list.filters_form();
        // The toolbar takes the first row; the account and the period, which
        // it cannot hold yet, share the second at the same height.
        let mut toolbar = FilterToolbar::new(
            "ledger-journals-filters",
            vec![
                ToolbarControl::search(
                    "ledger-journals-search",
                    "search",
                    "Search",
                    &form["search"],
                    "Search by number, description or reference…",
                ),
                ToolbarControl::select(
                    "ledger-journals-status",
                    "status",
                    "Status",
                    &form["status"],
                    vec![
                        Choice::new("All statuses", "all"),
                        Choice::new("Waiting for approval", "submitted"),
                        Choice::new("Posted", "posted"),
                        Choice::new("Reversed", "reversed"),
                        Choice::new("Reversal", "reversal"),
                        Choice::new("Rejected", "rejected"),
                        Choice::new("Withdrawn", "withdrawn"),
                    ],
                ),
                ToolbarControl::select(
                    "ledger-journals-recording",
                    "entered_late",
                    "Entered late",
                    &form["entered_late"],
                    vec![
                        Choice::new("All entries", "all"),
                        Choice::new("Entered late", "late"),
                        Choice::new("Not reviewed", "pending"),
                        Choice::new("Reviewed", "reviewed"),
                    ],
                ),
                ToolbarControl::select(
                    "ledger-journals-source",
                    "source",
                    "Source",
                    &form["source"],
                    sources,
                ),
            ],
        );
        toolbar.class = "w-full";
        let toolbar = render(toolbar)?;
        let chart = self.pages.chart(db, scope).await?.unwrap_or_default();
        let account = filter_combobox(
            "ledger-journals-account",
            "account",
            "Account",
            &form["account"],
            "All accounts",
            view::by_name(chart.iter().filter(|a| !a.is_group))
                .iter()
                .map(|a| view::account_choice(a))
                .collect(),
        )?;
        let mut clear = Html::EMPTY;
        let period = if self.window.is_all() && !self.period.is_open() {
            let mut options = vec![Choice::new("All dates", ALL_DATES)];
            options.extend(
                Preset::ALL
                    .iter()
                    .map(|(label, preset)| Choice::new(*label, preset.as_str())),
            );
            render(AllDates {
                id: format!("{FILTER_ID}-all"),
                event: self.period.select_event(),
                field: render(
                    Field::in_form("period_filter", "period")
                        .id(format!("{FILTER_ID}-period"))
                        .kind(InputKind::Select)
                        .label(self.period.label.clone())
                        .label_class("sr-only")
                        .wrapper_class("mb-0")
                        .value(ALL_DATES)
                        .options(options),
                )?,
            })?
        } else {
            if !self.window.is_all() {
                clear = render(Button {
                    id: "ledger-journals-period-clear",
                    button_type: "button",
                    event: &clear_event(),
                    body: Html::text("All dates"),
                    ..Button::default()
                })?;
            }
            render(self.period.clone())?
        };
        body.push(&render(FilterRegion {
            timezone_request: &self.timezone_request,
            toolbar,
            account,
            period,
            clear,
        })?);
        if !self.filter("through").is_empty() {
            body.push(&render(Alert {
                id: "ledger-journals-through",
                kind: StatusKind::Info,
                class: "mb-3",
                body: Html::text(&format!("Showing entries through number {}, as the trial balance counted them. Later entries and unposted journals are left out.", self.filter("through"))),
            })?);
        }
        let keys: Vec<_> = records
            .iter()
            .map(|row| format!("{}-{}", row.kind, row.id))
            .collect();
        if self.loaded_keys.as_ref() != Some(&keys) {
            self.columns
                .load(&records, |row| format!("{}-{}", row.kind, row.id));
            self.loaded_keys = Some(keys);
        }
        let mut rows = Vec::new();
        for record in &records {
            let href = if record.kind == "entry" {
                format!("/finance/ledger/journals/entry-{}", record.id)
            } else {
                format!("{INDEX}/{}", record.id)
            };
            let key = format!("{}-{}", record.kind, record.id);
            let record_id = if record.kind == "entry" {
                record.id.to_string()
            } else {
                key.clone()
            };
            let status = match record.status.as_str() {
                "posted" => Badge::status(BadgeKind::Success, "Posted"),
                "reversed" => Badge::status(BadgeKind::Warning, "Reversed"),
                "reversal" => Badge::status(BadgeKind::Neutral, "Reversal"),
                "rejected" => Badge::status(BadgeKind::Danger, "Rejected"),
                "withdrawn" => Badge::status(BadgeKind::Neutral, "Withdrawn"),
                _ => Badge::status(BadgeKind::Warning, "Waiting for approval"),
            };
            let link = |body: Html| {
                render(RecordLink {
                    workspace: self.framed,
                    kind: crate::MODULE,
                    record_id: &record_id,
                    href: &href,
                    class: "font-medium text-ink-strong hover:underline",
                    body,
                })
            };
            let mut row = FlexRow::new(&key)
                .cell(
                    "request",
                    Cell::text(record.request.map(|n| n.to_string()).unwrap_or_default()),
                )
                .cell("date", Cell::text(crate::dates::display_text(&record.date)));
            row = match record.number {
                Some(number) => row
                    .slot("number", link(Html::text(&number.to_string()))?)
                    .cell("description", Cell::text(&record.description)),
                None => row
                    .cell("number", Cell::text(""))
                    .slot("description", link(Html::text(&record.description))?),
            };
            let recording = match record.recording.as_str() {
                "late" => format!(
                    "Entered {} days late",
                    record.recorded_days.unwrap_or_default()
                ),
                "approaching" => format!(
                    "Approaching late · {} days",
                    record.recorded_days.unwrap_or_default()
                ),
                "on_time" => "On time".into(),
                _ => "—".into(),
            };
            let review = match record.review.as_str() {
                "pending" => Some("Not reviewed"),
                "reviewed" => Some("Reviewed"),
                _ => None,
            };
            let mut status = render(status)?;
            if let Some(review) = review {
                status.push(&render(LateNote {
                    text: format!("{recording} · {review}"),
                })?);
            }
            row = row
                .cell(
                    "source",
                    Cell::text(if record.source == "manual" {
                        "Manual".to_owned()
                    } else {
                        source_label(&record.source)
                    }),
                )
                .slot("status", status)
                .cell("recording", Cell::text(&recording))
                .cell("review", Cell::text(review.unwrap_or("—")))
                .slot(
                    "amount",
                    figure(&crate::Money::display_decimal(
                        view::decimal(&record.amount),
                        crate::MinorUnits::new(i64::from(units)),
                    ))?,
                );
            // The row's own verbs are local, so they are plain icon buttons
            // with a tooltip, never Non-local actions: reverse a posted manual entry,
            // or start a new journal from a rejected or withdrawn one. Each
            // opens the dialog of the page that owns it.
            let mut actions = Html::EMPTY;
            if record.kind == "entry"
                && record.source == "manual"
                && record.status == "posted"
                && can_post
            {
                let label = format!(
                    "Reverse entry {}",
                    record.number.map(|n| n.to_string()).unwrap_or_default()
                );
                actions.push(&render(IconButton {
                    id: &format!("ledger-{key}-reverse"),
                    href: &format!("{href}?reverse=1"),
                    ..IconButton::new("arrow-uturn-left", &label)
                })?);
            }
            if record.kind != "entry"
                && matches!(record.status.as_str(), "rejected" | "withdrawn")
                && can_submit
            {
                actions.push(&render(IconButton {
                    id: &format!("ledger-{key}-copy"),
                    href: &format!("{INDEX}?copy={}", record.id),
                    ..IconButton::new("document-duplicate", "Copy to a new journal")
                })?);
            }
            row.actions = actions;
            row.dom_id = Some(format!("ledger-{key}"));
            rows.push(row);
        }
        let actions = rows.iter().any(|row| !row.actions.is_empty());
        let mut table = FlexTable::new("ledger-journals-table", self.columns.flex_columns(), rows)
            .phone_columns(&["number", "description", "amount", "status"]);
        table.actions = actions;
        table.caption = "Journals";
        table.framed = false;
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.empty = Some(TableEmpty::Content(Html::text(
            "No journals match these filters.",
        )));
        let mut card = render(table)?;
        if value["more"].as_bool() == Some(true) {
            if let Some(last) = records.last() {
                let mut later = self.list.clone();
                later.filters.insert(
                    "after".into(),
                    format!("{}|{}|{}", last.stamp, last.id, last.kind),
                );
                let mut query = later.to_params();
                query.extend(self.window.params());
                card.push(&render(LaterLink {
                    href: params::address(INDEX, &query),
                })?);
            }
        }
        body.push(&render(Card {
            id: "ledger-journals-card",
            inner_class: "p-0",
            body: card,
            ..Card::default()
        })?);
        Ok(records.len())
    }

    async fn load_dialog_reference(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        if let Read::Found(v) = self
            .pages
            .read(db, scope, "finance.ledger.book.currencies", json!({}))
            .await?
        {
            self.currencies = view::parse(v).unwrap_or_default();
        }
        if let Read::Found(v) = self
            .pages
            .read(
                db,
                scope,
                "finance.ledger.exchange_rate.type.list",
                json!({}),
            )
            .await?
        {
            self.rate_types = view::parse(v["records"].clone()).unwrap_or_default();
        }
        self.dimension_offers = self.dimension_catalog(db, scope).await?;
        if let Some(draft) = &mut self.draft {
            draft.dimension_ids = self.dimension_offers.iter().map(|offer| offer.id).collect();
        }
        Ok(())
    }

    async fn dimension_catalog(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<Vec<DimensionOffer>> {
        let listed = match self
            .pages
            .read(db, scope, "finance.ledger.dimension.list", json!({}))
            .await?
        {
            Read::Found(value) => value,
            _ => return Ok(Vec::new()),
        };
        let mut offers = Vec::new();
        let records = listed["records"].as_array().cloned().unwrap_or_default();
        for record in records {
            if record["is_active"] != json!(true) {
                continue;
            }
            let Some(id) = record["id"].as_i64() else {
                continue;
            };
            let detail = match self
                .pages
                .read(
                    db,
                    scope,
                    "finance.ledger.dimension.get",
                    json!({"dimension_id": id}),
                )
                .await?
            {
                Read::Found(value) => value,
                _ => continue,
            };
            let mut values = Vec::new();
            for row in detail["values"].as_array().cloned().unwrap_or_default() {
                if row["is_active"] != json!(true) {
                    continue;
                }
                let Some(value_id) = row["id"].as_i64() else {
                    continue;
                };
                values.push(DimensionValueOffer {
                    id: value_id,
                    name: row["name"].as_str().unwrap_or("Value").to_owned(),
                    code: row["code"].as_str().unwrap_or("").to_owned(),
                });
            }
            values.sort_by(|left, right| left.name.cmp(&right.name));
            offers.push(DimensionOffer {
                id,
                name: record["name"].as_str().unwrap_or("Dimension").to_owned(),
                values,
            });
        }
        offers.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(offers)
    }

    async fn submit(&mut self, r: &mut LiveRequest<'_, Scope>) -> Result<()> {
        let Some(draft) = &mut self.draft else {
            return Ok(());
        };
        let input = draft.input();
        let (event, contract) = if draft.replaces.is_some() {
            ("replace_journal", "finance.ledger.journal.replace")
        } else {
            ("submit_journal", "finance.ledger.journal.submit")
        };
        match self
            .pages
            .submit(r.db, r.scope, r.credential, event, contract, input)
            .await?
        {
            Ok(done) => {
                let number = done["result"]["record"]["journal_number"].as_i64();
                let posted = done["result"]["record"]["status"] == "posted";
                let replaced = draft.replaces.as_ref().map(|replaces| replaces.number);
                self.draft = None;
                self.flash.success(match (posted, number, replaced) {
                    (true, _, Some(old)) => {
                        format!("Journal {old} is withdrawn and the replacement is posted.")
                    }
                    (true, _, None) => "Journal posted.".into(),
                    (false, Some(n), Some(old)) => format!(
                        "Journal {old} is withdrawn. Journal {n} is submitted in its place and awaiting approval."
                    ),
                    (false, Some(n), None) => {
                        format!("Journal {n} is submitted and awaiting approval.")
                    }
                    (false, None, _) => "The journal is submitted.".into(),
                });
            }
            Err(Failure::Refused(refusal)) => {
                draft.refusal = refusal;
                draft.notice.clear();
            }
            Err(failure) => draft.notice = failure.text("The journal"),
        }
        Ok(())
    }

    /// Opens the dialog for a new journal.
    async fn open_new(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        if !self.pages.allowed(db, scope, SUBMIT_JOURNALS).await? {
            return Ok(());
        }
        match self.book_info(db, scope).await? {
            Ok((currency, units)) => {
                self.load_dialog_reference(db, scope).await?;
                let today = self.pages.today(db, scope).await?.to_string();
                let mut draft = Draft::new(today, currency, units);
                draft.dimension_ids = self.dimension_offers.iter().map(|offer| offer.id).collect();
                self.draft = Some(draft);
            }
            Err(text) => self.flash.error(text),
        }
        Ok(())
    }

    /// Opens the dialog prefilled from an earlier journal the address names:
    /// a correction of the person's own waiting journal, or a new journal
    /// started from a rejected one. The journal is read through its contract,
    /// so only what the person may see is copied.
    async fn open_from(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        opening: Opening,
    ) -> Result<()> {
        if !self.pages.allowed(db, scope, SUBMIT_JOURNALS).await? {
            return Ok(());
        }
        let (currency, units) = match self.book_info(db, scope).await? {
            Ok(info) => info,
            Err(text) => {
                self.flash.error(text);
                return Ok(());
            }
        };
        let journal: view::Journal = match self
            .pages
            .read(
                db,
                scope,
                "finance.ledger.journal.get",
                json!({"journal_id": opening.id}),
            )
            .await?
        {
            Read::Found(value) => match view::parse(value) {
                Some(journal) => journal,
                None => {
                    self.flash.error("The journal could not be read.");
                    return Ok(());
                }
            },
            Read::Denied => {
                self.flash.error(super::denied());
                return Ok(());
            }
            _ => {
                self.flash.error("That journal does not exist.");
                return Ok(());
            }
        };
        let allowed = if opening.replaces {
            journal.status == "submitted" && journal.submitted_by_user_id == scope.user()
        } else {
            journal.status == "rejected" || journal.status == "withdrawn"
        };
        if !allowed {
            self.flash.error(if opening.replaces {
                "Only the person who submitted a journal can correct it, and only while it waits for approval."
            } else {
                "Only a rejected or withdrawn journal can be started again."
            });
            return Ok(());
        }
        // An opening journal is corrected or started again on its own page,
        // which keeps the opening's source record.
        if journal.opening {
            self.destination = Some(if opening.replaces {
                format!("{}?correct={}", super::opening::PATH, journal.id)
            } else {
                super::opening::PATH.to_owned()
            });
            return Ok(());
        }
        if journal.lines.len() > MAX_LINES {
            self.flash.error(format!(
                "Journal {} has more than {MAX_LINES} lines, more than the dialog holds.",
                journal.journal_number
            ));
            return Ok(());
        }
        self.load_dialog_reference(db, scope).await?;
        let accounts = self.pages.chart(db, scope).await?.unwrap_or_default();
        let mut draft = Draft::from_journal(
            &journal,
            currency,
            units,
            &accounts,
            &self.currencies,
            opening.replaces,
        );
        draft.dimension_ids = self.dimension_offers.iter().map(|offer| offer.id).collect();
        self.draft = Some(draft);
        Ok(())
    }

    /// The book's currency and minor units, which decide the amounts the dialog
    /// can balance against; no book, no dialog.
    async fn book_info(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<std::result::Result<(String, crate::MinorUnits), String>> {
        Ok(match self.pages.book(db, scope).await? {
            Ok(state) => state
                .book
                .and_then(|book| {
                    crate::MinorUnits::new(i64::from(book.minor_units))
                        .map(|units| (book.currency_code, units))
                })
                .ok_or_else(|| BOOK_UNREADABLE.to_owned()),
            Err(Read::Denied) => Err(super::denied()),
            Err(Read::Refused(text)) => Err(text),
            Err(_) => Err(BOOK_UNREADABLE.to_owned()),
        })
    }
}

pub(super) fn status_badge(status: &str) -> Result<Html> {
    render(match status {
        "approved" | "posted" => Badge::status(BadgeKind::Success, "Posted"),
        "rejected" => Badge::status(BadgeKind::Danger, "Rejected"),
        "withdrawn" => Badge::status(BadgeKind::Neutral, "Withdrawn"),
        _ => Badge::status(BadgeKind::Warning, "Submitted"),
    })
}

#[derive(Deserialize)]
struct ListRow {
    #[serde(default)]
    recorded_days: Option<i32>,
    #[serde(default)]
    recording: String,
    #[serde(default)]
    review: String,
    id: i64,
    kind: String,
    stamp: String,
    number: Option<i64>,
    request: Option<i64>,
    date: String,
    description: String,
    source: String,
    status: String,
    amount: String,
}

#[derive(Template)]
#[template(
    source = r#"<div id="ledger-journals-period-region" data-hook="BrowserTimeZone" data-timezone-request="{{ timezone_request }}" class="flex flex-wrap items-start gap-x-3">{{ toolbar }}{{ account }}{{ period }}{{ clear }}</div>"#,
    ext = "html"
)]
struct FilterRegion<'a> {
    timezone_request: &'a str,
    toolbar: Html,
    account: Html,
    period: Html,
    clear: Html,
}
#[derive(Template)]
#[template(
    source = r#"<form id="{{ id }}" data-event="{{ event }}" data-change class="ui-compact-controls w-full sm:w-fit sm:min-w-36">{{ field }}</form>"#,
    ext = "html"
)]
struct AllDates {
    id: String,
    event: String,
    field: Html,
}

#[derive(Template)]
#[template(
    source = r#"<span class="ml-2 text-xs text-ink-muted">{{ text }}</span>"#,
    ext = "html"
)]
struct LateNote {
    text: String,
}

#[derive(Template)]
#[template(
    source = r#"<div class="p-3 text-sm"><a id="ledger-journals-later" href="{{ href }}" data-patch>Older journals</a></div>"#,
    ext = "html"
)]
struct LaterLink {
    href: String,
}

impl LiveState<Scope, Error> for Journals {
    fn update<'a>(&'a mut self, mut r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            if let Some(opening) = self.opening.take() {
                self.open_from(r.db, r.scope, opening).await?;
            }
            match r.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => {
                    self.list =
                        ListState::parse(values, SPEC.clone()).map_err(|_| Error::Internal)?;
                    self.window = Window::parse(values);
                }
                LiveInput::Event(value) => {
                    let kind = event_type(value)?;
                    let (clock, _) = self.clock(r.db, r.scope).await?;
                    if kind == clear_event() {
                        self.window.clear();
                        self.list.filters.insert("after".into(), String::new());
                    } else if let Some(outcome) = self
                        .period
                        .event_checked(kind, value, &clock)
                        .map_err(Error::refused)?
                    {
                        if let Outcome::Applied(period) = outcome {
                            self.window.apply(period);
                            self.period.set(period, &clock);
                            self.list.filters.insert("after".into(), String::new());
                        }
                    } else {
                        match kind {
                            "filters" => {
                                let mut posted = params::form_values_checked(
                                    value,
                                    FILTERS_FORM,
                                    params::FIELD_LIMIT,
                                )
                                .map_err(bilibi_database::Error::refused)?;
                                posted.insert("after".into(), String::new());
                                self.list.apply_filters(&posted);
                            }
                            "grid" => {
                                if let ColumnsOutcome::Sort(_) = self.columns.handle(
                                    &params::string_values_checked(value, params::FIELD_LIMIT)
                                        .map_err(bilibi_database::Error::refused)?,
                                ) {}
                            }
                            "new" => self.open_new(r.db, r.scope).await?,
                            "close_modal" => self.draft = None,
                            "validate" => {
                                if let Some(draft) = &mut self.draft {
                                    let before = draft.lines.clone();
                                    let date_changed = draft.read(value)?;
                                    draft
                                        .refresh_rates(
                                            &self.pages,
                                            r.db,
                                            r.scope,
                                            &self.rate_types,
                                            date_changed,
                                            &before,
                                        )
                                        .await?;
                                    draft.suggest(&before, &self.currencies);
                                }
                            }
                            "fill_difference" => {
                                if let Some(draft) = &mut self.draft {
                                    let index = value["index"]
                                        .as_str()
                                        .and_then(|i| i.parse::<usize>().ok());
                                    if let Some(index) = index {
                                        draft.fill_difference(index, &self.currencies);
                                    }
                                }
                            }
                            "add_line" => {
                                if let Some(draft) = &mut self.draft {
                                    draft.replacing = None;
                                    if draft.lines.len() < MAX_LINES {
                                        let currency = draft.book_currency.clone();
                                        draft.lines.push(LineDraft::for_book(&currency));
                                        draft.suggest(&[], &self.currencies);
                                    }
                                }
                            }
                            "remove_line" => {
                                if let Some(draft) = &mut self.draft {
                                    let index = value["index"]
                                        .as_str()
                                        .and_then(|i| i.parse::<usize>().ok());
                                    if let Some(index) = index
                                        .filter(|i| *i < draft.lines.len() && draft.lines.len() > 2)
                                    {
                                        draft.lines.remove(index);
                                        draft.replacing = None;
                                        draft.refusal = Refusal::default();
                                        draft.suggest(&[], &self.currencies);
                                    }
                                }
                            }
                            "submit_journal" | "replace_journal" => self.submit(&mut r).await?,
                            crate::OPEN_NEXT_YEAR_EVENT => {
                                self.pages
                                    .open_next_year(
                                        r.db,
                                        r.scope,
                                        r.credential,
                                        value,
                                        &mut self.flash,
                                    )
                                    .await?
                            }
                            "browser_timezone" => {
                                self.browser_zone = value["timezone"]
                                    .as_str()
                                    .filter(|zone| bilibi_datetime::valid_timezone(zone))
                                    .map(str::to_owned);
                                self.timezone_request.clear();
                            }
                            "clear-flash" => self.flash.dismiss(value),
                            _ => return Err(Error::Invalid),
                        }
                    }
                }
            }
            self.view(r.db, r.scope).await.map(|b| self.flash.finish(b))
        })
    }
}
