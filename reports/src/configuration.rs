//! The module's settings (Bilimbi `Bilimbi.Finance.Reports.Contributions`,
//! `settings`): `finance.reports.sections` and
//! `finance.reports.cash_flow_classifications`, at tenant or company scope.
//! Stored headings, account codes and cash flow classifications are the
//! company's data.
use crate::contributions::provenance;
use crate::{cash_flow, comparatives, layout, ratios, MODULE};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_settings::{Definition, ScopeKind, Setting, Validator, ValueType, DEFINITIONS};
use serde_json::Value;

/// The setting that holds a company's report sections.
pub const SECTIONS: &str = "finance.reports.sections";
/// The setting that holds a company's cash flow account classifications.
pub const CASH_FLOW_CLASSIFICATIONS: &str = "finance.reports.cash_flow_classifications";
/// The setting that holds a company's saved comparative column layouts.
pub const COMPARATIVE_LAYOUTS: &str = "finance.reports.comparative_layouts";
/// The setting that holds a company's ratio rows.
pub const RATIO_ROWS: &str = "finance.reports.ratio_rows";
/// The setting that holds a company's dated share counts.
pub const SHARE_COUNTS: &str = "finance.reports.share_counts";

inventory::submit! { Contribution::new(DEFINITIONS, SECTIONS, provenance!(), &Setting::Definition(Definition {
    value_type: ValueType::Array, scopes: &[ScopeKind::Tenant, ScopeKind::Company],
    default: || Value::Array(Vec::new()),
    nullable: false, encrypted: false, minimum: None, maximum: None,
    validator: Some(Validator {
        accepts: layout::valid,
        message: "must be a list of sections, each with only a report, a name and account codes",
    }),
    // The company form calls the same reviewed contract as agents.
    editor: None,
})) }

inventory::submit! { Contribution::new(DEFINITIONS, CASH_FLOW_CLASSIFICATIONS, provenance!(), &Setting::Definition(Definition {
    value_type: ValueType::Array, scopes: &[ScopeKind::Tenant, ScopeKind::Company],
    default: || Value::Array(Vec::new()),
    nullable: false, encrypted: false, minimum: None, maximum: None,
    validator: Some(Validator {
        accepts: cash_flow::valid_classifications,
        message: "must be a list of unique account classifications, each with only an account code and a classification",
    }),
    // The company form calls the same reviewed contract as agents.
    editor: None,
})) }

inventory::submit! { Contribution::new(DEFINITIONS, COMPARATIVE_LAYOUTS, provenance!(), &Setting::Definition(Definition {
    value_type: ValueType::Array, scopes: &[ScopeKind::Tenant, ScopeKind::Company],
    default: || Value::Array(Vec::new()),
    nullable: false, encrypted: false, minimum: None, maximum: None,
    validator: Some(Validator {
        accepts: comparatives::valid_layouts,
        message: "must be a list of named column layouts, each for a report with valid columns",
    }),
    editor: None,
})) }

inventory::submit! { Contribution::new(DEFINITIONS, RATIO_ROWS, provenance!(), &Setting::Definition(Definition {
    value_type: ValueType::Array, scopes: &[ScopeKind::Tenant, ScopeKind::Company],
    default: || Value::Array(Vec::new()),
    nullable: false, encrypted: false, minimum: None, maximum: None,
    validator: Some(Validator {
        accepts: ratios::valid_rows,
        message: "must be a list of named ratio rows, each with a report, a format and two formulas",
    }),
    // The company form calls the same reviewed contract as agents.
    editor: None,
})) }

inventory::submit! { Contribution::new(DEFINITIONS, SHARE_COUNTS, provenance!(), &Setting::Definition(Definition {
    value_type: ValueType::Array, scopes: &[ScopeKind::Tenant, ScopeKind::Company],
    default: || Value::Array(Vec::new()),
    nullable: false, encrypted: false, minimum: None, maximum: None,
    validator: Some(Validator {
        accepts: ratios::valid_share_counts,
        message: "must be a list of dated share counts, each above zero",
    }),
    // The company form calls the same reviewed contract as agents.
    editor: None,
})) }
