//! The Budgets page of Reports: one company's budget for one fiscal year, a
//! line per account with its annual amount and monthly phasing, and the CSV
//! import of a whole budget. Everything is read and written through the
//! shared operation contracts, never the Reports facade.
use super::{company, render, Pages};
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::columns::{by_words, decimal_mark, number, Role, Sheet};
use bilibi_finance_ledger::{dates, MinorUnits, Money, MANAGE_ACCOUNTS};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Alert, BuiltinColumn, Button, ButtonVariant, Card, Choice, Combobox, CommitStates,
    CommitStatus, ConfirmDialog, EmptyState, Field, FilterToolbar, FlashGroup, FlexRow, FlexTable,
    Form, Header, Html, IconButton, InlineEdit, InlineField, InputKind, ListColumns, Modal,
    PageVariant, StatusKind, ToolbarControl,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;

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

#[derive(Clone, Debug, Default)]
struct ImportPreview {
    columns: Vec<String>,
    sample: Vec<Vec<String>>,
    rows: Vec<Value>,
    errors: Vec<String>,
}

pub(super) struct Screen {
    pages: Pages,
    query: HashMap<String, String>,
    years: Vec<Value>,
    year_id: Option<i64>,
    today: jiff::civil::Date,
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
            today: jiff::Timestamp::now()
                .to_zoned(jiff::tz::TimeZone::UTC)
                .date(),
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
    ) -> Result<Value, String> {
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
                .values()
                .flatten()
                .cloned()
                .collect::<Vec<_>>()
                .join(" ")),
            Err(bilibi_agent_api::Error::Forbidden) => {
                Err("You do not have permission to do that.".into())
            }
            Err(bilibi_agent_api::Error::NotFound) => {
                Err("That record could not be found. Reload the page.".into())
            }
            Err(_) => Err("Nothing was changed. Reload the page and try again.".into()),
        }
    }

    async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<(), Error> {
        let company = company(scope)?;
        self.can_manage = {
            let client = db.get().await?;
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
                    matches!((start, end), (Some(start), Some(end)) if start <= self.today && self.today <= end)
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
            "check_import" => self.check_import(payload),
            "import_budget" => self.import_budget(db, scope, credential).await,
            _ => {}
        }
        Ok(())
    }

    async fn submit_line(&mut self, db: &mut Db, scope: &Scope, credential: &str, payload: &Value) {
        let Ok(values) = params::form_values_checked(payload, "line", params::FIELD_LIMIT) else {
            return;
        };
        let account = values.get("account_id").cloned().unwrap_or_default();
        let annual = values.get("annual").cloned().unwrap_or_default();
        match self
            .script(
                db,
                scope,
                credential,
                json!({
                    "company_id": company(scope).unwrap_or_default(),
                    "fiscal_year_id": self.year_id.unwrap_or_default(),
                    "account_id": account.parse::<i64>().unwrap_or_default(),
                    "annual": annual,
                }),
            )
            .await
        {
            Some(message) => self.alert = message,
            None => {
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
        let Ok(values) = params::form_values_checked(payload, "phases", params::FIELD_LIMIT) else {
            return;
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
        match self
            .script(
                db,
                scope,
                credential,
                json!({
                    "company_id": company(scope).unwrap_or_default(),
                    "fiscal_year_id": self.year_id.unwrap_or_default(),
                    "account_id": account_id,
                    "months": months,
                }),
            )
            .await
        {
            Some(message) => self.alert = message,
            None => {
                self.success = "The monthly phasing is kept.".into();
                self.dialog = None;
                let _ = self.load(db, scope).await;
            }
        }
    }

    async fn save_annual(&mut self, db: &mut Db, scope: &Scope, credential: &str, payload: &Value) {
        let Ok(values) = params::string_values_checked(payload, params::FIELD_LIMIT) else {
            return;
        };
        let Some(account_id) = values.get("id").and_then(|t| t.parse::<i64>().ok()) else {
            return;
        };
        let value = values.get("value").cloned().unwrap_or_default();
        let key = format!("line-{account_id}-annual");
        if let Some(message) = self
            .script(
                db,
                scope,
                credential,
                json!({
                    "company_id": company(scope).unwrap_or_default(),
                    "fiscal_year_id": self.year_id.unwrap_or_default(),
                    "account_id": account_id,
                    "annual": value,
                }),
            )
            .await
        {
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
        if let Some(message) = self
            .script(
                db,
                scope,
                credential,
                json!({
                    "company_id": company(scope).unwrap_or_default(),
                    "fiscal_year_id": self.year_id.unwrap_or_default(),
                    "account_id": account_id,
                }),
            )
            .await
        {
            self.alert = message;
        } else {
            self.success = "The budget line is removed.".into();
            self.dialog = None;
            let _ = self.load(db, scope).await;
        }
    }

    /// Submits one budget write; `Some(message)` is a refusal to show.
    async fn script(
        &self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        input: Value,
    ) -> Option<String> {
        let (event, contract) = if input.get("months").is_some() || input.get("annual").is_some() {
            ("submit_line", SAVE_LINE)
        } else {
            ("confirm_remove", REMOVE_LINE)
        };
        self.submit(db, scope, credential, event, contract, input)
            .await
            .err()
    }

    fn check_import(&mut self, payload: &Value) {
        let Ok(values) = params::form_values_checked(payload, "import", 256 * 1024) else {
            self.alert = "The pasted table is too long. Keep it under 128 KiB.".into();
            return;
        };
        let text = values.get("csv").cloned().unwrap_or_default();
        self.draft.csv = text.clone();
        let months = self.month_count();
        let labels: Vec<String> = self
            .months()
            .iter()
            .map(|month| month["label"].as_str().unwrap_or_default().to_owned())
            .collect();
        let accounts: Vec<(String, String)> = self
            .accounts
            .iter()
            .filter_map(|account| {
                Some((
                    account["code"].as_str()?.to_owned(),
                    account["name"].as_str()?.to_owned(),
                ))
            })
            .collect();
        match read_table(&text, months, &labels, &accounts) {
            Ok(preview) => {
                self.preview = Some(preview);
                self.alert.clear();
            }
            Err(message) => {
                self.preview = None;
                self.alert = message;
            }
        }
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
            Err(message) => self.alert = message,
        }
    }

    fn render(&mut self) -> Result<String, Error> {
        let units = self.units();
        let mut body = render(Header {
            title: Html::text("Budgets"),
            subtitle: "Plan this company's year, then read it as a report column",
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
            body.push(&render(EmptyState::missing(
                "No fiscal year yet.",
                "Open a fiscal year in the ledger first; a budget is kept per fiscal year.",
            ))?);
        } else if self.lines().is_empty() {
            let mut empty = EmptyState::missing(
                "No budget for this year yet.",
                "Enter one line per account, or paste a CSV with an account and its annual amount or monthly amounts.",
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
        let annual = money_text(self.book.as_ref().map(|b| &b["total_annual"]), units);
        let currency = self
            .book
            .as_ref()
            .and_then(|b| b["currency_code"].as_str())
            .unwrap_or_default();
        render(Card {
            id: "budget-summary",
            title: "Budget total",
            body: Html::raw(format!(
                "<p class=\"text-sm text-ink-muted\">{lines} account{} · annual total <span class=\"font-medium text-ink\">{annual} {currency}</span></p>",
                if lines == 1 { "" } else { "s" }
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
            .filter(|a| {
                a["is_group"].as_bool() != Some(true) && a["active"].as_bool() != Some(false)
            })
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
                .kind(InputKind::Number)
                .label("Annual amount *")
                .value(&self.draft.annual)
                .hint(
                    "Split evenly over the year's months; change one month afterwards with Months.",
                )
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
            description: "One account's plan for this fiscal year.",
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
                    .kind(InputKind::Number)
                    .label(month["label"].as_str().unwrap_or("Month"))
                    .value(value)
                    .errors(
                        self.field_errors
                            .get(&format!("phases.{number}"))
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
                .hint("First row headings: Account and Annual, or one column per month (July, August, ...). Amounts may have thousands commas.")
                .attr("rows", "10")
                .errors(
                    self.field_errors
                        .get("csv")
                        .cloned()
                        .into_iter()
                        .collect(),
                ),
        )?;
        if let Some(preview) = &self.preview {
            fields.push(&render_import_preview(preview)?);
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
            body: render(Form {
                id: "budget-import-form",
                event: "check_import",
                class: "mt-4",
                body,
                actions: actions_row(actions)?,
                ..Form::default()
            })?,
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
            match request.input {
                LiveInput::Event(payload) => {
                    self.on_event(request.db, scope, request.credential, payload)
                        .await?;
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

fn render_import_preview(preview: &ImportPreview) -> Result<Html, Error> {
    let mut html = Html::EMPTY;
    if !preview.columns.is_empty() {
        html.push(&Html::raw(format!(
            "<p class=\"text-sm text-ink-muted\">Columns: {}</p>",
            Html::text(&preview.columns.join(" · "))
        )));
    }
    if !preview.sample.is_empty() {
        let rows = preview
            .sample
            .iter()
            .map(|row| format!("<li>{}</li>", Html::text(&row.join(" · "))))
            .collect::<Vec<_>>()
            .join("");
        html.push(&Html::raw(format!(
            "<ul class=\"text-sm text-ink-muted\">{rows}</ul>"
        )));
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

fn read_table(
    text: &str,
    months: usize,
    labels: &[String],
    accounts: &[(String, String)],
) -> Result<ImportPreview, String> {
    if text.trim().is_empty() {
        return Err("Paste the budget table first.".into());
    }
    let sheet = Sheet::read(text).map_err(|error| error.to_string())?;
    if sheet.rows.is_empty() {
        return Err("The table has no rows.".into());
    }
    let headed = sheet.looks_headed();
    let names = sheet.names(headed);
    let roles = [
        Role {
            key: "account",
            words: &["account", "code"],
        },
        Role {
            key: "annual",
            words: &["annual", "budget", "amount"],
        },
    ];
    let found = by_words(&names, &roles);
    let account_column = found.get("account").copied().unwrap_or(0);
    let annual_column = found.get("annual").copied();
    let mark = decimal_mark(
        sheet
            .rows
            .iter()
            .flatten()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    let mut month_columns: Vec<Option<usize>> = Vec::with_capacity(months);
    for (index, label) in labels.iter().enumerate().take(months) {
        let short = label.chars().take(3).collect::<String>().to_lowercase();
        let found = names.iter().position(|name| {
            let lower = name.to_lowercase();
            lower == label.to_lowercase()
                || lower.starts_with(&short)
                || lower == format!("month {}", index + 1)
                || lower == (index + 1).to_string()
        });
        month_columns.push(found.filter(|column| Some(*column) != annual_column));
    }
    if annual_column.is_none() && month_columns.iter().all(Option::is_none) {
        return Err("Name a column Annual (or Budget), or one column per month.".into());
    }
    let data = sheet.data(headed);
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    let mut sample = Vec::new();
    for (index, row) in data.iter().enumerate() {
        let line_number = index + 1;
        if row.iter().all(|cell| cell.is_empty()) {
            continue;
        }
        if sample.len() < 5 {
            sample.push(row.clone());
        }
        let account = row.get(account_column).cloned().unwrap_or_default();
        if account.is_empty() {
            errors.push(format!("Row {line_number}: the account is blank."));
            continue;
        }
        if !accounts.iter().any(|(code, name)| {
            code.eq_ignore_ascii_case(&account) || name.eq_ignore_ascii_case(&account)
        }) {
            errors.push(format!(
                "Row {line_number}: no account has the code or name “{account}”."
            ));
            continue;
        }
        let annual = match annual_column.and_then(|column| row.get(column)) {
            Some(cell) if !cell.is_empty() => match number(cell, mark) {
                Ok(Some(amount)) => Some(amount.to_string()),
                _ => {
                    errors.push(format!("Row {line_number}: “{cell}” is not an amount."));
                    continue;
                }
            },
            _ => None,
        };
        let mut phases: Vec<Option<String>> = Vec::new();
        let mut any_month = false;
        for column in &month_columns {
            match column.and_then(|column| row.get(column)) {
                Some(cell) if !cell.is_empty() => match number(cell, mark) {
                    Ok(Some(amount)) => {
                        any_month = true;
                        phases.push(Some(amount.to_string()));
                    }
                    _ => {
                        errors.push(format!("Row {line_number}: “{cell}” is not an amount."));
                        phases.push(None);
                    }
                },
                _ => phases.push(None),
            }
        }
        if annual.is_none() && !any_month {
            errors.push(format!(
                "Row {line_number}: give an annual amount or a month."
            ));
            continue;
        }
        let mut row = json!({"account": account, "annual": annual});
        if any_month {
            row["months"] = json!(phases);
        }
        rows.push(row);
    }
    if data.is_empty() {
        return Err("The table has headings but no lines.".into());
    }
    Ok(ImportPreview {
        columns: names,
        sample,
        rows,
        errors,
    })
}
