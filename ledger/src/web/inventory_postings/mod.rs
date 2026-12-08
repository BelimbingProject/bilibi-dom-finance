//! Inventory-to-ledger accounting UI (`/finance/ledger/inventory` and
//! `/finance/ledger/inventory/batches/{id}`): three tabs under one door —
//! **Events** (staged Factory events, filters, held exception reasons),
//! **Batches** (`?tab=batches`, summarised daily GL journal batches), and
//! **Account mappings** (`?tab=mappings`, per-company role-pair mapping table
//! with inline combobox account editors, create modal and change history).
//! Every read and write calls the `finance.ledger.inventory.*` contracts.
mod batches;
mod events;
mod mappings;

pub(super) use batches::BatchDetail;

use super::{
    event_type, no_company, render, shell, unavailable, view, Flash, Pages, Read, Refusal, Review,
};
use crate::{MANAGE_ACCOUNTS, POST_ENTRIES};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::FILTERS_FORM,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BuiltinColumn, Button, ButtonVariant, ColumnsOutcome, CommitStates, ConfirmDialog,
    CreateButton, Filter, Header, Html, ListColumns, ListSpec, ListState, PageVariant, Tab, Tabs,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

pub(super) const PATH: &str = "/finance/ledger/inventory";

static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        filters: BTreeMap::from([
            ("period".into(), Filter::string("")),
            (
                "status".into(),
                Filter::one_of(&["", "pending", "held", "posted"], ""),
            ),
            ("hold_code".into(), Filter::string("")),
        ]),
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("inventory list spec")
});

#[derive(Clone, Copy, PartialEq, Eq)]
enum Showing {
    Events,
    Batches,
    Mappings,
}

impl Showing {
    fn parse(query: &HashMap<String, String>) -> Self {
        match query.get("tab").map(String::as_str) {
            Some("batches") => Self::Batches,
            Some("mappings") => Self::Mappings,
            _ => Self::Events,
        }
    }

    fn key(self) -> Option<&'static str> {
        match self {
            Self::Events => None,
            Self::Batches => Some("batches"),
            Self::Mappings => Some("mappings"),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct UnmappedPairView {
    pub account_role: String,
    pub counterpart_role: String,
    pub count: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct HeldBreakdownView {
    pub hold_code: String,
    pub count: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct PeriodSummaryView {
    pub period: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct SummaryView {
    pub pending_count: i64,
    pub held_count: i64,
    pub unmapped_pairs: Vec<UnmappedPairView>,
    pub held_by_code: Vec<HeldBreakdownView>,
    pub periods: Vec<PeriodSummaryView>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct EventRow {
    pub id: i64,
    pub event_key: String,
    pub movement_kind: String,
    pub cost_source: String,
    pub sku: String,
    pub lot_code: Option<String>,
    pub quantity: String,
    pub native_unit_code: String,
    pub amount: String,
    pub currency_code: String,
    pub effective_date: String,
    pub account_role: String,
    pub counterpart_role: String,
    pub cost_center: Option<String>,
    pub status: String,
    pub hold_message: Option<String>,
    pub batch_id: Option<i64>,
    pub reversal_reason: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct BatchRow {
    pub id: i64,
    pub period: String,
    pub entry_date: String,
    pub entry_id: Option<i64>,
    pub entry_number: Option<i64>,
    pub event_count: i32,
    pub total_debit: String,
    pub total_credit: String,
    pub posted_at: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct MappingRow {
    pub id: i64,
    pub account_role: String,
    pub counterpart_role: String,
    pub inventory_account_id: i64,
    pub inventory_account_code: String,
    pub inventory_account_name: String,
    pub counterpart_account_id: i64,
    pub counterpart_account_code: String,
    pub counterpart_account_name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct MappingChangeRow {
    pub id: i64,
    pub action: String,
    pub account_role: String,
    pub counterpart_role: String,
    pub old_inventory_account_id: Option<i64>,
    pub new_inventory_account_id: Option<i64>,
    pub old_counterpart_account_id: Option<i64>,
    pub new_counterpart_account_id: Option<i64>,
    pub reason: Option<String>,
    pub changed_by_user_id: i64,
    pub changed_by_impersonator_id: Option<i64>,
    pub changed_at: String,
}

#[derive(Default)]
pub(super) struct MappingDraft {
    pub account_role: String,
    pub counterpart_role: String,
    pub inventory_account_id: String,
    pub counterpart_account_id: String,
    pub reason: String,
    pub refusal: Refusal,
    pub notice: String,
}

pub(super) struct PostReview {
    pub period: Option<String>,
    pub review: Review,
}

pub(super) struct RemoveConfirm {
    pub account_role: String,
    pub counterpart_role: String,
    pub label: String,
    pub review: Review,
}

pub(super) struct InventoryPage {
    pub pages: Pages,
    showing: Showing,
    pub list: ListState,
    pub event_columns: ListColumns,
    pub batch_columns: ListColumns,
    pub mapping_columns: ListColumns,
    pub history_columns: ListColumns,
    pub summary: SummaryView,
    pub events: Vec<EventRow>,
    pub events_pages: usize,
    pub events_next: Option<i64>,
    pub batches: Vec<BatchRow>,
    pub batches_pages: usize,
    pub batches_next: Option<i64>,
    pub mappings: Vec<MappingRow>,
    pub mapping_changes: Vec<MappingChangeRow>,
    pub history_pages: usize,
    pub history_next: Option<i64>,
    pub history_open: bool,
    pub accounts: Vec<view::Account>,
    pub periods: Vec<(String, String)>,
    pub minor_units: u8,
    pub company_name: String,
    pub statuses: CommitStates,
    pub mapping_draft: Option<MappingDraft>,
    pub remove_confirm: Option<RemoveConfirm>,
    pub post_review: Option<PostReview>,
    pub flash: Flash,
}

impl InventoryPage {
    pub(crate) fn new(pages: Pages, query: &HashMap<String, String>) -> Result<Self> {
        let list = ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?;
        let showing = Showing::parse(query);
        let event_columns = ListColumns::mount(
            "ledger-inventory-events",
            vec![
                BuiltinColumn::new("date", "Date"),
                BuiltinColumn::new("item", "Item & movement"),
                BuiltinColumn::new("roles", "Roles"),
                BuiltinColumn::new("cost_center", "Cost center"),
                BuiltinColumn::new("amount", "Amount").right(),
                BuiltinColumn::new("status", "Status"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let batch_columns = ListColumns::mount(
            "ledger-inventory-batches",
            vec![
                BuiltinColumn::new("date", "Entry date"),
                BuiltinColumn::new("period", "Period"),
                BuiltinColumn::new("journal", "Journal"),
                BuiltinColumn::new("events", "Events").right(),
                BuiltinColumn::new("debit", "Debit").right(),
                BuiltinColumn::new("credit", "Credit").right(),
                BuiltinColumn::new("posted_at", "Posted"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let mapping_columns = ListColumns::mount(
            "ledger-inventory-mappings",
            vec![
                BuiltinColumn::new("account_role", "Inventory role"),
                BuiltinColumn::new("counterpart_role", "Counterpart role"),
                BuiltinColumn::new("inventory_account", "Inventory account"),
                BuiltinColumn::new("counterpart_account", "Counterpart account"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let history_columns = ListColumns::mount(
            "ledger-inventory-mapping-history",
            vec![
                BuiltinColumn::new("action", "Change"),
                BuiltinColumn::new("roles", "Role pair"),
                BuiltinColumn::new("accounts", "Accounts"),
                BuiltinColumn::new("reason", "Reason"),
                BuiltinColumn::new("who", "Changed by"),
                BuiltinColumn::new("when", "Changed at"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        Ok(Self {
            pages,
            showing,
            list,
            event_columns,
            batch_columns,
            mapping_columns,
            history_columns,
            summary: SummaryView::default(),
            events: Vec::new(),
            events_pages: 1,
            events_next: None,
            batches: Vec::new(),
            batches_pages: 1,
            batches_next: None,
            mappings: Vec::new(),
            mapping_changes: Vec::new(),
            history_pages: 1,
            history_next: None,
            history_open: false,
            accounts: Vec::new(),
            periods: Vec::new(),
            minor_units: 2,
            company_name: String::new(),
            statuses: CommitStates::default(),
            mapping_draft: None,
            remove_confirm: None,
            post_review: None,
            flash: Flash::default(),
        })
    }

    pub(super) fn filter(&self, key: &str) -> &str {
        self.list.filters.get(key).map_or("", String::as_str)
    }

    pub(super) fn has_filters(&self) -> bool {
        !self.list.search.trim().is_empty()
            || !self.filter("period").is_empty()
            || !self.filter("status").is_empty()
            || !self.filter("hold_code").is_empty()
    }

    fn reset_pages(&mut self) {
        self.events_pages = 1;
        self.batches_pages = 1;
        self.history_pages = 1;
    }

    fn query(&self) -> HashMap<String, String> {
        let mut q = self.list.to_params();
        if let Some(tab) = self.showing.key() {
            q.insert("tab".into(), tab.into());
        }
        q
    }

    fn tab_href(&self, showing: Showing) -> String {
        let mut q = HashMap::new();
        if let Some(tab) = showing.key() {
            q.insert("tab".into(), tab.into());
        }
        let period = self.filter("period");
        if !period.is_empty() && showing != Showing::Mappings {
            q.insert("period".into(), period.to_owned());
        }
        params::address(PATH, &q)
    }

    async fn load_data(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
    ) -> Result<Option<Read>> {
        self.company_name = self.pages.company_name(db, scope).await?;
        if let Ok(book) = self.pages.book(db, scope).await? {
            if let Some(b) = book.book {
                self.minor_units = b.minor_units;
            }
        }
        let period = self.filter("period").to_owned();
        let status = self.filter("status").to_owned();
        let hold_code = self.filter("hold_code").to_owned();
        let summary_in = if period.is_empty() {
            json!({})
        } else {
            json!({"period": period})
        };
        match self
            .pages
            .read(
                db,
                scope,
                "finance.ledger.inventory.summary.get",
                summary_in,
            )
            .await?
        {
            Read::Found(v) => self.summary = view::parse(v).unwrap_or_default(),
            other => return Ok(Some(other)),
        }
        self.load_periods(db, scope, company).await?;
        match self.showing {
            Showing::Events => {
                let mut input = json!({});
                if !period.is_empty() {
                    input["period"] = json!(period);
                }
                if !status.is_empty() {
                    input["status"] = json!(status);
                }
                if !hold_code.is_empty() {
                    input["hold_code"] = json!(hold_code);
                }
                if !self.list.search.trim().is_empty() {
                    input["search"] = json!(self.list.search.trim());
                }
                match load_cursor_pages(
                    &self.pages,
                    db,
                    scope,
                    "finance.ledger.inventory.event.list",
                    input,
                    "after_id",
                    "next_after_id",
                    self.events_pages,
                )
                .await?
                {
                    Ok((rows, next)) => {
                        self.events = rows;
                        self.events_next = next;
                    }
                    Err(other) => return Ok(Some(other)),
                }
            }
            Showing::Batches => {
                let mut input = json!({});
                if !period.is_empty() {
                    input["period"] = json!(period);
                }
                match load_cursor_pages(
                    &self.pages,
                    db,
                    scope,
                    "finance.ledger.inventory.batch.list",
                    input,
                    "after_id",
                    "next_after_id",
                    self.batches_pages,
                )
                .await?
                {
                    Ok((rows, next)) => {
                        self.batches = rows;
                        self.batches_next = next;
                    }
                    Err(other) => return Ok(Some(other)),
                }
            }
            Showing::Mappings => {
                match self
                    .pages
                    .read(
                        db,
                        scope,
                        "finance.ledger.inventory.mapping.list",
                        json!({}),
                    )
                    .await?
                {
                    Read::Found(v) => {
                        self.mappings = view::parse(v["records"].clone()).unwrap_or_default();
                    }
                    other => return Ok(Some(other)),
                }
                if let Ok((rows, next)) = load_cursor_pages(
                    &self.pages,
                    db,
                    scope,
                    "finance.ledger.inventory.mapping_changes.list",
                    json!({}),
                    "after",
                    "next_after",
                    self.history_pages,
                )
                .await?
                {
                    self.mapping_changes = rows;
                    self.history_next = next;
                }
                if let Ok(chart) = self.pages.chart(db, scope).await? {
                    self.accounts = chart;
                }
            }
        }
        Ok(None)
    }

    async fn load_periods(&mut self, db: &mut Db, scope: &Scope, company: i64) -> Result<()> {
        let mut seen: BTreeMap<String, String> = BTreeMap::new();
        if let Ok(years) = self.pages.years_in(db, scope, company).await? {
            for y in years {
                for p in y.periods {
                    if p.start_date.len() >= 7 {
                        let ym = p.start_date[..7].to_owned();
                        seen.entry(ym.clone())
                            .or_insert_with(|| month_label_from_ym(&ym));
                    }
                }
            }
        }
        for ps in &self.summary.periods {
            seen.entry(ps.period.clone())
                .or_insert_with(|| month_label_from_ym(&ps.period));
        }
        self.periods = seen.into_iter().rev().collect();
        Ok(())
    }

    async fn view(&mut self, db: &mut Db, scope: &Scope) -> Result<LiveBody> {
        let Some(company) = Pages::company(scope) else {
            let mut page = render(Header {
                title: Html::text("Inventory postings"),
                ..Header::default()
            })?;
            page.push(&no_company("ledger-inventory-no-company")?);
            return Ok(LiveBody {
                html: shell("ledger-inventory", PageVariant::List, &self.flash, page)?,
                ..LiveBody::default()
            });
        };
        if let Some(refused) = self.load_data(db, scope, company).await? {
            let mut page = render(Header {
                title: Html::text("Inventory postings"),
                subtitle: &self.company_name,
                ..Header::default()
            })?;
            page.push(&unavailable(
                "ledger-inventory-refused",
                "inventory postings",
                &refused,
            )?);
            return Ok(LiveBody {
                html: shell("ledger-inventory", PageVariant::List, &self.flash, page)?,
                ..LiveBody::default()
            });
        }
        let can_manage = self.pages.allowed(db, scope, MANAGE_ACCOUNTS).await?;
        let can_post = self.pages.allowed(db, scope, POST_ENTRIES).await?;

        let mut header_actions = Html::EMPTY;
        if can_manage && self.showing == Showing::Mappings {
            header_actions.push(&render(CreateButton {
                id: "inventory-add-mapping",
                noun: "Mapping",
                event: "open_mapping",
                ..CreateButton::default()
            })?);
        }
        if can_post {
            header_actions.push(&render(Button {
                id: "inventory-post-now",
                button_type: "button",
                event: "open_post",
                variant: if self.summary.pending_count > 0 {
                    ButtonVariant::Primary
                } else {
                    Button::default().variant
                },
                body: Html::text("Post inventory journals"),
                ..Button::default()
            })?);
        }

        let mut page = render(Header {
            title: Html::text("Inventory postings"),
            subtitle: &self.company_name,
            actions: header_actions,
            ..Header::default()
        })?;

        page.push(&render(Tabs {
            id: "ledger-inventory-tabs",
            label: "Inventory posting views",
            class: "mb-3",
            tabs: vec![
                Tab {
                    id: "ledger-inventory-tab-events",
                    ..Tab::patch(
                        &self.tab_href(Showing::Events),
                        "Events",
                        self.showing == Showing::Events,
                    )
                },
                Tab {
                    id: "ledger-inventory-tab-batches",
                    ..Tab::patch(
                        &self.tab_href(Showing::Batches),
                        "Batches",
                        self.showing == Showing::Batches,
                    )
                },
                Tab {
                    id: "ledger-inventory-tab-mappings",
                    ..Tab::patch(
                        &self.tab_href(Showing::Mappings),
                        "Account mappings",
                        self.showing == Showing::Mappings,
                    )
                },
            ],
        })?);

        page.push(&events::held_banner(
            &self.summary,
            self.showing == Showing::Mappings,
            &self.tab_href(Showing::Mappings),
        )?);

        let (body, rows) = match self.showing {
            Showing::Events => self.render_events_tab()?,
            Showing::Batches => self.render_batches_tab(db, scope).await?,
            Showing::Mappings => self.render_mappings_tab(db, scope, can_manage).await?,
        };
        page.push(&body);

        if let Some(draft) = &self.mapping_draft {
            page.push(&mappings::mapping_modal(
                &self.company_name,
                &self.accounts,
                draft,
            )?);
        }
        if let Some(confirm) = &self.remove_confirm {
            page.push(&render(ConfirmDialog {
                id: "inventory-remove-mapping-confirm",
                consequence: &format!("Remove the mapping for {}?", confirm.label),
                detail: "Unposted and future inventory events using this role pair will be held until another mapping is saved.",
                confirm: "Remove mapping",
                working: "Removing…",
                confirm_event: "confirm_remove",
                cancel_event: "cancel_remove",
                destructive: true,
            })?);
        }
        if let Some(post) = &self.post_review {
            let (consequence, detail) = events::post_confirm_text(post);
            page.push(&render(ConfirmDialog {
                id: "inventory-post-confirm",
                consequence: &consequence,
                detail: &detail,
                confirm: "Post journals",
                working: "Posting…",
                confirm_event: "confirm_post",
                cancel_event: "close_post",
                destructive: false,
            })?);
        }

        Ok(LiveBody {
            html: shell("ledger-inventory", PageVariant::List, &self.flash, page)?,
            query: self.query(),
            rows,
            ..LiveBody::default()
        })
    }
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="{% if padded %}p-3{% else %}mt-3{% endif %}">{{ button|safe }}</div>"#,
    ext = "html"
)]
struct LoadMoreBar {
    padded: bool,
    button: Html,
}

pub(super) fn load_more_bar(id: &str, target: Option<&str>, padded: bool) -> Result<Html> {
    let mut button = Button {
        id,
        button_type: "button",
        event: "load_more",
        working: "Loading…",
        body: Html::text("Load more"),
        ..Button::default()
    };
    if let Some(target) = target {
        button.name = "target";
        button.value = target;
    }
    render(LoadMoreBar {
        padded,
        button: render(button)?,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn load_cursor_pages<T: serde::de::DeserializeOwned>(
    pages: &Pages,
    db: &mut Db,
    scope: &Scope,
    contract: &'static str,
    base_input: serde_json::Value,
    cursor_in: &str,
    cursor_out: &str,
    max_pages: usize,
) -> Result<std::result::Result<(Vec<T>, Option<i64>), Read>> {
    let mut all = Vec::new();
    let mut after: Option<i64> = None;
    for _ in 0..max_pages.max(1) {
        let mut input = base_input.clone();
        input["page_size"] = json!(100);
        if let Some(id) = after {
            input[cursor_in] = json!(id);
        }
        match pages.read(db, scope, contract, input).await? {
            Read::Found(v) => {
                let batch: Vec<T> = view::parse(v["records"].clone()).unwrap_or_default();
                all.extend(batch);
                after = v[cursor_out].as_i64();
                if after.is_none() {
                    break;
                }
            }
            other => return Ok(Err(other)),
        }
    }
    Ok(Ok((all, after)))
}

pub(super) fn role_pair_label(account_role: &str, counterpart_role: &str) -> String {
    let a = crate::inventory_accounting::InventoryAccountRole::parse(account_role)
        .map_or(account_role, |r| r.label());
    let b = crate::inventory_accounting::InventoryCounterpartRole::parse(counterpart_role)
        .map_or(counterpart_role, |r| r.label());
    format!("{a} → {b}")
}

pub(super) fn month_label_from_ym(ym: &str) -> String {
    format!("{ym}-01")
        .parse::<jiff::civil::Date>()
        .map_or_else(|_| ym.to_owned(), crate::dates::month)
}

pub(super) fn format_signed_decimal(raw: &str) -> String {
    match raw.parse::<rust_decimal::Decimal>() {
        Ok(d) => crate::Money::display_decimal(d, None),
        Err(_) => raw.to_owned(),
    }
}

impl LiveState<Scope, Error> for InventoryPage {
    fn update<'a>(&'a mut self, mut r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            if let LiveInput::Params(query) = r.input {
                self.showing = Showing::parse(query);
                self.list = ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?;
                self.reset_pages();
            }
            if let LiveInput::Event(value) = r.input {
                let event = event_type(value)?;
                match event {
                    "tab" => {
                        self.showing = match value["value"].as_str() {
                            Some("batches") => Showing::Batches,
                            Some("mappings") => Showing::Mappings,
                            _ => Showing::Events,
                        };
                        self.reset_pages();
                    }
                    "filters" => {
                        let fields =
                            params::form_values_checked(value, FILTERS_FORM, params::FIELD_LIMIT)
                                .map_err(Error::refused)?;
                        self.list.apply_filters(&fields);
                        self.reset_pages();
                    }
                    "clear_filters" => {
                        for v in self.list.filters.values_mut() {
                            v.clear();
                        }
                        self.list.search.clear();
                        self.reset_pages();
                    }
                    "load_more" => match value["target"].as_str() {
                        Some("events") if self.events_next.is_some() => self.events_pages += 1,
                        Some("batches") if self.batches_next.is_some() => self.batches_pages += 1,
                        Some("history") => {
                            self.history_open = true;
                            if self.history_next.is_some() {
                                self.history_pages += 1;
                            }
                        }
                        Some("events") | Some("batches") => {}
                        _ => return Err(Error::Invalid),
                    },
                    "grid" => {
                        let values = params::string_values_checked(value, params::FIELD_LIMIT)
                            .map_err(Error::refused)?;
                        let outcome = match self.showing {
                            Showing::Events => self.event_columns.handle(&values),
                            Showing::Batches => self.batch_columns.handle(&values),
                            Showing::Mappings => self.mapping_columns.handle(&values),
                        };
                        if let ColumnsOutcome::Sort(_) = outcome {}
                    }
                    "history_grid" => {
                        let values = params::string_values_checked(value, params::FIELD_LIMIT)
                            .map_err(Error::refused)?;
                        if let ColumnsOutcome::Sort(_) = self.history_columns.handle(&values) {}
                    }
                    "open_post" => self.open_post(r.db, r.scope, r.credential).await?,
                    "close_post" => self.post_review = None,
                    "confirm_post" => self.confirm_post(r.db, r.scope, r.credential).await?,
                    "open_mapping" => {
                        let pair = value["pair"].as_str().and_then(|s| s.split_once(':'));
                        self.open_mapping_dialog(
                            r.db,
                            r.scope,
                            pair.map(|(a, _)| a),
                            pair.map(|(_, c)| c),
                        )
                        .await?
                    }
                    "close_mapping" => self.mapping_draft = None,
                    "validate_mapping" => self.validate_mapping(value)?,
                    "save_mapping" => self.save_mapping(&mut r).await?,
                    "inline_mapping" => self.save_inline_mapping(&mut r, value).await?,
                    "ask_remove" => self.ask_remove(r.db, r.scope, r.credential, value).await?,
                    "cancel_remove" => self.remove_confirm = None,
                    "confirm_remove" => self.confirm_remove(r.db, r.scope, r.credential).await?,
                    "clear-flash" => self.flash.dismiss(value),
                    _ => return Err(Error::Invalid),
                }
            }
            self.view(r.db, r.scope).await
        })
    }
}
