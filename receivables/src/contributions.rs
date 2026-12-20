//! Bilimbi Receivables.Contributions, capability keys verbatim.
use crate::MODULE;
use bilibi_audit::{SensitiveFields, SENSITIVE_FIELDS};
use bilibi_authz::{CapabilityDefinition as C, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_module_registry::{Contribution, Provenance};

pub const VIEW: &str = "finance.receivables.view";
pub const MANAGE_SETUP: &str = "finance.receivables.setup.manage";
pub const MANAGE_CUSTOMERS: &str = "finance.receivables.customers.manage";
pub const MANAGE_DOCUMENTS: &str = "finance.receivables.documents.manage";
pub const ISSUE: &str = "finance.receivables.documents.issue";
pub const POST_PAYMENTS: &str = "finance.receivables.payments.post";
pub const SUBMIT_WRITE_OFFS: &str = "finance.receivables.write-offs.submit";
pub const APPROVE_WRITE_OFFS: &str = "finance.receivables.write-offs.approve";
/// The workflow-only sales role: a person who prepares customers and draft
/// invoices without ledger access. It narrows what the person may do; it does
/// not hide any record from them (see `ledger/appointed-auditor-and-sales-access.md`).
pub const SALES_WORKFLOW: &str = "sales_workflow";
pub const CAPABILITIES: [&str; 8] = [
    VIEW,
    MANAGE_SETUP,
    MANAGE_CUSTOMERS,
    MANAGE_DOCUMENTS,
    ISSUE,
    POST_PAYMENTS,
    SUBMIT_WRITE_OFFS,
    APPROVE_WRITE_OFFS,
];

inventory::submit! { Contribution::new(VOCABULARY, MODULE, Provenance { module: MODULE, source: file!(), line: line!() }, &VocabularyContribution {
    domains: &["finance"], verbs: &["issue", "record-failure"],
    capabilities: &[C::company(VIEW), C::tenant(crate::mail::MONITOR_CAPABILITY), C::tenant(crate::commerce_invoice::RECORD_FAILURE), C::tenant(MANAGE_SETUP), C::company(MANAGE_CUSTOMERS), C::company(MANAGE_DOCUMENTS), C::tenant(ISSUE), C::tenant(POST_PAYMENTS), C::tenant(SUBMIT_WRITE_OFFS), C::tenant(APPROVE_WRITE_OFFS)],
    roles: &[RoleDefinition::staff(&CAPABILITIES), RoleDefinition { code: "tenant_owner", name: "Tenant Owner", description: "Contributed system role; reconciled explicitly", grant_all: false, capabilities: &CAPABILITIES },
        RoleDefinition { code: "appointed_auditor", name: "Appointed auditor", description: "Read-only access to one company's ledger, reports and source evidence for a named audit engagement.", grant_all: false, capabilities: &[VIEW] },
        RoleDefinition { code: SALES_WORKFLOW, name: "Sales workflow", description: "Customers and draft invoices only: no ledger, reports, receipts, issuing, payables or payroll. A workflow boundary, not strict data segregation.", grant_all: false, capabilities: &[VIEW, MANAGE_CUSTOMERS, MANAGE_DOCUMENTS] }],
    system_principals: &[bilibi_authz::SystemPrincipalDefinition {name:crate::orders::PRINCIPAL,capabilities:&[MANAGE_DOCUMENTS,MANAGE_CUSTOMERS,ISSUE,bilibi_finance_ledger::VIEW,bilibi_finance_ledger::POST_ENTRIES,bilibi_company::VIEW,bilibi_company::UPDATE,"admin.person.view","admin.address.view"]}, bilibi_authz::SystemPrincipalDefinition {name:crate::mail::PRINCIPAL,capabilities:&[MANAGE_DOCUMENTS,VIEW]}, bilibi_authz::SystemPrincipalDefinition {name:crate::mail::MONITOR,capabilities:&[crate::mail::MONITOR_CAPABILITY]}, bilibi_authz::SystemPrincipalDefinition {name:crate::commerce_invoice::FAILURE_PRINCIPAL,capabilities:&[crate::commerce_invoice::RECORD_FAILURE]}],
}) }
// Drafts from Commerce need documents, customers, company view for the
// customer relationship read, and company update: the first invoice for a
// party assigns the Core customer relationship, which customers.manage does
// not cover. Person view reads the party it links. Issue, ledger posting and
// the other declared keys stay off until a tenant administrator allows them.
// A denying grant still wins.
inventory::submit! { Contribution::new(bilibi_authz::STANDING_GRANTS, crate::orders::PRINCIPAL, Provenance { module: MODULE, source: file!(), line: line!() }, &bilibi_authz::StandingGrant { principal: crate::orders::PRINCIPAL, capabilities: &[MANAGE_DOCUMENTS, MANAGE_CUSTOMERS, bilibi_company::VIEW, bilibi_company::UPDATE, "admin.person.view"] }) }

// Customer audit rows from before the Core party link can still hold these fields.
inventory::submit! {
    Contribution::new(
        SENSITIVE_FIELDS,
        "finance/receivables.customer",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &SensitiveFields {
            kind: "finance.receivables.customer",
            fields: &["tax_identifier", "registration_identifier"],
        },
    )
}

// The print snapshot also holds the seller's tax IDs and bank details.
inventory::submit! {
    Contribution::new(
        SENSITIVE_FIELDS,
        "finance/receivables.document",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &SensitiveFields {
            kind: "finance.receivables.document",
            fields: &["party_tax_identifier", "party_registration_identifier", "print_facts"],
        },
    )
}

// The invoice layout can contain bank details and tax or registration numbers.
inventory::submit! {
    Contribution::new(
        SENSITIVE_FIELDS,
        "finance/receivables.setup",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &SensitiveFields {
            kind: "finance.receivables.setup",
            fields: &["invoice_layout"],
        },
    )
}

// Older opening items can contain the customer record from before the Core party link.
inventory::submit! {
    Contribution::new(
        SENSITIVE_FIELDS,
        "finance/receivables.opening_item",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &SensitiveFields {
            kind: "finance.receivables.opening_item",
            fields: &["source_facts"],
        },
    )
}

// The settlement review includes copies of the customer documents.
inventory::submit! {
    Contribution::new(
        SENSITIVE_FIELDS,
        "finance/receivables.settlement",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &SensitiveFields {
            kind: "finance.receivables.settlement",
            fields: &["review"],
        },
    )
}
