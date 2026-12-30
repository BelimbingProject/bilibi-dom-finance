//! Company exchange rates page (`/finance/ledger/exchange-rates`): one door
//! with two tabs kept in the address — **Rates** (dated rates, filters, live
//! effective-rate check, immutable supersede history) and **Rate types**
//! (`?tab=types`, configurable company rate types edited in place).
//!
//! Every read and write calls the `finance.ledger.exchange_rate.*` contracts
//! agents call, and currency choices come from Core Currency through
//! `finance.ledger.book.currencies`.
mod actions;
mod dialogs;
mod tabs;

use self::dialogs::{
    rate_history_modal, rate_type_modal, record_rate_modal, supersede_rate_modal, CurrencyOptions,
    HistoryDialog, RateDraft, RateRow, RateTypeRow, SupersedeDraft, TypeDraft,
};
use super::{denied, event_type, no_company, render, shell, unavailable, view, Flash, Pages, Read};
use crate::MANAGE_EXCHANGE_RATES;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::FILTERS_FORM,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BuiltinColumn, Button, ColumnsOutcome, CommitStates, CreateButton, Filter, Header,
    Html, ListColumns, ListSpec, ListState, PageVariant, StatusKind, Tab, Tabs,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

pub(super) const PATH: &str = "/finance/ledger/exchange-rates";

static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        filters: BTreeMap::from([
            ("rate_type".into(), Filter::string("")),
            ("from_currency".into(), Filter::string("")),
            ("to_currency".into(), Filter::string("")),
            (
                "history".into(),
                Filter::one_of(&["current", "all"], "current"),
            ),
            ("after_date".into(), Filter::string("")),
            ("after_id".into(), Filter::string("")),
        ]),
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("exchange rates list spec")
});

#[derive(Clone, Copy, PartialEq, Eq)]
enum Showing {
    Rates,
    Types,
}
impl Showing {
    fn parse(query: &HashMap<String, String>) -> Self {
        match query.get("tab").map(String::as_str) {
            Some("types") => Self::Types,
            _ => Self::Rates,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct FeedStatusView {
    pub provider_label: Option<String>,
    pub rate_type_active: bool,
    pub schedule_active: bool,
    #[serde(default)]
    pub switched_off: bool,
}

#[derive(Default)]
pub(super) struct LookupDraft {
    pub from_currency: String,
    pub to_currency: String,
    pub rate_type: String,
    pub as_of_date: String,
    pub seeded: bool,
}

pub(super) struct ExchangeRates {
    pages: Pages,
    showing: Showing,
    list: ListState,
    rate_columns: ListColumns,
    type_columns: ListColumns,
    types: Vec<RateTypeRow>,
    rates: Vec<RateRow>,
    /// The next page of rates, when the list has more than this page.
    rates_more: Option<(String, i64)>,
    currencies: CurrencyOptions,
    book_currency: Option<String>,
    feed_status: FeedStatusView,
    rate_draft: Option<RateDraft>,
    supersede_draft: Option<SupersedeDraft>,
    type_draft: Option<TypeDraft>,
    history_dialog: Option<HistoryDialog>,
    lookup: LookupDraft,
    statuses: CommitStates,
    flash: Flash,
    notice: Option<(StatusKind, String)>,
}

impl ExchangeRates {
    pub(super) fn new(pages: Pages, query: &HashMap<String, String>) -> Result<Self> {
        Ok(Self {
            pages,
            showing: Showing::parse(query),
            list: ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?,
            rate_columns: ListColumns::mount(
                "ledger-exchange-rates",
                vec![
                    BuiltinColumn::new("pair", "Pair"),
                    BuiltinColumn::new("rate_type", "Rate type"),
                    BuiltinColumn::new("effective_date", "Effective date"),
                    BuiltinColumn::new("rate", "Rate"),
                    BuiltinColumn::new("source", "Source"),
                    BuiltinColumn::new("recorded", "Recorded"),
                ],
            )
            .map_err(|_| Error::Internal)?,
            type_columns: ListColumns::mount(
                "ledger-exchange-rate-types",
                vec![
                    BuiltinColumn::new("code", "Code"),
                    BuiltinColumn::new("name", "Label"),
                    BuiltinColumn::new("description", "Description"),
                    BuiltinColumn::new("active", "Active"),
                    BuiltinColumn::new("created", "Created"),
                ],
            )
            .map_err(|_| Error::Internal)?,
            types: Vec::new(),
            rates: Vec::new(),
            rates_more: None,
            currencies: CurrencyOptions::default(),
            book_currency: None,
            feed_status: FeedStatusView::default(),
            rate_draft: None,
            supersede_draft: None,
            type_draft: None,
            history_dialog: None,
            lookup: LookupDraft::default(),
            statuses: CommitStates::default(),
            flash: Flash::default(),
            notice: None,
        })
    }

    pub(super) fn filter(&self, key: &str) -> &str {
        self.list.filters.get(key).map_or("", String::as_str)
    }

    fn query(&self) -> HashMap<String, String> {
        match self.showing {
            Showing::Rates => {
                let mut q = self.list.to_params();
                q.remove("search");
                q
            }
            Showing::Types => HashMap::from([("tab".into(), "types".into())]),
        }
    }

    async fn load_reference(&mut self, db: &mut Db, scope: &Scope) -> Result<Option<Read>> {
        match self
            .pages
            .read(
                db,
                scope,
                "finance.ledger.exchange_rate.type.list",
                json!({}),
            )
            .await?
        {
            Read::Found(v) => {
                self.types = view::parse(v["records"].clone()).unwrap_or_default();
            }
            other => return Ok(Some(other)),
        }
        if let Read::Found(v) = self
            .pages
            .read(db, scope, "finance.ledger.book.currencies", json!({}))
            .await?
        {
            self.currencies = view::parse(v).unwrap_or_default();
        }
        if let Ok(state) = self.pages.book(db, scope).await? {
            self.book_currency = state.book.map(|b| b.currency_code);
        }
        if let Read::Found(v) = self
            .pages
            .read(
                db,
                scope,
                "finance.ledger.exchange_rate.feed.status",
                json!({}),
            )
            .await?
        {
            self.feed_status = view::parse(v).unwrap_or_default();
        }
        let mut input = json!({"page_size": 100});
        if !self.filter("rate_type").is_empty() {
            input["rate_type"] = json!(self.filter("rate_type"));
        }
        if !self.filter("from_currency").is_empty() {
            input["from_currency"] = json!(self.filter("from_currency"));
        }
        if !self.filter("to_currency").is_empty() {
            input["to_currency"] = json!(self.filter("to_currency"));
        }
        if self.filter("history") == "all" {
            input["include_superseded"] = json!(true);
        }
        if let Ok(id) = self.filter("after_id").parse::<i64>() {
            if id > 0 && !self.filter("after_date").is_empty() {
                input["after_date"] = json!(self.filter("after_date"));
                input["after_id"] = json!(id);
            }
        }
        self.rates_more = None;
        match self
            .pages
            .read(db, scope, "finance.ledger.exchange_rate.list", input)
            .await?
        {
            Read::Found(v) => {
                self.rates = view::parse(v["records"].clone()).unwrap_or_default();
                self.rates_more = v["next_after"].as_object().and_then(|next| {
                    let date = next.get("after_date")?.as_str()?.to_owned();
                    let id = next.get("after_id")?.as_i64()?;
                    (id > 0 && !date.is_empty()).then_some((date, id))
                });
            }
            other => return Ok(Some(other)),
        }
        if !self.lookup.seeded {
            self.lookup.seeded = true;
            let today = self.pages.today(db, scope).await?;
            self.lookup.as_of_date = today.to_string();
            if let Some(first) = self.rates.first() {
                self.lookup.from_currency = first.from_currency.clone();
                self.lookup.to_currency = first.to_currency.clone();
                self.lookup.rate_type = first.rate_type_code.clone();
            } else {
                if let Some(book) = &self.book_currency {
                    self.lookup.to_currency = book.clone();
                }
                if let Some(rt) = self.types.iter().find(|t| t.active) {
                    self.lookup.rate_type = rt.code.clone();
                }
            }
        }
        Ok(None)
    }

    async fn view(&mut self, db: &mut Db, scope: &Scope) -> Result<LiveBody> {
        let Some(_) = Pages::company(scope) else {
            let mut page = render(Header {
                title: Html::text("Exchange rates"),
                ..Header::default()
            })?;
            page.push(&no_company("ledger-exchange-rates-no-company")?);
            return Ok(LiveBody {
                html: shell(
                    "ledger-exchange-rates",
                    PageVariant::List,
                    &self.flash,
                    page,
                )?,
                ..LiveBody::default()
            });
        };

        let company_name = self.pages.company_name(db, scope).await?;
        let can_manage = self.pages.allowed(db, scope, MANAGE_EXCHANGE_RATES).await?;
        if let Some(refused) = self.load_reference(db, scope).await? {
            let mut page = render(Header {
                title: Html::text("Exchange rates"),
                subtitle: &company_name,
                ..Header::default()
            })?;
            page.push(&unavailable(
                "ledger-exchange-rates-refused",
                "exchange rates",
                &refused,
            )?);
            return Ok(LiveBody {
                html: shell(
                    "ledger-exchange-rates",
                    PageVariant::List,
                    &self.flash,
                    page,
                )?,
                ..LiveBody::default()
            });
        }

        let header_actions = if !can_manage {
            Html::EMPTY
        } else {
            match self.showing {
                Showing::Rates if self.types.iter().any(|t| t.active) => {
                    let mut actions = Html::EMPTY;
                    if self.feed_status.provider_label.is_some()
                        && self.feed_status.rate_type_active
                    {
                        actions.push(&render(Button {
                            id: "exchange-rates-sync-now",
                            button_type: "button",
                            event: "sync_rates",
                            working: "Queueing…",
                            body: Html::text("Sync rates now"),
                            ..Button::default()
                        })?);
                    }
                    actions.push(&render(CreateButton {
                        id: "exchange-rates-add-rate",
                        noun: "Rate",
                        event: "open_new_rate",
                        ..CreateButton::default()
                    })?);
                    actions
                }
                Showing::Types => render(CreateButton {
                    id: "exchange-rates-add-type",
                    noun: "Rate type",
                    event: "open_new_type",
                    ..CreateButton::default()
                })?,
                _ => Html::EMPTY,
            }
        };
        let subtitle = match (&self.book_currency, &self.feed_status.provider_label) {
            (Some(code), Some(label)) => {
                let state = if self.feed_status.schedule_active {
                    "on"
                } else {
                    "off"
                };
                format!("{company_name} · Book currency {code} · Daily {label} feed {state}")
            }
            (Some(code), None) if self.feed_status.switched_off => {
                format!("{company_name} · Book currency {code} · Rate feed off")
            }
            (Some(code), None) => format!("{company_name} · Book currency {code}"),
            (None, _) => company_name.clone(),
        };
        let mut page = render(Header {
            title: Html::text("Exchange rates"),
            subtitle: &subtitle,
            actions: header_actions,
            ..Header::default()
        })?;
        let types_href = params::address(PATH, &HashMap::from([("tab".into(), "types".into())]));
        page.push(&render(Tabs {
            id: "ledger-exchange-rates-tabs",
            label: "Exchange rate views",
            class: "mb-3",
            tabs: vec![
                Tab {
                    id: "ledger-exchange-rates-tab-rates",
                    ..Tab::patch(PATH, "Rates", self.showing == Showing::Rates)
                },
                Tab {
                    id: "ledger-exchange-rates-tab-types",
                    ..Tab::patch(&types_href, "Rate types", self.showing == Showing::Types)
                },
            ],
        })?);

        let (tab_body, rows) = match self.showing {
            Showing::Rates => self.render_rates_tab(db, scope, can_manage).await?,
            Showing::Types => self.render_types_tab(db, scope, can_manage).await?,
        };
        page.push(&tab_body);

        if let Some(draft) = &self.rate_draft {
            page.push(&record_rate_modal(
                &company_name,
                &self.types,
                &self.currencies,
                draft,
            )?);
        }
        if let Some(draft) = &self.supersede_draft {
            page.push(&supersede_rate_modal(draft)?);
        }
        if let Some(draft) = &self.type_draft {
            page.push(&rate_type_modal(&company_name, draft)?);
        }
        if let Some(dialog) = &self.history_dialog {
            let display = self.pages.display(db, scope).await?;
            let people =
                self.pages
                    .people(
                        db,
                        scope,
                        dialog.revisions.iter().flat_map(|r| {
                            [Some(r.recorded_by_user_id), r.recorded_by_impersonator_id]
                        }),
                    )
                    .await?;
            page.push(&rate_history_modal(dialog, &people, &display)?);
        }

        Ok(LiveBody {
            html: shell(
                "ledger-exchange-rates",
                PageVariant::List,
                &self.flash,
                page,
            )?,
            query: self.query(),
            rows,
            notice: self.notice.take(),
            ..LiveBody::default()
        })
    }

    async fn open_new_rate_draft(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        from_lookup: bool,
    ) -> Result<()> {
        let today = self.pages.today(db, scope).await?;
        let mut draft = RateDraft {
            effective_date: today.to_string(),
            ..RateDraft::default()
        };
        if from_lookup {
            draft.from_currency = self.lookup.from_currency.trim().to_uppercase();
            draft.to_currency = self.lookup.to_currency.trim().to_uppercase();
            draft.rate_type = self.lookup.rate_type.trim().to_ascii_lowercase();
            if !self.lookup.as_of_date.trim().is_empty() {
                draft.effective_date = self.lookup.as_of_date.trim().to_owned();
            }
        } else {
            if let Some(rt) = self
                .types
                .iter()
                .find(|t| t.active && t.code == "spot")
                .or_else(|| self.types.iter().find(|t| t.active))
            {
                draft.rate_type = rt.code.clone();
            }
            if let Some(book) = &self.book_currency {
                draft.to_currency = book.clone();
            }
        }
        self.rate_draft = Some(draft);
        self.supersede_draft = None;
        self.type_draft = None;
        self.history_dialog = None;
        Ok(())
    }

    async fn handle_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        self.notice = None;
        let get = |k: &str| value.get(k).and_then(Value::as_str);
        match event_type(value)? {
            "clear-flash" => self.flash.dismiss(value),
            "filters" => {
                let posted = params::form_values_checked(value, FILTERS_FORM, params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                let mut merged: HashMap<String, String> = self
                    .list
                    .filters
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                for (k, v) in posted {
                    merged.insert(k, v);
                }
                merged.insert("after_date".into(), String::new());
                merged.insert("after_id".into(), String::new());
                self.list.apply_filters(&merged);
            }
            "clear_filters" => self.list.apply_filters(&HashMap::new()),
            "grid" => {
                let payload = params::string_values_checked(value, params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                let columns = match self.showing {
                    Showing::Rates => &mut self.rate_columns,
                    Showing::Types => &mut self.type_columns,
                };
                if matches!(columns.handle(&payload), ColumnsOutcome::Sort(_)) {
                    return Err(Error::Invalid);
                }
            }
            "lookup_change" => {
                let posted = params::form_values_checked(value, "lookup", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                if let Some(v) = posted.get("from_currency") {
                    self.lookup.from_currency = v.trim().to_uppercase();
                }
                if let Some(v) = posted.get("to_currency") {
                    self.lookup.to_currency = v.trim().to_uppercase();
                }
                if let Some(v) = posted.get("rate_type") {
                    self.lookup.rate_type = v.trim().to_ascii_lowercase();
                }
                if let Some(v) = posted.get("as_of_date") {
                    self.lookup.as_of_date = v.trim().to_owned();
                }
            }
            "open_new_rate" => self.open_new_rate_draft(db, scope, false).await?,
            "open_new_rate_from_lookup" => self.open_new_rate_draft(db, scope, true).await?,
            "open_new_type" => {
                self.type_draft = Some(TypeDraft::default());
                self.rate_draft = None;
                self.supersede_draft = None;
                self.history_dialog = None;
            }
            "open_supersede" => {
                let id: i64 = get("id")
                    .and_then(|s| s.parse().ok())
                    .ok_or(Error::Invalid)?;
                if let Some(rate) = self.rates.iter().find(|r| r.id == id).cloned() {
                    self.supersede_draft = Some(SupersedeDraft {
                        rate: rate.rate.clone(),
                        source: rate.source.clone().unwrap_or_default(),
                        note: rate.note.clone().unwrap_or_default(),
                        reason: String::new(),
                        current: rate,
                        refusal: Default::default(),
                        notice: String::new(),
                    });
                    self.rate_draft = None;
                    self.type_draft = None;
                    self.history_dialog = None;
                } else {
                    self.flash
                        .error("That exchange rate could not be found. Reload the page.");
                }
            }
            "open_history" => {
                let id: i64 = get("id")
                    .and_then(|s| s.parse().ok())
                    .ok_or(Error::Invalid)?;
                match self
                    .pages
                    .read(
                        db,
                        scope,
                        "finance.ledger.exchange_rate.get",
                        json!({"rate_id": id}),
                    )
                    .await?
                {
                    Read::Found(v) => {
                        if let (Some(subject), Some(revisions)) = (
                            view::parse::<RateRow>(v["rate"].clone()),
                            view::parse::<Vec<RateRow>>(v["history"].clone()),
                        ) {
                            self.history_dialog = Some(HistoryDialog { subject, revisions });
                            self.rate_draft = None;
                            self.supersede_draft = None;
                            self.type_draft = None;
                        }
                    }
                    Read::Denied => self.flash.error(denied()),
                    Read::Refused(msg) => self.flash.error(msg),
                    _ => self.flash.error("Could not load rate history. Try again."),
                }
            }
            "close_modal" => {
                self.rate_draft = None;
                self.supersede_draft = None;
                self.type_draft = None;
                self.history_dialog = None;
            }
            "rate_draft_change" => {
                let posted = params::form_values_checked(value, "rate", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                let draft = self.rate_draft.get_or_insert_with(RateDraft::default);
                if let Some(v) = posted.get("rate_type") {
                    draft.rate_type = v.clone();
                }
                if let Some(v) = posted.get("from_currency") {
                    draft.from_currency = v.trim().to_uppercase();
                }
                if let Some(v) = posted.get("to_currency") {
                    draft.to_currency = v.trim().to_uppercase();
                }
                if let Some(v) = posted.get("effective_date") {
                    draft.effective_date = v.clone();
                }
                if let Some(v) = posted.get("rate") {
                    draft.rate = v.clone();
                }
                if let Some(v) = posted.get("source") {
                    draft.source = v.clone();
                }
                if let Some(v) = posted.get("note") {
                    draft.note = v.clone();
                }
                draft.refusal = Default::default();
                draft.notice.clear();
            }
            "record_rate" => {
                self.submit_record_rate(db, scope, credential, value)
                    .await?
            }
            "supersede_rate" => {
                self.submit_supersede_rate(db, scope, credential, value)
                    .await?
            }
            "sync_rates" => self.submit_sync_rates(db, scope, credential).await?,
            "create_rate_type" => self.submit_rate_type(db, scope, credential, value).await?,
            "save_type_field" => self.submit_type_field(db, scope, credential, value).await?,
            "toggle_type" => {
                self.submit_toggle_type(db, scope, credential, value)
                    .await?
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }
}

impl LiveState<Scope, Error> for ExchangeRates {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match r.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => {
                    self.showing = Showing::parse(values);
                    self.list =
                        ListState::parse(values, SPEC.clone()).map_err(|_| Error::Internal)?;
                }
                LiveInput::Event(value) => {
                    self.handle_event(r.db, r.scope, r.credential, value)
                        .await?;
                }
            }
            self.view(r.db, r.scope).await.map(|b| self.flash.finish(b))
        })
    }
}
