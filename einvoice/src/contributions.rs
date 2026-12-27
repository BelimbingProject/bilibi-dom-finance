//! What the module adds to the shared catalogs (Bilimbi
//! `Bilimbi.Finance.Einvoice.Contributions`): the `finance` authorization
//! domain, the five capability keys verbatim and the `tenant_owner` role
//! holding all of them. Settings are in `configuration.rs`. Menu items arrive
//! with the pages that own them.
use crate::MODULE;
use bilibi_authz::{CapabilityDefinition as C, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_module_registry::{Contribution, Provenance};

/// The capability every e-invoice read asks for.
pub const VIEW: &str = "finance.einvoice.view";
/// Issues a fiscal document.
pub const ISSUE: &str = "finance.einvoice.documents.issue";
/// Submits a document to the authority and asks for its status.
pub const SUBMIT: &str = "finance.einvoice.documents.submit";
/// Cancels a validated document.
pub const CANCEL: &str = "finance.einvoice.documents.cancel";
/// Edits the e-invoice settings, the code overrides and tests the connection.
/// Also the `manage_capability` on each company e-invoice setting, so a holder
/// with a desk in the company can edit those settings without
/// `base.settings.global.manage`. That opens System settings, so Finance does
/// not hold it.
pub const SETTINGS: &str = "finance.einvoice.settings.manage";

pub const CAPABILITIES: [&str; 5] = [VIEW, ISSUE, SUBMIT, CANCEL, SETTINGS];
/// Finance issues, submits, cancels and reads. It does not manage settings.
const FINANCE: [&str; 4] = [VIEW, ISSUE, SUBMIT, CANCEL];

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}
pub(crate) use provenance;

// Bilimbi relies on Base for the verbs `view` and `manage`; Bilibi merges
// verbs across modules, so `issue` and `cancel` are declared here, and
// `submit`, which the ledger also declares, so the module needs no sibling to
// have declared it. The keys are unchanged.
inventory::submit! { Contribution::new(VOCABULARY, "finance/einvoice", provenance!(), &VocabularyContribution {
    domains: &["finance"],
    verbs: &["issue", "submit", "cancel"],
    capabilities: &[C::company(VIEW), C::tenant(ISSUE), C::tenant(SUBMIT), C::tenant(CANCEL), C::tenant(SETTINGS)],
    roles: &[RoleDefinition::extension("finance", &FINANCE), RoleDefinition {
        code: "tenant_owner", name: "Tenant Owner", description: "Contributed system role; reconciled explicitly",
        grant_all: false, capabilities: &CAPABILITIES,
    }, RoleDefinition {
        code: "appointed_auditor", name: "Appointed auditor",
        description: "Read-only access to one company's ledger, reports and source evidence for a named audit engagement.",
        grant_all: false, capabilities: &[VIEW],
    }],
    system_principals: &[],
}) }

// Bilimbi Einvoice priv/web_routes.exs and Contributions.menu/0.
// Consolidation opens from the E-invoices list header button, so it has no
// separate sidebar menu item.
use bilibi_module_registry::contributions::{Access, Method, Route, ROUTES};
inventory::submit! { Contribution::new(ROUTES, "finance/einvoice.consolidation", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
    method: Method::Get, path: "/finance/einvoice/consolidation", service: crate::web::control::SERVICE,
    operation: "consolidation", access: Access::Capability(VIEW), framed: true,
}) }
inventory::submit! { Contribution::new(ROUTES, "finance/einvoice.setup", provenance!(), &Route { company_scope: bilibi_module_registry::contributions::CompanyScope::Company,
    method: Method::Get, path: "/finance/einvoice/setup", service: crate::web::control::SERVICE,
    operation: "setup", access: Access::Capability(SETTINGS), framed: true,
}) }
bilibi_menu::contribute!(
    "finance/einvoice",
    bilibi_menu::MenuItem::page(
        "finance.einvoice.setup",
        "E-invoice settings",
        "/finance/einvoice/setup"
    )
    .company_scoped()
    .under("finance.group.einvoicing")
    .icon("vaadin-invoice")
    .requires(bilibi_menu::Requirement::Capability(SETTINGS))
    .order(4)
);
