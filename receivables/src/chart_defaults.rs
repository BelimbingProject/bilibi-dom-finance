//! Wires Receivables' first setup from a starter chart: the ledger applies a
//! chart, then calls this reader inside the same transaction. Only a company
//! with no setup yet is wired, and only for a person who may manage it.
use crate::{
    authorize, configuration,
    store::{self, SERIES, SETUPS},
    validation as v, ReceivableError as R, MANAGE_SETUP, MODULE,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::{
    Account, AccountType, AppliedChart, ChartDefaults, ChartDefaultsDefinition,
    ChartDefaultsFuture, CHART_DEFAULTS,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::json;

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
            let (Some(receivable), Some(income)) = (
                chart.account("trade_receivables"),
                chart.account("sales_income"),
            ) else {
                return Ok(());
            };
            match wire_on(tx, scope, company, receivable, income, chart.accounts).await {
                Ok(()) | Err(R::Unauthorized) => Ok(()),
                Err(R::Failed(error)) => Err(error),
                Err(_) => Err(Error::Internal),
            }
        })
    }
}

/// Creates the first setup and the standard numbering series, only where the
/// company has no setup yet. The person must hold
/// `finance.receivables.setup.manage`; without it nothing is written.
async fn wire_on(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    receivable_account_id: i64,
    income_account_id: i64,
    accounts: &[Account],
) -> crate::Result<()> {
    match authorize(tx.sql(), scope, company, MANAGE_SETUP).await {
        Ok(()) => {}
        Err(R::Unauthorized) => return Ok(()),
        Err(error) => return Err(error),
    }
    if store::find(tx.sql(), SETUPS, scope.tenant(), company, None)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let mut data = json!({
        "receivable_account_id": receivable_account_id,
        "income_account_id": income_account_id,
        "auto_issue_delivery_invoices": false,
        "invoice_layout": {},
    });
    v::account(
        &mut data,
        "receivable_account_id",
        accounts,
        AccountType::Asset,
    )?;
    v::account(
        &mut data,
        "income_account_id",
        accounts,
        AccountType::Income,
    )?;
    let existing = store::list(tx.sql(), SERIES, scope.tenant(), company).await?;
    let default_series = crate::readiness::missing_default_series(&existing);
    configuration::write_setup(tx, scope, company, None, data, default_series).await?;
    Ok(())
}

inventory::submit! {
    Contribution::new(
        CHART_DEFAULTS,
        "finance/receivables/chart_defaults",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &ChartDefaultsDefinition { defaults: &Wiring },
    )
}
