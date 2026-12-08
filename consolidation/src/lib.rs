//! Consolidation groups, module `finance/consolidation`: a group of companies
//! reported as one, with each member's ownership share, consolidation method
//! and effective date, and one member that may be the group's adjustment
//! company. The records belong to the tenant, not to one company, because a
//! group spans several companies of the same tenant.
//!
//! This slice records the group only. Elimination entries, the intercompany
//! check and the consolidated reports are later slices; they read this
//! module's `finance.consolidation.group.get` operation.
//!
//! Every call authorizes its capability for the scope's actor when it runs:
//! `finance.consolidation.view` to read and `finance.consolidation.manage` to
//! write. A write opens an audited [`MutationBoundary`] transaction carrying the
//! scope's mutation context and locks the group or member row it changes. No
//! company lock applies, because no company owns the record; member companies
//! are proved to belong to the same tenant in that transaction.
mod agent_operations;
mod contributions;
mod groups;
mod store;
mod web;

use bilibi_database::{Error, MutationBoundary};
use bilibi_finance_ledger::FieldError;
use bilibi_module_registry::{Layer, Module, Service};
use bilibi_tenancy::{PartyProofs, Scope};
pub use contributions::{CAPABILITIES, MANAGE, VIEW};
use jiff::civil::Date;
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
        "base/agent_api", "base/authz", "base/database", "base/datetime", "base/locale",
        "base/menu", "base/party_ids", "base/tenancy", "base/ui", "core/company", "finance/ledger",
    ],
    migrations: &[("finance-consolidation-001-groups", include_str!("../migrations/001-groups.sql"))],
    services: &[Service { id: SERVICE, factory: |s| {
        let consolidation = Arc::new(Consolidation {
            mutations: s.get("base/database.mutations")?,
            parties: s.get("base/tenancy.parties")?,
        });
        agent_operations::bind(consolidation.clone())?;
        Ok(consolidation)
    } }, Service { id: web::PAGES, factory: |s| Ok(Arc::new(bilibi_ui::page::PageService::<Scope, Error>(Arc::new(web::Pages {
        contracts: s.get(bilibi_agent_api::page::SERVICE)?,
        display: s.get("base/datetime.display")?,
        locales: s.get("base/locale.locales")?,
    })))) }],
} }

/// The consolidation facade: group and member reads and writes.
pub struct Consolidation {
    mutations: Arc<MutationBoundary>,
    parties: Arc<PartyProofs>,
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
    /// A percentage, 0 to 100, written as a decimal string ("100", "37.5").
    pub share: String,
    /// `YYYY-MM-DD`.
    pub effective_from: String,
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
    pub effective_from: Date,
    pub adjustment: bool,
}

/// A change to a member: every field left `None` keeps its value.
#[derive(Clone, Debug, Default)]
pub struct MemberChange {
    pub method: Option<MemberMethod>,
    pub share: Option<Decimal>,
    pub effective_from: Option<Date>,
    pub adjustment: Option<bool>,
}

/// A date as the database stores it.
pub(crate) fn date_text(date: Date) -> String {
    date.to_string()
}
