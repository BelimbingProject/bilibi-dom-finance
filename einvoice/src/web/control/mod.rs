//! Bilimbi Einvoice.Web.{ConsolidationLive,ReconciliationLive,SetupLive}
//! at 4abfaf829321f8540581d833752a086b21b45ba9. Reads and connection testing
//! use the facade while control writes run through `PageContracts`; page state
//! retains exactly the candidates shown at load.
use crate::{
    Authority, Candidates, CertificateSetup, DocumentSummary, Einvoice, EinvoiceError,
    LoginOutcome, Reconciliation, Setup, ISSUE, SETTINGS, SUBMIT,
};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{DisplayContext, DisplayPolicy, Format, Precision};
use bilibi_finance_ledger::POST_ENTRIES;
use bilibi_locale::Locales;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    forms::{Field, InputKind},
    lists::RecordLink,
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, MountFuture, Page, PageBody,
        PageFuture, PageRequest,
    },
    params, Badge, BadgeKind, BuiltinColumn, Button, Card, EmptyState, Fact, Facts, FlashMap,
    FlexRow, FlexTable, Header, Html, IconButton, ListColumns, ListSpec, ListState, PageVariant,
    SectionHeading, StatusKind, TableEmpty, NO_FLASH,
};
use jiff::{civil::Date, Timestamp};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

pub(crate) const SERVICE: &str = "finance/einvoice.control_pages";

#[derive(Clone)]
pub(crate) struct Pages {
    pub einvoice: Arc<Einvoice>,
    pub contracts: Arc<bilibi_agent_api::page::PageContracts>,
    pub display: Arc<DisplayPolicy>,
    pub locales: Arc<Locales>,
}

mod consolidation;
mod reconciliation;
mod setup;

pub(crate) use consolidation::issue_error;
pub(crate) use reconciliation::retry_error;

struct State {
    pages: Pages,
    framed: bool,
    surface: Surface,
    columns: Vec<ListColumns>,
    list: ListState,
    flash: Option<(StatusKind, String)>,
    redirect: Option<String>,
}

/// What the page is: one concern each, so a surface owns only its own data.
enum Surface {
    Consolidation(ConsolidationState),
    Reconciliation(ReconciliationState),
    Setup(Box<SetupState>),
}

struct ConsolidationState {
    month: Date,
    month_control_revision: u64,
    code_number: String,
    candidates: Option<Candidates>,
}

struct ReconciliationState {
    reconciliation: Option<Reconciliation>,
}

struct SetupState {
    setup: Option<Setup>,
    posting: super::posting_accounts::PostingAccounts,
}

impl State {
    fn operation(&self) -> &'static str {
        match &self.surface {
            Surface::Consolidation(_) => "consolidation",
            Surface::Reconciliation(_) => "reconciliation",
            Surface::Setup(_) => "setup",
        }
    }

    fn consolidation(&self) -> &ConsolidationState {
        match &self.surface {
            Surface::Consolidation(state) => state,
            _ => unreachable!(),
        }
    }

    fn consolidation_mut(&mut self) -> &mut ConsolidationState {
        match &mut self.surface {
            Surface::Consolidation(state) => state,
            _ => unreachable!(),
        }
    }

    fn reconciliation(&self) -> &ReconciliationState {
        match &self.surface {
            Surface::Reconciliation(state) => state,
            _ => unreachable!(),
        }
    }

    fn reconciliation_mut(&mut self) -> &mut ReconciliationState {
        match &mut self.surface {
            Surface::Reconciliation(state) => state,
            _ => unreachable!(),
        }
    }

    fn setup_state(&self) -> &SetupState {
        match &self.surface {
            Surface::Setup(state) => state,
            _ => unreachable!(),
        }
    }

    fn setup_state_mut(&mut self) -> &mut SetupState {
        match &mut self.surface {
            Surface::Setup(state) => state,
            _ => unreachable!(),
        }
    }
}

impl State {
    fn new(pages: Pages, request: &PageRequest<'_, Scope>) -> Result<Self> {
        let tables: &[(&str, &[(&str, &str)])] = match request.operation {
            "consolidation" => &[
                (
                    "einvoice-consolidation-candidates-table",
                    &[
                        ("number", "Number"),
                        ("issued", "Issued"),
                        ("buyer", "Buyer"),
                        ("status", "Status"),
                        ("payable", "Total"),
                    ],
                ),
                (
                    "einvoice-consolidation-refused-table",
                    &[("number", "Number"), ("payable", "Total"), ("why", "Why")],
                ),
            ],
            "reconciliation" => &[
                (
                    "einvoice-unposted-table",
                    &[
                        ("number", "Number"),
                        ("type", "Type"),
                        ("payable", "Total"),
                        ("reason", "Last failure"),
                    ],
                ),
                (
                    "einvoice-unreversed-table",
                    &[
                        ("number", "Number"),
                        ("status", "Status"),
                        ("entry", "Entry"),
                        ("reason", "Last failure"),
                    ],
                ),
            ],
            "setup" => &[],
            _ => return Err(Error::NotFound),
        };
        let columns = tables
            .iter()
            .map(|(id, fields)| {
                ListColumns::mount(
                    id,
                    fields
                        .iter()
                        .map(|(key, label)| {
                            let column = BuiltinColumn::new(key, label);
                            if request.operation == "consolidation" && *key == "payable" {
                                column.right()
                            } else {
                                column
                            }
                        })
                        .collect(),
                )
                .map_err(|_| Error::Internal)
            })
            .collect::<Result<Vec<_>>>()?;
        // Bilimbi has no sort, filters or paging on these bounded facade reads.
        let spec = ListSpec {
            omit_defaults: true,
            ..ListSpec::default()
        }
        .shared()
        .map_err(|_| Error::Internal)?;
        let surface = match request.operation {
            "consolidation" => Surface::Consolidation(ConsolidationState {
                month: month(request.query.get("month").map(String::as_str)),
                month_control_revision: 0,
                code_number: String::new(),
                candidates: None,
            }),
            "reconciliation" => Surface::Reconciliation(ReconciliationState {
                reconciliation: None,
            }),
            "setup" => Surface::Setup(Box::new(SetupState {
                setup: None,
                posting: Default::default(),
            })),
            _ => return Err(Error::NotFound),
        };
        Ok(Self {
            pages,
            framed: request.framed,
            surface,
            columns,
            list: ListState::parse(request.query, spec).map_err(|_| Error::Internal)?,
            flash: None,
            redirect: None,
        })
    }

    async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        match self.operation() {
            "consolidation" => self.consolidation_load(db, scope).await?,
            "reconciliation" => self.reconciliation_load(db, scope).await?,
            _ => self.setup_load(db, scope).await?,
        }
        Ok(())
    }

    async fn allowed(&self, db: &Db, scope: &Scope, capability: &str) -> Result<bool> {
        let client = db.get().await?;
        Ok(
            crate::authorize(&**client, scope, company(scope)?, capability)
                .await
                .is_ok(),
        )
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let event = value["type"].as_str().unwrap_or_default();
        if let Some(index) = event
            .strip_prefix("grid_")
            .and_then(|s| s.parse::<usize>().ok())
        {
            if let Some(columns) = self.columns.get_mut(index) {
                columns.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            return Ok(());
        }
        if event == "clear-flash" {
            super::messages::clear_flash(&mut self.flash, value);
            return Ok(());
        }
        match self.operation() {
            "consolidation" => {
                self.consolidation_event(db, scope, credential, value, event)
                    .await?
            }
            "reconciliation" => {
                self.reconciliation_event(db, scope, credential, value, event)
                    .await?
            }
            _ => {
                self.setup_event(db, scope, credential, value, event)
                    .await?
            }
        }
        Ok(())
    }

    async fn render(&self, db: &Db, scope: &Scope) -> Result<String> {
        let display = {
            let client = db.get().await?;
            let locale = self
                .pages
                .locales
                .resolve(&**client, scope, None)
                .await?
                .locale;
            self.pages
                .display
                .display(&**client, scope, None, locale)
                .await?
        };
        let (title, subtitle) = match self.operation() {
            "consolidation" => (
                "E-invoice consolidation",
                "Send one e-invoice for the sales in a month where the buyer did not ask for an e-invoice.",
            ),
            "reconciliation" => (
                "E-invoices not in the books",
                // The two sections say what the page holds.
                "",
            ),
            _ => (
                "E-invoice settings",
                "Credentials, certificate, supplier profile and posting accounts for this company.",
            ),
        };
        let page_id = format!("einvoice-{}", self.operation());
        let setup = self.operation() == "setup";
        let setup_href = setup.then(|| setup::settings_href(scope));
        let mut parts = vec![render(Header {
            title: Html::text(title),
            title_actions: bilibi_ui::Html::EMPTY,
            subtitle,
            actions: if let Some(href) = setup_href.as_deref() {
                if self.setup_state().setup.is_some() {
                    render(Button {
                        id: "einvoice-setup-edit",
                        href,
                        body: Html::text("Edit settings"),
                        ..Button::default()
                    })?
                } else {
                    Html::EMPTY
                }
            } else {
                render(Button {
                    id: if self.operation() == "consolidation" {
                        "einvoice-consolidation-documents"
                    } else {
                        "einvoice-reconciliation-documents"
                    },
                    href: "/finance/einvoice/documents",
                    body: Html::text("E-invoices"),
                    ..Button::default()
                })?
            },
        })?];
        match self.operation() {
            "consolidation" => parts.extend(self.consolidation_parts(db, scope, &display).await?),
            "reconciliation" => parts.extend(self.reconciliation_parts(db, scope).await?),
            _ => parts.extend(self.setup_parts(&display)?),
        }
        let mut flash = NO_FLASH;
        if let Some((kind, text)) = &self.flash {
            match kind {
                StatusKind::Info => flash.info = text,
                StatusKind::Success => flash.success = text,
                StatusKind::Warning => flash.warning = text,
                StatusKind::Error => flash.error = text,
            }
        }
        PageView {
            page_id: &page_id,
            variant: if setup {
                PageVariant::Detail
            } else {
                PageVariant::List
            },
            flash,
            parts,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    fn table(
        &self,
        index: usize,
        rows: Vec<FlexRow>,
        caption: &str,
        empty: &str,
        actions: bool,
    ) -> Result<Html> {
        let c = &self.columns[index];
        let event = format!("grid_{index}");
        let mut table = FlexTable::new(&c.id, c.flex_columns(), rows)
            .sorted(self.list.sort_by.as_deref(), self.list.sort_dir);
        table.zoom = c.zoom;
        table.suggestions = c.flex_suggestions();
        table.event = &event;
        table.caption = caption;
        table.framed = false;
        table.actions = actions;
        table.empty = Some(TableEmpty::Content(Html::text(empty)));
        render(table)
    }
}

fn company(scope: &Scope) -> Result<i64> {
    scope
        .current_company()
        .map(|id| id.get())
        .ok_or(Error::Forbidden)
}

fn month(value: Option<&str>) -> Date {
    if let Some(date) = value
        .filter(|v| v.len() == 7)
        .and_then(|v| format!("{v}-01").parse::<Date>().ok())
    {
        return date;
    }
    let now = Timestamp::now();
    // company-day: the authority's window decides the month, whichever day it is here.
    let this = now
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .first_of_month();
    if Einvoice::authority().consolidation_window(this).until <= now {
        this
    } else {
        this.yesterday()
            .expect("current month has predecessor")
            .first_of_month()
    }
}

fn document_row(d: &DocumentSummary, row_id: &str, framed: bool) -> Result<FlexRow> {
    let mut row = FlexRow::new(d.id.to_string());
    row.dom_id = Some(row_id.into());
    let kind = match d.status.as_str() {
        "valid" => BadgeKind::Success,
        "submitted" | "consolidated" | "issued" | "released" => BadgeKind::Plain,
        "cancelled" | "rejected" => BadgeKind::Warning,
        _ => BadgeKind::Danger,
    };
    Ok(row
        .slot(
            "number",
            render(RecordLink {
                workspace: framed,
                kind: "finance/einvoice",
                record_id: &d.id.to_string(),
                href: &format!("/finance/einvoice/documents/{}", d.id),
                body: Html::text(&d.code_number),
                class: "font-medium text-ink-strong hover:underline",
            })?,
        )
        .slot(
            "status",
            render(Badge::status(kind, crate::fiscal::status_label(&d.status)))?,
        )
        .slot(
            "payable",
            Html::text(&crate::currency::display_payable(
                d.payable_amount,
                &d.currency_code,
                d.exchange_rate,
            )),
        ))
}

fn facts(id: &str, items: Vec<(&str, Html)>) -> Result<Html> {
    render(Facts {
        id,
        items: items
            .into_iter()
            .map(|(title, value)| Fact {
                title,
                value,
                ..Fact::default()
            })
            .collect(),
    })
}

fn section(id: &str, title: &str, description: &str, flat: bool, content: Html) -> Result<Html> {
    let heading = format!("{id}-heading");
    let mut body = render(SectionHeading {
        id: &heading,
        title,
        description,
        class: if flat { "p-5 pb-0" } else { "" },
        ..SectionHeading::default()
    })?;
    body.push(&content);
    render(Card {
        id,
        role: "region",
        labelledby: &heading,
        inner_class: if flat { "p-0" } else { "p-5 sm:p-6" },
        body,
        ..Card::default()
    })
}

fn unavailable(operation: &str, title: &str, reason: &str) -> Result<Html> {
    render(EmptyState::missing(title, reason).id(format!("einvoice-{operation}-unavailable")))
}

fn instant(id: &str, at: Timestamp, display: &DisplayContext) -> Result<Html> {
    let value = display.render(at, Format::DateTime, Precision::Minute);
    render(Instant {
        instant_id: id,
        value: bilibi_ui::flex_table::Instant::new(
            &value.iso,
            &value.text,
            &value.company,
            &value.utc,
            value.mode.as_str(),
        ),
    })
}

fn render(fragment: impl Template) -> Result<Html> {
    Html::render(&fragment).map_err(|_| Error::Internal)
}

#[derive(Template)]
#[template(path = "page.html")]
struct PageView<'a> {
    page_id: &'a str,
    variant: PageVariant,
    flash: FlashMap<'a>,
    parts: Vec<Html>,
}
#[derive(Template)]
#[template(path = "instant.html")]
struct Instant<'a> {
    instant_id: &'a str,
    value: bilibi_ui::flex_table::Instant,
}
impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "consolidation" => Some("E-invoice consolidation"),
            "reconciliation" => Some("E-invoices not in the books"),
            "setup" => Some("E-invoice settings"),
            _ => None,
        }
    }
    fn render<'a>(&'a self, request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let scope = request.scope.ok_or(Error::Unauthorized)?;
            let mut state = State::new(self.clone(), &request)?;
            state.load(request.db, scope).await?;
            Ok(PageBody {
                html: state.render(request.db, scope).await?,
                live: true,
                title: None,
            })
        })
    }
    fn mount<'a>(&'a self, request: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            let mut state = State::new(self.clone(), &request)?;
            state
                .load(request.db, request.scope.ok_or(Error::Unauthorized)?)
                .await?;
            Ok(Some(Box::new(state) as Box<dyn LiveState<Scope, Error>>))
        })
    }
}

impl LiveState<Scope, Error> for State {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut notice = None;
            match request.input {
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
                LiveInput::Params(query) => {
                    if let Surface::Consolidation(_) = self.surface {
                        let next = month(query.get("month").map(String::as_str));
                        if next != self.consolidation().month {
                            // The pinned patcher preserves a focused input's dirty value.
                            // Replace only this control on Back/Forward, not while editing.
                            self.consolidation_mut().month_control_revision += 1;
                        }
                        self.consolidation_mut().month = next;
                    }
                    self.load(request.db, request.scope).await?;
                }
                LiveInput::Refresh => self.load(request.db, request.scope).await?,
            }
            let mut query = HashMap::new();
            if self.operation() == "consolidation" {
                query.insert(
                    "month".into(),
                    self.consolidation().month.strftime("%Y-%m").to_string(),
                );
            }
            let redirect = self.redirect.take();
            let flash = if redirect.is_some() {
                notice = None;
                self.flash.take()
            } else {
                None
            };
            Ok(LiveBody {
                html: self.render(request.db, request.scope).await?,
                query,
                notice,
                redirect,
                flash,
                ..LiveBody::default()
            })
        })
    }
}
