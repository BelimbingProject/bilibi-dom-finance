//! The records of summed figures and posting notices.
use super::{as_optional_text, as_text};
use crate::{Account, MinorUnits, Money};
use jiff::civil::Date;
use serde::Serialize;

/// Bounds of [`Ledger::account_totals`](crate::Ledger::account_totals) and [`Ledger::account_totals_by_owner`](crate::Ledger::account_totals_by_owner).
#[derive(Clone, Debug, Default)]
pub struct TotalsQuery {
    /// Entry dates, both inclusive; `from` after `to` is `InvalidOption`.
    pub from: Option<Date>,
    pub to: Option<Date>,
    /// Counts entries numbered up to this one (0 or more), to reproduce an
    /// earlier read; the company's last entry when absent.
    pub through_entry_number: Option<i64>,
    /// Leaves out year-end closing entries and their reversals, so income
    /// and expense over a closed year show its activity.
    pub exclude_closing: bool,
}
/// One account's debit and credit totals over a window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AccountTotal {
    #[serde(flatten)]
    pub account: Account,
    pub debits: Money,
    pub credits: Money,
}
/// One account's totals from the entries of one owner module (its descriptor
/// id, `None` for entries with no owner).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OwnerTotal {
    #[serde(flatten)]
    pub account: Account,
    pub owner_module: Option<String>,
    pub debits: Money,
    pub credits: Money,
}
/// Account totals over a window, counted through `through_entry_number`:
/// [`AccountTotals`] or [`OwnerTotals`]. Account names, parents and active
/// flags are as they are now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Totals<R> {
    pub company_id: i64,
    #[serde(serialize_with = "as_optional_text")]
    pub from: Option<Date>,
    #[serde(serialize_with = "as_optional_text")]
    pub to: Option<Date>,
    pub through_entry_number: i64,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub rows: Vec<R>,
}
pub type AccountTotals = Totals<AccountTotal>;
pub type OwnerTotals = Totals<OwnerTotal>;
/// One account of a trial balance: its totals and its balance on one side
/// (the other is zero).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TrialBalanceRow {
    #[serde(flatten)]
    pub account: Account,
    pub debits: Money,
    pub credits: Money,
    pub debit_balance: Money,
    pub credit_balance: Money,
}
/// Every account with a posting dated on or before `as_of`, by code, counted
/// through `through_entry_number`. `total_debit` equals `total_credit`,
/// because every posted entry balances.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TrialBalance {
    pub company_id: i64,
    #[serde(serialize_with = "as_text")]
    pub as_of: Date,
    pub through_entry_number: i64,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub rows: Vec<TrialBalanceRow>,
    pub total_debit: Money,
    pub total_credit: Money,
}
/// What a [`PostingSubscription`] hears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostingEvent {
    /// The entry numbered `entry_number` committed in the subscribed company.
    Posted { company_id: i64, entry_number: i64 },
    /// Notices may have been missed (the listening connection dropped, or the
    /// subscriber fell behind): read the ledger again.
    Refresh,
}
/// A company's posting notices, from [`Ledger::subscribe_postings`](crate::Ledger::subscribe_postings); it ends
/// when dropped.
pub struct PostingSubscription {
    pub(crate) tenant: i64,
    pub(crate) company_id: i64,
    pub(crate) receiver: bilibi_database::Subscription,
}
