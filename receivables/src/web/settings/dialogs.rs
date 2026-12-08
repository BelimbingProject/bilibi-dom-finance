//! Modal dialogs on Receivables settings: confirming a receivable-control
//! account switch and adding a new numbering series or tax code.
use super::Settings;
use crate::web::{
    format::{self as f, Errors},
    render, Account, Written,
};
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Attrs, Button, ButtonVariant, Choice, Combobox, ConfirmDialog, Field, Form, Html,
    InputKind, ModalWidth, StatusKind,
};
use serde_json::{json, Value};
use std::collections::HashMap;

/// A dialog for a new series or tax code; existing ones are edited in place.
pub(super) enum Dialog {
    Series {
        values: HashMap<String, String>,
        errors: Errors,
    },
    Tax {
        values: HashMap<String, String>,
        errors: Errors,
    },
}

impl Settings {
    /// Opens the Add numbering series dialog, prefilling sensible editable
    /// defaults for the first missing document kind whose standard code and
    /// prefix are unused.
    pub(super) fn new_series_dialog(&self) -> Dialog {
        let mut values = HashMap::new();
        values.insert("active".into(), "true".to_owned());
        for (code, name, kind, prefix, width) in crate::readiness::DEFAULT_SERIES {
            let has_active_kind = self.series.iter().any(|s| s.active && s.kind == kind);
            let code_taken = self
                .series
                .iter()
                .any(|s| s.code.eq_ignore_ascii_case(code));
            let prefix_taken = self.series.iter().any(|s| s.prefix == prefix);
            if !has_active_kind && !code_taken && !prefix_taken {
                values.insert("code".into(), code.into());
                values.insert("name".into(), name.into());
                values.insert("kind".into(), kind.into());
                values.insert("prefix".into(), prefix.into());
                values.insert("number_width".into(), width.to_string());
                break;
            }
        }
        Dialog::Series {
            values,
            errors: Errors::default(),
        }
    }

    fn has_missing_default_series(&self) -> bool {
        crate::readiness::DEFAULT_SERIES
            .iter()
            .any(|(code, _, kind, prefix, _)| {
                !self.series.iter().any(|s| s.active && s.kind == *kind)
                    && !self
                        .series
                        .iter()
                        .any(|s| s.code.eq_ignore_ascii_case(code))
                    && !self.series.iter().any(|s| s.prefix == *prefix)
            })
    }

    pub(super) fn series_actions(&self) -> Result<Html> {
        if !self.can_manage {
            return Ok(Html::EMPTY);
        }
        let mut actions = Html::EMPTY;
        if self.setup.is_some() && self.has_missing_default_series() {
            actions.push(&render(Button {
                id: "receivables-series-defaults",
                button_type: "button",
                event: "create_default_series",
                working: "Creating…",
                body: Html::text("Create standard series"),
                ..Button::default()
            })?);
        }
        actions.push(&render(Button {
            id: "receivables-series-add",
            button_type: "button",
            event: "show_series",
            body: Html::text("Add series"),
            ..Button::default()
        })?);
        Ok(actions)
    }

    pub(super) async fn create_default_series(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        if !self.can_manage {
            self.flash.set(StatusKind::Error, crate::web::DENIED);
            return Ok(());
        }
        match self
            .pages
            .write(
                db,
                scope,
                credential,
                "create_default_series",
                "finance.receivables.setup.configure",
                json!({"create_default_series": true}),
            )
            .await?
        {
            Written::Done(_) => self
                .flash
                .set(StatusKind::Success, "Standard numbering series saved."),
            Written::Invalid(fields) => self.flash.set(StatusKind::Error, f::sentences(&fields)),
            Written::Refused(message) => self.flash.set(
                StatusKind::Error,
                crate::web::worded(
                    message,
                    "You do not have permission to change the receivables setup.",
                ),
            ),
        }
        Ok(())
    }

    /// The confirmation before the receivable account is changed: the new
    /// account applies to new invoices only.
    pub(super) fn switch_dialog(&self) -> Result<Option<Html>> {
        let (Some(setup), Some(picked)) = (&self.setup, self.switching) else {
            return Ok(None);
        };
        let named = |id: i64| {
            self.accounts.iter().find(|a| a.id == id).map_or_else(
                || "an account that is not shown".into(),
                Account::choice_label,
            )
        };
        render(ConfirmDialog {
            id: "receivables-receivable-confirm",
            consequence: &format!(
                "Change the receivable account from {} to {}?",
                named(setup.receivable_account_id),
                named(picked)
            ),
            detail: "It applies to new invoices only. Invoices already issued keep the receivable account they were issued with.",
            confirm: "Change account",
            working: "Changing…",
            confirm_event: "confirm_receivable",
            cancel_event: "cancel_receivable",
            destructive: false,
        })
        .map(Some)
    }

    pub(super) fn dialog_html(&self) -> Result<Option<Html>> {
        let Some(dialog) = &self.dialog else {
            return Ok(None);
        };
        let (title, kind, fixed, values, errors) = match dialog {
            Dialog::Series { values, errors } => (
                "Add numbering series",
                "series",
                "Code, use, prefix and digits cannot be changed after saving.",
                values,
                errors,
            ),
            Dialog::Tax { values, errors } => (
                "Add tax code",
                "tax",
                "Code and rate cannot be changed after saving.",
                values,
                errors,
            ),
        };
        let description = format!("{}. {fixed}", self.company);
        let value = |key: &str| values.get(key).cloned().unwrap_or_default();
        let specs = std::cell::RefCell::new(Vec::<(String, String)>::new());
        let mut body = Html::EMPTY;
        let field = |key: &str, label: &str| -> Field {
            specs.borrow_mut().push((key.to_owned(), label.to_owned()));
            Field::in_form(kind, key)
                .id(format!("receivables-{kind}-{key}"))
                .label(label)
                .value(value(key))
                .errors(errors.under(key, label))
        };
        if kind == "series" {
            body.push(&render(
                field("code", "Code")
                    .attr("maxlength", "50")
                    .required()
                    .hint("A short identifier, such as INV."),
            )?);
            body.push(&render(
                field("name", "Name").attr("maxlength", "200").required(),
            )?);
            body.push(&render(
                field("kind", "Used for")
                    .kind(InputKind::Select)
                    .options(vec![
                        Choice::new("Invoices", "invoice"),
                        Choice::new("Credit notes", "credit_note"),
                        Choice::new("Receipts", "payment"),
                    ])
                    .prompt("Choose what it numbers")
                    .required(),
            )?);
            body.push(&render(
                field("prefix", "Prefix")
                    .attr("maxlength", "20")
                    .hint("Printed before the number, such as INV-."),
            )?);
            body.push(&render(
                field("number_width", "Digits")
                    .kind(InputKind::Number)
                    .attr("min", "1")
                    .attr("max", "12")
                    .hint("Numbers are padded to this many digits: prefix INV- with 5 digits gives INV-00001, then INV-00002. Empty means no padding: INV-1."),
            )?);
        } else {
            body.push(&render(
                field("code", "Code")
                    .attr("maxlength", "50")
                    .required()
                    .hint("A short identifier, such as SST."),
            )?);
            body.push(&render(
                field("name", "Name").attr("maxlength", "200").required(),
            )?);
            body.push(&render(
                field("rate", "Rate (percent)")
                    .attr("inputmode", "decimal")
                    .required()
                    .hint("6 means 6%."),
            )?);
            let account = field("account_id", "Tax account");
            body.push(&render(
                Combobox::new(account.id.clone(), account.name.clone())
                    .label("Tax account")
                    .aria_label("Tax account")
                    .value(account.value.clone())
                    .placeholder("Search liability accounts")
                    .options(self.account_choices("liability"))
                    .errors(account.errors.clone())
                    .attrs(Attrs { required: true, ..Attrs::default() })
                    .hint("Records tax payable to the tax authority. Tax timing depends on the tax type and applicable basis. Choosing an account does not determine your tax treatment."),
            )?);
        }
        let labels: Vec<_> = specs
            .borrow()
            .iter()
            .map(|(k, l)| (k.clone(), format!("receivables-{kind}-{k}"), l.clone()))
            .collect();
        let mut inner = render(errors.summary(&format!("receivables-{kind}-errors"), &labels))?;
        inner.push(&body);
        let mut actions = render(Button {
            id: &format!("receivables-{kind}-cancel"),
            button_type: "button",
            event: "cancel_dialog",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: &format!("receivables-{kind}-save"),
            button_type: "submit",
            variant: ButtonVariant::Primary,
            working: "Saving…",
            body: Html::text("Save"),
            ..Button::default()
        })?);
        let form = render(Form {
            id: &format!("receivables-{kind}-form"),
            event: if kind == "series" {
                "save_series"
            } else {
                "save_tax"
            },
            change: false,
            class: "mt-4",
            body: inner,
            actions: f::actions(actions)?,
        })?;
        Ok(Some(f::modal(
            &format!("receivables-{kind}"),
            title,
            &description,
            "cancel_dialog",
            ModalWidth::Narrow,
            &self.flash,
            form,
        )?))
    }

    /// The dialog's new series or tax code.
    pub(super) async fn save_new(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        series: bool,
        v: &Value,
    ) -> Result<()> {
        let form = params::form_values_checked(
            v,
            if series { "series" } else { "tax" },
            params::FIELD_LIMIT,
        )
        .map_err(bilibi_database::Error::refused)?;
        let (keys, contract): (&[&str], _) = match &self.dialog {
            Some(Dialog::Series { .. }) if series => (
                &["code", "name", "kind", "prefix"][..],
                "finance.receivables.series.create",
            ),
            Some(Dialog::Tax { .. }) if !series => (
                &["code", "name", "rate"][..],
                "finance.receivables.tax_code.create",
            ),
            _ => return Err(Error::Invalid),
        };
        let mut input = json!({});
        let mut local = Errors::default();
        for key in keys {
            let text = if *key == "prefix" {
                form.get(*key).map_or("", String::as_str)
            } else {
                f::posted(&form, key)
            };
            f::put(&mut input, key, text);
        }
        input["active"] = json!(true);
        if series {
            match f::posted(&form, "number_width") {
                "" => {}
                w => match w.parse::<i64>() {
                    Ok(n) => input["number_width"] = json!(n),
                    Err(_) => local
                        .0
                        .entry("number_width".into())
                        .or_default()
                        .push("must be a whole number".into()),
                },
            }
        } else if let Ok(account) = f::posted(&form, "account_id").parse::<i64>() {
            input["account_id"] = json!(account);
        } else {
            local
                .0
                .entry("account_id".into())
                .or_default()
                .push("can't be blank".into());
        }
        let restore = |this: &mut Self, errors: Errors, form: HashMap<String, String>| {
            this.dialog = Some(if series {
                Dialog::Series {
                    values: form,
                    errors,
                }
            } else {
                Dialog::Tax {
                    values: form,
                    errors,
                }
            });
        };
        if !local.is_empty() {
            restore(self, local, form);
            return Ok(());
        }
        let event = if series { "save_series" } else { "save_tax" };
        match self
            .pages
            .write(db, scope, credential, event, contract, input)
            .await?
        {
            Written::Done(_) => {
                self.dialog = None;
                self.flash.set(
                    StatusKind::Success,
                    if series {
                        "Numbering series saved."
                    } else {
                        "Tax code saved."
                    },
                );
            }
            Written::Invalid(fields) => restore(self, Errors(fields), form),
            Written::Refused(message) => {
                self.dialog = None;
                self.flash.set(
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
