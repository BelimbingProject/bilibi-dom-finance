//! The plain records the facade takes and answers with.
mod approvals;
mod chart;
mod entries;
mod figures;
mod journals;
mod periods;

pub use approvals::{
    Approval, ApprovalException, ApprovalExceptionQuery, ApprovalExceptionReview, DutySeparation,
    DutySeparationChange, Preparer,
};
pub use chart::{
    Account, AccountChange, AccountGroupChange, AccountType, Book, BookFigures, ChartBalance,
    ChartBalances, ChartTemplate, ChartTemplateApplied, ChartTemplatePreview, ChartTemplateRow,
    ChartTemplateSection, NewAccount, NewAccountGroup, NewBook,
};
pub use entries::{
    Entry, EntryLine, EntryOwner, EntryQuery, NewEntry, NewLine, PostOptions, Reversal,
};
pub use figures::{
    AccountTotal, AccountTotals, OwnerTotal, OwnerTotals, PostingEvent, PostingSubscription,
    Totals, TotalsQuery, TrialBalance, TrialBalanceRow,
};
pub use journals::{Journal, JournalDecision, JournalQuery, JournalStatus};
pub use periods::{
    BookkeepingChange, ClosingAction, ClosingEvent, ControlledBookkeeping, FiscalYear,
    LateRecording, LateRecordingQuery, LateRecordingReview, LateRecordingThresholds, LateStatus,
    NewFiscalYear, Period, PeriodStatus, YearClose, YearStatus,
};

/// Dates and instants are written as their ISO 8601 text, so the Domain
/// does not switch on a serde feature of the shared `jiff` crate.
pub(crate) fn as_text<T: std::fmt::Display, S: serde::Serializer>(
    value: &T,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}
pub(crate) fn as_decimal_text<S: serde::Serializer>(
    value: &rust_decimal::Decimal,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_str(&value.normalize())
}
pub(crate) fn as_optional_text<T: std::fmt::Display, S: serde::Serializer>(
    value: &Option<T>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    match value {
        Some(value) => serializer.collect_str(value),
        None => serializer.serialize_none(),
    }
}
