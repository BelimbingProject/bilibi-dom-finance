//! The records of a book and its chart of accounts, starter charts included.
use super::as_text;
use crate::{DefaultsReport, MinorUnits, Money};
use jiff::civil::Date;
use serde::{Deserialize, Serialize};

/// A book's currency facts alone: what a page needs to format an amount.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BookFigures {
    pub company_id: i64,
    pub currency_code: String,
    pub minor_units: MinorUnits,
}
/// The company's book: its currency and that currency's decimal places.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Book {
    pub company_id: i64,
    pub currency_code: String,
    pub minor_units: MinorUnits,
}
/// What opens a book: three letters (trimmed and upcased) and 0 to 4.
#[derive(Clone, Debug)]
pub struct NewBook {
    pub currency_code: String,
    pub minor_units: i64,
}
/// The five types every chart of accounts classifies by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountType {
    Asset,
    Liability,
    Equity,
    Income,
    Expense,
}
impl AccountType {
    pub const ALL: [AccountType; 5] = [
        Self::Asset,
        Self::Liability,
        Self::Equity,
        Self::Income,
        Self::Expense,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Asset => "asset",
            Self::Liability => "liability",
            Self::Equity => "equity",
            Self::Income => "income",
            Self::Expense => "expense",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == value.trim())
    }
}
/// One row of the chart, as the facade shows it: an account that takes
/// postings, or an account group (`is_group`) that takes none and stands for
/// the total of everything under it. `parent_id` is the enclosing group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Account {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub account_type: AccountType,
    pub parent_id: Option<i64>,
    pub is_group: bool,
    pub active: bool,
    pub retained_earnings: bool,
}
impl Account {
    /// Whether an entry may post to it now: an active account, never a group.
    pub fn postable(&self) -> bool {
        self.active && !self.is_group
    }
}
/// What creates an account: `code` (unique in the company), `name` and
/// `account_type`, optionally under an account group of the same type
/// (`parent_id`), `active` (true by default) and `retained_earnings` (false
/// by default).
#[derive(Clone, Debug)]
pub struct NewAccount {
    pub code: String,
    pub name: String,
    pub account_type: AccountType,
    pub parent_id: Option<i64>,
    pub active: bool,
    pub retained_earnings: bool,
}
impl NewAccount {
    pub fn new(
        code: impl Into<String>,
        name: impl Into<String>,
        account_type: AccountType,
    ) -> Self {
        Self {
            code: code.into(),
            name: name.into(),
            account_type,
            parent_id: None,
            active: true,
            retained_earnings: false,
        }
    }
}
/// What changes on an account: each `Some` replaces the field; `parent_id:
/// Some(None)` takes it out of its group. Code and type never change.
#[derive(Clone, Debug, Default)]
pub struct AccountChange {
    pub name: Option<String>,
    pub parent_id: Option<Option<i64>>,
    pub active: Option<bool>,
    pub retained_earnings: Option<bool>,
}
/// What creates an account group: `code` (unique among the company's accounts
/// and groups), `name` and `account_type`, optionally inside another group of
/// the same type (`parent_id`). A group takes no postings.
#[derive(Clone, Debug)]
pub struct NewAccountGroup {
    pub code: String,
    pub name: String,
    pub account_type: AccountType,
    pub parent_id: Option<i64>,
}
impl NewAccountGroup {
    pub fn new(
        code: impl Into<String>,
        name: impl Into<String>,
        account_type: AccountType,
    ) -> Self {
        Self {
            code: code.into(),
            name: name.into(),
            account_type,
            parent_id: None,
        }
    }
}
/// What changes on an account group: each `Some` replaces the field;
/// `parent_id: Some(None)` takes it out of its group. Code and type never
/// change.
#[derive(Clone, Debug, Default)]
pub struct AccountGroupChange {
    pub name: Option<String>,
    pub parent_id: Option<Option<i64>>,
}
/// A starter chart: groups and accounts a company can start from, as data
/// (bundled JSON or a saved company snapshot). `review` states its review status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartTemplate {
    pub key: String,
    pub name: String,
    pub review: String,
    pub description: String,
    /// What a person should know before applying it, such as what needs
    /// advice specific to the business.
    pub notes: Vec<String>,
    /// Optional parts of the chart a person ticks, such as the accounts only a
    /// business registered for a tax or with employees needs.
    pub sections: Vec<ChartTemplateSection>,
    /// Account roles a module wires its defaults from after this chart is
    /// applied, as the template data names them (`trade_receivables`). The
    /// value is the row's code. A saved company snapshot has none.
    #[serde(default)]
    pub defaults: std::collections::BTreeMap<String, String>,
    /// Groups and accounts, each after the group it sits in. In a preview,
    /// exactly the rows the chosen sections create.
    pub rows: Vec<ChartTemplateRow>,
}
/// An optional part of a starter chart. Its rows are created only when a
/// request chooses its `key`; none is chosen by default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartTemplateSection {
    pub key: String,
    pub name: String,
    pub description: String,
}
/// One group or account a starter chart creates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartTemplateRow {
    pub code: String,
    pub name: String,
    pub account_type: AccountType,
    pub is_group: bool,
    pub parent_code: Option<String>,
    pub retained_earnings: bool,
    /// The optional section this row belongs to; none for a core row.
    pub section: Option<String>,
}
/// What applying a starter chart to a company would do now: the exact rows
/// the chosen sections and the core create, how many rows the company's chart already has, and which of
/// the template's codes those use. A chart that has any row is never changed:
/// `applicable` is true only for an empty one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartTemplatePreview {
    pub template: ChartTemplate,
    pub chosen_sections: Vec<String>,
    pub existing_rows: usize,
    pub conflicting_codes: Vec<String>,
    pub applicable: bool,
}
/// What applying a starter chart created.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartTemplateApplied {
    pub key: String,
    pub sections: Vec<String>,
    pub groups: usize,
    pub accounts: usize,
    /// What each mounted module wired, or left alone, from the chart's roles.
    #[serde(default)]
    pub defaults: Vec<DefaultsReport>,
}
/// One row of the chart with its figure at a date. An account reports its own
/// `balance`; a group reports the `total` of every account under it, and never
/// a balance of its own. Both are on the account type's natural side (debits
/// less credits for asset and expense, credits less debits for the others) and
/// negative when the figure sits on the other side.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChartBalance {
    #[serde(flatten)]
    pub account: Account,
    pub balance: Option<Money>,
    pub total: Option<Money>,
}
/// The chart's figures as of a date, counted through `through_entry_number`
/// (see [`TrialBalance`]), every account and group by code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChartBalances {
    pub company_id: i64,
    #[serde(serialize_with = "as_text")]
    pub as_of: Date,
    pub through_entry_number: i64,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub rows: Vec<ChartBalance>,
}
