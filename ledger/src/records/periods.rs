//! The records of fiscal years, periods, controlled bookkeeping and late recordings.
use super::as_text;
use jiff::civil::Date;
use jiff::Timestamp;
use serde::Serialize;

/// A fiscal year's status, its latest closing event's (open with none).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum YearStatus {
    Open,
    Closed,
}
impl YearStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }
}
/// A period's status, its latest closing event's (open with none).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PeriodStatus {
    Open,
    Closed,
    Locked,
}
impl PeriodStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Locked => "locked",
        }
    }
}
/// What a closing event does to its period, or (with no period) its year.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ClosingAction {
    Close,
    Reopen,
    Lock,
}
impl ClosingAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Close => "close",
            Self::Reopen => "reopen",
            Self::Lock => "lock",
        }
    }
    pub(crate) fn parse(value: &str) -> Option<Self> {
        [Self::Close, Self::Reopen, Self::Lock]
            .into_iter()
            .find(|action| action.as_str() == value)
    }
    /// The status the action leaves a period in.
    pub fn status_after(self) -> PeriodStatus {
        match self {
            Self::Close => PeriodStatus::Closed,
            Self::Reopen => PeriodStatus::Open,
            Self::Lock => PeriodStatus::Locked,
        }
    }
}
/// What opens a fiscal year: the first day of a month and the last day of a
/// month, one to 24 months on. The start defaults to the day after the
/// previous year ends (the first year needs one), the end to twelve months
/// on.
#[derive(Clone, Debug, Default)]
pub struct NewFiscalYear {
    pub start_date: Option<Date>,
    pub end_date: Option<Date>,
}
/// One calendar month of a fiscal year.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Period {
    pub id: i64,
    pub fiscal_year_id: i64,
    pub period_number: i16,
    #[serde(serialize_with = "as_text")]
    pub start_date: Date,
    #[serde(serialize_with = "as_text")]
    pub end_date: Date,
    pub status: PeriodStatus,
}
/// A fiscal year with its periods in date order; `closing_entry_id` names the
/// year-end closing entry while the year is closed by one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FiscalYear {
    pub id: i64,
    #[serde(serialize_with = "as_text")]
    pub start_date: Date,
    #[serde(serialize_with = "as_text")]
    pub end_date: Date,
    pub opened_by_user_id: i64,
    pub opened_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub opened_at: Timestamp,
    pub status: YearStatus,
    pub closing_entry_id: Option<i64>,
    pub periods: Vec<Period>,
}
/// One event of a fiscal year's closing log; `period_id` is `None` for an
/// event on the year itself, whose close names the closing entry and the
/// retained-earnings account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ClosingEvent {
    pub event_number: i64,
    pub fiscal_year_id: i64,
    pub period_id: Option<i64>,
    pub action: ClosingAction,
    pub reason: Option<String>,
    pub entry_id: Option<i64>,
    pub retained_earnings_account_id: Option<i64>,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub recorded_at: Timestamp,
}
/// What the year-end close may say about its entry: the description
/// defaults to `Close fiscal year <start> to <end>`.
#[derive(Clone, Debug, Default)]
pub struct YearClose {
    pub description: Option<String>,
    pub reference: Option<String>,
}
/// One change of the company's controlled bookkeeping.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BookkeepingChange {
    pub id: i64,
    pub change_number: i64,
    pub controlled: bool,
    pub reason: Option<String>,
    pub changed_by_user_id: i64,
    pub changed_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub changed_at: Timestamp,
}
/// The company's controlled bookkeeping: the setting, its latest change and
/// how many fiscal years the company has opened. A controlled company with
/// no fiscal year has no period to post into until one is opened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ControlledBookkeeping {
    pub controlled: bool,
    pub change: Option<BookkeepingChange>,
    pub fiscal_years: usize,
}
/// The late-recording report's thresholds, in days from an entry's date to
/// its recording: listed from `approaching_days`, late past `late_days`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct LateRecordingThresholds {
    pub approaching_days: i32,
    pub late_days: i32,
}
/// Where a listed entry stands against the thresholds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LateStatus {
    Approaching,
    Late,
}
/// An independent reviewer's reason for a late entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LateRecordingReview {
    pub id: i64,
    pub entry_id: i64,
    pub reason: String,
    pub reviewed_by_user_id: i64,
    pub reviewed_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub reviewed_at: Timestamp,
}
/// A posted entry recorded late: `days` are whole UTC days from its
/// `entry_date` (its transaction date) to `posted_at` (its recording).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LateRecording {
    pub entry_id: i64,
    pub entry_number: i64,
    #[serde(serialize_with = "as_text")]
    pub entry_date: Date,
    #[serde(serialize_with = "as_text")]
    pub posted_at: Timestamp,
    pub days: i32,
    pub status: LateStatus,
    pub description: String,
    pub reference: Option<String>,
    pub posted_by_user_id: i64,
    pub posted_by_impersonator_id: Option<i64>,
    pub review: Option<LateRecordingReview>,
}
/// Bounds of [`Ledger::list_late_recordings`](crate::Ledger::list_late_recordings); `Default` lists the first 100
/// of both statuses, reviewed or not.
#[derive(Clone, Debug, Default)]
pub struct LateRecordingQuery {
    pub status: Option<LateStatus>,
    pub reviewed: Option<bool>,
    /// 1 to 500, 100 when absent.
    pub limit: Option<u32>,
    /// The last `entry_number` of the previous page.
    pub after: Option<i64>,
}
