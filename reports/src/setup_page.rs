//! The Finance setup page: what the current company has set up and what
//! remains, each area linking to the page that sets it up. It reads the
//! overview through `finance.reports.setup.get`, the contract an agent calls,
//! and opens the follow-on fiscal year through `finance.ledger.fiscal_year.open`
//! when year-end readiness warns. Setup is per company: the page acts on the session's
//! current company and names it; the books of every company the person works
//! in are on the ledger's Company books page.
use crate::setup::SetupState;
use askama::Template;
use bilibi_agent_api::{page::PageContracts, Error as ContractError};
use bilibi_dashboard::{PanelArgs, PanelCache};
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{Clock, DisplayPolicy};
use bilibi_finance_ledger::{MinorUnits, Money, OwedFigure, OwedSummary, Tally};
use bilibi_locale::Locales;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, MountFuture, Page, PageBody,
        PageFuture, PageRequest,
    },
    params, Badge, BadgeKind, BuiltinColumn, Button, ButtonVariant, Card, EmptyState, FlashGroup,
    FlexRow, FlexTable, Header, Html, ListColumns, PageVariant, SectionHeading, StatItem,
    StatStrip, StatusKind, TableEmpty, NO_FLASH,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

pub(crate) const PAGES: &str = "finance/reports.setup-pages";

/// The source link a module that loads the chart asked the chart row to show.
#[derive(Template)]
#[template(
    source = r#"<a class="text-link hover:underline" href="{{ href }}">{{ label }}</a>"#,
    ext = "html"
)]
struct ChartLink<'a> {
    href: &'a str,
    label: &'a str,
}

#[derive(Clone)]
pub(crate) struct Pages {
    pub contracts: Arc<PageContracts>,
    pub parties: Arc<bilibi_tenancy::PartyProofs>,
    pub display: Arc<DisplayPolicy>,
    pub locales: Arc<Locales>,
}

fn render(template: impl Template) -> Result<Html> {
    Html::render(&template).map_err(|_| Error::Internal)
}

/// An area's name, linked to where it is set up unless the person may not
/// read it.
#[derive(Template)]
#[template(
    source = r#"{% if linked %}<a id="setup-{{ id }}-link" href="{{ path }}" data-record-link class="text-link underline">{{ name }}</a>{% else %}<span>{{ name }}</span>{% endif %}"#,
    ext = "html"
)]
struct AreaName<'a> {
    id: &'a str,
    name: &'a str,
    path: &'a str,
    linked: bool,
}

/// One area, as the contract answers it.
#[derive(Deserialize)]
struct SetupArea {
    id: String,
    name: String,
    state: SetupState,
    optional: bool,
    summary: String,
    path: String,
}

struct Setup {
    pages: Pages,
    columns: HashMap<&'static str, ListColumns>,
    details: bool,
    flash: Option<(StatusKind, String)>,
}

struct Line(String);

#[derive(Template)]
#[template(
    source = r#"<div class="space-y-4">{{ body|safe }}</div>"#,
    ext = "html"
)]
struct Stack {
    body: Html,
}

#[derive(Template)]
#[template(
    source = r#"<div class="grid gap-3 sm:grid-cols-3">{{ body|safe }}</div>"#,
    ext = "html"
)]
struct WorkGrid {
    body: Html,
}

impl Setup {
    fn badge(area: &SetupArea) -> Result<Html> {
        render(match (area.state, area.optional) {
            (SetupState::SetUp, _) => Badge::status(BadgeKind::Success, "Set up"),
            (SetupState::NotSetUp, true) => Badge::status(BadgeKind::Neutral, "Not set up"),
            (SetupState::NotSetUp, false) => Badge::status(BadgeKind::Warning, "Not set up"),
            (SetupState::Incomplete, _) => Badge::status(BadgeKind::Warning, "Incomplete"),
            (SetupState::NoAccess, _) => Badge::status(BadgeKind::Neutral, "No access"),
            (SetupState::Unavailable, _) => Badge::status(BadgeKind::Neutral, "Could not be read"),
            (SetupState::NotTracked, true) => Badge::status(BadgeKind::Neutral, "Optional"),
            (SetupState::NotTracked, false) => return Ok(Html::EMPTY),
        })
    }

    fn table(
        &mut self,
        group: &'static str,
        heading: &str,
        description: &str,
        areas: &[SetupArea],
    ) -> Result<Html> {
        if areas.is_empty() {
            return Ok(Html::EMPTY);
        }
        if !self.columns.contains_key(group) {
            self.columns.insert(
                group,
                ListColumns::mount(
                    group,
                    vec![
                        BuiltinColumn::new("area", "Area"),
                        BuiltinColumn::new("status", "Status"),
                        BuiltinColumn::new("detail", "Details"),
                    ],
                )
                .map_err(|_| Error::Internal)?,
            );
        }
        let columns = self.columns.get_mut(group).ok_or(Error::Internal)?;
        let lines: Vec<Line> = areas.iter().map(|a| Line(a.id.clone())).collect();
        columns.load(&lines, |line| line.0.clone());
        let mut rows = Vec::new();
        for area in areas {
            let linked = !matches!(area.state, SetupState::NoAccess);
            let mut row = FlexRow::new(area.id.clone())
                .slot(
                    "area",
                    render(AreaName {
                        id: &area.id,
                        name: &area.name,
                        path: &area.path,
                        linked,
                    })?,
                )
                .slot("status", Self::badge(area)?)
                .slot("detail", {
                    let mut detail = Html::text(&area.summary);
                    if area.id == "accountant-access" {
                        detail.push(&render(Button {
                            id: "setup-invite-accountant",
                            href: "/users/invite",
                            body: Html::text("Invite accountant"),
                            ..Button::default()
                        })?);
                    } else if area.id == "book"
                        && !matches!(area.state, SetupState::SetUp | SetupState::NoAccess)
                    {
                        let id = format!("setup-{}-open-book", area.id);
                        detail.push(&render(Button {
                            id: &id,
                            href: &area.path,
                            body: Html::text("Open the book"),
                            ..Button::default()
                        })?);
                    } else if area.id == "chart"
                        && matches!(
                            area.state,
                            SetupState::NotSetUp | SetupState::SetUp | SetupState::Incomplete
                        )
                    {
                        for note in bilibi_finance_ledger::chart_load_notes() {
                            if note.href.is_empty() {
                                continue;
                            }
                            detail.push(&Html::text(" "));
                            detail.push(&render(ChartLink {
                                href: note.href,
                                label: note.link,
                            })?);
                        }
                    }
                    detail
                });
            row.dom_id = Some(format!("setup-{}", area.id));
            rows.push(row);
        }
        let table_id = format!("{group}-table");
        let mut table = FlexTable::new(&table_id, columns.flex_columns(), rows)
            .phone_columns(&["area", "status", "detail"]);
        table.caption = "Setup";
        table.framed = false;
        columns.apply_to(&mut table);
        table.empty = Some(TableEmpty::Content(Html::text("Nothing to show.")));
        let heading_id = format!("{group}-heading");
        let mut card = render(SectionHeading {
            id: &heading_id,
            title: heading,
            description,
            class: "p-5 pb-0",
            ..SectionHeading::default()
        })?;
        card.push(&render(table)?);
        render(Card {
            id: &format!("{group}-card"),
            inner_class: "p-0",
            class: "mt-4",
            role: "region",
            labelledby: &heading_id,
            body: card,
            ..Card::default()
        })
    }

    async fn home(&self, db: &mut Db, scope: &Scope, company: i64) -> Result<Html> {
        let client = db.get().await?;
        let locale = self
            .pages
            .locales
            .resolve(&**client, scope, None)
            .await?
            .locale;
        let display = self
            .pages
            .display
            .display(&**client, scope, scope.current_company(), locale)
            .await?;
        let clock = Clock::resolve(&display, None, jiff::Timestamp::now());
        let today = bilibi_datetime::company_today(&**client, scope, scope.current_company())
            .await?
            .to_string();
        let book = self
            .pages
            .contracts
            .read(
                db,
                scope,
                "finance.ledger.book.get",
                &json!({"company_id":company}),
            )
            .await;
        let (units, currency) = match book {
            Ok(value) => (
                value["result"]["book"]["minor_units"]
                    .as_i64()
                    .and_then(MinorUnits::new),
                value["result"]["book"]["currency_code"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            ),
            Err(_) => (None, String::new()),
        };
        let mut body = Html::EMPTY;
        if let Ok(answer) = self
            .pages
            .contracts
            .read(
                db,
                scope,
                "finance.receivables.invoicing.readiness",
                &json!({"company_id": company}),
            )
            .await
        {
            if let Ok(readiness) = serde_json::from_value::<
                bilibi_finance_receivables::InvoicingReadiness,
            >(answer["result"].clone())
            {
                if let Some(step) = readiness.items.iter().find(|step| {
                    step.status == bilibi_finance_receivables::ReadinessStatus::Missing
                }) {
                    body.push(&render(Card {
                        id: "home-invoice-setup",
                        title: "Invoice setup",
                        body: render(Button {
                            href: "/finance/receivables/invoices",
                            body: Html::text(&step.title),
                            ..Button::default()
                        })?,
                        ..Card::default()
                    })?);
                }
            }
        }
        for (id, heading, contract, path, singular, plural) in [
            (
                "home-receivables",
                "Money owed to you",
                "finance.receivables.document.summary",
                "/finance/receivables/invoices",
                "invoice",
                "invoices",
            ),
            (
                "home-payables",
                "Bills to pay",
                "finance.payables.document.summary",
                "/finance/payables/bills",
                "bill",
                "bills",
            ),
        ] {
            let answer = self
                .pages
                .contracts
                .read(
                    db,
                    scope,
                    contract,
                    &json!({"company_id":company,"as_of":today}),
                )
                .await;
            let Ok(answer) = answer else { continue };
            let Ok(summary) = serde_json::from_value::<OwedSummary>(answer["result"].clone())
            else {
                continue;
            };
            let amount = |tally: &Tally| {
                format!(
                    "{} {}",
                    Money::display_decimal(tally.amount, units),
                    currency
                )
                .trim()
                .to_owned()
            };
            let mut section = render(SectionHeading {
                id: &format!("{id}-heading"),
                title: heading,
                ..SectionHeading::default()
            })?;
            section.push(&OwedSummary::strips(
                id,
                vec![
                    OwedFigure {
                        title: "Awaiting payment",
                        detail: OwedSummary::counted(
                            summary.awaiting_payment.count,
                            singular,
                            plural,
                        ),
                        amount: amount(&summary.awaiting_payment),
                        href: format!("{path}?status=unpaid"),
                    },
                    OwedFigure {
                        title: "Overdue",
                        detail: summary.overdue_detail(singular, plural),
                        amount: amount(&summary.overdue),
                        href: format!("{path}?status=overdue"),
                    },
                ],
            )?);
            body.push(&section);
        }
        if let Ok(answer) = self
            .pages
            .contracts
            .read(
                db,
                scope,
                "finance.reports.home.get",
                &json!({"company_id":company,"as_of":today,"timezone":clock.timezone}),
            )
            .await
        {
            let data = &answer["result"];
            let mut work = Html::EMPTY;
            if let Some(banks) = data["bank_accounts"].as_array() {
                for bank in banks {
                    let id = bank["bank_account_id"].as_i64().unwrap_or_default();
                    let count = bank["count"].as_i64().unwrap_or_default();
                    let name = bank["name"].as_str().unwrap_or_default();
                    let href = format!("/finance/reconciliation/accounts/{id}/matching");
                    let label = if count == 1 {
                        "statement line to match"
                    } else {
                        "statement lines to match"
                    };
                    work.push(&render(StatStrip {
                        id: &format!("home-bank-{id}"),
                        title: name,
                        href: &href,
                        items: vec![StatItem::number(label, count.to_string())],
                    })?);
                }
            }
            if let Some(count) = data["journal_approvals"]
                .as_i64()
                .filter(|count| *count > 0)
            {
                work.push(&render(StatStrip {
                    id: "home-journals",
                    title: "Journals waiting for approval",
                    href: "/finance/ledger/journals?status=submitted",
                    items: vec![StatItem::number("journals", count.to_string())],
                })?);
            }
            if let Some(count) = data["payment_approvals"]
                .as_i64()
                .filter(|count| *count > 0)
            {
                work.push(&render(StatStrip {
                    id: "home-approvals",
                    title: "Payments waiting for approval",
                    href: "/finance/payables/payments?status=submitted",
                    items: vec![StatItem::number("payment requests", count.to_string())],
                })?);
            }
            let failed = &data["failed_einvoices"];
            let environment = failed["environment"].as_str().unwrap_or_default();
            for (status, title) in [
                ("refused", "E-invoices refused"),
                ("invalid", "E-invoices invalid"),
            ] {
                let Some(count) = failed[status].as_u64().filter(|count| *count > 0) else {
                    continue;
                };
                let href = format!(
                    "/finance/einvoice/documents?status={status}&environment={environment}&attention=needs_action"
                );
                work.push(&render(StatStrip {
                    id: &format!("home-einvoice-{status}"),
                    title,
                    href: &href,
                    items: vec![StatItem::number("e-invoices", count.to_string())],
                })?);
            }
            if let Some(periods) = data["due_periods"].as_array() {
                for period in periods {
                    let start = period["period_start"].as_str().unwrap_or_default();
                    let due = bilibi_finance_ledger::dates::display_text(
                        period["due_date"].as_str().unwrap_or_default(),
                    );
                    let end = period["period_end"].as_str().unwrap_or_default();
                    let period_name = if start
                        .parse::<jiff::civil::Date>()
                        .is_ok_and(|date| date.day() != 1)
                    {
                        format!(
                            "{} to {}",
                            bilibi_finance_ledger::dates::display_text(start),
                            bilibi_finance_ledger::dates::display_text(end)
                        )
                    } else {
                        bilibi_finance_ledger::dates::months_text(start, end)
                    };
                    let href = period["return_id"].as_i64().map_or_else(
                        || format!("/finance/sst#period-{start}"),
                        |id| format!("/finance/sst/returns/{id}"),
                    );
                    work.push(&render(StatStrip {
                        id: &format!("home-return-{start}"),
                        title: "SST return due",
                        href: &href,
                        items: vec![StatItem::number(period_name, format!("Due {due}"))],
                    })?);
                }
            }
            if !work.to_string().is_empty() {
                body.push(&render(SectionHeading {
                    id: "home-work-heading",
                    title: "Work to do",
                    ..SectionHeading::default()
                })?);
                body.push(&render(WorkGrid { body: work })?);
            }
        }
        body.push(&render(Card {
            id: "home-assistant",
            title: "Ask your AI assistant",
            body: Html::text("Your assistant can help prepare Finance work for you to review."),
            ..Card::default()
        })?);
        Ok(body)
    }

    async fn view(&mut self, db: &mut Db, scope: &Scope) -> Result<LiveBody> {
        let mut body = Html::EMPTY;
        let mut subtitle = String::new();
        let mut is_home = false;
        let mut complete = false;
        match scope.current_company() {
            None => body.push(&render(
                EmptyState::missing(
                    "No current company",
                    "Choose a current company in the top bar to see its setup.",
                )
                .id("setup-no-company"),
            )?),
            Some(company) => {
                let client = db.get().await?;
                subtitle = self
                    .pages
                    .parties
                    .organisation_name(&**client, scope, company)
                    .await?
                    .map(|c| c.name)
                    .unwrap_or_else(|| "Company unavailable".into());
                match self
                    .pages
                    .contracts
                    .read(
                        db,
                        scope,
                        "finance.reports.setup.get",
                        &json!({"company_id": company.get()}),
                    )
                    .await
                {
                    Ok(value) => {
                        let areas: Vec<SetupArea> =
                            serde_json::from_value(value["result"]["areas"].clone())
                                .unwrap_or_default();
                        let result = &value["result"];
                        if let Some(notice) =
                            serde_json::from_value::<Option<bilibi_finance_ledger::NextYearNotice>>(
                                result["next_fiscal_year"].clone(),
                            )
                            .ok()
                            .flatten()
                        {
                            body.push(&notice.render("setup-next-year", None)?);
                        }
                        complete = result["required_total"].as_u64().is_some_and(|total| {
                            total > 0 && result["required_set_up"].as_u64() == Some(total)
                        });
                        if complete && !self.details {
                            is_home = true;
                            body.push(&self.home(db, scope, company.get()).await?);
                        } else {
                            let summary = match (
                                result["required_set_up"].as_u64(),
                                result["required_total"].as_u64(),
                            ) {
                                (Some(done), Some(total)) => {
                                    if done == total {
                                        "Setup is complete.".to_owned()
                                    } else {
                                        format!("{done} of {total} steps complete.")
                                    }
                                }
                                _ => "Some steps are unavailable.".to_owned(),
                            };
                            let (optional, required): (Vec<SetupArea>, Vec<SetupArea>) =
                                areas.into_iter().partition(|a| a.optional);
                            body.push(&self.table(
                                "setup-required",
                                if complete {
                                    "Needed to start work"
                                } else {
                                    "Start here"
                                },
                                &summary,
                                &required,
                            )?);
                            body.push(&self.table(
                                "setup-optional",
                                "Optional steps",
                                "",
                                &optional,
                            )?);
                        }
                    }
                    Err(ContractError::Forbidden | ContractError::Backend(Error::Forbidden)) => {
                        body.push(&render(
                            EmptyState::forbidden("view the Finance setup").id("setup-forbidden"),
                        )?)
                    }
                    Err(ContractError::Backend(
                        error @ (Error::Unauthorized | Error::StepUpRequired { .. }),
                    )) => return Err(error),
                    Err(_) => body.push(&render(
                        EmptyState::missing(
                            "This could not be shown",
                            "Reload the page. If it keeps failing, ask your administrator.",
                        )
                        .id("setup-failed"),
                    )?),
                }
            }
        }
        let title = if is_home {
            "Finance home"
        } else {
            "Finance setup"
        };
        let actions = if is_home {
            render(Button {
                id: "home-setup",
                href: "/finance/setup/details",
                body: Html::text("Finance setup"),
                ..Button::default()
            })?
        } else if self.details && complete {
            render(Button {
                id: "setup-home",
                href: "/finance/setup",
                body: Html::text("Finance home"),
                ..Button::default()
            })?
        } else {
            Html::EMPTY
        };
        let mut page = render(Header {
            title: Html::text(title),
            actions,
            subtitle: &subtitle,
            title_actions: bilibi_ui::Html::EMPTY,
        })?;
        page.push(&render(Stack { body })?);
        let mut flash = NO_FLASH;
        if let Some((kind, message)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = message,
                StatusKind::Info => flash.info = message,
                StatusKind::Warning => flash.warning = message,
                StatusKind::Error => flash.error = message,
            }
        }
        let mut html = render(FlashGroup {
            id: "flash-group",
            flash,
        })?;
        html.push(&render(bilibi_ui::Page {
            id: "setup",
            variant: PageVariant::Detail,
            body: page,
            ..bilibi_ui::Page::default()
        })?);
        Ok(LiveBody {
            html: html.to_string(),
            ..LiveBody::default()
        })
    }
}

impl LiveState<Scope, Error> for Setup {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut notice = None;
            if let LiveInput::Event(value) = r.input {
                match value.get("type").and_then(Value::as_str) {
                    Some("grid") => {
                        for columns in self.columns.values_mut() {
                            columns.handle(
                                &params::string_values_checked(value, params::FIELD_LIMIT)
                                    .map_err(bilibi_database::Error::refused)?,
                            );
                        }
                    }
                    Some(bilibi_finance_ledger::OPEN_NEXT_YEAR_EVENT) => {
                        let outcome = bilibi_finance_ledger::open_next_year(
                            &self.pages.contracts,
                            r.db,
                            r.scope,
                            r.credential,
                            PAGES,
                            value,
                        )
                        .await?;
                        self.flash = Some(outcome.clone());
                        notice = Some(outcome);
                    }
                    Some("clear-flash") => {
                        if self
                            .flash
                            .as_ref()
                            .is_some_and(|(kind, _)| value["key"].as_str() == Some(kind.name()))
                        {
                            self.flash = None;
                        }
                    }
                    _ => return Err(Error::Invalid),
                }
            }
            let mut body = self.view(r.db, r.scope).await?;
            body.notice = notice;
            Ok(body)
        })
    }
}

impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "dashboard_setup" => None,
            "details" => Some("Finance setup"),
            _ => Some("Finance home"),
        }
    }

    fn render<'a>(&'a self, r: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let scope = r.scope.ok_or(Error::Unauthorized)?;
            if r.operation == "dashboard_setup" {
                let mut panel = DashboardSetup::new(self.clone(), &r)?;
                let body = panel
                    .update(LiveRequest {
                        db: r.db,
                        scope,
                        credential: "",
                        input: LiveInput::Refresh,
                    })
                    .await?;
                return Ok(PageBody {
                    html: body.html,
                    live: true,
                    title: None,
                });
            }
            let mut state = Setup {
                pages: self.clone(),
                columns: HashMap::new(),
                details: r.operation == "details",
                flash: None,
            };
            let body = state
                .update(LiveRequest {
                    db: r.db,
                    scope,
                    credential: "",
                    input: LiveInput::Refresh,
                })
                .await?;
            Ok(PageBody {
                html: body.html,
                live: true,
                title: None,
            })
        })
    }

    fn mount<'a>(&'a self, r: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            if r.operation == "dashboard_setup" {
                return Ok(Some(Box::new(DashboardSetup::new(self.clone(), &r)?)
                    as Box<dyn LiveState<Scope, Error>>));
            }
            Ok(Some(Box::new(Setup {
                pages: self.clone(),
                columns: HashMap::new(),
                details: r.operation == "details",
                flash: None,
            }) as Box<dyn LiveState<Scope, Error>>))
        })
    }
}

#[derive(Template)]
#[template(
    source = r#"<div id="{{ id }}" data-target="{{ id }}">{{ body }}</div>"#,
    ext = "html"
)]
struct DashboardShell<'a> {
    id: &'a str,
    body: Html,
}

struct DashboardSetup {
    pages: Pages,
    args: PanelArgs,
    cache: PanelCache,
}

impl DashboardSetup {
    fn new(pages: Pages, request: &PageRequest<'_, Scope>) -> Result<Self> {
        Ok(Self {
            pages,
            args: PanelArgs::from_request(request)?,
            cache: PanelCache::default(),
        })
    }
}

impl LiveState<Scope, Error> for DashboardSetup {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            if !matches!(r.input, LiveInput::Refresh) {
                return Err(Error::Invalid);
            }
            if let Some(html) = self.cache.fresh(&self.args) {
                return Ok(LiveBody {
                    html: html.to_owned(),
                    ..LiveBody::default()
                });
            }
            let id = self.args.id();
            let Some(company) = r.scope.current_company() else {
                let html = render(DashboardShell {
                    id: &id,
                    body: Html::EMPTY,
                })?
                .to_string();
                return Ok(LiveBody {
                    html: self.cache.store(html),
                    rows: 0,
                    ..LiveBody::default()
                });
            };
            let result = match self
                .pages
                .contracts
                .read(
                    r.db,
                    r.scope,
                    "finance.reports.setup.get",
                    &json!({"company_id": company.get()}),
                )
                .await
            {
                Ok(value) => value,
                Err(_) => {
                    let html = render(DashboardShell {
                        id: &id,
                        body: Html::EMPTY,
                    })?
                    .to_string();
                    return Ok(LiveBody {
                        html: self.cache.store(html),
                        rows: 0,
                        ..LiveBody::default()
                    });
                }
            };
            let result = &result["result"];
            let done = result["required_set_up"].as_u64().unwrap_or(0);
            let total = result["required_total"].as_u64().unwrap_or(0);
            if total == 0 || done >= total {
                let html = render(DashboardShell {
                    id: &id,
                    body: Html::EMPTY,
                })?
                .to_string();
                return Ok(LiveBody {
                    html: self.cache.store(html),
                    rows: 0,
                    ..LiveBody::default()
                });
            }
            let areas: Vec<SetupArea> =
                serde_json::from_value(result["areas"].clone()).unwrap_or_default();
            let next = areas.iter().find(|area| {
                !area.optional && !matches!(area.state, SetupState::SetUp | SetupState::NoAccess)
            });
            let company_name = {
                let client = r.db.get().await?;
                self.pages
                    .parties
                    .organisation_name(&**client, r.scope, company)
                    .await?
                    .map(|c| c.name)
            };
            let description = match company_name {
                Some(name) => format!("{done} of {total} steps complete in {name}."),
                None => format!("{done} of {total} steps complete."),
            };
            let mut actions = Html::EMPTY;
            if !self.args.editing {
                if let Some(area) = next {
                    let label = match area.id.as_str() {
                        "book" => "Open the book",
                        "chart" => "Choose chart of accounts",
                        "fiscal-years" => "Open fiscal year",
                        _ => "Continue setup",
                    };
                    actions.push(&render(Button {
                        id: "dashboard-finance-setup-next",
                        href: &area.path,
                        variant: ButtonVariant::Primary,
                        body: Html::text(label),
                        ..Button::default()
                    })?);
                }
                actions.push(&render(Button {
                    id: "dashboard-finance-setup-all",
                    href: "/finance/setup/details",
                    body: Html::text("View steps"),
                    ..Button::default()
                })?);
            }
            let card_body = render(SectionHeading {
                id: "dashboard-finance-setup-heading",
                title: "Finance setup",
                description: &description,
                actions,
                ..SectionHeading::default()
            })?;
            let card = render(Card {
                id: "dashboard-finance-setup-card",
                role: "region",
                labelledby: "dashboard-finance-setup-heading",
                body: card_body,
                ..Card::default()
            })?;
            let html = render(DashboardShell {
                id: &id,
                body: card,
            })?
            .to_string();
            Ok(LiveBody {
                html: self.cache.store(html),
                rows: 1,
                ..LiveBody::default()
            })
        })
    }
}
