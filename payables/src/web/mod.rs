//! Bilimbi Finance.Payables.Web at 4abfaf829321f8540581d833752a086b21b45ba9.
//! Pages only compose shared components and call the authorized facade.
mod advance;
mod advances;
mod aged;
mod batch_form;
mod bill;
mod bill_form;
mod bills;
mod credits;
mod downloads;
mod format;
mod fx;
mod opening;
mod payment;
mod payment_batch;
mod payment_dialog;
mod payment_form;
mod payment_panels;
mod payments;
mod setup;
mod vendors;

pub(crate) use downloads::{Downloads, FILES};

use crate::{Payables, MODULE, SUBMIT_PAYMENTS, VIEW};
use askama::Template;
use bilibi_agent_api::{
    page::{Call, PageContracts},
    Error as ContractError,
};
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{Clock, DisplayContext, DisplayPolicy};
use bilibi_finance_ledger::Ledger;
use bilibi_locale::Locales;
use bilibi_module_registry::{
    contributions::{Access, Embed, EmbedContext, Method, Route, EMBEDS, ROUTES},
    Contribution, Provenance,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{MountFuture, Page, PageBody, PageFuture, PageRequest},
    Html,
};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

pub(crate) const PAGES: &str = "finance/payables.pages";
/// The drop target of the Add vendor dialog (`bilibi_records::drop_target!`).
pub(crate) const VENDOR_TARGET: &str = "payables.vendor";

// Companies and contacts dropped on Vendors, or carried by "Add to…", open the
// Add vendor dialog with them chosen; the dialog commits `vendor.create` as it
// does for "Add vendor". The chooser lists many parties at once, so the page
// takes several records per drop.
bilibi_records::drop_target!(
    "finance/payables",
    bilibi_records::DropTarget {
        id: VENDOR_TARGET,
        service: PAGES,
        contract: "finance.payables.vendor.create",
        capability: crate::MANAGE_SETTINGS,
        path: "/finance/payables/vendors",
        label: "Add as supplier",
        accepts: &["company", "person"],
        max: 20,
    }
);
const INDEX: &str = "/finance/payables/bills";
pub(crate) const PAYMENTS: &str = "/finance/payables/payments";
pub(crate) const PAYABLE_CONTRA_URL_PREFIX: &str = "/finance/ledger/contras";
pub(crate) const ADVANCES: &str = "/finance/payables/advances";
const NEW_PAYMENT: &str = "/finance/payables/payments/new";
const AGED: &str = "/finance/payables/aged";
const SETUP: &str = "/finance/payables/setup";

#[derive(Clone)]
pub(crate) struct RecordPanel {
    pub(crate) id: String,
    pub(crate) slot: &'static str,
    pub(crate) embed: &'static str,
    pub(crate) access: Access,
}

pub(crate) fn record_panels() -> bilibi_module_registry::Result<Vec<RecordPanel>> {
    let mut panels = Vec::new();
    for entry in inventory::iter::<Contribution>
        .into_iter()
        .filter(|entry| entry.consumer == EMBEDS)
    {
        let embed = entry.get::<Embed>()?;
        if matches!(
            embed.context,
            EmbedContext::Record {
                kind: "finance/payables.payment"
            }
        ) {
            panels.push(RecordPanel {
                id: format!(
                    "payables-payment-panel-{}",
                    entry.id.replace(['.', '/'], "-")
                ),
                slot: embed.slot,
                embed: entry.id,
                access: embed.access,
            });
        }
    }
    panels.sort_by(|a, b| a.embed.cmp(b.embed));
    Ok(panels)
}

#[derive(Clone)]
pub(crate) struct Pages {
    pub records: Arc<bilibi_records::Records>,
    pub parties: Arc<bilibi_tenancy::PartyProofs>,
    pub payables: Arc<Payables>,
    pub ledger: Arc<Ledger>,
    pub contracts: Arc<PageContracts>,
    pub plans: Arc<bilibi_agent_api::plans::Plans>,
    pub display: Arc<DisplayPolicy>,
    pub locales: Arc<Locales>,
    pub directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
    pub panels: Vec<RecordPanel>,
}

// Menu group (a bookkeeper's section of the Finance menu); its pages sit under it.
bilibi_menu::contribute!(
    "finance/payables",
    bilibi_menu::MenuItem::container("finance.group.payables", "Payables")
        .under("finance")
        .icon("iconoir-send-dollars")
        .order(20)
);

macro_rules! menu {
    ($key:literal, $title:literal, $path:expr, $icon:literal, $order:literal, $capability:expr) => {
        bilibi_menu::contribute!(
            "finance/payables",
            bilibi_menu::MenuItem::page($key, $title, $path)
                .company_scoped()
                .icon($icon)
                .under("finance.group.payables")
                .requires(bilibi_menu::Requirement::Capability($capability))
                .order($order)
        );
    };
}
menu!(
    "finance.payables.bills",
    "Bills",
    INDEX,
    "iconoir-send-dollars",
    1,
    VIEW
);
menu!(
    "finance.payables.payments",
    "Payments",
    PAYMENTS,
    "iconoir-send-dollars",
    2,
    VIEW
);
menu!(
    "finance.payables.aged",
    "Aging",
    AGED,
    "iconoir-send-dollars",
    3,
    VIEW
);
menu!(
    "finance.payables.setup",
    "Payables settings",
    SETUP,
    "iconoir-send-dollars",
    4,
    VIEW
);

macro_rules! route {
    ($key:literal, $path:expr, $operation:literal, $capability:expr) => {
        inventory::submit! { Contribution::new(ROUTES, $key,
        Provenance { module: MODULE, source: file!(), line: line!() }, &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
            method: Method::Get, path: $path, service: PAGES,
            operation: $operation, access: Access::Capability($capability), framed: true,
        }) }
    };
}
route!(
    "finance/payables.vendors",
    "/finance/payables/vendors",
    "vendors",
    VIEW
);
menu!(
    "finance.payables.vendors",
    "Suppliers",
    "/finance/payables/vendors",
    "iconoir-send-dollars",
    0,
    VIEW
);
route!("finance/payables.bills", INDEX, "bills", VIEW);
route!(
    "finance/payables.bill",
    "/finance/payables/bills/{id}",
    "bill",
    VIEW
);
route!("finance/payables.payments", PAYMENTS, "payments", VIEW);
route!(
    "finance/payables.payment-new",
    NEW_PAYMENT,
    "payment_new",
    SUBMIT_PAYMENTS
);
route!(
    "finance/payables.payment",
    "/finance/payables/payments/{id}",
    "payment",
    VIEW
);
route!(
    "finance/payables.advance",
    "/finance/payables/advances/{id}",
    "advance",
    VIEW
);
route!(
    "finance/payables.payment-batch",
    "/finance/payables/payment-batches/{id}",
    "payment_batch",
    VIEW
);
route!("finance/payables.aged", AGED, "aged", VIEW);
route!("finance/payables.setup", SETUP, "setup", VIEW);

/// What a page write came back as. The page words each case for its own
/// action; `Fields` carries the owner's refusals keyed by input path
/// (`lines.0.amount`), and `base` for one that names no field.
pub(super) enum Written {
    Done(Value),
    Fields(BTreeMap<String, Vec<String>>),
    Forbidden,
    Changed,
}

/// The ID of the record a write contract answered with
/// (`{"result": {"record": {...}}}`).
fn record_id(answer: &Value) -> Option<i64> {
    answer["result"]["record"]["id"].as_i64()
}

impl Pages {
    /// The names of the people a page mentions.
    pub(super) async fn people(
        &self,
        db: &Db,
        scope: &Scope,
        ids: impl IntoIterator<Item = Option<i64>>,
    ) -> Result<bilibi_finance_ledger::People> {
        let client = db.get().await?;
        Ok(bilibi_finance_ledger::People::read(&self.directory, &**client, scope, ids).await)
    }

    async fn allowed(&self, db: &Db, scope: &Scope, capability: &str) -> Result<bool> {
        let c = db.get().await?;
        Ok(bilibi_authz::decide(&**c, scope, capability).await?.allowed)
    }

    async fn company_name(&self, db: &Db, scope: &Scope) -> String {
        let Some(company) = scope.current_company() else {
            return "Company unavailable".into();
        };
        let Ok(client) = db.get().await else {
            return "Company unavailable".into();
        };
        self.parties
            .organisation_name(&**client, scope, company)
            .await
            .ok()
            .flatten()
            .map_or_else(|| "Company unavailable".into(), |company| company.name)
    }

    async fn display(&self, db: &Db, scope: &Scope) -> Result<DisplayContext> {
        let c = db.get().await?;
        let locale = self.locales.resolve(&**c, scope, None).await?.locale;
        self.display.display(&**c, scope, None, locale).await
    }

    /// The company's calendar day, for a date a form starts from.
    async fn today(&self, db: &bilibi_database::Db, scope: &Scope) -> Result<jiff::civil::Date> {
        let display = self.display(db, scope).await?;
        Ok(Clock::resolve(&display, None, jiff::Timestamp::now()).today)
    }

    /// One of these pages' write events, as the contract it declared.
    fn call<'a>(
        &self,
        scope: &'a Scope,
        credential: &'a str,
        event: &'a str,
        contract: &'static str,
    ) -> Call<'a> {
        Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract,
        }
    }

    /// Reviews and commits a form the person has just filled in, as the
    /// contract the agent doors call. Only a lost sign-in (or a step-up the
    /// host answers itself) is an `Err`; every other refusal is a `Written`
    /// the page keeps on the screen.
    async fn write(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        contract: &'static str,
        input: Value,
    ) -> Result<Written> {
        match self
            .contracts
            .submit(db, &self.call(scope, credential, event, contract), input)
            .await
        {
            Ok(value) => Ok(Written::Done(value)),
            Err(ContractError::InvalidInput(fields)) => Ok(Written::Fields(fields)),
            Err(ContractError::Forbidden | ContractError::Backend(Error::Forbidden)) => {
                Ok(Written::Forbidden)
            }
            Err(ContractError::Backend(
                error @ (Error::Unauthorized | Error::StepUpRequired { .. }),
            )) => Err(error),
            Err(ContractError::NotFound | ContractError::Backend(Error::NotFound)) => {
                Ok(Written::Fields(BTreeMap::from([(
                    "base".into(),
                    vec!["It no longer exists or you cannot reach it.".into()],
                )])))
            }
            Err(ContractError::Backend(Error::Internal)) => Err(Error::Internal),
            Err(_) => Ok(Written::Changed),
        }
    }
}

impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "vendors" => Some("Suppliers"),
            "bills" => Some("Bills"),
            "bill" => Some("Bill"),
            "payments" => Some("Payments"),
            "payment_new" => Some("Request a payment"),
            "payment" => Some("Payment"),
            "advance" => Some("Supplier advance"),
            "payment_batch" => Some("Payment batch"),
            "aged" => Some("Payables aging"),
            "setup" => Some("Payables settings"),
            _ => None,
        }
    }

    fn render<'a>(&'a self, r: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let scope = r.scope.ok_or(Error::Unauthorized)?;
            let (html, title) = match r.operation {
                "vendors" => {
                    let mut state = vendors::Vendors::new(self.clone(), r.query)?;
                    state.reload(r.db, scope).await?;
                    state.open_dropped(r.db, scope).await?;
                    (state.body(r.db, scope).await?, None)
                }
                "bills" => {
                    let mut state = bills::Bills::new(self.clone(), r.query, r.framed)?;
                    state.reload(r.db, scope).await?;
                    state.open_requested(r.db, scope).await?;
                    (state.body(r.db, scope).await?, None)
                }
                "bill" => {
                    let mut state = bill::Bill::new(self.clone(), r.path, r.query)?;
                    state.reload(r.db, scope).await?;
                    state.open_requested(r.db, scope, "").await?;
                    (state.body(r.db, scope).await?, state.title())
                }
                "payments" => {
                    let mut state = payments::Payments::new(self.clone(), r.query, r.framed)?;
                    state.reload(r.db, scope).await?;
                    state.open_requested(r.db, scope).await?;
                    (state.body()?, None)
                }
                "payment_new" => {
                    let mut state = payment_form::PaymentForm::new(self.clone(), r.query)?;
                    state.reload(r.db, scope).await?;
                    (state.body()?, None)
                }
                "payment" => {
                    let mut state = payment::Request::new(self.clone(), r.path, r.query)?;
                    state.reload(r.db, scope).await?;
                    state.open_requested(r.db, scope).await?;
                    (state.body(r.db, scope).await?, state.title())
                }
                "advance" => {
                    let mut state = advance::AdvancePage::new(self.clone(), r.path, r.query)?;
                    state.reload(r.db, scope).await?;
                    state.open_requested(r.db, scope).await?;
                    (state.body(r.db, scope).await?, state.title())
                }
                "payment_batch" => {
                    let mut state = payment_batch::BatchPage::new(self.clone(), r.path, r.query)?;
                    state.reload(r.db, scope).await?;
                    state.open_requested(r.db, scope).await?;
                    (state.body(r.db, scope).await?, state.title())
                }
                "aged" => {
                    let mut state = aged::Aged::new(self.clone(), r.query)?;
                    state.reload(r.db, scope).await?;
                    (state.body(r.db, scope).await?, None)
                }
                "setup" => {
                    let mut state = setup::Setup::new(self.clone())?;
                    state.reload(r.db, scope).await?;
                    (state.body(r.db, scope).await?, None)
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
                "vendors" => {
                    let mut state = vendors::Vendors::new(self.clone(), r.query)?;
                    state
                        .open_dropped(r.db, r.scope.ok_or(Error::Unauthorized)?)
                        .await?;
                    Box::new(state)
                }
                "bills" => Box::new(bills::Bills::new(self.clone(), r.query, r.framed)?),
                "bill" => Box::new(bill::Bill::new(self.clone(), r.path, r.query)?),
                "payments" => {
                    let mut state = payments::Payments::new(self.clone(), r.query, r.framed)?;
                    state
                        .open_requested(r.db, r.scope.ok_or(Error::Unauthorized)?)
                        .await?;
                    Box::new(state)
                }
                "payment_new" => Box::new(payment_form::PaymentForm::new(self.clone(), r.query)?),
                "payment" => Box::new(payment::Request::new(self.clone(), r.path, r.query)?),
                "advance" => Box::new(advance::AdvancePage::new(self.clone(), r.path, r.query)?),
                "payment_batch" => Box::new(payment_batch::BatchPage::new(
                    self.clone(),
                    r.path,
                    r.query,
                )?),
                "aged" => Box::new(aged::Aged::new(self.clone(), r.query)?),
                "setup" => Box::new(setup::Setup::new(self.clone())?),
                _ => return Err(Error::NotFound),
            };
            Ok(Some(state))
        })
    }
}

fn company(scope: &Scope) -> Option<i64> {
    scope.current_company().map(|id| id.get())
}

fn render(fragment: impl Template) -> Result<Html> {
    Html::render(&fragment).map_err(|_| Error::Internal)
}

// Every write these pages make is a Payables contract (ADR 01), the same
// operation the agent doors call.
inventory::submit! { bilibi_module_registry::Contribution::new(bilibi_module_registry::contributions::PAGE_WRITES, PAGES, bilibi_module_registry::Provenance { module: MODULE, source: file!(), line: line!() }, &bilibi_module_registry::contributions::PageWrites {
    service: PAGES,
    contracts: &[
        ("preview_credit", "finance.payables.credit.apply"),
        ("preview_credit", "finance.payables.credit.refund"),
        ("preview_credit", "finance.payables.settlement.reverse"),
        ("commit_credit", "finance.payables.credit.apply"),
        ("commit_credit", "finance.payables.credit.refund"),
        ("commit_credit", "finance.payables.settlement.reverse"),

        ("preview_opening", "finance.payables.opening.import"),
        ("import_opening", "finance.payables.opening.import"),
        ("preview_opening", "finance.payables.opening.stage"),
        ("import_opening", "finance.payables.opening.stage"),
        ("create_vendor", "finance.payables.vendor.create"),
        ("save_vendor", "finance.payables.vendor.update"),
        ("record_vendor_relationship", "core.company.relationship.assign"),
        ("approve", "finance.payables.document.approve"),
        ("post", "finance.payables.document.post"),
        ("void", "finance.payables.document.void"),
        ("save", "finance.payables.bill.create"),
        ("save", "finance.payables.bill.replace_draft"),
        ("save", "finance.payables.debit_note.create"),
        ("save_payment", "finance.payables.payment.submit"),
        ("approve_payment", "finance.payables.payment.approve"),
        ("reject_payment", "finance.payables.payment.reject"),
        ("reverse_payment", "finance.payables.payment.reverse"),
        ("save_advance", "finance.payables.prepayment.record"),
        ("save_advance_allocation", "finance.payables.prepayment.allocate"),
        ("reverse_advance", "finance.payables.prepayment.reverse"),
        ("reverse_advance_allocation", "finance.payables.prepayment.allocation.reverse"),
        ("create_payment_batch", "finance.payables.payment_batch.create"),
        ("export_payment_batch", "finance.payables.payment_batch.export"),
        ("confirm_payment_batch", "finance.payables.payment_batch.confirm"),
        ("cancel_payment_batch", "finance.payables.payment_batch.cancel"),
        ("save_settings", "finance.payables.settings.put"),
        ("save_bank_account", "finance.payables.bank_account.put"),
        ("save_bank_account_new", "finance.payables.bank_account.put"),
        ("save_tax_code", "finance.payables.tax_code.update"),
        ("save_tax_code_new", "finance.payables.tax_code.create"),
        ("toggle_tax_code", "finance.payables.tax_code.update"),
        ("approve_exception", "finance.payables.match_exception.approve"),
    ],
    pending: bilibi_module_registry::contributions::Pending::None,
}) }

impl Pages {
    /// The book's minor units, or none when the person may not read the book
    /// or it cannot be read: a page then shows amounts as stored.
    async fn units(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Option<bilibi_finance_ledger::MinorUnits> {
        let company = scope.current_company()?.get();
        let book = self
            .contracts
            .read(
                db,
                scope,
                "finance.ledger.book.get",
                &serde_json::json!({"company_id":company}),
            )
            .await
            .ok()?;
        book["result"]["book"]["minor_units"]
            .as_i64()
            .and_then(bilibi_finance_ledger::MinorUnits::new)
    }

    /// The book's minor units and chart for one render; a document viewer
    /// need not have permission to read the chart, and then has no accounts.
    async fn account_context(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<(
        Option<bilibi_finance_ledger::MinorUnits>,
        Vec<(i64, String, String)>,
    )> {
        let Some(company) = scope.current_company().map(|c| c.get()) else {
            return Ok((None, Vec::new()));
        };
        let mut input = serde_json::json!({"company_id":company});
        let units = self.units(db, scope).await;
        let mut accounts = Vec::new();
        loop {
            let page = match self
                .contracts
                .read(db, scope, "finance.ledger.account.list", &input)
                .await
            {
                Ok(page) => page,
                Err(
                    bilibi_agent_api::Error::Forbidden
                    | bilibi_agent_api::Error::Backend(Error::Forbidden | Error::Unauthorized),
                ) => return Ok((units, Vec::new())),
                Err(_) => return Err(Error::Internal),
            };
            for a in page["result"]["records"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|a| a["is_group"].as_bool() != Some(true))
            {
                if let (Some(id), Some(code), Some(name), Some(kind)) = (
                    a["id"].as_i64(),
                    a["code"].as_str(),
                    a["name"].as_str(),
                    a["account_type"].as_str(),
                ) {
                    accounts.push((id, format!("{name} · {code}"), kind.to_owned()));
                }
            }
            if let Some(code) = page["result"]["next_after_code"].as_str() {
                input["after_code"] = serde_json::json!(code);
            } else {
                break;
            }
        }
        Ok((units, accounts))
    }
}
