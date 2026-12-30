//! The opening bills dialog on the Bills list: what only Payables says and
//! the columns of its source rows. The dialog is the ledger's, shared with
//! Receivables and Fixed assets.
use super::{format::opening_item_kind, PAGES};
use crate::POST_DOCUMENTS;
use bilibi_database::Result;
use bilibi_finance_ledger::{
    subledger::pages::{
        arrange, open_item, Grid, OpeningDialog, OpeningPage, OpeningRows, ReviewBook,
    },
    Money,
};
use bilibi_ui::{BuiltinColumn, Cell, Html};
use serde_json::Value;
use std::collections::HashMap;

pub(super) type Opening = OpeningDialog<Bills>;

static PAGE: OpeningPage = OpeningPage {
    register: &crate::opening::REGISTER,
    service: PAGES,
    import: "finance.payables.opening.import",
    stage: "finance.payables.opening.stage",
    context: "finance.payables.opening.context",
    capability: POST_DOCUMENTS,
    title: "Opening bills",
    description: "Import unpaid bills and unused supplier credits at the conversion date.",
    covers: "Import bills and unapplied credits, including partly settled items. Retain source gross and tax facts, map each item to its original control, and review each control separately. No new tax or ledger entry is posted.",
    recorded: "Reconciled register {register}. The source evidence is retained. To correct it, stage a new source export naming this register ID and request independent approval.",
    currency_hint: "Amounts must use the book's currency and decimal places.",
    csv_hint: "Paste the complete register: 1 to 500 rows, at most 128 KiB.",
    evidence_hint: None,
    check: "date, amount and account mapping",
    agrees: "The totals match the opening balances. The import creates no new journal entry.",
    permanent: "Source batches and reconciled registers are permanent evidence. A correction retains the prior register and requires dependent activity to be reversed first. The opening journal remains protected against reversal.",
};

pub(super) struct Bills {
    items: Grid,
}

impl OpeningRows for Bills {
    const PAGE: &'static OpeningPage = &PAGE;

    fn new() -> Result<Self> {
        Ok(Self {
            items: Grid::new(
                "conversion-rows",
                "opening_grid",
                "",
                vec![
                    BuiltinColumn::new("source", "Source ID"),
                    BuiltinColumn::new("type", "Item and source type"),
                    BuiltinColumn::new("system", "Source system"),
                    BuiltinColumn::new("currency", "Currency"),
                    BuiltinColumn::new("tax", "Source tax facts"),
                    BuiltinColumn::new("record", "Source record"),
                    BuiltinColumn::new("vendor", "Linked vendor"),
                    BuiltinColumn::new("date", "Original date"),
                    BuiltinColumn::new("original", "Original total").right(),
                    BuiltinColumn::new("balance", "Outstanding").right(),
                    BuiltinColumn::new("due", "Due date"),
                    BuiltinColumn::new("account", "Control account"),
                ],
            )?,
        })
    }

    fn rows(&self, book: &ReviewBook<'_>, rows: &[Value]) -> Result<Html> {
        // An amount finer than the book's decimal places shows as it was sent.
        let money = |value: &Value| {
            let text = value.as_str().unwrap_or("");
            Money::parse(text, book.units)
                .map_or_else(|_| text.to_owned(), |amount| amount.display(book.units))
        };
        let rows = rows
            .iter()
            .map(|row| {
                let text = |key: &str| row[key].as_str().unwrap_or("");
                let (currency, rate) = (text("currency_code"), text("exchange_rate"));
                let foreign =
                    !currency.is_empty() && !book.currency.is_empty() && currency != book.currency;
                let outstanding = if foreign {
                    format!(
                        "{} {currency} ({} {})",
                        text("outstanding"),
                        money(&row["functional_outstanding"]),
                        book.currency
                    )
                } else {
                    money(&row["outstanding"])
                };
                open_item(
                    row,
                    opening_item_kind(text("item_kind")),
                    text("vendor_name"),
                )
                .cell(
                    "currency",
                    Cell::text(if foreign && !rate.is_empty() {
                        format!("{currency} @ {rate}")
                    } else {
                        currency.to_owned()
                    }),
                )
                .cell(
                    "vendor",
                    Cell::text(format!(
                        "{} · {}",
                        row["vendor"]["party"]["name"].as_str().unwrap_or(""),
                        text("vendor_code")
                    )),
                )
                .cell("original", Cell::text(money(&row["original_total"])))
                .cell("balance", Cell::text(outstanding))
            })
            .collect();
        self.items.render(rows)
    }

    fn arrange(&mut self, event: &str, posted: &HashMap<String, String>) -> bool {
        arrange([&mut self.items], event, posted)
    }
}
