//! The ledger's pages. Bilimbi's ledger has no pages (`web: nil`), so these are
//! this port's own: each reads through the ledger's read contracts and writes
//! through its write contracts, the same ones agents call over `/api/v1` and
//! `/mcp` (ADR 01, `PageContracts`). A page never calls the `Ledger` facade for
//! something a contract covers.
mod account;
mod accounts;
mod book;
mod books;
mod contra;
mod contracts;
mod contras;
mod dimensions;
mod entry;
mod exchange_rates;
mod group;
mod history;
mod inventory_postings;
mod journal;
mod journal_period;
mod journals;
mod line_table;
mod opening;
mod trial;
mod view;
mod widgets;
mod years;

pub(crate) use contracts::*;
pub(crate) use widgets::*;

use crate::{MANAGE_ACCOUNTS, MANAGE_PERIODS, MODULE, VIEW};
use bilibi_agent_api::page::PageContracts;
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayPolicy;
use bilibi_locale::Locales;
use bilibi_module_registry::{
    contributions::{Access, Method, PageWrites, Pending, Route, PAGE_WRITES, ROUTES},
    Contribution, Provenance,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveState, MountFuture, Page, PageBody, PageFuture, PageRequest},
    Alert, EmptyState, FlashGroup, FlashMap, Html, StatusKind, NO_FLASH,
};
use serde_json::Value;
use std::sync::Arc;

pub(crate) const PAGES: &str = "finance/ledger.pages";

/// The menu group Reports opened for the bookkeeper's everyday pages.
const GROUP: &str = "finance.group.bookkeeping";

/// Finance page identity, most specific first: tax, invoice, receivables,
/// payables, assets, then money.
/// The glyphs are vendored in the Platform (`apps/base/ui/assets/vendor/product-icons/`).
const ICON_MONEY: &str = "gmdi-money-r";

#[derive(Clone)]
pub(crate) struct Pages {
    pub contracts: Arc<PageContracts>,
    pub display: Arc<DisplayPolicy>,
    pub locales: Arc<Locales>,
    pub parties: Arc<bilibi_tenancy::PartyProofs>,
    pub directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
    pub records: Arc<bilibi_records::Records>,
}

pub(crate) const CONTRA_TARGET: &str = "ledger.contra";

bilibi_records::drop_target!(
    "finance/ledger",
    bilibi_records::DropTarget {
        id: CONTRA_TARGET,
        service: PAGES,
        contract: "finance.ledger.contra.post",
        capability: crate::POST_ENTRIES,
        path: "/finance/ledger/contras",
        label: "Contra settlement",
        accepts: &["company", "person"],
        max: 1,
    }
);

macro_rules! route {
    ($key:literal, $path:literal, $operation:literal) => { route!($key, $path, $operation, bilibi_module_registry::contributions::CompanyScope::Company); };
    ($key:literal, $path:literal, $operation:literal, $coverage:expr) => {
        inventory::submit! { Contribution::new(ROUTES, $key,
        Provenance { module: MODULE, source: file!(), line: line!() }, &Route { company_scope: $coverage,
            method: Method::Get, path: $path, service: PAGES,
            operation: $operation, access: Access::Capability(VIEW), framed: true,
        }) }
    };
}
route!(
    "finance/ledger.book",
    "/finance/ledger/books/{id}",
    "book",
    bilibi_module_registry::contributions::CompanyScope::Tenant
);
route!(
    "finance/ledger.books",
    "/finance/ledger/books",
    "books",
    bilibi_module_registry::contributions::CompanyScope::Tenant
);
route!(
    "finance/ledger.accounts",
    "/finance/ledger/accounts",
    "accounts",
    bilibi_module_registry::contributions::CompanyScope::Tenant
);
route!(
    "finance/ledger.account",
    "/finance/ledger/accounts/{id}",
    "account"
);
route!(
    "finance/ledger.group",
    "/finance/ledger/account-groups/{id}",
    "group"
);
route!(
    "finance/ledger.journals",
    "/finance/ledger/journals",
    "journals"
);
route!(
    "finance/ledger.journal",
    "/finance/ledger/journals/{id}",
    "journal"
);
route!(
    "finance/ledger.years",
    "/finance/ledger/fiscal-years",
    "years",
    bilibi_module_registry::contributions::CompanyScope::Tenant
);
route!(
    "finance/ledger.opening-balances",
    "/finance/ledger/opening-balances",
    "opening"
);
route!(
    "finance/ledger.trial-balance",
    "/finance/ledger/trial-balance",
    "trial"
);
route!(
    "finance/ledger.exchange-rates",
    "/finance/ledger/exchange-rates",
    "exchange_rates"
);
route!(
    "finance/ledger.dimensions",
    "/finance/ledger/dimensions",
    "dimensions"
);
route!(
    "finance/ledger.dimension",
    "/finance/ledger/dimensions/{id}",
    "dimension"
);
route!(
    "finance/ledger.inventory",
    "/finance/ledger/inventory",
    "inventory"
);
route!(
    "finance/ledger.inventory_batch",
    "/finance/ledger/inventory/batches/{id}",
    "inventory_batch"
);
route!(
    "finance/ledger.contras",
    "/finance/ledger/contras",
    "contras"
);
route!(
    "finance/ledger.contra",
    "/finance/ledger/contras/{id}",
    "contra"
);

macro_rules! menu {
    ($id:literal, $label:literal, $path:literal, $order:literal) => {
        menu!(
            $id,
            $label,
            $path,
            $order,
            bilibi_module_registry::contributions::CompanyScope::Company
        );
    };
    ($id:literal, $label:literal, $path:literal, $order:literal, $coverage:expr) => {
        bilibi_menu::contribute!(
            "finance/ledger",
            bilibi_menu::MenuItem {
                company_scope: $coverage,
                ..bilibi_menu::MenuItem::page($id, $label, $path)
            }
            .under(GROUP)
            .icon(ICON_MONEY)
            .requires(bilibi_menu::Requirement::Capability(VIEW))
            .order($order)
        );
    };
}
menu!(
    "finance.ledger.accounts",
    "Chart of accounts",
    "/finance/ledger/accounts",
    5,
    bilibi_module_registry::contributions::CompanyScope::Tenant
);
menu!(
    "finance.ledger.journals",
    "Journals",
    "/finance/ledger/journals",
    8
);
menu!(
    "finance.ledger.years",
    "Fiscal years",
    "/finance/ledger/fiscal-years",
    9,
    bilibi_module_registry::contributions::CompanyScope::Tenant
);
menu!(
    "finance.ledger.trial-balance",
    "Trial balance",
    "/finance/ledger/trial-balance",
    10
);
menu!(
    "finance.ledger.contras",
    "Contra settlements",
    "/finance/ledger/contras",
    11
);
menu!(
    "finance.ledger.books",
    "Company books",
    "/finance/ledger/books",
    13,
    bilibi_module_registry::contributions::CompanyScope::Tenant
);
menu!(
    "finance.ledger.exchange-rates",
    "Exchange rates",
    "/finance/ledger/exchange-rates",
    14
);
menu!(
    "finance.ledger.dimensions",
    "Analytical dimensions",
    "/finance/ledger/dimensions",
    15
);
menu!(
    "finance.ledger.inventory",
    "Inventory postings",
    "/finance/ledger/inventory",
    16
);

// Every write these pages make is a ledger contract (ADR 01).
inventory::submit! { Contribution::new(PAGE_WRITES, PAGES, Provenance { module: MODULE, source: file!(), line: line!() }, &PageWrites {
    service: PAGES,
    contracts: &[
        ("review_publication", "finance.ledger.chart_template.save"),
        ("commit_publication", "finance.ledger.chart_template.save"),
        ("review_publication", "finance.ledger.chart_template.propose"),
        ("commit_publication", "finance.ledger.chart_template.propose"),
        ("review_open", "finance.ledger.book.open"),
        ("open_book", "finance.ledger.book.open"),
        ("turn_on", "finance.ledger.controlled_bookkeeping.set"),
        ("turn_off", "finance.ledger.controlled_bookkeeping.set"),
        ("change_separation", "finance.ledger.duty_separation.set"),
        ("change_people", "finance.ledger.duty_separation.set"),
        ("create", "finance.ledger.account.create"),
        ("save_field", "finance.ledger.account.update"),
        ("ask_deactivate", "finance.ledger.account.update"),
        ("ask_designate", "finance.ledger.account.update"),
        ("deactivate", "finance.ledger.account.update"),
        ("designate", "finance.ledger.account.update"),
        ("activate", "finance.ledger.account.update"),
        ("ask_template", "finance.ledger.chart_template.apply"),
        ("choose_sections", "finance.ledger.chart_template.apply"),
        ("apply_template", "finance.ledger.chart_template.apply"),
        ("create_group", "finance.ledger.account_group.create"),
        ("save_group_field", "finance.ledger.account_group.update"),
        ("reverse", "finance.ledger.entry.reverse"),
        ("record_late_review", "finance.ledger.entry.review_late"),
        ("preview_opening", "finance.ledger.opening_balances.submit"),
        ("submit_opening", "finance.ledger.opening_balances.submit"),
        ("stage_opening", "finance.ledger.opening_balances.stage"),
        ("review_staged", "finance.ledger.opening_balances.submit_staged"),
        ("submit_opening", "finance.ledger.opening_balances.submit_staged"),
        ("review_discard", "finance.ledger.opening_balances.discard"),
        ("discard_staged", "finance.ledger.opening_balances.discard"),
        ("submit_journal", "finance.ledger.journal.submit"),
        ("ask_approve", "finance.ledger.journal.approve"),
        ("approve", "finance.ledger.journal.approve"),
        ("reject", "finance.ledger.journal.reject"),
        ("withdraw", "finance.ledger.journal.withdraw"),
        ("replace_journal", "finance.ledger.journal.replace"),
        ("open_year", "finance.ledger.fiscal_year.open"),
        (crate::OPEN_NEXT_YEAR_EVENT, "finance.ledger.fiscal_year.open"),
        ("choose", "finance.ledger.period.close"),
        ("choose", "finance.ledger.period.lock"),
        ("choose", "finance.ledger.fiscal_year.close"),
        ("choose", "finance.ledger.fiscal_year.lock"),
        ("do_confirm", "finance.ledger.period.close"),
        ("do_confirm", "finance.ledger.period.lock"),
        ("do_confirm", "finance.ledger.fiscal_year.close"),
        ("do_confirm", "finance.ledger.fiscal_year.lock"),
        ("do_reopen", "finance.ledger.period.reopen"),
        ("do_reopen", "finance.ledger.fiscal_year.reopen"),
        ("create_rate_type", "finance.ledger.exchange_rate.type.create"),
        ("save_type_field", "finance.ledger.exchange_rate.type.update"),
        ("toggle_type", "finance.ledger.exchange_rate.type.update"),
        ("record_rate", "finance.ledger.exchange_rate.record"),
        ("supersede_rate", "finance.ledger.exchange_rate.supersede"),
        ("sync_rates", "finance.ledger.exchange_rate.feed.sync"),
        ("create_dimension", "finance.ledger.dimension.create"),
        ("save_dimension_field", "finance.ledger.dimension.update"),
        ("toggle_dimension", "finance.ledger.dimension.update"),
        ("create_dimension_value", "finance.ledger.dimension.value.create"),
        ("save_dimension_value_field", "finance.ledger.dimension.value.update"),
        ("toggle_dimension_value", "finance.ledger.dimension.value.update"),
        ("preview_contra", "finance.ledger.contra.post"),
        ("post_contra", "finance.ledger.contra.post"),
        ("preview_reverse_contra", "finance.ledger.contra.reverse"),
        ("reverse_contra", "finance.ledger.contra.reverse"),
        ("create_dimension_rule", "finance.ledger.dimension.rule.create"),
        ("update_dimension_rule", "finance.ledger.dimension.rule.update"),
        ("delete_dimension_rule", "finance.ledger.dimension.rule.delete"),
        ("open_post", "finance.ledger.inventory.post"),
        ("confirm_post", "finance.ledger.inventory.post"),
        ("save_mapping", "finance.ledger.inventory.mapping.set"),
        ("inline_mapping", "finance.ledger.inventory.mapping.set"),
        ("ask_remove", "finance.ledger.inventory.mapping.remove"),
        ("confirm_remove", "finance.ledger.inventory.mapping.remove"),
    ],
    pending: Pending::None,
}) }

/// The write capability each event needs, so a control the reader may not use
/// is not drawn (Bilimbi hides it; it does not explain).
pub(crate) fn capability_for(event: &str) -> &'static str {
    match event {
        "create_account" => MANAGE_ACCOUNTS,
        "reopen_period" | "reopen_year" => crate::REOPEN_PERIODS,
        "lock_period" | "lock_year" => crate::LOCK_PERIODS,
        _ => MANAGE_PERIODS,
    }
}

/// The page-wide message (one at a time) that every page here shows in the
/// corner, dismissed by the shared `clear-flash` event.
#[derive(Default)]
pub(crate) struct Flash {
    shown: Option<(StatusKind, String)>,
    notice: Option<(StatusKind, String)>,
}
impl Flash {
    pub(crate) fn set(&mut self, (kind, text): (StatusKind, String)) {
        self.notice = Some((kind, text.clone()));
        self.shown = Some((kind, text));
    }
    pub(crate) fn success(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.notice = Some((StatusKind::Success, text.clone()));
        self.shown = Some((StatusKind::Success, text));
    }
    pub(crate) fn error(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.notice = Some((StatusKind::Error, text.clone()));
        self.shown = Some((StatusKind::Error, text));
    }
    pub(crate) fn take_redirect(&mut self) -> Option<(StatusKind, String)> {
        self.notice = None;
        self.shown.take()
    }
    pub(crate) fn finish(&mut self, mut body: LiveBody) -> LiveBody {
        if body.notice.is_none() && body.redirect.is_none() {
            body.notice = self.notice.take();
        } else {
            self.notice = None;
        }
        body
    }
    /// The browser dismissed one kind; an older success must not clear a
    /// newer refusal.
    pub(crate) fn dismiss(&mut self, payload: &Value) {
        if self
            .shown
            .as_ref()
            .is_some_and(|(kind, _)| payload["key"].as_str() == Some(kind.name()))
        {
            self.shown = None;
        }
    }
    pub(crate) fn map(&self) -> FlashMap<'_> {
        let mut flash = NO_FLASH;
        if let Some((kind, text)) = &self.shown {
            match kind {
                StatusKind::Success => flash.success = text,
                StatusKind::Error => flash.error = text,
                StatusKind::Warning => flash.warning = text,
                StatusKind::Info => flash.info = text,
            }
        }
        flash
    }
}

/// A page of the ledger around its content: the corner message, then the page.
pub(crate) fn shell(
    id: &str,
    variant: bilibi_ui::PageVariant,
    flash: &Flash,
    mut body: Html,
) -> Result<String> {
    if flash.map().error.contains("separation of duties") {
        body.push(&render(bilibi_ui::Button {
            id: "ledger-approval-settings",
            href: "/finance/ledger/books",
            body: Html::text("Company books"),
            ..bilibi_ui::Button::default()
        })?);
    }
    let mut html = render(FlashGroup {
        id: "flash-group",
        flash: flash.map(),
    })?;
    html.push(&render(bilibi_ui::Page {
        id,
        variant,
        body,
        ..bilibi_ui::Page::default()
    })?);
    Ok(html.to_string())
}

/// What a page shows when the person has no company to read.
pub(crate) fn no_company(id: &str) -> Result<Html> {
    render(
        EmptyState::missing(
            "No current company",
            "Choose a current company in the top bar, or ask your administrator for access.",
        )
        .id(id),
    )
}

/// What a page shows when a read was refused.
pub(crate) fn unavailable(id: &str, what: &str, refused: &Read) -> Result<Html> {
    match refused {
        Read::Denied => render(EmptyState::forbidden(format!("view {what}")).id(id)),
        Read::Refused(text) => render(Alert {
            id,
            kind: StatusKind::Error,
            class: "mb-3",
            body: Html::text(text),
        }),
        _ => render(
            EmptyState::missing(
                "This could not be shown",
                "Reload the page. If it keeps failing, ask your administrator.",
            )
            .id(id),
        ),
    }
}

impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        Some(match operation {
            "book" => "Book",
            "books" => "Company books",
            "accounts" => "Chart of accounts",
            "account" => "Account",
            "group" => "Account group",
            "journals" => "Journals",
            "journal" => "Journal",
            "years" => "Fiscal years",
            "trial" => "Trial balance",
            "opening" => "Opening balances",
            "exchange_rates" => "Exchange rates",
            "dimensions" => "Analytical dimensions",
            "dimension" => "Analytical dimension",
            "inventory" => "Inventory postings",
            "inventory_batch" => "Inventory batch",
            "contras" => "Contra settlements",
            "contra" => "Contra settlement",
            _ => return None,
        })
    }

    fn render<'a>(&'a self, r: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let scope = r.scope.ok_or(Error::Unauthorized)?;
            let mut state = self.state(&r)?;
            let body = state
                .update(bilibi_ui::page::LiveRequest {
                    db: r.db,
                    scope,
                    credential: "",
                    input: bilibi_ui::page::LiveInput::Refresh,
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
        Box::pin(async move { Ok(Some(self.state(&r)?)) })
    }
}

impl Pages {
    fn state(&self, r: &PageRequest<'_, Scope>) -> Result<Box<dyn LiveState<Scope, Error>>> {
        let pages = self.clone();
        let company = if matches!(r.operation, "account" | "group") {
            target_company(r.query, r.scope)?
        } else {
            None
        };
        Ok(match r.operation {
            "book" => Box::new(book::Book::new(
                pages,
                id_param(r.path)?,
                book::safe_next(r.query),
            )),
            "books" => Box::new(books::Books::new(pages, r.query, r.framed)?),
            "accounts" => Box::new(accounts::Accounts::new(pages, r.query, r.framed)?),
            "account" => Box::new(account::Account::new(pages, id_param(r.path)?, company)),
            "group" => Box::new(group::Group::new(pages, id_param(r.path)?, company)),
            "journals" => Box::new(journals::Journals::new(pages, r.query, r.framed)?),
            "journal" => {
                let record = r.path.get("id").ok_or(Error::NotFound)?;
                if let Some(entry_id) = record.strip_prefix("entry-") {
                    let id = entry_id
                        .parse::<i64>()
                        .ok()
                        .filter(|id| *id > 0)
                        .ok_or(Error::NotFound)?;
                    let reverse = r.query.get("reverse").map(String::as_str) == Some("1");
                    Box::new(entry::Entry::new(pages, id, reverse))
                } else {
                    Box::new(journal::Journal::new(pages, id_param(r.path)?))
                }
            }
            "years" => Box::new(years::Years::new(pages, r.query)?),
            "trial" => Box::new(trial::Trial::new(pages, r.query)),
            "opening" => Box::new(opening::Opening::new(pages, r.query)?),
            "exchange_rates" => Box::new(exchange_rates::ExchangeRates::new(pages, r.query)?),
            "dimensions" => Box::new(dimensions::Dimensions::new(pages, r.query)?),
            "dimension" => Box::new(dimensions::detail::DimensionDetail::new(
                pages,
                id_param(r.path)?,
            )?),
            "inventory" => Box::new(inventory_postings::InventoryPage::new(pages, r.query)?),
            "inventory_batch" => Box::new(inventory_postings::BatchDetail::new(
                pages,
                id_param(r.path)?,
                r.query,
            )?),
            "contras" => Box::new(contras::Contras::new(pages, r.query)?),
            "contra" => Box::new(contra::ContraPage::new(pages, id_param(r.path)?, r.query)),
            _ => return Err(Error::NotFound),
        })
    }
}

/// An explicit chart drill-through target, or the current company on a direct visit.
fn target_company(
    query: &std::collections::HashMap<String, String>,
    scope: Option<&Scope>,
) -> Result<Option<i64>> {
    match query.get("company") {
        Some(value) => value
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0)
            .map(Some)
            .ok_or(Error::NotFound),
        None => Ok(scope.and_then(Pages::company)),
    }
}
