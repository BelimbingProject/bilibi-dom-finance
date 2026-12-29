//! Exchange-rate confirmation dialog for posting a foreign-currency bank
//! statement line directly as a bank charge or interest.
use super::{render, Pages};
use crate::{BankAccount, PostLine, ReconciliationItem};
use bilibi_database::{Db, Error, Result};
use bilibi_finance_ledger::{dates, MinorUnits, Money};
use bilibi_tenancy::Scope;
use bilibi_ui::{Alert, Button, ButtonVariant, Field, Form, Html, Modal, StatusKind};

/// Active foreign-currency charge/interest posting dialog state.
#[derive(Clone, Debug)]
pub(in crate::web::reconciliation) struct PostDialog {
    pub account_id: i64,
    pub line_id: i64,
    pub kind: &'static str,
    pub line_date: String,
    pub original_description: String,
    pub amount: Money,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub book_currency_code: String,
    pub book_minor_units: MinorUnits,
    pub rate: String,
    pub rate_hint: String,
    pub description: String,
    pub error: Option<String>,
}

impl PostDialog {
    pub(in crate::web::reconciliation) async fn open(
        db: &mut Db,
        pages: &Pages,
        scope: &Scope,
        account: &BankAccount,
        item: &ReconciliationItem,
        kind: &'static str,
        minor_units: MinorUnits,
        book_minor_units: MinorUnits,
    ) -> Option<Self> {
        let line_id = item.statement_line_id?;
        let line_date = item.item_date.to_string();
        let (rate, rate_hint) = match pages
            .lookup_spot_rate(
                db,
                scope,
                &account.currency_code,
                &account.book_currency_code,
                &line_date,
            )
            .await
        {
            Some((r, eff)) => {
                let hint = super::super::fx::spot_rate_hint(
                    &r,
                    &eff,
                    &account.currency_code,
                    &account.book_currency_code,
                );
                (r, hint)
            }
            None => (
                String::new(),
                format!(
                    "No spot rate on or before {}. Enter 1 {} = ? {}.",
                    dates::display_text(&line_date),
                    account.currency_code,
                    account.book_currency_code
                ),
            ),
        };
        Some(Self {
            account_id: account.id,
            line_id,
            kind,
            line_date,
            original_description: item.description.clone(),
            amount: item.amount.abs(),
            currency_code: account.currency_code.clone(),
            minor_units,
            book_currency_code: account.book_currency_code.clone(),
            book_minor_units,
            rate,
            rate_hint,
            description: item.description.clone(),
            error: None,
        })
    }

    pub(in crate::web::reconciliation) fn to_post_line(
        &self,
    ) -> std::result::Result<PostLine, String> {
        let rate_trimmed = self.rate.trim();
        let exchange_rate = if rate_trimmed.is_empty() {
            None
        } else {
            let parsed = crate::currency::parse_rate_text(rate_trimmed, "exchange_rate")
                .map_err(|e| format!("Exchange rate: {}", super::super::format::refusal(&e)))?;
            Some(parsed)
        };
        let description = {
            let trimmed = self.description.trim();
            if trimmed.is_empty() || trimmed == self.original_description {
                None
            } else {
                Some(trimmed.to_owned())
            }
        };
        Ok(PostLine {
            kind: self.kind.into(),
            description,
            exchange_rate,
        })
    }

    pub(in crate::web::reconciliation) fn render_modal(&self) -> Result<Html> {
        let verb = if self.kind == "charge" {
            "Post bank charge"
        } else {
            "Post interest"
        };
        let mut body = Html::EMPTY;
        if let Some(err) = &self.error {
            let mut alert_body = Html::text(err);
            if err.contains("charges account") || err.contains("interest account") {
                alert_body.push(&Html::text(" "));
                let href = format!("/finance/reconciliation?edit={}", self.account_id);
                alert_body.push(&render(bilibi_ui::ActionLink {
                    href: &href,
                    body: Html::text("Edit bank account"),
                    ..bilibi_ui::ActionLink::default()
                })?);
            }
            body.push(&render(Alert {
                id: "post-line-error",
                kind: StatusKind::Error,
                body: alert_body,
                ..Alert::default()
            })?);
        }
        let preview_line = match crate::currency::parse_rate_text(&self.rate, "exchange_rate")
            .ok()
            .and_then(|r| Money::convert(self.amount.amount(), r, self.book_minor_units).ok())
        {
            Some(func) if func.is_positive() => format!(
                "{} on {} posts as {} (1 {} = {} {}).",
                super::super::fx::format_amount(
                    self.amount,
                    Some(self.minor_units),
                    &self.currency_code
                ),
                dates::display_text(&self.line_date),
                super::super::fx::format_amount(
                    func,
                    Some(self.book_minor_units),
                    &self.book_currency_code
                ),
                self.currency_code,
                self.rate.trim(),
                self.book_currency_code
            ),
            _ => format!(
                "{} on {}. Enter an exchange rate to see the {} equivalent.",
                super::super::fx::format_amount(
                    self.amount,
                    Some(self.minor_units),
                    &self.currency_code
                ),
                dates::display_text(&self.line_date),
                self.book_currency_code
            ),
        };
        body.push(&render(Alert {
            id: "post-line-preview",
            kind: StatusKind::Info,
            body: Html::text(&preview_line),
            ..Alert::default()
        })?);
        body.push(&render(
            Field::in_form("post_line", "exchange_rate")
                .id("post-line-exchange-rate")
                .label(format!(
                    "Exchange rate (1 {} to {})",
                    self.currency_code, self.book_currency_code
                ))
                .value(&self.rate)
                .hint(&self.rate_hint)
                .required(),
        )?);
        body.push(&render(
            Field::in_form("post_line", "description")
                .id("post-line-description")
                .label("Description")
                .value(&self.description)
                .attr("maxlength", "500"),
        )?);
        let mut buttons = render(Button {
            id: "post-line-cancel",
            button_type: "button",
            event: "cancel_post_line",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        buttons.push(&render(Button {
            id: "post-line-submit",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            working: "Posting…",
            body: Html::text(verb),
            ..Button::default()
        })?);
        let form = Form {
            id: "post-line-form",
            event: "post_line_change",
            change: true,
            class: "mt-4",
            body,
            actions: super::super::dialog_row(buttons)?,
        }
        .submit_event("confirm_post_line")
        .map_err(|_| Error::Internal)?;
        render(Modal {
            id: "post-line-modal",
            title: verb,
            description: &format!(
                "Posts a {} entry in {} and matches this statement line.",
                self.kind, self.book_currency_code
            ),
            cancel_event: "cancel_post_line",
            body: form,
            ..Modal::default()
        })
    }
}
