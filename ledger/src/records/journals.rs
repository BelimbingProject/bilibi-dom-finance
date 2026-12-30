//! The records of manual journals.
use super::as_text;
use crate::EntryLine;
use jiff::civil::Date;
use jiff::Timestamp;
use serde::Serialize;

/// The statuses a journal moves through: submitted until its one decision.
/// `Withdrawn` is the submitter taking it back before anyone decided it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JournalStatus {
    Submitted,
    Approved,
    Posted,
    Rejected,
    Withdrawn,
}
impl JournalStatus {
    pub const ALL: [JournalStatus; 5] = [
        Self::Submitted,
        Self::Approved,
        Self::Posted,
        Self::Rejected,
        Self::Withdrawn,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Submitted => "submitted",
            Self::Approved => "approved",
            Self::Posted => "posted",
            Self::Rejected => "rejected",
            Self::Withdrawn => "withdrawn",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}
/// A journal's decision: who approved, rejected or withdrew it and when, any `reason`,
/// and the `entry_id` an approval posted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct JournalDecision {
    pub event: JournalStatus,
    pub reason: Option<String>,
    pub entry_id: Option<i64>,
    pub actor_user_id: i64,
    pub actor_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub occurred_at: Timestamp,
}
/// A manual journal with its lines; the number and time are the database's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Journal {
    pub id: i64,
    pub journal_number: i64,
    #[serde(serialize_with = "as_text")]
    pub entry_date: Date,
    pub description: String,
    pub reference: Option<String>,
    pub currency_code: String,
    pub submitted_by_user_id: i64,
    pub submitted_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub submitted_at: Timestamp,
    pub status: JournalStatus,
    pub decision: Option<JournalDecision>,
    /// The withdrawn journal this one corrects, when it was submitted as its replacement.
    pub replaces_journal_id: Option<i64>,
    /// The journal that corrects this one once it is withdrawn and replaced.
    pub replaced_by_journal_id: Option<i64>,
    /// The number of the journal `replaces_journal_id` names.
    pub replaces_journal_number: Option<i64>,
    /// The number of the journal `replaced_by_journal_id` names.
    pub replaced_by_journal_number: Option<i64>,
    pub lines: Vec<EntryLine>,
}
/// Bounds of [`Ledger::list_journals`](crate::Ledger::list_journals); `Default` lists the first 100 of
/// every status.
#[derive(Clone, Debug, Default)]
pub struct JournalQuery {
    pub status: Option<JournalStatus>,
    /// 1 to 500, 100 when absent.
    pub limit: Option<u32>,
    /// The last `journal_number` of the previous page.
    pub after: Option<i64>,
}
