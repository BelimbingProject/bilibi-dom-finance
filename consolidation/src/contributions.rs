//! Capabilities for consolidation groups. The records belong to the tenant, so
//! both keys are tenant capabilities: a person with a role but no desk can
//! still keep the group.
use crate::MODULE;
use bilibi_authz::{CapabilityDefinition as C, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_module_registry::{Contribution, Provenance};

pub const VIEW: &str = "finance.consolidation.view";
pub const MANAGE: &str = "finance.consolidation.manage";
pub const CAPABILITIES: [&str; 2] = [VIEW, MANAGE];

inventory::submit! { Contribution::new(VOCABULARY, MODULE, Provenance { module: MODULE, source: file!(), line: line!() }, &VocabularyContribution {
    domains: &[],
    verbs: &[],
    capabilities: &[C::tenant(VIEW), C::tenant(MANAGE)],
    roles: &[
        RoleDefinition::staff(&CAPABILITIES),
        RoleDefinition { code: "tenant_owner", name: "Tenant Owner", description: "Contributed system role; reconciled explicitly", grant_all: false, capabilities: &CAPABILITIES },
    ],
    system_principals: &[],
}) }
