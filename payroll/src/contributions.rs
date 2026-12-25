//! Mirrors Bilimbi Payroll.Contributions and priv/web_routes.exs.
use crate::MODULE;
use bilibi_authz::{
    CapabilityDefinition as C, EngagementRole, RoleDefinition, VocabularyContribution,
    ENGAGEMENT_ROLES, VOCABULARY,
};
use bilibi_module_registry::{Contribution, Provenance};
pub const VIEW: &str = "finance.payroll.view";
pub const MANAGE_SETTINGS: &str = "finance.payroll.settings.manage";
pub const POST_POSTINGS: &str = "finance.payroll.postings.post";
/// Extra, separately granted evidence role: the appointed auditor role alone never
/// reads Payroll (person-level pay and identity detail).
pub const APPOINTED_AUDITOR_PAYROLL: &str = "appointed_auditor_payroll";
pub const CAPABILITIES: [&str; 3] = [VIEW, MANAGE_SETTINGS, POST_POSTINGS];
inventory::submit! { Contribution::new(VOCABULARY, MODULE, Provenance { module: MODULE, source: file!(), line: line!() }, &VocabularyContribution {
    domains: &[], verbs: &[], capabilities: &[C::company(VIEW), C::tenant(MANAGE_SETTINGS), C::tenant(POST_POSTINGS)],
    roles: &[RoleDefinition::staff(&CAPABILITIES), RoleDefinition { code: "tenant_owner", name: "Tenant Owner", description: "Contributed system role; reconciled explicitly", grant_all: false, capabilities: &CAPABILITIES },
        RoleDefinition { code: APPOINTED_AUDITOR_PAYROLL, name: "Appointed auditor: payroll evidence", description: "Read-only access to payroll postings and per-person evidence for an appointed auditor engagement.", grant_all: false, capabilities: &[VIEW] }],
    system_principals: &[],
}) }
// Same bounds as the appointed auditor: one company and a stated purpose.
inventory::submit! { Contribution::new(ENGAGEMENT_ROLES, "finance/payroll.appointed-auditor-payroll", Provenance { module: MODULE, source: file!(), line: line!() }, &EngagementRole { role: APPOINTED_AUDITOR_PAYROLL }) }

use bilibi_module_registry::contributions::{Access, Method, Route, ROUTES};
inventory::submit! { Contribution::new(ROUTES, "finance/payroll.postings", Provenance { module: MODULE, source: file!(), line: line!() }, &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
    method: Method::Get, path: "/finance/payroll", service: "finance/payroll.pages", operation: "postings", access: Access::Capability(VIEW), framed: true,
}) }
inventory::submit! { Contribution::new(ROUTES, "finance/payroll.setup", Provenance { module: MODULE, source: file!(), line: line!() }, &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
    method: Method::Get, path: "/finance/payroll/setup", service: "finance/payroll.pages", operation: "setup", access: Access::Capability(VIEW), framed: true,
}) }
// Menu group (a bookkeeper's section of the Finance menu); its pages sit under it.
bilibi_menu::contribute!(
    "finance/payroll",
    bilibi_menu::MenuItem::container("finance.group.payroll", "Payroll")
        .under("finance")
        .icon("gmdi-money-r")
        .order(70)
);

bilibi_menu::contribute!(
    "finance/payroll",
    bilibi_menu::MenuItem::page("finance.payroll", "Payroll and claims", "/finance/payroll")
        .company_scoped()
        .under("finance.group.payroll")
        .icon("gmdi-money-r")
        .requires(bilibi_menu::Requirement::Capability(VIEW))
        .order(1)
);

inventory::submit! { bilibi_module_registry::Contribution::new(bilibi_module_registry::contributions::PAGE_WRITES, "finance/payroll.pages", bilibi_module_registry::Provenance { module: MODULE, source: file!(), line: line!() }, &bilibi_module_registry::contributions::PageWrites {
    service: "finance/payroll.pages",
    contracts: &[
        ("confirm_reversal", "finance.payroll.posting.reverse"),
        ("post_all_claims", "finance.payroll.claim.post"),
        ("post_claim", "finance.payroll.claim.post"),
        ("post_run", "finance.payroll.run.post"),
        ("save_account", "finance.payroll.settings.set"),
        ("save_mapping", "finance.payroll.mapping.save"),
        ("save_mapping_account", "finance.payroll.mapping.save"),
        (bilibi_finance_ledger::OPEN_NEXT_YEAR_EVENT, "finance.ledger.fiscal_year.open"),
    ],
    pending: bilibi_module_registry::contributions::Pending::None,
}) }
