//! Capabilities for unrealized foreign-currency revaluation.
use crate::MODULE;
use bilibi_authz::{CapabilityDefinition as C, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_module_registry::{Contribution, Provenance};

pub const VIEW: &str = "finance.revaluation.view";
pub const POST: &str = "finance.revaluation.post";
pub const MANAGE_SETTINGS: &str = "finance.revaluation.settings.manage";
pub const CAPABILITIES: [&str; 3] = [VIEW, POST, MANAGE_SETTINGS];

inventory::submit! { Contribution::new(VOCABULARY, MODULE, Provenance { module: MODULE, source: file!(), line: line!() }, &VocabularyContribution {
    domains: &[],
    verbs: &[],
    capabilities: &[C::company(VIEW), C::company(POST), C::company(MANAGE_SETTINGS)],
    roles: &[
        RoleDefinition::extension("finance", &CAPABILITIES),
        RoleDefinition { code: "tenant_owner", name: "Tenant Owner", description: "Contributed system role; reconciled explicitly", grant_all: false, capabilities: &CAPABILITIES },
        RoleDefinition { code: "appointed_auditor", name: "Appointed auditor", description: "Read-only access to one company's ledger, reports and source evidence for a named audit engagement.", grant_all: false, capabilities: &[VIEW] },
    ],
    system_principals: &[],
}) }
