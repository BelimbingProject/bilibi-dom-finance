//! Bilimbi Reports.Web.{ReportsLive,AccountActivityLive}, Finance 4abfaf82.
//! Page state owns navigation and posting invalidation; figures remain in Reports.
mod activity;
mod classifications;
mod figures;
mod sections;
mod statements;

pub(crate) use self::activity::clear_flash;
pub(super) use self::activity::{company, render};
use self::activity::{period, period_event, PageView};
pub(crate) use self::figures::narrowing_text;
use crate::{ActivityQuery, Reports, ReportsError};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{
    filter::Outcome, Clock, DisplayContext, DisplayPolicy, FinancialYears, PeriodFilter,
};
use bilibi_finance_ledger::{DimensionChoice, DimensionControls, DimensionSlice};
use bilibi_locale::Locales;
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

const VIEWS: [(&str, &str); 6] = [
    ("overview", "Overview"),
    ("profit-and-loss", "Profit and loss"),
    ("balance-sheet", "Balance sheet"),
    ("cash-position", "Cash position"),
    ("cash-flow", "Cash flow"),
    ("changes-in-equity", "Changes in equity"),
];
const PATH: &str = "/finance/reports";

#[derive(Clone)]
pub(crate) struct Pages {
    pub reports: Arc<Reports>,
    pub contracts: Arc<bilibi_agent_api::page::PageContracts>,
    pub display: Arc<DisplayPolicy>,
    pub locales: Arc<Locales>,
    pub directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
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
    columns: HashMap<&'static str, ListColumns>,
    posting: Option<crate::PostingSubscription>,
    bridge: Option<JoinHandle<()>>,
    dirty: Arc<AtomicBool>,
    notices_unavailable: bool,
    framed: bool,
    auditor_pack: Option<String>,
    can_issue: bool,
    /// The dimension filter and breakdown of the profit and loss.
    dims: DimensionControls,
    dimensions: Vec<DimensionChoice>,
    dim_values: Vec<DimensionChoice>,
    /// What an account's entries page counts: the figure's narrowing and the
    /// clicked column.
    drill: Vec<DimensionSlice>,
    displayed_fingerprint: Option<String>,
    issue_confirm: Option<(i64, String)>,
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
        let display = pages.display(request.db, scope).await?;
        let clock = display.clock(None, Timestamp::now());
        let years = pages
            .financial_years(request.db, scope, clock.today)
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
            dims: DimensionControls::from_query(&query),
            dimensions: Vec::new(),
            dim_values: Vec::new(),
            drill: DimensionControls::drill_slices(&query),
            displayed_fingerprint: None,
            issue_confirm: None,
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
            DimensionControls::keep_drill_keys(&self.query, &mut query);
            self.drill = DimensionControls::drill_slices(&query);
        } else {
            query.extend(self.filter.period.params().map(|(k, v)| (k.into(), v)));
            query.insert("view".into(), self.view().into());
            if let Some(value) = self.query.get("compare").filter(|v| {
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
        self.displayed_fingerprint = None;
        let mut loaded_fingerprint = None;
        let company = company(scope)?;
        let through = self.pinned();
        let reports = self.pages.reports.clone();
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
                    .account_activity(db, scope, company, id, &query)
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

    /// The company's dimensions, and the values of the one narrowed to, for
    /// the profit and loss toolbar.
    async fn load_dimension_choices(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        let company = company(scope)?;
        self.dimensions.clear();
        self.dim_values.clear();
        let contracts = self.pages.contracts.clone();
        if let Ok(value) = contracts
            .read(
                db,
                scope,
                "finance.ledger.dimension.list",
                &serde_json::json!({"company_id": company}),
            )
            .await
        {
            self.dimensions = DimensionChoice::parse(&value["result"]["records"]);
        }
        if let Some(id) = self.dims.filter_dimension(&self.dimensions).map(|d| d.id) {
            if let Ok(value) = contracts
                .read(
                    db,
                    scope,
                    "finance.ledger.dimension.value.list",
                    &serde_json::json!({"company_id": company, "dimension_id": id}),
                )
                .await
            {
                self.dim_values = DimensionChoice::parse(&value["result"]["records"]);
            }
        }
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
        if kind == "dimensions" {
            let mut dims = DimensionControls::from_event(value);
            if self.dims.dimension.is_some() && dims.dimension != self.dims.dimension {
                // The old values belong to another dimension.
                dims.values.clear();
                dims.include_untagged = false;
            }
            self.dims = dims;
            self.auditor_pack = None;
            let mut query = self.query.clone();
            self.dims.write_query(&mut query);
            self.query = query;
            self.canonicalize();
            return self.load(db, scope).await;
        }
        if kind == "open_issue_snapshot" {
            if self.view() == "overview" || !self.may(db, scope, crate::ISSUE).await? {
                self.flash = Some((
                    StatusKind::Error,
                    "You do not have permission to do that.".into(),
                ));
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
            let confirm = self.issue_confirm.take();
            if !self.may(db, scope, crate::ISSUE).await? {
                self.flash = Some((
                    StatusKind::Error,
                    "You do not have permission to do that.".into(),
                ));
                return Ok(());
            }
            let current = crate::Period {
                from: self.filter.period.from,
                to: self.filter.period.to,
            };
            let through = confirm
                .as_ref()
                .map(|(pin, _)| *pin)
                .or_else(|| self.pinned())
                .or_else(|| self.loaded_through());
            let Some(fp) = confirm
                .map(|(_, fp)| fp)
                .or_else(|| self.displayed_fingerprint.clone())
            else {
                self.flash = Some((
                    StatusKind::Error,
                    "The report could not be verified. Reload the page and try again.".into(),
                ));
                self.load(db, scope).await?;
                return Ok(());
            };
            let (flash, needs_reload) = statements::submit_issue_snapshot(
                &self.pages,
                db,
                scope,
                credential,
                self.view(),
                &self.query,
                current,
                through,
                &fp,
                company(scope)?,
            )
            .await;
            if let Some(flash) = flash {
                self.flash = Some(flash);
            }
            if needs_reload {
                self.load(db, scope).await?;
            }
            return Ok(());
        }
        if kind == "export_auditor_pack" {
            // A mounted control is never authority: every event asks again,
            // and a missing export grant gets Bilimbi's generic denial, not
            // the facade's auditor-access sentence about source modules.
            if !self.may(db, scope, crate::EXPORT).await? {
                self.flash = Some((
                    StatusKind::Error,
                    "You do not have permission to do that.".into(),
                ));
                return Ok(());
            }
            self.reclock(db, scope).await?;
            let result = match company(scope) {
                Ok(company) => {
                    self.pages
                        .reports
                        .export_auditor_pack(
                            db,
                            scope,
                            company,
                            period(&self.query, &self.clock, self.years).to,
                        )
                        .await
                }
                Err(_) => Err(ReportsError::Unauthorized),
            };
            self.flash = Some(match result {
                Ok(artifact) => {
                    let message = if artifact.reference.kind == "ledger-pack" {
                        "Ledger pack generated. Payroll and other source records are excluded. Posted payroll journals are included."
                    } else {
                        "Auditor pack generated."
                    };
                    self.auditor_pack = Some(artifact.id);
                    (StatusKind::Success, message.into())
                }
                Err(error) => (
                    StatusKind::Error,
                    crate::auditor_pack::export_refusal(&error).into(),
                ),
            });
            return Ok(());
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
        self.display = self.pages.display(db, scope).await?;
        self.clock = self
            .display
            .clock(self.browser_zone.as_deref(), Timestamp::now());
        self.years = self
            .pages
            .financial_years(db, scope, self.clock.today)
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
        if let Some(header) = report.and_then(figures::Report::header) {
            export_query.insert("through".into(), header.through_entry_number.to_string());
        }
        before.push(figures::header(
            report,
            self.activity,
            self.pinned().is_some(),
            &export_query,
            self.auditor_pack.as_deref(),
            self.can_issue && !(self.view() == "profit-and-loss" && self.dims.is_active()),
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
                after.push(figures::live_warning()?);
            }
            if self.view() == "profit-and-loss" {
                let controls = self
                    .dims
                    .controls("report", &self.dimensions, &self.dim_values);
                if !controls.is_empty() {
                    let mut toolbar = bilibi_ui::FilterToolbar::new("report-dimensions", controls);
                    toolbar.event = "dimensions";
                    after.push(render(toolbar)?);
                }
            }
        }
        if let Some(Err(error)) = &self.loaded {
            after.push(figures::refusal(error, self.activity)?);
        }
        if let Some(Ok(report)) = &self.loaded {
            after.extend(report.render(
                &mut self.columns,
                &self.list,
                &self.query,
                &self.display,
                &self.names,
                self.framed,
            )?);
        }
        if let Some((through, _)) = &self.issue_confirm {
            let warning = match &self.loaded {
                Some(Ok(figures::Report::CashFlow(cf))) if !cf.ambiguous_entries.is_empty() => {
                    let nums: Vec<String> = cf
                        .ambiguous_entries
                        .iter()
                        .map(|e| format!("#{}", e.entry_number))
                        .collect();
                    Some(format!(
                        "Warning: compound entries {} have ambiguous cash allocation and leave an unexplained difference.",
                        nums.join(", ")
                    ))
                }
                _ => None,
            };
            after.push(statements::issue_snapshot_dialog(
                statements::view_label(self.view()),
                Some(*through),
                warning.as_deref(),
            )?);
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
            compare: if self.activity {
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
        params::address(PATH, &query)
    }
}

impl Pages {
    async fn financial_years(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        today: jiff::civil::Date,
    ) -> Result<Option<FinancialYears>> {
        activity::financial_years(self, db, scope, today).await
    }

    async fn display(&self, db: &Db, scope: &Scope) -> Result<DisplayContext> {
        activity::display(self, db, scope).await
    }
}

impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        Some(if operation == "activity" {
            "Account entries"
        } else {
            "Reports"
        })
    }
    fn render<'a>(&'a self, mut request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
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
                    self.event(request.db, request.scope, request.credential, value)
                        .await?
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
