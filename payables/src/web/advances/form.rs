//! Record supplier advance modal dialog, choices, FX rate lookup, and submission.
use super::super::{company, format as f, fx, record_id, render, Pages, Written};
use super::{AdvanceOutcome, AdvancesTab};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{Account, AccountType};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    error_sentence, params, Alert, Attrs, Button, ButtonVariant, Choice, Combobox, ErrorSummary,
    Field, Form, Html, InputKind, Modal, ModalWidth, StatusKind,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct AdvanceDraft {
    vendor_id: String,
    payment_date: String,
    currency_code: String,
    exchange_rate: String,
    rate_hint: Option<String>,
    amount: String,
    paid_from_account_id: String,
    prepayment_account_id: String,
    reference: String,
    description: String,
    errors: BTreeMap<String, Vec<String>>,
    notice: Option<String>,
}

impl AdvancesTab {
    pub(in crate::web) async fn open_new(
        &mut self,
        pages: &Pages,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        if let Some(company) = company(scope) {
            if self.accounts.is_empty() {
                self.load_form_context(pages, db, scope, company).await;
            }
        }
        let today = pages.today(db, scope).await?.to_string();
        let book_code = self
            .book
            .as_ref()
            .map(|b| b.code.clone())
            .unwrap_or_default();
        let mut paid_from_account_id = String::new();
        if let Some(company) = company(scope) {
            if let Ok(Some(last)) = pages.payables.last_paid_from(db, scope, company).await {
                if self.is_eligible_paid_from(last) {
                    paid_from_account_id = last.to_string();
                }
            }
        }
        self.draft = Some(AdvanceDraft {
            payment_date: today,
            currency_code: book_code,
            paid_from_account_id,
            prepayment_account_id: self
                .default_advance_account_id
                .map(|id| id.to_string())
                .unwrap_or_default(),
            ..AdvanceDraft::default()
        });
        Ok(())
    }

    fn is_eligible_paid_from(&self, id: i64) -> bool {
        self.accounts.iter().any(|a| {
            a.id == id
                && a.postable()
                && matches!(a.account_type, AccountType::Asset | AccountType::Liability)
                && Some(a.id) != self.payable_account_id
        })
    }

    fn paid_from_choices(&self) -> Vec<Choice> {
        let eligible: Vec<Account> = self
            .accounts
            .iter()
            .filter(|a| self.is_eligible_paid_from(a.id))
            .cloned()
            .collect();
        bilibi_finance_ledger::money_first(eligible, &self.bank_linked)
            .into_iter()
            .map(|a| Choice::new(&a.name, a.id.to_string()).detail(&a.code))
            .collect()
    }

    fn account_choices(&self, types: &[AccountType]) -> Vec<Choice> {
        self.accounts
            .iter()
            .filter(|a| a.postable() && (types.is_empty() || types.contains(&a.account_type)))
            .map(|a| Choice::new(&a.name, a.id.to_string()).detail(&a.code))
            .collect()
    }

    fn vendor_choices(&self) -> Vec<Choice> {
        self.vendors
            .iter()
            .filter(|v| v.active && v.party.active())
            .map(|v| {
                let c = Choice::new(&v.party.name, v.id.to_string());
                if v.code.is_empty() {
                    c
                } else {
                    c.detail(&v.code)
                }
            })
            .collect()
    }

    pub(in crate::web) fn render_modal(&self) -> Result<Html> {
        let Some(d) = &self.draft else {
            return Ok(Html::EMPTY);
        };
        let field_errors = |path: &str, label: &str| -> Vec<String> {
            d.errors
                .get(path)
                .into_iter()
                .flatten()
                .map(|m| error_sentence(label, m))
                .collect()
        };
        let mut summary = ErrorSummary::new("payables-advance-errors");
        let mut has_summary = false;
        let mut alerts = Vec::new();
        for (path, msgs) in &d.errors {
            let mapped = match path.as_str() {
                "vendor_id" => Some(("payables-advance-vendor", "Supplier")),
                "payment_date" => Some(("payables-advance-date", "Payment date")),
                "currency_code" => Some(("payables-advance-currency", "Currency")),
                "exchange_rate" => Some(("payables-advance-rate", "Exchange rate")),
                "amount" => Some(("payables-advance-amount", "Amount")),
                "paid_from_account_id" => Some(("payables-advance-paid-from", "Paid from account")),
                "prepayment_account_id" => {
                    Some(("payables-advance-account", "Supplier advance account"))
                }
                "reference" => Some(("payables-advance-reference", "Reference")),
                "description" => Some(("payables-advance-description", "Description")),
                _ => None,
            };
            match mapped {
                Some((el, label)) => {
                    for msg in msgs {
                        summary.push(el, error_sentence(label, msg));
                        has_summary = true;
                    }
                }
                None => {
                    for msg in msgs {
                        alerts.push(f::alert_sentence(path, msg));
                    }
                }
            }
        }
        let mut body = if has_summary {
            render(summary)?
        } else {
            Html::EMPTY
        };
        if let Some(notice) = &d.notice {
            body.push(&render(Alert {
                id: "payables-advance-notice",
                kind: StatusKind::Error,
                class: "mb-3",
                body: Html::text(notice),
            })?);
        }
        if !alerts.is_empty() {
            body.push(&render(Alert {
                id: "payables-advance-base-error",
                kind: StatusKind::Error,
                class: "mb-3",
                body: Html::text(&alerts.join(" ")),
            })?);
        }

        body.push(&render(
            Combobox::new("payables-advance-vendor", "advance[vendor_id]")
                .label("Supplier *")
                .aria_label("Supplier")
                .value(d.vendor_id.clone())
                .placeholder("Choose a supplier")
                .options(self.vendor_choices())
                .errors(field_errors("vendor_id", "Supplier"))
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                }),
        )?);
        body.push(&render(
            Field::in_form("advance", "payment_date")
                .id("payables-advance-date")
                .label("Payment date")
                .kind(InputKind::Date)
                .value(&d.payment_date)
                .required()
                .errors(field_errors("payment_date", "Payment date")),
        )?);
        let book_code = self.book_currency();
        let is_foreign = !d.currency_code.is_empty()
            && !book_code.is_empty()
            && !d.currency_code.eq_ignore_ascii_case(book_code);
        body.push(&render(
            Combobox::new("payables-advance-currency", "advance[currency_code]")
                .label("Currency *")
                .aria_label("Currency")
                .value(d.currency_code.clone())
                .placeholder("Choose a currency")
                .options(fx::currency_choices(&self.currencies))
                .errors(field_errors("currency_code", "Currency"))
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                }),
        )?);
        if is_foreign {
            let hint = d
                .rate_hint
                .as_deref()
                .unwrap_or("Units of book currency per 1 unit of advance currency.");
            body.push(&render(
                Field::in_form("advance", "exchange_rate")
                    .id("payables-advance-rate")
                    .label(format!(
                        "Exchange rate ({} to {})",
                        d.currency_code, book_code
                    ))
                    .value(&d.exchange_rate)
                    .required()
                    .attr("inputmode", "decimal")
                    .hint(hint)
                    .errors(field_errors("exchange_rate", "Exchange rate")),
            )?);
        }
        body.push(&render(
            Field::in_form("advance", "amount")
                .id("payables-advance-amount")
                .label("Amount")
                .value(&d.amount)
                .required()
                .attr("inputmode", "decimal")
                .errors(field_errors("amount", "Amount")),
        )?);
        body.push(&render(
            Combobox::new(
                "payables-advance-paid-from",
                "advance[paid_from_account_id]",
            )
            .label("Paid from account *")
            .aria_label("Paid from account")
            .value(d.paid_from_account_id.clone())
            .placeholder("Choose bank or cash account")
            .options(self.paid_from_choices())
            .errors(field_errors("paid_from_account_id", "Paid from account"))
            .attrs(Attrs {
                required: true,
                ..Attrs::default()
            }),
        )?);
        let adv_hint = if self.default_advance_account_id.is_some() {
            "Defaults to the supplier advance account in Payables settings; choose another active asset account to override."
        } else {
            "Active asset account for supplier advances (or set a default in Payables settings)."
        };
        body.push(&render(
            Combobox::new("payables-advance-account", "advance[prepayment_account_id]")
                .label(if self.default_advance_account_id.is_some() {
                    "Supplier advance account"
                } else {
                    "Supplier advance account *"
                })
                .aria_label("Supplier advance account")
                .value(d.prepayment_account_id.clone())
                .placeholder("Choose an asset account")
                .options(self.account_choices(&[AccountType::Asset]))
                .hint(adv_hint)
                .errors(field_errors(
                    "prepayment_account_id",
                    "Supplier advance account",
                ))
                .attrs(Attrs {
                    required: self.default_advance_account_id.is_none(),
                    ..Attrs::default()
                }),
        )?);
        body.push(&render(
            Field::in_form("advance", "reference")
                .id("payables-advance-reference")
                .label("Reference")
                .value(&d.reference)
                .attr("maxlength", "100")
                .errors(field_errors("reference", "Reference")),
        )?);
        body.push(&render(
            Field::in_form("advance", "description")
                .id("payables-advance-description")
                .label("Description")
                .value(&d.description)
                .attr("maxlength", "500")
                .errors(field_errors("description", "Description")),
        )?);

        let mut actions = render(Button {
            id: "payables-advance-cancel",
            button_type: "button",
            event: "close_advance_form",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: "payables-advance-save",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            working: "Recording…",
            body: Html::text("Record advance"),
            ..Button::default()
        })?);

        render(Modal {
            id: "advance-modal",
            title: "Record supplier advance",
            description: "Post a prepayment to a supplier before bills arrive. Allocate it to posted bills later.",
            cancel_event: "close_advance_form",
            width: ModalWidth::Wide,
            body: Form {
                id: "payables-advance-form",
                event: "advance_form_edit",
                change: true,
                class: "mt-4",
                body,
                actions: f::actions(actions)?,
            }
            .submit_event("save_advance")
            .map_err(|_| Error::Internal)?,
            ..Modal::default()
        })
    }

    pub(super) async fn handle_form_edit(
        &mut self,
        pages: &Pages,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        v: &Value,
    ) -> Result<AdvanceOutcome> {
        let values = params::form_values_checked(v, "advance", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        let book_code = self.book_currency().to_owned();
        let mut lookup_pair: Option<(String, String)> = None;
        if let Some(d) = &mut self.draft {
            let prev_curr = d.currency_code.clone();
            let prev_date = d.payment_date.clone();
            d.vendor_id = values.get("vendor_id").cloned().unwrap_or_default();
            d.payment_date = values.get("payment_date").cloned().unwrap_or_default();
            d.currency_code = values
                .get("currency_code")
                .cloned()
                .unwrap_or_else(|| book_code.clone());
            d.amount = values.get("amount").cloned().unwrap_or_default();
            d.paid_from_account_id = values
                .get("paid_from_account_id")
                .cloned()
                .unwrap_or_default();
            d.prepayment_account_id = values
                .get("prepayment_account_id")
                .cloned()
                .unwrap_or_default();
            d.reference = values.get("reference").cloned().unwrap_or_default();
            d.description = values.get("description").cloned().unwrap_or_default();
            if let Some(rate) = values.get("exchange_rate") {
                d.exchange_rate = rate.clone();
            }
            let currency_changed = !d.currency_code.eq_ignore_ascii_case(&prev_curr);
            let is_foreign = !d.currency_code.is_empty()
                && !book_code.is_empty()
                && !d.currency_code.eq_ignore_ascii_case(&book_code);
            if !is_foreign {
                d.exchange_rate.clear();
                d.rate_hint = None;
            } else if currency_changed
                || (d.payment_date != prev_date && d.exchange_rate.trim().is_empty())
            {
                if currency_changed {
                    d.exchange_rate.clear();
                    d.rate_hint = None;
                }
                lookup_pair = Some((d.currency_code.clone(), d.payment_date.clone()));
            }
        }
        if let Some((curr, date)) = lookup_pair {
            if let Some((rate, eff)) = pages
                .lookup_spot_rate(db, scope, &curr, &book_code, &date)
                .await
            {
                if let Some(d) = &mut self.draft {
                    d.exchange_rate = rate.clone();
                    d.rate_hint = Some(fx::spot_rate_hint(&rate, &eff, &curr, &book_code));
                }
            } else if let Some(d) = &mut self.draft {
                d.rate_hint = None;
            }
        }
        Ok(AdvanceOutcome::Stay)
    }

    pub(super) async fn handle_save_advance(
        &mut self,
        pages: &Pages,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<AdvanceOutcome> {
        let Some(company) = company(scope) else {
            return Ok(AdvanceOutcome::Stay);
        };
        let values = params::form_values_checked(v, "advance", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        let book_code = self.book_currency().to_owned();
        let mut input = json!({ "company_id": company });
        if let Some(d) = &mut self.draft {
            d.errors.clear();
            d.notice = None;
            d.vendor_id = values.get("vendor_id").cloned().unwrap_or_default();
            d.payment_date = values.get("payment_date").cloned().unwrap_or_default();
            d.currency_code = values
                .get("currency_code")
                .cloned()
                .unwrap_or_else(|| book_code.clone());
            d.amount = values.get("amount").cloned().unwrap_or_default();
            d.paid_from_account_id = values
                .get("paid_from_account_id")
                .cloned()
                .unwrap_or_default();
            d.prepayment_account_id = values
                .get("prepayment_account_id")
                .cloned()
                .unwrap_or_default();
            d.reference = values.get("reference").cloned().unwrap_or_default();
            d.description = values.get("description").cloned().unwrap_or_default();
            if let Some(rate) = values.get("exchange_rate") {
                d.exchange_rate = rate.clone();
            }

            if let Ok(vid) = d.vendor_id.trim().parse::<i64>() {
                input["vendor_id"] = json!(vid);
            }
            input["payment_date"] = json!(d.payment_date.trim());
            input["amount"] = json!(d.amount.trim());
            if !d.currency_code.trim().is_empty() {
                input["currency_code"] = json!(d.currency_code.trim());
            }
            let is_foreign = !d.currency_code.is_empty()
                && !book_code.is_empty()
                && !d.currency_code.eq_ignore_ascii_case(&book_code);
            if is_foreign && !d.exchange_rate.trim().is_empty() {
                input["exchange_rate"] = json!(d.exchange_rate.trim());
            }
            if let Ok(paid_from) = d.paid_from_account_id.trim().parse::<i64>() {
                input["paid_from_account_id"] = json!(paid_from);
            }
            if let Ok(prep_acc) = d.prepayment_account_id.trim().parse::<i64>() {
                input["prepayment_account_id"] = json!(prep_acc);
            }
            if !d.reference.trim().is_empty() {
                input["reference"] = json!(d.reference.trim());
            }
            if !d.description.trim().is_empty() {
                input["description"] = json!(d.description.trim());
            }
        }
        match pages
            .write(
                db,
                scope,
                credential,
                "save_advance",
                "finance.payables.prepayment.record",
                input,
            )
            .await?
        {
            Written::Done(answer) => {
                self.draft = None;
                if let Some(id) = record_id(&answer) {
                    Ok(AdvanceOutcome::Created(id))
                } else {
                    Ok(AdvanceOutcome::Stay)
                }
            }
            Written::Fields(fields) => {
                if let Some(d) = &mut self.draft {
                    d.errors = fields;
                }
                Ok(AdvanceOutcome::Stay)
            }
            Written::Forbidden => {
                if let Some(d) = &mut self.draft {
                    d.notice = Some("You do not have permission to do that.".into());
                }
                Ok(AdvanceOutcome::Stay)
            }
            Written::Changed => {
                if let Some(d) = &mut self.draft {
                    d.notice = Some("Nothing was changed. Reload the page and try again.".into());
                }
                Ok(AdvanceOutcome::Stay)
            }
        }
    }
}
