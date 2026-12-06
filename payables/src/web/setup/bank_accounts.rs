//! Paying-company bank account details on Payables settings: account number,
//! bank/SWIFT code and bank-assigned payer ID per asset/liability ledger account.
use super::{commit_status, company, Setup};
use crate::web::{format as f, render, Written};
use crate::PaymentBankAccount;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{AccountName, AccountType};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    error_sentence, params, BuiltinColumn, Button, ButtonVariant, Card, Choice, Combobox,
    CommitStatus, ErrorSummary, Field, FlexRow, FlexTable, Form, Html, InlineEdit, InlineField,
    ListColumns, Modal, ModalWidth, SectionHeading, StatusKind, TableEmpty,
};
use serde_json::{json, Value};

#[derive(Default)]
pub(super) struct BankAccountDraft {
    pub ledger_account: String,
    pub bank_account_number: String,
    pub bank_code: String,
    pub payer_id: String,
    pub errors: Vec<(String, String)>,
    pub notice: Option<String>,
}

pub(super) fn mount_columns() -> Result<ListColumns> {
    ListColumns::mount(
        "payables-bank-accounts-table",
        [
            ("account", "Ledger account"),
            ("number", "Bank account number"),
            ("bank_code", "Bank / SWIFT code"),
            ("payer_id", "Payer ID"),
        ]
        .into_iter()
        .map(|(id, label)| BuiltinColumn::new(id, label))
        .collect(),
    )
    .map_err(|_| Error::Internal)
}

impl Setup {
    pub(super) fn bank_accounts_card(&self) -> Result<Html> {
        let mut rows = Vec::with_capacity(self.bank_accounts.len());
        for b in &self.bank_accounts {
            let record = b.ledger_account_id.to_string();
            let mut row = FlexRow::new(record.clone());
            row.dom_id = Some(format!("payables-bank-account-{}", b.ledger_account_id));
            row = row.slot(
                "account",
                AccountName::label(&self.account_label(b.ledger_account_id))?,
            );
            for (slot, field_name, label, value) in [
                (
                    "number",
                    "bank_account_number",
                    "Bank account number",
                    &b.bank_account_number,
                ),
                ("bank_code", "bank_code", "Bank / SWIFT code", &b.bank_code),
                ("payer_id", "payer_id", "Payer ID", &b.payer_id),
            ] {
                let mut inline = InlineField::new(
                    format!("payables-bank-{}-{field_name}", b.ledger_account_id),
                    field_name,
                    label,
                    value.clone().unwrap_or_default(),
                )
                .version(0)
                .status(
                    self.statuses
                        .get(&format!("bank-{}-{field_name}", b.ledger_account_id)),
                )
                .allow_empty();
                inline.id_value = record.clone();
                inline.save_event = "save_bank_account".into();
                if value.is_none() {
                    inline.display_value = Some("—".into());
                }
                if !self.can_manage {
                    inline = inline.readonly();
                }
                row = row.slot(slot, render(InlineEdit { field: inline })?);
            }
            rows.push(row);
        }

        let mut table = FlexTable::new(
            "payables-bank-accounts-table",
            self.bank_columns.flex_columns(),
            rows,
        );
        table.event = "bank_accounts_grid";
        table.caption = "Paying bank accounts";
        table.framed = false;
        table.zoom = self.bank_columns.zoom;
        table.suggestions = self.bank_columns.flex_suggestions();
        table.add_query = &self.bank_columns.add_query;
        table.empty = Some(TableEmpty::Content(Html::text(if self.can_manage {
            "No paying bank account details yet. Add details for an account used in payment batches."
        } else {
            "No paying bank account details yet."
        })));

        let mut heading = render(SectionHeading {
            id: "payables-bank-accounts-heading",
            title: "Paying bank accounts",
            class: "mt-6",
            description: "Bank account numbers, bank/SWIFT codes and bank-assigned payer IDs carried into payment batch files.",
            actions: if self.can_manage {
                render(Button {
                    id: "payables-bank-account-add",
                    button_type: "button",
                    event: "show_bank_account",
                    body: Html::text("Add bank account details"),
                    ..Button::default()
                })?
            } else {
                Html::EMPTY
            },
            ..SectionHeading::default()
        })?;
        heading.push(&render(Card {
            id: "payables-bank-accounts",
            role: "region",
            labelledby: "payables-bank-accounts-heading",
            inner_class: "p-0",
            body: render(table)?,
            ..Card::default()
        })?);
        Ok(heading)
    }

    pub(super) fn bank_account_dialog(&self, d: &BankAccountDraft) -> Result<Html> {
        let errors = |path: &str, label: &str| -> Vec<String> {
            d.errors
                .iter()
                .filter(|(p, _)| p == path)
                .map(|(_, m)| error_sentence(label, m))
                .collect()
        };
        let mut summary = ErrorSummary::new("payables-bank-account-errors");
        let mut listed = false;
        for (path, message) in &d.errors {
            let (element, label) = match path.as_str() {
                "ledger_account_id" => ("payables-bank-ledger-account", "Ledger account"),
                "bank_account_number" => ("payables-bank-number", "Bank account number"),
                "bank_code" => ("payables-bank-code", "Bank / SWIFT code"),
                "payer_id" => ("payables-bank-payer-id", "Payer ID"),
                _ => continue,
            };
            summary.push(element, error_sentence(label, message));
            listed = true;
        }
        let mut body = if listed {
            render(summary)?
        } else {
            Html::EMPTY
        };
        if let Some(notice) = &d.notice {
            body.push(&render(bilibi_ui::Alert {
                id: "payables-bank-account-notice",
                kind: StatusKind::Error,
                class: "mb-3",
                body: Html::text(notice),
            })?);
        }
        let options: Vec<Choice> = self
            .accounts
            .iter()
            .filter(|a| {
                matches!(a.account_type, AccountType::Asset | AccountType::Liability)
                    && !self
                        .bank_accounts
                        .iter()
                        .any(|b| b.ledger_account_id == a.id)
            })
            .map(|a| Choice::new(&a.name, a.id.to_string()).detail(&a.code))
            .collect();
        body.push(&render(
            Combobox::new(
                "payables-bank-ledger-account",
                "bank_account[ledger_account]",
            )
            .label("Ledger account *")
            .aria_label("Ledger account")
            .value(d.ledger_account.clone())
            .placeholder("Choose a bank or cash account")
            .options(options)
            .errors(errors("ledger_account_id", "Ledger account"))
            .attrs(bilibi_ui::Attrs {
                required: true,
                ..bilibi_ui::Attrs::default()
            }),
        )?);
        for (key, id, label, value, max) in [
            (
                "bank_account_number",
                "payables-bank-number",
                "Bank account number",
                &d.bank_account_number,
                "64",
            ),
            (
                "bank_code",
                "payables-bank-code",
                "Bank / SWIFT code",
                &d.bank_code,
                "32",
            ),
            (
                "payer_id",
                "payables-bank-payer-id",
                "Payer ID",
                &d.payer_id,
                "64",
            ),
        ] {
            body.push(&render(
                Field::in_form("bank_account", key)
                    .id(id)
                    .label(label)
                    .value(value.clone())
                    .attr("maxlength", max)
                    .errors(errors(key, label)),
            )?);
        }
        let mut actions = render(Button {
            id: "payables-bank-account-cancel",
            button_type: "button",
            event: "cancel_bank_account",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: "payables-bank-account-save",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            working: "Saving…",
            body: Html::text("Save bank details"),
            ..Button::default()
        })?);
        render(Modal {
            id: "payables-bank-account-modal",
            title: "Paying bank account details",
            description: &format!("For {}.", self.company),
            cancel_event: "cancel_bank_account",
            width: ModalWidth::Narrow,
            body: Form {
                id: "payables-bank-account-form",
                event: "bank_account_edit",
                change: true,
                class: "mt-4",
                body,
                actions: f::actions(actions)?,
            }
            .submit_event("save_bank_account_new")
            .map_err(|_| Error::Internal)?,
            ..Modal::default()
        })
    }

    pub(super) async fn save_bank_account_inline(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        let ledger_account_id = v["id"]
            .as_str()
            .and_then(|i| i.parse::<i64>().ok())
            .ok_or(Error::Invalid)?;
        let field = v["field"].as_str().ok_or(Error::Invalid)?;
        let (label, clear_flag) = match field {
            "bank_account_number" => ("Bank account number", "clear_bank_account_number"),
            "bank_code" => ("Bank / SWIFT code", "clear_bank_code"),
            "payer_id" => ("Payer ID", "clear_payer_id"),
            _ => return Err(Error::Invalid),
        };
        let key = format!("bank-{ledger_account_id}-{field}");
        let submitted = v["value"].as_str().ok_or(Error::Invalid)?.trim().to_owned();
        if !self.can_manage {
            self.statuses.put(
                key,
                CommitStatus::Error(
                    "You do not have permission to change the payables setup.".into(),
                ),
            );
            return Ok(());
        }
        let Some(company) = company(scope) else {
            return Ok(());
        };
        let mut input = json!({"company_id": company, "ledger_account_id": ledger_account_id});
        let shown = if submitted.is_empty() {
            input[clear_flag] = json!(true);
            "—".into()
        } else {
            input[field] = json!(submitted);
            submitted.clone()
        };
        let written = self
            .pages
            .write(
                db,
                scope,
                credential,
                "save_bank_account",
                "finance.payables.bank_account.put",
                input,
            )
            .await?;
        self.statuses
            .put(key, commit_status(written, label, &shown));
        Ok(())
    }

    pub(super) async fn add_bank_account(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        let Some(company) = company(scope) else {
            return Ok(());
        };
        let Some(d) = &mut self.bank_account else {
            return Ok(());
        };
        d.errors.clear();
        d.notice = None;
        let mut input = json!({"company_id": company});
        if let Ok(id) = d.ledger_account.trim().parse::<i64>() {
            input["ledger_account_id"] = json!(id);
        }
        for (key, text) in [
            ("bank_account_number", &d.bank_account_number),
            ("bank_code", &d.bank_code),
            ("payer_id", &d.payer_id),
        ] {
            let t = text.trim();
            if !t.is_empty() {
                input[key] = json!(t);
            }
        }
        match self
            .pages
            .write(
                db,
                scope,
                credential,
                "save_bank_account_new",
                "finance.payables.bank_account.put",
                input,
            )
            .await?
        {
            Written::Done(_) => {
                self.flash = Some((StatusKind::Success, "Paying bank account saved.".into()));
                self.bank_account = None;
            }
            Written::Forbidden => {
                d.notice = Some("You do not have permission to change the payables setup.".into());
            }
            Written::Changed => {
                d.notice = Some(
                    "Nothing was saved because something changed. Check the form and try again."
                        .into(),
                );
            }
            Written::Fields(fields) => {
                let mut loose = Vec::new();
                for (path, messages) in fields {
                    let known = matches!(
                        path.as_str(),
                        "ledger_account_id" | "bank_account_number" | "bank_code" | "payer_id"
                    );
                    for m in messages {
                        if known {
                            d.errors.push((path.clone(), m));
                        } else {
                            loose.push(m);
                        }
                    }
                }
                if !loose.is_empty() || d.errors.is_empty() {
                    d.notice = Some(if loose.is_empty() {
                        "The bank account details were not saved. Check the form and try again."
                            .into()
                    } else {
                        loose.join(" ")
                    });
                }
            }
        }
        Ok(())
    }

    pub(super) fn read_bank_account_form(&mut self, v: &Value) -> Result<()> {
        let values = params::form_values_checked(v, "bank_account", params::FIELD_LIMIT)
            .map_err(bilibi_database::Error::refused)?;
        if let Some(d) = &mut self.bank_account {
            for (key, into) in [
                ("ledger_account", &mut d.ledger_account),
                ("bank_account_number", &mut d.bank_account_number),
                ("bank_code", &mut d.bank_code),
                ("payer_id", &mut d.payer_id),
            ] {
                if let Some(text) = values.get(key) {
                    *into = text.clone();
                }
            }
        }
        Ok(())
    }
}

pub(super) fn parse_bank_accounts(result: Value) -> Vec<PaymentBankAccount> {
    serde_json::from_value(result["records"].clone()).unwrap_or_default()
}
