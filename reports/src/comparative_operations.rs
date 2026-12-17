//! Agent and page contracts for fiscal comparatives and saved column layouts
//! (ADR 01).
use crate::{
    comparatives, configuration::COMPARATIVE_LAYOUTS, statement_operations::refusal, Column,
    ColumnSpec, ComparativeKind, ComparativeLayout, ComparativeRequest, ConsolidatedRequest,
    Reports, MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, ReadHandler,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::MANAGE_ACCOUNTS;
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_party_ids::OrganisationId;
use bilibi_settings::Target;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Reports>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Reports>) -> Result<(), RegistryError> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate comparative operations".into()))
}

fn owner() -> bilibi_agent_api::Result<&'static Reports> {
    Ok(OWNER.get().ok_or(Error::Internal)?)
}

fn company_id(scope: &Scope, input: &Value) -> bilibi_agent_api::Result<OrganisationId> {
    let id = bilibi_finance_ledger::company_input::target(scope, input)?;
    OrganisationId::new(id)
        .map_err(|_| bilibi_agent_api::invalid("company_id", "Choose a company."))
}

fn report_kind(input: &Value) -> bilibi_agent_api::Result<ComparativeKind> {
    input["report"]
        .as_str()
        .and_then(ComparativeKind::parse)
        .ok_or_else(|| {
            bilibi_agent_api::invalid("report", "Choose the profit and loss or the balance sheet.")
        })
}

fn anchor(input: &Value) -> bilibi_agent_api::Result<Date> {
    input["anchor"]
        .as_str()
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| bilibi_agent_api::invalid("anchor", "Enter a date."))
}

fn member_date(input: &Value, field: &'static str) -> bilibi_agent_api::Result<Option<Date>> {
    match input[field].as_str() {
        Some(text) => text
            .parse()
            .map(Some)
            .map_err(|_| bilibi_agent_api::invalid(field, "Enter a date.")),
        None => Ok(None),
    }
}

fn through_entry(input: &Value) -> bilibi_agent_api::Result<Option<i64>> {
    match &input["through_entry_number"] {
        Value::Null => Ok(None),
        Value::Number(number) => match number.as_i64() {
            Some(value) if value >= 0 => Ok(Some(value)),
            _ => Err(bilibi_agent_api::invalid(
                "through_entry_number",
                "Enter 0 or more.",
            )),
        },
        _ => Err(bilibi_agent_api::invalid(
            "through_entry_number",
            "Enter 0 or more.",
        )),
    }
}

fn columns(input: &Value, report: ComparativeKind) -> bilibi_agent_api::Result<Vec<ColumnSpec>> {
    let columns: Vec<ColumnSpec> =
        serde_json::from_value(input["columns"].clone()).map_err(|_| {
            bilibi_agent_api::invalid(
                "columns",
                "Give each column a kind: actual, budget, difference, percent or average.",
            )
        })?;
    comparatives::columns_refused(report, &columns)
        .map_err(|message| bilibi_agent_api::invalid("columns", message))?;
    Ok(columns)
}

async fn resolved_columns(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    report: ComparativeKind,
    input: &Value,
) -> bilibi_agent_api::Result<Vec<ColumnSpec>> {
    if let Some(name) = input["layout"].as_str() {
        let saved = owner()?
            .saved_layouts_on(client.sql_client().await?, scope, company)
            .await
            .map_err(refusal)?;
        return saved
            .into_iter()
            .find(|layout| layout.name == name && layout.report == report)
            .map(|layout| layout.columns)
            .ok_or_else(|| bilibi_agent_api::invalid("layout", "Choose a saved layout."));
    }
    columns(input, report)
}

fn layout_input(input: &Value) -> bilibi_agent_api::Result<ComparativeLayout> {
    let name = input["name"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty() && name.chars().count() <= 100)
        .ok_or_else(|| {
            bilibi_agent_api::invalid("name", "Enter a layout name with 1 to 100 characters.")
        })?;
    let report = report_kind(input)?;
    Ok(ComparativeLayout {
        name: name.to_owned(),
        report,
        columns: columns(input, report)?,
    })
}

async fn before(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
) -> bilibi_agent_api::Result<Vec<ComparativeLayout>> {
    owner()?
        .saved_layouts_on(client.sql_client().await?, scope, company)
        .await
        .map_err(refusal)
}

struct ComparativeRead;
impl ReadHandler for ComparativeRead {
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
            let report = report_kind(input)?;
            let request = ComparativeRequest {
                report,
                anchor: anchor(input)?,
                columns: resolved_columns(client, scope, company.get(), report, input).await?,
                layout: input["layout"].as_str().map(str::to_owned),
            };
            let statement = owner()?
                .comparative_on(
                    client.sql_client().await?,
                    scope,
                    company.get(),
                    &request,
                    through_entry(input)?,
                )
                .await
                .map_err(refusal)?;
            let statement = match statement {
                crate::ComparativeStatement::Profit(report) => {
                    json!({"report": "profit_and_loss", "statement": report})
                }
                crate::ComparativeStatement::Balance(report) => {
                    json!({"report": "balance_sheet", "statement": report})
                }
            };
            Ok(statement.into())
        })
    }
}

struct LayoutList;
impl ReadHandler for LayoutList {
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
            let layouts = before(client, scope, company.get()).await?;
            Ok(json!({"layouts": layouts}).into())
        })
    }
}

struct LayoutSave;
impl WriteHandler for LayoutSave {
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
            let layout = layout_input(input)?;
            let before = before(client, scope, company.get()).await?;
            Ok(json!({"before": before, "after": layout}).into())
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
            let layout = layout_input(input)?;
            // The company lock serializes Finance writes, as the sections' own.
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
            let mut layouts = owner()?
                .saved_layouts_on(tx.sql(), scope, company.get())
                .await
                .map_err(refusal)?;
            match layouts
                .iter_mut()
                .find(|saved| saved.name == layout.name && saved.report == layout.report)
            {
                Some(saved) => *saved = layout.clone(),
                None => {
                    if layouts.len() >= 64 {
                        return Err(bilibi_agent_api::invalid(
                            "name",
                            "Remove a saved layout before keeping another.",
                        ));
                    }
                    layouts.push(layout.clone());
                }
            }
            owner()?
                .settings
                .put(
                    tx,
                    scope,
                    Target::Company(company),
                    COMPARATIVE_LAYOUTS,
                    serde_json::to_value(&layouts).map_err(|_| Error::Internal)?,
                )
                .await?;
            Ok(json!({"layout": layout}).into())
        })
    }
}

struct ConsolidatedRead;
impl ReadHandler for ConsolidatedRead {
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
            let report = report_kind(input)?;
            let group_id = input["group_id"]
                .as_i64()
                .filter(|id| *id > 0)
                .ok_or_else(|| {
                    bilibi_agent_api::invalid("group_id", "Choose a consolidation group.")
                })?;
            let members = input["members"].as_bool().unwrap_or(false)
                || (input["columns"].is_null() && input["layout"].is_null());
            let (columns, layout) = if members {
                (Vec::new(), None)
            } else {
                (
                    resolved_columns(client, scope, company.get(), report, input).await?,
                    input["layout"].as_str().map(str::to_owned),
                )
            };
            let member_from = member_date(input, "member_from")?;
            let member_to = member_date(input, "member_to")?;
            let member_window =
                match report {
                    ComparativeKind::ProfitAndLoss => {
                        match (member_from, member_to) {
                            (Some(from), Some(to)) => Some(Column::Period { from, to }),
                            (None, None) => None,
                            (Some(_), None) => return Err(bilibi_agent_api::invalid(
                                "member_to",
                                "Enter both the member window's start and end dates, or neither.",
                            )),
                            (None, Some(_)) => return Err(bilibi_agent_api::invalid(
                                "member_from",
                                "Enter both the member window's start and end dates, or neither.",
                            )),
                        }
                    }
                    ComparativeKind::BalanceSheet => {
                        if member_from.is_some() {
                            return Err(bilibi_agent_api::invalid(
                                "member_from",
                                "The balance sheet takes only the member window's end date.",
                            ));
                        }
                        member_to.map(|as_of| Column::AsOf { as_of })
                    }
                };
            let request = ConsolidatedRequest {
                group_id,
                company_id: company.get(),
                report,
                anchor: anchor(input)?,
                columns,
                layout,
                member_window,
            };
            let statement = owner()?
                .consolidated_on(client, scope, &request)
                .await
                .map_err(refusal)?;
            let statement = match statement {
                crate::ComparativeStatement::Profit(report) => {
                    json!({"report": "profit_and_loss", "statement": report})
                }
                crate::ComparativeStatement::Balance(report) => {
                    json!({"report": "balance_sheet", "statement": report})
                }
            };
            Ok(statement.into())
        })
    }
}

fn company_schema() -> Value {
    let mut s = json!({"type":"object","required":["company_id"],"properties":{"company_id":{"type":"integer","minimum":1}}});
    bilibi_finance_ledger::company_input::optional(&mut s);
    s
}
fn columns_schema() -> Value {
    json!({"type":"array","items":{"type":"object","required":["kind"],"properties":{
        "kind":{"type":"string","enum":["actual","budget","difference","percent","average"]},
        "fiscal_offset":{"type":"integer","minimum":-20,"maximum":0},
        "period":{"type":"string","maxLength":8},
        "mode":{"type":"string","enum":["periodic","ytd"]},
        "left":{"type":"integer","minimum":1},
        "right":{"type":"integer","minimum":1},
        "source":{"type":"integer","minimum":1},
        "months":{"type":"integer","minimum":1,"maximum":24,"nullable":true}}}})
}
fn read_schema() -> Value {
    let mut schema = company_schema();
    schema["required"] = json!(["report", "anchor"]);
    schema["properties"]["report"] =
        json!({"type":"string","enum":["profit_and_loss","balance_sheet"]});
    schema["properties"]["anchor"] = json!({"type":"string","format":"date"});
    schema["properties"]["columns"] = columns_schema();
    schema["properties"]["layout"] = json!({"type":"string","maxLength":100});
    schema["properties"]["through_entry_number"] =
        json!({"type":"integer","minimum":0,"nullable":true});
    schema
}
fn save_schema() -> Value {
    let mut schema = company_schema();
    schema["required"] = json!(["name", "report", "columns"]);
    schema["properties"]["name"] = json!({"type":"string","maxLength":100});
    schema["properties"]["report"] =
        json!({"type":"string","enum":["profit_and_loss","balance_sheet"]});
    schema["properties"]["columns"] = columns_schema();
    schema
}
fn consolidated_schema() -> Value {
    let mut schema = company_schema();
    schema["required"] = json!(["group_id", "report", "anchor"]);
    schema["properties"]["group_id"] = json!({"type":"integer","minimum":1});
    schema["properties"]["report"] =
        json!({"type":"string","enum":["profit_and_loss","balance_sheet"]});
    schema["properties"]["anchor"] = json!({"type":"string","format":"date"});
    schema["properties"]["columns"] = columns_schema();
    schema["properties"]["layout"] = json!({"type":"string","maxLength":100});
    schema["properties"]["members"] = json!({"type":"boolean"});
    schema["properties"]["member_from"] = json!({"type":"string","format":"date"});
    schema["properties"]["member_to"] = json!({"type":"string","format":"date"});
    schema
}
fn output() -> Value {
    json!({"type":"object"})
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/reports.comparative-operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation { key: "finance.reports.comparatives.get", title: "Read a comparative report", summary: "Read the profit and loss or balance sheet with fiscal-year relative columns (BASE, BASE-1, ...), up to 12 monthly columns, year to date, prior fiscal year total or year-end, and calculated difference, percent and months-elapsed average columns. Give columns or a saved layout.", keywords: &["comparative", "prior year", "fiscal year", "column"], capability: VIEW, input: read_schema, output, handler: Handler::Read(&ComparativeRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.consolidated.get", title: "Read a consolidated report", summary: "Read a consolidation group's profit and loss or balance sheet over the group sum: one column per full member, the adjustment company's column and the group total, or fiscal comparative columns of a layout over the group total. Equity-accounted associates are named, never summed line by line.", keywords: &["consolidation", "group", "subsidiary", "consolidated"], capability: VIEW, input: consolidated_schema, output, handler: Handler::Read(&ConsolidatedRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.comparative_layout.list", title: "List saved column layouts", summary: "List the company's saved comparative column layouts.", keywords: &["comparative", "layout"], capability: VIEW, input: company_schema, output, handler: Handler::Read(&LayoutList), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.comparative_layout.save", title: "Save a column layout", summary: "Keep a named comparative column layout for a report, replacing that report's layout of the same name.", keywords: &["comparative", "layout"], capability: MANAGE_ACCOUNTS, input: save_schema, output, handler: Handler::SafeWrite(&LayoutSave), channels: Channels::Every, step_up: &[] },
    ],
    guides: &[],
}) }
