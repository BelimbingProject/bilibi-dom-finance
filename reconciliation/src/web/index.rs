//! Mirrors Bilimbi `Finance.Reconciliation.Web.BankAccountsLive`: the
//! company's bank accounts. "+ Bank account" asks only the name and the
//! ledger account; the bank's columns are mapped on the account's first
//! statement import. A row's own actions (edit, match its lines) are icon
//! buttons and its Active is a toggle; the row's Non-local actions menu holds
//! only what opens another module (its ledger account).
use super::{
    clear_flash, company, denied, event_type, flash_map, fx, index_dialogs as dialogs, record_id,
    render, Pages,
};
use crate::{BankAccount, FieldError, MANAGE_BANK_ACCOUNTS};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{Account, AccountName, LedgerError};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::*, params, AddToItem, AddToMenu, Alert, Badge, BadgeKind, BuiltinColumn, Cell,
    CreateButton, EmptyState, FlashMap, FlexRow, FlexTable, Header, Html, IconButton, ListColumns,
    ListSpec, ListState, StatusKind, TableEmpty, Toggle,
};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

const ACCOUNT: &str = "/finance/reconciliation/accounts";
static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("bank accounts list")
});
fn columns() -> Vec<BuiltinColumn> {
    [
        ("name", "Name"),
        ("unmatched", "Unmatched"),
        ("currency", "Currency"),
        ("ledger", "Ledger account"),
        ("charges", "Bank charges to"),
        ("interest", "Interest to"),
        ("window", "Match window"),
        ("active", "Active"),
    ]
    .into_iter()
    .map(|(k, v)| BuiltinColumn::new(k, v))
    .collect()
}

/// The dialog the page holds open, with what the person typed so far.
enum Dialog {
    New {
        name: String,
        ledger: String,
        currency: String,
        errors: Vec<FieldError>,
    },
    Edit {
        account: Box<BankAccount>,
        name: String,
        currency: String,
        currency_locked: bool,
        charges: String,
        interest: String,
        window: String,
        reason: String,
        errors: Vec<FieldError>,
    },
}

fn unmatched_count(id: i64, count: i64) -> Result<Html> {
    if count == 0 {
        return Ok(Html::text("0"));
    }
    let href = format!("{ACCOUNT}/{id}/matching");
    let text = count.to_string();
    let link = format!("bank-account-{id}-unmatched");
    render(CountLink {
        id: &link,
        href: &href,
        text: &text,
    })
}

#[derive(Template)]
#[template(
    source = r#"<a id="{{ id }}" href="{{ href }}" class="tabular-nums text-link hover:underline">{{ text }}</a>"#,
    ext = "html"
)]
struct CountLink<'a> {
    id: &'a str,
    href: &'a str,
    text: &'a str,
}

pub(super) struct Index {
    pages: Pages,
    list: ListState,
    columns: ListColumns,
    dialog: Option<Dialog>,
    pending_edit: Option<i64>,
    flash: Option<(StatusKind, String)>,
    redirect: Option<String>,
    workspace: bool,
}

#[derive(Template)]
#[template(path = "bank_accounts.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    header: Html,
    table: Option<Html>,
    forbidden: Html,
    notice: Html,
    dialog: Html,
}

impl Index {
    pub(super) fn new(
        pages: &Pages,
        query: &HashMap<String, String>,
        workspace: bool,
    ) -> Result<Self> {
        Ok(Self {
            pages: pages.clone(),
            list: ListState::parse(query, SPEC.clone()).map_err(|_| Error::Invalid)?,
            columns: ListColumns::mount("bank-accounts", columns()).map_err(|_| Error::Internal)?,
            dialog: None,
            pending_edit: params::positive_id(query.get("edit").map(String::as_str)),
            flash: None,
            redirect: None,
            workspace,
        })
    }

    fn account_cell(chart: Option<&[Account]>, id: Option<i64>) -> Result<(String, Html)> {
        let Some(id) = id else {
            return Ok(("—".into(), Html::text("—")));
        };
        match chart.and_then(|c| c.iter().find(|a| a.id == id)) {
            Some(a) => Ok((
                format!("{} · {}", a.name, a.code),
                render(AccountName {
                    name: &a.name,
                    code: &a.code,
                })?,
            )),
            None => Ok((
                "Account unavailable".into(),
                Html::text("Account unavailable"),
            )),
        }
    }

    fn row(
        &self,
        a: &BankAccount,
        chart: Option<&[Account]>,
        manage: bool,
        unmatched: i64,
    ) -> Result<FlexRow> {
        let key = a.id.to_string();
        let href = format!("{ACCOUNT}/{}", a.id);
        let link = render(bilibi_ui::RecordLink {
            workspace: self.workspace,
            kind: "finance/reconciliation/bank_account",
            record_id: &key,
            href: &href,
            class: "font-medium text-ink-strong hover:underline",
            body: Html::text(&a.name),
        })?;
        let (ledger_text, ledger) = Self::account_cell(chart, Some(a.ledger_account_id))?;
        let (charges_text, charges) = Self::account_cell(chart, a.charges_account_id)?;
        let (interest_text, interest) = Self::account_cell(chart, a.interest_account_id)?;
        let active = if manage {
            render(Toggle {
                on: a.active,
                label: &format!("{} is active", a.name),
                id: &format!("bank-account-{}-active", a.id),
                event: "toggle_active",
                name: "id",
                value: &key,
                disabled: false,
            })?
        } else {
            render(Badge {
                kind: if a.active {
                    BadgeKind::Success
                } else {
                    BadgeKind::Neutral
                },
                dot: false,
                class: "",
                body: Html::text(if a.active { "Active" } else { "Inactive" }),
            })?
        };
        let mut row = FlexRow::new(key.clone())
            .cell("name", Cell::text(&a.name))
            .slot("name", link)
            .cell("unmatched", Cell::text(unmatched.to_string()))
            .slot("unmatched", unmatched_count(a.id, unmatched)?)
            .cell("currency", Cell::text(&a.currency_code))
            .slot(
                "currency",
                fx::currency_badge(&a.currency_code, a.is_foreign())?,
            )
            .cell("ledger", Cell::text(ledger_text))
            .slot("ledger", ledger)
            .cell("charges", Cell::text(charges_text))
            .slot("charges", charges)
            .cell("interest", Cell::text(interest_text))
            .slot("interest", interest)
            .cell(
                "window",
                Cell::text(format!(
                    "{} {}",
                    a.match_window_days,
                    if a.match_window_days == 1 {
                        "day"
                    } else {
                        "days"
                    }
                )),
            )
            .cell("active", Cell::text(if a.active { "Yes" } else { "No" }))
            .slot("active", active);
        row.dom_id = Some(format!("bank-account-{}", a.id));
        // Local actions on this bank account: plain icon buttons.
        let mut actions = Html::EMPTY;
        if a.active {
            let label = format!("Match statement lines of {}", a.name);
            actions.push(&render(IconButton {
                id: &format!("bank-account-{}-matching", a.id),
                href: &format!("{ACCOUNT}/{}/matching", a.id),
                ..IconButton::new("arrows-right-left", &label)
            })?);
        }
        if manage {
            let label = format!("Edit {}", a.name);
            actions.push(&render(IconButton {
                id: &format!("bank-account-{}-edit", a.id),
                event: "edit",
                name: "id",
                value: &key,
                ..IconButton::new("pencil-square", &label)
            })?);
        }
        // Non-local: the ledger account it posts to, in the Ledger module.
        actions.push(&render(AddToMenu::new(
            format!("bank-account-{}-actions", a.id),
            a.name.clone(),
            vec![AddToItem {
                label: "Ledger account".into(),
                href: format!("/finance/ledger/accounts/{}", a.ledger_account_id),
                disabled: None,
            }],
        ))?);
        row.actions = actions;
        Ok(row)
    }

    async fn body(&self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<String> {
        let company = company(scope)?;
        let accounts = self.pages.bank_accounts(db, scope).await?;
        let chart = match self.pages.ledger.list_accounts(db, scope, company).await {
            Ok(v) => Some(v),
            Err(LedgerError::Failed(e)) => return Err(e),
            Err(_) => None,
        };
        let manage = self.pages.allowed(db, scope, MANAGE_BANK_ACCOUNTS).await?;
        let can_add = accounts.is_ok() && manage && chart.is_some();
        let add = |id: &'static str| -> Result<Html> {
            render(CreateButton {
                noun: "Bank account",
                id,
                event: "new",
                button_type: "button",
                ..CreateButton::default()
            })
        };
        let header = render(Header {
            title: Html::text("Bank accounts"),
            subtitle: "",
            title_actions: Html::EMPTY,
            actions: if can_add {
                add("bank-account-new")?
            } else {
                Html::EMPTY
            },
        })?;
        let mut view = View {
            flash: flash_map(&self.flash),
            header,
            table: None,
            forbidden: Html::EMPTY,
            notice: Html::EMPTY,
            dialog: Html::EMPTY,
        };
        let accounts = match accounts {
            Ok(accounts) => accounts,
            Err(_) => {
                view.forbidden = render(
                    EmptyState::forbidden("view bank accounts").id("bank-accounts-forbidden"),
                )?;
                return view.render().map_err(|_| Error::Internal);
            }
        };
        let unmatched = self
            .pages
            .reconciliation
            .unmatched_statement_counts(db, scope, company)
            .await
            .map(|counts| {
                counts
                    .into_iter()
                    .map(|count| (count.bank_account_id, count.count))
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();
        let rows = accounts
            .iter()
            .map(|a| {
                self.row(
                    a,
                    chart.as_deref(),
                    manage,
                    unmatched.get(&a.id).copied().unwrap_or(0),
                )
            })
            .collect::<Result<Vec<_>>>()?;
        let mut empty = EmptyState::missing(
            "No bank accounts yet",
            "Add a bank account to import its statements and match them with the books.",
        );
        if can_add {
            empty = empty.action(add("bank-accounts-empty-new")?);
        }
        let mut table = FlexTable::new("bank-accounts-table", self.columns.flex_columns(), rows);
        table.event = "accounts_grid";
        table.caption = "Bank accounts";
        table.actions = !accounts.is_empty();
        table.framed = false;
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.empty = Some(TableEmpty::State(empty));
        view.table = Some(render(table)?);
        if chart.is_none() && manage {
            view.notice = render(Alert {
                id: "bank-accounts-chart-forbidden",
                kind: StatusKind::Info,
                body: Html::text(
                    "Adding or changing a bank account needs access to view the chart of accounts.",
                ),
                ..Alert::default()
            })?;
        }
        if let (Some(dialog), Some(chart), true) = (&self.dialog, &chart, manage) {
            let book = self.pages.book_currency(db, scope).await;
            let currencies = self.pages.currency_options(db, scope, book.as_ref()).await;
            view.dialog = match dialog {
                Dialog::New {
                    name,
                    ledger,
                    currency,
                    errors,
                } => {
                    let taken: Vec<i64> = accounts.iter().map(|a| a.ledger_account_id).collect();
                    let company_name = self.pages.company_name(db, scope).await?;
                    dialogs::new_dialog(
                        &company_name,
                        chart,
                        &taken,
                        &currencies,
                        name,
                        ledger,
                        currency,
                        errors,
                    )?
                }
                Dialog::Edit {
                    account,
                    name,
                    currency,
                    currency_locked,
                    charges,
                    interest,
                    window,
                    reason,
                    errors,
                } => dialogs::edit_dialog(
                    chart,
                    &currencies,
                    account,
                    name,
                    currency,
                    *currency_locked,
                    charges,
                    interest,
                    window,
                    reason,
                    errors,
                )?,
            };
        }
        view.render().map_err(|_| Error::Internal)
    }

    /// Keeps what the person typed in the open dialog.
    fn keep(&mut self, value: &serde_json::Value) -> bilibi_database::Result<()> {
        let form = params::form_values_checked(value, "bank_account", params::FIELD_LIMIT)
            .map_err(bilibi_database::Error::refused)?;
        let get = |key: &str| form.get(key).cloned().unwrap_or_default();
        match &mut self.dialog {
            Some(Dialog::New {
                name,
                ledger,
                currency,
                ..
            }) => {
                *name = get("name");
                *ledger = get("ledger_account_id");
                if let Some(c) = form.get("currency_code") {
                    *currency = c.clone();
                }
            }
            Some(Dialog::Edit {
                name,
                currency,
                currency_locked,
                charges,
                interest,
                window,
                reason,
                ..
            }) => {
                *name = get("name");
                if !*currency_locked {
                    if let Some(c) = form.get("currency_code") {
                        *currency = c.clone();
                    }
                }
                *charges = get("charges_account_id");
                *interest = get("interest_account_id");
                *window = get("match_window_days");
                *reason = get("reason");
            }
            None => {}
        }
        Ok(())
    }

    async fn create(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        let Some(Dialog::New {
            name,
            ledger,
            currency,
            errors,
        }) = &mut self.dialog
        else {
            return Ok(());
        };
        let Some(ledger_account_id) = dialogs::optional_id(ledger) else {
            *errors = vec![FieldError {
                field: "ledger_account_id",
                message: "can't be blank".into(),
            }];
            return Ok(());
        };
        let currency_code = {
            let trimmed = currency.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        let mut input = serde_json::json!({
            "name": name,
            "ledger_account_id": ledger_account_id,
        });
        if let Some(currency_code) = currency_code {
            input["currency_code"] = serde_json::json!(currency_code);
        }
        match self
            .pages
            .write(
                db,
                scope,
                credential,
                "create",
                "finance.reconciliation.bank_account.create",
                input,
            )
            .await?
        {
            super::Written::Done(record) => {
                let a: BankAccount = Pages::decoded(record)?;
                self.dialog = None;
                self.flash = Some((
                    StatusKind::Success,
                    format!("{} added. Import its first statement.", a.name),
                ));
                // The next step is the account's first import.
                self.redirect = Some(format!("{ACCOUNT}/{}", a.id));
            }
            super::Written::Invalid(refused) => *errors = refused,
            super::Written::Missing => {
                *errors = vec![FieldError {
                    field: "base",
                    message: "That record is no longer available.".into(),
                }]
            }
            super::Written::Refused(message) => {
                *errors = vec![FieldError {
                    field: "base",
                    message,
                }]
            }
        }
        Ok(())
    }

    async fn save(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        let Some(Dialog::Edit {
            account,
            name,
            currency,
            currency_locked,
            charges,
            interest,
            window,
            reason,
            errors,
        }) = &mut self.dialog
        else {
            return Ok(());
        };
        let currency_code =
            (!*currency_locked && !currency.trim().is_empty()).then(|| currency.trim().to_owned());
        let mut input = serde_json::json!({
            "bank_account_id": account.id,
            "name": name,
            "charges_account_id": dialogs::optional_id(charges),
            "interest_account_id": dialogs::optional_id(interest),
            "match_window_days": window.trim().parse::<i64>().unwrap_or(-1),
            "reason": reason,
        });
        if let Some(currency_code) = currency_code {
            input["currency_code"] = serde_json::json!(currency_code);
        }
        match self
            .pages
            .write(
                db,
                scope,
                credential,
                "save",
                "finance.reconciliation.bank_account.update",
                input,
            )
            .await?
        {
            super::Written::Done(record) => {
                let a: BankAccount = Pages::decoded(record)?;
                self.dialog = None;
                self.flash = Some((StatusKind::Success, format!("{} saved.", a.name)));
            }
            super::Written::Invalid(refused) => *errors = refused,
            super::Written::Missing => {
                *errors = vec![FieldError {
                    field: "base",
                    message: "That record is no longer available.".into(),
                }]
            }
            super::Written::Refused(message) => {
                *errors = vec![FieldError {
                    field: "base",
                    message,
                }]
            }
        }
        Ok(())
    }

    async fn open_edit(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        id: i64,
    ) -> Result<()> {
        match self.pages.bank_account(db, scope, id).await? {
            Ok((a, locked, _)) => {
                let id = |id: Option<i64>| id.map(|id| id.to_string()).unwrap_or_default();
                self.dialog = Some(Dialog::Edit {
                    name: a.name.clone(),
                    currency: a.currency_code.clone(),
                    currency_locked: locked,
                    charges: id(a.charges_account_id),
                    interest: id(a.interest_account_id),
                    window: a.match_window_days.to_string(),
                    reason: String::new(),
                    errors: vec![],
                    account: Box::new(a),
                });
            }
            Err(e) => self.flash = Some((StatusKind::Error, e)),
        }
        Ok(())
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        value: &serde_json::Value,
    ) -> Result<()> {
        let event = event_type(value)?;
        if matches!(event, "new" | "edit" | "create" | "save" | "toggle_active")
            && !self.pages.allowed(db, scope, MANAGE_BANK_ACCOUNTS).await?
        {
            self.flash = Some((StatusKind::Error, denied()));
            return Ok(());
        }
        match event {
            "clear-flash" => clear_flash(&mut self.flash, value),
            "accounts_grid" => {
                self.columns.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "close_dialog" => self.dialog = None,
            "new_change" | "edit_change" => self.keep(value)?,
            "new" => {
                let default_currency = self
                    .pages
                    .book_currency(db, scope)
                    .await
                    .map(|b| b.code)
                    .unwrap_or_default();
                self.dialog = Some(Dialog::New {
                    name: String::new(),
                    ledger: String::new(),
                    currency: default_currency,
                    errors: vec![],
                })
            }
            "create" => {
                self.keep(value)?;
                self.create(db, scope, credential).await?;
            }
            "save" => {
                self.keep(value)?;
                self.save(db, scope, credential).await?;
            }
            "edit" => {
                let Some(id) = record_id(value) else {
                    return Ok(());
                };
                self.open_edit(db, scope, id).await?;
            }
            "toggle_active" => {
                let Some(id) = record_id(value) else {
                    return Ok(());
                };
                let toggled = match self.pages.bank_account(db, scope, id).await? {
                    Ok((a, _, _)) => match self
                        .pages
                        .write(
                            db,
                            scope,
                            credential,
                            "toggle_active",
                            "finance.reconciliation.bank_account.update",
                            serde_json::json!({"bank_account_id": a.id, "active": !a.active}),
                        )
                        .await?
                    {
                        super::Written::Done(record) => Ok(Pages::decoded::<BankAccount>(record)?),
                        super::Written::Invalid(errors) => Err(errors
                            .into_iter()
                            .map(|error| error.message)
                            .collect::<Vec<_>>()
                            .join(" ")),
                        super::Written::Missing => {
                            Err("That record is no longer available.".into())
                        }
                        super::Written::Refused(message) => Err(message),
                    },
                    Err(e) => Err(e),
                };
                self.flash = Some(match toggled {
                    Ok(a) if a.active => (StatusKind::Success, format!("{} is active.", a.name)),
                    Ok(a) => (
                        StatusKind::Success,
                        format!("{} is turned off. Turn it on to import statements.", a.name),
                    ),
                    Err(e) => (StatusKind::Error, e),
                });
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }
}

impl LiveState<Scope, Error> for Index {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut notice = None;
            match request.input {
                LiveInput::Refresh => {
                    if let Some(id) = self.pending_edit.take() {
                        if self
                            .pages
                            .allowed(request.db, request.scope, MANAGE_BANK_ACCOUNTS)
                            .await?
                        {
                            self.open_edit(request.db, request.scope, id).await?;
                        }
                    }
                }
                LiveInput::Params(v) => {
                    self.list = ListState::parse(v, SPEC.clone()).map_err(|_| Error::Invalid)?;
                    if let Some(id) = params::positive_id(v.get("edit").map(String::as_str)) {
                        if self
                            .pages
                            .allowed(request.db, request.scope, MANAGE_BANK_ACCOUNTS)
                            .await?
                        {
                            self.open_edit(request.db, request.scope, id).await?;
                        }
                    }
                }
                LiveInput::Event(v) => {
                    if v["type"] == "clear-flash" {
                        self.event(request.db, request.scope, request.credential, v)
                            .await?;
                    } else {
                        let shown = self.flash.take();
                        let done = self
                            .event(request.db, request.scope, request.credential, v)
                            .await;
                        notice = self.flash.clone();
                        self.flash = notice.clone().or(shown);
                        done?;
                    }
                }
            }
            if let Some(redirect) = self.redirect.take() {
                return Ok(LiveBody {
                    redirect: Some(redirect),
                    flash: self.flash.take(),
                    ..Default::default()
                });
            }
            Ok(LiveBody {
                html: self.body(request.db, request.scope).await?,
                query: self.list.to_params(),
                notice,
                ..Default::default()
            })
        })
    }
}
