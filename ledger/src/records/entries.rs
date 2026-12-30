//! The records of posting: what posts or reverses an entry, and what is stored.
use super::{as_decimal_text, as_text};
use crate::{LineDimensionAssignment, LineDimensionTag, Money};
use jiff::civil::Date;
use jiff::Timestamp;
use serde::Serialize;

/// The module and record an entry belongs to: `module` is the owner's
/// descriptor id (`finance/receivables`) and `record` a kind and a positive
/// integer in the owner's own terms (`payment:17`). A manual entry has none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EntryOwner {
    pub module: String,
    pub record: String,
}
/// One line of a new entry: an account and exactly one positive side.
///
/// Single-currency callers use [`NewLine::debit`] or [`NewLine::credit`],
/// leaving the transaction-currency fields as `None` (defaulting to the book's
/// currency, exchange rate `1`, and identical transaction amounts).
/// Multi-currency callers use [`NewLine::foreign_debit`] or
/// [`NewLine::foreign_credit`] (or set the fields directly) to record original
/// currency provenance alongside balanced functional-currency amounts.
#[derive(Clone, Debug)]
pub struct NewLine {
    pub account_id: i64,
    pub debit: Money,
    pub credit: Money,
    pub description: Option<String>,
    pub transaction_currency_code: Option<String>,
    pub exchange_rate: Option<rust_decimal::Decimal>,
    pub transaction_debit: Option<rust_decimal::Decimal>,
    pub transaction_credit: Option<rust_decimal::Decimal>,
    /// Active dimension values for this line. Empty when the line has none.
    /// Checked against the account's requirement rules when the line posts.
    pub dimensions: Vec<LineDimensionTag>,
}
impl NewLine {
    pub fn debit(account_id: i64, amount: Money) -> Self {
        Self {
            account_id,
            debit: amount,
            credit: Money::ZERO,
            description: None,
            transaction_currency_code: None,
            exchange_rate: None,
            transaction_debit: None,
            transaction_credit: None,
            dimensions: Vec::new(),
        }
    }
    pub fn credit(account_id: i64, amount: Money) -> Self {
        Self {
            account_id,
            debit: Money::ZERO,
            credit: amount,
            description: None,
            transaction_currency_code: None,
            exchange_rate: None,
            transaction_debit: None,
            transaction_credit: None,
            dimensions: Vec::new(),
        }
    }
    /// Replaces this line's analytical dimension tags.
    pub fn tagged(mut self, tags: impl IntoIterator<Item = LineDimensionTag>) -> Self {
        self.dimensions = tags.into_iter().collect();
        self
    }
    pub fn foreign_debit(
        account_id: i64,
        currency_code: impl Into<String>,
        exchange_rate: rust_decimal::Decimal,
        transaction_amount: rust_decimal::Decimal,
        functional_amount: Money,
    ) -> Self {
        Self {
            account_id,
            debit: functional_amount,
            credit: Money::ZERO,
            description: None,
            transaction_currency_code: Some(currency_code.into()),
            exchange_rate: Some(exchange_rate),
            transaction_debit: Some(transaction_amount),
            transaction_credit: None,
            dimensions: Vec::new(),
        }
    }
    pub fn foreign_credit(
        account_id: i64,
        currency_code: impl Into<String>,
        exchange_rate: rust_decimal::Decimal,
        transaction_amount: rust_decimal::Decimal,
        functional_amount: Money,
    ) -> Self {
        Self {
            account_id,
            debit: Money::ZERO,
            credit: functional_amount,
            description: None,
            transaction_currency_code: Some(currency_code.into()),
            exchange_rate: Some(exchange_rate),
            transaction_debit: None,
            transaction_credit: Some(transaction_amount),
            dimensions: Vec::new(),
        }
    }
    pub fn described(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}
/// What posts an entry: `entry_date`, `description` (1 to 500 characters),
/// an optional `reference` (at most 100) and at least two `lines`.
#[derive(Clone, Debug)]
pub struct NewEntry {
    pub entry_date: Date,
    pub description: String,
    pub reference: Option<String>,
    pub lines: Vec<NewLine>,
}
/// Options of [`Ledger::post_entry`](crate::Ledger::post_entry) (Bilimbi's keyword options).
#[derive(Clone, Debug, Default)]
pub struct PostOptions {
    /// Accounts that may be inactive in this entry only, for a module that
    /// settles a document it posted earlier. Each must still be an account of
    /// the company; every other line still needs an active account.
    pub settlement_account_ids: Vec<i64>,
    /// Whether transaction currencies retained by an already-saved record may
    /// be withdrawn from Core's current currency catalog.
    pub allow_withdrawn_currencies: bool,
    /// The module and record this entry recognises. The record has at most
    /// one original entry in the company, and an owned entry is corrected
    /// only through its owner.
    pub owner: Option<EntryOwner>,
    /// Set only by the import that copied this entry in from another system.
    /// The late-recording control leaves it out. A hand-entered entry leaves
    /// this false.
    pub copied: bool,
}
/// One line of a posted entry or manual journal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EntryLine {
    pub line_number: i32,
    pub account_id: i64,
    pub debit: Money,
    pub credit: Money,
    pub transaction_currency_code: String,
    #[serde(serialize_with = "as_decimal_text")]
    pub exchange_rate: rust_decimal::Decimal,
    pub transaction_debit: Money,
    pub transaction_credit: Money,
    pub description: Option<String>,
    /// Dimension values stored on this line, in dimension-code order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dimensions: Vec<LineDimensionAssignment>,
}
/// A posted entry with its lines, as the database stored it. The number and
/// time are the database's; `reversed_by_entry_id` names the later entry that
/// reversed it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub id: i64,
    pub entry_number: i64,
    #[serde(serialize_with = "as_text")]
    pub entry_date: Date,
    pub description: String,
    pub reference: Option<String>,
    pub currency_code: String,
    pub reverses_entry_id: Option<i64>,
    pub owner: Option<EntryOwner>,
    pub posted_by_user_id: i64,
    pub posted_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub posted_at: Timestamp,
    pub reversed_by_entry_id: Option<i64>,
    /// True when the import path posted this entry. A hand-entered entry is false.
    pub copied: bool,
    pub lines: Vec<EntryLine>,
}
/// Bounds of [`Ledger::list_entries`](crate::Ledger::list_entries); `Default` lists the first 100.
#[derive(Clone, Debug, Default)]
pub struct EntryQuery {
    /// Entry dates, both inclusive.
    pub from: Option<Date>,
    pub to: Option<Date>,
    /// 1 to 500, 100 when absent.
    pub limit: Option<u32>,
    /// The `(entry_date, id)` of the last entry already read: only entries
    /// after it come back.
    pub after: Option<(Date, i64)>,
    /// Entries with a line on this account.
    pub account_id: Option<i64>,
    /// Entries numbered up to this one, to reproduce an earlier read.
    pub through_entry_number: Option<i64>,
    /// Leaves out year-end closing entries and their reversals.
    pub exclude_closing: bool,
}
/// What a reversal says about itself: its `entry_date` (not before the
/// original's), `description` (1 to 500 characters) and an optional
/// `reference` (at most 100). Its lines are the original's, sides swapped.
#[derive(Clone, Debug)]
pub struct Reversal {
    pub entry_date: Date,
    pub description: String,
    pub reference: Option<String>,
}
