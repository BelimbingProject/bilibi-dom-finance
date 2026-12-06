//! Bilimbi Finance.Sst.Web at 4abfaf829321f8540581d833752a086b21b45ba9
//! (`web_routes.exs` and the menu of `Contributions`): the Returns, Return and
//! Setup pages, the CSV download and the print page. Pages compose Base UI's
//! components only and call the authorized facade, which asks again.
mod blockers;
mod detail;
mod export;
mod format;
mod mapping;
mod returns;
mod setup;

pub(crate) use export::Downloads;

use crate::{Sst, MODULE, VIEW};
use askama::Template;
use bilibi_agent_api::{
    page::{Call, PageContracts},
    Error as ContractError,
};
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{Clock, DisplayContext, DisplayPolicy, Format, Precision};
use bilibi_finance_ledger::{FieldError, Ledger};
use bilibi_locale::Locales;
use bilibi_module_registry::{
    contributions::{Access, Download, Method, Route, DOWNLOADS, ROUTES},
    Contribution, Provenance,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{MountFuture, Page, PageBody, PageFuture, PageRequest},
    BuiltinColumn, Button, ButtonVariant, EmptyState, FlashMap, FlexRow, FlexTable, Html,
    ListColumns, StatusKind, TableEmpty, NO_FLASH,
};
use std::sync::Arc;

/// The service ids the registry resolves for the routes below.
pub(crate) const PAGES: &str = "finance/sst.pages";
pub(crate) const FILES: &str = "finance/sst.files";
const INDEX: &str = "/finance/sst";
const SETUP: &str = "/finance/sst/setup";

/// Bilimbi `LiveAuthorization`'s denied message.
const DENIED: &str = "You do not have permission to do that.";

#[derive(Clone)]
pub(crate) struct Pages {
    pub sst: Arc<Sst>,
    pub ledger: Arc<Ledger>,
    pub contracts: Arc<PageContracts>,
    pub display: Arc<DisplayPolicy>,
    pub locales: Arc<Locales>,
    pub directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
}

pub(super) enum Written {
    Done(serde_json::Value),
    Invalid {
        fields: Vec<FieldError>,
        rest: Vec<String>,
    },
    Forbidden,
    NotFound,
    Refused(String),
}

fn known_field(field: &str) -> Option<&'static str> {
    Some(match field {
        "sales_tax_number" => "sales_tax_number",
        "service_tax_number" => "service_tax_number",
        "period_months" => "period_months",
        "period_start" => "period_start",
        "service_tax_basis" => "service_tax_basis",
        "reason" => "reason",
        "box" => "box",
        "taxable_amount" => "taxable_amount",
        "tax_amount" => "tax_amount",
        "description" => "description",
        "reference" => "reference",
        _ => return None,
    })
}

pub(super) fn written_message(fields: &[FieldError], rest: &[String]) -> String {
    let mut parts: Vec<String> = fields
        .iter()
        .map(|e| format!("{} {}", e.field.replace('_', " "), e.message))
        .collect();
    parts.extend(rest.iter().cloned());
    if !fields.is_empty() && rest.is_empty() {
        format!("Refused: {}.", parts.join("; "))
    } else if parts.is_empty() {
        "Nothing was changed. Reload the page and try again.".into()
    } else {
        parts.join(" ")
    }
}

// Bilimbi `Contributions.menu`: id, label, icon, parent, route, capability, order.
// Menu group (a bookkeeper's section of the Finance menu); its pages sit under it.
// Tax uses Tabler `receipt-tax` (MIT). Shopify Polaris `polaris-tax-icon` is
// not vendored: its licence only allows apps that interoperate with Shopify.
bilibi_menu::contribute!(
    "finance/sst",
    bilibi_menu::MenuItem::container("finance.group.tax", "Tax")
        .under("finance")
        .icon("tabler-receipt-tax")
        .order(50)
);

bilibi_menu::contribute!(
    "finance/sst",
    bilibi_menu::MenuItem::page("finance.sst", "SST returns", INDEX)
        .company_scoped()
        .icon("tabler-receipt-tax")
        .under("finance.group.tax")
        .requires(bilibi_menu::Requirement::Capability(VIEW))
        .order(1)
);
bilibi_menu::contribute!(
    "finance/sst",
    bilibi_menu::MenuItem::page("finance.sst.setup", "SST settings", SETUP)
        .company_scoped()
        .icon("tabler-receipt-tax")
        .under("finance.group.tax")
        .requires(bilibi_menu::Requirement::Capability(VIEW))
        .order(2)
);

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}
macro_rules! route {
    ($key:literal, $path:expr, $operation:literal) => {
        inventory::submit! { Contribution::new(ROUTES, $key, provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
            method: Method::Get, path: $path, service: PAGES,
            operation: $operation, access: Access::Capability(VIEW), framed: true,
        }) }
    };
}
route!("finance/sst.returns", INDEX, "returns");
route!("finance/sst.setup", SETUP, "setup");
route!("finance/sst.return", "/finance/sst/returns/{id}", "return");
inventory::submit! { Contribution::new(DOWNLOADS, "finance/sst.export", provenance!(), &Download {
    path: "/finance/sst/returns/{id}/export.csv", service: FILES,
    operation: "csv", access: Access::Capability(VIEW),
}) }
inventory::submit! { Contribution::new(DOWNLOADS, "finance/sst.print", provenance!(), &Download {
    path: "/finance/sst/returns/{id}/print", service: FILES,
    operation: "print", access: Access::Capability(VIEW),
}) }

impl Pages {
    async fn allowed(&self, db: &Db, scope: &Scope, capability: &str) -> Result<bool> {
        let c = db.get().await?;
        Ok(bilibi_authz::decide(&**c, scope, capability).await?.allowed)
    }

    pub(super) async fn write(
        &self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &'static str,
        contract: &'static str,
        mut input: serde_json::Value,
    ) -> Result<Written> {
        let Some(company) = company(scope) else {
            return Ok(Written::Forbidden);
        };
        input["company_id"] = serde_json::json!(company);
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract,
        };
        match self.contracts.submit(db, &call, input).await {
            Ok(mut answer) => Ok(Written::Done(answer["result"].take())),
            Err(ContractError::InvalidInput(map)) => {
                let mut fields = Vec::new();
                let mut rest = Vec::new();
                for (key, messages) in map {
                    if let Some(static_key) = known_field(&key) {
                        for message in messages {
                            fields.push(FieldError::new(static_key, message));
                        }
                    } else if key == "base" {
                        rest.extend(messages);
                    } else {
                        let label = key.replace('_', " ");
                        for message in messages {
                            rest.push(format!("{label} {message}"));
                        }
                    }
                }
                Ok(Written::Invalid { fields, rest })
            }
            Err(ContractError::Forbidden | ContractError::Backend(Error::Forbidden)) => {
                Ok(Written::Forbidden)
            }
            Err(ContractError::NotFound | ContractError::Backend(Error::NotFound)) => {
                Ok(Written::NotFound)
            }
            Err(ContractError::Backend(
                error @ (Error::Unauthorized | Error::StepUpRequired { .. }),
            )) => Err(error),
            Err(ContractError::Backend(Error::Internal)) => Err(Error::Internal),
            Err(_) => Ok(Written::Refused(
                "Nothing was changed. Reload the page and try again.".into(),
            )),
        }
    }

    /// The names of the people a page mentions ("Ana Lim", never "user 5").
    async fn people(
        &self,
        db: &Db,
        scope: &Scope,
        ids: impl IntoIterator<Item = Option<i64>>,
    ) -> Result<bilibi_finance_ledger::People> {
        let c = db.get().await?;
        Ok(bilibi_finance_ledger::People::read(&self.directory, &**c, scope, ids).await)
    }

    /// The calendar a due date is counted in: today in the reader's display
    /// zone, as the ledger's and payables' pages read it.
    async fn clock(&self, db: &bilibi_database::Db, scope: &Scope) -> Result<Clock> {
        let display = self.display(db, scope).await?;
        Ok(Clock::resolve(&display, None, jiff::Timestamp::now()))
    }

    async fn display(&self, db: &Db, scope: &Scope) -> Result<DisplayContext> {
        let c = db.get().await?;
        let locale = self.locales.resolve(&**c, scope, None).await?.locale;
        self.display.display(&**c, scope, None, locale).await
    }
}

impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "returns" => Some("SST returns"),
            "setup" => Some("SST settings"),
            "return" => Some("SST return"),
            _ => None,
        }
    }

    fn render<'a>(&'a self, r: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let scope = r.scope.ok_or(Error::Unauthorized)?;
            let (html, title) = match r.operation {
                "returns" => {
                    let mut state = returns::Returns::new(self.clone())?.framed(r.framed);
                    state.reload(r.db, scope).await?;
                    (state.body()?, None)
                }
                "setup" => {
                    let mut state = setup::Setup::new(self.clone())?.requested(r.query);
                    state.reload(r.db, scope).await?;
                    state.reset_registration_form();
                    state.open_requested();
                    (state.body(r.db, scope).await?, None)
                }
                "return" => {
                    let mut state = detail::Return::new(self.clone(), r.path)?;
                    state.reload(r.db, scope).await?;
                    (state.body(r.db, scope).await?, state.title())
                }
                _ => return Err(Error::NotFound),
            };
            Ok(PageBody {
                html,
                live: true,
                title,
            })
        })
    }

    fn mount<'a>(&'a self, r: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            let state: Box<dyn bilibi_ui::page::LiveState<Scope, Error>> = match r.operation {
                "returns" => Box::new(returns::Returns::new(self.clone())?.framed(r.framed)),
                "setup" => Box::new(setup::Setup::new(self.clone())?.requested(r.query)),
                "return" => {
                    let mut state = detail::Return::new(self.clone(), r.path)?;
                    state
                        .subscribe(r.db, r.scope.ok_or(Error::Unauthorized)?)
                        .await;
                    Box::new(state)
                }
                _ => return Err(Error::NotFound),
            };
            Ok(Some(state))
        })
    }
}

/// The session's current company (Bilibi ADR 09); it grants nothing.
fn company(scope: &Scope) -> Option<i64> {
    scope.current_company().map(|id| id.get())
}

fn render(fragment: impl Template) -> Result<Html> {
    Html::render(&fragment).map_err(|_| Error::Internal)
}

/// The one message a page shows, as Bilimbi's `put_flash`.
fn flash(message: &Option<(StatusKind, String)>) -> FlashMap<'_> {
    let mut flash = NO_FLASH;
    if let Some((kind, text)) = message {
        match kind {
            StatusKind::Success => flash.success = text,
            StatusKind::Warning => flash.warning = text,
            StatusKind::Error => flash.error = text,
            StatusKind::Info => flash.info = text,
        }
    }
    flash
}

/// Clears the page's message when the browser dismisses it.
fn clear_flash(message: &mut Option<(StatusKind, String)>, v: &serde_json::Value) {
    if message
        .as_ref()
        .is_some_and(|(kind, _)| v["key"].as_str() == Some(kind.name()))
    {
        *message = None;
    }
}

/// A list's built-in columns (Bilimbi `<.table>` columns), the right-aligned
/// ones named.
fn columns(id: &str, cols: &[(&str, &str)], right: &[&str]) -> Result<ListColumns> {
    ListColumns::mount(
        id,
        cols.iter()
            .map(|(id, label)| {
                let c = BuiltinColumn::new(id, label);
                if right.contains(id) {
                    c.right()
                } else {
                    c
                }
            })
            .collect(),
    )
    .map_err(|_| Error::Internal)
}

/// A FlexTable inside a `p-0` card, raising `event` for its column settings.
fn table(
    columns: &ListColumns,
    event: &str,
    caption: &str,
    rows: Vec<FlexRow>,
    empty: Option<(&str, &str)>,
    actions: bool,
) -> Result<Html> {
    table_with(
        columns,
        event,
        caption,
        rows,
        empty.map(|(title, reason)| EmptyState::missing(title, reason)),
        actions,
    )
}

/// [`table`] with its own empty state, such as one offering the next step.
fn table_with(
    columns: &ListColumns,
    event: &str,
    caption: &str,
    rows: Vec<FlexRow>,
    empty: Option<EmptyState>,
    actions: bool,
) -> Result<Html> {
    let mut table = FlexTable::new(&columns.id, columns.flex_columns(), rows);
    table.event = event;
    table.caption = caption;
    table.framed = false;
    table.zoom = columns.zoom;
    table.suggestions = columns.flex_suggestions();
    table.add_query = &columns.add_query;
    table.actions = actions;
    table.empty = empty.map(TableEmpty::State);
    render(table)
}

/// A dialog's actions: Cancel, then the one primary verb at the end of the
/// row (the shared form starts its action line at the left).
fn dialog_actions(
    form: &str,
    cancel_event: &str,
    verb: &str,
    working: &'static str,
) -> Result<Html> {
    let mut buttons = render(Button {
        id: &format!("{form}-cancel"),
        button_type: "button",
        event: cancel_event,
        body: Html::text("Cancel"),
        ..Button::default()
    })?;
    buttons.push(&render(Button {
        id: &format!("{form}-submit"),
        button_type: "submit",
        variant: ButtonVariant::Primary,
        working,
        body: Html::text(verb),
        ..Button::default()
    })?);
    render(DialogActions { buttons })
}

#[derive(Template)]
#[template(
    source = r#"<div class="flex w-full flex-wrap justify-end gap-2">{{ buttons|safe }}</div>"#,
    ext = "html"
)]
struct DialogActions {
    buttons: Html,
}

/// A header's navigation to a sibling page, as the standard button.
fn nav_button(id: &str, href: &str, text: &str) -> Result<Html> {
    render(Button {
        id,
        href,
        body: Html::text(text),
        ..Button::default()
    })
}

/// Bilimbi `<.datetime precision={:second}>` of an SST stamp
/// (`YYYY-MM-DDTHH:MM:SS.ffffffZ`).
fn time(display: &DisplayContext, id: &str, at: &str) -> Result<Html> {
    let at: jiff::Timestamp = at.parse().map_err(|_| Error::Internal)?;
    let r = display.render(at, Format::DateTime, Precision::Second);
    render(Time {
        element_id: id,
        iso: r.iso,
        text: r.text,
        company: r.company,
        utc: r.utc,
        mode: r.mode.as_str(),
    })
}

#[derive(Template)]
#[template(
    source = r#"<time id="{{ element_id }}" datetime="{{ iso }}" data-format="datetime" data-precision="second" data-mode="{{ mode }}" data-text-company="{{ company }}" data-text-utc="{{ utc }}" data-follow-shell="true" data-hook="DateTime" class="tabular-nums">{{ text }}</time>"#,
    ext = "html"
)]
struct Time<'a> {
    element_id: &'a str,
    iso: String,
    text: String,
    company: String,
    utc: String,
    mode: &'static str,
}

inventory::submit! { bilibi_module_registry::Contribution::new(bilibi_module_registry::contributions::PAGE_WRITES, PAGES, bilibi_module_registry::Provenance { module: MODULE, source: file!(), line: line!() }, &bilibi_module_registry::contributions::PageWrites {
    service: PAGES,
    contracts: &[
        ("register", "finance.sst.registration.set"),
        ("save_mapping", "finance.sst.mapping.set"),
        ("prepare", "finance.sst.return.prepare"),
        ("finalise", "finance.sst.return.finalise"),
        ("submit_reason", "finance.sst.return.discard"),
        ("submit_reason", "finance.sst.return.amend"),
        ("submit_reason", "finance.sst.adjustment.withdraw"),
        ("add_adjustment", "finance.sst.adjustment.add"),
    ],
    pending: bilibi_module_registry::contributions::Pending::None,
}) }
