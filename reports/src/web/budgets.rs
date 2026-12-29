//! The Budgets page of Reports: one company's budget for one fiscal year, a
//! line per account with its annual amount and monthly phasing, and the CSV
//! import of a whole budget. Everything is read and written through the
//! shared operation contracts, never the Reports facade.
use super::{company, render, Pages};
use crate::budget::pick_account;
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::columns::{decimal_mark, number, Sheet};
use bilibi_finance_ledger::{dates, MinorUnits, Money, MANAGE_ACCOUNTS};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Alert, BuiltinColumn, Button, ButtonVariant, Card, Choice, Combobox, CommitStates,
    CommitStatus, ConfirmDialog, EmptyState, Field, FilterToolbar, FlashGroup, FlexColumn, FlexRow,
    FlexTable, Form, Header, Html, IconButton, InlineEdit, InlineField, InputKind, ListColumns,
    Modal, PageVariant, StatusKind, ToolbarControl,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const GET: &str = "finance.reports.budget.get";
const SAVE_LINE: &str = "finance.reports.budget.line.save";
const REMOVE_LINE: &str = "finance.reports.budget.line.remove";
const IMPORT: &str = "finance.reports.budget.import";

#[derive(Clone, Debug, PartialEq)]
enum Dialog {
    Line,
    Months { account_id: i64 },
    Import,
    Remove { account_id: i64, name: String },
}

#[derive(Clone, Debug, Default)]
struct Draft {
    account_id: String,
    annual: String,
    phases: Vec<String>,
    csv: String,
}

/// A refusal's messages by input path; `base` has no field.
type Refusal = Vec<(String, String)>;

fn whole(message: &str) -> Refusal {
    vec![("base".into(), message.into())]
}

fn sentence(refusal: &Refusal) -> String {
    refusal
        .iter()
        .map(|(_, message)| message.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Debug, Default)]
struct ImportPreview {
    rows: Vec<Value>,
    errors: Vec<String>,
}

pub(super) struct Screen {
    pages: Pages,
    query: HashMap<String, String>,
    years: Vec<Value>,
    year_id: Option<i64>,
    book: Option<Value>,
    accounts: Vec<Value>,
    can_manage: bool,
    dialog: Option<Dialog>,
    draft: Draft,
    preview: Option<ImportPreview>,
    statuses: CommitStates,
    success: String,
    alert: String,
    field_errors: HashMap<String, String>,
}

impl Screen {
    pub(super) fn new(pages: Pages) -> Self {
        Self {
            pages,
            query: HashMap::new(),
            years: Vec::new(),
            year_id: None,
            book: None,
            accounts: Vec::new(),
            can_manage: false,
            dialog: None,
            draft: Draft::default(),
            preview: None,
            statuses: CommitStates::default(),
            success: String::new(),
            alert: String::new(),
            field_errors: HashMap::new(),
        }
    }

    /// Keeps the address's fiscal year and filter state, so a bookmarked page
    /// opens the year it names.
    pub(super) fn with_query(mut self, query: HashMap<String, String>) -> Self {
        if let Some(year) = query.get("year").and_then(|text| text.parse::<i64>().ok()) {
            self.year_id = Some(year);
        }
        self.query = query;
        self
    }

    fn units(&self) -> MinorUnits {
        let places = self
            .book
            .as_ref()
            .and_then(|book| book["minor_units"].as_i64())
            .unwrap_or(2);
        MinorUnits::new(places).unwrap_or_else(|| MinorUnits::new(2).expect("two places"))
    }

    fn lines(&self) -> Vec<Value> {
        self.book
            .as_ref()
            .and_then(|book| book["lines"].as_array())
            .cloned()
            .unwrap_or_default()
    }

    fn months(&self) -> Vec<Value> {
        self.book
            .as_ref()
            .and_then(|book| book["months"].as_array())
            .cloned()
            .unwrap_or_default()
    }

    fn month_count(&self) -> usize {
        self.months().len()
    }

    async fn read(
        &self,
        db: &mut Db,
        scope: &Scope,
        key: &str,
        input: &Value,
    ) -> Result<Value, Error> {
        let value = self
            .pages
            .contracts
            .read(db, scope, key, input)
            .await
            .map_err(|error| match error {
                bilibi_agent_api::Error::Forbidden => Error::Forbidden,
                bilibi_agent_api::Error::NotFound => Error::NotFound,
                _ => Error::Internal,
            })?;
        Ok(value["result"].clone())
    }

    async fn submit(
        &self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        contract: &'static str,
        input: Value,
    ) -> Result<Value, Refusal> {
        let call = bilibi_agent_api::page::Call {
            scope,
            credential,
            service: "finance/reports.pages",
            event,
            contract,
        };
        match self.pages.contracts.submit(db, &call, input).await {
            Ok(value) => Ok(value["result"].clone()),
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => Err(fields
                .into_iter()
                .map(|(field, messages)| (field, messages.join(" ")))
                .collect()),
            Err(bilibi_agent_api::Error::Forbidden) => Err(whole(&bilibi_ui::forbidden("do that"))),
            Err(bilibi_agent_api::Error::NotFound) => {
                Err(whole("That record could not be found. Reload the page."))
            }
            Err(_) => Err(whole("Nothing was changed. Reload the page and try again.")),
        }
    }

    /// Puts each message beside its field when the open dialog draws it, and
    /// the rest in the dialog's alert.
    fn refuse(&mut self, refusal: Refusal) {
        let months = self.month_count();
        let mut rest = Vec::new();
        for (field, message) in refusal {
            let drawn = match self.dialog {
                Some(Dialog::Line) => field == "account_id" || field == "annual",
                Some(Dialog::Months { .. }) => field
                    .strip_prefix("months.")
                    .and_then(|number| number.parse::<usize>().ok())
                    .is_some_and(|number| (1..=months).contains(&number)),
                _ => false,
            };
            if drawn {
                self.field_errors.insert(field, message);
            } else {
                rest.push((field, message));
            }
        }
        self.alert = sentence(&rest);
    }

    fn open_months(&mut self, account_id: i64) {
        if let Some(line) = self.line(account_id) {
            self.draft.phases = line["phases"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|amount| amount.as_str().unwrap_or_default().to_owned())
                .collect();
            self.draft.account_id = account_id.to_string();
            self.dialog = Some(Dialog::Months { account_id });
        }
    }

    async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<(), Error> {
        let company = company(scope)?;
        let today;
        self.can_manage = {
            let client = db.get().await?;
            today =
                bilibi_datetime::company_today(&**client, scope, scope.current_company()).await?;
            bilibi_company::authorize_work_target(&**client, scope, company, MANAGE_ACCOUNTS)
                .await
                .is_ok()
        };
        let mut input = json!({"company_id": company, "page_size": 100});
        let mut years = Vec::new();
        loop {
            let page = self
                .read(db, scope, "finance.ledger.fiscal_year.list", &input)
                .await?;
            years.extend(page["records"].as_array().cloned().unwrap_or_default());
            match page["next_after_start_date"].as_str() {
                Some(date) => input["after_start_date"] = json!(date),
                None => break,
            }
        }
        self.years = years;
        if self.year_id.is_none_or(|id| {
            !self
                .years
                .iter()
                .any(|year| year["id"].as_i64() == Some(id))
        }) {
            self.year_id = self
                .years
                .iter()
                .find(|year| {
                    let start = year["start_date"]
                        .as_str()
                        .and_then(|t| t.parse::<jiff::civil::Date>().ok());
                    let end = year["end_date"]
                        .as_str()
                        .and_then(|t| t.parse::<jiff::civil::Date>().ok());
                    matches!((start, end), (Some(start), Some(end)) if start <= today && today <= end)
                })
                .or_else(|| self.years.last())
                .and_then(|year| year["id"].as_i64());
        }
        let mut after_code: Option<String> = None;
        self.accounts.clear();
        loop {
            let mut input = json!({"company_id": company, "page_size": 100});
            if let Some(code) = &after_code {
                input["after_code"] = json!(code);
            }
            let page = self
                .read(db, scope, "finance.ledger.account.list", &input)
                .await?;
            self.accounts
                .extend(page["records"].as_array().cloned().unwrap_or_default());
            match page["next_after_code"].as_str() {
                Some(code) => after_code = Some(code.to_owned()),
                None => break,
            }
        }
        self.book = match self.year_id {
            Some(year) => {
                let value = self
                    .read(
                        db,
                        scope,
                        GET,
                        &json!({"company_id": company, "fiscal_year_id": year}),
                    )
                    .await?;
                Some(value["book"].clone())
            }
            None => None,
        };
        if let Some(year) = self.year_id {
            self.query.insert("year".into(), year.to_string());
        }
        Ok(())
    }

    fn account(&self, id: i64) -> Option<&Value> {
        self.accounts.iter().find(|a| a["id"].as_i64() == Some(id))
    }

    fn line(&self, account_id: i64) -> Option<Value> {
        self.lines()
            .into_iter()
            .find(|line| line["account_id"].as_i64() == Some(account_id))
    }

    async fn on_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) -> Result<(), Error> {
        let kind = payload["type"].as_str().unwrap_or_default();
        self.success.clear();
        self.alert.clear();
        self.field_errors.clear();
        match kind {
            "budget_year" => {
                let values = params::string_values_checked(payload, params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                if let Some(year) = values
                    .get("filters[year]")
                    .and_then(|text| text.parse::<i64>().ok())
                {
                    self.year_id = Some(year);
                    self.query.insert("year".into(), year.to_string());
                }
                let _ = self.load(db, scope).await;
            }
            "open_line" => {
                self.dialog = Some(Dialog::Line);
                self.draft = Draft::default();
            }
            "open_months" => {
                let Some(account_id) = payload["account"].as_str().and_then(|t| t.parse().ok())
                else {
                    return Ok(());
                };
                self.open_months(account_id);
            }
            "open_import" => {
                self.dialog = Some(Dialog::Import);
                self.draft.csv.clear();
                self.preview = None;
            }
            "ask_remove" => {
                let Some(account_id) = payload["account"].as_str().and_then(|t| t.parse().ok())
                else {
                    return Ok(());
                };
                let name = self
                    .account(account_id)
                    .and_then(|a| a["name"].as_str())
                    .unwrap_or("this account")
                    .to_owned();
                self.dialog = Some(Dialog::Remove { account_id, name });
            }
            "cancel_dialog" => self.dialog = None,
            "submit_line" => self.submit_line(db, scope, credential, payload).await,
            "submit_phases" => self.submit_phases(db, scope, credential, payload).await,
            "save_annual" => self.save_annual(db, scope, credential, payload).await,
            "confirm_remove" => self.remove_line(db, scope, credential).await,
            "edit_import" => self.edit_import(payload),
            "check_import" => self.check_import(payload),
            "import_budget" => self.import_budget(db, scope, credential).await,
            _ => {}
        }
        Ok(())
    }

    async fn submit_line(&mut self, db: &mut Db, scope: &Scope, credential: &str, payload: &Value) {
        let values = match params::form_values_checked(payload, "line", params::FIELD_LIMIT) {
            Ok(values) => values,
            Err(long) => {
                self.alert = long.to_string();
                return;
            }
        };
        let account = values.get("account_id").cloned().unwrap_or_default();
        let annual = values.get("annual").cloned().unwrap_or_default();
        self.draft.account_id = account.clone();
        self.draft.annual = annual.clone();
        if let Some(account_id) = account
            .parse::<i64>()
            .ok()
            .filter(|id| self.line(*id).is_some())
        {
            self.open_months(account_id);
            self.alert = "That account already has a budget line. Change it here.".into();
            return;
        }
        match self
            .submit(
                db,
                scope,
                credential,
                "submit_line",
                SAVE_LINE,
                json!({
                    "company_id": company(scope).unwrap_or_default(),
                    "fiscal_year_id": self.year_id.unwrap_or_default(),
                    "account_id": account.parse::<i64>().unwrap_or_default(),
                    "annual": annual,
                }),
            )
            .await
        {
            Err(refusal) => self.refuse(refusal),
            Ok(_) => {
                self.success = "The budget line is kept.".into();
                self.dialog = None;
                let _ = self.load(db, scope).await;
            }
        }
    }

    async fn submit_phases(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
    ) {
        let values = match params::form_values_checked(payload, "phases", params::FIELD_LIMIT) {
            Ok(values) => values,
            Err(long) => {
                self.alert = long.to_string();
                return;
            }
        };
        let Some(Dialog::Months { account_id }) = self.dialog else {
            return;
        };
        let months: Vec<String> = (1..=self.month_count())
            .map(|month| {
                values
                    .get(&month.to_string())
                    .cloned()
                    .unwrap_or_else(|| "0".into())
            })
            .collect();
        self.draft.phases = months.clone();
        match self
            .submit(
                db,
                scope,
                credential,
                "submit_phases",
                SAVE_LINE,
                json!({
                    "company_id": company(scope).unwrap_or_default(),
                    "fiscal_year_id": self.year_id.unwrap_or_default(),
                    "account_id": account_id,
                    "months": months,
                }),
            )
            .await
        {
            Err(refusal) => self.refuse(refusal),
            Ok(_) => {
                self.success = "The monthly phasing is kept.".into();
                self.dialog = None;
                let _ = self.load(db, scope).await;
            }
        }
    }

    async fn save_annual(&mut self, db: &mut Db, scope: &Scope, credential: &str, payload: &Value) {
        let values = match params::string_values_checked(payload, params::FIELD_LIMIT) {
            Ok(values) => values,
            Err(long) => {
                self.alert = long.to_string();
                return;
            }
        };
        let Some(account_id) = values.get("id").and_then(|t| t.parse::<i64>().ok()) else {
            return;
        };
        let value = values.get("value").cloned().unwrap_or_default();
        let key = format!("line-{account_id}-annual");
        if let Err(refusal) = self
            .submit(
                db,
                scope,
                credential,
                "save_annual",
                SAVE_LINE,
                json!({
                    "company_id": company(scope).unwrap_or_default(),
                    "fiscal_year_id": self.year_id.unwrap_or_default(),
                    "account_id": account_id,
                    "annual": value,
                }),
            )
            .await
        {
            let message = sentence(&refusal);
            self.statuses.put(key, CommitStatus::Error(message.clone()));
            self.alert = message;
        } else {
            self.statuses.put(key, CommitStatus::Saved);
            let _ = self.load(db, scope).await;
        }
    }

    async fn remove_line(&mut self, db: &mut Db, scope: &Scope, credential: &str) {
        let Some(Dialog::Remove { account_id, .. }) = self.dialog else {
            return;
        };
        if let Err(refusal) = self
            .submit(
                db,
                scope,
                credential,
                "confirm_remove",
                REMOVE_LINE,
                json!({
                    "company_id": company(scope).unwrap_or_default(),
                    "fiscal_year_id": self.year_id.unwrap_or_default(),
                    "account_id": account_id,
                }),
            )
            .await
        {
            self.dialog = None;
            self.refuse(refusal);
        } else {
            self.success = "The budget line is removed.".into();
            self.dialog = None;
            let _ = self.load(db, scope).await;
        }
    }

    /// Keeps the typed table; a changed one must be checked again.
    fn edit_import(&mut self, payload: &Value) {
        let values = match params::form_values_checked(payload, "import", 256 * 1024) {
            Ok(values) => values,
            Err(_) => {
                self.preview = None;
                self.alert = "The pasted table is too long. Keep it under 128 KiB.".into();
                return;
            }
        };
        let text = values.get("csv").cloned().unwrap_or_default();
        if text != self.draft.csv {
            self.draft.csv = text;
            self.preview = None;
        }
    }

    fn check_import(&mut self, payload: &Value) {
        self.edit_import(payload);
        if !self.alert.is_empty() {
            return;
        }
        match read_table(&self.draft.csv, &self.month_headings(), &self.accounts) {
            Ok(preview) => self.preview = Some(preview),
            Err(message) => {
                self.preview = None;
                self.alert = message;
            }
        }
    }

    /// Each month's import heading, `YYYY-MM`.
    fn month_headings(&self) -> Vec<String> {
        self.months()
            .iter()
            .map(|month| {
                month["from"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(7)
                    .collect()
            })
            .collect()
    }

    async fn import_budget(&mut self, db: &mut Db, scope: &Scope, credential: &str) {
        let Some(preview) = &self.preview else {
            self.alert = "Check the table first.".into();
            return;
        };
        if !preview.errors.is_empty() {
            self.alert = "Correct the rows the check named, then check again.".into();
            return;
        }
        let input = json!({
            "company_id": company(scope).unwrap_or_default(),
            "fiscal_year_id": self.year_id.unwrap_or_default(),
            "rows": preview.rows,
        });
        match self
            .submit(db, scope, credential, "import_budget", IMPORT, input)
            .await
        {
            Ok(_) => {
                self.success = format!("{} budget lines imported.", preview.rows.len());
                self.dialog = None;
                self.preview = None;
                let _ = self.load(db, scope).await;
            }
            Err(refusal) => self.refuse(refusal),
        }
    }

    fn render(&mut self) -> Result<String, Error> {
        let units = self.units();
        let mut body = render(Header {
            title: Html::text("Budgets"),
            subtitle: "",
            actions: if self.can_manage {
                let mut actions = render(Button {
                    id: "budget-new-line",
                    button_type: "button",
                    event: "open_line",
                    variant: ButtonVariant::Primary,
                    body: Html::text("Add budget line"),
                    ..Button::default()
                })?;
                actions.push(&render(Button {
                    id: "budget-import",
                    button_type: "button",
                    event: "open_import",
                    body: Html::text("Import CSV"),
                    ..Button::default()
                })?);
                actions
            } else {
                Html::EMPTY
            },
            ..Header::default()
        })?;
        body.push(&self.year_toolbar()?);
        if self.years.is_empty() {
            body.push(&render(
                EmptyState::missing(
                    "No fiscal year yet.",
                    "Open a fiscal year in the ledger first; a budget is kept per fiscal year.",
                )
                .id("budget-no-fiscal-year")
                .action(render(Button {
                    id: "budget-go-fiscal-years",
                    href: "/finance/ledger/fiscal-years",
                    body: Html::text("Go to fiscal years"),
                    ..Button::default()
                })?),
            )?);
        } else if self.lines().is_empty() {
            let mut empty = EmptyState::missing(
                "No budget for this year yet.",
                "Enter one line per account, or import a CSV of monthly amounts from the template.",
            )
            .id("budget-empty");
            if self.can_manage {
                empty = empty.action(render(Button {
                    id: "budget-empty-add",
                    button_type: "button",
                    event: "open_line",
                    variant: ButtonVariant::Primary,
                    body: Html::text("Add the first line"),
                    ..Button::default()
                })?);
            }
            body.push(&render(empty)?);
        } else {
            body.push(&self.summary(units)?);
            body.push(&self.table(units)?);
        }
        if let Some(dialog) = &self.dialog {
            body.push(&match dialog {
                Dialog::Line => self.line_dialog()?,
                Dialog::Months { account_id } => self.months_dialog(*account_id)?,
                Dialog::Import => self.import_dialog()?,
                Dialog::Remove {
                    account_id: _,
                    name,
                } => render(ConfirmDialog {
                    id: "budget-remove-modal",
                    consequence: "Remove this budget line?",
                    detail: name,
                    confirm: "Remove",
                    working: "Removing…",
                    confirm_event: "confirm_remove",
                    cancel_event: "cancel_dialog",
                })?,
            });
        }
        let mut flash = bilibi_ui::NO_FLASH;
        if !self.success.is_empty() {
            flash.success = &self.success;
        }
        if !self.alert.is_empty() && self.dialog.is_none() {
            flash.error = &self.alert;
        }
        let mut page = render(FlashGroup {
            id: "budget-flash",
            flash,
        })?;
        page.push(&render(bilibi_ui::Page {
            id: "budgets",
            variant: PageVariant::List,
            body,
            ..bilibi_ui::Page::default()
        })?);
        Ok(page.to_string())
    }

    fn year_toolbar(&self) -> Result<Html, Error> {
        let choices: Vec<Choice> = self
            .years
            .iter()
            .map(|year| {
                let label = format!(
                    "{} – {}",
                    dates::display_text(year["start_date"].as_str().unwrap_or_default()),
                    dates::display_text(year["end_date"].as_str().unwrap_or_default())
                );
                let choice =
                    Choice::new(label, year["id"].as_i64().unwrap_or_default().to_string());
                match year["status"].as_str() {
                    Some("open") | None => choice,
                    Some(status) => choice.detail(status),
                }
            })
            .collect();
        let selected = self.year_id.map(|id| id.to_string()).unwrap_or_default();
        let mut toolbar = FilterToolbar::new(
            "budget-year",
            vec![ToolbarControl::select(
                "budget-year-choice",
                "year",
                "Fiscal year",
                &selected,
                choices,
            )],
        );
        toolbar.event = "budget_year";
        render(toolbar)
    }

    fn summary(&self, units: MinorUnits) -> Result<Html, Error> {
        let lines = self.lines().len();
        let total = |key: &str| money_text(self.book.as_ref().map(|book| &book[key]), units);
        let currency = self
            .book
            .as_ref()
            .and_then(|b| b["currency_code"].as_str())
            .unwrap_or_default();
        render(Card {
            id: "budget-summary",
            title: "Annual budget",
            body: Html::raw(format!(
                "<p class=\"text-sm text-ink-muted\">{lines} account{} · income <span class=\"font-medium text-ink\">{} {currency}</span> · expense <span class=\"font-medium text-ink\">{} {currency}</span> · net result <span class=\"font-medium text-ink\">{} {currency}</span></p>",
                if lines == 1 { "" } else { "s" },
                total("income_annual"),
                total("expense_annual"),
                total("net_annual"),
            )),
            ..Card::default()
        })
    }

    fn table(&self, units: MinorUnits) -> Result<Html, Error> {
        let lines = self.lines();
        let columns = ListColumns::mount(
            "budget-lines",
            vec![
                BuiltinColumn::new("account", "Account"),
                BuiltinColumn::new("annual", "Annual budget"),
                BuiltinColumn::new("phasing", "Monthly phasing"),
                BuiltinColumn::new("actions", "Actions"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let mut rows = Vec::with_capacity(lines.len());
        for line in &lines {
            let id = line["account_id"].as_i64().unwrap_or_default();
            let code = line["code"].as_str().unwrap_or_default();
            let name = line["name"].as_str().unwrap_or_default();
            let mut row = FlexRow::new(id.to_string());
            row.slots
                .insert("account".into(), account_name(name, code)?);
            row.slots.insert(
                "annual".into(),
                self.annual_editor(id, line["annual"].as_str().unwrap_or_default())?,
            );
            row.slots.insert("phasing".into(), {
                let phases: Vec<String> = line["phases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|amount| amount.as_str().unwrap_or_default().to_owned())
                    .collect();
                let labels: Vec<String> = self
                    .months()
                    .iter()
                    .map(|month| month["label"].as_str().unwrap_or_default().to_owned())
                    .collect();
                Html::text(&phasing_text(&phases, &labels, units))
            });
            row.slots.insert(
                "actions".into(),
                if self.can_manage {
                    let months = render(Button {
                        id: &format!("budget-{id}-months"),
                        button_type: "button",
                        event: "open_months",
                        name: "account",
                        value: &id.to_string(),
                        body: Html::text("Months"),
                        ..Button::default()
                    })?;
                    let remove = render(IconButton {
                        id: &format!("budget-{id}-remove"),
                        title: "Remove budget line",
                        button_type: "button",
                        event: "ask_remove",
                        name: "account",
                        value: &id.to_string(),
                        ..IconButton::new("delete", "Remove")
                    })?;
                    Html::raw(format!(
                        "<div class=\"flex items-center justify-end gap-1\">{}{}</div>",
                        months.as_str(),
                        remove.as_str()
                    ))
                } else {
                    Html::EMPTY
                },
            );
            rows.push(row);
        }
        let mut table = FlexTable::new("budget-lines-table", columns.flex_columns(), rows);
        table.caption = "Budget lines";
        table.framed = false;
        table.empty = Some(bilibi_ui::TableEmpty::Content(Html::text(
            "No budget line yet.",
        )));
        render(table)
    }

    fn annual_editor(&self, account_id: i64, annual: &str) -> Result<Html, Error> {
        let key = format!("line-{account_id}-annual");
        let units = self.units();
        let shown = Decimal::from_str_exact(annual)
            .ok()
            .and_then(|amount| Money::new(amount, units).ok())
            .map(|amount| amount.shown(units))
            .unwrap_or_else(|| annual.to_owned());
        let mut field = InlineField::new(
            format!("budget-{account_id}-annual"),
            "annual",
            "Annual budget",
            shown,
        )
        .version(0)
        .status(self.statuses.get(&key));
        field.save_event = "save_annual".into();
        field.id_value = account_id.to_string();
        if !self.can_manage {
            field = field.readonly();
        }
        render(InlineEdit { field })
    }

    fn line_dialog(&self) -> Result<Html, Error> {
        let choices: Vec<Choice> = self
            .accounts
            .iter()
            .filter(|a| postable(a))
            .filter_map(|a| {
                Some(
                    Choice::new(a["name"].as_str()?, a["id"].as_i64()?.to_string())
                        .detail(a["code"].as_str()?),
                )
            })
            .collect();
        let mut fields = render(
            Combobox::new("budget-line-account", "line[account_id]")
                .label("Account *")
                .aria_label("Account")
                .value(&self.draft.account_id)
                .options(choices)
                .placeholder("Search by name or code")
                .errors(
                    self.field_errors
                        .get("account_id")
                        .cloned()
                        .into_iter()
                        .collect(),
                ),
        )?;
        fields.push(&render(
            Field::in_form("line", "annual")
                .attr("inputmode", "decimal")
                .label("Annual amount *")
                .value(&self.draft.annual)
                .hint("Split evenly by month (edit single months afterwards with Months).")
                .errors(
                    self.field_errors
                        .get("annual")
                        .cloned()
                        .into_iter()
                        .collect(),
                ),
        )?);
        let body = Html::raw(format!(
            "{}{}",
            self.alert_html("budget-line-alert")?.as_str(),
            fields.as_str()
        ));
        render(Modal {
            id: "budget-line-modal",
            title: "Add a budget line",
            cancel_event: "cancel_dialog",
            body: render(Form {
                id: "budget-line-form",
                event: "submit_line",
                class: "mt-4",
                body,
                actions: dialog_actions("budget-line-cancel", "Add line")?,
                ..Form::default()
            })?,
            ..Modal::default()
        })
    }

    fn months_dialog(&self, account_id: i64) -> Result<Html, Error> {
        let months = self.months();
        let name = self
            .line(account_id)
            .map(|line| {
                format!(
                    "{} · {}",
                    line["name"].as_str().unwrap_or_default(),
                    line["code"].as_str().unwrap_or_default()
                )
            })
            .unwrap_or_else(|| "this account".into());
        let mut fields = Html::raw(format!(
            "<input type=\"hidden\" name=\"phases[account_id]\" value=\"{account_id}\">"
        ));
        for (index, month) in months.iter().enumerate() {
            let number = index + 1;
            let value = self
                .draft
                .phases
                .get(index)
                .cloned()
                .unwrap_or_else(|| "0".into());
            fields.push(&render(
                Field::in_form("phases", &number.to_string())
                    .attr("inputmode", "decimal")
                    .label(month["label"].as_str().unwrap_or("Month"))
                    .value(value)
                    .errors(
                        self.field_errors
                            .get(&format!("months.{number}"))
                            .cloned()
                            .into_iter()
                            .collect(),
                    ),
            )?);
        }
        let body = Html::raw(format!(
            "{}{}",
            self.alert_html("budget-months-alert")?.as_str(),
            fields.as_str()
        ));
        render(Modal {
            id: "budget-months-modal",
            title: "Monthly phasing",
            description: &format!(
                "{name}: one amount per month; their total is the annual amount."
            ),
            cancel_event: "cancel_dialog",
            body: render(Form {
                id: "budget-months-form",
                event: "submit_phases",
                class: "mt-4",
                body,
                actions: dialog_actions("budget-months-cancel", "Keep phasing")?,
                ..Form::default()
            })?,
            ..Modal::default()
        })
    }

    fn import_dialog(&self) -> Result<Html, Error> {
        let mut fields = render(
            Field::in_form("import", "csv")
                .kind(InputKind::Textarea)
                .label("Budget CSV *")
                .value(&self.draft.csv)
                .hint("Use template headings (account, then months, blank means zero).")
                .attr("rows", "10"),
        )?;
        fields.push(&render(Button {
            id: "budget-import-template",
            href: &format!(
                "/finance/reports/budgets/{}/template.csv",
                self.year_id.unwrap_or_default()
            ),
            body: Html::text("Download template"),
            ..Button::default()
        })?);
        if let Some(preview) = &self.preview {
            fields.push(&render_import_preview(preview, &self.month_headings())?);
        }
        let mut body = self.alert_html("budget-import-alert")?;
        body.push(&fields);
        let mut actions = render(Button {
            id: "budget-import-cancel",
            button_type: "button",
            event: "cancel_dialog",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: "budget-import-check",
            button_type: "submit",
            variant: if self
                .preview
                .as_ref()
                .is_some_and(|preview| preview.errors.is_empty() && !preview.rows.is_empty())
            {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Primary
            },
            body: Html::text("Check the table"),
            ..Button::default()
        })?);
        if self
            .preview
            .as_ref()
            .is_some_and(|preview| preview.errors.is_empty() && !preview.rows.is_empty())
        {
            actions.push(&render(Button {
                id: "budget-import-commit",
                button_type: "button",
                event: "import_budget",
                variant: ButtonVariant::Primary,
                body: Html::text("Import"),
                ..Button::default()
            })?);
        }
        render(Modal {
            id: "budget-import-modal",
            title: "Import a budget",
            description:
                "Paste a CSV: it is checked first and nothing is kept until you import it.",
            cancel_event: "cancel_dialog",
            body: Form {
                id: "budget-import-form",
                event: "edit_import",
                change: true,
                class: "mt-4",
                body,
                actions: actions_row(actions)?,
            }
            .submit_event("check_import")
            .map_err(|_| Error::Internal)?,
            ..Modal::default()
        })
    }

    fn alert_html(&self, id: &str) -> Result<Html, Error> {
        if self.alert.is_empty() {
            return Ok(Html::EMPTY);
        }
        render(Alert {
            id,
            kind: StatusKind::Error,
            body: Html::text(&self.alert),
            ..Alert::default()
        })
    }
}

impl LiveState<Scope, Error> for Screen {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let scope = request.scope;
            let mut notice = None;
            match request.input {
                LiveInput::Event(payload) => {
                    self.on_event(request.db, scope, request.credential, payload)
                        .await?;
                    if !self.alert.is_empty() {
                        notice = Some((StatusKind::Error, self.alert.clone()));
                    }
                }
                LiveInput::Params(query) => {
                    self.query = query.clone();
                    if let Some(year) = self
                        .query
                        .get("year")
                        .and_then(|text| text.parse::<i64>().ok())
                    {
                        self.year_id = Some(year);
                    }
                    self.load(request.db, scope).await?;
                }
                LiveInput::Refresh => self.load(request.db, scope).await?,
            }
            Ok(LiveBody {
                html: self.render()?,
                query: self.query.clone(),
                notice,
                ..LiveBody::default()
            })
        })
    }
}

/// Mounts the Budgets route in the shared Reports page service.
pub(super) fn state(pages: Pages) -> Screen {
    Screen::new(pages)
}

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
    actions_row(buttons)
}

fn actions_row(buttons: Html) -> Result<Html, Error> {
    render(Actions { buttons })
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="ml-auto flex flex-wrap items-center justify-end gap-2">{{ buttons }}</div>"#,
    ext = "html"
)]
struct Actions {
    buttons: Html,
}

fn account_name(name: &str, code: &str) -> Result<Html, Error> {
    render(AccountName { name, code })
}

#[derive(askama::Template)]
#[template(
    source = r#"<span class="font-medium">{{ name }}</span> <span class="text-ink-muted italic">{{ code }}</span>"#,
    ext = "html"
)]
struct AccountName<'a> {
    name: &'a str,
    code: &'a str,
}

fn money_text(value: Option<&Value>, units: MinorUnits) -> String {
    let amount = value
        .and_then(Value::as_str)
        .and_then(|text| Decimal::from_str_exact(text).ok())
        .unwrap_or_default();
    Money::display_decimal(amount, units)
}

fn phasing_text(phases: &[String], labels: &[String], units: MinorUnits) -> String {
    let amounts: Vec<Decimal> = phases
        .iter()
        .map(|text| Decimal::from_str_exact(text).unwrap_or_default())
        .collect();
    if amounts.is_empty() {
        return String::new();
    }
    let first = amounts[0];
    if amounts.iter().all(|amount| *amount == first) {
        return format!("Every month: {}", Money::display_decimal(first, units));
    }
    let mut parts = Vec::new();
    for (index, amount) in amounts.iter().enumerate().take(3) {
        let label = labels
            .get(index)
            .and_then(|label| label.split(' ').next())
            .map(|month| month.chars().take(3).collect::<String>())
            .unwrap_or_else(|| format!("M{}", index + 1));
        parts.push(format!(
            "{label} {}",
            Money::display_decimal(*amount, units)
        ));
    }
    if amounts.len() > 3 {
        parts.push(format!("… +{} months", amounts.len() - 3));
    }
    parts.join(" · ")
}

fn postable(account: &Value) -> bool {
    account["is_group"].as_bool() != Some(true) && account["active"].as_bool() != Some(false)
}

fn render_import_preview(preview: &ImportPreview, months: &[String]) -> Result<Html, Error> {
    let mut html = Html::EMPTY;
    if !preview.rows.is_empty() {
        let columns = std::iter::once("account")
            .chain(months.iter().map(String::as_str))
            .enumerate()
            .map(|(index, heading)| {
                let mut column = FlexColumn::new(&format!("c{index}"), heading, heading);
                column.sortable = false;
                column.removable = false;
                column.align_right = index > 0;
                column
            })
            .collect();
        let rows = preview
            .rows
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let mut row = FlexRow::new(index.to_string());
                let cells = std::iter::once(&line["account"])
                    .chain(line["months"].as_array().into_iter().flatten());
                for (column, cell) in cells.enumerate() {
                    row.slots.insert(
                        format!("c{column}"),
                        Html::text(cell.as_str().unwrap_or_default()),
                    );
                }
                row
            })
            .collect();
        let mut table = FlexTable::new("budget-import-preview", columns, rows);
        table.caption = "Rows to import";
        table.framed = false;
        html.push(&render(table)?);
    }
    if preview.errors.is_empty() {
        html.push(&Html::raw(format!(
            "<p class=\"text-sm\">{} line{} ready to import.</p>",
            preview.rows.len(),
            if preview.rows.len() == 1 { "" } else { "s" }
        )));
    } else {
        let errors = preview
            .errors
            .iter()
            .map(|error| format!("<li>{}</li>", Html::text(error)))
            .collect::<Vec<_>>()
            .join("");
        html.push(&Html::raw(format!(
            "<ul class=\"text-sm text-danger\">{errors}</ul>"
        )));
    }
    Ok(html)
}

/// Reads a table with exactly the template's headings; `months` are its month
/// headings in order, whatever order the table has them in.
fn read_table(text: &str, months: &[String], accounts: &[Value]) -> Result<ImportPreview, String> {
    if text.trim().is_empty() {
        return Err("Paste the budget table first.".into());
    }
    let sheet = Sheet::read(text).map_err(|error| error.to_string())?;
    let Some((headings, data)) = sheet.rows.split_first() else {
        return Err("The table has no rows.".into());
    };
    let expected: Vec<&str> = std::iter::once("account")
        .chain(months.iter().map(String::as_str))
        .collect();
    let (mut unknown, mut duplicated) = (Vec::new(), Vec::new());
    for (index, heading) in headings.iter().enumerate() {
        if !expected.contains(&heading.as_str()) {
            unknown.push(if heading.is_empty() {
                "(blank)"
            } else {
                heading
            });
        } else if headings[..index].contains(heading) {
            duplicated.push(heading.as_str());
        }
    }
    let missing: Vec<&str> = expected
        .iter()
        .copied()
        .filter(|wanted| !headings.iter().any(|heading| heading == wanted))
        .collect();
    let wrong: Vec<String> = [
        ("Unknown", unknown),
        ("Duplicated", duplicated),
        ("Missing", missing),
    ]
    .into_iter()
    .filter(|(_, names)| !names.is_empty())
    .map(|(kind, names)| format!("{kind}: {}.", names.join(", ")))
    .collect();
    if !wrong.is_empty() {
        return Err(format!("Use the template's headings. {}", wrong.join(" ")));
    }
    if data.is_empty() {
        return Err("The table has headings but no lines.".into());
    }
    let columns: Vec<usize> = expected
        .iter()
        .filter_map(|wanted| headings.iter().position(|heading| heading == wanted))
        .collect();
    let mark = decimal_mark(
        data.iter()
            .flat_map(|row| columns[1..].iter().filter_map(|column| row.get(*column)))
            .map(String::as_str),
    );
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    let mut named = HashSet::new();
    let filled = data
        .iter()
        .filter(|row| row.iter().any(|cell| !cell.is_empty()));
    for (index, row) in filled.enumerate() {
        let line_number = index + 1;
        if row.len() != headings.len() {
            errors.push(format!(
                "Row {line_number}: it has {} cells and the headings have {}. Put an amount with commas in quotes.",
                row.len(),
                headings.len()
            ));
            continue;
        }
        let account = row[columns[0]].clone();
        let found = match pick_account(
            accounts,
            &account,
            |a| a["code"].as_str().unwrap_or_default(),
            |a| a["name"].as_str().unwrap_or_default(),
        ) {
            Ok(found) => found,
            Err(message) => {
                errors.push(format!("Row {line_number}: {message}"));
                continue;
            }
        };
        let code = found["code"].as_str().unwrap_or_default();
        if !postable(found) {
            errors.push(format!(
                "Row {line_number}: {code} is an account group or inactive; choose an account that takes postings."
            ));
            continue;
        }
        if !named.insert(code) {
            errors.push(format!("Row {line_number}: {code} appears twice."));
            continue;
        }
        let mut amounts = Vec::with_capacity(months.len());
        for column in &columns[1..] {
            let cell = &row[*column];
            match number(cell, mark) {
                Ok(amount) => amounts.push(amount.unwrap_or_default().to_string()),
                Err(_) => {
                    amounts.push(cell.clone());
                    errors.push(format!("Row {line_number}: “{cell}” is not an amount."));
                }
            }
        }
        if columns[1..].iter().all(|column| row[*column].is_empty()) {
            errors.push(format!("Row {line_number}: give at least one month."));
            continue;
        }
        rows.push(json!({"account": account, "months": amounts}));
    }
    Ok(ImportPreview { rows, errors })
}
