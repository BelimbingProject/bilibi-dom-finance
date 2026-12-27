//! Bilimbi Reports.Web.ApprovalExceptionsLive: Finance-owned approval
//! exceptions (`finance_ledger_approval_exceptions`). Manual journal exceptions
//! live on Platform's `/workflow/approval-exceptions`. Ledger owns all reads
//! and writes.
use crate::{Reports, VIEW};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{
    Clock, DisplayContext, DisplayPolicy, Format, Period, PeriodFilter, Precision,
};
use bilibi_finance_ledger::{ApprovalExceptionQuery, LedgerError, People, REVIEW_EXCEPTIONS};
use bilibi_locale::Locales;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, MountFuture, Page, PageBody,
        PageFuture, PageRequest,
    },
    params, Badge, BadgeKind, BuiltinColumn, Button, ButtonVariant, Card, EmptyState, Field,
    Filter, FlashMap, FlexRow, FlexTable, Header, Html, InputKind, ListColumns, ListSpec,
    ListState, Modal, RowMode, StatusKind, Tab, Tabs, NO_FLASH,
};
use jiff::Timestamp;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

const REVIEW: &str = "finance.ledger.approval_exception.review";
const PATH: &str = "/finance/reports/approval-exceptions";

#[derive(Clone)]
pub(crate) struct Pages {
    pub reports: Arc<Reports>,
    pub contracts: Arc<bilibi_agent_api::page::PageContracts>,
    pub display: Arc<DisplayPolicy>,
    pub locales: Arc<Locales>,
    pub parties: Arc<bilibi_tenancy::PartyProofs>,
    pub directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
}

impl Pages {
    /// The names of the people a page mentions.
    async fn people(
        &self,
        db: &Db,
        scope: &Scope,
        ids: impl IntoIterator<Item = Option<i64>>,
    ) -> Result<People> {
        let client = db.get().await?;
        Ok(People::read(&self.directory, &**client, scope, ids).await)
    }

    async fn company_name(&self, db: &Db, scope: &Scope) -> Result<String> {
        let Some(company) = scope.current_company() else {
            return Ok(String::new());
        };
        let client = db.get().await?;
        Ok(self
            .parties
            .organisation_name(&**client, scope, company)
            .await?
            .map(|c| c.name)
            .unwrap_or_else(|| "Company unavailable".into()))
    }
}

struct State {
    pages: Pages,
    company_name: String,
    list: ListState,
    columns: ListColumns,
    browser_zone: Option<String>,
    period: Option<PeriodFilter>,
    review_id: Option<i64>,
    text: String,
    flash: Option<(StatusKind, String)>,
}

impl State {
    fn new(pages: Pages, operation: &str, query: &HashMap<String, String>) -> Result<Self> {
        if operation != "approval-exceptions" {
            return Err(Error::NotFound);
        }
        let mut spec = ListSpec {
            page_sizes: vec![100],
            default_page_size: 100,
            omit_defaults: true,
            ..ListSpec::default()
        };
        spec.filters.insert(
            "review".into(),
            Filter::one_of(&["all", "pending", "reviewed"], "all"),
        );
        spec.filters.insert("after".into(), Filter::string(""));
        spec.filters.insert(
            "period".into(),
            Filter::one_of(
                &[
                    "today",
                    "this_month",
                    "last_7_days",
                    "last_30_days",
                    "last_90_days",
                    "custom",
                ],
                "this_month",
            ),
        );
        for key in ["from", "to"] {
            spec.filters.insert(key.into(), Filter::string(""));
        }
        let columns = ListColumns::mount(
            "exceptions-table",
            [
                ("number", "#"),
                ("when", "When"),
                ("kind", "Kind"),
                ("what", "What"),
                ("prepared", "Prepared by"),
                ("approved", "Approved by"),
                ("reason", "Reason"),
                ("review", "Review"),
            ]
            .into_iter()
            .map(|(key, label)| BuiltinColumn::new(key, label))
            .collect(),
        )
        .map_err(|_| Error::Internal)?;
        Ok(Self {
            pages,
            company_name: String::new(),
            list: ListState::parse(query, spec.shared().map_err(|_| Error::Internal)?)
                .map_err(|_| Error::Invalid)?,
            columns,
            browser_zone: None,
            period: None,
            review_id: None,
            text: String::new(),
            flash: None,
        })
    }

    fn filter(&self, key: &str) -> &str {
        self.list.filters.get(key).map(String::as_str).unwrap_or("")
    }
    fn after(&self) -> Option<i64> {
        params::positive_id(Some(self.filter("after")))
    }
    fn reviewed(&self) -> Option<bool> {
        match self.filter("review") {
            "pending" => Some(false),
            "reviewed" => Some(true),
            _ => None,
        }
    }
    fn query(&self) -> HashMap<String, String> {
        let mut query = self.list.to_params();
        // ListState carries the cursor; only signed positive database numbers leave the page.
        query.remove("after");
        if let Some(after) = self.after() {
            query.insert("after".into(), after.to_string());
        }
        query
    }
    fn link(&self, key: &str, value: &str) -> String {
        let mut query = self.query();
        query.remove("after");
        if value.is_empty() || value == "all" {
            query.remove(key);
        } else {
            query.insert(key.into(), value.into());
        }
        params::address(PATH, &query)
    }
    async fn allowed(&self, db: &Db, scope: &Scope, capability: &str) -> Result<bool> {
        let client = db.get().await?;
        match bilibi_company::authorize_work_target(&**client, scope, company(scope)?, capability)
            .await
        {
            Ok(_) => Ok(true),
            Err(Error::Forbidden | Error::Unauthorized | Error::NotFound) => Ok(false),
            Err(error) => Err(error),
        }
    }
    async fn display(&self, db: &Db, scope: &Scope) -> Result<DisplayContext> {
        let client = db.get().await?;
        let locale = self
            .pages
            .locales
            .resolve(&**client, scope, None)
            .await?
            .locale;
        self.pages
            .display
            .display(&**client, scope, scope.current_company(), locale)
            .await
    }
    fn sync_period(&mut self, display: &DisplayContext) -> Clock {
        let clock = Clock::resolve(display, self.browser_zone.as_deref(), Timestamp::now());
        let period = Period::parse(|key| self.list.filters.get(key).cloned(), clock.today);
        if let Some(filter) = &mut self.period {
            filter.set(period, &clock);
        } else {
            self.period = Some(PeriodFilter::new("exceptions-period", period, &clock));
        }
        clock
    }
    fn close(&mut self) {
        self.review_id = None;
        self.text.clear();
    }
    fn refused(&mut self, error: LedgerError) {
        let invalid = matches!(error, LedgerError::Invalid(_));
        let text = if invalid {
            "Keep the note to 500 characters.".into()
        } else {
            refusal(&error)
        };
        if !invalid {
            self.close();
        }
        self.flash = Some((StatusKind::Error, text));
    }
    fn success(&mut self, text: impl Into<String>) {
        self.close();
        self.flash = Some((StatusKind::Success, text.into()));
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<()> {
        if scope.current_company().is_none() {
            self.close();
            self.flash = Some((
                StatusKind::Error,
                "Choose a current company to open its ledger.".into(),
            ));
            return Ok(());
        }
        let event = payload["type"].as_str().unwrap_or("");
        if event == "control_grid_0" {
            self.columns.handle(
                &params::string_values_checked(payload, params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?,
            );
            return Ok(());
        }
        let display = self.display(db, scope).await?;
        let clock = self.sync_period(&display);
        let applied = match self.period.as_mut() {
            Some(filter) => filter
                .event_checked(event, payload, &clock)
                .map_err(Error::refused)?,
            None => None,
        };
        if let Some(outcome) = applied {
            if let bilibi_datetime::filter::Outcome::Applied(period) = outcome {
                self.list
                    .filters
                    .extend(period.params().into_iter().map(|(k, v)| (k.into(), v)));
                self.list.filters.remove("after");
            }
            return Ok(());
        }
        if event == "browser_timezone" {
            self.browser_zone = payload["timezone"]
                .as_str()
                .filter(|s| bilibi_datetime::valid_timezone(s))
                .map(str::to_owned);
            return Ok(());
        }
        if event == "clear-flash" {
            crate::web::clear_flash(&mut self.flash, payload);
            return Ok(());
        }
        if event == "close_dialog" {
            self.close();
            return Ok(());
        }
        if event == "text" {
            if let Some(text) = payload["dialog[text]"].as_str() {
                self.text = text.into();
            }
            return Ok(());
        }
        if !matches!(event, "review" | "open_dialog") {
            return Ok(());
        }
        if !self.allowed(db, scope, REVIEW_EXCEPTIONS).await? {
            self.refused(LedgerError::Unauthorized);
            return Ok(());
        }
        let company = company(scope)?;
        self.flash = None;
        if event == "open_dialog" {
            self.close();
            self.review_id = params::positive_id(payload["exception"].as_str());
            return Ok(());
        }
        // Typed form values are kept intact for facade validation, including
        // 500-character Unicode notes longer than generic form_values' 1 KiB.
        let text = match payload.get("dialog[text]") {
            Some(Value::String(text)) => text.clone(),
            None => self.text.clone(),
            _ => {
                self.refused(LedgerError::InvalidOption);
                return Ok(());
            }
        };
        self.text = text.clone();
        let Some(id) = self.review_id else {
            self.refused(LedgerError::InvalidOption);
            return Ok(());
        };
        if let Some(res) = self
            .commit(
                db,
                scope,
                credential,
                "review",
                REVIEW,
                json!({"company_id": company, "exception_id": id, "note": text}),
            )
            .await?
        {
            let message = match res["result"]["record"]["exception_number"].as_i64() {
                Some(number) => format!("Review of exception {number} recorded."),
                None => "Your review was recorded.".into(),
            };
            self.success(message);
        }
        Ok(())
    }

    /// The same operation an agent plan calls, reviewed and committed together.
    async fn commit(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        contract: &'static str,
        input: Value,
    ) -> Result<Option<Value>> {
        let call = bilibi_agent_api::page::Call {
            scope,
            credential,
            service: "finance/reports.control-pages",
            event,
            contract,
        };
        match self.pages.contracts.submit(db, &call, input).await {
            Ok(value) => Ok(Some(value)),
            Err(error) => match control_error(error) {
                Err(error) => Err(error),
                Ok(error) => {
                    self.refused(error);
                    Ok(None)
                }
            },
        }
    }

    async fn render(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<String> {
        self.company_name = self.pages.company_name(db, scope).await?;
        let subtitle =
            "Times someone approved their own work or turned a control off, for someone else to review.";
        let subtitle = if self.company_name.is_empty() {
            subtitle.to_owned()
        } else {
            format!("{} · {subtitle}", self.company_name)
        };
        let mut parts = vec![html(Header {
            title: Html::text("Approval exceptions"),
            title_actions: bilibi_ui::Html::EMPTY,
            subtitle: &subtitle,
            ..Header::default()
        })?];
        if scope.current_company().is_none() {
            self.close();
            parts.push(html(
                EmptyState::missing(
                    "No current company",
                    "Choose a current company to open its ledger.",
                )
                .id("reports-company-missing"),
            )?);
            return PageView {
                id: "approval-exceptions-page",
                flash: self.flash_map(),
                parts,
            }
            .render()
            .map_err(|_| Error::Internal);
        }
        let display = self.display(db, scope).await?;
        if !self.allowed(db, scope, VIEW).await? {
            self.close();
            parts.push(self.read_refusal(&LedgerError::Unauthorized)?);
        } else {
            match self.exception_parts(db, scope, &display).await {
                Ok(content) => parts.extend(content),
                Err(error) => {
                    self.close();
                    parts.push(self.read_refusal(&error)?);
                }
            }
            if self.review_id.is_some() {
                parts.push(self.dialog_view()?);
            }
        }
        PageView {
            id: "approval-exceptions-page",
            flash: self.flash_map(),
            parts,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    fn read_refusal(&self, error: &LedgerError) -> Result<Html> {
        if matches!(error, LedgerError::Unauthorized) {
            html(EmptyState::forbidden("view the ledger").id("exceptions-refusal"))
        } else {
            html(
                EmptyState::missing(
                    "The exceptions cannot be shown",
                    "The company or the period could not be read. Choose another period or reload the page.",
                )
                .id("exceptions-refusal"),
            )
        }
    }

    fn flash_map(&self) -> FlashMap<'_> {
        let mut flash = NO_FLASH;
        if let Some((kind, text)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = text,
                StatusKind::Error => flash.error = text,
                StatusKind::Warning => flash.warning = text,
                StatusKind::Info => flash.info = text,
            }
        }
        flash
    }

    async fn exception_parts(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        display: &DisplayContext,
    ) -> std::result::Result<Vec<Html>, LedgerError> {
        let ledger = self.pages.reports.ledger.clone();
        let company = company(scope)?;
        let clock = self.sync_period(display);
        let period = self.period.as_ref().expect("period initialized");
        let (from, before) = period
            .period
            .bounds(&clock.timezone)
            .map_err(|_| LedgerError::InvalidOption)?;
        let exceptions = ledger
            .list_approval_exceptions(
                db,
                scope,
                company,
                &ApprovalExceptionQuery {
                    recorded_from: Some(from),
                    recorded_before: Some(before),
                    reviewed: self.reviewed(),
                    limit: Some(100),
                    after: self.after(),
                },
            )
            .await?;
        let mut mentioned = Vec::new();
        for e in &exceptions {
            mentioned.extend([
                e.prepared_by_user_id,
                e.prepared_by_impersonator_id,
                Some(e.approved_by_user_id),
                e.approved_by_impersonator_id,
            ]);
            if let Some(review) = &e.review {
                mentioned.extend([
                    Some(review.reviewed_by_user_id),
                    review.reviewed_by_impersonator_id,
                ]);
            }
        }
        let people = self.pages.people(db, scope, mentioned).await?;
        let can_review = self.allowed(db, scope, REVIEW_EXCEPTIONS).await?;
        let mut filters = html(self.period.as_ref().expect("period initialized"))?;
        filters.push(&self.tabs_in(
            "exceptions-review",
            "Review status",
            "review",
            &[
                ("all", "All"),
                ("pending", "Awaiting review"),
                ("reviewed", "Reviewed"),
            ],
            "min-w-0 flex-1",
        )?);
        let mut parts = vec![html(FiltersView {
            id: "exceptions-filters",
            class: "mt-4 mb-3 flex flex-wrap items-center gap-4",
            content: filters,
        })?];
        let compact = self.columns.mode() == RowMode::Compact;
        let mut rows = Vec::new();
        for exception in &exceptions {
            let mut row = row(
                &format!("exception-{}", exception.exception_number),
                &[
                    ("number", exception.exception_number.to_string()),
                    (
                        "prepared",
                        people.who(
                            exception.prepared_by_user_id,
                            exception.prepared_by_impersonator_id,
                        ),
                    ),
                    (
                        "approved",
                        people.who(
                            Some(exception.approved_by_user_id),
                            exception.approved_by_impersonator_id,
                        ),
                    ),
                    ("reason", exception.reason.clone()),
                ],
            );
            row = row.slot(
                "when",
                datetime(
                    display,
                    exception.recorded_at,
                    &format!("exception-at-{}", exception.exception_number),
                )?,
            );
            let mut kind = Html::default();
            if exception.same_person {
                kind.push(&classification(BadgeKind::Warning, "Same person")?);
            }
            if exception.overrides {
                kind.push(&classification(BadgeKind::Neutral, "Override")?);
            }
            row = row.slot("kind", kind);
            row = row.slot(
                "what",
                html(CellView {
                    id: "",
                    main: &format!(
                        "{}: {}",
                        source_label(&exception.source),
                        action_label(&exception.action)
                    ),
                    detail: &exception.subject,
                    compact,
                })?,
            );
            let review = match &exception.review {
                Some(review) => html(CellView {
                    id: &format!("exception-review-{}", exception.exception_number),
                    main: &people.who(
                        Some(review.reviewed_by_user_id),
                        review.reviewed_by_impersonator_id,
                    ),
                    detail: review.note.as_deref().unwrap_or(""),
                    compact,
                })?,
                None if can_review => review_button(
                    &format!("exception-review-open-{}", exception.exception_number),
                    "exception",
                    exception.id,
                )?,
                None => Html::text("Awaiting review"),
            };
            rows.push(row.slot("review", review));
        }
        parts.push(html(Card {
            id: "exceptions-card",
            inner_class: "p-0",
            role: "region",
            body: self.table(
                rows,
                "Approval exceptions",
                Some((
                    "exceptions-empty",
                    "No approval exceptions",
                    "Nobody approved their own work or overrode a control in this period.",
                )),
            )?,
            ..Card::default()
        })?);
        if exceptions.len() == 100 {
            parts.push(self.next(
                "exceptions-next",
                exceptions.last().expect("100 exceptions").exception_number,
                "Later exceptions",
            )?);
        }
        Ok(parts)
    }

    /// Tabs with a page-context class: the review status shares its row with
    /// the period filter (`min-w-0 flex-1`), as one toolbar.
    fn tabs_in(
        &self,
        id: &str,
        label: &str,
        key: &str,
        choices: &[(&str, &str)],
        class: &str,
    ) -> Result<Html> {
        let links: Vec<_> = choices
            .iter()
            .map(|(value, _)| self.link(key, value))
            .collect();
        html(Tabs {
            id,
            label,
            class,
            tabs: choices
                .iter()
                .zip(&links)
                .map(|((value, title), link)| Tab::patch(link, title, self.filter(key) == *value))
                .collect(),
        })
    }

    fn next(&self, id: &str, after: i64, label: &str) -> Result<Html> {
        let mut query = self.query();
        query.insert("after".into(), after.to_string());
        html(NextLink {
            id,
            href: &params::address(PATH, &query),
            label,
        })
    }

    fn table(
        &self,
        rows: Vec<FlexRow>,
        caption: &str,
        empty: Option<(&str, &str, &str)>,
    ) -> Result<Html> {
        if rows.is_empty() {
            if let Some((id, title, reason)) = empty {
                return html(EmptyState::missing(title, reason).id(id));
            }
        }
        let mut table = FlexTable::new(&self.columns.id, self.columns.flex_columns(), rows);
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.event = "control_grid_0";
        table.caption = caption;
        table.framed = false;
        html(table)
    }

    fn dialog_view(&self) -> Result<Html> {
        if self.review_id.is_none() {
            return Ok(Html::default());
        }
        let field = Field::in_form("dialog", "text")
            .id("exception-review-note")
            .label("Note (optional, up to 500 characters)")
            .kind(InputKind::Textarea)
            .value(&self.text)
            .attr("maxlength", "500");
        let form = html(FormView {
            id: "exception-review-form",
            fields: vec![field],
            submit: "review",
            cancel_id: "exception-review-close",
            confirm_id: "exception-review-confirm",
            label: "Record review",
            working: "Recording…",
            variant: ButtonVariant::Primary,
        })?;
        html(Modal {
            id: "exception-review-modal",
            title: "Record your review",
            description: &format!(
                "{} · Your review is kept with your name and the time; it cannot be changed. You cannot review an approval you made or a record you prepared.",
                self.company_name
            ),
            cancel_event: "close_dialog",
            body: form,
            flash: Some(self.flash_map()),
            ..Modal::default()
        })
    }
}

fn company(scope: &Scope) -> Result<i64> {
    scope
        .current_company()
        .map(|id| id.get())
        .ok_or(Error::Forbidden)
}
fn html(fragment: impl Template) -> Result<Html> {
    Html::render(&fragment).map_err(|_| Error::Internal)
}
fn review_button(id: &str, name: &str, value: i64) -> Result<Html> {
    html(Button {
        id,
        event: "open_dialog",
        name,
        value: &value.to_string(),
        variant: ButtonVariant::Secondary,
        button_type: "button",
        body: Html::text("Record review"),
        ..Button::default()
    })
}
fn row(id: &str, cells: &[(&str, String)]) -> FlexRow {
    let mut row = FlexRow::new(id);
    row.dom_id = Some(id.into());
    for (key, value) in cells {
        row = row.slot(key, Html::text(value));
    }
    row
}
fn datetime(display: &DisplayContext, at: Timestamp, id: &str) -> Result<Html> {
    let rendered = display.render(at, Format::DateTime, Precision::Second);
    html(TimeView {
        id,
        instant: bilibi_ui::flex_table::Instant {
            precision: "second",
            ..bilibi_ui::flex_table::Instant::new(
                &rendered.iso,
                &rendered.text,
                &rendered.company,
                &rendered.utc,
                rendered.mode.as_str(),
            )
        },
    })
}
fn source_label(source: &str) -> &str {
    match source {
        "finance/ledger" => "Ledger",
        "finance/payables" => "Payables",
        "finance/reconciliation" => "Bank reconciliation",
        _ => source,
    }
}
fn action_label(action: &str) -> String {
    match action {
        "document_approval" => "Document approved".into(),
        "match_override" => "Match exceptions approved".into(),
        "payment_approval" => "Payment approved".into(),
        "journal_approval" => "Journal approved".into(),
        "reconciliation_finalisation" => "Reconciliation finalised".into(),
        "period_reopen" => "Period reopened".into(),
        "fiscal_year_reopen" => "Fiscal year reopened".into(),
        _ => {
            let text = action.replace('_', " ");
            let mut chars = text.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        }
    }
}
/// A contract refusal, in the ledger error the page already words.
/// A lost sign-in, a step-up or an internal failure stays an `Err`.
fn control_error(
    error: bilibi_agent_api::Error,
) -> std::result::Result<LedgerError, bilibi_database::Error> {
    use bilibi_agent_api::Error as E;
    match error {
        E::Backend(
            error @ (Error::Unauthorized | Error::StepUpRequired { .. } | Error::Internal),
        ) => Err(error),
        E::Forbidden | E::Backend(Error::Forbidden) => Ok(LedgerError::Unauthorized),
        E::NotFound | E::Backend(Error::NotFound) => Ok(LedgerError::CompanyNotFound),
        E::InvalidInput(fields) => {
            if let Some(base) = fields.get("base").and_then(|messages| messages.first()) {
                Ok(match base.as_str() {
                    "This company is archived and read-only" => LedgerError::CompanyArchived,
                    "It has already been reviewed" => LedgerError::AlreadyReviewed,
                    "The reviewer is not independent of what is reviewed" => {
                        LedgerError::ReviewerNotIndependent
                    }
                    "Not found" => LedgerError::ExceptionNotFound,
                    "Access denied" => LedgerError::Unauthorized,
                    "Invalid option" => LedgerError::InvalidOption,
                    _ => LedgerError::InvalidOption,
                })
            } else {
                Ok(LedgerError::Invalid(Vec::new()))
            }
        }
        E::Backend(Error::Conflict) => Ok(LedgerError::InvalidOption),
        _ => Ok(LedgerError::InvalidOption),
    }
}
fn refusal(error: &LedgerError) -> String {
    match error {
        LedgerError::Unauthorized => return bilibi_ui::forbidden("do that"),
        LedgerError::CompanyArchived => "The company is archived; nothing can be changed.",
        LedgerError::BookNotOpen => "The ledger's book is not open yet.",
        LedgerError::EntryNotFound => "That entry no longer exists.",
        LedgerError::ExceptionNotFound => "That exception no longer exists.",
        LedgerError::AlreadyReviewed => "Someone has already reviewed that exception.",
        LedgerError::ReviewerNotIndependent => {
            "An exception is reviewed by someone who neither approved nor prepared what it records."
        }
        // A database failure may carry SQL or internals, so it is never shown.
        LedgerError::Failed(_) | LedgerError::InvalidOption => {
            "Nothing was changed. Reload the page and try again."
        }
        other => return format!("{}.", other.to_string().trim_end_matches('.')),
    }
    .into()
}
#[derive(Template)]
#[template(path = "control_page.html")]
struct PageView<'a> {
    id: &'a str,
    flash: FlashMap<'a>,
    parts: Vec<Html>,
}
#[derive(Template)]
#[template(path = "control_cell.html")]
struct CellView<'a> {
    id: &'a str,
    main: &'a str,
    detail: &'a str,
    compact: bool,
}
#[derive(Template)]
#[template(path = "control_form.html")]
struct FormView<'a> {
    id: &'a str,
    submit: &'a str,
    fields: Vec<Field>,
    cancel_id: &'a str,
    confirm_id: &'a str,
    label: &'a str,
    working: &'a str,
    variant: ButtonVariant,
}
#[derive(Template)]
#[template(
    source = "{% import \"flex_table.html\" as table %}{% call table::instant(id=id, i=instant) %}{% endcall %}",
    ext = "html"
)]
struct TimeView<'a> {
    id: &'a str,
    instant: bilibi_ui::flex_table::Instant,
}

impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "approval-exceptions" => Some("Approval exceptions"),
            _ => None,
        }
    }
    fn render<'a>(&'a self, request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let mut state = State::new(self.clone(), request.operation, request.query)?;
            Ok(PageBody {
                html: state
                    .render(request.db, request.scope.ok_or(Error::Unauthorized)?)
                    .await?,
                live: true,
                title: None,
            })
        })
    }
    fn mount<'a>(&'a self, request: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            let state: Box<dyn LiveState<Scope, Error>> =
                Box::new(State::new(self.clone(), request.operation, request.query)?);
            Ok(Some(state))
        })
    }
}
impl LiveState<Scope, Error> for State {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut notice = None;
            match request.input {
                LiveInput::Event(payload) => {
                    let event = payload["type"].as_str();
                    if matches!(event, Some("clear-flash" | "open_dialog")) {
                        self.event(request.db, request.scope, request.credential, payload)
                            .await?;
                    } else {
                        let shown = self.flash.take();
                        let done = self
                            .event(request.db, request.scope, request.credential, payload)
                            .await;
                        notice = self.flash.clone();
                        self.flash = notice.clone().or(shown);
                        done?;
                    }
                }
                LiveInput::Params(query) => {
                    self.list = ListState::parse(
                        query,
                        self.list
                            .spec()
                            .clone()
                            .shared()
                            .map_err(|_| Error::Internal)?,
                    )
                    .map_err(|_| Error::Invalid)?;
                    self.period = None;
                    self.close();
                }
                LiveInput::Refresh => {}
            }
            Ok(LiveBody {
                html: self.render(request.db, request.scope).await?,
                query: self.query(),
                notice,
                ..LiveBody::default()
            })
        })
    }
}

#[derive(Template)]
#[template(path = "control_filters.html")]
struct FiltersView<'a> {
    id: &'a str,
    class: &'a str,
    content: Html,
}
/// Bilimbi's plain "Later …" patch link under a capped list.
#[derive(Template)]
#[template(
    source = r#"<div class="mt-3"><a id="{{ id }}" href="{{ href }}" data-patch class="text-action hover:underline">{{ label }}</a></div>"#,
    ext = "html"
)]
struct NextLink<'a> {
    id: &'a str,
    href: &'a str,
    label: &'a str,
}
fn classification(kind: BadgeKind, text: &str) -> Result<Html> {
    html(Badge {
        dot: false,
        ..Badge::status(kind, text)
    })
}
