//! Wires Receivables' first setup from a starter chart: the ledger applies a
//! chart, then calls this reader inside the same transaction. Only a company
//! with no setup yet is wired, and only for a person who may manage it. A
//! review calls the same reader first, which only reads and says what it
//! would wire or leave alone.
use crate::{
    authorize, configuration, readiness,
    store::{self, SERIES, SETUPS},
    validation as v, ReceivableError as R, MANAGE_SETUP, MODULE,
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
use serde_json::{json, Value};

/// How a person reads this module in a review or a result.
const NAME: &str = "Receivables";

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
                    R::Failed(error) => error,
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
            let (Some(receivable), Some(income)) = (
                chart.account_row("trade_receivables"),
                chart.account_row("sales_income"),
            ) else {
                return Ok(DefaultsReport::default());
            };
            match wire_on(tx, scope, company, receivable, income, chart.accounts).await {
                Ok(report) => Ok(report),
                Err(R::Unauthorized) => Ok(DefaultsReport::default()),
                Err(R::Failed(error)) => Err(error),
                Err(_) => Err(Error::Internal),
            }
        })
    }
}

/// What the wiring would do from a chart that is only planned: reads the
/// company's setup and numbering series, and writes nothing.
async fn describe_on(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    chart: PlannedChart<'_>,
) -> crate::Result<DefaultsReport> {
    let mut report = report();
    let (Some(receivable), Some(income)) =
        (chart.row("trade_receivables"), chart.row("sales_income"))
    else {
        return Ok(report);
    };
    match bilibi_company::authorize_work_target(client, scope, company, MANAGE_SETUP).await {
        Ok(_) => {}
        Err(Error::Forbidden | Error::Unauthorized) => {
            report
                .skipped
                .push("not set up: you do not have permission to manage it".into());
            return Ok(report);
        }
        Err(error) => return Err(crate::refusal(error)),
    }
    if store::find(client, SETUPS, scope.tenant(), company, None)
        .await?
        .is_some()
    {
        report
            .skipped
            .push("already set up; its settings are left unchanged".into());
        return Ok(report);
    }
    let existing = store::list(client, SERIES, scope.tenant(), company).await?;
    report.applied = applied_lines(
        &label(&receivable.code, &receivable.name),
        &label(&income.code, &income.name),
        &readiness::missing_default_series(&existing),
    );
    Ok(report)
}

/// Creates the first setup and the standard numbering series, only where the
/// company has no setup yet. The person must hold
/// `finance.receivables.setup.manage` and the company must be writable;
/// without either nothing is written.
async fn wire_on(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    receivable: &Account,
    income: &Account,
    accounts: &[Account],
) -> crate::Result<DefaultsReport> {
    let mut report = report();
    match authorize(tx.sql(), scope, company, MANAGE_SETUP).await {
        Ok(()) => {}
        Err(R::Unauthorized) => {
            report
                .skipped
                .push("not set up: you do not have permission to manage it".into());
            return Ok(report);
        }
        Err(error) => return Err(error),
    }
    require_writable(tx.sql(), scope, company).await?;
    if store::find(tx.sql(), SETUPS, scope.tenant(), company, None)
        .await?
        .is_some()
    {
        report
            .skipped
            .push("already set up; its settings are left unchanged".into());
        return Ok(report);
    }
    let mut data = json!({
        "receivable_account_id": receivable.id,
        "income_account_id": income.id,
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
    let default_series = readiness::missing_default_series(&existing);
    configuration::write_setup(tx, scope, company, None, data, default_series.clone()).await?;
    report.applied = applied_lines(
        &label(&receivable.code, &receivable.name),
        &label(&income.code, &income.name),
        &default_series,
    );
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
            WriteError::NotFound => R::CompanyNotFound,
            WriteError::Archived => R::CompanyArchived,
            WriteError::Access(error) => crate::refusal(error),
            WriteError::InUse | WriteError::Stale | WriteError::Invalid(_) => {
                R::Failed(Error::Internal)
            }
        })
}

fn report() -> DefaultsReport {
    DefaultsReport {
        module: NAME.into(),
        ..DefaultsReport::default()
    }
}

fn label(code: &str, name: &str) -> String {
    format!("{code} {name}")
}

/// What a person reads before and after the wiring: the accounts and the
/// numbering series it sets.
fn applied_lines(receivable: &str, income: &str, series: &[Value]) -> Vec<String> {
    let mut lines = vec![
        format!("receivable account {receivable}"),
        format!("income account {income}"),
    ];
    for row in series {
        lines.push(format!(
            "numbering series {} ({})",
            row["name"].as_str().unwrap_or_default(),
            row["prefix"].as_str().unwrap_or_default()
        ));
    }
    lines
}

inventory::submit! {
    Contribution::new(
        CHART_DEFAULTS,
        "finance/receivables/chart_defaults",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &ChartDefaultsDefinition { defaults: &Wiring },
    )
}
