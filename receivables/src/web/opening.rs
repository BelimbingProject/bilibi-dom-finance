//! The opening invoices dialog on the Invoices list: what only Receivables
//! says, the columns of its source rows and the invoice series. The dialog is
//! the ledger's, shared with Payables and Fixed assets.
use super::{
    format::{opening_item_kind_label, Figures},
    fx, PAGES,
};
use crate::ISSUE;
use bilibi_agent_api::page::PageContracts;
use bilibi_database::{Db, Error, Result};
use bilibi_finance_ledger::{
    subledger::pages::{
        arrange, header_line, open_item, Entered, Grid, OpeningDialog, OpeningPage, OpeningRows,
        ReviewBook,
    },
    MinorUnits, Money,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{BuiltinColumn, Cell, Choice, Combobox, Html};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) type Opening = OpeningDialog<Invoices>;

static PAGE: OpeningPage = OpeningPage {
    register: &crate::opening::REGISTER,
    service: PAGES,
    import: "finance.receivables.opening.import",
    stage: "finance.receivables.opening.stage",
    context: "finance.receivables.opening.context",
    capability: ISSUE,
    title: "Opening invoices",
    description: "Import unpaid invoices and unused customer credits at the conversion date.",
    covers: "Include partly paid invoices. Match each item to the original control account. The import posts no new tax or journal entry.",
    recorded: "Reconciled register {register}. The source evidence is retained. To correct it, stage a new source export naming this register ID and request independent approval.",
    currency_hint: "Reconciliation currency for the opening control accounts. Foreign-currency CSV rows carry their own currency_code, exchange_rate, and functional_outstanding columns.",
    csv_hint: "Paste the complete register: 1 to 500 rows, at most 128 KiB.",
    evidence_hint: None,
    check: "date, currency, exchange rate, amount and account mapping",
    agrees: "The complete register reconciles in book currency to the approved opening account balances. This import records opening state and retains source evidence; it creates no new ledger entry.",
    permanent: "Source batches and reconciled registers are permanent evidence. A correction retains the prior register and requires dependent activity to be reversed first. The opening journal remains protected against reversal.",
};

fn figures(book: &ReviewBook<'_>) -> Figures {
    Figures::book(book.currency, u32::from(book.units.get()))
}

/// The active invoice series, for the one the opening items take.
async fn series(contracts: &PageContracts, db: &mut Db, scope: &Scope) -> Result<Vec<Choice>> {
    let company = scope.current_company().ok_or(Error::Invalid)?.get();
    let mut input = json!({"company_id":company,"page_size":100});
    let mut choices = Vec::new();
    loop {
        let mut answer = contracts
            .read(db, scope, "finance.receivables.series.list", &input)
            .await
            .map_err(|_| Error::Internal)?;
        let page = &mut answer["result"];
        choices.extend(
            page["records"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|series| series["kind"] == "invoice" && series["active"] == true)
                .map(|series| {
                    Choice::new(
                        series["name"].as_str().unwrap_or(""),
                        series["id"].to_string(),
                    )
                    .detail(series["code"].as_str().unwrap_or(""))
                }),
        );
        if page["next_after_code"].is_null() {
            return Ok(choices);
        }
        input["after_code"] = page["next_after_code"].take();
    }
}

pub(super) struct Invoices {
    items: Grid,
}

impl OpeningRows for Invoices {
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
                    BuiltinColumn::new("record", "Record"),
                    BuiltinColumn::new("date", "Original date"),
                    BuiltinColumn::new("original", "Original total").right(),
                    BuiltinColumn::new("balance", "Outstanding").right(),
                    BuiltinColumn::new("rate", "Exchange rate").right(),
                    BuiltinColumn::new("functional", "Book outstanding").right(),
                    BuiltinColumn::new("due", "Due date"),
                    BuiltinColumn::new("account", "Control account"),
                ],
            )?,
        })
    }

    fn amount(book: &ReviewBook<'_>, amount: Money) -> String {
        let figures = figures(book);
        figures.beside(&figures.money(amount))
    }

    fn header(context: &Value) -> String {
        let standard = header_line(&context["header"]);
        let foreign = header_line(&context["fx_header"]);
        if foreign.is_empty() {
            format!("CSV header: {standard}")
        } else {
            format!("CSV header: {standard} (or multi-currency: {foreign})")
        }
    }

    async fn fields(
        &self,
        contracts: &PageContracts,
        db: &mut Db,
        scope: &Scope,
        entered: &Entered<'_>,
    ) -> Result<Html> {
        super::render(
            Combobox::new("conversion-series_id", "conversion[series_id]")
                .label("Opening invoice series")
                .aria_label("Opening invoice series")
                .options(series(contracts, db, scope).await?)
                .value(entered.value("series_id"))
                .errors(entered.errors("series_id"))
                .hint("Use a dedicated invoice series for opening items."),
        )
    }

    fn complete(&self, input: &mut Value) -> std::result::Result<(), (&'static str, String)> {
        if let Some(text) = input["series_id"].as_str() {
            input["series_id"] = json!(text.parse::<i64>().ok());
        }
        Ok(())
    }

    fn rows(&self, book: &ReviewBook<'_>, rows: &[Value]) -> Result<Html> {
        let book_figures = figures(book);
        let shown = |value: &Value, figures: &Figures, units: MinorUnits| {
            value
                .as_str()
                .and_then(|text| Money::parse(text, units).ok())
                .map(|amount| figures.beside(&figures.money(amount)))
                .unwrap_or_default()
        };
        let rows = rows
            .iter()
            .map(|row| {
                let text = |key: &str| row[key].as_str().unwrap_or("");
                let currency = text("currency_code");
                let units = row["currency_minor_units"]
                    .as_i64()
                    .and_then(MinorUnits::new)
                    .ok_or(Error::Internal)?;
                let own = book_figures.for_document(currency, i16::from(units.get()));
                let booked = if row["functional_outstanding"].is_null() {
                    &row["outstanding"]
                } else {
                    &row["functional_outstanding"]
                };
                Ok(open_item(
                    row,
                    opening_item_kind_label(text("item_kind")),
                    text("customer_name"),
                )
                .cell("currency", Cell::text(currency))
                .cell(
                    "original",
                    Cell::text(shown(&row["original_total"], &own, units)),
                )
                .cell(
                    "balance",
                    Cell::text(shown(&row["outstanding"], &own, units)),
                )
                .cell(
                    "rate",
                    Cell::text(if fx::is_foreign_code(currency, book.currency) {
                        text("exchange_rate")
                    } else {
                        "1"
                    }),
                )
                .cell(
                    "functional",
                    Cell::text(shown(booked, &book_figures, book.units)),
                ))
            })
            .collect::<Result<_>>()?;
        self.items.render(rows)
    }

    fn arrange(&mut self, event: &str, posted: &HashMap<String, String>) -> bool {
        arrange([&mut self.items], event, posted)
    }
}
