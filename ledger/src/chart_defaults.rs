//! Defaults other Finance modules wire from a starter chart. The ledger owns
//! the chart and applies a template, but it must not depend on the modules
//! that keep their own settings above it (Receivables, Payables): each of them
//! contributes a [`ChartDefaults`] reader here instead. A review asks every
//! reader what it would do; the transaction that applies the chart calls them
//! again to do it.
//!
//! A reader authorizes the person itself with its own capability and does
//! nothing where that module already has settings, so applying a chart never
//! overwrites a choice a company made. A person who may not manage that
//! module's settings gets no wiring from it, never a refusal that would undo
//! the chart.
use crate::{Account, ChartTemplate, ChartTemplateRow, MODULE};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Catalog, Consumer, Entry, RegistryError};
use bilibi_tenancy::Scope;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, future::Future, pin::Pin, sync::OnceLock};

/// The catalog key modules contribute their chart-defaults readers to.
pub const CHART_DEFAULTS: &str = "finance/ledger.chart_defaults";

pub type ChartDefaultsFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>>;

/// What one module would wire from a chart, or wired. The lines are the
/// module's own words, for the review and the result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultsReport {
    /// The module the lines belong to, as a person reads it (`Receivables`).
    #[serde(default)]
    pub module: String,
    /// What it would write (in a review) or wrote (in the result).
    #[serde(default)]
    pub applied: Vec<String>,
    /// What it left alone, and why.
    #[serde(default)]
    pub skipped: Vec<String>,
}

impl DefaultsReport {
    /// One line for a message: the module and each applied or skipped line.
    pub fn summary(&self) -> String {
        let lines: Vec<&str> = self
            .applied
            .iter()
            .chain(self.skipped.iter())
            .map(String::as_str)
            .collect();
        format!("{}: {}", self.module, lines.join("; "))
    }
}

/// A chart a company is about to apply: its rows exist only as the template
/// describes them, so a reader names a role by the row's code and name.
#[derive(Clone, Copy)]
pub struct PlannedChart<'a> {
    /// The template's key (`my-small-business`).
    pub key: &'a str,
    /// The rows the template names for roles, by role.
    pub defaults: &'a BTreeMap<String, ChartTemplateRow>,
}

impl PlannedChart<'_> {
    /// The row a role names, if the template has it and it is selected.
    pub fn row(&self, role: &str) -> Option<&ChartTemplateRow> {
        self.defaults.get(role)
    }
}

/// What a starter chart just created, as a module reads it.
pub struct AppliedChart<'a> {
    /// The template's key (`my-small-business`).
    pub key: &'a str,
    /// Account ids by the role the template data names (`trade_receivables`).
    /// A role whose row was not chosen is absent.
    pub defaults: &'a BTreeMap<String, i64>,
    /// Every group and account the application created, as the ledger made
    /// them.
    pub accounts: &'a [Account],
}

impl AppliedChart<'_> {
    /// The account a role names, if this chart has it.
    pub fn account(&self, role: &str) -> Option<i64> {
        self.defaults.get(role).copied()
    }

    /// The created account a role names, with its code and name.
    pub fn account_row(&self, role: &str) -> Option<&Account> {
        let id = self.account(role)?;
        self.accounts.iter().find(|account| account.id == id)
    }
}

/// One module's defaults, wired from a chart it did not create.
pub trait ChartDefaults: Send + Sync {
    /// What [`Self::wire_defaults`] would do, for the review. Reads only and
    /// authorizes the person; never writes.
    fn describe<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company: i64,
        chart: PlannedChart<'a>,
    ) -> ChartDefaultsFuture<'a, DefaultsReport>;

    /// Creates this module's default settings from `chart`, only where it has
    /// none yet, inside the caller's audited transaction (which already holds
    /// the company's write lock). Authorize the person first; return no
    /// applied line when they may not manage this module's settings.
    fn wire_defaults<'a, 'c>(
        &'a self,
        tx: &'a mut MutationTransaction<'c>,
        scope: &'a Scope,
        company: i64,
        chart: AppliedChart<'a>,
    ) -> ChartDefaultsFuture<'a, DefaultsReport>;
}

/// The contribution payload: `Contribution::new(CHART_DEFAULTS, "<module id>/chart_defaults", provenance, &ChartDefaultsDefinition { defaults: &Wiring })`.
pub struct ChartDefaultsDefinition {
    pub defaults: &'static dyn ChartDefaults,
}

fn owned(entry: &Entry) -> bilibi_module_registry::Result<()> {
    if entry.id.starts_with(entry.provenance.module) {
        return Ok(());
    }
    Err(RegistryError::Contribution(format!(
        "invalid chart defaults reader {} at {}:{}",
        entry.id, entry.provenance.source, entry.provenance.line
    )))
}

fn validate(entries: &[Entry]) -> bilibi_module_registry::Result<()> {
    for entry in entries {
        entry.get::<ChartDefaultsDefinition>()?;
        owned(entry)?;
    }
    Ok(())
}

inventory::submit! { Consumer::new::<ChartDefaultsDefinition>(CHART_DEFAULTS, MODULE, validate) }

static READERS: OnceLock<Vec<&'static dyn ChartDefaults>> = OnceLock::new();

pub(crate) fn bind() -> bilibi_module_registry::Result<()> {
    let catalog = Catalog::discover(&bilibi_module_registry::discover()?)?;
    let mut readers = Vec::new();
    for entry in catalog.entries::<ChartDefaultsDefinition>(CHART_DEFAULTS)? {
        readers.push(entry.get::<ChartDefaultsDefinition>()?.defaults);
    }
    READERS
        .set(readers)
        .map_err(|_| RegistryError::Service("duplicate ledger chart defaults binding".into()))
}

fn readers() -> &'static [&'static dyn ChartDefaults] {
    READERS.get().map(Vec::as_slice).unwrap_or_default()
}

/// The rows a template names for roles, by role, from the selected rows only.
fn planned_rows(template: &ChartTemplate) -> BTreeMap<String, ChartTemplateRow> {
    template
        .defaults
        .iter()
        .filter_map(|(role, code)| {
            template
                .rows
                .iter()
                .find(|row| &row.code == code)
                .map(|row| (role.clone(), row.clone()))
        })
        .collect()
}

/// What every contributed reader would wire from a chart that is being
/// reviewed. Reads only.
pub(crate) async fn describe(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    template: &ChartTemplate,
) -> Result<Vec<DefaultsReport>, Error> {
    let defaults = planned_rows(template);
    if defaults.is_empty() {
        return Ok(Vec::new());
    }
    let mut reports = Vec::new();
    for reader in readers() {
        reports.push(
            reader
                .describe(
                    client,
                    scope,
                    company,
                    PlannedChart {
                        key: &template.key,
                        defaults: &defaults,
                    },
                )
                .await?,
        );
    }
    Ok(reports)
}

/// Wires every contributed reader from a chart just applied, and answers what
/// each did. Called inside the apply's transaction; a reader's failure fails
/// the whole application.
pub(crate) async fn wire(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    key: &str,
    defaults: &BTreeMap<String, i64>,
    accounts: &[Account],
) -> Result<Vec<DefaultsReport>, Error> {
    let mut reports = Vec::new();
    for reader in readers() {
        reports.push(
            reader
                .wire_defaults(
                    tx,
                    scope,
                    company,
                    AppliedChart {
                        key,
                        defaults,
                        accounts,
                    },
                )
                .await?,
        );
    }
    Ok(reports)
}
