use super::*;

/// `open`, `finalised` or `discarded`, from the return's events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReturnStatus {
    Open,
    Finalised,
    Discarded,
}
impl ReturnStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Finalised => "finalised",
            Self::Discarded => "discarded",
        }
    }
}

/// One event of a return: `opened`, `finalised` (with the numbers its
/// figures were read at, the currency and the tax payable) or `discarded`
/// (with its reason).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ReturnEvent {
    pub id: i64,
    pub event_number: i64,
    pub action: String,
    pub reason: Option<String>,
    pub version: Option<i64>,
    pub through_entry_number: Option<i64>,
    pub through_mapping_number: Option<i64>,
    pub through_adjustment_number: Option<i64>,
    pub currency_code: Option<String>,
    pub minor_units: Option<u8>,
    pub tax_payable: Option<Decimal>,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    pub recorded_at: String,
}

/// A return's own fields, `status`, `version` (once finalised: 1 for the
/// period's first, then each amendment's), the tax payable and currency it
/// was finalised with, the finalised return that amends it, and its events.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TaxReturn {
    pub id: i64,
    pub return_number: i64,
    pub tax_type: TaxType,
    pub registration_id: i64,
    #[serde(serialize_with = "as_text")]
    pub period_start: Date,
    #[serde(serialize_with = "as_text")]
    pub period_end: Date,
    #[serde(serialize_with = "as_text")]
    pub due_date: Date,
    pub amends_return_id: Option<i64>,
    pub reason: Option<String>,
    pub opened_by_user_id: i64,
    pub opened_by_impersonator_id: Option<i64>,
    pub opened_at: String,
    pub status: ReturnStatus,
    pub version: Option<i64>,
    pub tax_payable: Option<Decimal>,
    pub currency_code: Option<String>,
    pub minor_units: Option<u8>,
    pub superseded_by_return_id: Option<i64>,
    pub events: Vec<ReturnEvent>,
}

pub(super) fn as_text<S: serde::Serializer>(
    date: &Date,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    s.collect_str(date)
}

/// One adjustment row as recorded: `added` to a box (a value and a tax, a
/// column the box does not take zero), or `withdrawn` with its reason as the
/// description. An amendment's copy names the adjustment it copies.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Adjustment {
    pub id: i64,
    pub adjustment_number: i64,
    pub return_id: i64,
    pub action: String,
    pub withdraws_adjustment_id: Option<i64>,
    pub copied_from_adjustment_id: Option<i64>,
    #[serde(rename = "box")]
    pub box_key: Option<String>,
    pub taxable_amount: Option<Decimal>,
    pub tax_amount: Option<Decimal>,
    pub description: String,
    pub reference: Option<String>,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    pub recorded_at: String,
}

/// An adjustment added to a return as its page lists it: `standing` until a
/// `withdrawal` names it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ReturnAdjustment {
    pub id: i64,
    pub adjustment_number: i64,
    #[serde(rename = "box")]
    pub box_key: String,
    pub taxable_amount: Decimal,
    pub tax_amount: Decimal,
    pub description: String,
    pub reference: Option<String>,
    pub copied_from_adjustment_id: Option<i64>,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    pub recorded_at: String,
    pub standing: bool,
    pub withdrawal: Option<Withdrawal>,
}

/// The row that withdrew an adjustment, its reason as `description`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Withdrawal {
    pub id: i64,
    pub adjustment_number: i64,
    pub description: String,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    pub recorded_at: String,
}

/// What adds an adjustment: a `box_key` the form lets a preparer adjust,
/// `taxable_amount` and `tax_amount` as written (signed, in the book's
/// minor units; a column the box does not take left out or zero), a
/// `description` and an optional `reference`.
#[derive(Clone, Debug, Default)]
pub struct AdjustmentInput {
    pub box_key: String,
    pub taxable_amount: Option<String>,
    pub tax_amount: Option<String>,
    pub description: Option<String>,
    pub reference: Option<String>,
}

/// One box whose figures differ between two readings: the box now and the
/// change (`None` where the box takes no such column).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BoxChange {
    pub key: &'static str,
    pub item: &'static str,
    pub label: &'static str,
    pub taxable_amount: Option<Decimal>,
    pub tax_amount: Option<Decimal>,
    pub taxable_change: Option<Decimal>,
    pub tax_change: Option<Decimal>,
}

/// What the documents dated in a finalised return's period show now, under
/// the same mappings and adjustments: each box that differs.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PostedSince {
    pub through_entry_number: i64,
    pub boxes: Vec<BoxChange>,
}

/// The finalised return an amendment amends, and each box that changed.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Amends {
    pub return_id: i64,
    pub return_number: i64,
    pub version: Option<i64>,
    pub tax_payable: Decimal,
    pub boxes: Vec<BoxChange>,
}

/// One return with its registration version, adjustments, filing records (its
/// own and those of the versions it amends, newest first) and figures: an
/// open one's read now, a finalised one's as stored, a discarded one's none.
/// A finalised return also shows `posted_since` (`None` when the actor may
/// not read the documents) and an amendment the return it `amends`.
#[derive(Clone, Debug, PartialEq)]
pub struct ReturnReport {
    pub tax_return: TaxReturn,
    pub registration: Option<Registration>,
    pub registration_number: Option<String>,
    pub adjustments: Vec<ReturnAdjustment>,
    pub filings: Vec<Filing>,
    pub period_ended: bool,
    pub figures: Option<Figures>,
    pub posted_since: Option<PostedSince>,
    pub amends: Option<Amends>,
}

/// A finalised return's figures read again from the live records at the
/// numbers it recorded, and whether every box, source row and account
/// figure equals its snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct Reproduction {
    pub figures: Figures,
    pub reproduced: bool,
}

/// A return with its events and adjustment rows, as stored.
pub(crate) struct Loaded {
    pub tax_return: TaxReturn,
    pub adjustments: Vec<Adjustment>,
}
impl Loaded {
    pub(super) fn status(&self) -> ReturnStatus {
        self.tax_return.status
    }
    pub(super) fn finalised(&self) -> Option<&ReturnEvent> {
        self.tax_return
            .events
            .iter()
            .find(|e| e.action == "finalised")
    }
    pub(super) fn period(&self) -> Period {
        Period {
            tax_type: self.tax_return.tax_type,
            period_start: self.tax_return.period_start,
            period_end: self.tax_return.period_end,
        }
    }
    /// Adjustments added and not withdrawn, both numbered through `through`.
    pub fn standing(&self, through: i64) -> Vec<&Adjustment> {
        let withdrawn: HashSet<i64> = self
            .adjustments
            .iter()
            .filter(|a| a.action == "withdrawn" && a.adjustment_number <= through)
            .filter_map(|a| a.withdraws_adjustment_id)
            .collect();
        self.adjustments
            .iter()
            .filter(|a| {
                a.action == "added" && a.adjustment_number <= through && !withdrawn.contains(&a.id)
            })
            .collect()
    }
    /// `Ok` while open: a finalised or discarded return is refused.
    pub(super) fn open(&self) -> Result<()> {
        match self.status() {
            ReturnStatus::Open => Ok(()),
            ReturnStatus::Finalised => Err(SstError::ReturnFinalised),
            ReturnStatus::Discarded => Err(SstError::ReturnDiscarded),
        }
    }
    pub(super) fn period_ended(&self, today: Date) -> bool {
        today > self.tax_return.period_end
    }
}
