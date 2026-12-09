//! Evaluation of the report ratio rows: one figure per column from the
//! ledger's account totals. An average column recomputes from averaged
//! movements; a difference or percent column subtracts the ratio's figures.

use crate::ratios::{
    Atom, Basis, Line, RatioFormat, RatioLine, RatioReport, RatioRow, ShareCount, Term,
};
use crate::statement::{natural, Column as Totals};
use crate::{CalculatedColumn, Reports, ReportsError, Result};
use bilibi_finance_ledger::{
    Account, AccountType, FieldError, LedgerError, MinorUnits, Money, TotalsQuery,
};
use jiff::civil::Date;
use rust_decimal::Decimal;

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

fn sum_accounts(
    accounts: &[Account],
    totals: &Totals,
    from: &str,
    to: &str,
) -> Decimal {
    accounts
        .iter()
        .filter(|account| account.code.as_str() >= from && account.code.as_str() <= to)
        .map(|account| {
            let amount = totals
                .get(&account.id)
                .map(|pair| natural(account.account_type, *pair))
                .unwrap_or(Money::ZERO);
            amount.amount()
        })
        .sum()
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
    months: Decimal,
) -> Decimal {
    let empty = Totals::new();
    let mut sum = Decimal::ZERO;
    for term in terms {
        let averaged = |basis: Basis| match basis {
            Basis::Balance => (balance.unwrap_or(&empty), Decimal::ONE),
            Basis::Flow => (flow.unwrap_or(&empty), months),
        };
        let value = match &term.atom {
            Atom::Accounts { from, to } => {
                let (totals, over) = averaged(term.basis.unwrap_or(report.default_basis()));
                sum_accounts(accounts, totals, from, to) / over
            }
            Atom::Line(Line::Shares) => shares_on(shares, column.end).unwrap_or(Decimal::ZERO),
            Atom::Line(line) => {
                let (totals, over) = averaged(line.basis());
                sum_line(accounts, totals, *line) / over
            }
        };
        sum += Decimal::from(term.sign) * value;
    }
    sum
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
    let mut plan: Vec<Option<(RatioColumn, Option<Totals>, Option<Totals>)>> =
        Vec::with_capacity(slots.len());
    let mut existing = existing.iter();
    for slot in slots {
        match slot {
            RatioSlot::Calculated(_) => plan.push(None),
            RatioSlot::Actual(column) => {
                let shared = existing.next();
                let balance = if need_balance {
                    match (existing_basis, shared) {
                        (Basis::Balance, Some(totals)) => Some(totals.clone()),
                        _ => {
                            Some(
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
                            )
                        }
                    }
                } else {
                    None
                };
                let flow = if need_flow {
                    match (existing_basis, shared) {
                        (Basis::Flow, Some(totals)) => Some(totals.clone()),
                        _ => {
                            Some(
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
                            )
                        }
                    }
                } else {
                    None
                };
                plan.push(Some((*column, balance, flow)));
            }
        }
    }
    // The actual column each slot's amounts come from, and the months they are
    // averaged over.
    let mut readings: Vec<Option<(usize, u8)>> = Vec::with_capacity(slots.len());
    for (index, slot) in slots.iter().enumerate() {
        readings.push(match slot {
            RatioSlot::Actual(_) => Some((index, 1)),
            RatioSlot::Calculated(CalculatedColumn::Average { source, months }) => readings
                .get(usize::from(*source))
                .copied()
                .flatten()
                .map(|(actual, over)| (actual, over.saturating_mul(*months))),
            RatioSlot::Calculated(_) => None,
        });
    }
    let mut lines = Vec::with_capacity(owned.len());
    for row in &owned {
        let (numerator, denominator) = row
            .formulas()
            .map_err(|message| invalid("ratios", format!("{}: {message}", row.name)))?;
        let places = row.format.places(units);
        let mut raw: Vec<Option<Decimal>> = Vec::with_capacity(slots.len());
        for (slot, reading) in slots.iter().zip(&readings) {
            let value = match (slot, reading) {
                (_, Some((actual, months))) => {
                    plan[*actual].as_ref().and_then(|(column, balance, flow)| {
                        let months = Decimal::from(*months);
                        let side = |terms: &[Term]| {
                            sum_terms(
                                terms,
                                report,
                                *column,
                                accounts,
                                balance.as_ref(),
                                flow.as_ref(),
                                shares,
                                months,
                            )
                        };
                        let bottom = side(&denominator.0);
                        if bottom.is_zero() {
                            return None;
                        }
                        let mut factor = row.format.factor(column.days);
                        if row.format == RatioFormat::Days {
                            factor /= months;
                        }
                        Some(rounded(side(&numerator.0) / bottom * factor, places.get()))
                    })
                }
                (
                    RatioSlot::Calculated(
                        CalculatedColumn::Difference { left, right }
                        | CalculatedColumn::Percent { left, right },
                    ),
                    None,
                ) => {
                    let value = |index: u8| raw.get(usize::from(index)).copied().flatten();
                    value(*left)
                        .zip(value(*right))
                        .map(|(left, right)| left - right)
                }
                _ => None,
            };
            raw.push(value);
        }
        let values: Vec<Option<Money>> = raw
            .iter()
            .map(|value| value.and_then(|value| Money::new(value, places).ok()))
            .collect();
        lines.push(RatioLine {
            name: row.name.clone(),
            format: row.format,
            values,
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

