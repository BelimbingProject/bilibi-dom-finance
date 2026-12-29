//! The Eliminations page of one consolidation group: its adjustment book,
//! the templates kept per group, and the entries prepared, posted and
//! reversed. A person with a role but no company desk keeps it; a prepared
//! entry is posted by a second person.
use super::{render, Pages, Screen as GroupScreen};
use crate::elimination_types::{EntryStatus, LineSide};
use crate::{ConsolidationError, APPROVE, MANAGE};
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::People;
use bilibi_module_registry::contributions::{Access, CompanyScope, Method, Route, ROUTES};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, Page, PageBody, PageFuture,
        PageRequest,
    },
    CommitStates, CommitStatus, FlashGroup, FlashMap, PageVariant,
};
use serde_json::{json, Value};
use std::collections::HashMap;

const ENTRY_LIST: &str = "finance.consolidation.elimination.list";
const BOOK_GET: &str = "finance.consolidation.elimination.book.get";
const BOOK_OPEN: &str = "finance.consolidation.elimination.book.open";
const TEMPLATE_UPDATE: &str = "finance.consolidation.template.update";
const ENTRY_PREPARE: &str = "finance.consolidation.elimination.prepare";
const ENTRY_REPEAT: &str = "finance.consolidation.elimination.repeat";
const ENTRY_POST: &str = "finance.consolidation.elimination.post";
const ENTRY_REVERSE: &str = "finance.consolidation.elimination.reverse";
const ENTRY_REJECT: &str = "finance.consolidation.elimination.reject";

inventory::submit! { Contribution::new(ROUTES, "finance/consolidation.eliminations", Provenance { module: crate::MODULE, source: file!(), line: line!() }, &Route {
    company_scope: CompanyScope::Tenant,
    method: Method::Get, path: "/finance/consolidation/{id}/eliminations", service: super::PAGES,
    operation: "eliminations",
    access: Access::Capability(crate::VIEW), framed: true,
}) }

/// One line of a template while the editor holds it.
#[derive(Clone, Debug, Default)]
pub(super) struct TemplateLineDraft {
    pub line_id: i64,
    pub account_code: String,
    pub side: String,
    pub role: String,
}

/// One line of a prepared entry while the dialog holds it.
#[derive(Clone, Debug, Default)]
pub(super) struct EntryLineDraft {
    pub template_line_id: i64,
    pub account_code: String,
    pub side: String,
    pub counterpart: String,
    pub amount: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Draft {
    pub book_name: String,
    pub currency_code: String,
    pub minor_units: String,
    pub template_name: String,
    pub template_active: bool,
    pub template_lines: Vec<TemplateLineDraft>,
    pub period: String,
    pub description: String,
    pub entry_lines: Vec<EntryLineDraft>,
    pub reject_reason: String,
    pub filter_counterpart: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum EliminationDialog {
    OpenBook,
    EditTemplate { template_id: i64 },
    Prepare { template_id: i64 },
    Repeat,
    Post { entry_id: i64, label: String },
    Reverse { entry_id: i64, label: String },
    Reject { entry_id: i64, label: String },
}

pub(super) struct Screen {
    pub pages: Pages,
    pub group_id: i64,
    pub book: Option<Value>,
    pub templates: Vec<Value>,
    pub members: Vec<Value>,
    pub entries: Vec<Value>,
    pub people: People,
    pub dialog: Option<EliminationDialog>,
    pub draft: Draft,
    pub can_manage: bool,
    pub can_approve: bool,
    pub statuses: CommitStates,
    pub success: String,
    pub alert: String,
    pub field_errors: HashMap<String, String>,
    pub currency_choices: Vec<bilibi_ui::Choice>,
    /// The shared period filter, read as a pair of months.
    pub(super) months: super::period::MonthFilter,
    /// A prepare dialog a link from another page asks for, applied after load.
    pending_prepare: Option<(i64, Option<String>)>,
}

impl Screen {
    pub(super) fn new(pages: Pages, group_id: i64, query: &HashMap<String, String>) -> Self {
        let mut screen = Self {
            pages,
            group_id,
            months: super::period::MonthFilter::new(super::period::ELIMINATIONS, query),
            book: None,
            templates: Vec::new(),
            members: Vec::new(),
            entries: Vec::new(),
            people: People::default(),
            dialog: None,
            can_manage: false,
            can_approve: false,
            statuses: CommitStates::default(),
            success: String::new(),
            alert: String::new(),
            field_errors: HashMap::new(),
            currency_choices: Vec::new(),
            pending_prepare: None,
            draft: Draft::default(),
        };
        screen.apply_query_fields(query);
        screen
    }

    fn apply_query_fields(&mut self, query: &HashMap<String, String>) {
        self.draft.filter_counterpart = query.get("counterpart").cloned().unwrap_or_default();
        if matches!(self.dialog, Some(EliminationDialog::Prepare { .. })) {
            self.dialog = None;
        }
        self.pending_prepare = None;
        if let Some((template, month)) = prepare_target(query) {
            self.prepare_from_link(template, month);
        }
    }

    fn on_params(&mut self, query: &HashMap<String, String>) {
        self.months.on_params(query);
        self.success.clear();
        self.alert.clear();
        self.field_errors.clear();
        self.apply_query_fields(query);
    }

    fn prepare_from_link(&mut self, template_id: i64, period: Option<String>) {
        self.pending_prepare = Some((template_id, period));
    }

    pub(super) fn member_choices(&self) -> Vec<bilibi_ui::Choice> {
        let adjustment = self
            .book
            .as_ref()
            .and_then(|book| book["company_id"].as_i64());
        self.members
            .iter()
            .filter(|member| member["company_id"].as_i64() != adjustment)
            .map(|member| {
                bilibi_ui::Choice::new(
                    member["company_name"].as_str().unwrap_or("Company"),
                    member["member_id"].as_i64().unwrap_or(0).to_string(),
                )
            })
            .collect()
    }

    pub(super) fn company_choices(&self) -> Vec<bilibi_ui::Choice> {
        let mut choices = vec![bilibi_ui::Choice::new("All companies", "")];
        choices.extend(self.members.iter().map(|member| {
            bilibi_ui::Choice::new(
                member["company_name"].as_str().unwrap_or("Company"),
                member["company_id"].as_i64().unwrap_or(0).to_string(),
            )
        }));
        choices
    }

    fn template(&self, id: i64) -> Option<&Value> {
        self.templates
            .iter()
            .find(|template| template["id"].as_i64() == Some(id))
    }

    fn entry(&self, id: i64) -> Option<&Value> {
        self.entries
            .iter()
            .find(|entry| entry["id"].as_i64() == Some(id))
    }

    /// Reads the posted form fields into the draft, so a refusal keeps them.
    fn take_draft(&mut self, payload: &Value) {
        for (key, value) in fields(payload, "book") {
            match key.as_str() {
                "name" => self.draft.book_name = value,
                "currency_code" => self.draft.currency_code = value,
                "minor_units" => self.draft.minor_units = value,
                _ => {}
            }
        }
        for (key, value) in fields(payload, "template") {
            match key.as_str() {
                "name" => self.draft.template_name = value,
                "active" => self.draft.template_active = on(&value),
                other => {
                    if let Some((index, field)) = line_field(other) {
                        if let Some(line) = self.draft.template_lines.get_mut(index as usize) {
                            match field {
                                "account_code" => line.account_code = value,
                                "side" => line.side = value,
                                "role" => line.role = value,
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        for (key, value) in fields(payload, "entry") {
            match key.as_str() {
                "period" => self.draft.period = value,
                "description" => self.draft.description = value,
                other => {
                    if let Some((index, field)) = line_field(other) {
                        if let Some(line) = self.draft.entry_lines.get_mut(index as usize) {
                            match field {
                                "counterpart" => line.counterpart = value,
                                "amount" => line.amount = value,
                                "side" => line.side = value,
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        for (key, value) in fields(payload, "reject") {
            if key == "reason" {
                self.draft.reject_reason = value;
            }
        }
        for (key, value) in fields(payload, "filters") {
            if key == "counterpart" {
                self.draft.filter_counterpart = value;
            }
        }
    }

    pub(super) async fn load(
        &mut self,
        db: &mut Db,
        scope: &Scope,
    ) -> Result<(), ConsolidationError> {
        self.book = match self
            .pages
            .read(db, scope, BOOK_GET, json!({"group_id": self.group_id}))
            .await
        {
            Ok(result) => result.get("book").cloned(),
            Err(ConsolidationError::NotFound) => None,
            Err(error) => return Err(error),
        };
        self.templates = self
            .book
            .as_ref()
            .and_then(|book| book["templates"].as_array())
            .cloned()
            .unwrap_or_default();
        self.members = self
            .book
            .as_ref()
            .and_then(|book| book["members"].as_array())
            .cloned()
            .unwrap_or_default();
        self.entries = if self.book.is_some() {
            let (from, to) = self.months.months();
            let mut input = json!({"group_id": self.group_id, "from": from, "to": to});
            if let Ok(counterpart) = self.draft.filter_counterpart.parse::<i64>() {
                if counterpart > 0 {
                    input["counterpart_company_id"] = json!(counterpart);
                }
            }
            let result = self.pages.read(db, scope, ENTRY_LIST, input).await?;
            result["entries"].as_array().cloned().unwrap_or_default()
        } else {
            Vec::new()
        };
        self.can_manage = self.pages.can(db, scope, MANAGE).await?;
        self.can_approve = self.pages.can(db, scope, APPROVE).await?;
        self.currency_choices = if self.dialog == Some(EliminationDialog::OpenBook) {
            let client = db.get().await.map_err(Error::from)?;
            self.pages
                .currencies
                .choices(&**client, scope)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let ids = self
            .entries
            .iter()
            .flat_map(|entry| [entry["prepared_by"].as_i64(), entry["posted_by"].as_i64()]);
        let client = db.get().await.map_err(Error::from)?;
        self.people = People::read(&self.pages.directory, &**client, scope, ids).await;
        Ok(())
    }

    pub(super) async fn on_event(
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
            "open_book_dialog" => {
                self.dialog = Some(EliminationDialog::OpenBook);
                self.draft.book_name.clear();
                self.draft.currency_code.clear();
                self.draft.minor_units.clear();
            }
            "open_book" => self.open_book(db, scope, credential).await,
            "edit_template" => {
                let Some(id) = payload_id(payload, "template") else {
                    return Err(Error::Invalid);
                };
                let Some(template) = self.template(id).cloned() else {
                    return Err(Error::Invalid);
                };
                self.draft.template_name = text(&template, "name");
                self.draft.template_active = template["active"].as_bool().unwrap_or(true);
                self.draft.template_lines = template["lines"]
                    .as_array()
                    .map(|lines| {
                        lines
                            .iter()
                            .map(|line| TemplateLineDraft {
                                line_id: line["id"].as_i64().unwrap_or(0),
                                account_code: text(line, "account_code"),
                                side: text(line, "side"),
                                role: text(line, "role"),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.dialog = Some(EliminationDialog::EditTemplate { template_id: id });
            }
            "save_template" => self.save_template(db, scope, credential, payload).await,
            "add_template_line" => {
                self.draft.template_lines.push(TemplateLineDraft {
                    line_id: 0,
                    account_code: String::new(),
                    side: LineSide::Debit.as_str().into(),
                    role: crate::LineRole::Other.as_str().into(),
                });
            }
            "remove_template_line" => {
                if let Some(index) = payload_index(payload) {
                    if index < self.draft.template_lines.len() {
                        self.draft.template_lines.remove(index);
                    }
                }
            }
            "add_entry_line" => {
                let Some(template_line_id) = payload_id(payload, "template_line") else {
                    return Err(Error::Invalid);
                };
                let Some(EliminationDialog::Prepare { template_id }) = self.dialog else {
                    return Err(Error::Invalid);
                };
                let Some(template) = self.template(template_id) else {
                    return Err(Error::Invalid);
                };
                let Some(line) = template["lines"].as_array().and_then(|lines| {
                    lines
                        .iter()
                        .find(|line| line["id"].as_i64() == Some(template_line_id))
                }) else {
                    return Err(Error::Invalid);
                };
                self.draft.entry_lines.push(EntryLineDraft {
                    template_line_id,
                    account_code: text(line, "account_code"),
                    side: text(line, "side"),
                    counterpart: String::new(),
                    amount: String::new(),
                });
            }
            "remove_entry_line" => {
                if let Some(index) = payload_index(payload) {
                    if index < self.draft.entry_lines.len() {
                        self.draft.entry_lines.remove(index);
                    }
                }
            }
            "prepare_entry" => {
                let Some(id) = payload_id(payload, "template") else {
                    return Err(Error::Invalid);
                };
                self.open_prepare(id, None);
            }
            "submit_entry" => self.submit_entry(db, scope, credential).await,
            "repeat_dialog" => {
                self.dialog = Some(EliminationDialog::Repeat);
                self.draft.period = self.months.months().0;
            }
            "repeat_month" => self.repeat_month(db, scope, credential).await,
            "ask_post" => {
                let Some(id) = payload_id(payload, "entry") else {
                    return Err(Error::Invalid);
                };
                let label = self.entry(id).map(entry_label).unwrap_or_default();
                self.dialog = Some(EliminationDialog::Post {
                    entry_id: id,
                    label,
                });
            }
            "post_entry" => self.post_entry(db, scope, credential).await,
            "ask_reverse" => {
                let Some(id) = payload_id(payload, "entry") else {
                    return Err(Error::Invalid);
                };
                let label = self.entry(id).map(entry_label).unwrap_or_default();
                self.dialog = Some(EliminationDialog::Reverse {
                    entry_id: id,
                    label,
                });
            }
            "reverse_entry" => self.reverse_entry(db, scope, credential).await,
            "ask_reject" => {
                let Some(id) = payload_id(payload, "entry") else {
                    return Err(Error::Invalid);
                };
                let label = self.entry(id).map(entry_label).unwrap_or_default();
                self.draft.reject_reason.clear();
                self.dialog = Some(EliminationDialog::Reject {
                    entry_id: id,
                    label,
                });
            }
            "reject_entry" => self.reject_entry(db, scope, credential).await,
            "filter" => {}
            "cancel_dialog" => {
                self.dialog = None;
                self.alert.clear();
                self.field_errors.clear();
            }
            _ => {}
        }
        Ok(())
    }

    async fn open_book(&mut self, db: &mut Db, scope: &Scope, credential: &str) {
        let mut input = json!({
            "group_id": self.group_id,
            "name": self.draft.book_name,
            "currency_code": self.draft.currency_code,
        });
        if let Ok(units) = self.draft.minor_units.trim().parse::<i64>() {
            input["minor_units"] = json!(units);
        }
        match self
            .pages
            .submit(db, scope, credential, "open_book", BOOK_OPEN, input)
            .await
        {
            Ok(_) => {
                self.success = "The adjustment book is open.".into();
                self.dialog = None;
            }
            Err(error) => self.note_dialog(error),
        }
    }

    async fn save_template(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) {
        if let Some(toggle) = payload.get("toggle").and_then(Value::as_str) {
            let Some((id, field, value)) = parse_toggle(toggle) else {
                self.alert = "Nothing was changed. Reload the page and try again.".into();
                return;
            };
            let Some(template) = self.template(id).cloned() else {
                self.alert = "That template could not be found. Reload the page.".into();
                return;
            };
            let active = if field == "active" {
                value
            } else {
                return;
            };
            let input = template_input(&template, active);
            match self
                .pages
                .submit(
                    db,
                    scope,
                    credential,
                    "save_template",
                    TEMPLATE_UPDATE,
                    input,
                )
                .await
            {
                Ok(_) => {}
                Err(error) => self.note_dialog(error),
            }
            return;
        }
        let Some(EliminationDialog::EditTemplate { template_id }) = self.dialog else {
            return;
        };
        let lines: Vec<Value> = self
            .draft
            .template_lines
            .iter()
            .map(|line| {
                let mut input = json!({"account_code": line.account_code,
                    "side": line.side, "role": line.role});
                if line.line_id > 0 {
                    input["line_id"] = json!(line.line_id);
                }
                input
            })
            .collect();
        let input = json!({
            "template_id": template_id,
            "name": self.draft.template_name,
            "active": self.draft.template_active,
            "lines": lines,
        });
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "save_template",
                TEMPLATE_UPDATE,
                input,
            )
            .await
        {
            Ok(_) => {
                self.success = "The template is changed.".into();
                self.dialog = None;
            }
            Err(error) => self.note_dialog(error),
        }
    }

    async fn submit_entry(&mut self, db: &mut Db, scope: &Scope, credential: &str) {
        let Some(EliminationDialog::Prepare { template_id }) = self.dialog else {
            return;
        };
        let lines: Vec<Value> = self
            .draft
            .entry_lines
            .iter()
            .map(|line| {
                json!({
                    "template_line_id": line.template_line_id,
                    "counterpart_member_id": line.counterpart.parse::<i64>().unwrap_or(0),
                    "side": line.side,
                    "amount": line.amount.trim(),
                })
            })
            .collect();
        let input = json!({
            "group_id": self.group_id,
            "template_id": template_id,
            "period": self.draft.period,
            "description": self.draft.description,
            "lines": lines,
        });
        match self
            .pages
            .submit(db, scope, credential, "submit_entry", ENTRY_PREPARE, input)
            .await
        {
            Ok(_) => {
                self.success = "The entry is prepared. A second person posts it.".into();
                self.dialog = None;
            }
            Err(error) => self.note_dialog(error),
        }
    }

    async fn repeat_month(&mut self, db: &mut Db, scope: &Scope, credential: &str) {
        let input = json!({"group_id": self.group_id, "period": self.draft.period});
        match self
            .pages
            .submit(db, scope, credential, "repeat_month", ENTRY_REPEAT, input)
            .await
        {
            Ok(result) => {
                let count = result["records"].as_array().map_or(0, Vec::len);
                self.success = format!(
                    "{} entr{} repeated. A second person posts them.",
                    count,
                    if count == 1 { "y" } else { "ies" }
                );
                self.dialog = None;
            }
            Err(error) => self.note_dialog(error),
        }
    }

    async fn post_entry(&mut self, db: &mut Db, scope: &Scope, credential: &str) {
        let Some(EliminationDialog::Post { entry_id, .. }) = self.dialog else {
            return;
        };
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "post_entry",
                ENTRY_POST,
                json!({"entry_id": entry_id}),
            )
            .await
        {
            Ok(_) => {
                self.success = "The entry is posted.".into();
                self.dialog = None;
            }
            Err(error) => self.note_dialog(error),
        }
    }

    async fn reverse_entry(&mut self, db: &mut Db, scope: &Scope, credential: &str) {
        let Some(EliminationDialog::Reverse { entry_id, .. }) = self.dialog else {
            return;
        };
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "reverse_entry",
                ENTRY_REVERSE,
                json!({"entry_id": entry_id}),
            )
            .await
        {
            Ok(_) => {
                self.success = "The reversal is prepared. A second person posts it.".into();
                self.dialog = None;
            }
            Err(error) => self.note_dialog(error),
        }
    }

    async fn reject_entry(&mut self, db: &mut Db, scope: &Scope, credential: &str) {
        let Some(EliminationDialog::Reject { entry_id, .. }) = self.dialog else {
            return;
        };
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "reject_entry",
                ENTRY_REJECT,
                json!({"entry_id": entry_id, "reason": self.draft.reject_reason}),
            )
            .await
        {
            Ok(_) => {
                self.success =
                    "The entry is discarded. Its month is free for a corrected entry.".into();
                self.dialog = None;
            }
            Err(error) => self.note_dialog(error),
        }
    }

    /// Opens the prepare dialog for a template, with the month a link asked
    /// for or the first month of the page's filter.
    fn open_prepare(&mut self, id: i64, period: Option<String>) {
        let Some(template) = self.template(id).cloned() else {
            return;
        };
        self.draft.period = period
            .filter(|period| !period.is_empty())
            .unwrap_or_else(|| self.months.months().0);
        self.draft.description = text(&template, "name");
        self.draft.entry_lines = template["lines"]
            .as_array()
            .map(|lines| {
                lines
                    .iter()
                    .map(|line| EntryLineDraft {
                        template_line_id: line["id"].as_i64().unwrap_or(0),
                        account_code: text(line, "account_code"),
                        side: text(line, "side"),
                        counterpart: String::new(),
                        amount: String::new(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.dialog = Some(EliminationDialog::Prepare { template_id: id });
    }

    fn note_dialog(&mut self, error: ConsolidationError) {
        match error {
            ConsolidationError::Invalid(fields) => {
                let mut messages = Vec::new();
                for field in fields {
                    messages.push(field.message.clone());
                    if field.field != "base" {
                        self.field_errors.insert(field.field.into(), field.message);
                    }
                }
                if !messages.is_empty() {
                    self.alert = messages.join(" ");
                }
                if self.alert.is_empty() && self.field_errors.is_empty() {
                    self.alert = "Nothing was changed. Reload the page and try again.".into();
                }
            }
            ConsolidationError::Unauthorized => self.alert = bilibi_ui::forbidden("do that"),
            ConsolidationError::NotFound => {
                self.alert = "That consolidation record could not be found. Reload the page.".into()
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
            _ => CommitStatus::failure(),
        };
        self.statuses.put(key, status);
    }
}

impl LiveState<Scope, Error> for Screen {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let scope = request.scope;
            self.months.sync(request.db, scope).await?;
            let mut acted = false;
            match request.input {
                LiveInput::Params(query) => self.on_params(query),
                LiveInput::Event(payload) => {
                    if self.months.consume(payload)? {
                        self.success.clear();
                        self.alert.clear();
                    } else {
                        self.on_event(request.db, scope, request.credential, payload)
                            .await?;
                        acted = true;
                    }
                }
                LiveInput::Refresh => {}
            }
            if let Err(error) = self.load(request.db, scope).await {
                self.note_inline("page".into(), error);
            }
            if let Some((template, period)) = self.pending_prepare.take() {
                self.open_prepare(template, period);
            }
            let mut html = render(FlashGroup {
                id: "elimination-flash",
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
                id: "eliminations",
                variant: PageVariant::List,
                body: self.page()?,
                ..bilibi_ui::Page::default()
            })?);
            let mut query = self.months.address();
            if !self.draft.filter_counterpart.is_empty() {
                query.insert("counterpart".into(), self.draft.filter_counterpart.clone());
            }
            if let Some(EliminationDialog::Prepare { template_id }) = self.dialog {
                query.insert("prepare".into(), template_id.to_string());
                if !self.draft.period.is_empty() {
                    query.insert("month".into(), self.draft.period.clone());
                }
            }
            let notice = (acted && !self.alert.is_empty())
                .then(|| (bilibi_ui::StatusKind::Error, self.alert.clone()));
            Ok(LiveBody {
                html: html.to_string(),
                notice,
                query,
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
                let mut state =
                    super::intercompany::Screen::new(self.clone(), group_id, request.query);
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
                let mut state = Screen::new(self.clone(), group_id, request.query);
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
                let mut state = GroupScreen::new(self.clone());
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
                return Ok(Some(Box::new(super::intercompany::Screen::new(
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
                return Ok(Some(
                    Box::new(Screen::new(self.clone(), group_id, request.query))
                        as Box<dyn LiveState<Scope, Error>>,
                ));
            }
            Ok(Some(
                Box::new(GroupScreen::new(self.clone())) as Box<dyn LiveState<Scope, Error>>
            ))
        })
    }
}

fn prepare_target(query: &HashMap<String, String>) -> Option<(i64, Option<String>)> {
    let template = query
        .get("prepare")
        .and_then(|id| id.parse::<i64>().ok())
        .filter(|id| *id > 0)?;
    let month = query
        .get("month")
        .filter(|value| !value.is_empty())
        .cloned()
        .or_else(|| {
            query
                .get("period")
                .filter(|value| crate::elimination_types::parse_period(value).is_some())
                .cloned()
        });
    Some((template, month))
}

/// The fields of one posted form namespace (`form[key]` → `(key, value)`).
fn fields(payload: &Value, form: &str) -> Vec<(String, String)> {
    let Some(object) = payload.as_object() else {
        return Vec::new();
    };
    let prefix = format!("{form}[");
    object
        .iter()
        .filter_map(|(key, value)| {
            let key = key.strip_prefix(&prefix)?.strip_suffix(']')?;
            Some((key.to_owned(), value.as_str()?.to_owned()))
        })
        .collect()
}

/// `line.<id>.<field>` of a dynamic line's form key.
fn line_field(key: &str) -> Option<(i64, &str)> {
    let rest = key.strip_prefix("line.")?;
    let (id, field) = rest.split_once('.')?;
    Some((id.parse().ok()?, field))
}

fn payload_index(payload: &Value) -> Option<usize> {
    payload["index"].as_str()?.parse().ok()
}

fn payload_id(payload: &Value, key: &str) -> Option<i64> {
    payload[key]
        .as_str()
        .and_then(|text| text.parse::<i64>().ok())
        .or_else(|| payload[key].as_i64())
        .filter(|id| *id > 0)
}

fn on(value: &str) -> bool {
    matches!(value, "true" | "on" | "1")
}

/// `template:field:true`.
fn parse_toggle(text: &str) -> Option<(i64, &str, bool)> {
    let mut parts = text.split(':');
    let id = parts.next()?.parse().ok()?;
    let field = parts.next()?;
    let value = on(parts.next()?);
    Some((id, field, value))
}

pub(super) fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub(super) fn id_of(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

pub(super) fn entry_label(entry: &Value) -> String {
    format!(
        "{} · {}",
        text(entry, "period_text"),
        text(entry, "description")
    )
}

fn template_input(template: &Value, active: bool) -> Value {
    json!({
        "template_id": id_of(template, "id"),
        "name": text(template, "name"),
        "active": active,
        "lines": template["lines"].as_array().map(|lines| lines.iter().map(|line| json!({
            "line_id": id_of(line, "id"),
            "account_code": text(line, "account_code"),
            "side": text(line, "side"),
            "role": text(line, "role"),
        })).collect::<Vec<_>>()).unwrap_or_default(),
    })
}

pub(super) fn side_label(text: &str) -> &'static str {
    LineSide::parse(text).map(LineSide::label).unwrap_or("Line")
}

pub(super) fn status_label(text: &str) -> &'static str {
    EntryStatus::parse(text)
        .map(EntryStatus::label)
        .unwrap_or(text_of_status(text))
}

fn text_of_status(text: &str) -> &'static str {
    match text {
        "prepared" => "Prepared",
        "posted" => "Posted",
        "reversed" => "Reversed",
        _ => "Entry",
    }
}
