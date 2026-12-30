//! Credit settlements on the bill page: what only Payables says and how it
//! writes an amount. The panel is the ledger's, shared with Receivables.
use super::{Pages, PAGES};
use crate::POST_PAYMENTS;
use bilibi_database::Result;
use bilibi_finance_ledger::{
    subledger::pages::{text, CreditAmounts, CreditPage, CreditPanel},
    MinorUnits, Money,
};
use bilibi_ui::Html;
use serde_json::Value;

pub(super) use bilibi_finance_ledger::subledger::pages::{balance_params, balance_query};

static PAGE: CreditPage = CreditPage {
    service: PAGES,
    context: "finance.payables.credit.context",
    apply: "finance.payables.credit.apply",
    refund: "finance.payables.credit.refund",
    reverse: "finance.payables.settlement.reverse",
    capability: POST_PAYMENTS,
    refund_verb: "Receive supplier refund",
    party: "Supplier",
    document_number: "party_document_number",
    document_date: "document_date",
};

pub(super) fn panel(pages: &Pages) -> Result<CreditPanel> {
    CreditPanel::new(&PAGE, pages.contracts.clone())
}

/// The panel of a bill page whose amounts have these decimal places, or the
/// book's while they are not read.
pub(super) fn body(
    panel: &CreditPanel,
    kind: &str,
    events: &[Value],
    units: Option<MinorUnits>,
) -> Result<Html> {
    let units = units.or_else(|| {
        panel.context()["book"]["minor_units"]
            .as_i64()
            .and_then(MinorUnits::new)
    });
    panel.body(kind, events, &Amounts(units))
}

struct Amounts(Option<MinorUnits>);

impl CreditAmounts for Amounts {
    fn amount(&self, value: &Value) -> Option<String> {
        self.0.map(|units| {
            Money::parse(&text(value), units).map_or_else(|_| "—".into(), |m| m.display(units))
        })
    }

    fn settled(&self, event: &Value) -> String {
        text(&event["amount"])
            .parse()
            .map_or_else(|_| "—".into(), |m| Money::display_decimal(m, self.0))
    }
}
