//! Defaults other Finance modules wire from a starter chart. The ledger owns
//! the chart and applies a template, but it must not depend on the modules
//! that keep their own settings above it (Receivables, Payables): each of them
//! contributes a [`ChartDefaults`] reader here instead, and the ledger calls
//! every contributed reader inside the transaction that applied the chart.
//!
//! A reader authorizes the person itself with its own capability and does
//! nothing where that module already has settings, so applying a chart never
//! overwrites a choice a company made. A person who may not manage that
//! module's settings gets no wiring from it, never a refusal that would undo
//! the chart.
use crate::{Account, MODULE};
use bilibi_database::MutationTransaction;
use bilibi_module_registry::{Catalog, Consumer, Entry, RegistryError};
use bilibi_tenancy::Scope;
use std::{collections::BTreeMap, future::Future, pin::Pin, sync::OnceLock};

/// The catalog key modules contribute their chart-defaults readers to.
pub const CHART_DEFAULTS: &str = "finance/ledger.chart_defaults";

pub type ChartDefaultsFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), bilibi_database::Error>> + Send + 'a>>;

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
}

/// One module's defaults, wired from a chart it did not create.
pub trait ChartDefaults: Send + Sync {
    /// Creates this module's default settings from `chart`, only where it has
    /// none yet, inside the caller's audited transaction (which already holds
    /// the company's write lock). Authorize the person first; return `Ok`
    /// without writing when they may not manage this module's settings.
    fn wire_defaults<'a, 'c>(
        &'a self,
        tx: &'a mut MutationTransaction<'c>,
        scope: &'a Scope,
        company: i64,
        chart: AppliedChart<'a>,
    ) -> ChartDefaultsFuture<'a>;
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

/// Wires every contributed reader from a chart just applied. Called inside the
/// apply's transaction; a reader's failure fails the whole application.
pub(crate) async fn wire(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    key: &str,
    defaults: &BTreeMap<String, i64>,
    accounts: &[Account],
) -> Result<(), bilibi_database::Error> {
    let readers: &[&'static dyn ChartDefaults] =
        READERS.get().map(Vec::as_slice).unwrap_or_default();
    for reader in readers {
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
            .await?;
    }
    Ok(())
}
