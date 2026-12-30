//! Credit settlements on the invoice page: what only Receivables says, how it
//! writes an amount and the exchange rate of a foreign refund. The panel is
//! the ledger's, shared with Payables.
use super::{format::Figures, fx, Pages, PAGES};
use crate::POST_PAYMENTS;
use bilibi_database::Result;
use bilibi_finance_ledger::{
    subledger::pages::{text, CreditAmounts, CreditPage, CreditPanel},
    Money,
};
use rust_decimal::Decimal;
use serde_json::Value;

pub(super) use bilibi_finance_ledger::subledger::pages::{balance_params, balance_query};

static PAGE: CreditPage = CreditPage {
    service: PAGES,
    context: "finance.receivables.credit.context",
    apply: "finance.receivables.credit.apply",
    refund: "finance.receivables.credit.refund",
    reverse: "finance.receivables.settlement.reverse",
    capability: POST_PAYMENTS,
    refund_verb: "Refund credit",
    party: "Party",
    document_number: "document_reference",
    document_date: "issue_date",
};

pub(super) fn panel(pages: &Pages) -> Result<CreditPanel> {
    CreditPanel::new(&PAGE, pages.contracts.clone())
}

/// The amounts of a document in a currency of its own, beside the book's.
pub(super) struct Amounts<'a> {
    pub currency: &'a str,
    pub units: i16,
    pub book: &'a Figures,
}

impl Amounts<'_> {
    fn foreign(&self) -> bool {
        fx::is_foreign_code(self.currency, &self.book.currency)
    }
}

fn money(value: &Value, figures: &Figures) -> Option<String> {
    figures.units().map(|units| {
        Money::parse(&text(value), units)
            .map_or_else(|_| "—".into(), |m| figures.beside(&figures.money(m)))
    })
}

impl CreditAmounts for Amounts<'_> {
    fn amount(&self, value: &Value) -> Option<String> {
        money(value, &self.book.for_document(self.currency, self.units))
    }

    fn settled(&self, event: &Value) -> String {
        let decimal = |key: &str| text(&event[key]).parse::<Decimal>().ok();
        decimal("amount").map_or_else(
            || "—".into(),
            |amount| {
                fx::dual_decimal_fact_text(
                    amount,
                    self.currency,
                    self.units,
                    decimal("functional_amount"),
                    self.book,
                )
            },
        )
    }

    fn exchange(&self, facts: &Value) -> Vec<(&'static str, String)> {
        let document = self.book.for_document(self.currency, self.units);
        let Some(units) = self
            .book
            .units()
            .filter(|_| self.foreign() && document.units().is_some())
        else {
            return Vec::new();
        };
        let booked = Some(&facts["functional_amount"])
            .filter(|amount| !amount.is_null())
            .and_then(|amount| money(amount, self.book))
            .map(|amount| ("Book amount", amount));
        let gain_or_loss = Money::parse(&text(&facts["realized_fx_gain_loss"]), units)
            .ok()
            .and_then(|amount| fx::fx_gain_loss_label_value(amount, self.book));
        booked.into_iter().chain(gain_or_loss).collect()
    }

    fn refund_rate(&self) -> Option<String> {
        self.foreign().then(|| {
            format!(
                "Exchange rate (1 {} → {})",
                self.currency, self.book.currency
            )
        })
    }
}
