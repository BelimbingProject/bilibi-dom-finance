//! Wires Payables' first settings from a starter chart: the ledger applies a
//! chart, then calls this reader inside the same transaction. Only a company
//! with no settings yet is wired, and only for a person who may manage them.
//! A review calls the same reader first, which only reads and says what it
//! would wire or leave alone.
use crate::{
    settings, store, PayablesError as P, Settings, SettingsInput, MANAGE_SETTINGS, MODULE,
};
use bilibi_agent_api::OperationClient;
use bilibi_company::WriteError;
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::{
    Account, AccountType, AppliedChart, ChartDefaults, ChartDefaultsDefinition,
    ChartDefaultsFuture, DefaultsReport, PlannedChart, CHART_DEFAULTS,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;

/// How a person reads this module in a review or a result.
const NAME: &str = "Payables";

struct Wiring;

impl ChartDefaults for Wiring {
    fn describe<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company: i64,
        chart: PlannedChart<'a>,
    ) -> ChartDefaultsFuture<'a, DefaultsReport> {
        Box::pin(async move {
            describe_on(client, scope, company, chart)
                .await
                .map_err(|error| match error {
                    P::Failed(error) => error,
                    _ => Error::Internal,
                })
        })
    }

    fn wire_defaults<'a, 'c>(
        &'a self,
        tx: &'a mut MutationTransaction<'c>,
        scope: &'a Scope,
        company: i64,
        chart: AppliedChart<'a>,
    ) -> ChartDefaultsFuture<'a, DefaultsReport> {
        Box::pin(async move {
            let Some(payable) = chart.account_row("trade_payables") else {
                return Ok(DefaultsReport::default());
            };
            match wire_on(tx, scope, company, payable, chart.accounts).await {
                Ok(report) => Ok(report),
                Err(P::Unauthorized) => Ok(DefaultsReport::default()),
                Err(P::Failed(error)) => Err(error),
                Err(_) => Err(Error::Internal),
            }
        })
    }
}

/// What the wiring would do from a chart that is only planned: reads the
/// company's settings, and writes nothing.
async fn describe_on(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    chart: PlannedChart<'_>,
) -> crate::Result<DefaultsReport> {
    let mut report = report();
    let Some(payable) = chart.row("trade_payables") else {
        return Ok(report);
    };
    match bilibi_company::authorize_work_target(client, scope, company, MANAGE_SETTINGS).await {
        Ok(_) => {}
        Err(Error::Forbidden | Error::Unauthorized) => {
            report
                .skipped
                .push("not set up: you do not have permission to manage it".into());
            return Ok(report);
        }
        Err(error) => return Err(crate::refusal(error)),
    }
    if store::settings(client, scope.tenant(), company)
        .await?
        .is_some()
    {
        report
            .skipped
            .push("already set up; its settings are left unchanged".into());
        return Ok(report);
    }
    report
        .applied
        .push(format!("payable account {} {}", payable.code, payable.name));
    Ok(report)
}

/// Writes the first settings from the chart's payable account, only where the
/// company has none. The person must hold `finance.payables.settings.manage`
/// and the company must be writable; without either nothing is written.
async fn wire_on(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    payable: &Account,
    accounts: &[Account],
) -> crate::Result<DefaultsReport> {
    let mut report = report();
    match crate::authorize(tx.sql(), scope, company, MANAGE_SETTINGS).await {
        Ok(()) => {}
        Err(P::Unauthorized) => {
            report
                .skipped
                .push("not set up: you do not have permission to manage it".into());
            return Ok(report);
        }
        Err(error) => return Err(error),
    }
    require_writable(tx.sql(), scope, company).await?;
    if store::settings(tx.sql(), scope.tenant(), company)
        .await?
        .is_some()
    {
        report
            .skipped
            .push("already set up; its settings are left unchanged".into());
        return Ok(report);
    }
    settings::account(
        accounts,
        payable.id,
        "payable_account_id",
        &[AccountType::Liability],
    )?;
    let input = SettingsInput {
        settings: Settings {
            payable_account_id: payable.id,
            quantity_tolerance: None,
            price_tolerance: None,
            realized_fx_gain_account_id: None,
            realized_fx_loss_account_id: None,
            supplier_advance_account_id: None,
        },
        reason: Some("Default payable account from the starter chart.".into()),
    };
    settings::write_settings(tx, scope, company, &input, None, input.reason.clone()).await?;
    report
        .applied
        .push(format!("payable account {} {}", payable.code, payable.name));
    Ok(report)
}

/// The company must be writable, as every other write of this module checks.
/// The chart application already holds its lock, so this one does not take it.
async fn require_writable(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
) -> crate::Result<()> {
    bilibi_company::require_writable(client, scope, company, false)
        .await
        .map(|_| ())
        .map_err(|error| match error {
            WriteError::NotFound => P::CompanyNotFound,
            WriteError::Archived => P::CompanyArchived,
            WriteError::Access(error) => crate::refusal(error),
            WriteError::InUse | WriteError::Stale | WriteError::Invalid(_) => {
                P::Failed(Error::Internal)
            }
        })
}

fn report() -> DefaultsReport {
    DefaultsReport {
        module: NAME.into(),
        ..DefaultsReport::default()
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
