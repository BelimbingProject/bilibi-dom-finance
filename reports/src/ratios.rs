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
use bilibi_finance_ledger::{Account, MinorUnits, Money};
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
/// What a cell shows when the divisor is zero or a source is missing; a
/// missing source also says which.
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
    /// A money amount per share (`EPS`).
    PerShare,
}

impl RatioFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Percent => "Percent",
            Self::Ratio => "Ratio",
            Self::Days => "Days",
            Self::PerShare => "Per share",
        }
    }
    pub(crate) fn places(self, units: MinorUnits) -> MinorUnits {
        match self {
            Self::Percent | Self::Ratio => MinorUnits::new(2).unwrap_or(units),
            Self::Days => MinorUnits::new(0).unwrap_or(units),
            Self::PerShare => units,
        }
    }
    pub(crate) fn factor(self, days: u32) -> Decimal {
        match self {
            Self::Percent => Decimal::from(100),
            Self::Days => Decimal::from(days),
            _ => Decimal::ONE,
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
    /// Equity account balances plus unclosed earnings at the column's end.
    TotalEquity,
    /// The shares outstanding at the column's end (a dated setting).
    Shares,
}

impl Line {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.trim() {
            "net_income" => Self::NetIncome,
            "total_equity" => Self::TotalEquity,
            "shares" => Self::Shares,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::NetIncome => "net_income",
            Self::TotalEquity => "total_equity",
            Self::Shares => "shares",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::NetIncome => "Net income",
            Self::TotalEquity => "Total equity",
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

/// The accounts a code or range names; an account group holds no figures.
pub(crate) fn matched<'a>(
    accounts: &'a [Account],
    from: &'a str,
    to: &'a str,
) -> impl Iterator<Item = &'a Account> {
    accounts.iter().filter(move |account| {
        !account.is_group && account.code.as_str() >= from && account.code.as_str() <= to
    })
}

/// An account code or range as a person typed it.
pub(crate) fn accounts_text(from: &str, to: &str) -> String {
    if from == to {
        from.to_owned()
    } else {
        format!("{from}..{to}")
    }
}

/// Which term of the rows names no account of the chart, in a person's words.
pub(crate) fn accounts_refused(
    rows: &[RatioRow],
    accounts: &[Account],
) -> std::result::Result<(), String> {
    for row in rows {
        let (numerator, denominator) = row.formulas()?;
        for term in numerator.0.iter().chain(&denominator.0) {
            if let Atom::Accounts { from, to } = &term.atom {
                if matched(accounts, from, to).next().is_none() {
                    return Err(format!(
                        "{}: “{}” matches no account in the chart. Use account codes, or net_income, total_equity or shares.",
                        row.name,
                        accounts_text(from, to)
                    ));
                }
            }
        }
    }
    Ok(())
}

/// One signed part of a formula.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Atom {
    /// An account code, or a range of them (`from..to`).
    Accounts {
        from: String,
        to: String,
    },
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
    /// Reads `40101000..40301000 - 40501000..59991000 + net_income`. A `+` or
    /// `-` joins terms only with spaces around it, because a code may hold one.
    pub fn parse(text: &str) -> std::result::Result<Self, String> {
        const DANGLING: &str = "Write a term after each sign.";
        let mut terms = Vec::new();
        let mut sign: i8 = 1;
        let mut words: Vec<&str> = Vec::new();
        let mut dangling = false;
        for token in text.split_whitespace() {
            let next = match token {
                "+" => 1,
                "-" => -1,
                _ => {
                    words.push(token);
                    dangling = false;
                    continue;
                }
            };
            if dangling {
                return Err(DANGLING.into());
            }
            if !words.is_empty() {
                terms.push(Term::parse(sign, &words.join(" "))?);
                words.clear();
            }
            sign = next;
            dangling = true;
        }
        if dangling {
            return Err(DANGLING.into());
        }
        if words.is_empty() {
            return Err("Enter a formula.".into());
        }
        terms.push(Term::parse(sign, &words.join(" "))?);
        Ok(Self(terms))
    }
}

impl Term {
    fn parse(sign: i8, word: &str) -> std::result::Result<Self, String> {
        const UNSPACED: &str = "Put a space on each side of + and -.";
        let signs = ['+', '-'];
        if word.contains(' ')
            && word
                .split(' ')
                .any(|part| part.starts_with(signs) || part.ends_with(signs))
        {
            return Err(UNSPACED.into());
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
                if to.contains("..") {
                    return Err(format!("A range has one “..”. {UNSPACED}"));
                }
                if from.is_empty() || to.is_empty() {
                    return Err("A range needs a first and a last account code.".into());
                }
                if from > to {
                    return Err(format!("The range {from}..{to} ends before it starts."));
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
        Ok(Self { sign, basis, atom })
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
    /// Why a column is blank, when a source is missing.
    pub reasons: Vec<Option<String>>,
}

impl RatioLine {
    /// One cell as a person reads it.
    pub fn shown(&self, index: usize, units: MinorUnits) -> String {
        match self.values.get(index).copied().flatten() {
            Some(value) if self.format == RatioFormat::Percent => {
                format!("{}%", value.display(self.format.places(units)))
            }
            Some(value) => value.display(self.format.places(units)),
            None => match self.reasons.get(index).and_then(Option::as_deref) {
                Some(reason) => format!("{BLANK} ({reason})"),
                None => BLANK.into(),
            },
        }
    }
    /// One cell as a spreadsheet reads it: ungrouped, as statement rows are.
    pub(crate) fn exported(&self, index: usize, units: MinorUnits) -> String {
        match (self.format, self.values.get(index).copied().flatten()) {
            (RatioFormat::Days | RatioFormat::Ratio | RatioFormat::PerShare, Some(value)) => {
                value.shown(self.format.places(units))
            }
            _ => self.shown(index, units),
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
            return Err(format!(
                "“{name}” is used by two ratios. Give each its own name."
            ));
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
        if count.shares <= Decimal::ZERO {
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
    "Account codes or ranges (40101000..40301000), and the lines net_income, total_equity \
     or shares, joined by + and - with a space on each side (a sign with no space is part \
     of the code). Put flow: or balance: before a range to choose the movement or the balance."
}
