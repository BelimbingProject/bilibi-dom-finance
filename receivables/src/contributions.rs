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
/// Customers and draft documents, for Sales workflow and the built-in Sales role.
const SALES: [&str; 3] = [VIEW, MANAGE_CUSTOMERS, MANAGE_DOCUMENTS];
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
    roles: &[RoleDefinition::extension("finance", &CAPABILITIES),
        // Issuing an invoice freezes the parties’ billing addresses.
        RoleDefinition::extension("finance", &["admin.address.view"]),
        // The built-in Sales role adds and edits customers; here it also makes
        // them Finance customers and prepares drafts. Sales workflow can be
        // limited to one company, which a role holding the tenant-wide
        // customer permission cannot, so it does not carry that permission.
        RoleDefinition::extension(bilibi_company::SALES_ROLE, &SALES),
        RoleDefinition { code: "tenant_owner", name: "Tenant Owner", description: "Contributed system role; reconciled explicitly", grant_all: false, capabilities: &CAPABILITIES },
        RoleDefinition { code: "appointed_auditor", name: "Appointed auditor", description: "Read-only access to one company's ledger, reports and source evidence for a named audit engagement.", grant_all: false, capabilities: &[VIEW] },
        RoleDefinition { code: SALES_WORKFLOW, name: "Sales workflow", description: "Customers and draft invoices only. It does not hide other data.", grant_all: false, capabilities: &SALES }],
    system_principals: &[bilibi_authz::SystemPrincipalDefinition {name:crate::orders::PRINCIPAL,capabilities:&[MANAGE_DOCUMENTS,MANAGE_CUSTOMERS,ISSUE,POST_PAYMENTS,bilibi_finance_ledger::VIEW,bilibi_finance_ledger::POST_ENTRIES,bilibi_company::VIEW,bilibi_company::UPDATE,"admin.person.view","admin.address.view"]}, bilibi_authz::SystemPrincipalDefinition {name:crate::mail::PRINCIPAL,capabilities:&[MANAGE_DOCUMENTS,VIEW]}, bilibi_authz::SystemPrincipalDefinition {name:crate::mail::MONITOR,capabilities:&[crate::mail::MONITOR_CAPABILITY]}, bilibi_authz::SystemPrincipalDefinition {name:crate::commerce_invoice::FAILURE_PRINCIPAL,capabilities:&[crate::commerce_invoice::RECORD_FAILURE]}],
}) }
// Only the two sales jobs are ordinary for account maintenance: they hold
// customers and draft documents, never issuing, payments or write-offs. The
// Finance extensions in the entry above stay unmarked, so Finance stays protected.
inventory::submit! { Contribution::new(bilibi_authz::ORDINARY_JOBS, MODULE, Provenance { module: MODULE, source: file!(), line: line!() },
    &bilibi_authz::OrdinaryJobs(&[bilibi_company::SALES_ROLE, SALES_WORKFLOW]),
) }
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

// The print snapshot and the invoice layout are not sensitive fields: their
// letterhead bank text shows in History, with the seller's tax numbers.
inventory::submit! {
    Contribution::new(
        SENSITIVE_FIELDS,
        "finance/receivables.document",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &SensitiveFields {
            kind: "finance.receivables.document",
            fields: &["party_tax_identifier", "party_registration_identifier"],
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
