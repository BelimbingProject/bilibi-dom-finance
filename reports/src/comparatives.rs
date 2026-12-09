//! Fiscal comparatives for the management reports: a column layout of
//! fiscal-year relative actual columns (`BASE`, `BASE-1`, ... counted from the
//! fiscal year of an anchor date), calculated columns (difference, percent
//! change and a months-elapsed average) and the company's saved layouts.
//!
//! This is a column layer over the existing statement sections, not a second
//! report engine: the same `layout::sections` arrange the accounts and the
//! same `statement::profit_and_loss` / `balance_sheet` add the actual columns.
//! A calculated column is appended to every row and total afterwards, so a
//! comparative report is the ordinary report with more columns.

use crate::{
    configuration::COMPARATIVE_LAYOUTS, ratios, statement::Column as Totals, CalculatedColumn,
    Column, Group, Header, ProfitAndLoss, RatioLine, RatioReport, Reports, ReportsError, Result,
};
use bilibi_finance_ledger::{FieldError, FiscalYear, LedgerError, MinorUnits, Money, TotalsQuery};
use jiff::civil::Date;
use jiff::Span;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

/// The most columns a comparative layout may hold.
pub const MAX_COLUMNS: usize = 64;
/// The most actual columns (ledger reads) a comparative layout may hold.
pub const MAX_ACTUALS: usize = 32;
/// The earliest fiscal-year offset a column may name (`BASE-20`).
const MAX_OFFSET: i32 = -20;
/// The longest fiscal year the ledger keeps, in months.
const MAX_MONTHS: u8 = 24;

/// Which statement a comparative layout is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparativeKind {
    ProfitAndLoss,
    BalanceSheet,
}

impl ComparativeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProfitAndLoss => "profit_and_loss",
            Self::BalanceSheet => "balance_sheet",
        }
    }
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "profit_and_loss" => Some(Self::ProfitAndLoss),
            "balance_sheet" => Some(Self::BalanceSheet),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::ProfitAndLoss => "Profit and loss",
            Self::BalanceSheet => "Balance sheet",
        }
    }
}

/// Whether a column is the movement in its months or the year-to-date figure
/// through its last month. A balance sheet takes only year-to-date columns,
/// each a balance as of its last day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Periodic,
    Ytd,
}

/// One column of a comparative layout, in display order. Positions in
/// `left`, `right` and `source` count from 1 and must name an earlier column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ColumnSpec {
    /// A ledger column: fiscal year `BASE + fiscal_offset` (0 is BASE, -1 is
    /// BASE-1), months `period` within it, as a movement or year to date.
    Actual(ActualColumn),
    /// A budget book column for the same months, on the profit and loss.
    Budget(BudgetColumn),
    /// `left - right`.
    Difference(ReferencePair),
    /// `(left - right) / right`, as a percentage.
    Percent(ReferencePair),
    /// `source / months`, where months is what an actual source column covers
    /// (the anchor's elapsed months for a calculated one) when not given.
    Average(AverageColumn),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActualColumn {
    pub fiscal_offset: i32,
    /// `"1"` to `"24"`, `"1-3"` for a range, `"ytd"` for months 1 to the
    /// anchor's elapsed month, or `"full"` for the whole fiscal year.
    pub period: String,
    pub mode: Mode,
}

/// A budget column: the company's budget book for the same fiscal months as
/// an actual column, read as a movement or year to date.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetColumn {
    pub fiscal_offset: i32,
    /// `"1"` to `"24"`, `"1-3"` for a range, `"ytd"` for months 1 to the
    /// anchor's elapsed month, or `"full"` for the whole fiscal year.
    pub period: String,
    pub mode: Mode,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferencePair {
    pub left: usize,
    pub right: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AverageColumn {
    pub source: usize,
    /// 1 to 24; the source column's months when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub months: Option<u8>,
}

/// A named column layout a company keeps to rerun a report each month.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparativeLayout {
    pub name: String,
    pub report: ComparativeKind,
    pub columns: Vec<ColumnSpec>,
}

/// A comparative report's columns in words: the layout's name and one
/// heading per column, in the same order as `Header::columns`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ComparativeNote {
    pub layout: String,
    pub labels: Vec<String>,
}

/// What a comparative read asks for: the statement, the date whose fiscal
/// year is BASE (and whose month is the elapsed month), and the columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComparativeRequest {
    pub report: ComparativeKind,
    pub anchor: Date,
    pub columns: Vec<ColumnSpec>,
    /// The saved or built-in layout's name, for the report's heading.
    pub layout: Option<String>,
}

/// A comparative read's answer: the ordinary statement with more columns.
#[derive(Clone, Debug)]
pub enum ComparativeStatement {
    Profit(ProfitAndLoss),
    Balance(crate::BalanceSheet),
}

impl ComparativeStatement {
    pub fn header(&self) -> &Header {
        match self {
            Self::Profit(report) => &report.header,
            Self::Balance(report) => &report.header,
        }
    }
}

/// Why a layout is not valid, in a person's words.
pub fn columns_refused(
    report: ComparativeKind,
    columns: &[ColumnSpec],
) -> std::result::Result<(), String> {
    if columns.is_empty() || columns.len() > MAX_COLUMNS {
        return Err(format!("Choose 1 to {MAX_COLUMNS} columns."));
    }
    let actuals = columns
        .iter()
        .filter(|column| matches!(column, ColumnSpec::Actual(_)))
        .count();
    if actuals == 0 {
        return Err("Choose at least one actual column.".into());
    }
    if actuals > MAX_ACTUALS {
        return Err(format!("Choose at most {MAX_ACTUALS} actual columns."));
    }
    for (index, column) in columns.iter().enumerate() {
        let position = index + 1;
        match column {
            ColumnSpec::Actual(actual) => {
                if !(MAX_OFFSET..=0).contains(&actual.fiscal_offset) {
                    return Err(format!(
                        "Column {position}: the fiscal offset is BASE-{} to BASE.",
                        MAX_OFFSET.abs()
                    ));
                }
                if parse_period(&actual.period).is_none() {
                    return Err(format!(
                        "Column {position}: the period is 1 to {MAX_MONTHS}, a range like 1-3, ytd or full."
                    ));
                }
                if report == ComparativeKind::BalanceSheet && actual.mode == Mode::Periodic {
                    return Err(format!(
                        "Column {position}: a balance sheet column is a balance, so its mode is ytd."
                    ));
                }
            }
            ColumnSpec::Budget(budget) => {
                if report != ComparativeKind::ProfitAndLoss {
                    return Err(format!(
                        "Column {position}: a budget column is only on the profit and loss."
                    ));
                }
                if !(MAX_OFFSET..=0).contains(&budget.fiscal_offset) {
                    return Err(format!(
                        "Column {position}: the fiscal offset is BASE-{} to BASE.",
                        MAX_OFFSET.abs()
                    ));
                }
                if parse_period(&budget.period).is_none() {
                    return Err(format!(
                        "Column {position}: the period is 1 to {MAX_MONTHS}, a range like 1-3, ytd or full."
                    ));
                }
            }
            ColumnSpec::Difference(pair) | ColumnSpec::Percent(pair) => {
                for reference in [pair.left, pair.right] {
                    if reference < 1 || reference > index {
                        return Err(format!(
                            "Column {position}: it can only use a column before it."
                        ));
                    }
                }
            }
            ColumnSpec::Average(average) => {
                if average.source < 1 || average.source > index {
                    return Err(format!(
                        "Column {position}: it can only use a column before it."
                    ));
                }
                if average
                    .months
                    .is_some_and(|months| !(1..=MAX_MONTHS).contains(&months))
                {
                    return Err(format!(
                        "Column {position}: the months are 1 to {MAX_MONTHS}."
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Whether `value` is a valid stored list of layouts: Base Settings' validator.
pub fn valid_layouts(value: &Value) -> bool {
    let Ok(layouts) = serde_json::from_value::<Vec<ComparativeLayout>>(value.clone()) else {
        return false;
    };
    if layouts.len() > 64 {
        return false;
    }
    let mut names = HashSet::new();
    layouts.iter().all(|layout| {
        let name = layout.name.trim();
        !name.is_empty()
            && name.chars().count() <= 100
            && names.insert((layout.report.as_str(), name.to_owned()))
            && columns_refused(layout.report, &layout.columns).is_ok()
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Months {
    One(u8),
    Range(u8, u8),
    Ytd,
    Full,
}

fn parse_period(text: &str) -> Option<Months> {
    let text = text.trim().to_ascii_lowercase();
    match text.as_str() {
        "ytd" => return Some(Months::Ytd),
        "full" => return Some(Months::Full),
        _ => {}
    }
    let month = |text: &str| {
        text.parse::<u8>()
            .ok()
            .filter(|month| (1..=MAX_MONTHS).contains(month))
    };
    match text.split_once('-') {
        Some((from, to)) => {
            let (from, to) = (month(from.trim())?, month(to.trim())?);
            (from <= to).then_some(Months::Range(from, to))
        }
        None => month(&text).map(Months::One),
    }
}

/// One slot of the resolved layout: an actual or budget column, or a
/// calculation over the columns before it.
pub(crate) enum Slot {
    Actual(TotalsQuery, Column),
    Budget {
        fiscal_year_id: i64,
        from: u8,
        to: u8,
        ytd: bool,
        column: Column,
    },
    Calculated(CalculatedColumn),
}

fn evaluate(calculated: CalculatedColumn, values: &[Money], units: MinorUnits) -> Money {
    match calculated {
        CalculatedColumn::Difference { left, right } => {
            values[usize::from(left)] - values[usize::from(right)]
        }
        CalculatedColumn::Percent { left, right } => {
            let base = values[usize::from(right)].amount();
            if base.is_zero() {
                return Money::ZERO;
            }
            rounded(
                (values[usize::from(left)].amount() - base) / base * Decimal::from(100),
                2,
            )
        }
        CalculatedColumn::Average { source, months } => rounded(
            values[usize::from(source)].amount() / Decimal::from(months),
            units.get(),
        ),
    }
}

fn rounded(amount: Decimal, places: u8) -> Money {
    use rust_decimal::RoundingStrategy;
    let amount =
        amount.round_dp_with_strategy(u32::from(places), RoundingStrategy::MidpointAwayFromZero);
    match MinorUnits::new(i64::from(places)) {
        Some(units) => Money::new(amount, units).unwrap_or(Money::ZERO),
        None => Money::ZERO,
    }
}

pub(crate) struct Resolved {
    pub(crate) slots: Vec<Slot>,
    /// Each slot as a ratio reads it: a column's window and days, or the
    /// calculation over the columns before it.
    ratio_slots: Vec<ratios::RatioSlot>,
    /// A balance sheet's current-year earnings window per actual column.
    pub(crate) earnings: Vec<TotalsQuery>,
}

impl Resolved {
    pub(crate) fn windows(&self) -> Vec<TotalsQuery> {
        self.slots
            .iter()
            .filter_map(|slot| match slot {
                Slot::Actual(window, _) => Some(window.clone()),
                _ => None,
            })
            .collect()
    }
    /// The statement columns in display order: each actual and budget column
    /// from `actuals` and `budgets`, skipping the calculated slots, which
    /// [`Resolved::extend`] fills afterwards.
    fn columns(&self, actuals: Vec<Totals>, budgets: Vec<Totals>) -> Vec<Totals> {
        let mut actuals = actuals.into_iter();
        let mut budgets = budgets.into_iter();
        self.slots
            .iter()
            .filter_map(|slot| match slot {
                Slot::Actual(..) => actuals.next(),
                Slot::Budget { .. } => budgets.next(),
                Slot::Calculated(_) => None,
            })
            .collect()
    }
    pub(crate) fn extend(&self, values: &[Money], units: MinorUnits) -> Vec<Money> {
        let mut full: Vec<Money> = Vec::with_capacity(self.slots.len());
        let mut given = values.iter();
        for slot in &self.slots {
            match slot {
                Slot::Actual(..) | Slot::Budget { .. } => {
                    full.push(given.next().copied().unwrap_or(Money::ZERO))
                }
                Slot::Calculated(calculated) => full.push(evaluate(*calculated, &full, units)),
            }
        }
        full
    }
}

/// The layout a token names: `saved:<name>` a company layout, `pattern:<name>`
/// a built-in pattern, and the report's most used pattern otherwise (also
/// when the token names something of another report).
pub fn resolve_layout(
    layouts: &[ComparativeLayout],
    report: ComparativeKind,
    token: &str,
) -> ComparativeLayout {
    if let Some(name) = token.strip_prefix("saved:") {
        if let Some(layout) = layouts
            .iter()
            .find(|layout| layout.name == name && layout.report == report)
        {
            return layout.clone();
        }
    }
    if let Some(name) = token.strip_prefix("pattern:") {
        if let Some(layout) = pattern(report, name) {
            return layout;
        }
    }
    default_layout(report)
}

/// Whether a token names a layout that belongs to the report.
pub fn is_layout(layouts: &[ComparativeLayout], report: ComparativeKind, token: &str) -> bool {
    if let Some(name) = token.strip_prefix("saved:") {
        layouts
            .iter()
            .any(|layout| layout.name == name && layout.report == report)
    } else if let Some(name) = token.strip_prefix("pattern:") {
        pattern(report, name).is_some()
    } else {
        false
    }
}

fn invalid(field: &'static str, message: impl Into<String>) -> ReportsError {
    ReportsError::Ledger(LedgerError::Invalid(vec![FieldError::new(field, message)]))
}

/// The first day of the fiscal year's month `month` (1-based).
fn month_start(year: &FiscalYear, month: u8) -> Date {
    year.start_date
        .checked_add(Span::new().months(i32::from(month) - 1))
        .unwrap_or(year.end_date)
}

/// Which month of the fiscal year `date` falls in (1-based): the anchor's
/// elapsed months, and the year's length at its end date.
fn month_of(year: &FiscalYear, date: Date) -> u8 {
    let months = (i32::from(date.year()) - i32::from(year.start_date.year())) * 12
        + i32::from(date.month())
        - i32::from(year.start_date.month())
        + 1;
    months.clamp(1, i32::from(MAX_MONTHS)) as u8
}

pub(crate) fn resolve(years: &[FiscalYear], request: &ComparativeRequest) -> Result<Resolved> {
    columns_refused(request.report, &request.columns)
        .map_err(|message| invalid("columns", message))?;
    let mut sorted: Vec<&FiscalYear> = years.iter().collect();
    sorted.sort_by_key(|year| year.start_date);
    let base = sorted
        .iter()
        .position(|year| year.start_date <= request.anchor && request.anchor <= year.end_date)
        .ok_or_else(|| {
            invalid(
                "anchor",
                "Choose a date inside one of the company's fiscal years.",
            )
        })?;
    let elapsed = month_of(sorted[base], request.anchor);
    let mut slots = Vec::with_capacity(request.columns.len());
    let mut ratio_slots = Vec::with_capacity(request.columns.len());
    let mut earnings = Vec::new();
    // The months each column covers; none for a calculated one.
    let mut covered: Vec<Option<u8>> = Vec::with_capacity(request.columns.len());
    for (index, spec) in request.columns.iter().enumerate() {
        let position = index + 1;
        match spec {
            ColumnSpec::Actual(actual) => {
                let target = base as i64 + i64::from(actual.fiscal_offset);
                let year = usize::try_from(target)
                    .ok()
                    .and_then(|target| sorted.get(target))
                    .ok_or_else(|| {
                        invalid(
                            "columns",
                            format!("Column {position}: that fiscal year is not defined."),
                        )
                    })?;
                let months = parse_period(&actual.period).ok_or_else(|| {
                    invalid("columns", format!("Column {position}: choose a period."))
                })?;
                let length = month_of(year, year.end_date);
                let (from, to) = match months {
                    Months::One(month) => (month, month),
                    Months::Range(from, to) => (from, to),
                    Months::Ytd => (1, elapsed),
                    Months::Full => (1, length),
                };
                if to > length {
                    return Err(invalid(
                        "columns",
                        format!("Column {position}: that fiscal year has only {length} months."),
                    ));
                }
                let start = month_start(year, from);
                let end = month_start(year, to).last_of_month();
                covered.push(Some(match actual.mode {
                    Mode::Periodic => to - from + 1,
                    Mode::Ytd => to,
                }));
                let from = match actual.mode {
                    Mode::Periodic => start,
                    Mode::Ytd => year.start_date,
                };
                let flow_from = match request.report {
                    ComparativeKind::ProfitAndLoss => from,
                    ComparativeKind::BalanceSheet => start,
                };
                ratio_slots.push(ratios::RatioSlot::Actual(ratios::column(
                    end, flow_from, end,
                )));
                slots.push(match request.report {
                    ComparativeKind::ProfitAndLoss => Slot::Actual(
                        TotalsQuery {
                            from: Some(from),
                            to: Some(end),
                            through_entry_number: None,
                            exclude_closing: true,
                        },
                        Column::Period { from, to: end },
                    ),
                    ComparativeKind::BalanceSheet => {
                        earnings.push(TotalsQuery {
                            from: Some(year.start_date),
                            to: Some(end),
                            ..TotalsQuery::default()
                        });
                        Slot::Actual(
                            TotalsQuery {
                                to: Some(end),
                                ..TotalsQuery::default()
                            },
                            Column::AsOf { as_of: end },
                        )
                    }
                });
            }
            ColumnSpec::Budget(budget) => {
                let target = base as i64 + i64::from(budget.fiscal_offset);
                let year = usize::try_from(target)
                    .ok()
                    .and_then(|target| sorted.get(target))
                    .ok_or_else(|| {
                        invalid(
                            "columns",
                            format!("Column {position}: that fiscal year is not defined."),
                        )
                    })?;
                let months = parse_period(&budget.period).ok_or_else(|| {
                    invalid("columns", format!("Column {position}: choose a period."))
                })?;
                let length = month_of(year, year.end_date);
                let (from, to) = match months {
                    Months::One(month) => (month, month),
                    Months::Range(from, to) => (from, to),
                    Months::Ytd => (1, elapsed),
                    Months::Full => (1, length),
                };
                if to > length {
                    return Err(invalid(
                        "columns",
                        format!("Column {position}: that fiscal year has only {length} months."),
                    ));
                }
                let ytd = budget.mode == Mode::Ytd;
                covered.push(Some(if ytd { to } else { to - from + 1 }));
                let start = month_start(year, from);
                let end = month_start(year, to).last_of_month();
                ratio_slots.push(ratios::RatioSlot::Budget);
                slots.push(Slot::Budget {
                    fiscal_year_id: year.id,
                    from,
                    to,
                    ytd,
                    column: Column::Budget {
                        from: if ytd { year.start_date } else { start },
                        to: end,
                    },
                });
            }
            ColumnSpec::Difference(pair) => {
                covered.push(None);
                let calculated = CalculatedColumn::Difference {
                    left: (pair.left - 1) as u8,
                    right: (pair.right - 1) as u8,
                };
                ratio_slots.push(ratios::RatioSlot::Calculated(calculated));
                slots.push(Slot::Calculated(calculated));
            }
            ColumnSpec::Percent(pair) => {
                covered.push(None);
                let calculated = CalculatedColumn::Percent {
                    left: (pair.left - 1) as u8,
                    right: (pair.right - 1) as u8,
                };
                ratio_slots.push(ratios::RatioSlot::Calculated(calculated));
                slots.push(Slot::Calculated(calculated));
            }
            ColumnSpec::Average(average) => {
                let months = average
                    .months
                    .or(covered[average.source - 1])
                    .unwrap_or(elapsed);
                covered.push(None);
                let calculated = CalculatedColumn::Average {
                    source: (average.source - 1) as u8,
                    months,
                };
                ratio_slots.push(ratios::RatioSlot::Calculated(calculated));
                slots.push(Slot::Calculated(calculated));
            }
        }
    }
    Ok(Resolved {
        slots,
        ratio_slots,
        earnings,
    })
}

/// The header columns of a comparative layout and their headings: each
/// actual column's dates and each calculated column's name.
pub(crate) fn display_columns(
    columns: &[ColumnSpec],
    resolved: &Resolved,
) -> (Vec<Column>, Vec<String>) {
    let mut out = Vec::with_capacity(columns.len());
    let mut labels = Vec::with_capacity(columns.len());
    for (spec, slot) in columns.iter().zip(&resolved.slots) {
        match slot {
            Slot::Actual(_, display) => {
                if let ColumnSpec::Actual(actual) = spec {
                    labels.push(actual_label(actual, display));
                }
                out.push(*display);
            }
            Slot::Budget { column, .. } => {
                if let ColumnSpec::Budget(budget) = spec {
                    labels.push(budget_label(budget, column));
                }
                out.push(*column);
            }
            Slot::Calculated(calculated) => {
                labels.push(calculated.label());
                out.push(Column::Calculated(*calculated));
            }
        }
    }
    (out, labels)
}

fn actual_label(actual: &ActualColumn, column: &Column) -> String {
    column_label(actual.mode, actual.fiscal_offset, column)
}

fn budget_label(budget: &BudgetColumn, column: &Column) -> String {
    column_label(budget.mode, budget.fiscal_offset, column)
}

fn column_label(mode: Mode, offset: i32, column: &Column) -> String {
    let named = |text: String| {
        if offset == 0 {
            text
        } else {
            format!("{text} (BASE{offset})")
        }
    };
    let range = |from: &jiff::civil::Date, to: &jiff::civil::Date| {
        if from == &from.first_of_month() && to == &from.last_of_month() {
            bilibi_finance_ledger::dates::month(*from)
        } else {
            format!(
                "{} – {}",
                bilibi_finance_ledger::dates::display(*from),
                bilibi_finance_ledger::dates::display(*to)
            )
        }
    };
    match column {
        Column::Period { from, to } if mode == Mode::Ytd => {
            named(format!("YTD {}", bilibi_finance_ledger::dates::month(*to)))
        }
        Column::Period { from, to } => named(range(from, to)),
        Column::AsOf { as_of } => named(format!(
            "As of {}",
            bilibi_finance_ledger::dates::display(*as_of)
        )),
        Column::Budget { from, to } if mode == Mode::Ytd => named(format!(
            "Budget YTD {}",
            bilibi_finance_ledger::dates::month(*to)
        )),
        Column::Budget { from, to } => named(format!("Budget {}", range(from, to))),
        _ => String::new(),
    }
}

pub(crate) fn extend_groups(groups: &mut [Group], resolved: &Resolved, units: MinorUnits) {
    for group in groups {
        group.totals = resolved.extend(&group.totals, units);
        for section in &mut group.sections {
            section.totals = resolved.extend(&section.totals, units);
            for row in &mut section.rows {
                row.amounts = resolved.extend(&row.amounts, units);
            }
        }
    }
}

impl Reports {
    /// A comparative profit and loss or balance sheet: the ordinary statement
    /// arranged by the company's sections, with the layout's actual and
    /// calculated columns. Every ledger window is read at one entry number.
    pub async fn comparative(
        &self,
        db: &bilibi_database::Db,
        scope: &bilibi_tenancy::Scope,
        company_id: i64,
        request: &ComparativeRequest,
        through_entry_number: Option<i64>,
    ) -> Result<ComparativeStatement> {
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        crate::authorize(&**client, scope, company_id, crate::VIEW).await?;
        self.comparative_on(&**client, scope, company_id, request, through_entry_number)
            .await
    }

    pub(crate) async fn comparative_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &bilibi_tenancy::Scope,
        company_id: i64,
        request: &ComparativeRequest,
        through_entry_number: Option<i64>,
    ) -> Result<ComparativeStatement> {
        let years = self
            .ledger
            .list_fiscal_years_on(client, scope, company_id)
            .await?;
        let resolved = resolve(&years, request)?;
        let ratio_rows = self.ratio_rows_on(client, scope, company_id).await?;
        let share_counts = if ratio_rows.is_empty() {
            Vec::new()
        } else {
            self.share_counts_on(client, scope, company_id).await?
        };
        let mut windows = resolved.windows();
        let actual_count = windows.len();
        // A balance column's earnings split reads from its fiscal year's start
        // to its as-of date, at the same entry cutoff.
        windows.extend(resolved.earnings.iter().cloned());
        let mut read = self
            .read(client, scope, company_id, windows, through_entry_number)
            .await?;
        let extra = read.columns.split_off(actual_count);
        let (columns, labels) = display_columns(&request.columns, &resolved);
        let mut header = read.header(columns);
        let layout = request
            .layout
            .clone()
            .unwrap_or_else(|| "Custom columns".into());
        header.comparative = Some(ComparativeNote { layout, labels });
        let units = read.minor_units;
        let through = read.through_entry_number;
        match request.report {
            ComparativeKind::ProfitAndLoss => {
                let budgets = self
                    .budget_columns(client, scope, company_id, &read.accounts, units, &resolved)
                    .await?;
                let arranged = read.arrange("profit_and_loss");
                let statement_columns = resolved.columns(read.columns.clone(), budgets);
                let (mut groups, net_income) = crate::statement::profit_and_loss(
                    &read.accounts,
                    &arranged.sections,
                    &arranged.membership,
                    &statement_columns,
                );
                extend_groups(&mut groups, &resolved, units);
                let net_income = resolved.extend(&net_income, units);
                let ratios: Vec<RatioLine> = ratios::lines_on(
                    self,
                    client,
                    scope,
                    company_id,
                    RatioReport::ProfitAndLoss,
                    &resolved.ratio_slots,
                    &ratio_rows,
                    &share_counts,
                    &read.accounts,
                    &read.columns,
                    ratios::Basis::Flow,
                    units,
                    through,
                )
                .await?;
                Ok(ComparativeStatement::Profit(ProfitAndLoss {
                    header,
                    unmatched_codes: arranged.unmatched,
                    groups,
                    net_income,
                    ratios,
                }))
            }
            ComparativeKind::BalanceSheet => {
                let arranged = read.arrange("balance_sheet");
                let mut sheet = crate::statement::balance_sheet(
                    &read.accounts,
                    &arranged.sections,
                    &arranged.membership,
                    &read.columns,
                );
                let current: Vec<Money> = extra
                    .iter()
                    .map(|totals| {
                        read.accounts
                            .iter()
                            .filter(|a| {
                                matches!(
                                    a.account_type,
                                    bilibi_finance_ledger::AccountType::Income
                                        | bilibi_finance_ledger::AccountType::Expense
                                )
                            })
                            .filter_map(|a| totals.get(&a.id))
                            .map(|(debits, credits)| *credits - *debits)
                            .sum()
                    })
                    .collect();
                let earlier: Vec<Money> = sheet
                    .earnings
                    .iter()
                    .zip(&current)
                    .map(|(total, current)| *total - *current)
                    .collect();
                let extended = |values: &[Money]| -> Vec<Option<Money>> {
                    resolved
                        .extend(values, units)
                        .into_iter()
                        .map(Some)
                        .collect()
                };
                extend_groups(&mut sheet.groups, &resolved, units);
                let earnings = resolved.extend(&sheet.earnings, units);
                let current = extended(&current);
                let earlier = extended(&earlier);
                let total_assets = resolved.extend(&sheet.total_assets, units);
                let total_liabilities_and_equity =
                    resolved.extend(&sheet.total_liabilities_and_equity, units);
                let ratios: Vec<RatioLine> = ratios::lines_on(
                    self,
                    client,
                    scope,
                    company_id,
                    RatioReport::BalanceSheet,
                    &resolved.ratio_slots,
                    &ratio_rows,
                    &share_counts,
                    &read.accounts,
                    &read.columns,
                    ratios::Basis::Balance,
                    units,
                    through,
                )
                .await?;
                Ok(ComparativeStatement::Balance(crate::BalanceSheet {
                    header,
                    unmatched_codes: arranged.unmatched,
                    groups: sheet.groups,
                    earnings,
                    current_year_earnings: current,
                    earlier_years_earnings: earlier,
                    total_assets,
                    total_liabilities_and_equity,
                    ratios,
                }))
            }
        }
    }

    /// The statement totals of each budget slot: the budget book's amounts by
    /// account, on the side each account type is naturally read.
    async fn budget_columns(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &bilibi_tenancy::Scope,
        company_id: i64,
        accounts: &[bilibi_finance_ledger::Account],
        units: MinorUnits,
        resolved: &Resolved,
    ) -> Result<Vec<Totals>> {
        let mut cache: std::collections::HashMap<
            (i64, u8, u8, bool),
            std::collections::HashMap<i64, Money>,
        > = std::collections::HashMap::new();
        let mut out = Vec::new();
        for slot in &resolved.slots {
            let Slot::Budget {
                fiscal_year_id,
                from,
                to,
                ytd,
                ..
            } = slot
            else {
                continue;
            };
            let key = (*fiscal_year_id, *from, *to, *ytd);
            if let std::collections::hash_map::Entry::Vacant(entry) = cache.entry(key) {
                let amounts = self
                    .budget_by_account_on(
                        client, scope, company_id, key.0, key.1, key.2, key.3, units,
                    )
                    .await?;
                entry.insert(amounts);
            }
            let amounts = &cache[&key];
            let mut totals = Totals::new();
            for account in accounts {
                let amount = amounts.get(&account.id).copied().unwrap_or(Money::ZERO);
                if amount.is_zero() {
                    continue;
                }
                totals.insert(
                    account.id,
                    match account.account_type {
                        bilibi_finance_ledger::AccountType::Income
                        | bilibi_finance_ledger::AccountType::Liability
                        | bilibi_finance_ledger::AccountType::Equity => (Money::ZERO, amount),
                        bilibi_finance_ledger::AccountType::Asset
                        | bilibi_finance_ledger::AccountType::Expense => (amount, Money::ZERO),
                    },
                );
            }
            out.push(totals);
        }
        Ok(out)
    }

    /// The company's saved comparative layouts, in stored order.
    pub async fn saved_layouts(
        &self,
        db: &bilibi_database::Db,
        scope: &bilibi_tenancy::Scope,
        company_id: i64,
    ) -> Result<Vec<ComparativeLayout>> {
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        crate::authorize(&**client, scope, company_id, crate::VIEW).await?;
        self.saved_layouts_on(&**client, scope, company_id).await
    }

    pub(crate) async fn saved_layouts_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &bilibi_tenancy::Scope,
        company_id: i64,
    ) -> Result<Vec<ComparativeLayout>> {
        let company = bilibi_party_ids::OrganisationId::new(company_id)
            .map_err(|_| ReportsError::CompanyNotFound)?;
        let value = match self
            .settings
            .get(
                client,
                scope,
                bilibi_settings::Target::Company(company),
                COMPARATIVE_LAYOUTS,
            )
            .await
        {
            Ok(resolved) => resolved.value,
            Err(bilibi_database::Error::Invalid) => Value::Array(Vec::new()),
            Err(error) => return Err(crate::refusal(error)),
        };
        Ok(serde_json::from_value(value).unwrap_or_default())
    }

    /// One report's saved layout by name.
    pub async fn saved_layout(
        &self,
        db: &bilibi_database::Db,
        scope: &bilibi_tenancy::Scope,
        company_id: i64,
        report: ComparativeKind,
        name: &str,
    ) -> Result<Option<ComparativeLayout>> {
        Ok(self
            .saved_layouts(db, scope, company_id)
            .await?
            .into_iter()
            .find(|layout| layout.name == name && layout.report == report))
    }
}

/// The columns a layout holds for a report, or the built-in pattern when the
/// token is a pattern.
pub fn pattern(report: ComparativeKind, name: &str) -> Option<ComparativeLayout> {
    let actual = |offset: i32, period: &str, mode: Mode| {
        ColumnSpec::Actual(ActualColumn {
            fiscal_offset: offset,
            period: period.into(),
            mode,
        })
    };
    let difference =
        |left: usize, right: usize| ColumnSpec::Difference(ReferencePair { left, right });
    let percent = |left: usize, right: usize| ColumnSpec::Percent(ReferencePair { left, right });
    let average =
        |source: usize, months: Option<u8>| ColumnSpec::Average(AverageColumn { source, months });
    let budget = |offset: i32, period: &str, mode: Mode| {
        ColumnSpec::Budget(BudgetColumn {
            fiscal_offset: offset,
            period: period.into(),
            mode,
        })
    };
    let (title, columns) = match (report, name) {
        (ComparativeKind::ProfitAndLoss, "monthly-is") => {
            let mut columns: Vec<ColumnSpec> = (1..=12)
                .map(|month| actual(0, &month.to_string(), Mode::Periodic))
                .collect();
            columns.push(actual(0, "ytd", Mode::Ytd));
            columns.push(actual(-1, "full", Mode::Periodic));
            columns.push(difference(13, 14));
            columns.push(percent(13, 14));
            ("Monthly P&L with prior year", columns)
        }
        (ComparativeKind::ProfitAndLoss, "ytd-vs-prior") => (
            "Year to date against last year",
            vec![
                actual(0, "ytd", Mode::Ytd),
                actual(-1, "ytd", Mode::Ytd),
                difference(1, 2),
                percent(1, 2),
            ],
        ),
        (ComparativeKind::ProfitAndLoss, "budget-summary") => (
            "Budget against actual",
            vec![
                actual(0, "ytd", Mode::Ytd),
                budget(0, "ytd", Mode::Ytd),
                difference(1, 2),
                percent(1, 2),
            ],
        ),
        (ComparativeKind::ProfitAndLoss, "monthly-budget") => {
            let mut columns: Vec<ColumnSpec> = (1..=12)
                .map(|month| budget(0, &month.to_string(), Mode::Periodic))
                .collect();
            columns.push(budget(0, "ytd", Mode::Ytd));
            columns.push(actual(0, "ytd", Mode::Ytd));
            columns.push(difference(14, 13));
            columns.push(percent(14, 13));
            ("Monthly budget", columns)
        }
        (ComparativeKind::ProfitAndLoss, "average-month") => (
            "Average month",
            vec![
                actual(-1, "full", Mode::Periodic),
                actual(0, "ytd", Mode::Ytd),
                average(1, None),
                average(2, None),
                difference(4, 3),
                percent(4, 3),
            ],
        ),
        (ComparativeKind::BalanceSheet, "monthly-bs") => {
            let mut columns: Vec<ColumnSpec> = (1..=12)
                .map(|month| actual(0, &month.to_string(), Mode::Ytd))
                .collect();
            columns.push(actual(-1, "full", Mode::Ytd));
            columns.push(difference(12, 13));
            columns.push(percent(12, 13));
            ("Monthly balance sheet with prior year-end", columns)
        }
        (ComparativeKind::BalanceSheet, "average-bs") => (
            "Balance sheet against the year before",
            vec![
                actual(0, "ytd", Mode::Ytd),
                actual(-1, "full", Mode::Ytd),
                difference(1, 2),
                percent(1, 2),
            ],
        ),
        _ => return None,
    };
    Some(ComparativeLayout {
        name: title.into(),
        report,
        columns,
    })
}

/// The built-in patterns a report offers, as (token, layout).
pub fn patterns(report: ComparativeKind) -> Vec<(&'static str, ComparativeLayout)> {
    let tokens: &[&str] = match report {
        ComparativeKind::ProfitAndLoss => &[
            "monthly-is",
            "ytd-vs-prior",
            "average-month",
            "budget-summary",
            "monthly-budget",
        ],
        ComparativeKind::BalanceSheet => &["monthly-bs", "average-bs"],
    };
    tokens
        .iter()
        .filter_map(|token| pattern(report, token).map(|layout| (*token, layout)))
        .collect()
}

/// The default columns of a report: its most used pattern.
pub fn default_layout(report: ComparativeKind) -> ComparativeLayout {
    let token = match report {
        ComparativeKind::ProfitAndLoss => "monthly-is",
        ComparativeKind::BalanceSheet => "monthly-bs",
    };
    pattern(report, token).unwrap_or(ComparativeLayout {
        name: report.label().into(),
        report,
        columns: Vec::new(),
    })
}
