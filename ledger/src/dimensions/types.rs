//! Public record, input, and change types for analytical dimensions, dimension
//! values, and account requirement rules.
use crate::{as_text, AccountType};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// Default priority assigned to a dimension rule when omitted.
pub const DEFAULT_RULE_PRIORITY: i32 = 100;

/// One company-configured analytical dimension (for example `cost_center`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Dimension {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub created_at: Timestamp,
    #[serde(serialize_with = "as_text")]
    pub updated_at: Timestamp,
}

/// Summary row for listing dimensions with active/total value and rule counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DimensionSummary {
    #[serde(flatten)]
    pub dimension: Dimension,
    pub value_count: i64,
    pub active_value_count: i64,
    pub rule_count: i64,
}

/// Input for [`crate::Ledger::create_dimension`].
#[derive(Clone, Debug)]
pub struct NewDimension {
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
}
impl NewDimension {
    pub fn new(code: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            name: name.into(),
            description: None,
            is_active: true,
        }
    }
    pub fn described(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// Input for [`crate::Ledger::update_dimension`]. Code never changes.
#[derive(Clone, Debug, Default)]
pub struct DimensionChange {
    pub name: Option<String>,
    pub description: Option<Option<String>>,
    pub is_active: Option<bool>,
}

/// A dimension value stored on a journal line or a posted entry line.
///
/// Codes and names are the catalog's current labels. The stored link is the
/// two identifiers; a reversal copies those identifiers and does not re-check
/// whether the value is still active.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineDimensionAssignment {
    pub dimension_id: i64,
    pub value_id: i64,
    pub dimension_code: String,
    pub dimension_name: String,
    pub value_code: String,
    pub value_name: String,
}

/// One value belonging to an analytical dimension (for example `CC-100`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DimensionValue {
    pub id: i64,
    pub dimension_id: i64,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub created_at: Timestamp,
    #[serde(serialize_with = "as_text")]
    pub updated_at: Timestamp,
}

/// Input for [`crate::Ledger::create_dimension_value`].
#[derive(Clone, Debug)]
pub struct NewDimensionValue {
    pub dimension_id: i64,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
}
impl NewDimensionValue {
    pub fn new(dimension_id: i64, code: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            dimension_id,
            code: code.into(),
            name: name.into(),
            description: None,
            is_active: true,
        }
    }
    pub fn described(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// Input for [`crate::Ledger::update_dimension_value`]. Code never changes.
#[derive(Clone, Debug, Default)]
pub struct DimensionValueChange {
    pub name: Option<String>,
    pub description: Option<Option<String>>,
    pub is_active: Option<bool>,
}

/// Configured requirement level (`required`, `optional`, or `forbidden`) in a
/// dimension rule. Posting checks the active rules when a line is recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DimensionRequirement {
    Required,
    Optional,
    Forbidden,
}
impl DimensionRequirement {
    pub const ALL: [Self; 3] = [Self::Required, Self::Optional, Self::Forbidden];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Optional => "optional",
            Self::Forbidden => "forbidden",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == value.trim())
    }
}

/// Which accounts a dimension rule matches: one account type or an inclusive
/// account code range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "target_kind", rename_all = "snake_case")]
pub enum DimensionRuleTarget {
    AccountKind {
        account_kind: AccountType,
    },
    AccountCodeRange {
        account_code_from: String,
        account_code_to: String,
    },
}

/// One account-range or account-kind requirement rule for a dimension.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DimensionRule {
    pub id: i64,
    pub dimension_id: i64,
    pub dimension_code: String,
    pub dimension_name: String,
    pub account_kind: Option<AccountType>,
    pub account_code_from: Option<String>,
    pub account_code_to: Option<String>,
    pub requirement: DimensionRequirement,
    pub priority: i32,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub created_at: Timestamp,
    #[serde(serialize_with = "as_text")]
    pub updated_at: Timestamp,
}
impl DimensionRule {
    pub fn target(&self) -> DimensionRuleTarget {
        if let Some(account_kind) = self.account_kind {
            DimensionRuleTarget::AccountKind { account_kind }
        } else {
            DimensionRuleTarget::AccountCodeRange {
                account_code_from: self.account_code_from.clone().unwrap_or_default(),
                account_code_to: self.account_code_to.clone().unwrap_or_default(),
            }
        }
    }
}

/// Input for [`crate::Ledger::create_dimension_rule`].
#[derive(Clone, Debug)]
pub struct NewDimensionRule {
    pub dimension_id: i64,
    pub target: DimensionRuleTarget,
    pub requirement: DimensionRequirement,
    pub priority: i32,
}
impl NewDimensionRule {
    pub fn for_account_kind(
        dimension_id: i64,
        account_kind: AccountType,
        requirement: DimensionRequirement,
    ) -> Self {
        Self {
            dimension_id,
            target: DimensionRuleTarget::AccountKind { account_kind },
            requirement,
            priority: DEFAULT_RULE_PRIORITY,
        }
    }

    pub fn for_code_range(
        dimension_id: i64,
        from: impl Into<String>,
        to: impl Into<String>,
        requirement: DimensionRequirement,
    ) -> Self {
        Self {
            dimension_id,
            target: DimensionRuleTarget::AccountCodeRange {
                account_code_from: from.into(),
                account_code_to: to.into(),
            },
            requirement,
            priority: DEFAULT_RULE_PRIORITY,
        }
    }

    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }
}

/// Input for [`crate::Ledger::update_dimension_rule`]. Dimension never changes.
#[derive(Clone, Debug, Default)]
pub struct DimensionRuleChange {
    pub target: Option<DimensionRuleTarget>,
    pub requirement: Option<DimensionRequirement>,
    pub priority: Option<i32>,
}
