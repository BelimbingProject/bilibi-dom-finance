//! What the ledger adds to the shared catalogs (Bilimbi
//! `Bilimbi.Finance.Ledger.Contributions`): the `finance` authorization
//! domain, its verbs, the ledger capability keys, and the
//! `tenant_owner` role holding all of them. H1 agent operations are in
//! `agent_operations.rs`; its pages and their menu items are in `web/`.
use crate::MODULE;
use bilibi_authz::{
    CapabilityDefinition as C, EngagementRole, RoleDefinition, SystemPrincipalDefinition,
    VocabularyContribution, ENGAGEMENT_ROLES, VOCABULARY,
};
use bilibi_module_registry::{Contribution, Provenance};

/// The capability every ledger read asks for.
pub const VIEW: &str = "finance.ledger.view";
/// Publishes reusable charts and sets the starter-chart proposal.
pub const MANAGE_TEMPLATES: &str = "finance.ledger.templates.manage";
/// Opens a book and maintains the chart of accounts.
pub const MANAGE_ACCOUNTS: &str = "finance.ledger.accounts.manage";
/// Maintains company exchange rate types and dated exchange rates, and the
/// public rate feed settings. That opens System settings, so Finance does not
/// hold it.
pub const MANAGE_EXCHANGE_RATES: &str = "finance.ledger.exchange-rates.manage";
/// Maintains company analytical dimensions, dimension values, and account rules.
pub const MANAGE_DIMENSIONS: &str = "finance.ledger.dimensions.manage";
/// Posts and reverses journal entries.
pub const POST_ENTRIES: &str = "finance.ledger.entries.post";
/// Opens fiscal years and closes periods and years.
pub const MANAGE_PERIODS: &str = "finance.ledger.periods.manage";
/// The privileged capability that reopens a closed period or fiscal year.
pub const REOPEN_PERIODS: &str = "finance.ledger.periods.reopen";
/// Locks a closed period for good.
pub const LOCK_PERIODS: &str = "finance.ledger.periods.lock";
/// Turns the company's separation of duties on or off.
pub const MANAGE_DUTY_SEPARATION: &str = "finance.ledger.duty-separation.manage";
/// Turns the company's controlled bookkeeping on or off.
pub const MANAGE_CONTROLLED_BOOKKEEPING: &str = "finance.ledger.controlled-bookkeeping.manage";
/// Records an independent review of an entry recorded late.
pub const REVIEW_LATE_RECORDINGS: &str = "finance.ledger.late-recordings.review";
/// Submits a manual journal, posting it when no Manual journals rule is
/// published and otherwise leaving it for approval.
pub const SUBMIT_JOURNALS: &str = "finance.ledger.journals.submit";
/// Approves (posting it) or rejects a submitted journal.
pub const APPROVE_JOURNALS: &str = "finance.ledger.journals.approve";
/// Records an independent review of an approval exception.
pub const REVIEW_EXCEPTIONS: &str = "finance.ledger.approval-exceptions.review";

/// The role a company gives its duly appointed auditor, always for one
/// company and a named engagement (`ENGAGEMENT_ROLES` below). It holds read and
/// export capabilities only, so it can never post, approve or change a setting.
pub const APPOINTED_AUDITOR: &str = "appointed_auditor";

pub const CAPABILITIES: [&str; 15] = [
    VIEW,
    MANAGE_ACCOUNTS,
    MANAGE_EXCHANGE_RATES,
    MANAGE_DIMENSIONS,
    MANAGE_TEMPLATES,
    POST_ENTRIES,
    MANAGE_PERIODS,
    REOPEN_PERIODS,
    LOCK_PERIODS,
    MANAGE_DUTY_SEPARATION,
    MANAGE_CONTROLLED_BOOKKEEPING,
    REVIEW_LATE_RECORDINGS,
    SUBMIT_JOURNALS,
    APPROVE_JOURNALS,
    REVIEW_EXCEPTIONS,
];

/// Ledger work excludes changing approval policy and the public rate feed.
const FINANCE: [&str; 13] = [
    VIEW,
    MANAGE_ACCOUNTS,
    MANAGE_DIMENSIONS,
    MANAGE_TEMPLATES,
    POST_ENTRIES,
    MANAGE_PERIODS,
    REOPEN_PERIODS,
    LOCK_PERIODS,
    MANAGE_CONTROLLED_BOOKKEEPING,
    REVIEW_LATE_RECORDINGS,
    SUBMIT_JOURNALS,
    APPROVE_JOURNALS,
    REVIEW_EXCEPTIONS,
];

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

// Bilimbi declares the verbs `post`, `reopen` and `lock` and relies on Base
// for `view`, `manage`, `submit`, `approve` and `review`. Bilibi merges verbs
// across every module, and no Platform module declares `submit` or `review`,
// so the ledger declares those two as well; the keys are unchanged.
inventory::submit! { Contribution::new(VOCABULARY, "finance/ledger", provenance!(), &VocabularyContribution {
    domains: &["finance"],
    verbs: &["post", "reopen", "lock", "submit", "review"],
    capabilities: &[
        C::tenant(MANAGE_TEMPLATES), C::company(VIEW), C::company(MANAGE_ACCOUNTS), C::tenant(MANAGE_EXCHANGE_RATES), C::tenant(MANAGE_DIMENSIONS), C::tenant(POST_ENTRIES), C::tenant(MANAGE_PERIODS),
        C::tenant(REOPEN_PERIODS), C::tenant(LOCK_PERIODS), C::tenant(MANAGE_DUTY_SEPARATION),
        C::tenant(MANAGE_CONTROLLED_BOOKKEEPING), C::tenant(REVIEW_LATE_RECORDINGS), C::company(SUBMIT_JOURNALS),
        C::tenant(APPROVE_JOURNALS), C::tenant(REVIEW_EXCEPTIONS),
    ],
    roles: &[
        RoleDefinition {
            code: "finance", name: "Finance",
            description: "Keep the books, issue invoices, pay suppliers, post payroll, approve journals and close periods.",
            grant_all: false, capabilities: &FINANCE,
        },
        // Finance can be the only role on an invitation. The shared approval
        // inbox and the customer and supplier picker check their own keys.
        RoleDefinition::extension("finance", &[
            "workflow.approvals.view",
            bilibi_company::LIST, bilibi_company::VIEW, bilibi_company::CREATE, bilibi_company::UPDATE,
            bilibi_person::LIST, bilibi_person::VIEW, bilibi_person::CREATE,
        ]),
        RoleDefinition::extension("tenant_admin", &[MANAGE_DUTY_SEPARATION, "workflow.approvals.view"]),
        RoleDefinition {
            code: "tenant_owner", name: "Tenant Owner", description: "Contributed system role; reconciled explicitly",
            grant_all: false, capabilities: &CAPABILITIES,
        },
        RoleDefinition {
            code: "external_accountant", name: "External accountant",
            description: "Read the company ledger and reports, export accounting records and submit adjusting journals for approval.",
            grant_all: false, capabilities: &[VIEW, SUBMIT_JOURNALS],
        },
        RoleDefinition {
            code: APPOINTED_AUDITOR, name: "Appointed auditor",
            description: "Read-only access to ledger, reports and evidence for an audit engagement (payroll details need the payroll role).",
            grant_all: false, capabilities: &[VIEW],
        },
    ],
    system_principals: &[
        SystemPrincipalDefinition {
            name: crate::inventory_accounting::INVENTORY_PRINCIPAL,
            capabilities: &[
                bilibi_schedule::EXECUTE,
                bilibi_schedule::TENANT_WORK,
                VIEW,
                POST_ENTRIES,
            ],
        },
        SystemPrincipalDefinition {
            name: crate::exchange_rates::FEED_PRINCIPAL,
            capabilities: &[
                bilibi_schedule::EXECUTE,
                bilibi_schedule::TENANT_WORK,
                VIEW,
                MANAGE_EXCHANGE_RATES,
            ],
        },
    ],
}) }

// The shared projection still checks each owner's visibility; this permission
// only opens the common list/history pages. It is a tenant-wide platform key,
// shared by Finance, Tenant Owner and Tenant Admin. External accountant is
// limited to one company when it is assigned, and a role that holds a
// tenant-wide key cannot be.
inventory::submit! { Contribution::new(VOCABULARY,"finance/ledger.approval-pages",provenance!(),&VocabularyContribution {
    domains:&[],verbs:&[],capabilities:&[],system_principals:&[],
    roles:&[
        RoleDefinition {code:"tenant_owner",name:"Tenant Owner",description:"Contributed system role; reconciled explicitly",grant_all:false,capabilities:&["workflow.approvals.view"]},
    ],
}) }

// An appointed auditor's grant needs a company and a purpose (the appointment
// reference the grantor holds); both dates are optional limits.
inventory::submit! { Contribution::new(ENGAGEMENT_ROLES, "finance/ledger.appointed-auditor", provenance!(), &EngagementRole { role: APPOINTED_AUDITOR }) }
