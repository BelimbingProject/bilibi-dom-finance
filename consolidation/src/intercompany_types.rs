//! The intercompany check's records: for a group and a run of months, the two
//! sides of each company pair on the elimination accounts, their difference,
//! and the elimination lines no pair could be built from.
use crate::elimination_types::LineRole;
use serde::Serialize;
use std::fmt;

/// What a pair row compares.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PairKind {
    /// One company's income against the other's expense.
    IncomeExpense,
    /// One company's receivable against the other's payable.
    ReceivablePayable,
}

impl PairKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IncomeExpense => "income_expense",
            Self::ReceivablePayable => "receivable_payable",
        }
    }
    pub(crate) fn roles(self) -> (LineRole, LineRole) {
        match self {
            Self::IncomeExpense => (LineRole::Income, LineRole::Expense),
            Self::ReceivablePayable => (LineRole::Receivable, LineRole::Payable),
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::IncomeExpense => "Income / expense",
            Self::ReceivablePayable => "Receivable / payable",
        }
    }
}

impl fmt::Display for PairKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The two sides of one template and kind: the balances eliminated for the
/// companies carrying each role. A side naming one company has its id; a side
/// naming several, or none, has id 0. `difference` is the first minus the
/// second.
#[derive(Clone, Debug, Serialize)]
pub struct IntercompanyPair {
    pub template_id: i64,
    pub template_name: String,
    pub kind: PairKind,
    pub kind_label: &'static str,
    pub first_company_id: i64,
    pub first_company_name: String,
    /// The first side's role: "Income" or "Receivable".
    pub first_role: &'static str,
    pub first_amount: String,
    pub first_display: String,
    pub second_company_id: i64,
    pub second_company_name: String,
    /// The second side's role: "Expense" or "Payable".
    pub second_role: &'static str,
    pub second_amount: String,
    pub second_display: String,
    pub difference: String,
    pub difference_display: String,
    /// Whether both sides agree.
    pub matched: bool,
}

/// One elimination line no pair could be built from: its counterpart company
/// is not readable, so it is never guessed from the description text.
#[derive(Clone, Debug, Serialize)]
pub struct IntercompanyUnassigned {
    pub entry_id: i64,
    pub period: String,
    pub description: String,
    pub template_name: String,
    pub account_code: String,
    pub side: String,
    pub amount: String,
    pub amount_display: String,
    pub counterpart_member_id: i64,
    pub counterpart_company_id: Option<i64>,
    pub counterpart_company_name: Option<String>,
}

/// The whole check for one group and a run of months.
#[derive(Clone, Debug, Serialize)]
pub struct IntercompanyCheck {
    pub group_id: i64,
    pub group_name: String,
    pub parent_label: String,
    pub book_id: i64,
    pub currency_code: String,
    pub minor_units: i64,
    /// First month of the check, `YYYY-MM`.
    pub from: String,
    /// Last month of the check, `YYYY-MM`.
    pub to: String,
    /// The first month again, `YYYY-MM`, so a one-month check keeps the name
    /// a prepare link already uses.
    pub period: String,
    pub period_text: String,
    pub pairs: Vec<IntercompanyPair>,
    pub unassigned: Vec<IntercompanyUnassigned>,
    /// How many pair rows agree.
    pub matched_count: usize,
    /// How many pair rows differ.
    pub difference_count: usize,
    /// The lines on accounts outside the four pair kinds (equity, unknown),
    /// counted so nothing disappears silently from the check.
    pub other_lines: usize,
    pub other_display: String,
}
