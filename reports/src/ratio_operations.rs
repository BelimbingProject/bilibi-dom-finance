//! Agent and page contracts for the report ratio rows and dated share counts
//! (ADR 01).
use crate::{
    configuration::{RATIO_ROWS, SHARE_COUNTS},
    ratios::{self, RatioRow, ShareCount},
    Reports, MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, ReadHandler,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::{Money, MANAGE_ACCOUNTS};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_party_ids::OrganisationId;
use bilibi_settings::Target;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Reports>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Reports>) -> Result<(), RegistryError> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate ratio operations".into()))
}

fn owner() -> bilibi_agent_api::Result<&'static Reports> {
    Ok(OWNER.get().ok_or(Error::Internal)?)
}

fn company_id(scope: &Scope, input: &Value) -> bilibi_agent_api::Result<OrganisationId> {
    let id = bilibi_finance_ledger::company_input::target(scope, input)?;
    OrganisationId::new(id)
        .map_err(|_| bilibi_agent_api::invalid("company_id", "Choose a company."))
}

async fn rows(
    client: &dyn OperationClient,
    scope: &Scope,
    company: OrganisationId,
) -> bilibi_agent_api::Result<Vec<RatioRow>> {
    let value = owner()?
        .settings
        .get(
            client.sql_client().await?,
            scope,
            Target::Company(company),
            RATIO_ROWS,
        )
        .await
        .map_err(|_| Error::Internal)?
        .value;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

async fn counts(
    client: &dyn OperationClient,
    scope: &Scope,
    company: OrganisationId,
) -> bilibi_agent_api::Result<Vec<ShareCount>> {
    let value = owner()?
        .settings
        .get(
            client.sql_client().await?,
            scope,
            Target::Company(company),
            SHARE_COUNTS,
        )
        .await
        .map_err(|_| Error::Internal)?
        .value;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

async fn chart_checked(
    client: &dyn OperationClient,
    scope: &Scope,
    company: OrganisationId,
    rows: &[RatioRow],
) -> bilibi_agent_api::Result<()> {
    let accounts = owner()?
        .ledger
        .list_accounts_for_on(client, scope, company.get(), MANAGE_ACCOUNTS)
        .await
        .map_err(|_| Error::Internal)?;
    ratios::accounts_refused(rows, &accounts)
        .map_err(|message| bilibi_agent_api::invalid("ratios", message))
}

async fn lock_company(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: OrganisationId,
) -> bilibi_agent_api::Result<()> {
    let row = tx
        .sql()
        .query_opt(
            "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE NOWAIT",
            &[&scope.tenant(), &company.get()],
        )
        .await
        .map_err(bilibi_database::Error::from)?
        .ok_or(bilibi_agent_api::Error::NotFound)?;
    if row.get::<_, String>(0) == "archived" {
        return Err(bilibi_agent_api::invalid(
            "base",
            "This company is archived and read-only.",
        ));
    }
    Ok(())
}

fn ratio_input(input: &Value) -> bilibi_agent_api::Result<Vec<RatioRow>> {
    let rows: Vec<RatioRow> = serde_json::from_value(input["ratios"].clone()).map_err(|_| {
        bilibi_agent_api::invalid(
            "ratios",
            "Give each ratio a name, a report, a format, a numerator and a denominator.",
        )
    })?;
    ratios::rows_refused(&rows).map_err(|message| bilibi_agent_api::invalid("ratios", message))?;
    Ok(rows)
}

fn share_input(input: &Value) -> bilibi_agent_api::Result<Vec<ShareCount>> {
    let mut typed = input["share_counts"].clone();
    for count in typed.as_array_mut().into_iter().flatten() {
        if let Some(plain) = count["shares"].as_str().and_then(Money::ungrouped) {
            count["shares"] = json!(plain);
        }
    }
    let counts: Vec<ShareCount> = serde_json::from_value(typed).map_err(|_| {
        bilibi_agent_api::invalid(
            "share_counts",
            "Give each share count a date and a number of shares, such as 3,150,003.",
        )
    })?;
    ratios::share_counts_refused(&counts)
        .map_err(|message| bilibi_agent_api::invalid("share_counts", message))?;
    Ok(counts)
}

struct RatiosRead;
impl ReadHandler for RatiosRead {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company_id(scope, input)?;
            bilibi_company::authorize_work_target(client, scope, company.get(), VIEW).await?;
            Ok(json!({
                "ratios": rows(client, scope, company).await?,
                "share_counts": counts(client, scope, company).await?,
                "starting_set": ratios::starting_json(),
            })
            .into())
        })
    }
}

struct RatiosSave;
impl WriteHandler for RatiosSave {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company_id(scope, input)?;
            bilibi_company::authorize_work_target(client, scope, company.get(), MANAGE_ACCOUNTS)
                .await?;
            let before = rows(client, scope, company).await?;
            let after = ratio_input(input)?;
            chart_checked(client, scope, company, &after).await?;
            Ok(json!({"before": before, "after": after}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company_id(scope, input)?;
            bilibi_company::authorize_work_target(tx.sql(), scope, company.get(), MANAGE_ACCOUNTS)
                .await?;
            lock_company(tx, scope, company).await?;
            let ratios = ratio_input(input)?;
            chart_checked(tx.sql(), scope, company, &ratios).await?;
            owner()?
                .settings
                .put(
                    tx,
                    scope,
                    Target::Company(company),
                    RATIO_ROWS,
                    serde_json::to_value(&ratios).map_err(|_| Error::Internal)?,
                )
                .await?;
            Ok(json!({"ratios": ratios}).into())
        })
    }
}

struct ShareCountsSave;
impl WriteHandler for ShareCountsSave {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company_id(scope, input)?;
            bilibi_company::authorize_work_target(client, scope, company.get(), MANAGE_ACCOUNTS)
                .await?;
            let before = counts(client, scope, company).await?;
            let after = share_input(input)?;
            Ok(json!({"before": before, "after": after}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company_id(scope, input)?;
            bilibi_company::authorize_work_target(tx.sql(), scope, company.get(), MANAGE_ACCOUNTS)
                .await?;
            lock_company(tx, scope, company).await?;
            let counts = share_input(input)?;
            owner()?
                .settings
                .put(
                    tx,
                    scope,
                    Target::Company(company),
                    SHARE_COUNTS,
                    serde_json::to_value(&counts).map_err(|_| Error::Internal)?,
                )
                .await?;
            Ok(json!({"share_counts": counts}).into())
        })
    }
}

fn company_schema() -> Value {
    let mut s = json!({"type":"object","required":["company_id"],"properties":{"company_id":{"type":"integer","minimum":1}}});
    bilibi_finance_ledger::company_input::optional(&mut s);
    s
}
fn ratios_schema() -> Value {
    let mut schema = company_schema();
    schema["required"] = json!(["ratios"]);
    schema["properties"]["ratios"] = json!({"type":"array","items":{"type":"object","required":["name","report","format","numerator","denominator"],"properties":{
        "name":{"type":"string","maxLength":100},
        "report":{"type":"string","enum":["profit_and_loss","balance_sheet"]},
        "format":{"type":"string","enum":["percent","ratio","days","per_share"]},
        "numerator":{"type":"string","maxLength":500},
        "denominator":{"type":"string","maxLength":500}}}});
    schema
}
fn shares_schema() -> Value {
    let mut schema = company_schema();
    schema["required"] = json!(["share_counts"]);
    schema["properties"]["share_counts"] = json!({"type":"array","items":{"type":"object","required":["from","shares"],"properties":{
        "from":{"type":"string","format":"date"},
        "shares":{"type":"string","maxLength":30}}}});
    schema
}
fn output() -> Value {
    json!({"type":"object"})
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/reports.ratio-operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation { key: "finance.reports.ratios.get", title: "Read ratio rows", summary: "Read the company's ratio rows, its dated share counts and the starting set SBG's reports use.", keywords: &["ratio", "EPS", "days"], capability: VIEW, input: company_schema, output, handler: Handler::Read(&RatiosRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.ratios.set", title: "Set ratio rows", summary: "Replace the company's ratio rows: each a name, the report it is shown under, its format and its numerator and denominator formulas over account ranges or statement lines.", keywords: &["ratio", "formula"], capability: MANAGE_ACCOUNTS, input: ratios_schema, output, handler: Handler::SafeWrite(&RatiosSave), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.share_counts.set", title: "Set share counts", summary: "Replace the company's dated share counts, which EPS uses as of each column's end.", keywords: &["share", "EPS"], capability: MANAGE_ACCOUNTS, input: shares_schema, output, handler: Handler::SafeWrite(&ShareCountsSave), channels: Channels::Every, step_up: &[] },
    ],
    guides: &[],
}) }
