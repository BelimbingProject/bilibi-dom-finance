//! Agent and page contracts for fiscal comparatives and saved column layouts
//! (ADR 01).
use crate::{
    comparatives, configuration::COMPARATIVE_LAYOUTS, ColumnSpec, ComparativeKind,
    ComparativeLayout, ComparativeRequest, Reports, MODULE, VIEW,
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

fn company_id(input: &Value) -> bilibi_agent_api::Result<OrganisationId> {
    input["company_id"]
        .as_i64()
        .and_then(|id| OrganisationId::new(id).ok())
        .ok_or_else(|| bilibi_agent_api::invalid("company_id", "Choose a company."))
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

fn columns(input: &Value) -> bilibi_agent_api::Result<Vec<ColumnSpec>> {
    let columns: Vec<ColumnSpec> =
        serde_json::from_value(input["columns"].clone()).map_err(|_| {
            bilibi_agent_api::invalid(
                "columns",
                "Give each column a kind: actual, difference, percent or average.",
            )
        })?;
    comparatives::columns_refused(&columns)
        .map_err(|message| bilibi_agent_api::invalid("columns", message))?;
    Ok(columns)
}

async fn resolved_columns(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    input: &Value,
) -> bilibi_agent_api::Result<Vec<ColumnSpec>> {
    if let Some(name) = input["layout"].as_str() {
        let saved = owner()?
            .saved_layouts_on(client.sql_client().await?, scope, company)
            .await
            .map_err(|_| Error::Internal)?;
        return saved
            .into_iter()
            .find(|layout| layout.name == name)
            .map(|layout| layout.columns)
            .ok_or_else(|| bilibi_agent_api::invalid("layout", "Choose a saved layout."));
    }
    columns(input)
}

fn layout_input(input: &Value) -> bilibi_agent_api::Result<ComparativeLayout> {
    let name = input["name"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty() && name.chars().count() <= 100)
        .ok_or_else(|| {
            bilibi_agent_api::invalid("name", "Enter a layout name with 1 to 100 characters.")
        })?;
    Ok(ComparativeLayout {
        name: name.to_owned(),
        report: report_kind(input)?,
        columns: columns(input)?,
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
        .map_err(|_| bilibi_agent_api::Error::Backend(Error::Internal))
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
            let company = company_id(input)?;
            bilibi_company::authorize_work_target(client, scope, company.get(), VIEW).await?;
            let report = report_kind(input)?;
            let request = ComparativeRequest {
                report,
                anchor: anchor(input)?,
                columns: resolved_columns(client, scope, company.get(), input).await?,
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
                .map_err(|error| match error {
                    crate::ReportsError::Ledger(bilibi_finance_ledger::LedgerError::Invalid(
                        fields,
                    )) if !fields.is_empty() => {
                        let mut errors = bilibi_agent_api::schema::FieldErrors::new();
                        for field in fields {
                            errors
                                .entry(field.field.to_owned())
                                .or_default()
                                .push(field.message);
                        }
                        bilibi_agent_api::Error::InvalidInput(errors)
                    }
                    crate::ReportsError::Unauthorized => bilibi_agent_api::Error::Forbidden,
                    _ => Error::Internal.into(),
                })?;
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
            let company = company_id(input)?;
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
            let company = company_id(input)?;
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
            let company = company_id(input)?;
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
                .map_err(|_| Error::Internal)?;
            match layouts.iter_mut().find(|saved| saved.name == layout.name) {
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

fn company_schema() -> Value {
    json!({"type":"object","required":["company_id"],"properties":{"company_id":{"type":"integer","minimum":1}}})
}
fn columns_schema() -> Value {
    json!({"type":"array","items":{"type":"object","required":["kind"],"properties":{
        "kind":{"type":"string","enum":["actual","difference","percent","average"]},
        "fiscal_offset":{"type":"integer","minimum":-20,"maximum":0},
        "period":{"type":"string","maxLength":8},
        "mode":{"type":"string","enum":["periodic","ytd"]},
        "left":{"type":"integer","minimum":1},
        "right":{"type":"integer","minimum":1},
        "source":{"type":"integer","minimum":1},
        "months":{"type":"integer","minimum":1,"maximum":12,"nullable":true}}}})
}
fn read_schema() -> Value {
    let mut schema = company_schema();
    schema["required"] = json!(["company_id", "report", "anchor"]);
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
    schema["required"] = json!(["company_id", "name", "report", "columns"]);
    schema["properties"]["name"] = json!({"type":"string","maxLength":100});
    schema["properties"]["report"] =
        json!({"type":"string","enum":["profit_and_loss","balance_sheet"]});
    schema["properties"]["columns"] = columns_schema();
    schema
}
fn output() -> Value {
    json!({"type":"object"})
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/reports.comparative-operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation { key: "finance.reports.comparatives.get", title: "Read a comparative report", summary: "Read the profit and loss or balance sheet with fiscal-year relative columns (BASE, BASE-1, ...), up to 12 monthly columns, year to date, prior fiscal year total or year-end, and calculated difference, percent and months-elapsed average columns. Give columns or a saved layout.", keywords: &["comparative", "prior year", "fiscal year", "column"], capability: VIEW, input: read_schema, output, handler: Handler::Read(&ComparativeRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.comparative_layout.list", title: "List saved column layouts", summary: "List the company's saved comparative column layouts.", keywords: &["comparative", "layout"], capability: VIEW, input: company_schema, output, handler: Handler::Read(&LayoutList), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.comparative_layout.save", title: "Save a column layout", summary: "Keep a named comparative column layout for a report, replacing the layout of the same name.", keywords: &["comparative", "layout"], capability: MANAGE_ACCOUNTS, input: save_schema, output, handler: Handler::SafeWrite(&LayoutSave), channels: Channels::Every, step_up: &[] },
    ],
    guides: &[],
}) }
