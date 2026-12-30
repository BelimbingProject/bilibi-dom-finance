//! The one list of unrealized foreign-currency revaluations, and the one page
//! for a posted run. Settings sit on the list. A run is posted from one dialog.
use crate::{RevaluationError, MODULE};
use askama::Template;
use bilibi_database::{Db, Error};
use bilibi_datetime::{DisplayContext, DisplayPolicy};
use bilibi_finance_ledger::{MinorUnits, Money};
use bilibi_locale::Locales;
use bilibi_module_registry::{
    contributions::{Access, Method, PageWrites, Route, PAGE_WRITES, ROUTES},
    Contribution, Provenance,
};
use bilibi_tenancy::{PartyProofs, Scope};
use bilibi_ui::{page::*, EmptyState, FlashGroup, FlashMap, Html, PageVariant};

mod history;
mod view;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, str::FromStr, sync::Arc};

pub(crate) const PAGES: &str = "finance/revaluation.pages";
const GROUP: &str = "finance.group.bookkeeping";
const ICON: &str = "gmdi-money-r";

inventory::submit! { Contribution::new(ROUTES, "finance/revaluation.revaluations", Provenance { module: MODULE, source: file!(), line: line!() }, &Route {
    company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
    method: Method::Get, path: "/finance/revaluation", service: PAGES, operation: "revaluations",
    access: Access::Capability(crate::VIEW), framed: true,
}) }
inventory::submit! { Contribution::new(ROUTES, "finance/revaluation.run", Provenance { module: MODULE, source: file!(), line: line!() }, &Route {
    company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
    method: Method::Get, path: "/finance/revaluation/runs/{id}", service: PAGES, operation: "run",
    access: Access::Capability(crate::VIEW), framed: true,
}) }
bilibi_menu::contribute!(
    "finance/revaluation",
    bilibi_menu::MenuItem::page(
        "finance.revaluation",
        "Foreign currency revaluation",
        "/finance/revaluation"
    )
    .company_scoped()
    .icon(ICON)
    .under(GROUP)
    .requires(bilibi_menu::Requirement::Capability(crate::VIEW))
    .order(16)
);
inventory::submit! { Contribution::new(PAGE_WRITES, PAGES, Provenance { module: MODULE, source: file!(), line: line!() }, &PageWrites {
    service: PAGES,
    contracts: &[
        ("save_settings", "finance.revaluation.settings.save"),
        ("post_run", "finance.revaluation.run.post"),
        (bilibi_finance_ledger::OPEN_NEXT_YEAR_EVENT, "finance.ledger.fiscal_year.open"),
    ],
    pending: bilibi_module_registry::contributions::Pending::None,
}) }

#[derive(Clone)]
pub(crate) struct Pages {
    pub contracts: Arc<bilibi_agent_api::page::PageContracts>,
    pub display: Arc<DisplayPolicy>,
    pub locales: Arc<Locales>,
    pub parties: Arc<PartyProofs>,
}

fn render(template: impl Template) -> Result<Html, Error> {
    Html::render(&template).map_err(|_| Error::Internal)
}

fn company(scope: &Scope) -> Option<i64> {
    scope.current_company().map(|company| company.get())
}

#[derive(Clone, Default)]
struct Draft {
    valuation_date: String,
    rate_type: String,
    auto_reverse: bool,
    gain_account_id: String,
    loss_account_id: String,
    seen: bool,
}

struct Screen {
    pages: Pages,
    operation: String,
    run_id: Option<i64>,
    dialog: bool,
    draft: Draft,
    preview: Option<Value>,
    alert: String,
    field_errors: HashMap<String, String>,
    success: String,
    context: Value,
    runs: Vec<Value>,
    run: Option<Value>,
    book_not_open: bool,
    next_year: Option<bilibi_finance_ledger::NextYearNotice>,
}

impl Pages {
    fn state(
        &self,
        operation: &str,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Screen {
        Screen {
            pages: self.clone(),
            operation: operation.to_string(),
            run_id: path
                .get("id")
                .and_then(|id| id.parse().ok())
                .filter(|id| *id > 0),
            dialog: query.get("do").is_some_and(|value| value == "revalue"),
            draft: Draft {
                auto_reverse: true,
                ..Draft::default()
            },
            preview: None,
            alert: String::new(),
            field_errors: HashMap::new(),
            success: String::new(),
            context: Value::Null,
            runs: Vec::new(),
            run: None,
            book_not_open: false,
            next_year: None,
        }
    }

    async fn display(&self, db: &Db, scope: &Scope) -> Result<DisplayContext, Error> {
        let client = db.get().await?;
        let locale = self.locales.resolve(&**client, scope, None).await?.locale;
        match self
            .display
            .display(&**client, scope, scope.current_company(), locale)
            .await
        {
            Err(Error::Forbidden) => self.display.display(&**client, scope, None, locale).await,
            result => result,
        }
    }

    async fn company_name(&self, db: &Db, scope: &Scope) -> Result<String, Error> {
        let Some(company) = company(scope) else {
            return Ok(String::new());
        };
        let id = bilibi_party_ids::OrganisationId::new(company).map_err(|_| Error::NotFound)?;
        let client = db.get().await?;
        Ok(self
            .parties
            .organisation_name(&**client, scope, id)
            .await?
            .map(|company| company.name)
            .unwrap_or_else(|| "Company unavailable".into()))
    }

    async fn read(
        &self,
        db: &mut Db,
        scope: &Scope,
        key: &str,
        input: Value,
    ) -> Result<Value, RevaluationError> {
        let result = self
            .contracts
            .read(db, scope, key, &input)
            .await
            .map_err(contract_error)?;
        Ok(result["result"].clone())
    }

    async fn submit(
        &self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        contract: &'static str,
        input: Value,
    ) -> Result<Value, RevaluationError> {
        let result = self
            .contracts
            .submit(
                db,
                &bilibi_agent_api::page::Call {
                    scope,
                    credential,
                    service: PAGES,
                    event,
                    contract,
                },
                input,
            )
            .await
            .map_err(contract_error)?;
        Ok(result["result"]["record"].clone())
    }
}

fn contract_error(error: bilibi_agent_api::Error) -> RevaluationError {
    use bilibi_agent_api::Error as AgentError;
    match error {
        AgentError::Forbidden => RevaluationError::Unauthorized,
        AgentError::NotFound => RevaluationError::NotFound,
        AgentError::InvalidInput(fields) => RevaluationError::Invalid(
            fields
                .into_iter()
                .flat_map(|(key, messages)| {
                    let field = match key.as_str() {
                        "valuation_date" | "rate_type" | "auto_reverse" | "gain_account_id"
                        | "loss_account_id" | "base" => key,
                        _ => "base".into(),
                    };
                    messages
                        .into_iter()
                        .map(move |message| {
                            // FieldError's field is a static string. Map the known ones.
                            let field: &'static str = match field.as_str() {
                                "valuation_date" => "valuation_date",
                                "rate_type" => "rate_type",
                                "auto_reverse" => "auto_reverse",
                                "gain_account_id" => "gain_account_id",
                                "loss_account_id" => "loss_account_id",
                                _ => "base",
                            };
                            bilibi_finance_ledger::FieldError::new(field, message)
                        })
                        .collect::<Vec<_>>()
                })
                .collect(),
        ),
        AgentError::Backend(Error::Conflict) => crate::invalid(
            "base",
            "The reviewed facts changed. Refresh and review this action again.",
        ),
        _ => crate::invalid(
            "base",
            "Nothing was changed. Reload the page and try again.",
        ),
    }
}

fn text_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn amount(value: &Value, units: Option<MinorUnits>) -> String {
    let parsed = match value {
        Value::String(text) => Decimal::from_str(text).ok(),
        Value::Number(number) => Decimal::from_str(&number.to_string()).ok(),
        _ => None,
    };
    parsed
        .map(|amount| Money::display_decimal(amount, units))
        .unwrap_or_else(|| "—".into())
}

fn units_of(value: &Value) -> Option<MinorUnits> {
    value
        .get("minor_units")
        .and_then(Value::as_i64)
        .and_then(MinorUnits::new)
}

fn posted(payload: &Value, form: &str, key: &str) -> Option<String> {
    match &payload[&format!("{form}[{key}]")] {
        Value::String(text) => Some(text.clone()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Array(items) => items
            .iter()
            .rev()
            .find_map(Value::as_str)
            .map(str::to_string),
        _ => None,
    }
}

impl Screen {
    fn take_draft(&mut self, payload: &Value) {
        if let Some(date) = posted(payload, "revaluation", "valuation_date") {
            self.draft.valuation_date = date;
            self.draft.seen = true;
        }
        if let Some(rate_type) = posted(payload, "revaluation", "rate_type") {
            self.draft.rate_type = rate_type;
            self.draft.seen = true;
        }
        if let Some(auto_reverse) = posted(payload, "revaluation", "auto_reverse") {
            self.draft.auto_reverse = auto_reverse == "true";
            self.draft.seen = true;
        }
        if let Some(gain) = posted(payload, "settings", "gain_account_id") {
            self.draft.gain_account_id = gain;
        }
        if let Some(loss) = posted(payload, "settings", "loss_account_id") {
            self.draft.loss_account_id = loss;
        }
    }

    fn apply_settings(&mut self) {
        let Some(settings) = self
            .context
            .get("settings")
            .filter(|value| !value.is_null())
        else {
            return;
        };
        if self.draft.gain_account_id.is_empty() {
            self.draft.gain_account_id = settings["gain_account_id"]
                .as_i64()
                .map(|id| id.to_string())
                .unwrap_or_default();
        }
        if self.draft.loss_account_id.is_empty() {
            self.draft.loss_account_id = settings["loss_account_id"]
                .as_i64()
                .map(|id| id.to_string())
                .unwrap_or_default();
        }
    }

    async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<(), RevaluationError> {
        self.book_not_open = false;
        let Some(company) = company(scope) else {
            return Ok(());
        };
        self.context = self
            .pages
            .read(
                db,
                scope,
                "finance.revaluation.settings.get",
                json!({"company_id": company}),
            )
            .await?;
        self.apply_settings();
        if self.operation == "run" {
            let Some(run_id) = self.run_id else {
                return Err(RevaluationError::NotFound);
            };
            let result = self
                .pages
                .read(
                    db,
                    scope,
                    "finance.revaluation.run.get",
                    json!({"company_id": company, "run_id": run_id}),
                )
                .await?;
            self.run = Some(result["run"].clone());
        } else {
            let result = self
                .pages
                .read(
                    db,
                    scope,
                    "finance.revaluation.run.list",
                    json!({"company_id": company}),
                )
                .await?;
            self.runs = result["runs"].as_array().cloned().unwrap_or_default();
            self.next_year = bilibi_finance_ledger::read_next_year_notice(
                &self.pages.contracts,
                db,
                scope,
                true,
            )
            .await;
        }
        Ok(())
    }

    async fn on_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<(), Error> {
        let kind = payload
            .get("type")
            .and_then(Value::as_str)
            .ok_or(Error::Invalid)?;
        self.take_draft(payload);
        self.alert.clear();
        self.field_errors.clear();
        match kind {
            "open_run" => {
                self.dialog = true;
                self.preview = None;
            }
            "cancel_run" => {
                self.dialog = false;
                self.preview = None;
            }
            "revaluation_change" => self.preview = None,
            "preview_run" => self.preview(db, scope).await,
            "post_run" => self.post(db, scope, credential).await,
            "save_settings" => self.save(db, scope, credential).await,
            bilibi_finance_ledger::OPEN_NEXT_YEAR_EVENT => {
                match bilibi_finance_ledger::open_next_year(
                    &self.pages.contracts,
                    db,
                    scope,
                    credential,
                    PAGES,
                    payload,
                )
                .await?
                {
                    (bilibi_ui::StatusKind::Success | bilibi_ui::StatusKind::Info, msg) => {
                        self.success = msg;
                    }
                    (_, msg) => self.alert = msg,
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn input(&self, company: i64) -> Value {
        json!({
            "company_id": company,
            "valuation_date": self.draft.valuation_date,
            "rate_type": self.draft.rate_type,
            "auto_reverse": self.draft.auto_reverse,
        })
    }

    async fn preview(&mut self, db: &mut Db, scope: &Scope) {
        let Some(company) = company(scope) else {
            return;
        };
        match self
            .pages
            .read(
                db,
                scope,
                "finance.revaluation.preview",
                self.input(company),
            )
            .await
        {
            Ok(result) => {
                let preview = result["preview"].clone();
                self.alert = view::alert_of(&preview);
                self.preview = self.alert.is_empty().then_some(preview);
            }
            Err(error) => self.note(error),
        }
    }

    async fn post(&mut self, db: &mut Db, scope: &Scope, credential: &str) {
        let Some(company) = company(scope) else {
            return;
        };
        if self.preview.is_none() {
            self.alert = "Preview this revaluation before posting it.".into();
            return;
        }
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "post_run",
                "finance.revaluation.run.post",
                self.input(company),
            )
            .await
        {
            Ok(_) => {
                self.success = "The revaluation is posted.".into();
                self.dialog = false;
                self.preview = None;
            }
            Err(error) => self.note(error),
        }
    }

    async fn save(&mut self, db: &mut Db, scope: &Scope, credential: &str) {
        let Some(company) = company(scope) else {
            return;
        };
        let gain = self.draft.gain_account_id.parse::<i64>().unwrap_or(0);
        let loss = self.draft.loss_account_id.parse::<i64>().unwrap_or(0);
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "save_settings",
                "finance.revaluation.settings.save",
                json!({"company_id": company, "gain_account_id": gain, "loss_account_id": loss}),
            )
            .await
        {
            Ok(_) => self.success = "The gain and loss accounts are saved.".into(),
            Err(error) => self.note(error),
        }
    }

    fn note(&mut self, error: RevaluationError) {
        match error {
            RevaluationError::Invalid(fields) => {
                for field in fields {
                    if field.field == "base" && self.alert.is_empty() {
                        self.alert = field.message;
                    } else if field.field != "base" {
                        self.field_errors.insert(field.field.into(), field.message);
                    }
                }
                if self.alert.is_empty() && self.field_errors.is_empty() {
                    self.alert = "Nothing was changed. Reload the page and try again.".into();
                }
            }
            RevaluationError::Unauthorized => self.alert = bilibi_ui::forbidden("do that"),
            RevaluationError::NotFound => {
                self.alert = "That revaluation could not be found.".into()
            }
            _ => self.alert = "Nothing was changed. Reload the page and try again.".into(),
        }
    }
}

impl LiveState<Scope, Error> for Screen {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let scope = request.scope;
            let mut notice = None;
            if let LiveInput::Event(payload) = request.input {
                self.on_event(request.db, scope, request.credential, payload)
                    .await?;
                if !self.alert.is_empty() {
                    notice = Some((bilibi_ui::StatusKind::Error, self.alert.clone()));
                }
            }
            if let Err(error) = self.load(request.db, scope).await {
                if matches!(error, RevaluationError::BookNotOpen)
                    || matches!(&error, RevaluationError::Invalid(fields) if fields.iter().any(|f| f.message.contains("Open the company's ledger book first.")))
                {
                    self.book_not_open = true;
                } else if !(self.operation == "run" && matches!(error, RevaluationError::NotFound))
                {
                    self.note(error);
                }
            }
            let name = self.pages.company_name(request.db, scope).await?;
            let display = self.pages.display(request.db, scope).await?;
            let mut html = render(FlashGroup {
                id: "revaluation-flash",
                flash: FlashMap {
                    success: &self.success,
                    error: if self.dialog { "" } else { &self.alert },
                    ..bilibi_ui::NO_FLASH
                },
            })?;
            let body = if let Some(company_id) = company(scope) {
                self.page(company_id, &name, &display)?
            } else {
                render(EmptyState::missing("Choose a company to work in.", ""))?
            };
            html.push(&render(bilibi_ui::Page {
                id: "revaluation",
                variant: if self.operation == "run" {
                    PageVariant::Detail
                } else {
                    PageVariant::List
                },
                body,
                ..bilibi_ui::Page::default()
            })?);
            Ok(LiveBody {
                html: html.to_string(),
                notice,
                ..LiveBody::default()
            })
        })
    }
}

impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        Some(match operation {
            "run" => "Foreign currency revaluation",
            _ => "Foreign currency revaluation",
        })
    }
    fn render<'a>(&'a self, request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let scope = request.scope.ok_or(Error::Unauthorized)?;
            let mut state = self.state(request.operation, request.path, request.query);
            let html = state
                .update(LiveRequest {
                    db: request.db,
                    scope,
                    credential: "",
                    input: LiveInput::Refresh,
                })
                .await?
                .html;
            Ok(PageBody {
                html,
                live: true,
                title: None,
            })
        })
    }
    fn mount<'a>(&'a self, request: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            let state: Box<dyn LiveState<Scope, Error>> =
                Box::new(self.state(request.operation, request.path, request.query));
            Ok(Some(state))
        })
    }
}
