//! Agent and page contracts for budget books (ADR 01): read a company's
//! budget for a fiscal year or a range of its months, and keep, remove or
//! import its lines.
use crate::{
    statement_operations::refusal, BudgetImportRow, BudgetLineInput, Reports, MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, ReadHandler,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::MutationTransaction;
use bilibi_finance_ledger::{Money, MANAGE_ACCOUNTS};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_party_ids::OrganisationId;
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::str::FromStr;
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Reports>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Reports>) -> Result<(), RegistryError> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate budget operations".into()))
}

fn owner() -> bilibi_agent_api::Result<&'static Reports> {
    OWNER
        .get()
        .map(Arc::as_ref)
        .ok_or(bilibi_agent_api::Error::Backend(
            bilibi_database::Error::Internal,
        ))
}

fn company_id(input: &Value) -> bilibi_agent_api::Result<OrganisationId> {
    input["company_id"]
        .as_i64()
        .and_then(|id| OrganisationId::new(id).ok())
        .ok_or_else(|| bilibi_agent_api::invalid("company_id", "Choose a company."))
}

fn fiscal_year(input: &Value) -> bilibi_agent_api::Result<i64> {
    input["fiscal_year_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| bilibi_agent_api::invalid("fiscal_year_id", "Choose a fiscal year."))
}

fn account(input: &Value) -> bilibi_agent_api::Result<i64> {
    input["account_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| bilibi_agent_api::invalid("account_id", "Choose an account."))
}

fn decimal(value: &Value) -> Option<Decimal> {
    match value {
        Value::String(text) => {
            Money::ungrouped(text).and_then(|text| Decimal::from_str(&text).ok())
        }
        Value::Number(number) => Decimal::from_str(&number.to_string()).ok(),
        _ => None,
    }
}

fn annual(input: &Value) -> bilibi_agent_api::Result<Option<Decimal>> {
    match input.get("annual") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => decimal(value)
            .map(Some)
            .ok_or_else(|| bilibi_agent_api::invalid("annual", "Enter a number, like 1,250.00.")),
    }
}

fn months(value: &Value) -> bilibi_agent_api::Result<Vec<Decimal>> {
    value
        .as_array()
        .ok_or_else(|| bilibi_agent_api::invalid("months", "Give one amount per month."))?
        .iter()
        .map(|amount| {
            decimal(amount).ok_or_else(|| {
                bilibi_agent_api::invalid("months", "Each month is a number, like 1,250.00.")
            })
        })
        .collect()
}

fn line_input(input: &Value) -> bilibi_agent_api::Result<BudgetLineInput> {
    Ok(BudgetLineInput {
        fiscal_year_id: fiscal_year(input)?,
        account_id: account(input)?,
        annual: annual(input)?,
        phases: input
            .get("months")
            .filter(|value| !value.is_null())
            .map(months)
            .transpose()?,
    })
}

fn import_rows(input: &Value) -> bilibi_agent_api::Result<Vec<BudgetImportRow>> {
    input["rows"]
        .as_array()
        .ok_or_else(|| bilibi_agent_api::invalid("rows", "Give the budget lines to import."))?
        .iter()
        .map(|row| {
            let account = row["account"]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .ok_or_else(|| {
                    bilibi_agent_api::invalid("rows", "Each row names its account by code or name.")
                })?
                .to_owned();
            let annual = match row.get("annual") {
                None | Some(Value::Null) => None,
                Some(value) => decimal(value).map(Some).ok_or_else(|| {
                    bilibi_agent_api::invalid("rows", "Each annual amount is a number.")
                })?,
            };
            let phases = row
                .get("months")
                .filter(|value| !value.is_null())
                .map(|value| {
                    value
                        .as_array()
                        .ok_or_else(|| {
                            bilibi_agent_api::invalid("rows", "Months are a list of amounts.")
                        })?
                        .iter()
                        .map(|amount| match amount {
                            Value::Null => Ok(None),
                            other => decimal(other).map(Some).ok_or_else(|| {
                                bilibi_agent_api::invalid(
                                    "rows",
                                    "Each month is a number or empty.",
                                )
                            }),
                        })
                        .collect::<bilibi_agent_api::Result<Vec<Option<Decimal>>>>()
                })
                .transpose()?;
            Ok(BudgetImportRow {
                account,
                annual,
                phases,
            })
        })
        .collect()
}

struct BookRead;
impl ReadHandler for BookRead {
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
            let company = company_id(input)?;
            bilibi_company::authorize_work_target(client, scope, company.get(), VIEW).await?;
            let book = owner()?
                .budget_book_on(
                    client.sql_client().await?,
                    scope,
                    company.get(),
                    fiscal_year(input)?,
                )
                .await
                .map_err(refusal)?;
            Ok(json!({"book": book}).into())
        })
    }
}

struct FiguresRead;
impl ReadHandler for FiguresRead {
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
            let company = company_id(input)?;
            bilibi_company::authorize_work_target(client, scope, company.get(), VIEW).await?;
            let month = |key: &str| input[key].as_i64().and_then(|m| u8::try_from(m).ok());
            let figures = owner()?
                .budget_figures_on(
                    client.sql_client().await?,
                    scope,
                    company.get(),
                    fiscal_year(input)?,
                    month("from_month"),
                    month("to_month"),
                )
                .await
                .map_err(refusal)?;
            Ok(json!({"figures": figures}).into())
        })
    }
}

struct LineSave;
impl WriteHandler for LineSave {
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
            let company = company_id(input)?;
            bilibi_company::authorize_work_target(client, scope, company.get(), MANAGE_ACCOUNTS)
                .await?;
            let line = line_input(input)?;
            Ok(json!({
                "company_id": company.get(),
                "fiscal_year_id": line.fiscal_year_id,
                "account_id": line.account_id,
                "annual": line.annual.map(|amount| amount.to_string()),
                "months": line.phases.as_ref().map(|phases| {
                    phases.iter().map(Decimal::to_string).collect::<Vec<_>>()
                }),
            })
            .into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company_id(input)?;
            let line = line_input(input)?;
            let saved = owner()?
                .save_budget_line_on(tx, scope, company.get(), &line)
                .await
                .map_err(refusal)?;
            Ok(json!({"line": saved}).into())
        })
    }
}

struct LineRemove;
impl WriteHandler for LineRemove {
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
            let company = company_id(input)?;
            bilibi_company::authorize_work_target(client, scope, company.get(), MANAGE_ACCOUNTS)
                .await?;
            Ok(json!({
                "company_id": company.get(),
                "fiscal_year_id": fiscal_year(input)?,
                "account_id": account(input)?,
                "removes": true,
            })
            .into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company_id(input)?;
            let account_id = account(input)?;
            owner()?
                .remove_budget_line_on(tx, scope, company.get(), fiscal_year(input)?, account_id)
                .await
                .map_err(refusal)?;
            Ok(json!({"removed": account_id}).into())
        })
    }
}

struct ImportSave;
impl WriteHandler for ImportSave {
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
            let company = company_id(input)?;
            bilibi_company::authorize_work_target(client, scope, company.get(), MANAGE_ACCOUNTS)
                .await?;
            let rows = import_rows(input)?;
            Ok(json!({
                "company_id": company.get(),
                "fiscal_year_id": fiscal_year(input)?,
                "rows": rows.len(),
                "accounts": rows.iter().take(20).map(|row| row.account.clone()).collect::<Vec<_>>(),
            })
            .into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company_id(input)?;
            let rows = import_rows(input)?;
            let kept = owner()?
                .import_budget_on(tx, scope, company.get(), fiscal_year(input)?, &rows)
                .await
                .map_err(refusal)?;
            Ok(json!({"rows": kept}).into())
        })
    }
}

fn company_schema() -> Value {
    json!({"type":"object","required":["company_id","fiscal_year_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "fiscal_year_id":{"type":"integer","minimum":1}}})
}
fn line_schema() -> Value {
    let mut schema = company_schema();
    schema["required"] = json!(["company_id", "fiscal_year_id", "account_id"]);
    schema["properties"]["account_id"] = json!({"type":"integer","minimum":1});
    schema["properties"]["annual"] = json!({"type":"string","description":"The annual amount; phased evenly when months is absent."});
    schema["properties"]["months"] = json!({"type":"array","items":{"type":"string"},"description":"One amount per fiscal month; their total becomes the annual amount."});
    schema
}
fn remove_schema() -> Value {
    let mut schema = line_schema();
    schema["required"] = json!(["company_id", "fiscal_year_id", "account_id"]);
    if let Some(properties) = schema["properties"].as_object_mut() {
        properties.remove("annual");
        properties.remove("months");
    }
    schema
}
fn figures_schema() -> Value {
    let mut schema = company_schema();
    schema["properties"]["from_month"] = json!({"type":"integer","minimum":1,"maximum":24});
    schema["properties"]["to_month"] = json!({"type":"integer","minimum":1,"maximum":24});
    schema
}
fn import_schema() -> Value {
    let mut schema = company_schema();
    schema["required"] = json!(["company_id", "fiscal_year_id", "rows"]);
    schema["properties"]["rows"] = json!({"type":"array","items":{
        "type":"object","required":["account"],"properties":{
            "account":{"type":"string","maxLength":200},
            "annual":{"type":"string"},
            "months":{"type":"array","items":{"type":"string","nullable":true}}}}});
    schema
}

fn output() -> Value {
    json!({"type":"object"})
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/reports.budget-operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation { key: "finance.reports.budget.get", title: "Read a budget book", summary: "Read one company's budget for a fiscal year: a line per account with its annual amount and monthly phasing, in the book's money.", keywords: &["budget", "plan"], capability: VIEW, input: company_schema, output, handler: Handler::Read(&BookRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.budget.figures.get", title: "Read budget figures", summary: "Read one company's budget figures by account for a range of fiscal months: the range's amount, the year-to-date amount and the annual amount, with totals.", keywords: &["budget", "figures"], capability: VIEW, input: figures_schema, output, handler: Handler::Read(&FiguresRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.budget.line.save", title: "Keep a budget line", summary: "Keep one account's budget: an annual amount phased evenly, or explicit monthly amounts whose total becomes the annual amount.", keywords: &["budget"], capability: MANAGE_ACCOUNTS, input: line_schema, output, handler: Handler::SafeWrite(&LineSave), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.budget.line.remove", title: "Remove a budget line", summary: "Remove one account's budget line from a fiscal year's budget.", keywords: &["budget"], capability: MANAGE_ACCOUNTS, input: remove_schema, output, handler: Handler::SafeWrite(&LineRemove), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.budget.import", title: "Import budget lines", summary: "Keep many budget lines in one write, naming each account by code or name; all rows are checked first, so one bad row changes nothing.", keywords: &["budget", "import", "CSV"], capability: MANAGE_ACCOUNTS, input: import_schema, output, handler: Handler::SafeWrite(&ImportSave), channels: Channels::Every, step_up: &[] },
    ],
    guides: &[],
}) }
