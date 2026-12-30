//! Why a ledger call did not happen.
use crate::EntryOwner;
use bilibi_database::Error;
use serde::Serialize;

pub type Result<T> = std::result::Result<T, LedgerError>;
/// Why a call did not happen (Bilimbi's refusal atoms and changeset errors).
#[derive(Debug, thiserror::Error)]
pub enum LedgerError {
    /// A system scope, a missing grant, or a sibling company without
    /// tenant-wide reach.
    #[error("Access denied")]
    Unauthorized,
    /// A company the scope cannot see: missing, deleted or another tenant's.
    #[error("Not found")]
    CompanyNotFound,
    #[error("This company is archived and read-only")]
    CompanyArchived,
    #[error("The company's book is not open")]
    BookNotOpen,
    #[error("The company's book is already open")]
    BookAlreadyOpen,
    #[error("Not found")]
    AccountNotFound,
    #[error("Not found")]
    EntryNotFound,
    #[error("Not found")]
    FiscalYearNotFound,
    #[error("Not found")]
    PeriodNotFound,
    /// Closing a period that is closed or locked.
    #[error("The period is not open")]
    PeriodNotOpen,
    /// Reopening or locking a period that is open.
    #[error("The period is not closed")]
    PeriodNotClosed,
    /// Reopening a locked period, or a fiscal year whose last period is.
    #[error("The period is locked and never reopens")]
    PeriodLocked,
    /// Periods close in date order; so does a fiscal year after the previous one.
    #[error("An earlier period is still open")]
    EarlierPeriodOpen,
    /// A year's last period closes only with the year.
    #[error("The period closes with its fiscal year")]
    ClosesWithFiscalYear,
    /// Periods reopen in reverse date order.
    #[error("A later period is closed")]
    LaterPeriodClosed,
    /// Periods lock in date order.
    #[error("An earlier period is not locked")]
    EarlierPeriodUnlocked,
    /// A closed fiscal year's periods reopen only after the year.
    #[error("The fiscal year is closed")]
    FiscalYearClosed,
    #[error("The fiscal year is not closed")]
    FiscalYearNotClosed,
    /// The year-end close needs an active equity account designated for
    /// retained earnings.
    #[error("No retained-earnings account is designated")]
    NoRetainedEarningsAccount,
    #[error("That entry was not recorded late")]
    NotLateRecorded,
    /// A late entry or an approval exception already has its one review.
    #[error("It has already been reviewed")]
    AlreadyReviewed,
    /// The reviewer posted the late entry, or approved or prepared what an
    /// approval exception records, or impersonated (or was impersonated by)
    /// whoever did.
    #[error("The reviewer is not independent of what is reviewed")]
    ReviewerNotIndependent,
    /// The entry already has its one reversal.
    #[error("The entry is already reversed")]
    AlreadyReversed,
    /// A reversal is not reversed in turn: post a new entry instead.
    #[error("A reversal is not reversed")]
    ReversalNotReversible,
    /// A year-end closing entry is reversed only by reopening its year.
    #[error("A year-end closing entry is reversed by reopening its fiscal year")]
    ClosingEntry,
    /// The entry belongs to another module's record: correct it through that
    /// module.
    #[error("The entry is owned by {} ({})", .0.module, .0.record)]
    OwnedBy(EntryOwner),
    /// [`Ledger::reverse_owned_entry`](crate::Ledger::reverse_owned_entry) for an entry another module or record owns.
    #[error("The entry is owned by another record")]
    NotTheOwner,
    /// [`Ledger::reverse_owned_entry`](crate::Ledger::reverse_owned_entry) for a manual entry.
    #[error("The entry has no owner")]
    NotOwned,
    /// The approver prepared the record, impersonated whoever did, or was
    /// impersonated by them, while the company requires separation of duties.
    #[error(
        "Someone else must approve this, because you prepared it or acted for the person who did."
    )]
    SamePerson,
    #[error("Ask an administrator to turn on Manual journals in Approval rules before you submit a journal for review.")]
    ApprovalNotConfigured,
    #[error("{0}")]
    ApprovalRefused(String),
    #[error("Not found")]
    ExceptionNotFound,
    #[error("Not found")]
    JournalNotFound,
    #[error("Not found")]
    ExchangeRateTypeNotFound,
    #[error("Not found")]
    ExchangeRateRecordNotFound,
    #[error(
        "No exchange rate is recorded for that currency pair and rate type on or before that date"
    )]
    ExchangeRateNotFound,
    #[error("This exchange rate has already been superseded")]
    ExchangeRateSuperseded,
    #[error("Not found")]
    DimensionNotFound,
    #[error("Not found")]
    DimensionValueNotFound,
    #[error("Not found")]
    DimensionRuleNotFound,
    #[error("Not found")]
    InventoryMappingNotFound,
    #[error("Not found")]
    InventoryBatchNotFound,
    #[error(
        "{month_label} still has {count} unposted inventory {}. Review and resolve them on Inventory postings before closing.",
        if *.count == 1 { "event" } else { "events" }
    )]
    UnpostedInventoryEvents {
        period: String,
        count: i64,
        month_label: String,
    },
    /// Anything but a submitted journal: approved, rejected or withdrawn.
    #[error("The journal is no longer waiting for approval")]
    JournalDecided,
    /// A journal is withdrawn only by the person who submitted it.
    #[error("Only the person who submitted this journal can withdraw it")]
    NotSubmitter,
    /// An option the call does not accept: an `owner` or settlement account
    /// of another shape, or a limit, cursor or bound out of range.
    #[error("Invalid option")]
    InvalidOption,
    /// The relay's database connection could not be made to listen.
    #[error("Posting notices are unavailable")]
    NoticesUnavailable,
    /// Refused values, in the words a form shows beside each field.
    #[error("Invalid input")]
    Invalid(Vec<FieldError>),
    /// A database or capture failure; never a refusal.
    #[error(transparent)]
    Failed(#[from] Error),
}
/// One refusal of a submitted value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FieldError {
    pub field: &'static str,
    pub message: String,
    /// The 1-based line of an entry the refusal is about, when it is about one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}
impl FieldError {
    pub fn new(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            field,
            message: message.into(),
            line: None,
        }
    }
    pub(crate) fn on_line(mut self, line: usize) -> Self {
        self.line = Some(line);
        self
    }
}
