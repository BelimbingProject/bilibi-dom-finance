//! The opening asset register dialog on the Assets list: what only Fixed
//! assets says, the source rows with their dimensions and class totals, and
//! the retained source history. The dialog is the ledger's, shared with
//! Payables and Receivables.
use super::{source_evidence::EvidenceView, PAGES};
use crate::ACQUIRE;
use bilibi_database::Result;
use bilibi_finance_ledger::{
    dates,
    subledger::pages::{
        arrange, header_line, Grid, OpeningDialog, OpeningPage, OpeningRows, ReviewBook,
    },
    Money,
};
use bilibi_ui::{BuiltinColumn, Cell, FlexRow, Html};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) type Opening = OpeningDialog<Assets>;

static PAGE: OpeningPage = OpeningPage {
    register: &crate::opening::REGISTER,
    service: PAGES,
    import: "finance.fixed_assets.opening.import",
    stage: "finance.fixed_assets.opening.stage",
    context: "finance.fixed_assets.opening.context",
    capability: ACQUIRE,
    title: "Opening asset register",
    description: "Import the assets in use on the conversion date.",
    covers: crate::opening::CONVENTION,
    recorded: "Register {register} is reconciled. To correct it, upload a new export and ask for approval.",
    currency_hint: "Amounts must use the book's currency and decimal places.",
    csv_hint: "Paste the complete register: 1 to 500 rows, at most 128 KiB. Add optional dimension:<code> columns after residual_value.",
    evidence_hint: Some("Optional evidence array; each record names source_id: history, source_period_expense and tax_capital_allowances. See the opening guide. These facts create no postings and do not change the prospective estimate."),
    check: "date, amount and account mapping",
    agrees: "The complete register reconciles exactly to the approved opening account balances. This import records opening state and retains source evidence; it creates no new ledger entry.",
    permanent: "This cannot be deleted. To correct it, first reverse what was posted from it.",
};

/// The dimension values of a source row or an opening balance.
fn dimensions(tagged: &Value, untagged: &str) -> String {
    let Some(values) = tagged.as_array() else {
        return "—".into();
    };
    if values.is_empty() {
        return untagged.into();
    }
    values
        .iter()
        .map(|tag| {
            let named = |name: &str, code: &str| {
                tag[name]
                    .as_str()
                    .or_else(|| tag[code].as_str())
                    .unwrap_or("")
            };
            let dimension = named("dimension_name", "dimension_code");
            let value = named("value_name", "value_code");
            match tag["value_code"].as_str().unwrap_or("") {
                code if code.is_empty() || code == value => format!("{dimension}: {value}"),
                code => format!("{dimension}: {value} ({code})"),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn money(book: &ReviewBook<'_>, value: &Value) -> Cell {
    Cell::text(
        value
            .as_str()
            .and_then(|text| Money::parse(text, book.units).ok())
            .map(|amount| amount.display(book.units))
            .unwrap_or_default(),
    )
}

fn row_columns(split: bool) -> Vec<BuiltinColumn> {
    let mut columns = vec![
        BuiltinColumn::new("source", "Source ID"),
        BuiltinColumn::new("record", "Record"),
        BuiltinColumn::new("date", "Original date"),
        BuiltinColumn::new("original", "Source cost").right(),
        BuiltinColumn::new("balance", "Carrying value").right(),
        BuiltinColumn::new("accumulated", "Source accumulation").right(),
        BuiltinColumn::new("remaining", "Remaining months").right(),
        BuiltinColumn::new("residual", "Residual value").right(),
        BuiltinColumn::new("service", "In-service date"),
        BuiltinColumn::new("cost_account", "Cost account"),
        BuiltinColumn::new("accumulated_account", "Accumulation account"),
    ];
    if split {
        columns.push(BuiltinColumn::new("dimensions", "Dimensions"));
    }
    columns
}

fn balance_columns(split: bool) -> Vec<BuiltinColumn> {
    let mut columns = vec![BuiltinColumn::new("account", "Account")];
    if split {
        columns.push(BuiltinColumn::new("dimensions", "Dimensions"));
    }
    columns.extend([
        BuiltinColumn::new("register", "Register balance").right(),
        BuiltinColumn::new("opening", "Opening balance").right(),
        BuiltinColumn::new("difference", "Difference").right(),
    ]);
    columns
}

/// One table with a form for rows that carry dimensions and one for rows that
/// do not, each with columns of its own.
struct Split {
    plain: Grid,
    tagged: Grid,
}

impl Split {
    fn render(&self, tagged: bool, rows: Vec<FlexRow>) -> Result<Html> {
        if tagged { &self.tagged } else { &self.plain }.render(rows)
    }
}

pub(super) struct Assets {
    items: Split,
    balances: Split,
    classes: Grid,
    evidence: EvidenceView,
}

impl OpeningRows for Assets {
    const PAGE: &'static OpeningPage = &PAGE;

    fn new() -> Result<Self> {
        const BALANCES: &str = "Opening reconciliation; balances are debit-positive";
        Ok(Self {
            items: Split {
                plain: Grid::new("conversion-rows", "opening_grid", "", row_columns(false))?,
                tagged: Grid::new(
                    "conversion-rows-split",
                    "opening_grid",
                    "",
                    row_columns(true),
                )?,
            },
            balances: Split {
                plain: Grid::new(
                    "conversion-balances",
                    "balance_grid",
                    BALANCES,
                    balance_columns(false),
                )?,
                tagged: Grid::new(
                    "conversion-balances-split",
                    "balance_grid",
                    BALANCES,
                    balance_columns(true),
                )?,
            },
            classes: Grid::new(
                "conversion-classes",
                "class_grid",
                "Source totals by class and account pair",
                vec![
                    BuiltinColumn::new("class", "Category"),
                    BuiltinColumn::new("cost_account", "Cost account"),
                    BuiltinColumn::new("accumulated_account", "Accumulation account"),
                    BuiltinColumn::new("cost", "Source cost").right(),
                    BuiltinColumn::new("accumulated", "Source accumulation").right(),
                    BuiltinColumn::new("carrying", "Carrying value").right(),
                ],
            )?,
            evidence: EvidenceView::default(),
        })
    }

    fn header(context: &Value) -> String {
        format!(
            "CSV header: {}, with optional dimension:<code> columns",
            header_line(&context["header"])
        )
    }

    fn complete(&self, input: &mut Value) -> std::result::Result<(), (&'static str, String)> {
        let source = input["source_evidence"].as_str().unwrap_or("").trim();
        input["source_evidence"] = if source.is_empty() {
            json!([])
        } else {
            serde_json::from_str(source).map_err(|_| {
                (
                    "source_evidence",
                    "must be a valid JSON array; each record names source_id".to_owned(),
                )
            })?
        };
        Ok(())
    }

    fn rows(&self, book: &ReviewBook<'_>, rows: &[Value]) -> Result<Html> {
        let tagged = rows
            .iter()
            .any(|row| row["dimensions"].as_array().is_some_and(|d| !d.is_empty()));
        let rows = rows
            .iter()
            .map(|asset| {
                let text = |key: &str| asset[key].as_str().unwrap_or("");
                let row = FlexRow::new(text("source_id"))
                    .cell("source", Cell::text(text("source_id")))
                    .cell("record", Cell::text(text("description")))
                    .cell(
                        "date",
                        Cell::text(dates::display_text(text("acquisition_date"))),
                    )
                    .cell("original", money(book, &asset["cost"]))
                    .cell("balance", money(book, &asset["carrying_value"]))
                    .cell(
                        "accumulated",
                        money(book, &asset["accumulated_depreciation"]),
                    )
                    .cell(
                        "remaining",
                        Cell::text(asset["remaining_life_months"].to_string()),
                    )
                    .cell("residual", money(book, &asset["residual_value"]))
                    .cell(
                        "service",
                        Cell::text(dates::display_text(text("in_service_date"))),
                    )
                    .cell("cost_account", Cell::text(text("cost_account_id_code")))
                    .cell(
                        "accumulated_account",
                        Cell::text(text("accumulated_account_id_code")),
                    );
                if tagged {
                    row.cell(
                        "dimensions",
                        Cell::text(dimensions(&asset["dimensions"], "—")),
                    )
                } else {
                    row
                }
            })
            .collect();
        self.items.render(tagged, rows)
    }

    fn totals(&self, book: &ReviewBook<'_>, facts: &Value) -> Result<Html> {
        let mut body = Html::EMPTY;
        if let Some(classes) = facts["class_totals"].as_array() {
            let rows = classes
                .iter()
                .map(|class| {
                    let text = |key: &str| Cell::text(class[key].as_str().unwrap_or(""));
                    FlexRow::new(format!(
                        "{}-{}-{}",
                        class["category_id"],
                        class["cost_account_id"],
                        class["accumulated_account_id"]
                    ))
                    .cell("class", text("category_name"))
                    .cell("cost_account", text("cost_account"))
                    .cell("accumulated_account", text("accumulated_account"))
                    .cell("cost", money(book, &class["cost"]))
                    .cell(
                        "accumulated",
                        money(book, &class["accumulated_depreciation"]),
                    )
                    .cell("carrying", money(book, &class["carrying_value"]))
                })
                .collect();
            body.push(&self.classes.render(rows)?);
        }
        if let Some(accounts) = facts["reconciliation"].as_array() {
            let tagged = accounts.iter().any(|row| !row["dimensions"].is_null());
            let rows = accounts
                .iter()
                .enumerate()
                .map(|(index, account)| {
                    let row = FlexRow::new(format!("{}-{index}", account["account_id"]))
                        .cell(
                            "account",
                            Cell::text(account["account_code"].as_str().unwrap_or("")),
                        )
                        .cell("register", money(book, &account["register_balance"]))
                        .cell("opening", money(book, &account["opening_balance"]))
                        .cell("difference", money(book, &account["difference"]));
                    if tagged {
                        row.cell(
                            "dimensions",
                            Cell::text(dimensions(&account["dimensions"], "No dimension value")),
                        )
                    } else {
                        row
                    }
                })
                .collect();
            body.push(&self.balances.render(tagged, rows)?);
        }
        Ok(body)
    }

    fn evidence(&mut self, book: &ReviewBook<'_>, facts: &Value) -> Result<Html> {
        let mut body = Html::EMPTY;
        for (source, evidence) in facts["source_evidence"].as_object().into_iter().flatten() {
            body.push(&self.evidence.render(source, evidence, book.units)?);
        }
        Ok(body)
    }

    fn arrange(&mut self, event: &str, posted: &HashMap<String, String>) -> bool {
        if event.starts_with("source_evidence_grid:") {
            self.evidence.handle(event, posted);
            return true;
        }
        arrange(
            [
                &mut self.items.plain,
                &mut self.items.tagged,
                &mut self.balances.plain,
                &mut self.balances.tagged,
                &mut self.classes,
            ],
            event,
            posted,
        )
    }
}
