//! Bilimbi.Finance.Payables.Contributions (routes and menu live in `web`).
use crate::MODULE;
use bilibi_audit::{Redaction, SensitiveFields, REDACTIONS, SENSITIVE_FIELDS};
use bilibi_authz::{CapabilityDefinition as C, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_module_registry::{Contribution, Provenance};
pub const VIEW: &str = "finance.payables.view";
pub const MANAGE_SETTINGS: &str = "finance.payables.settings.manage";
pub const CREATE_DOCUMENTS: &str = "finance.payables.documents.create";
pub const APPROVE_DOCUMENTS: &str = "finance.payables.documents.approve";
pub const POST_DOCUMENTS: &str = "finance.payables.documents.post";
pub const SUBMIT_PAYMENTS: &str = "finance.payables.payments.submit";
pub const POST_PAYMENTS: &str = "finance.payables.payments.post";
pub const APPROVE_MATCH: &str = "finance.payables.match.approve";
pub const CAPABILITIES: [&str; 8] = [
    VIEW,
    MANAGE_SETTINGS,
    CREATE_DOCUMENTS,
    APPROVE_DOCUMENTS,
    POST_DOCUMENTS,
    SUBMIT_PAYMENTS,
    POST_PAYMENTS,
    APPROVE_MATCH,
];
inventory::submit! { Contribution::new(VOCABULARY,MODULE,Provenance {module:MODULE,source:file!(),line:line!()},&VocabularyContribution {
    domains:&[],verbs:&[],
    capabilities:&[C::company(VIEW),C::tenant(MANAGE_SETTINGS),C::tenant(CREATE_DOCUMENTS),C::tenant(APPROVE_DOCUMENTS),C::tenant(POST_DOCUMENTS),C::tenant("finance.payables.payments.submit"),C::tenant("finance.payables.payments.post"),C::tenant(APPROVE_MATCH)],
    roles:&[RoleDefinition::staff(&CAPABILITIES),RoleDefinition {code:"tenant_owner",name:"Tenant Owner",description:"Contributed system role; reconciled explicitly",grant_all:false,capabilities:&CAPABILITIES},
        RoleDefinition { code: "appointed_auditor", name: "Appointed auditor", description: "Read-only access to one company's ledger, reports and source evidence for a named audit engagement.", grant_all: false, capabilities: &[VIEW] }],system_principals:&[],
}) }

// A supplier's bank account number is sensitive: every captured vendor record
// hides it, whoever made the change. The write itself is
// `Payables::update_vendor_bank_details`.
inventory::submit! { Contribution::new(REDACTIONS, "finance/payables.vendor-bank", Provenance { module: MODULE, source: file!(), line: line!() }, &Redaction { kind: "finance.payables.vendor", fields: &["bank_account_number"] }) }

// Keep the supplier bank number's existing capture redaction as well.
inventory::submit! {
    Contribution::new(
        SENSITIVE_FIELDS,
        "finance/payables.vendor",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &SensitiveFields {
            kind: "finance.payables.vendor",
            fields: &["bank_account_number", "national_id", "payee_id"],
        },
    )
}

inventory::submit! {
    Contribution::new(
        SENSITIVE_FIELDS,
        "finance/payables.bank_account",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &SensitiveFields {
            kind: "finance.payables.bank_account",
            fields: &["bank_account_number", "payer_id"],
        },
    )
}

inventory::submit! {
    Contribution::new(
        SENSITIVE_FIELDS,
        "finance/payables.document",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &SensitiveFields {
            kind: "finance.payables.document",
            fields: &["party_tax_id", "party_registration_id"],
        },
    )
}

// Opening payables keep the supplier's tax and registration identifiers.
inventory::submit! {
    Contribution::new(
        SENSITIVE_FIELDS,
        "finance/payables.opening_item",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &SensitiveFields {
            kind: "finance.payables.opening_item",
            fields: &["source_facts"],
        },
    )
}

// The settlement review includes copies of the supplier documents.
inventory::submit! {
    Contribution::new(
        SENSITIVE_FIELDS,
        "finance/payables.settlement",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &SensitiveFields {
            kind: "finance.payables.settlement",
            fields: &["review"],
        },
    )
}
