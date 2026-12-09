//! Ratio rows under the management reports (Bilimbi has no equivalent; the
//! shapes come from SBG's Management Reporter row definitions).
//!
//! A ratio row is a name, the report it belongs to, how its figure is shown,
//! and a numerator and denominator formula over account ranges or the
//! statement's own lines. Every column of a comparative layout gets its own
//! value, calculated columns included, and a zero divisor is shown as a blank
//! marker rather than an error.
//!
//! Account codes, ratio rows and share counts are the company's data: the
//! shipped SBG set is a starting point applied on request, never a default.

use crate::{
    configuration::{RATIO_ROWS, SHARE_COUNTS},
    Reports, ReportsError, Result,
};
use bilibi_finance_ledger::{MinorUnits, Money};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

pub(crate) use crate::ratio_engine::{column, lines_on, RatioSlot};

/// The most ratio rows a company may keep.
pub const MAX_ROWS: usize = 64;
/// The most dated share counts a company may keep.
pub const MAX_SHARE_COUNTS: usize = 200;
/// What a cell shows when the divisor is zero or a source is missing.
pub const BLANK: &str = "n/a";

const SBG_SET: &str = include_str!("../templates/sbg-ratios.json");

/// The statement a ratio row is shown under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RatioReport {
    ProfitAndLoss,
    BalanceSheet,
}

impl RatioReport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProfitAndLoss => "profit_and_loss",
            Self::BalanceSheet => "balance_sheet",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::ProfitAndLoss => "Profit and loss",
            Self::BalanceSheet => "Balance sheet",
        }
    }
    /// The basis an account term takes when its formula does not say: a
    /// movement on a profit and loss, a balance on a balance sheet.
    pub(crate) fn default_basis(self) -> Basis {
        match self {
            Self::ProfitAndLoss => Basis::Flow,
            Self::BalanceSheet => Basis::Balance,
        }
    }
}

/// How a ratio's figure reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RatioFormat {
    /// A share of a whole, shown with a percent sign (`GP %`).
    Percent,
    /// One amount against another (`Current ratio`, `Gearing`).
    Ratio,
    /// A turnover in calendar days (`Debtor days`).
    Days,
    /// A money amount.
    Amount,
    /// A money amount per share (`EPS`).
    PerShare,
}

impl RatioFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Percent => "Percent",
            Self::Ratio => "Ratio",
            Self::Days => "Days",
            Self::Amount => "Amount",
            Self::PerShare => "Per share",
        }
    }
    pub(crate) fn places(self, units: MinorUnits) -> u8 {
        match self {
            Self::Percent | Self::Ratio => 2,
            Self::Days => 0,
            Self::Amount | Self::PerShare => units.get(),
        }
    }
    pub(crate) fn factor(self, days: u32) -> Decimal {
        match self {
            Self::Percent => Decimal::from(100),
            Self::Days => Decimal::from(days),
            _ => Decimal::ONE,
        }
    }
    fn suffix(self) -> &'static str {
        match self {
            Self::Percent => "%",
            _ => "",
        }
    }
}

/// Whether a term reads the movement over its column or the balance at its
/// end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    Flow,
    Balance,
}

/// A statement line a formula may name, besides account ranges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    /// Income less expense over the column.
    NetIncome,
    /// Asset account balances at the column's end.
    TotalAssets,
    /// Liability account balances at the column's end.
    TotalLiabilities,
    /// Equity account balances plus unclosed earnings at the column's end.
    TotalEquity,
    /// Income less expense not yet closed, at the column's end.
    Earnings,
    /// The shares outstanding at the column's end (a dated setting).
    Shares,
}

impl Line {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.trim() {
            "net_income" => Self::NetIncome,
            "total_assets" => Self::TotalAssets,
            "total_liabilities" => Self::TotalLiabilities,
            "total_equity" => Self::TotalEquity,
            "earnings" => Self::Earnings,
            "shares" => Self::Shares,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::NetIncome => "net_income",
            Self::TotalAssets => "total_assets",
            Self::TotalLiabilities => "total_liabilities",
            Self::TotalEquity => "total_equity",
            Self::Earnings => "earnings",
            Self::Shares => "shares",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::NetIncome => "Net income",
            Self::TotalAssets => "Total assets",
            Self::TotalLiabilities => "Total liabilities",
            Self::TotalEquity => "Total equity",
            Self::Earnings => "Earnings",
            Self::Shares => "Shares outstanding",
        }
    }
    /// The basis the line is read with; `Shares` reads the setting instead.
    pub(crate) fn basis(self) -> Basis {
        match self {
            Self::NetIncome => Basis::Flow,
            _ => Basis::Balance,
        }
    }
}

/// One signed part of a formula.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Atom {
    /// An account code, or a range of them (`from..to`).
    Accounts { from: String, to: String },
    Line(Line),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Term {
    pub sign: i8,
    pub basis: Option<Basis>,
    pub atom: Atom,
}

/// A numerator or denominator: terms joined by `+` and `-`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Formula(pub Vec<Term>);

impl Formula {
    /// Reads `40101000..40301000 - 40501000..59991000 + net_income`.
    pub fn parse(text: &str) -> std::result::Result<Self, String> {
        let mut terms = Vec::new();
        let mut rest = text.trim();
        if rest.is_empty() {
            return Err("Enter a formula.".into());
        }
        let mut sign: i8 = 1;
        loop {
            rest = rest.trim_start();
            if rest.is_empty() {
                break;
            }
            if let Some(tail) = rest.strip_prefix('+') {
                sign = 1;
                rest = tail;
                if rest.trim().is_empty() {
                    return Err("Write a term after each sign.".into());
                }
                continue;
            }
            if let Some(tail) = rest.strip_prefix('-') {
                sign = -sign;
                rest = tail;
                if rest.trim().is_empty() {
                    return Err("Write a term after each sign.".into());
                }
                continue;
            }
            let end = rest.find(['+', '-']).unwrap_or(rest.len());
            let word = rest[..end].trim();
            rest = &rest[end..];
            if word.is_empty() {
                return Err("Write a term after each sign.".into());
            }
            let (basis, word) = match word.split_once(':') {
                Some(("flow", tail)) => (Some(Basis::Flow), tail.trim()),
                Some(("balance", tail)) => (Some(Basis::Balance), tail.trim()),
                Some((other, _)) => {
                    return Err(format!(
                        "“{other}” is not a basis. Write flow: or balance: before an account range."
                    ));
                }
                None => (None, word),
            };
            let atom = match word.split_once("..") {
                Some((from, to)) => {
                    let (from, to) = (from.trim(), to.trim());
                    if from.is_empty() || to.is_empty() {
                        return Err("A range needs a first and a last account code.".into());
                    }
                    if from > to {
                        return Err(format!(
                            "The range {from}..{to} ends before it starts."
                        ));
                    }
                    Atom::Accounts {
                        from: from.to_owned(),
                        to: to.to_owned(),
                    }
                }
                None => match Line::parse(word) {
                    Some(line) => {
                        if basis.is_some() {
                            return Err(format!(
                                "{} is always read its own way; remove the basis.",
                                line.label()
                            ));
                        }
                        Atom::Line(line)
                    }
                    None => Atom::Accounts {
                        from: word.to_owned(),
                        to: word.to_owned(),
                    },
                },
            };
            if let Atom::Accounts { from, .. } = &atom {
                if from.is_empty() {
                    return Err("Enter an account code.".into());
                }
                if from.chars().count() > 50 {
                    return Err("An account code is at most 50 characters.".into());
                }
            }
            terms.push(Term { sign, basis, atom });
            sign = 1;
        }
        if terms.is_empty() {
            return Err("Enter a formula.".into());
        }
        Ok(Self(terms))
    }
}

/// One ratio row a company keeps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RatioRow {
    pub name: String,
    pub report: RatioReport,
    pub format: RatioFormat,
    pub numerator: String,
    pub denominator: String,
}

impl RatioRow {
    /// Both sides as formulas, or the first thing wrong with them.
    pub fn formulas(&self) -> std::result::Result<(Formula, Formula), String> {
        Ok((
            Formula::parse(&self.numerator).map_err(|message| format!("Numerator: {message}"))?,
            Formula::parse(&self.denominator)
                .map_err(|message| format!("Denominator: {message}"))?,
        ))
    }
}

/// One dated share count; EPS uses the latest one on or before its column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareCount {
    pub from: Date,
    pub shares: Decimal,
}

/// A ratio row's figure in every column; `None` is the blank marker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RatioLine {
    pub name: String,
    pub format: RatioFormat,
    pub values: Vec<Option<Money>>,
}

impl RatioLine {
    /// One cell as a person reads it.
    pub fn shown(&self, index: usize, units: MinorUnits) -> String {
        match self.values.get(index).copied().flatten() {
            None => BLANK.into(),
            Some(value) => match self.format {
                RatioFormat::Percent => format!(
                    "{}{}",
                    Money::display_decimal(value.amount(), MinorUnits::new(2)),
                    self.format.suffix()
                ),
                _ => value.display(units),
            },
        }
    }
}

/// The rows a company may start from: SBG's Management Reporter set.
pub fn starting_rows() -> Vec<RatioRow> {
    serde_json::from_str(SBG_SET).unwrap_or_default()
}

pub fn starting_json() -> Value {
    serde_json::to_value(starting_rows()).unwrap_or(Value::Array(Vec::new()))
}

/// Whether `value` is a valid stored list of ratio rows: Base Settings' validator.
pub fn valid_rows(value: &Value) -> bool {
    let Ok(rows) = serde_json::from_value::<Vec<RatioRow>>(value.clone()) else {
        return false;
    };
    rows_refused(&rows).is_ok()
}

/// Why a list of ratio rows is not valid, in a person's words.
pub fn rows_refused(rows: &[RatioRow]) -> std::result::Result<(), String> {
    if rows.len() > MAX_ROWS {
        return Err(format!("Keep at most {MAX_ROWS} ratio rows."));
    }
    let mut names = HashSet::new();
    for row in rows {
        let name = row.name.trim();
        if name.is_empty() || name.chars().count() > 100 {
            return Err("Each ratio needs a name with 1 to 100 characters.".into());
        }
        if !names.insert(name.to_lowercase()) {
            return Err(format!("“{name}” is used by two ratios. Give each its own name."));
        }
        row.formulas()?;
    }
    Ok(())
}

/// Whether `value` is a valid stored list of share counts.
pub fn valid_share_counts(value: &Value) -> bool {
    let Ok(counts) = serde_json::from_value::<Vec<ShareCount>>(value.clone()) else {
        return false;
    };
    share_counts_refused(&counts).is_ok()
}

pub fn share_counts_refused(counts: &[ShareCount]) -> std::result::Result<(), String> {
    if counts.len() > MAX_SHARE_COUNTS {
        return Err(format!("Keep at most {MAX_SHARE_COUNTS} share counts."));
    }
    let mut dates = HashSet::new();
    for count in counts {
        if !count.shares.is_sign_positive() {
            return Err(format!(
                "The shares from {} must be more than zero.",
                bilibi_finance_ledger::dates::display(count.from)
            ));
        }
        if count.shares.scale() > 4 {
            return Err("A share count has at most 4 decimal places.".into());
        }
        if !dates.insert(count.from) {
            return Err(format!(
                "{} appears twice. Keep one share count per date.",
                bilibi_finance_ledger::dates::display(count.from)
            ));
        }
    }
    Ok(())
}

impl Reports {
    /// The company's ratio rows, in stored order.
    pub(crate) async fn ratio_rows_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &bilibi_tenancy::Scope,
        company_id: i64,
    ) -> Result<Vec<RatioRow>> {
        let company = bilibi_party_ids::OrganisationId::new(company_id)
            .map_err(|_| ReportsError::CompanyNotFound)?;
        let value = match self
            .settings
            .get(
                client,
                scope,
                bilibi_settings::Target::Company(company),
                RATIO_ROWS,
            )
            .await
        {
            Ok(resolved) => resolved.value,
            Err(bilibi_database::Error::Invalid) => Value::Array(Vec::new()),
            Err(error) => return Err(crate::refusal(error)),
        };
        Ok(serde_json::from_value(value).unwrap_or_default())
    }

    /// The company's dated share counts, in stored order.
    pub(crate) async fn share_counts_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &bilibi_tenancy::Scope,
        company_id: i64,
    ) -> Result<Vec<ShareCount>> {
        let company = bilibi_party_ids::OrganisationId::new(company_id)
            .map_err(|_| ReportsError::CompanyNotFound)?;
        let value = match self
            .settings
            .get(
                client,
                scope,
                bilibi_settings::Target::Company(company),
                SHARE_COUNTS,
            )
            .await
        {
            Ok(resolved) => resolved.value,
            Err(bilibi_database::Error::Invalid) => Value::Array(Vec::new()),
            Err(error) => return Err(crate::refusal(error)),
        };
        Ok(serde_json::from_value(value).unwrap_or_default())
    }
}

/// The formula hint the page shows.
pub fn formula_hint() -> &'static str {
    "Account codes or ranges (40101000..40301000), joined by + and -, and the lines \
     net_income, total_assets, total_liabilities, total_equity, earnings or shares. \
     Put flow: or balance: before a range to choose the movement or the balance."
}
