//! Bilimbi `Finance.Reconciliation.Web`: bank accounts and statement import,
//! matching, and one reconciliation.
mod account;
mod format;
mod fx;
mod import;
mod index;
mod index_dialogs;
mod matching;
mod opening;
mod opening_match;
mod reconciliation;

use crate::{BankAccount, BankReconciliation, FieldError, Reconciliation, Unmatched, MODULE};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{DisplayContext, DisplayPolicy};
use bilibi_finance_attachments::Attachments;
use bilibi_finance_ledger::{Ledger, MinorUnits, PostingSubscription};
use bilibi_locale::Locales;
use bilibi_module_registry::{
    contributions::{Access, Contribution, Method, Route, ROUTES},
    Provenance,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{page::*, Html};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::{sync::broadcast, task::JoinHandle};

pub(crate) const PAGES: &str = "finance/reconciliation.pages";
const DENIED: &str = "You do not have permission to do that.";

#[derive(Clone)]
pub(crate) struct Pages {
    pub reconciliation: Arc<Reconciliation>,
    pub ledger: Arc<Ledger>,
    pub attachments: Arc<Attachments>,
    pub display: Arc<DisplayPolicy>,
    pub locales: Arc<Locales>,
    pub contracts: Arc<bilibi_agent_api::page::PageContracts>,
    pub plans: Arc<bilibi_agent_api::plans::Plans>,
    pub parties: Arc<bilibi_tenancy::PartyProofs>,
    pub directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
}

// Menu group (a bookkeeper's section of the Finance menu); its pages sit under it.
bilibi_menu::contribute!(
    "finance/reconciliation",
    bilibi_menu::MenuItem::container("finance.group.bank", "Bank")
        .under("finance")
        .icon("gmdi-money-r")
        .order(30)
);

bilibi_menu::contribute!(
    "finance/reconciliation",
    bilibi_menu::MenuItem::page(
        "finance.reconciliation",
        "Bank accounts",
        "/finance/reconciliation"
    )
    .company_scoped()
    .icon("gmdi-money-r")
    .under("finance.group.bank")
    .requires(bilibi_menu::Requirement::Capability(crate::VIEW))
    .order(1)
);

macro_rules! route {
    ($id:literal, $path:literal, $op:literal) => {
        inventory::submit! { Contribution::new(ROUTES, $id,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company, method: Method::Get, path: $path, service: PAGES, operation: $op,
            access: Access::Capability(crate::VIEW), framed: true }) }
    };
}
route!(
    "finance/reconciliation.index",
    "/finance/reconciliation",
    "index"
);
route!(
    "finance/reconciliation.account",
    "/finance/reconciliation/accounts/{id}",
    "account"
);
route!(
    "finance/reconciliation.matching",
    "/finance/reconciliation/accounts/{id}/matching",
    "matching"
);
route!(
    "finance/reconciliation.reconciliation",
    "/finance/reconciliation/reconciliations/{id}",
    "reconciliation"
);

fn company(scope: &Scope) -> Result<i64> {
    scope
        .current_company()
        .map(|id| id.get())
        .ok_or(Error::NotFound)
}
fn render(template: impl Template) -> Result<Html> {
    Html::render(&template).map_err(|_| Error::Internal)
}
impl Pages {
    async fn read(
        &self,
        db: &mut Db,
        scope: &Scope,
        key: &str,
        mut input: Value,
    ) -> Result<std::result::Result<Value, String>> {
        input["company_id"] = json!(company(scope)?);
        match self.contracts.read(db, scope, key, &input).await {
            Ok(mut answer) => Ok(Ok(answer["result"].take())),
            Err(
                bilibi_agent_api::Error::Forbidden
                | bilibi_agent_api::Error::Backend(Error::Forbidden),
            ) => Ok(Err(DENIED.into())),
            Err(
                bilibi_agent_api::Error::NotFound
                | bilibi_agent_api::Error::Backend(Error::NotFound),
            ) => Ok(Err("That record is no longer available.".into())),
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => Ok(Err(fields
                .values()
                .flatten()
                .cloned()
                .collect::<Vec<_>>()
                .join(" "))),
            Err(bilibi_agent_api::Error::Backend(error)) => Err(error),
            Err(_) => Err(Error::Internal),
        }
    }
    fn decoded<T: DeserializeOwned>(value: Value) -> Result<T> {
        serde_json::from_value(value).map_err(|_| Error::Internal)
    }
    async fn bank_accounts(
        &self,
        db: &mut Db,
        scope: &Scope,
    ) -> Result<std::result::Result<Vec<BankAccount>, String>> {
        match self
            .read(
                db,
                scope,
                "finance.reconciliation.bank_account.list",
                json!({}),
            )
            .await?
        {
            Ok(result) => Ok(Ok(Self::decoded(result["records"].clone())?)),
            Err(error) => Ok(Err(error)),
        }
    }
    async fn bank_account(
        &self,
        db: &mut Db,
        scope: &Scope,
        id: i64,
    ) -> Result<std::result::Result<(BankAccount, bool, MinorUnits), String>> {
        match self
            .read(
                db,
                scope,
                "finance.reconciliation.bank_account.get",
                json!({"bank_account_id": id}),
            )
            .await?
        {
            Ok(result) => Ok(Ok((
                Self::decoded(result["record"].clone())?,
                result["currency_locked"].as_bool().ok_or(Error::Internal)?,
                result["minor_units"]
                    .as_i64()
                    .and_then(MinorUnits::new)
                    .ok_or(Error::Internal)?,
            ))),
            Err(error) => Ok(Err(error)),
        }
    }
    async fn unmatched(
        &self,
        db: &mut Db,
        scope: &Scope,
        id: i64,
    ) -> Result<std::result::Result<Unmatched, String>> {
        match self
            .read(
                db,
                scope,
                "finance.reconciliation.unmatched.list",
                json!({"bank_account_id": id}),
            )
            .await?
        {
            Ok(result) => Ok(Ok(Self::decoded(result)?)),
            Err(error) => Ok(Err(error)),
        }
    }
    async fn reconciliation(
        &self,
        db: &mut Db,
        scope: &Scope,
        id: i64,
    ) -> Result<std::result::Result<BankReconciliation, String>> {
        match self
            .read(
                db,
                scope,
                "finance.reconciliation.reconciliation.get",
                json!({"reconciliation_id": id}),
            )
            .await?
        {
            Ok(result) => Ok(Ok(Self::decoded(result["record"].clone())?)),
            Err(error) => Ok(Err(error)),
        }
    }
    async fn write(
        &self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        contract: &'static str,
        mut input: Value,
    ) -> Result<Written> {
        input["company_id"] = json!(company(scope)?);
        let call = bilibi_agent_api::page::Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract,
        };
        match self.contracts.submit(db, &call, input).await {
            Ok(mut answer) => Ok(Written::Done(answer["result"]["record"].take())),
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => Ok(Written::Invalid(
                fields
                    .into_iter()
                    .flat_map(|(field, messages)| {
                        let field = error_field(&field);
                        messages
                            .into_iter()
                            .map(move |message| FieldError { field, message })
                    })
                    .collect(),
            )),
            Err(
                bilibi_agent_api::Error::Forbidden
                | bilibi_agent_api::Error::Backend(Error::Forbidden),
            ) => Ok(Written::Refused(DENIED.into())),
            Err(
                bilibi_agent_api::Error::NotFound
                | bilibi_agent_api::Error::Backend(Error::NotFound),
            ) => Ok(Written::Missing),
            Err(bilibi_agent_api::Error::Backend(
                error @ (Error::Unauthorized | Error::StepUpRequired { .. }),
            )) => Err(error),
            Err(_) => Ok(Written::Refused(
                "Nothing was changed. Reload the page and try again.".into(),
            )),
        }
    }
    async fn allowed(&self, db: &Db, scope: &Scope, capability: &str) -> Result<bool> {
        let client = db.get().await?;
        match bilibi_company::authorize_work_target(&**client, scope, company(scope)?, capability)
            .await
        {
            Ok(_) => Ok(true),
            Err(Error::Forbidden | Error::Unauthorized | Error::NotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }
    /// The current company's name, as a page names what it changes.
    async fn company_name(&self, db: &Db, scope: &Scope) -> Result<String> {
        let client = db.get().await?;
        Ok(self
            .parties
            .organisation_name(
                &**client,
                scope,
                scope.current_company().ok_or(Error::NotFound)?,
            )
            .await
            .ok()
            .flatten()
            .map_or_else(|| "the current company".into(), |o| o.name))
    }
    /// The names of the people a page mentions ("Ana Lim", never "user 5").
    async fn people(
        &self,
        db: &Db,
        scope: &Scope,
        ids: impl IntoIterator<Item = Option<i64>>,
    ) -> Result<bilibi_finance_ledger::People> {
        let client = db.get().await?;
        Ok(bilibi_finance_ledger::People::read(&self.directory, &**client, scope, ids).await)
    }
    async fn display(&self, db: &Db, scope: &Scope) -> Result<DisplayContext> {
        let client = db.get().await?;
        let locale = self.locales.resolve(&**client, scope, None).await?.locale;
        self.display.display(&**client, scope, None, locale).await
    }
    fn state(&self, request: &PageRequest<'_, Scope>) -> Result<Box<dyn LiveState<Scope, Error>>> {
        match request.operation {
            "index" => Ok(Box::new(index::Index::new(
                self,
                request.query,
                request.framed,
            )?)),
            "account" => Ok(Box::new(account::Account::new(
                self,
                path_id(request)?,
                request.query,
                request.framed,
            )?)),
            "matching" => Ok(Box::new(matching::Matching::new(self, path_id(request)?)?)),
            "reconciliation" => Ok(Box::new(reconciliation::Detail::new(
                self,
                path_id(request)?,
            )?)),
            _ => Err(Error::NotFound),
        }
    }
    /// The page's title naming the record it shows, as Bilimbi's
    /// `page_title`, or `None` when the record is out of reach.
    async fn record_title(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        operation: &str,
        id: i64,
    ) -> Result<Option<String>> {
        Ok(match operation {
            "account" => self
                .bank_account(db, scope, id)
                .await?
                .ok()
                .map(|(a, _, _)| a.name),
            "matching" => self
                .bank_account(db, scope, id)
                .await?
                .ok()
                .map(|(a, _, _)| format!("{}: matching", a.name)),
            "reconciliation" => match self.reconciliation(db, scope, id).await? {
                Ok(r) => self
                    .bank_account(db, scope, r.bank_account_id)
                    .await?
                    .ok()
                    .map(|(a, _, _)| {
                        format!("{}: reconciliation {}", a.name, r.reconciliation_number)
                    }),
                Err(_) => None,
            },
            _ => None,
        })
    }
}
enum Written {
    Done(Value),
    Invalid(Vec<FieldError>),
    Missing,
    Refused(String),
}
fn error_field(field: &str) -> &'static str {
    match field {
        "name" => "name",
        "ledger_account_id" => "ledger_account_id",
        "currency_code" => "currency_code",
        "charges_account_id" => "charges_account_id",
        "interest_account_id" => "interest_account_id",
        "match_window_days" => "match_window_days",
        "import_mapping" => "import_mapping",
        "active" => "active",
        "reason" => "reason",
        "statement_line_id" => "statement_line_id",
        "kind" => "kind",
        "description" => "description",
        "exchange_rate" => "exchange_rate",
        "note" => "note",
        "end_date" => "end_date",
        "statement_balance" => "statement_balance",
        "lines_not_in_books" => "lines_not_in_books",
        _ => "base",
    }
}

pub(super) fn written_errors(fields: Vec<FieldError>) -> String {
    if fields.iter().all(|e| e.field == "base") {
        fields
            .into_iter()
            .map(|e| e.message)
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        format!(
            "Refused: {}.",
            fields
                .into_iter()
                .map(|e| if e.field == "base" {
                    e.message
                } else {
                    format!("{} {}", e.field.replace('_', " "), e.message)
                })
                .collect::<Vec<_>>()
                .join("; ")
        )
    }
}
/// A dialog's buttons at the end of its row: Cancel, then the one primary
/// verb (`apps/base/ui/templates/ui_feedback_specimen/modal_templates.html`).
fn dialog_row(buttons: Html) -> Result<Html> {
    render(DialogRow { buttons })
}
#[derive(Template)]
#[template(
    source = r#"<div class="flex w-full flex-wrap justify-end gap-2">{{ buttons|safe }}</div>"#,
    ext = "html"
)]
struct DialogRow {
    buttons: Html,
}
/// A date or amount kept on one line, so a narrow column never breaks
/// "2026-10-01" or "1,137.50" in two.
fn nowrap(text: &str) -> Result<Html> {
    render(Nowrap { text })
}
#[derive(Template)]
#[template(
    source = r#"<span class="whitespace-nowrap">{{ text }}</span>"#,
    ext = "html"
)]
struct Nowrap<'a> {
    text: &'a str,
}
fn path_id(request: &PageRequest<'_, Scope>) -> Result<i64> {
    request
        .path
        .get("id")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|id| *id > 0)
        .ok_or(Error::NotFound)
}
impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "index" => Some("Bank accounts"),
            "account" => Some("Bank account"),
            "matching" => Some("Matching"),
            "reconciliation" => Some("Reconciliation"),
            _ => None,
        }
    }
    fn render<'a>(&'a self, request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let scope = request.scope.ok_or(Error::Unauthorized)?;
            let mut state = self.state(&request)?;
            let body = state
                .update(LiveRequest {
                    db: request.db,
                    scope,
                    credential: "",
                    input: LiveInput::Refresh,
                })
                .await?;
            let title = if request.operation == "index" {
                None
            } else {
                self.record_title(request.db, scope, request.operation, path_id(&request)?)
                    .await?
            };
            Ok(PageBody {
                html: body.html,
                live: true,
                title,
            })
        })
    }
    fn mount<'a>(&'a self, request: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            let scope = request.scope.ok_or(Error::Unauthorized)?;
            let state: Box<dyn LiveState<Scope, Error>> = match request.operation {
                // Bilimbi subscribes to the ledger's postings once the page
                // connects, so these two follow the books.
                "matching" => Box::new(
                    matching::Matching::new(self, path_id(&request)?)?
                        .follow(Follow::subscribe(request.db, self, scope).await),
                ),
                "reconciliation" => Box::new(
                    reconciliation::Detail::new(self, path_id(&request)?)?
                        .returned(request.query)
                        .follow(Follow::subscribe(request.db, self, scope).await),
                ),
                _ => self.state(&request)?,
            };
            Ok(Some(state))
        })
    }
}

/// The ledger's posting notices for a connected page (Bilimbi
/// `Ledger.subscribe_postings` in `mount`, and `handle_info` draining the
/// mailbox): every notice since the last read wakes the page once, and the
/// page reads again through the facade, since a notice carries no figures. A
/// scope without the ledger's view gets no notices and reads on demand.
#[derive(Default)]
pub(super) struct Follow {
    posting: Option<PostingSubscription>,
    bridge: Option<JoinHandle<()>>,
    posted: Arc<AtomicBool>,
    tenant: i64,
}
impl Follow {
    async fn subscribe(db: &mut bilibi_database::Db, pages: &Pages, scope: &Scope) -> Self {
        let posting = match company(scope) {
            Ok(company) => pages
                .ledger
                .subscribe_postings(db, scope, company)
                .await
                .ok(),
            Err(_) => None,
        };
        Self {
            posting,
            bridge: None,
            posted: Arc::default(),
            tenant: scope.tenant(),
        }
    }
    /// The page's subscription; the receiver exists before forwarding
    /// begins, and the mount's first refresh reads after LISTEN, so no
    /// posting falls in between.
    fn subscriptions(&mut self) -> Vec<Subscription> {
        let Some(mut posting) = self.posting.take() else {
            return vec![];
        };
        let (sender, receiver) = broadcast::channel(1);
        let posted = self.posted.clone();
        let tenant = self.tenant;
        self.bridge = Some(tokio::spawn(async move {
            while posting.next().await.is_some() {
                if !posted.swap(true, Ordering::SeqCst) {
                    let _ = sender.send(Change { tenant, user: None });
                }
            }
        }));
        vec![Subscription { receiver }]
    }
    /// Whether a posting arrived since the last call.
    fn posted(&self) -> bool {
        self.posted.swap(false, Ordering::SeqCst)
    }
}
impl Drop for Follow {
    fn drop(&mut self) {
        if let Some(task) = self.bridge.take() {
            task.abort();
        }
    }
}
fn event_type(value: &serde_json::Value) -> Result<&str> {
    value
        .get("type")
        .and_then(serde_json::Value::as_str)
        .ok_or(Error::Invalid)
}
fn record_id(value: &serde_json::Value) -> Option<i64> {
    value
        .get("id")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse().ok())
                .or_else(|| v.as_i64())
        })
        .filter(|id| *id > 0)
}
/// Clears the page's message when the browser dismisses it or it times out
/// (Bilimbi `lv:clear-flash`); a posting notice's refresh keeps it.
fn clear_flash(message: &mut Option<(bilibi_ui::StatusKind, String)>, v: &serde_json::Value) {
    if message
        .as_ref()
        .is_some_and(|(kind, _)| v["key"].as_str() == Some(kind.name()))
    {
        *message = None;
    }
}
fn flash_map(flash: &Option<(bilibi_ui::StatusKind, String)>) -> bilibi_ui::FlashMap<'_> {
    let mut map = bilibi_ui::NO_FLASH;
    if let Some((kind, text)) = flash {
        match kind {
            bilibi_ui::StatusKind::Success => map.success = text,
            bilibi_ui::StatusKind::Error => map.error = text,
            bilibi_ui::StatusKind::Info => map.info = text,
            bilibi_ui::StatusKind::Warning => map.warning = text,
        }
    }
    map
}

inventory::submit! { bilibi_module_registry::Contribution::new(bilibi_module_registry::contributions::PAGE_WRITES, PAGES, bilibi_module_registry::Provenance { module: MODULE, source: file!(), line: line!() }, &bilibi_module_registry::contributions::PageWrites {
    service: PAGES,
    contracts: &[
        ("create", "finance.reconciliation.bank_account.create"),
        ("save", "finance.reconciliation.bank_account.update"),
        ("toggle_active", "finance.reconciliation.bank_account.update"),
        ("activate", "finance.reconciliation.bank_account.update"),
        ("post_charge", "finance.reconciliation.statement_line.post"),
        ("post_interest", "finance.reconciliation.statement_line.post"),
        ("confirm_post_line", "finance.reconciliation.statement_line.post"),
        ("preview_opening", "finance.reconciliation.opening.import"),
        ("import_opening", "finance.reconciliation.opening.import"),
        ("preview_opening_match", "finance.reconciliation.opening.match"),
        ("commit_opening_match", "finance.reconciliation.opening.match"),
        ("match", "finance.reconciliation.match.create"),
        ("accept", "finance.reconciliation.match.create"),
        ("unmatch", "finance.reconciliation.opening.unmatch"),
        ("unmatch", "finance.reconciliation.match.unmatch"),
        ("open_reconciliation", "finance.reconciliation.reconciliation.open"),
        ("finalise", "finance.reconciliation.reconciliation.finalise"),
        ("abandon", "finance.reconciliation.reconciliation.abandon"),
    ],
    pending: bilibi_module_registry::contributions::Pending::Temporary {
        events: &["import", "import_mapped"],
        reason: "Importing a statement and mapping its columns read uploaded file bytes before saving.",
        issue: "https://github.com/BelimbingProject/bilibi/issues/1011",
    },
}) }
