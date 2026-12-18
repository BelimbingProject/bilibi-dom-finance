//! Wires Payables' first settings from a starter chart: the ledger applies a
//! chart, then calls this reader inside the same transaction. Only a company
//! with no settings yet is wired, and only for a person who may manage them.
use crate::{settings, PayablesError as P, MODULE};
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::{
    AppliedChart, ChartDefaults, ChartDefaultsDefinition, ChartDefaultsFuture, CHART_DEFAULTS,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;

struct Wiring;

impl ChartDefaults for Wiring {
    fn wire_defaults<'a, 'c>(
        &'a self,
        tx: &'a mut MutationTransaction<'c>,
        scope: &'a Scope,
        company: i64,
        chart: AppliedChart<'a>,
    ) -> ChartDefaultsFuture<'a> {
        Box::pin(async move {
            let Some(payable) = chart.account("trade_payables") else {
                return Ok(());
            };
            match settings::wire_defaults_on(tx, scope, company, payable, chart.accounts).await {
                Ok(()) | Err(P::Unauthorized) => Ok(()),
                Err(P::Failed(error)) => Err(error),
                Err(_) => Err(Error::Internal),
            }
        })
    }
}

inventory::submit! {
    Contribution::new(
        CHART_DEFAULTS,
        "finance/payables/chart_defaults",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &ChartDefaultsDefinition { defaults: &Wiring },
    )
}
