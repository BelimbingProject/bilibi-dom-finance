//! Evaluation of the report ratio rows: one figure per column from the
//! ledger's account totals. An average column keeps its source's ratio; a
//! difference or percent column subtracts the ratio's figures.

use crate::ratios::{
    accounts_text, matched, Atom, Basis, Line, RatioLine, RatioReport, RatioRow, ShareCount, Term,
};
use crate::statement::{natural, Column as Totals};
use crate::{CalculatedColumn, Reports, ReportsError, Result};
use bilibi_finance_ledger::{
    Account, AccountType, FieldError, LedgerError, MinorUnits, Money, TotalsQuery,
};
use jiff::civil::Date;
use rust_decimal::Decimal;

/// One actual column with the balance and flow totals its ratios need.
type PlannedColumn = (RatioColumn, Option<Totals>, Option<Totals>);

/// One column of a comparative layout, as a ratio reads it: its end date, the
/// window a movement covers, and the calendar days in that window.
#[derive(Clone, Copy, Debug)]
pub struct RatioColumn {
    pub end: Date,
    pub flow_from: Date,
    pub flow_to: Date,
    pub days: u32,
}

/// A ratio's column: read from the ledger, or calculated from earlier ones.
#[derive(Clone, Copy, Debug)]
pub enum RatioSlot {
    Actual(RatioColumn),
    Calculated(CalculatedColumn),
    /// A budget column: a plan has no ratio, so it shows n/a.
    Budget,
}

fn days_between(from: Date, to: Date) -> u32 {
    let days = from.until(to).map(|span| span.get_days()).unwrap_or(0) + 1;
    u32::try_from(days.max(1)).unwrap_or(1)
}

/// The share count in effect on `day`: the latest dated one on or before it.
pub fn shares_on(counts: &[ShareCount], day: Date) -> Option<Decimal> {
    counts
        .iter()
        .filter(|count| count.from <= day)
        .max_by_key(|count| count.from)
        .map(|count| count.shares)
}

/// The lines a ratio reads, and the windows it needs from the ledger.
fn needs(rows: &[RatioRow], report: RatioReport) -> (bool, bool) {
    let (mut balance, mut flow) = (false, false);
    for row in rows.iter().filter(|row| row.report == report) {
        let Ok((numerator, denominator)) = row.formulas() else {
            continue;
        };
        for term in numerator.0.iter().chain(denominator.0.iter()) {
            let basis = match &term.atom {
                Atom::Line(Line::Shares) => continue,
                Atom::Line(line) => line.basis(),
                Atom::Accounts { .. } => term.basis.unwrap_or(report.default_basis()),
            };
            match basis {
                Basis::Balance => balance = true,
                Basis::Flow => flow = true,
            }
        }
    }
    (balance, flow)
}

/// Why a stored setting or input does not evaluate, in a person's words.
fn invalid(field: &'static str, message: impl Into<String>) -> ReportsError {
    ReportsError::Ledger(LedgerError::Invalid(vec![FieldError::new(field, message)]))
}

fn rounded(amount: Decimal, places: u8) -> Decimal {
    use rust_decimal::RoundingStrategy;
    amount.round_dp_with_strategy(u32::from(places), RoundingStrategy::MidpointAwayFromZero)
}

fn sum_accounts(accounts: &[Account], totals: &Totals, from: &str, to: &str) -> Option<Decimal> {
    let mut matched = matched(accounts, from, to).peekable();
    matched.peek()?;
    Some(
        matched
            .map(|account| {
                totals
                    .get(&account.id)
                    .map(|pair| natural(account.account_type, *pair))
                    .unwrap_or(Money::ZERO)
                    .amount()
            })
            .sum(),
    )
}

fn sum_line(accounts: &[Account], totals: &Totals, line: Line) -> Decimal {
    let by_type = |kind: AccountType| -> Decimal {
        accounts
            .iter()
            .filter(|account| account.account_type == kind)
            .map(|account| {
                totals
                    .get(&account.id)
                    .map(|pair| natural(account.account_type, *pair).amount())
                    .unwrap_or(Decimal::ZERO)
            })
            .sum()
    };
    match line {
        Line::NetIncome => by_type(AccountType::Income) - by_type(AccountType::Expense),
        Line::TotalEquity => {
            by_type(AccountType::Equity) + by_type(AccountType::Income)
                - by_type(AccountType::Expense)
        }
        Line::Shares => Decimal::ZERO,
    }
}

/// One side of a ratio in one column.
fn sum_terms(
    terms: &[Term],
    report: RatioReport,
    column: RatioColumn,
    accounts: &[Account],
    balance: Option<&Totals>,
    flow: Option<&Totals>,
    shares: &[ShareCount],
) -> std::result::Result<Decimal, String> {
    let empty = Totals::new();
    let mut sum = Decimal::ZERO;
    for term in terms {
        let value = match &term.atom {
            Atom::Accounts { from, to } => {
                let basis = term.basis.unwrap_or(report.default_basis());
                let totals = match basis {
                    Basis::Balance => balance.unwrap_or(&empty),
                    Basis::Flow => flow.unwrap_or(&empty),
                };
                sum_accounts(accounts, totals, from, to)
                    .ok_or_else(|| format!("no account {}", accounts_text(from, to)))?
            }
            Atom::Line(Line::Shares) => {
                shares_on(shares, column.end).ok_or_else(|| "no share count".to_owned())?
            }
            Atom::Line(line) => {
                let totals = match line.basis() {
                    Basis::Balance => balance.unwrap_or(&empty),
                    Basis::Flow => flow.unwrap_or(&empty),
                };
                sum_line(accounts, totals, *line)
            }
        };
        sum += Decimal::from(term.sign) * value;
    }
    Ok(sum)
}

/// A column's figure, or why it is blank (`None` for a zero divisor).
type Cell = std::result::Result<Decimal, Option<String>>;

/// Whether a slot's ratio comes from a numerator and a denominator, which an
/// average divides alike, leaving the ratio as it was.
fn has_amounts(slots: &[RatioSlot], index: usize) -> bool {
    match slots.get(index) {
        Some(RatioSlot::Actual(_)) => true,
        Some(RatioSlot::Calculated(CalculatedColumn::Average { source, .. })) => {
            has_amounts(slots, usize::from(*source))
        }
        _ => false,
    }
}

async fn read_totals(
    reports: &Reports,
    client: &(impl tokio_postgres::GenericClient + Sync),
    scope: &bilibi_tenancy::Scope,
    company_id: i64,
    window: TotalsQuery,
) -> Result<Totals> {
    let read = reports
        .ledger
        .account_totals_on(client, scope, company_id, &window)
        .await?;
    Ok(read
        .rows
        .iter()
        .map(|row| (row.account.id, (row.debits, row.credits)))
        .collect())
}

/// The ratio rows of one comparative read, one line per row in every column.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn lines_on(
    reports: &Reports,
    client: &(impl tokio_postgres::GenericClient + Sync),
    scope: &bilibi_tenancy::Scope,
    company_id: i64,
    report: RatioReport,
    slots: &[RatioSlot],
    rows: &[RatioRow],
    shares: &[ShareCount],
    accounts: &[Account],
    existing: &[Totals],
    existing_basis: Basis,
    units: MinorUnits,
    through_entry_number: i64,
) -> Result<Vec<RatioLine>> {
    let rows: Vec<&RatioRow> = rows.iter().filter(|row| row.report == report).collect();
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let owned: Vec<RatioRow> = rows.iter().map(|row| (*row).clone()).collect();
    let (need_balance, need_flow) = needs(&owned, report);
    // The statement already read one kind of total per column: reuse it
    // instead of reading the same window again.
    let mut plan: Vec<Option<PlannedColumn>> = Vec::with_capacity(slots.len());
    let mut existing = existing.iter();
    for slot in slots {
        match slot {
            RatioSlot::Calculated(_) | RatioSlot::Budget => plan.push(None),
            RatioSlot::Actual(column) => {
                let shared = existing.next();
                let balance = if need_balance {
                    match (existing_basis, shared) {
                        (Basis::Balance, Some(totals)) => Some(totals.clone()),
                        _ => Some(
                            read_totals(
                                reports,
                                client,
                                scope,
                                company_id,
                                TotalsQuery {
                                    to: Some(column.end),
                                    through_entry_number: Some(through_entry_number),
                                    ..TotalsQuery::default()
                                },
                            )
                            .await?,
                        ),
                    }
                } else {
                    None
                };
                let flow = if need_flow {
                    match (existing_basis, shared) {
                        (Basis::Flow, Some(totals)) => Some(totals.clone()),
                        _ => Some(
                            read_totals(
                                reports,
                                client,
                                scope,
                                company_id,
                                TotalsQuery {
                                    from: Some(column.flow_from),
                                    to: Some(column.flow_to),
                                    through_entry_number: Some(through_entry_number),
                                    exclude_closing: true,
                                },
                            )
                            .await?,
                        ),
                    }
                } else {
                    None
                };
                plan.push(Some((*column, balance, flow)));
            }
        }
    }
    let mut lines = Vec::with_capacity(owned.len());
    for row in &owned {
        let (numerator, denominator) = row
            .formulas()
            .map_err(|message| invalid("ratios", format!("{}: {message}", row.name)))?;
        let places = row.format.places(units);
        let mut raw: Vec<Cell> = Vec::with_capacity(slots.len());
        for (slot, amounts) in slots.iter().zip(&plan) {
            let earlier = |index: u8| raw.get(usize::from(index)).cloned().unwrap_or(Err(None));
            let value: Cell = match slot {
                RatioSlot::Actual(_) => {
                    amounts
                        .as_ref()
                        .ok_or(None)
                        .and_then(|(column, balance, flow)| {
                            let side = |terms: &[Term]| {
                                sum_terms(
                                    terms,
                                    report,
                                    *column,
                                    accounts,
                                    balance.as_ref(),
                                    flow.as_ref(),
                                    shares,
                                )
                            };
                            let top = side(&numerator.0).map_err(Some)?;
                            let bottom = side(&denominator.0).map_err(Some)?;
                            if bottom.is_zero() {
                                return Err(None);
                            }
                            let factor = row.format.factor(column.days);
                            Ok(rounded(top / bottom * factor, places.get()))
                        })
                }
                RatioSlot::Budget => Err(None),
                RatioSlot::Calculated(CalculatedColumn::Average { source, .. }) => {
                    if has_amounts(slots, usize::from(*source)) {
                        earlier(*source)
                    } else {
                        Err(None)
                    }
                }
                RatioSlot::Calculated(
                    CalculatedColumn::Difference { left, right }
                    | CalculatedColumn::Percent { left, right },
                ) => earlier(*left).and_then(|left| Ok(left - earlier(*right)?)),
            };
            raw.push(value);
        }
        let values: Vec<Option<Money>> = raw
            .iter()
            .map(|value| {
                let value = value.as_ref().ok()?;
                Money::new(*value, places).ok()
            })
            .collect();
        let reasons = raw.into_iter().map(|value| value.err().flatten()).collect();
        lines.push(RatioLine {
            name: row.name.clone(),
            format: row.format,
            values,
            reasons,
        });
    }
    Ok(lines)
}

/// A layout column's ratio window: the movement a column covers and its days.
pub fn column(end: Date, flow_from: Date, flow_to: Date) -> RatioColumn {
    RatioColumn {
        end,
        flow_from,
        flow_to,
        days: days_between(flow_from, flow_to),
    }
}
