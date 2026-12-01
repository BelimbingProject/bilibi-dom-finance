//! Early-payment cash discount terms section and Add dialog for Receivables
//! settings. Reads `cash_discount.list`; edits name, account and active toggle
//! in place (`cash_discount.update`) and creates new terms in a narrow modal
//! (`cash_discount.create`).
use crate::{
    web::{
        format::{self as f, Errors},
        render, Account, Flash, Pages, Written, DENIED,
    },
    CashDiscountTerm,
};
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Badge, BadgeKind, Button, ButtonVariant, Card, Cell, Choice, Combobox, CommitStates,
    CommitStatus, Field, FlexRow, Form, Html, InlineChoice, InlineEdit, InlineField, InputKind,
    ListColumns, ModalWidth, SectionHeading, StatusKind, Toggle,
};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) struct CashDiscounts {
    pub terms: Vec<CashDiscountTerm>,
    cols: ListColumns,
    dialog: Option<(HashMap<String, String>, Errors)>,
}

impl CashDiscounts {
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            terms: vec![],
            cols: f::columns(
                "receivables-cash-discount-table",
                &[
                    ("code", "Code"),
                    ("name", "Name"),
                    ("window", "Window"),
                    ("rate", "Rate"),
                    ("account", "Discount account"),
                    ("status", "Active"),
                ],
                &["window", "rate"],
            )?,
            dialog: None,
        })
    }

    pub(super) async fn load(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
    ) -> Result<()> {
        self.terms = pages
            .read_all(
                db,
                scope,
                "finance.receivables.cash_discount.list",
                json!({}),
                ("after_code", "next_after_code"),
            )
            .await?
            .0;
        self.cols.load(&self.terms, |t| t.id.to_string());
        Ok(())
    }

    pub(super) fn discount_account_choices(
        accounts: &[Account],
        include_default: bool,
    ) -> Vec<Choice> {
        let mut options = Vec::new();
        if include_default {
            options.push(Choice::new("Use company default", ""));
        }
        options.extend(
            accounts
                .iter()
                .filter(|a| a.postable() && matches!(a.account_type.as_str(), "income" | "expense"))
                .map(Account::choice),
        );
        options
    }

    pub(super) fn section(
        &self,
        accounts: &[Account],
        can_manage: bool,
        statuses: &CommitStates,
    ) -> Result<Html> {
        let mut rows = Vec::new();
        for t in &self.terms {
            let make_field = |field: &'static str, label: &'static str, value: String| {
                let key = format!("cash_discount-{}-{field}", t.id);
                let mut inline =
                    InlineField::new(format!("receivables-{key}"), field, label, value)
                        .version(0)
                        .status(statuses.get(&key));
                inline.id_value = t.id.to_string();
                inline.save_event = "save_cash_discount".into();
                if !can_manage {
                    inline = inline.readonly();
                }
                inline
            };
            let name_html = render(InlineEdit {
                field: make_field("name", "Name", t.name.clone()),
            })?;
            let account_display = match t.account_id {
                Some(id) => crate::web::account_html(accounts, id)?,
                None => Html::text("Company default"),
            };
            let account_editor = Combobox::new(
                format!("receivables-cash_discount-{}-account_id-input", t.id),
                "account_id",
            )
            .aria_label("Discount account")
            .placeholder("Search income or expense accounts")
            .wrapper_class("mb-0")
            .value(t.account_id.map(|id| id.to_string()).unwrap_or_default())
            .options(Self::discount_account_choices(accounts, true));
            let account_html = render(InlineChoice {
                field: make_field(
                    "account_id",
                    "Discount account",
                    t.account_id.map(|id| id.to_string()).unwrap_or_default(),
                ),
                display: account_display,
                editor: render(account_editor)?,
            })?;
            let toggle = render(Toggle {
                on: t.active,
                label: &format!("{} active", t.code),
                id: &format!("receivables-cash_discount-{}-active", t.id),
                event: "toggle_cash_discount",
                name: "record",
                value: &format!("{}:{}", t.id, !t.active),
                disabled: !can_manage,
            })?;
            let window = if t.discount_days == 1 {
                "1 day".to_owned()
            } else {
                format!("{} days", t.discount_days)
            };
            let mut row = FlexRow::new(t.id.to_string());
            row.dom_id = Some(format!("receivables-cash-discount-{}", t.id));
            rows.push(
                row.cell("code", Cell::text(&t.code))
                    .slot("name", name_html)
                    .slot("window", f::tabular(&window)?)
                    .slot("rate", f::tabular(&format!("{}%", f::decimal(t.rate)))?)
                    .slot("account", account_html)
                    .slot("status", toggle),
            );
        }
        let mut out = render(SectionHeading {
            title: "Early-payment cash discounts",
            id: "receivables-cash-discount-heading",
            class: "mt-6",
            title_actions: render(Badge::status(BadgeKind::Neutral, "Optional"))?,
            description: "Percentage rebates offered when invoices are settled within N days. Code, window days and rate are fixed once saved.",
            actions: if can_manage {
                render(Button {
                    id: "receivables-cash-discount-add",
                    button_type: "button",
                    event: "show_cash_discount",
                    body: Html::text("Add discount term"),
                    ..Button::default()
                })?
            } else {
                Html::EMPTY
            },
            ..SectionHeading::default()
        })?;
        out.push(&render(Card {
            id: "receivables-cash-discount-card",
            role: "region",
            labelledby: "receivables-cash-discount-heading",
            inner_class: "p-0",
            body: f::table(
                &self.cols,
                "cash_discount_grid",
                "Early-payment cash discount terms",
                rows,
                "No cash discount terms yet. Add one to offer early-payment rebates on invoices.",
            )?,
            ..Card::default()
        })?);
        Ok(out)
    }

    pub(super) fn dialog(
        &self,
        company: &str,
        accounts: &[Account],
        flash: &Flash,
    ) -> Result<Option<Html>> {
        let Some((values, errors)) = &self.dialog else {
            return Ok(None);
        };
        let value = |key: &str| values.get(key).cloned().unwrap_or_default();
        let field = |key: &str, label: &str| -> Field {
            Field::in_form("cash_discount", key)
                .id(format!("receivables-cash_discount-{key}"))
                .label(label)
                .value(value(key))
                .errors(errors.under(key, label))
        };
        let labels = [
            ("code", "Code"),
            ("name", "Name"),
            ("discount_days", "Discount window (days)"),
            ("rate", "Discount rate (percent)"),
            ("account_id", "Discount account"),
        ]
        .into_iter()
        .map(|(k, l)| {
            (
                k.to_owned(),
                format!("receivables-cash_discount-{k}"),
                l.to_owned(),
            )
        })
        .collect::<Vec<_>>();
        let mut body = render(errors.summary("receivables-cash_discount-errors", &labels))?;
        body.push(&render(
            field("code", "Code")
                .attr("maxlength", "50")
                .required()
                .hint("A short identifier, such as 2/10."),
        )?);
        body.push(&render(
            field("name", "Name")
                .attr("maxlength", "200")
                .required()
                .hint("Example: 2% within 10 days."),
        )?);
        let mut rule = Html::EMPTY;
        rule.push(&render(
            field("discount_days", "Discount window (days)")
                .kind(InputKind::Number)
                .attr("min", "0")
                .attr("max", "3650")
                .required()
                .hint("Days from the invoice date."),
        )?);
        rule.push(&render(
            field("rate", "Discount rate (percent)")
                .attr("inputmode", "decimal")
                .required()
                .hint("2 means 2%."),
        )?);
        body.push(&f::two(rule)?);
        let account = field("account_id", "Discount account");
        body.push(&render(
            Combobox::new(account.id.clone(), account.name.clone())
                .label("Discount account")
                .aria_label("Discount account")
                .value(account.value.clone())
                .placeholder("Use company default")
                .options(Self::discount_account_choices(accounts, true))
                .errors(account.errors.clone())
                .hint("Income or expense account for cash discounts allowed. Leave empty to use the company default."),
        )?);
        let mut actions = render(Button {
            id: "receivables-cash_discount-cancel",
            button_type: "button",
            event: "cancel_dialog",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: "receivables-cash_discount-save",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            working: "Saving…",
            body: Html::text("Save"),
            ..Button::default()
        })?);
        let form = render(Form {
            id: "receivables-cash_discount-form",
            event: "save_cash_discount",
            change: false,
            class: "mt-4",
            body,
            actions: f::actions(actions)?,
        })?;
        Ok(Some(f::modal(
            "receivables-cash_discount-modal",
            "Add cash discount term",
            &format!("{company}. Code, window days and rate cannot be changed after saving."),
            "cancel_dialog",
            ModalWidth::Narrow,
            flash,
            form,
        )?))
    }

    pub(super) fn close(&mut self) {
        self.dialog = None;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
        credential: &str,
        accounts: &[Account],
        can_manage: bool,
        statuses: &mut CommitStates,
        flash: &mut Flash,
        v: &Value,
    ) -> Result<bool> {
        let kind = v["type"].as_str().ok_or(Error::Invalid)?;
        match kind {
            "cash_discount_grid" => {
                self.cols.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "show_cash_discount" => {
                if !can_manage {
                    flash.set(StatusKind::Error, DENIED);
                } else {
                    self.dialog = Some((HashMap::new(), Errors::default()));
                }
            }
            "save_cash_discount" => {
                if v["field"].is_string() {
                    self.save_row(
                        db,
                        pages,
                        scope,
                        credential,
                        accounts,
                        can_manage,
                        statuses,
                        v,
                        "save_cash_discount",
                    )
                    .await?;
                } else {
                    self.save_new(db, pages, scope, credential, can_manage, flash, v)
                        .await?;
                }
            }
            "toggle_cash_discount" => {
                let (id, to) = v["record"]
                    .as_str()
                    .and_then(|r| r.split_once(':'))
                    .ok_or(Error::Invalid)?;
                let row = json!({"id": id, "field": "active", "value": to});
                self.save_row(
                    db,
                    pages,
                    scope,
                    credential,
                    accounts,
                    can_manage,
                    statuses,
                    &row,
                    "toggle_cash_discount",
                )
                .await?;
                let key = format!("cash_discount-{id}-active");
                if let CommitStatus::Error(message) = statuses.get(&key) {
                    flash.set(StatusKind::Error, message);
                    statuses.put(key, CommitStatus::None);
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    async fn save_row(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
        credential: &str,
        accounts: &[Account],
        can_manage: bool,
        statuses: &mut CommitStates,
        v: &Value,
        event: &str,
    ) -> Result<()> {
        let id = v["id"]
            .as_str()
            .and_then(|i| i.parse::<i64>().ok())
            .ok_or(Error::Invalid)?;
        let field = v["field"].as_str().ok_or(Error::Invalid)?;
        let label = match field {
            "name" => "Name",
            "active" => "Status",
            "account_id" => "Discount account",
            _ => return Err(Error::Invalid),
        };
        let key = format!("cash_discount-{id}-{field}");
        let submitted = v["value"].as_str().ok_or(Error::Invalid)?.trim().to_owned();
        if !can_manage {
            statuses.put(key, CommitStatus::Error(DENIED.into()));
            return Ok(());
        }
        let mut input = json!({"cash_discount_term_id": id});
        let shown = match field {
            "active" => {
                let active = match submitted.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => {
                        statuses.put(
                            key,
                            CommitStatus::refusal(
                                label,
                                &submitted,
                                &["must be Active or Inactive"],
                            ),
                        );
                        return Ok(());
                    }
                };
                input["active"] = json!(active);
                if active { "Active" } else { "Inactive" }.to_owned()
            }
            "account_id" => {
                if submitted.is_empty() {
                    input["clear_account"] = json!(true);
                    "Company default".to_owned()
                } else if let Ok(account) = submitted.parse::<i64>() {
                    input["account_id"] = json!(account);
                    crate::web::account_label(accounts, account)
                } else {
                    statuses.put(
                        key,
                        CommitStatus::refusal(label, &submitted, &["must be an account"]),
                    );
                    return Ok(());
                }
            }
            _ => {
                if submitted.is_empty() {
                    statuses.put(
                        key,
                        CommitStatus::refusal(label, &submitted, &["can't be blank"]),
                    );
                    return Ok(());
                }
                input["name"] = json!(submitted);
                submitted.clone()
            }
        };
        let written = pages
            .write(
                db,
                scope,
                credential,
                event,
                "finance.receivables.cash_discount.update",
                input,
            )
            .await?;
        statuses.put(key, f::commit_status(&written, field, label, &shown));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn save_new(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
        credential: &str,
        can_manage: bool,
        flash: &mut Flash,
        v: &Value,
    ) -> Result<()> {
        if !can_manage {
            self.dialog = None;
            flash.set(StatusKind::Error, DENIED);
            return Ok(());
        }
        let form = params::form_values_checked(v, "cash_discount", params::FIELD_LIMIT)
            .map_err(bilibi_database::Error::refused)?;
        let mut input = json!({"active": true});
        let mut local = Errors::default();
        for key in ["code", "name", "rate"] {
            let text = f::posted(&form, key);
            if text.is_empty() {
                local
                    .0
                    .entry(key.into())
                    .or_default()
                    .push("can't be blank".into());
            } else {
                input[key] = json!(text);
            }
        }
        match f::posted(&form, "discount_days") {
            "" => local
                .0
                .entry("discount_days".into())
                .or_default()
                .push("can't be blank".into()),
            text => match text.parse::<i64>() {
                Ok(n) => input["discount_days"] = json!(n),
                Err(_) => local
                    .0
                    .entry("discount_days".into())
                    .or_default()
                    .push("must be a whole number of days".into()),
            },
        }
        match f::posted(&form, "account_id") {
            "" => {}
            text => match text.parse::<i64>() {
                Ok(id) if id > 0 => input["account_id"] = json!(id),
                _ => local
                    .0
                    .entry("account_id".into())
                    .or_default()
                    .push("must be an account".into()),
            },
        }
        if !local.is_empty() {
            self.dialog = Some((form, local));
            return Ok(());
        }
        match pages
            .write(
                db,
                scope,
                credential,
                "save_cash_discount",
                "finance.receivables.cash_discount.create",
                input,
            )
            .await?
        {
            Written::Done(_) => {
                self.dialog = None;
                flash.set(StatusKind::Success, "Cash discount term saved.");
            }
            Written::Invalid(fields) => self.dialog = Some((form, Errors(fields))),
            Written::Refused(message) => {
                self.dialog = None;
                flash.set(
                    StatusKind::Error,
                    crate::web::worded(
                        message,
                        "You do not have permission to change the receivables setup.",
                    ),
                );
            }
        }
        Ok(())
    }
}
