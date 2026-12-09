//! Consolidation groups, module `finance/consolidation`: a group of companies
//! reported as one, with each member's ownership share, consolidation method and
//! one member that may be the group's adjustment
//! company. The records belong to the tenant, not to one company, because a
//! group spans several companies of the same tenant.
//!
//! It also keeps the group's elimination book: the adjustment company's
//! entries, their templates and the second-person approval that posts them.
//! The intercompany check reads a month's elimination lines by company pair;
//! the consolidated reports are a later slice.
//!
//! Every call authorizes its capability for the scope's actor when it runs:
//! `finance.consolidation.view` to read, `finance.consolidation.manage` to
//! write, and `finance.consolidation.approve` to post, discard or reverse an
//! entry. A write opens an audited [`MutationBoundary`] transaction carrying the
//! scope's mutation context and locks the rows it changes. No company lock
//! applies, because no company owns the record; member companies are proved to
//! belong to the same tenant in that transaction.
mod agent_eliminations;
mod agent_intercompany;
mod agent_operations;
mod contributions;
mod elimination_defaults;
mod elimination_store;
mod elimination_types;
mod eliminations;
mod groups;
mod intercompany;
mod intercompany_types;
mod store;
mod web;

use bilibi_database::{Error, MutationBoundary};
use bilibi_finance_ledger::FieldError;
use bilibi_module_registry::{Layer, Module, Service};
use bilibi_tenancy::{PartyProofs, Scope};
pub use contributions::{APPROVE, CAPABILITIES, MANAGE, VIEW};
pub use elimination_types::*;
pub use intercompany_types::*;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;

pub const MODULE: &str = "finance/consolidation";
pub const SERVICE: &str = "finance/consolidation.consolidation";
/// The registry service id of the Consolidation page.
pub const PAGES: &str = web::PAGES;

inventory::submit! { Module {
    id: MODULE, layer: Layer::Domains,
    dependencies: &[
        "base/agent_api", "base/authz", "base/database", "base/menu", "base/party_ids", "base/principal_directory", "base/tenancy", "base/ui", "core/company", "core/currency", "finance/ledger",
    ],
    migrations: &[
        ("finance-consolidation-001-groups", include_str!("../migrations/001-groups.sql")),
        ("finance-consolidation-002-eliminations", include_str!("../migrations/002-eliminations.sql")),
        ("finance-consolidation-003-template-roles", include_str!("../migrations/003-template-roles.sql")),
    ],
    services: &[Service { id: SERVICE, factory: |s| {
        let consolidation = Arc::new(Consolidation {
            mutations: s.get("base/database.mutations")?,
            parties: s.get("base/tenancy.parties")?,
            currencies: s.get("core/currency.currencies")?,
        });
        agent_operations::bind(consolidation.clone())?;
        Ok(consolidation)
    } }, Service { id: web::PAGES, factory: |s| Ok(Arc::new(bilibi_ui::page::PageService::<Scope, Error>(Arc::new(web::Pages {
        contracts: s.get(bilibi_agent_api::page::SERVICE)?,
        directory: s.get("base/principal_directory.directory")?,
        currencies: s.get("core/currency.currencies")?,
    })))) }, Service { id: "finance/consolidation.intercompany-downloads", factory: |s| Ok(Arc::new(
        bilibi_ui::download::DownloadService::<Scope, Error>(Arc::new(web::Downloads {
            contracts: s.get(bilibi_agent_api::page::SERVICE)?,
        }))
    )) }],
} }

/// The consolidation facade: group and member reads and writes.
pub struct Consolidation {
    mutations: Arc<MutationBoundary>,
    parties: Arc<PartyProofs>,
    currencies: Arc<bilibi_currency::Currencies>,
}

pub type Result<T> = std::result::Result<T, ConsolidationError>;

/// A refusal in the words a person reads, never a database error or a key.
#[derive(Debug, thiserror::Error)]
pub enum ConsolidationError {
    #[error("You do not have permission to do that.")]
    Unauthorized,
    #[error("That consolidation group could not be found.")]
    NotFound,
    #[error("Refused: {}.", refused(.0))]
    Invalid(Vec<FieldError>),
    #[error("Nothing was changed. Reload the page and try again.")]
    Failed(#[from] Error),
}

fn refused(errors: &[FieldError]) -> String {
    errors
        .iter()
        .map(|error| format!("{} {}", error.field.replace('_', " "), error.message))
        .collect::<Vec<_>>()
        .join("; ")
}

pub(crate) fn invalid(field: &'static str, message: impl Into<String>) -> ConsolidationError {
    ConsolidationError::Invalid(vec![FieldError::new(field, message)])
}

impl From<tokio_postgres::Error> for ConsolidationError {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Failed(error.into())
    }
}

/// A capability refusal in the words a person reads, another database error
/// as the generic failure.
pub(crate) fn access(error: Error) -> ConsolidationError {
    match error {
        Error::Forbidden | Error::Unauthorized => ConsolidationError::Unauthorized,
        other => ConsolidationError::Failed(other),
    }
}

/// How a member is consolidated.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberMethod {
    /// Full consolidation: all of the member's figures are added; `share` is 100.
    Full,
    /// Equity accounting: an associate enters through share of results.
    Equity,
}

impl MemberMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Equity => "equity",
        }
    }
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "full" => Some(Self::Full),
            "equity" => Some(Self::Equity),
            _ => None,
        }
    }
    /// The words a page shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Full => "Full consolidation",
            Self::Equity => "Equity accounted",
        }
    }
}

impl fmt::Display for MemberMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A company a group may hold, as the tenant's directory names it.
#[derive(Clone, Debug, Serialize)]
pub struct CompanyChoice {
    pub id: i64,
    pub name: String,
    pub archived: bool,
}

/// A member company of a group.
#[derive(Clone, Debug, Serialize)]
pub struct Member {
    pub id: i64,
    pub company_id: i64,
    pub company_name: String,
    pub company_archived: bool,
    pub method: MemberMethod,
    /// A percentage above 0 and at most 100, as a decimal string ("100", "37.5").
    pub share: String,
    pub adjustment: bool,
}

/// One consolidation group with its members.
#[derive(Clone, Debug, Serialize)]
pub struct Group {
    pub id: i64,
    pub name: String,
    pub parent_label: String,
    /// The member flagged as the adjustment company, if any.
    pub adjustment_company_id: Option<i64>,
    pub members: Vec<Member>,
}

/// The group list, with the companies a new member may choose when asked.
#[derive(Clone, Debug, Serialize)]
pub struct Groups {
    pub groups: Vec<Group>,
    pub companies: Vec<CompanyChoice>,
}

/// A new group's input.
#[derive(Clone, Debug)]
pub struct NewGroup {
    pub name: String,
    pub parent_label: String,
}

/// A new member's input.
#[derive(Clone, Debug)]
pub struct NewMember {
    pub group_id: i64,
    pub company_id: i64,
    pub method: MemberMethod,
    pub share: Decimal,
    pub adjustment: bool,
}

/// A change to a member: every field left `None` keeps its value.
#[derive(Clone, Debug, Default)]
pub struct MemberChange {
    pub method: Option<MemberMethod>,
    pub share: Option<Decimal>,
    pub adjustment: Option<bool>,
}
