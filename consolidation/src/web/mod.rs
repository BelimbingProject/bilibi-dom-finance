//! The one Consolidation page: the tenant's groups, their member companies,
//! and the dialogs that create a group or add a member. Member fields are
//! edited in place. Everything is the tenant's, so the page needs no current
//! company and works for a person with a role but no desk.
use crate::{ConsolidationError, MemberMethod, MODULE};
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::FieldError;
use bilibi_module_registry::{
    contributions::{Access, CompanyScope, Method, PageWrites, Route, PAGE_WRITES, ROUTES},
    Contribution, Provenance,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, Page, PageBody, PageFuture,
        PageRequest,
    },
    Button, ButtonVariant, CommitStates, CommitStatus, FlashGroup, FlashMap, Html, PageVariant,
    StatusKind,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

mod elimination_view;
mod eliminations;
mod history;
mod intercompany;
mod period;
mod view;

pub(crate) use intercompany::Downloads;

pub(crate) const PAGES: &str = "finance/consolidation.pages";
const GROUP: &str = "finance.group.bookkeeping";
const ICON: &str = "gmdi-money-r";

inventory::submit! { Contribution::new(ROUTES, "finance/consolidation.groups", Provenance { module: MODULE, source: file!(), line: line!() }, &Route {
    company_scope: CompanyScope::Tenant,
    method: Method::Get, path: "/finance/consolidation", service: PAGES, operation: "groups",
    access: Access::Capability(crate::VIEW), framed: true,
}) }

bilibi_menu::contribute!(
    "finance/consolidation",
    bilibi_menu::MenuItem::page(
        "finance.consolidation",
        "Consolidation",
        "/finance/consolidation"
    )
    .icon(ICON)
    .under(GROUP)
    .requires(bilibi_menu::Requirement::Capability(crate::VIEW))
    .order(17)
);

inventory::submit! { Contribution::new(PAGE_WRITES, PAGES, Provenance { module: MODULE, source: file!(), line: line!() }, &PageWrites {
    service: PAGES,
    contracts: &[
        ("create_group", "finance.consolidation.group.create"),
        ("submit_member", "finance.consolidation.member.add"),
        ("save_member", "finance.consolidation.member.update"),
        ("save_adjustment", "finance.consolidation.member.update"),
        ("remove_member", "finance.consolidation.member.remove"),
        ("open_book", "finance.consolidation.elimination.book.open"),
        ("save_template", "finance.consolidation.template.update"),
        ("submit_entry", "finance.consolidation.elimination.prepare"),
        ("repeat_month", "finance.consolidation.elimination.repeat"),
        ("post_entry", "finance.consolidation.elimination.post"),
        ("reverse_entry", "finance.consolidation.elimination.reverse"),
        ("reject_entry", "finance.consolidation.elimination.reject"),
    ],
    pending: bilibi_module_registry::contributions::Pending::None,
}) }

/// The page service. The group records are read and written through the shared
/// contracts, never through the facade.
#[derive(Clone)]
pub(crate) struct Pages {
    pub contracts: Arc<bilibi_agent_api::page::PageContracts>,
    pub directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
    pub currencies: Arc<bilibi_currency::Currencies>,
}

impl Pages {
    async fn read(
        &self,
        db: &mut Db,
        scope: &Scope,
        key: &str,
        input: Value,
    ) -> Result<Value, ConsolidationError> {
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
    ) -> Result<Value, ConsolidationError> {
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
        Ok(result["result"].clone())
    }

    /// Whether this person holds a capability. The route already proved the
    /// view capability; a missing key is a read-only page, not an error.
    pub(super) async fn can(
        &self,
        db: &Db,
        scope: &Scope,
        capability: &str,
    ) -> Result<bool, Error> {
        let client = db.get().await?;
        match bilibi_authz::authorize_key(&**client, scope, capability).await {
            Ok(()) => Ok(true),
            Err(Error::Forbidden | Error::Unauthorized) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn can_manage(&self, db: &Db, scope: &Scope) -> Result<bool, Error> {
        self.can(db, scope, crate::MANAGE).await
    }
}

fn contract_error(error: bilibi_agent_api::Error) -> ConsolidationError {
    use bilibi_agent_api::Error as AgentError;
    match error {
        AgentError::Forbidden => ConsolidationError::Unauthorized,
        AgentError::NotFound => ConsolidationError::NotFound,
        AgentError::InvalidInput(fields) => ConsolidationError::Invalid(
            fields
                .into_iter()
                .flat_map(|(key, messages)| {
                    let field = field_name(&key);
                    messages
                        .into_iter()
                        .map(move |message| FieldError::new(field, message))
                        .collect::<Vec<_>>()
                })
                .collect(),
        ),
        AgentError::Backend(Error::Conflict) => crate::invalid("base", bilibi_ui::stale_record()),
        AgentError::Backend(error) => ConsolidationError::Failed(error),
        _ => crate::invalid(
            "base",
            "Nothing was changed. Reload the page and try again.",
        ),
    }
}

fn field_name(key: &str) -> &'static str {
    match key {
        "name" => "name",
        "parent_label" => "parent_label",
        "group_id" => "group_id",
        "company_id" => "company_id",
        "method" => "method",
        "share" => "share",
        "adjustment" => "adjustment",
        "member_id" => "member_id",
        _ => "base",
    }
}

fn render(template: impl askama::Template) -> Result<Html, Error> {
    Html::render(&template).map_err(|_| Error::Internal)
}

/// Cancel then the one primary verb at the end of a dialog's action row.
fn dialog_actions(cancel_id: &str, primary: &str) -> Result<Html, Error> {
    let mut buttons = render(Button {
        id: cancel_id,
        button_type: "button",
        event: "cancel_dialog",
        body: Html::text("Cancel"),
        ..Button::default()
    })?;
    buttons.push(&render(Button {
        id: &format!("{cancel_id}-submit"),
        button_type: "submit",
        variant: ButtonVariant::Primary,
        body: Html::text(primary),
        ..Button::default()
    })?);
    render(DialogActions { buttons })
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="flex w-full flex-wrap justify-end gap-2">{{ buttons|safe }}</div>"#,
    ext = "html"
)]
struct DialogActions {
    buttons: Html,
}

fn posted_text(payload: &Value, form: &str, key: &str) -> Option<String> {
    match payload.get(format!("{form}[{key}]")) {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Bool(value)) => Some(value.to_string()),
        Some(Value::Array(items)) => items
            .iter()
            .rev()
            .find_map(Value::as_str)
            .map(str::to_owned),
        _ => None,
    }
}

fn text_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn id_of(value: &Value, key: &str) -> Option<i64> {
    value.get(key).and_then(Value::as_i64).filter(|id| *id > 0)
}

/// The dialog open above the page.
#[derive(Clone, Debug, PartialEq)]
enum Dialog {
    NewGroup,
    AddMember {
        group_id: i64,
    },
    RemoveMember {
        member_id: i64,
        company_name: String,
    },
}

/// What each open form holds while the person types.
#[derive(Clone, Debug, Default)]
struct Draft {
    name: String,
    parent_label: String,
    group_id: Option<i64>,
    company_id: String,
    method: String,
    share: String,
    adjustment: bool,
}

struct Screen {
    pages: Pages,
    dialog: Option<Dialog>,
    draft: Draft,
    groups: Vec<Value>,
    companies: Vec<Value>,
    can_manage: bool,
    statuses: CommitStates,
    success: String,
    alert: String,
    field_errors: HashMap<String, String>,
}

impl Screen {
    pub(super) fn new(pages: Pages) -> Self {
        Self {
            pages,
            dialog: None,
            draft: Draft::default(),
            groups: Vec::new(),
            companies: Vec::new(),
            can_manage: false,
            statuses: CommitStates::default(),
            success: String::new(),
            alert: String::new(),
            field_errors: HashMap::new(),
        }
    }

    fn take_draft(&mut self, payload: &Value) {
        if let Some(value) = posted_text(payload, "group", "name") {
            self.draft.name = value;
        }
        if let Some(value) = posted_text(payload, "group", "parent_label") {
            self.draft.parent_label = value;
        }
        if let Some(value) = posted_text(payload, "member", "company_id") {
            self.draft.company_id = value;
        }
        if let Some(value) = posted_text(payload, "member", "method") {
            self.draft.method = value;
        }
        if let Some(value) = posted_text(payload, "member", "share") {
            self.draft.share = value;
        }
        if let Some(value) = posted_text(payload, "member", "adjustment") {
            self.draft.adjustment = value == "true" || value == "on";
        }
    }

    fn member_name(&self, member_id: i64) -> String {
        self.groups
            .iter()
            .flat_map(|group| group["members"].as_array().into_iter().flatten())
            .find(|member| id_of(member, "id") == Some(member_id))
            .map(|member| text_of(member, "company_name"))
            .unwrap_or_else(|| "this company".into())
    }

    async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<(), ConsolidationError> {
        let include_companies = matches!(self.dialog, Some(Dialog::AddMember { .. }));
        let result = self
            .pages
            .read(
                db,
                scope,
                "finance.consolidation.group.list",
                json!({"include_companies": include_companies}),
            )
            .await?;
        self.groups = result["groups"].as_array().cloned().unwrap_or_default();
        self.companies = result["companies"].as_array().cloned().unwrap_or_default();
        self.can_manage = self.pages.can_manage(db, scope).await?;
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
        self.success.clear();
        self.alert.clear();
        self.field_errors.clear();
        match kind {
            "new_group" => {
                self.dialog = Some(Dialog::NewGroup);
                self.draft.name.clear();
                self.draft.parent_label.clear();
            }
            "add_member" => {
                let Some(group_id) = payload
                    .get("group")
                    .and_then(Value::as_str)
                    .and_then(|id| id.parse().ok())
                else {
                    return Err(Error::Invalid);
                };
                self.dialog = Some(Dialog::AddMember { group_id });
                self.draft.group_id = Some(group_id);
                self.draft.company_id.clear();
                self.draft.method = MemberMethod::Full.as_str().into();
                self.draft.share = "100".into();
                self.draft.adjustment = false;
            }
            "ask_remove_member" => {
                let Some(member_id) = payload
                    .get("member")
                    .and_then(Value::as_str)
                    .and_then(|id| id.parse().ok())
                else {
                    return Err(Error::Invalid);
                };
                self.dialog = Some(Dialog::RemoveMember {
                    member_id,
                    company_name: self.member_name(member_id),
                });
            }
            "cancel_dialog" => self.dialog = None,
            "create_group" => self.create_group(db, scope, credential).await,
            "submit_member" => self.add_member(db, scope, credential).await,
            "save_member" => self.save_member(db, scope, credential, payload).await,
            "save_adjustment" => self.save_adjustment(db, scope, credential, payload).await,
            "remove_member" => self.remove_member(db, scope, credential).await,
            _ => {}
        }
        Ok(())
    }

    async fn create_group(&mut self, db: &mut Db, scope: &Scope, credential: &str) {
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "create_group",
                "finance.consolidation.group.create",
                json!({"name": self.draft.name, "parent_label": self.draft.parent_label}),
            )
            .await
        {
            Ok(_) => {
                self.success = "The consolidation group is created.".into();
                self.dialog = None;
                self.draft.name.clear();
                self.draft.parent_label.clear();
            }
            Err(error) => self.note_dialog(error),
        }
    }

    async fn add_member(&mut self, db: &mut Db, scope: &Scope, credential: &str) {
        let Some(group_id) = self.draft.group_id else {
            self.alert = "Choose a consolidation group.".into();
            return;
        };
        let share = self
            .draft
            .share
            .parse::<rust_decimal::Decimal>()
            .unwrap_or_default();
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "submit_member",
                "finance.consolidation.member.add",
                json!({
                    "group_id": group_id,
                    "company_id": self.draft.company_id.parse::<i64>().unwrap_or(0),
                    "method": self.draft.method,
                    "share": share.to_string(),
                    "adjustment": self.draft.adjustment,
                }),
            )
            .await
        {
            Ok(_) => {
                self.success = "The member is added to the group.".into();
                self.dialog = None;
            }
            Err(error) => self.note_dialog(error),
        }
    }

    async fn save_member(&mut self, db: &mut Db, scope: &Scope, credential: &str, payload: &Value) {
        let Some(member_id) = payload
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| id.parse::<i64>().ok())
        else {
            return;
        };
        let Some(field) = payload.get("field").and_then(Value::as_str) else {
            return;
        };
        let value = payload.get("value").cloned().unwrap_or(Value::Null);
        let input = match field {
            "method" => json!({"member_id": member_id, "method": value}),
            "share" => json!({"member_id": member_id, "share": value}),
            _ => return,
        };
        let key = format!("member-{member_id}-{field}");
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "save_member",
                "finance.consolidation.member.update",
                input,
            )
            .await
        {
            Ok(_) => self.statuses.put(key, CommitStatus::Saved),
            Err(error) => self.note_inline(key, error),
        }
    }

    async fn save_adjustment(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) {
        let Some((member_id, adjustment)) = payload
            .get("member")
            .and_then(Value::as_str)
            .and_then(|text| text.split_once(':'))
            .and_then(|(id, value)| id.parse::<i64>().ok().map(|id| (id, value == "true")))
        else {
            return;
        };
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "save_adjustment",
                "finance.consolidation.member.update",
                json!({"member_id": member_id, "adjustment": adjustment}),
            )
            .await
        {
            Ok(_) => {}
            Err(ConsolidationError::Invalid(fields)) => {
                self.alert = fields
                    .into_iter()
                    .map(|field| field.message)
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            Err(error) => self.note_dialog(error),
        }
    }

    async fn remove_member(&mut self, db: &mut Db, scope: &Scope, credential: &str) {
        let Some(Dialog::RemoveMember { member_id, .. }) = self.dialog else {
            return;
        };
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "remove_member",
                "finance.consolidation.member.remove",
                json!({"member_id": member_id}),
            )
            .await
        {
            Ok(_) => {
                self.success = "The company is removed from the group.".into();
                self.dialog = None;
            }
            Err(error) => self.note_dialog(error),
        }
    }

    fn note_dialog(&mut self, error: ConsolidationError) {
        match error {
            ConsolidationError::Invalid(fields) => {
                for field in fields {
                    if field.field == "base" {
                        if self.alert.is_empty() {
                            self.alert = field.message;
                        }
                    } else {
                        self.field_errors.insert(field.field.into(), field.message);
                    }
                }
                if self.alert.is_empty() && self.field_errors.is_empty() {
                    self.alert = "Nothing was changed. Reload the page and try again.".into();
                }
            }
            ConsolidationError::Unauthorized => self.alert = bilibi_ui::forbidden("do that"),
            ConsolidationError::NotFound => {
                self.alert = "That consolidation record could not be found.".into()
            }
            _ => self.alert = "Nothing was changed. Reload the page and try again.".into(),
        }
    }

    fn note_inline(&mut self, key: String, error: ConsolidationError) {
        let status = match error {
            ConsolidationError::Invalid(fields) => fields
                .first()
                .map(|field| CommitStatus::Error(field.message.clone()))
                .unwrap_or_else(CommitStatus::failure),
            ConsolidationError::Unauthorized => {
                CommitStatus::Error(bilibi_ui::forbidden("do that"))
            }
            ConsolidationError::NotFound => {
                CommitStatus::Error("That member could not be found. Reload the page.".into())
            }
            _ => CommitStatus::failure(),
        };
        self.statuses.put(key, status);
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
                    notice = Some((StatusKind::Error, self.alert.clone()));
                }
            }
            if let Err(error) = self.load(request.db, scope).await {
                self.note_dialog(error);
            }
            let mut html = render(FlashGroup {
                id: "consolidation-flash",
                flash: FlashMap {
                    success: &self.success,
                    error: if self.dialog.is_some() {
                        ""
                    } else {
                        &self.alert
                    },
                    ..bilibi_ui::NO_FLASH
                },
            })?;
            html.push(&render(bilibi_ui::Page {
                id: "consolidation",
                variant: PageVariant::List,
                body: self.page()?,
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
            "eliminations" => "Eliminations",
            "intercompany" => "Intercompany check",
            _ => "Consolidation",
        })
    }
    fn render<'a>(&'a self, request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let scope = request.scope.ok_or(Error::Unauthorized)?;
            let html = if request.operation == "intercompany" {
                let group_id = request
                    .path
                    .get("id")
                    .and_then(|id| id.parse::<i64>().ok())
                    .filter(|id| *id > 0)
                    .ok_or(Error::NotFound)?;
                let mut state = intercompany::Screen::new(self.clone(), group_id, request.query);
                state
                    .update(LiveRequest {
                        db: request.db,
                        scope,
                        credential: "",
                        input: LiveInput::Refresh,
                    })
                    .await?
                    .html
            } else if request.operation == "eliminations" {
                let group_id = request
                    .path
                    .get("id")
                    .and_then(|id| id.parse::<i64>().ok())
                    .filter(|id| *id > 0)
                    .ok_or(Error::NotFound)?;
                let mut state = eliminations::Screen::new(self.clone(), group_id, request.query);
                state
                    .update(LiveRequest {
                        db: request.db,
                        scope,
                        credential: "",
                        input: LiveInput::Refresh,
                    })
                    .await?
                    .html
            } else {
                let mut state = Screen::new(self.clone());
                state
                    .update(LiveRequest {
                        db: request.db,
                        scope,
                        credential: "",
                        input: LiveInput::Refresh,
                    })
                    .await?
                    .html
            };
            Ok(PageBody {
                html,
                live: true,
                title: None,
            })
        })
    }
    fn mount<'a>(
        &'a self,
        request: PageRequest<'a, Scope>,
    ) -> bilibi_ui::page::MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            if request.operation == "intercompany" {
                let group_id = request
                    .path
                    .get("id")
                    .and_then(|id| id.parse::<i64>().ok())
                    .filter(|id| *id > 0)
                    .ok_or(Error::NotFound)?;
                return Ok(Some(Box::new(intercompany::Screen::new(
                    self.clone(),
                    group_id,
                    request.query,
                )) as Box<dyn LiveState<Scope, Error>>));
            }
            if request.operation == "eliminations" {
                let group_id = request
                    .path
                    .get("id")
                    .and_then(|id| id.parse::<i64>().ok())
                    .filter(|id| *id > 0)
                    .ok_or(Error::NotFound)?;
                return Ok(Some(Box::new(eliminations::Screen::new(
                    self.clone(),
                    group_id,
                    request.query,
                )) as Box<dyn LiveState<Scope, Error>>));
            }
            Ok(Some(
                Box::new(Screen::new(self.clone())) as Box<dyn LiveState<Scope, Error>>
            ))
        })
    }
}

/// The page's alert, shown inside the dialog that raised it.
fn alert_html(id: &str, message: &str) -> Result<Html, Error> {
    if message.is_empty() {
        return Ok(Html::EMPTY);
    }
    render(bilibi_ui::Alert {
        id,
        kind: StatusKind::Error,
        body: Html::text(message),
        ..bilibi_ui::Alert::default()
    })
}
