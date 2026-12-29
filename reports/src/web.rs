//! Bilimbi Reports.Web.{ReportsLive,AccountActivityLive}, Finance 4abfaf82.
//! Page state owns navigation and posting invalidation; figures remain in Reports.
mod actions;
mod activity;
mod budgets;
mod classifications;
mod comparatives;
mod consolidated;
mod figures;
mod header;
mod ratios;
mod sections;
mod statements;

pub(crate) use self::activity::clear_flash;
pub(super) use self::activity::{company, render};
use self::activity::{period, period_event, PageView};
pub(crate) use self::figures::{narrowing_text, AccountName};
use crate::{ActivityQuery, Reports, ReportsError};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{
    filter::Outcome, Clock, DisplayContext, DisplayPolicy, FinancialYears, PeriodFilter,
};
use bilibi_finance_ledger::{DimensionChoice, DimensionControls, DimensionSlice};
use bilibi_locale::Locales;
use bilibi_party_ids::OrganisationId;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{
        self, LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, MountFuture, Page, PageBody,
        PageFuture, PageRequest, Subscription,
    },
    params, Html, ListColumns, ListSpec, ListState, StatusKind, Tab, Tabs, NO_FLASH,
};
use jiff::Timestamp;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::{sync::broadcast, task::JoinHandle};

const VIEWS: [(&str, &str); 8] = [
    ("overview", "Overview"),
    ("profit-and-loss", "Profit and loss"),
    ("balance-sheet", "Balance sheet"),
    ("cash-position", "Cash position"),
    ("cash-flow", "Cash flow"),
    ("changes-in-equity", "Changes in equity"),
    ("comparatives", "Comparatives"),
    ("consolidated", "Consolidated"),
];
const PATH: &str = "/finance/reports";

#[derive(Clone)]
pub(crate) struct Pages {
    pub reports: Arc<Reports>,
    pub contracts: Arc<bilibi_agent_api::page::PageContracts>,
    pub display: Arc<DisplayPolicy>,
    pub locales: Arc<Locales>,
    pub directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
    pub parties: Arc<bilibi_tenancy::PartyProofs>,
}

struct State {
    pages: Pages,
    tenant: i64,
    activity: bool,
    account_id: Option<i64>,
    query: HashMap<String, String>,
    list: ListState,
    filter: PeriodFilter,
    clock: Clock,
    years: Option<FinancialYears>,
    display: DisplayContext,
    browser_zone: Option<String>,
    timezone_request: String,
    loaded: Option<crate::Result<figures::Report>>,
    /// Who posted each entry of the account entries page.
    names: bilibi_finance_ledger::People,
    columns: HashMap<String, ListColumns>,
    posting: Option<crate::PostingSubscription>,
    bridge: Option<JoinHandle<()>>,
    dirty: Arc<AtomicBool>,
    notices_unavailable: bool,
    framed: bool,
    auditor_pack: Option<String>,
    can_issue: bool,
    /// Whether the person may keep comparative column layouts.
    can_save: bool,
    /// The dimension filter and breakdown of the profit and loss.
    dims: DimensionControls,
    dimensions: Vec<DimensionChoice>,
    dim_values: Vec<DimensionChoice>,
    /// What an account's entries page counts: the figure's narrowing and the
    /// clicked column.
    drill: Vec<DimensionSlice>,
    displayed_fingerprint: Option<String>,
    issue_confirm: Option<(i64, String)>,
    /// The Comparatives view's column layout, when it is shown.
    comparatives: Option<comparatives::View>,
    /// The Consolidated view's group and column controls, when it is shown.
    consolidated: Option<consolidated::View>,
    /// The company an account-entries drill shows when it is not the session's
    /// current company: named, and its entries do not open.
    cross_company: Option<String>,
    /// The company whose book this page reads, for the open-book link.
    book_company: Option<i64>,
    flash: Option<(StatusKind, String)>,
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(task) = self.bridge.take() {
            task.abort();
        }
    }
}

impl State {
    async fn new(pages: Pages, request: &mut PageRequest<'_, Scope>) -> Result<Self> {
        let scope = request.scope.ok_or(Error::Unauthorized)?;
        let activity = match request.operation {
            "reports" => false,
            "activity" => true,
            _ => return Err(Error::NotFound),
        };
        let target = if activity {
            drill_company(request.query)
        } else {
            None
        };
        let company = match target {
            Some(target) => target,
            None => company(scope)?,
        };
        let display = pages.display(request.db, scope, company).await?;
        let today = pages.today(request.db, scope, company).await?;
        let clock = Clock {
            today,
            ..display.clock(None, Timestamp::now())
        };
        let years = pages
            .financial_years(request.db, scope, today, company)
            .await?;
        let spec = ListSpec {
            omit_defaults: true,
            ..ListSpec::default()
        }
        .shared()
        .map_err(|_| Error::Internal)?;
        let mut query = request.query.clone();
        if !activity {
            activity::default_custom_period(&pages, request.db, scope, &mut query).await?;
        }
        let mut state = Self {
            pages,
            tenant: scope.tenant(),
            activity,
            account_id: params::positive_id(request.path.get("account_id").map(String::as_str)),
            query: query.clone(),
            list: ListState::parse(request.query, spec).map_err(|_| Error::Internal)?,
            filter: PeriodFilter::new("report-period", period(&query, &clock, years), &clock)
                .financial_years(years),
            clock,
            years,
            display,
            browser_zone: None,
            timezone_request: Timestamp::now().to_string(),
            loaded: None,
            names: Default::default(),
            columns: HashMap::new(),
            posting: None,
            bridge: None,
            dirty: Arc::new(AtomicBool::new(false)),
            notices_unavailable: false,
            framed: request.framed,
            auditor_pack: None,
            can_issue: false,
            can_save: false,
            dims: DimensionControls::from_query(&query),
            dimensions: Vec::new(),
            dim_values: Vec::new(),
            drill: DimensionControls::drill_slices(&query),
            displayed_fingerprint: None,
            issue_confirm: None,
            comparatives: None,
            consolidated: None,
            cross_company: None,
            book_company: Some(company),
            flash: None,
        };
        state.canonicalize();
        Ok(state)
    }

    fn view(&self) -> &'static str {
        VIEWS
            .iter()
            .find(|(id, _)| Some(*id) == self.query.get("view").map(String::as_str))
            .map_or("overview", |(id, _)| *id)
    }
    fn pinned(&self) -> Option<i64> {
        if self.view() == "consolidated" {
            return None;
        }
        params::positive_id(self.query.get("through").map(String::as_str))
    }

    fn loaded_through(&self) -> Option<i64> {
        self.loaded
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .and_then(figures::Report::header)
            .map(|h| h.through_entry_number)
    }

    fn canonicalize(&mut self) {
        let mut query = HashMap::new();
        if self.activity {
            for key in ["from", "to", "after_date"] {
                if let Some(date) = self
                    .query
                    .get(key)
                    .and_then(|v| v.parse::<jiff::civil::Date>().ok())
                {
                    query.insert(key.into(), date.to_string());
                }
            }
            if let Some(id) = params::positive_id(self.query.get("after_id").map(String::as_str)) {
                query.insert("after_id".into(), id.to_string());
            }
            if self.query.get("closing").is_some_and(|v| v == "excluded") {
                query.insert("closing".into(), "excluded".into());
            }
            if let Some(company) = drill_company(&self.query) {
                query.insert("company".into(), company.to_string());
            }
            DimensionControls::keep_drill_keys(&self.query, &mut query);
            self.drill = DimensionControls::drill_slices(&query);
        } else {
            query.extend(self.filter.period.params().map(|(k, v)| (k.into(), v)));
            query.insert("view".into(), self.view().into());
            if self.view() == "comparatives" {
                for key in ["report", "columns"] {
                    if let Some(value) = self.query.get(key) {
                        query.insert(key.into(), value.clone());
                    }
                }
            } else if self.view() == "consolidated" {
                for key in ["report", "group", "columns", "members", "focus"] {
                    if let Some(value) = self.query.get(key) {
                        query.insert(key.into(), value.clone());
                    }
                }
            } else if let Some(value) = self.query.get("compare").filter(|v| {
                v.as_str() == "previous" || (v.as_str() == "none" && self.view() != "overview")
            }) {
                query.insert("compare".into(), value.clone());
            }
            // Only the profit and loss reads by dimension.
            if self.view() == "profit-and-loss" {
                self.dims = DimensionControls::from_query(&self.query);
                self.dims.write_query(&mut query);
            }
        }
        if let Some(pin) = self.pinned() {
            query.insert("through".into(), pin.to_string());
        }
        self.query = query;
    }

    async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        // Clear before reading: a commit during the read schedules another pass.
        self.dirty.store(false, Ordering::SeqCst);
        self.can_issue = self.may(db, scope, crate::ISSUE).await?;
        self.can_save = !self.activity
            && self.view() == "comparatives"
            && self
                .may(db, scope, bilibi_finance_ledger::MANAGE_ACCOUNTS)
                .await?;
        self.displayed_fingerprint = None;
        let mut loaded_fingerprint = None;
        let company = company(scope)?;
        self.book_company = Some(company);
        let through = self.pinned();
        let reports = self.pages.reports.clone();
        if !self.activity && self.view() == "comparatives" {
            let result = self.load_comparative(db, scope, company, through).await;
            self.loaded = Some(result);
            self.displayed_fingerprint = loaded_fingerprint;
            return Ok(());
        }
        if !self.activity && self.view() == "consolidated" {
            let result = self.load_consolidated(db, scope, company, through).await;
            self.loaded = Some(result);
            self.displayed_fingerprint = loaded_fingerprint;
            return Ok(());
        }
        let activity_company = if self.activity {
            Some(drill_company(&self.query).unwrap_or(company))
        } else {
            None
        };
        if let Some(target) = activity_company {
            self.book_company = Some(target);
        }
        self.cross_company = match activity_company {
            Some(target) if Some(target) != scope.current_company().map(|c| c.get()) => Some(
                self.pages
                    .company_name(db, scope, target)
                    .await
                    .unwrap_or_else(|_| format!("Company {target}")),
            ),
            _ => None,
        };
        self.loaded = Some(if self.activity {
            let date = |k: &str| self.query.get(k).and_then(|v| v.parse().ok());
            let query = ActivityQuery {
                from: date("from"),
                to: date("to"),
                through_entry_number: through,
                exclude_closing: self.query.get("closing").is_some_and(|s| s == "excluded"),
                dimensions: self.drill.clone(),
                limit: Some(100),
                after: date("after_date").zip(params::positive_id(
                    self.query.get("after_id").map(String::as_str),
                )),
            };
            match self.account_id {
                Some(id) => match reports
                    .account_activity(db, scope, activity_company.unwrap_or(company), id, &query)
                    .await
                {
                    Ok(activity) => {
                        let client = db.get().await?;
                        self.names = bilibi_finance_ledger::People::read(
                            &self.pages.directory,
                            &**client,
                            scope,
                            activity.entries.iter().flat_map(|own| {
                                [
                                    Some(own.entry.posted_by_user_id),
                                    own.entry.posted_by_impersonator_id,
                                ]
                            }),
                        )
                        .await;
                        Ok(figures::Report::Activity(activity))
                    }
                    Err(error) => Err(error),
                },
                None => Err(ReportsError::AccountNotFound),
            }
        } else {
            let current = crate::Period {
                from: self.filter.period.from,
                to: self.filter.period.to,
            };
            if self.view() == "overview" {
                let previous = if self.query.get("compare").is_some_and(|v| v == "previous") {
                    crate::previous_period(current)
                } else {
                    crate::previous_year(current)
                };
                match previous {
                    Ok(previous) => reports
                        .overview_compared(db, scope, company, current, previous, through)
                        .await
                        .map(figures::Report::Overview),
                    Err(error) => Err(error),
                }
            } else if self.view() == "profit-and-loss" && self.dims.is_active() {
                self.load_dimension_choices(db, scope).await?;
                let view = self.dims.view();
                // A breakdown shows one period; its columns are the values.
                let periods = if view.breakdown.is_some() {
                    Some(vec![current])
                } else {
                    statements::periods_for(&self.query, current)
                };
                match periods {
                    Some(periods) => reports
                        .profit_and_loss_by_dimension(db, scope, company, &periods, through, &view)
                        .await
                        .map(figures::Report::Profit),
                    None => Err(ReportsError::InvalidOption),
                }
            } else {
                if self.view() == "profit-and-loss" {
                    self.load_dimension_choices(db, scope).await?;
                }
                match statements::issue_target(self.view(), &self.query, current) {
                    Some(issue) => match reports
                        .load_live_statement(db, scope, company, &issue, through, self.can_issue)
                        .await
                    {
                        Ok((stmt, fp)) => {
                            loaded_fingerprint = fp;
                            Ok(figures::Report::from(stmt))
                        }
                        Err(error) => Err(error),
                    },
                    None => Err(ReportsError::InvalidOption),
                }
            }
        });
        self.displayed_fingerprint = loaded_fingerprint;
        Ok(())
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let kind = value["type"].as_str().unwrap_or_default();
        if kind == "clear-flash" {
            clear_flash(&mut self.flash, value);
            return Ok(());
        }
        if let Some(id) = kind.strip_prefix("grid:") {
            if let Some(columns) = self.columns.get_mut(id) {
                columns.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            return Ok(());
        }
        if self.activity {
            return Ok(());
        }
        if self.view() == "comparatives"
            && self
                .handle_comparative_event(db, scope, credential, kind, value)
                .await?
        {
            return Ok(());
        }
        if self.view() == "consolidated"
            && self
                .handle_consolidated_event(db, scope, kind, value)
                .await?
        {
            return Ok(());
        }
        if kind == "dimensions" {
            return self.handle_dimensions_event(db, scope, value).await;
        }
        if kind == "open_issue_snapshot" {
            if self.view() == "overview" || !self.may(db, scope, crate::ISSUE).await? {
                self.flash = Some((StatusKind::Error, bilibi_ui::forbidden("do that")));
                return Ok(());
            }
            if let (Some(through), Some(fp)) = (
                self.pinned().or_else(|| self.loaded_through()),
                self.displayed_fingerprint.clone(),
            ) {
                self.issue_confirm = Some((through, fp));
            }
            return Ok(());
        }
        if kind == "cancel_issue_snapshot" {
            self.issue_confirm = None;
            return Ok(());
        }
        if kind == "confirm_issue_snapshot" {
            return self
                .handle_confirm_issue_snapshot(db, scope, credential)
                .await;
        }
        if kind == "export_auditor_pack" {
            return self.handle_export_auditor_pack(db, scope).await;
        }
        if kind == "browser_timezone" {
            self.browser_zone = value["timezone"].as_str().map(str::to_owned);
            self.timezone_request.clear();
        }
        // The control's events are `period_select:<id>` and the same for apply
        // and cancel. Refresh the clock before the filter reads "today".
        if period_event(kind) || matches!(kind, "compare" | "pin" | "unpin" | "browser_timezone") {
            self.reclock(db, scope).await?;
        }
        match self
            .filter
            .event_checked(kind, value, &self.clock)
            .map_err(Error::refused)?
        {
            Some(Outcome::Applied(period)) => {
                self.auditor_pack = None;
                self.filter.set(period, &self.clock);
                if self.view() == "consolidated" {
                    self.query.remove("focus");
                }
                self.canonicalize();
                return self.load(db, scope).await;
            }
            Some(Outcome::Update) => return Ok(()),
            None => {}
        }
        if matches!(kind, "compare" | "pin" | "unpin") {
            self.auditor_pack = None;
        }
        match kind {
            "compare" => {
                let values = params::string_values_checked(value, params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?;
                match values.get("filters[compare]").map(String::as_str) {
                    Some("previous") => {
                        self.query.insert("compare".into(), "previous".into());
                    }
                    Some("none") if self.view() != "overview" => {
                        self.query.insert("compare".into(), "none".into());
                    }
                    _ => {
                        self.query.remove("compare");
                    }
                }
            }
            "pin" => {
                // Freeze what the clicked control displayed, even if a posting
                // refresh advanced server state while the click was in flight.
                if let Some(through) = params::positive_id(value["through"].as_str()) {
                    self.query.insert("through".into(), through.to_string());
                }
            }
            "unpin" => {
                self.query.remove("through");
            }
            "browser_timezone" => {}
            _ => return Ok(()),
        }
        self.filter
            .set(period(&self.query, &self.clock, self.years), &self.clock);
        self.canonicalize();
        self.load(db, scope).await
    }

    async fn reclock(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        let company = drill_company(&self.query).unwrap_or(company(scope)?);
        self.display = self.pages.display(db, scope, company).await?;
        let today = self.pages.today(db, scope, company).await?;
        self.clock = Clock {
            today,
            ..self
                .display
                .clock(self.browser_zone.as_deref(), Timestamp::now())
        };
        self.years = self
            .pages
            .financial_years(db, scope, today, company)
            .await?;
        self.filter = self.filter.clone().financial_years(self.years);
        Ok(())
    }

    fn title(&self) -> Option<String> {
        match &self.loaded {
            Some(Ok(figures::Report::Activity(a))) => {
                Some(format!("{} · {}", a.account.name, a.account.code))
            }
            _ => None,
        }
    }

    fn render(&mut self) -> Result<String> {
        let mut before = Vec::new();
        let mut after = Vec::new();
        let report = self.loaded.as_ref().and_then(|v| v.as_ref().ok());
        let mut export_query = self.query.clone();
        export_query.insert("from".into(), self.filter.period.from.to_string());
        export_query.insert("to".into(), self.filter.period.to.to_string());
        if self.view() == "consolidated" {
            if let Some(group) = self.consolidated.as_ref().and_then(|view| view.group) {
                export_query.insert("group".into(), group.to_string());
            }
        }
        if let Some(header) = report.and_then(figures::Report::header) {
            export_query.insert("through".into(), header.through_entry_number.to_string());
        }
        before.push(header::header(
            report,
            self.activity,
            self.pinned().is_some(),
            &export_query,
            self.auditor_pack.as_deref(),
            self.can_issue
                && !matches!(self.view(), "comparatives" | "consolidated")
                && !(self.view() == "profit-and-loss" && self.dims.is_active()),
        )?);
        if !self.activity {
            let addresses = VIEWS.map(|(view, _)| self.address(view));
            before.push(render(Tabs {
                id: "report-views",
                label: "Reports",
                class: "",
                tabs: VIEWS
                    .iter()
                    .zip(addresses.iter())
                    .map(|((view, label), url)| Tab::patch(url, label, self.view() == *view))
                    .collect(),
            })?);
            if self.notices_unavailable {
                after.push(header::live_warning()?);
            }
            if let Some(toolbar) = self.render_dimension_toolbar()? {
                after.push(toolbar);
            }
            if self.view() == "comparatives" {
                if let Some(view) = &self.comparatives {
                    after.push(view.tabs(&self.query)?);
                    after.push(view.toolbar()?);
                    if self.can_save {
                        after.push(view.actions()?);
                    }
                }
            }
            if self.view() == "consolidated" {
                if let Some(view) = &self.consolidated {
                    after.push(view.tabs(&self.query)?);
                    after.push(view.toolbar()?);
                    if let Some(focus) = view.focus()? {
                        after.push(focus);
                    }
                    after.push(consolidated::View::live_note()?);
                    if let Some(empty) = view.empty()? {
                        after.push(empty);
                        after.push(consolidated::go_to_groups()?);
                    }
                }
            }
        }
        if let Some(Err(error)) = &self.loaded {
            // Without a group the empty state below already says what to do.
            let explained = self.view() == "consolidated"
                && self
                    .consolidated
                    .as_ref()
                    .is_some_and(|view| view.groups.is_empty());
            if !explained {
                let comparative =
                    !self.activity && matches!(self.view(), "comparatives" | "consolidated");
                let next = if self.activity {
                    match self.account_id {
                        Some(id) => format!("/finance/reports/accounts/{id}"),
                        None => "/finance/reports".to_owned(),
                    }
                } else {
                    "/finance/reports".to_owned()
                };
                let open_book = self
                    .book_company
                    .map(|id| format!("/finance/ledger/books/{id}?next={next}"));
                after.push(header::refusal(
                    error,
                    self.activity,
                    comparative,
                    open_book.as_deref(),
                )?);
            }
        }
        if let Some(Ok(report)) = &self.loaded {
            if let Some(note) =
                consolidated::header_of(report).and_then(|h| h.consolidation.as_ref())
            {
                after.push(consolidated::note(note)?);
            }
            after.extend(report.render(
                &mut self.columns,
                &self.list,
                &self.query,
                &self.display,
                &self.names,
                self.framed,
                self.cross_company.as_deref(),
            )?);
        }
        if let Some(dialog) = self.issue_confirm_dialog()? {
            after.push(dialog);
        }
        if let (Some(view), Some(report)) = (&self.comparatives, &self.loaded) {
            let name = match report {
                Ok(figures::Report::Profit(_)) => "profit and loss",
                Ok(figures::Report::Balance(_)) => "balance sheet",
                _ => "report",
            };
            if let Some(dialog) = view.dialog(name)? {
                after.push(dialog);
            }
        }
        let mut flash = NO_FLASH;
        if let Some((kind, text)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = text,
                StatusKind::Error => flash.error = text,
                StatusKind::Warning => flash.warning = text,
                StatusKind::Info => flash.info = text,
            }
        }
        PageView {
            flash,
            id: if self.activity {
                "account-activity"
            } else {
                "management-reports"
            },
            before,
            after,
            filter: if self.activity {
                None
            } else {
                Some(Html::render(&self.filter).map_err(|_| Error::Internal)?)
            },
            compare: if self.activity || matches!(self.view(), "comparatives" | "consolidated") {
                None
            } else {
                let selected = self
                    .query
                    .get("compare")
                    .map(String::as_str)
                    .unwrap_or("year");
                Some(activity::compare_toolbar(self.view(), selected)?)
            },
            timezone_request: &self.timezone_request,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    fn address(&self, view: &str) -> String {
        let mut query = self.query.clone();
        query.insert("view".into(), view.into());
        if view != "profit-and-loss" {
            for key in ["dimension", "values", "untagged", "breakdown"] {
                query.remove(key);
            }
        }
        if !matches!(view, "comparatives" | "consolidated") {
            for key in ["report", "columns", "group", "members", "focus"] {
                query.remove(key);
            }
        }
        params::address(PATH, &query)
    }
}

impl Pages {
    async fn financial_years(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        today: jiff::civil::Date,
        company: i64,
    ) -> Result<Option<FinancialYears>> {
        activity::financial_years(self, db, scope, today, company).await
    }

    /// Today where `company` is, the day its periods and years are read on.
    async fn today(&self, db: &Db, scope: &Scope, company: i64) -> Result<jiff::civil::Date> {
        let company = OrganisationId::new(company).map_err(|_| Error::Invalid)?;
        let client = db.get().await?;
        bilibi_datetime::company_today(&**client, scope, Some(company)).await
    }

    async fn display(&self, db: &Db, scope: &Scope, company: i64) -> Result<DisplayContext> {
        activity::display(self, db, scope, company).await
    }

    /// One company's name, for a drill that leaves the session's company.
    async fn company_name(&self, db: &Db, scope: &Scope, company: i64) -> Result<String> {
        let client = db.get().await?;
        Ok(self
            .parties
            .reachable_organisations(&**client, scope)
            .await?
            .into_iter()
            .find(|organisation| organisation.id.get() == company)
            .map_or_else(
                || format!("Company {company}"),
                |organisation| organisation.name,
            ))
    }
}

impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        Some(match operation {
            "activity" => "Account entries",
            "budgets" => "Budgets",
            _ => "Reports",
        })
    }
    fn render<'a>(&'a self, mut request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            if request.operation == "budgets" {
                let mut screen = budgets::state(self.clone()).with_query(request.query.clone());
                let html = screen
                    .update(LiveRequest {
                        db: request.db,
                        scope: request.scope.ok_or(Error::Unauthorized)?,
                        credential: "",
                        input: LiveInput::Refresh,
                    })
                    .await?
                    .html;
                return Ok(PageBody {
                    html,
                    live: true,
                    title: Some("Budgets".into()),
                });
            }
            if request.operation == "sections" {
                let state = sections::State::new(
                    request.db,
                    self.clone(),
                    request.scope.ok_or(Error::Unauthorized)?,
                    request.query,
                )
                .await?;
                return Ok(PageBody {
                    html: state.body()?,
                    live: true,
                    title: Some("Report sections".into()),
                });
            }
            let mut state = State::new(self.clone(), &mut request).await?;
            state
                .load(request.db, request.scope.ok_or(Error::Unauthorized)?)
                .await?;
            Ok(PageBody {
                title: state.title(),
                html: state.render()?,
                live: true,
            })
        })
    }
    fn mount<'a>(&'a self, mut request: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            if request.operation == "budgets" {
                let screen = budgets::state(self.clone()).with_query(request.query.clone());
                return Ok(Some(Box::new(screen) as Box<dyn LiveState<Scope, Error>>));
            }
            if request.operation == "sections" {
                return Ok(Some(Box::new(
                    sections::State::new(
                        request.db,
                        self.clone(),
                        request.scope.ok_or(Error::Unauthorized)?,
                        request.query,
                    )
                    .await?,
                ) as Box<dyn LiveState<Scope, Error>>));
            }
            let mut state = State::new(self.clone(), &mut request).await?;
            if !state.activity {
                match self
                    .reports
                    .subscribe(
                        request.db,
                        request.scope.ok_or(Error::Unauthorized)?,
                        company(request.scope.ok_or(Error::Unauthorized)?)?,
                    )
                    .await
                {
                    Ok(posting) => state.posting = Some(posting),
                    Err(_) => state.notices_unavailable = true,
                }
            }
            Ok(Some(Box::new(state) as Box<dyn LiveState<Scope, Error>>))
        })
    }
}

impl LiveState<Scope, Error> for State {
    fn subscriptions(&mut self) -> Vec<Subscription> {
        let Some(mut posting) = self.posting.take() else {
            return vec![];
        };
        // Receiver exists before forwarding begins; mount's first Refresh then
        // reads after LISTEN. No committed posting falls between read and listen.
        let (sender, receiver) = broadcast::channel(1);
        let dirty = self.dirty.clone();
        let tenant = self.tenant;
        self.bridge = Some(tokio::spawn(async move {
            while posting.next().await.is_some() {
                if !dirty.swap(true, Ordering::SeqCst) {
                    let _ = sender.send(page::Change { tenant, user: None });
                }
            }
        }));
        vec![Subscription { receiver }]
    }
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut notice = None;
            match request.input {
                LiveInput::Params(query) => {
                    // A patch keeps the flash, as Bilimbi's handle_params does.
                    self.auditor_pack = None;
                    self.issue_confirm = None;
                    self.query = query.clone();
                    self.list = ListState::parse(query, self.list.spec().clone().into())
                        .map_err(|_| Error::Internal)?;
                    self.reclock(request.db, request.scope).await?;
                    self.filter
                        .set(period(query, &self.clock, self.years), &self.clock);
                    self.canonicalize();
                    self.load(request.db, request.scope).await?;
                }
                LiveInput::Event(value) => {
                    if value["type"] == "clear-flash" {
                        self.event(request.db, request.scope, request.credential, value)
                            .await?;
                    } else {
                        let shown = self.flash.take();
                        let done = self
                            .event(request.db, request.scope, request.credential, value)
                            .await;
                        notice = self.flash.clone();
                        self.flash = notice.clone().or(shown);
                        done?;
                    }
                }
                LiveInput::Refresh => {
                    let dirty = self.dirty.swap(false, Ordering::SeqCst);
                    if self.loaded.is_none()
                        || (!self.activity
                            && self.pinned().is_none()
                            && (dirty || self.notices_unavailable))
                    {
                        self.load(request.db, request.scope).await?;
                    }
                }
            }
            Ok(LiveBody {
                html: self.render()?,
                query: self.query.clone(),
                notice,
                ..LiveBody::default()
            })
        })
    }
}

impl State {
    async fn may(&self, db: &Db, scope: &Scope, capability: &str) -> Result<bool> {
        let Ok(company) = company(scope) else {
            return Ok(false);
        };
        let client = db.get().await?;
        match bilibi_company::authorize_work_target(&**client, scope, company, capability).await {
            Ok(_) => Ok(true),
            Err(Error::Forbidden | Error::Unauthorized | Error::NotFound) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

/// The company an account-entries drill names, when it is not the session's
/// current company (the consolidated report's member column).
fn drill_company(query: &HashMap<String, String>) -> Option<i64> {
    query
        .get("company")
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|id| *id > 0)
}
