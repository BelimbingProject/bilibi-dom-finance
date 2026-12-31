//! The records of separation of duties and its approval exceptions.
use super::as_text;
use jiff::Timestamp;
use serde::Serialize;

/// One change of the company's separation of duties.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DutySeparationChange {
    pub id: i64,
    pub change_number: i64,
    pub required: bool,
    /// People a payment takes where separation is required: 2 or 3.
    pub people: i16,
    pub reason: Option<String>,
    pub changed_by_user_id: i64,
    pub changed_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub changed_at: Timestamp,
}
/// The company's separation of duties: the setting and its latest change. No
/// change means a second person must approve.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DutySeparation {
    pub required: bool,
    /// People a payment takes while `required`: 2, so whoever recorded what it
    /// pays cannot release it, or 3, so neither can whoever approved it.
    pub people: i16,
    pub change: Option<DutySeparationChange>,
}
/// Someone whose work an approval approves: an account and, when they acted
/// as it through impersonation, the operator who did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Preparer {
    pub user_id: i64,
    pub impersonator_id: Option<i64>,
}
/// What [`Ledger::check_approval`](crate::Ledger::check_approval) decides: `source` (the approving module's
/// descriptor id, such as `finance/payables`), `action` and `subject_type`
/// (lower-case codes), `subject_id`, `subject` (a label a reviewer reads, kept
/// to 200 characters), `prepared_by` (everyone whose work is approved) and,
/// for an approval that overrides a control, `override_reason`: the
/// approver's reason, which records the override whoever approves.
#[derive(Clone, Debug)]
pub struct Approval {
    pub source: String,
    pub action: String,
    pub subject_type: String,
    pub subject_id: i64,
    pub subject: String,
    pub prepared_by: Vec<Preparer>,
    pub override_reason: Option<String>,
}
/// An independent reviewer's reading of an approval exception.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ApprovalExceptionReview {
    pub note: Option<String>,
    pub reviewed_by_user_id: i64,
    pub reviewed_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub reviewed_at: Timestamp,
}
/// An approval an independent reviewer should read: a same-person approval
/// while separation is off (naming the change that turned it off) or an
/// override of a control. `overrides` is Bilimbi's `override`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ApprovalException {
    pub id: i64,
    pub exception_number: i64,
    pub source: String,
    pub action: String,
    pub subject_type: String,
    pub subject_id: i64,
    pub subject: String,
    pub same_person: bool,
    #[serde(rename = "override")]
    pub overrides: bool,
    pub prepared_by_user_id: Option<i64>,
    pub prepared_by_impersonator_id: Option<i64>,
    pub approved_by_user_id: i64,
    pub approved_by_impersonator_id: Option<i64>,
    pub reason: String,
    pub separation_change_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub recorded_at: Timestamp,
    pub review: Option<ApprovalExceptionReview>,
}
/// Bounds of [`Ledger::list_approval_exceptions`](crate::Ledger::list_approval_exceptions); `Default` lists the first
/// 100, reviewed or not.
#[derive(Clone, Debug, Default)]
pub struct ApprovalExceptionQuery {
    /// Recorded at or after this instant.
    pub recorded_from: Option<Timestamp>,
    /// Recorded before this instant, so a period's bounds in any time zone
    /// select it exactly.
    pub recorded_before: Option<Timestamp>,
    pub reviewed: Option<bool>,
    /// 1 to 500, 100 when absent.
    pub limit: Option<u32>,
    /// The last `exception_number` of the previous page.
    pub after: Option<i64>,
}
