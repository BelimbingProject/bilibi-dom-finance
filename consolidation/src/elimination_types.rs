//! The elimination book's records and inputs: the book with its templates and
//! the group members a counterpart may choose, one template's account pairs,
//! and an entry with its lines.
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Which side of an entry a line sits on.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineSide {
    Debit,
    Credit,
}

impl LineSide {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debit => "debit",
            Self::Credit => "credit",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Debit => "Debit",
            Self::Credit => "Credit",
        }
    }
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "debit" => Some(Self::Debit),
            "credit" => Some(Self::Credit),
            _ => None,
        }
    }
    pub fn opposite(self) -> Self {
        match self {
            Self::Debit => Self::Credit,
            Self::Credit => Self::Debit,
        }
    }
}

impl fmt::Display for LineSide {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for LineSide {
    type Err = ();
    fn from_str(text: &str) -> std::result::Result<Self, Self::Err> {
        Self::parse(text).ok_or(())
    }
}

/// Where an entry stands: prepared by one person, posted by a second, or
/// reversed by a reversing entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    Prepared,
    Posted,
    Reversed,
    Discarded,
}

impl EntryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Posted => "posted",
            Self::Reversed => "reversed",
            Self::Discarded => "discarded",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Prepared => "Prepared",
            Self::Posted => "Posted",
            Self::Reversed => "Reversed",
            Self::Discarded => "Discarded",
        }
    }
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "prepared" => Some(Self::Prepared),
            "posted" => Some(Self::Posted),
            "reversed" => Some(Self::Reversed),
            "discarded" => Some(Self::Discarded),
            _ => None,
        }
    }
}

impl fmt::Display for EntryStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a template line stands for in the intercompany check: a company's
/// income or expense, its receivable or payable, or an account the check does
/// not pair (equity, investment, tax).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineRole {
    Income,
    Expense,
    Receivable,
    Payable,
    Other,
}

impl LineRole {
    pub const ALL: [LineRole; 5] = [
        Self::Income,
        Self::Expense,
        Self::Receivable,
        Self::Payable,
        Self::Other,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Income => "income",
            Self::Expense => "expense",
            Self::Receivable => "receivable",
            Self::Payable => "payable",
            Self::Other => "other",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Income => "Income",
            Self::Expense => "Expense",
            Self::Receivable => "Receivable",
            Self::Payable => "Payable",
            Self::Other => "Not a pair account",
        }
    }
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|role| role.as_str() == text.trim())
    }
}

impl fmt::Display for LineRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A member company a counterpart may name.
#[derive(Clone, Debug, Serialize)]
pub struct EliminationMember {
    pub member_id: i64,
    pub company_id: i64,
    pub company_name: String,
    pub adjustment: bool,
}

/// One line of a template's account pairs.
#[derive(Clone, Debug, Serialize)]
pub struct TemplateLine {
    pub id: i64,
    pub position: i32,
    pub account_code: String,
    pub side: LineSide,
    pub side_label: String,
    /// What the intercompany check compares this line as.
    pub role: LineRole,
    pub role_label: &'static str,
}

/// One elimination category kept by a group.
#[derive(Clone, Debug, Serialize)]
pub struct EliminationTemplate {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub active: bool,
    pub lines: Vec<TemplateLine>,
}

/// The group's adjustment book with its templates and members.
#[derive(Clone, Debug, Serialize)]
pub struct EliminationBook {
    pub id: i64,
    pub group_id: i64,
    pub group_name: String,
    pub company_id: i64,
    pub company_name: String,
    pub name: String,
    pub currency_code: String,
    pub minor_units: i64,
    pub templates: Vec<EliminationTemplate>,
    pub members: Vec<EliminationMember>,
}

/// One line of an entry.
#[derive(Clone, Debug, Serialize)]
pub struct EliminationEntryLine {
    pub id: i64,
    pub position: i32,
    pub account_code: String,
    pub side: LineSide,
    pub side_label: String,
    pub amount: String,
    pub amount_display: String,
    pub template_line_id: Option<i64>,
    pub counterpart_member_id: i64,
    pub counterpart_company_id: i64,
    pub counterpart_company_name: String,
}

/// One elimination entry with its lines.
#[derive(Clone, Debug, Serialize)]
pub struct EliminationEntry {
    pub id: i64,
    pub book_id: i64,
    pub group_id: i64,
    pub template_id: Option<i64>,
    pub template_name: String,
    /// The month, `YYYY-MM`.
    pub period: String,
    pub period_text: String,
    pub description: String,
    pub status: EntryStatus,
    pub status_label: String,
    pub reversal_of_entry_id: Option<i64>,
    pub reversed_by_entry_id: Option<i64>,
    pub prepared_by: i64,
    pub prepared_by_impersonator: Option<i64>,
    pub posted_by: Option<i64>,
    pub posted_by_impersonator: Option<i64>,
    pub reject_reason: Option<String>,
    pub rejected_by: Option<i64>,
    pub rejected_by_impersonator: Option<i64>,
    pub currency_code: String,
    pub minor_units: i64,
    pub lines: Vec<EliminationEntryLine>,
    pub total: String,
    pub total_display: String,
}

/// A new adjustment book.
#[derive(Clone, Debug)]
pub struct NewBook {
    pub group_id: i64,
    pub name: String,
    /// A code of Core's currency catalog.
    pub currency_code: String,
    /// The decimal places, given only when the currency list is not installed.
    pub minor_units: Option<i64>,
}

/// One template line as the editor changes it.
#[derive(Clone, Debug)]
pub struct TemplateLineChange {
    /// An existing line of the template, or `None` for a new one.
    pub line_id: Option<i64>,
    pub account_code: String,
    pub side: LineSide,
    /// The intercompany check's role; a new line is `Other` when left out.
    pub role: Option<LineRole>,
}

/// A template's full new state, edited per group.
#[derive(Clone, Debug)]
pub struct TemplateChange {
    pub template_id: i64,
    pub name: String,
    pub active: bool,
    /// The template's whole new line set: a line left out is removed.
    pub lines: Vec<TemplateLineChange>,
}

/// One line of a prepared entry: which template line it fills, the member it
/// eliminates against, and the amount when the person typed one.
#[derive(Clone, Debug)]
pub struct NewEntryLine {
    pub template_line_id: i64,
    pub counterpart_member_id: i64,
    /// As typed: thousands commas allowed; parsed at the book's minor units.
    pub amount: Option<String>,
    /// Overrides the template line's side for this line.
    pub side: Option<LineSide>,
}

/// A prepared entry from one template for one month.
#[derive(Clone, Debug)]
pub struct NewEntry {
    pub group_id: i64,
    pub template_id: i64,
    pub period: Date,
    pub description: String,
    pub lines: Vec<NewEntryLine>,
}

/// How a list of entries is narrowed.
#[derive(Clone, Debug, Default)]
pub struct EntryFilter {
    pub group_id: i64,
    pub from: Option<Date>,
    pub to: Option<Date>,
    pub counterpart_company_id: Option<i64>,
    pub status: Option<EntryStatus>,
}

impl EntryFilter {
    pub fn for_group(group_id: i64) -> Self {
        Self {
            group_id,
            ..Self::default()
        }
    }
}

/// The first day of a month, from any date in it.
pub fn month_start(date: Date) -> Date {
    Date::new(date.year(), date.month(), 1).unwrap_or(date)
}

/// `YYYY-MM` of a period.
pub fn period_key(date: Date) -> String {
    format!("{:04}-{:02}", date.year(), date.month())
}

/// A period from `YYYY-MM` or `YYYY-MM-DD`, at its first day.
pub fn parse_period(text: &str) -> Option<Date> {
    let text = text.trim();
    let mut parts = text.split('-');
    let year: i16 = parts.next()?.parse().ok()?;
    let month: i8 = parts.next()?.parse().ok()?;
    match parts.next() {
        None => Date::new(year, month, 1).ok(),
        Some(day) => {
            let day: i8 = day.parse().ok()?;
            Date::new(year, month, day).ok().map(month_start)
        }
    }
}
