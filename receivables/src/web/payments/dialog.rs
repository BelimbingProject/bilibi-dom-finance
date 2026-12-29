//! Record receipt dialog rendering and live currency / exchange-rate preview
//! for `Payments`.
use super::{discounts, Draft, Note, Payments};
use crate::web::{documents::reference, format as f, fx, render, Account, SETTINGS};
use bilibi_database::Result;
use bilibi_finance_ledger::Money;
use bilibi_ui::{
    Alert, Attrs, Button, ButtonVariant, Choice, Combobox, Field, Form, Html, InputKind,
    ModalWidth, SectionHeading, StatusKind,
};
use rust_decimal::Decimal;
use std::collections::BTreeSet;

impl Draft {
    pub(super) fn open_for_currency(&self, book_currency: &str) -> Vec<crate::Document> {
        let cur = self.fx.effective_currency(book_currency);
        self.open
            .iter()
            .filter(|d| cur.is_empty() || d.currency_code.eq_ignore_ascii_case(cur))
            .cloned()
            .collect()
    }

    pub(super) fn txn_figures(
        &self,
        catalog: &fx::FxCatalog,
        book_figures: &f::Figures,
    ) -> f::Figures {
        let code = self.fx.effective_currency(&book_figures.currency);
        let saved_units = self
            .open
            .iter()
            .find(|document| document.currency_code.eq_ignore_ascii_case(code))
            .map(|document| document.currency_minor_units);
        catalog.figures(code, saved_units, book_figures)
    }
}

impl Payments {
    pub(super) fn dialog(&self, draft: &Draft) -> Result<Html> {
        let value = |key: &str| draft.values.get(key).cloned().unwrap_or_default();
        let cur_code = draft
            .fx
            .effective_currency(&self.figures.currency)
            .to_ascii_uppercase();
        let is_foreign = draft.fx.is_foreign(&self.figures.currency);
        let txn_figures = draft.txn_figures(&self.fx_catalog, &self.figures);
        let open_cur = draft.open_for_currency(&self.figures.currency);

        let mut labels = vec![
            (
                "customer_id".to_owned(),
                "receivables-receipt-customer_id".to_owned(),
                "Customer".to_owned(),
            ),
            (
                "series_id".into(),
                "receivables-receipt-series_id".into(),
                "Series".into(),
            ),
            (
                "currency_code".into(),
                "receivables-receipt-currency_code".into(),
                "Currency".into(),
            ),
            (
                "rate_type".into(),
                "receivables-receipt-rate_type".into(),
                "Rate type".into(),
            ),
            (
                "exchange_rate".into(),
                "receivables-receipt-exchange_rate".into(),
                "Exchange rate".into(),
            ),
            (
                "payment_date".into(),
                "receivables-receipt-payment_date".into(),
                "Date received".into(),
            ),
            (
                "amount".into(),
                "receivables-receipt-amount".into(),
                "Amount received".into(),
            ),
            (
                "deposit_account_id".into(),
                "receivables-receipt-deposit_account_id".into(),
                "Deposited to".into(),
            ),
            (
                "realized_fx_gain_account_id".into(),
                "receivables-receipt-exchange_rate".into(),
                "Realized FX gain account".into(),
            ),
            (
                "realized_fx_loss_account_id".into(),
                "receivables-receipt-exchange_rate".into(),
                "Realized FX loss account".into(),
            ),
            (
                "allocations".into(),
                "receivables-receipt-total".into(),
                "The amounts applied".into(),
            ),
        ];
        for (i, d) in open_cur.iter().enumerate() {
            labels.push((
                format!("allocations.{i}.amount"),
                format!("receivables-receipt-alloc-{}", d.id),
                format!("Settled amount for {}", reference(d)),
            ));
            labels.push((
                format!("allocations.{i}.cash_discount_term_id"),
                format!("receivables-receipt-term-{}", d.id),
                format!("Cash discount term for {}", reference(d)),
            ));
            labels.push((
                format!("allocations.{i}.discount_amount"),
                format!("receivables-receipt-disc-{}", d.id),
                format!("Cash discount for {}", reference(d)),
            ));
        }
        let mut body = render(draft.errors.summary("receivables-receipt-errors", &labels))?;
        let needs_settings = draft.errors.0.contains_key("realized_fx_gain_account_id")
            || draft.errors.0.contains_key("realized_fx_loss_account_id")
            || draft
                .errors
                .0
                .values()
                .flatten()
                .any(|m| m.contains("Receivables settings"));
        if needs_settings {
            let mut text = Html::text("Set the missing account in ");
            text.push(&f::link(SETTINGS, "Receivables settings")?);
            text.push(&Html::text(", then try again."));
            body.push(&render(Alert {
                kind: StatusKind::Warning,
                id: "receivables-receipt-settings-link",
                body: text,
                ..Alert::default()
            })?);
        }
        let customers: Vec<Choice> = self
            .customers
            .iter()
            .map(|c| Choice::new(&c.name, c.id.to_string()).detail(&c.code))
            .collect();
        let series: Vec<Choice> = self
            .series
            .iter()
            .filter(|s| s.kind == "payment" && s.active)
            .map(|s| Choice::new(format!("{} ({})", s.name, s.code), s.id.to_string()))
            .collect();
        if series.is_empty() {
            let mut text = Html::text("There is no numbering series for receipts yet. Add one in ");
            text.push(&f::link(SETTINGS, "Receivables settings")?);
            text.push(&Html::text(", then come back."));
            body.push(&render(Alert {
                kind: StatusKind::Warning,
                id: "receivables-receipt-no-series",
                body: text,
                ..Alert::default()
            })?);
        }
        let deposits: Vec<Choice> = self
            .deposit_accounts()
            .into_iter()
            .map(Account::choice)
            .collect();
        let mut who = Html::EMPTY;
        who.push(&render(
            Combobox::new("receivables-receipt-customer_id", "receipt[customer_id]")
                .label("Customer")
                .aria_label("Customer")
                .placeholder("Choose a customer")
                .options(customers)
                .value(value("customer_id"))
                .errors(draft.errors.under("customer_id", "Customer"))
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                }),
        )?);
        who.push(&render(
            Field::in_form("receipt", "series_id")
                .id("receivables-receipt-series_id")
                .label("Series")
                .kind(InputKind::Select)
                .prompt(if series.is_empty() {
                    "No receipt series yet — add one in Settings"
                } else {
                    "Choose a series"
                })
                .options(series)
                .value(value("series_id"))
                .required()
                .errors(draft.errors.under("series_id", "Series")),
        )?);
        body.push(&f::two(who)?);

        let open_currencies: BTreeSet<&str> = draft
            .open
            .iter()
            .map(|d| d.currency_code.as_str())
            .collect();
        let currency_hint = if open_currencies.len() > 1 {
            Some(format!(
                "Open invoices in: {}.",
                open_currencies.into_iter().collect::<Vec<_>>().join(", ")
            ))
        } else {
            None
        };
        body.push(&draft.fx.render_currency_picker(
            "receipt",
            "receivables-receipt-currency_code",
            "Currency",
            &self.fx_catalog,
            &self.figures.currency,
            draft.errors.under("currency_code", "Currency"),
            currency_hint.as_deref(),
        )?);
        body.push(&draft.fx.render_rate_fields(
            "receipt",
            "receivables-receipt",
            &self.fx_catalog,
            &self.figures.currency,
            &draft.errors,
            true,
        )?);

        let amount_label = if is_foreign {
            format!("Amount received ({cur_code})")
        } else {
            "Amount received".to_owned()
        };
        let mut money = Html::EMPTY;
        money.push(&render(
            Field::in_form("receipt", "payment_date")
                .id("receivables-receipt-payment_date")
                .label("Date received")
                .kind(InputKind::Date)
                .value(value("payment_date"))
                .required()
                .hint("A receipt cannot settle an invoice dated after it.")
                .errors(draft.errors.under("payment_date", "Date received")),
        )?);
        money.push(&render(
            Field::in_form("receipt", "amount")
                .id("receivables-receipt-amount")
                .label(&amount_label)
                .attr("inputmode", "decimal")
                .value(value("amount"))
                .required()
                .errors(draft.errors.under("amount", "Amount received")),
        )?);
        body.push(&f::two(money)?);
        let mut deposit = Html::EMPTY;
        deposit.push(&render(
            Combobox::new(
                "receivables-receipt-deposit_account_id",
                "receipt[deposit_account_id]",
            )
            .label("Deposited to")
            .aria_label("Deposited to")
            .placeholder("Choose the bank or cash account")
            .options(deposits)
            .value(value("deposit_account_id"))
            .errors(draft.errors.under("deposit_account_id", "Deposited to"))
            .attrs(Attrs {
                required: true,
                ..Attrs::default()
            }),
        )?);
        deposit.push(&render(
            Field::in_form("receipt", "reference")
                .id("receivables-receipt-reference")
                .label("Reference")
                .attr("maxlength", "100")
                .hint("A cheque or transfer number, if there is one.")
                .value(value("reference"))
                .errors(draft.errors.under("reference", "Reference")),
        )?);
        body.push(&f::two(deposit)?);
        body.push(&render(
            Field::in_form("receipt", "description")
                .id("receivables-receipt-description")
                .label("Description")
                .attr("maxlength", "500")
                .value(value("description"))
                .errors(draft.errors.under("description", "Description")),
        )?);
        body.push(&render(SectionHeading {
            title: "Apply to invoices",
            description: "The whole receipt must be applied to invoices in the same currency.",
            ..SectionHeading::default()
        })?);
        if value("customer_id").is_empty() {
            body.push(&render(Note {
                id: "receivables-receipt-pick",
                text: "Choose a customer to see what they owe.",
            })?);
        } else if open_cur.is_empty() {
            let empty_msg = if draft.open.is_empty() {
                "This customer has no issued invoice that is still owed.".to_owned()
            } else {
                format!("This customer has no unpaid {cur_code} invoice.")
            };
            body.push(&render(Note {
                id: "receivables-receipt-none",
                text: &empty_msg,
            })?);
        }
        let selected_customer = value("customer_id")
            .parse::<i64>()
            .ok()
            .and_then(|id| self.customers.iter().find(|c| c.id == id));
        for (i, d) in open_cur.iter().enumerate() {
            body.push(&discounts::render_invoice_row(
                d,
                i,
                selected_customer,
                &draft.values,
                &draft.errors,
                &self.cash_discount_terms,
                self.discount_account,
                &txn_figures,
            )?);
        }
        let (settled, discount, cash_applied, received) =
            discounts::totals(&draft.values, &open_cur);
        let cur_suffix = if is_foreign {
            format!(" {cur_code}")
        } else {
            String::new()
        };
        let mut summary_text = if discount > Decimal::ZERO {
            format!(
                "Settled {}{cur_suffix} · Cash discount {}{cur_suffix} · Cash applied {}{cur_suffix} of {}{cur_suffix} received.",
                txn_figures.decimal(settled),
                txn_figures.decimal(discount),
                txn_figures.decimal(cash_applied),
                txn_figures.decimal(received)
            )
        } else {
            format!(
                "Applied {}{cur_suffix} of {}{cur_suffix} received.",
                txn_figures.decimal(cash_applied),
                txn_figures.decimal(received)
            )
        };
        if is_foreign {
            if let (Some(rate), Some(book_units)) = (
                draft.fx.parsed_rate(&self.figures.currency),
                self.figures.units(),
            ) {
                if received > Decimal::ZERO {
                    if let Ok(book_cash) = Money::convert(received, rate, book_units) {
                        summary_text.push_str(&format!(
                            " Book amount: {} {}.",
                            self.figures.money(book_cash),
                            self.figures.currency
                        ));
                    }
                }
            }
        }
        body.push(&render(Note {
            id: "receivables-receipt-total",
            text: &summary_text,
        })?);
        let form = render(Form {
            id: "receivables-receipt-form",
            event: "receipt_change",
            change: true,
            class: "mt-4",
            body,
            actions: Html::EMPTY,
        })?;
        let mut buttons = render(Button {
            id: "receivables-receipt-fill",
            button_type: "button",
            event: "apply_oldest",
            body: Html::text("Apply to oldest first"),
            ..Button::default()
        })?;
        buttons.push(&render(Button {
            id: "receivables-receipt-cancel",
            button_type: "button",
            event: "cancel_record",
            class: "ml-auto",
            body: Html::text("Cancel"),
            ..Button::default()
        })?);
        buttons.push(&render(Button {
            id: "receivables-receipt-save",
            button_type: "button",
            event: "save_receipt",
            variant: ButtonVariant::Primary,
            working: "Recording…",
            body: Html::text("Record receipt"),
            ..Button::default()
        })?);
        let mut inner = form;
        inner.push(&f::buttons(buttons)?);
        f::modal(
            "receivables-receipt-modal",
            "Record receipt",
            "Recording numbers the receipt and posts it to the ledger.",
            "cancel_record",
            ModalWidth::Wide,
            &self.flash,
            inner,
        )
    }
}
