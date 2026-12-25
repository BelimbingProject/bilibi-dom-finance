//! Agent and page contracts for Cash Flow, Changes in Equity, Cash Flow
//! Classifications, and Issuing Management Report Snapshots (ADR 01).
use crate::{
    authorize,
    cash_flow::{self, CashFlowClassification},
    issued, json as encode, Issue, Period, Reports, ReportsError, CASH_FLOW_CLASSIFICATIONS, ISSUE,
    MODULE, VIEW,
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
use std::{
    collections::{BTreeMap, HashSet},
    sync::{Arc, OnceLock},
};

static OWNER: OnceLock<Arc<Reports>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Reports>) -> Result<(), RegistryError> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate statement operations".into()))
}

fn owner() -> bilibi_agent_api::Result<&'static Reports> {
    Ok(OWNER.get().ok_or(Error::Internal)?)
}

pub(crate) fn refusal(error: ReportsError) -> bilibi_agent_api::Error {
    match error {
        ReportsError::Unauthorized => bilibi_agent_api::Error::Forbidden,
        ReportsError::CompanyNotFound
        | ReportsError::ReportNotFound
        | ReportsError::AccountNotFound => bilibi_agent_api::Error::NotFound,
        ReportsError::Failed(err) => err.into(),
        ReportsError::Ledger(bilibi_finance_ledger::LedgerError::Invalid(fields))
            if !fields.is_empty() =>
        {
            let mut errors = bilibi_agent_api::schema::FieldErrors::new();
            for field in fields {
                errors
                    .entry(field.field.to_owned())
                    .or_default()
                    .push(field.message);
            }
            bilibi_agent_api::Error::InvalidInput(errors)
        }
        other => bilibi_agent_api::invalid("base", other.to_string()),
    }
}

fn company_id(scope: &Scope, input: &Value) -> bilibi_agent_api::Result<OrganisationId> {
    let id = bilibi_finance_ledger::company_input::target(scope, input)?;
    OrganisationId::new(id)
        .map_err(|_| bilibi_agent_api::invalid("company_id", "Choose a company."))
}

fn parse_periods(input: &Value) -> bilibi_agent_api::Result<Vec<Period>> {
    let items = input["periods"]
        .as_array()
        .filter(|arr| (1..=4).contains(&arr.len()))
        .ok_or_else(|| bilibi_agent_api::invalid("periods", "Choose 1 to 4 periods."))?;
    let mut periods = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let from: Date = item["from"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| {
                bilibi_agent_api::invalid(&format!("periods.{index}.from"), "Enter a start date.")
            })?;
        let to: Date = item["to"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| {
                bilibi_agent_api::invalid(&format!("periods.{index}.to"), "Enter an end date.")
            })?;
        if from > to {
            return Err(bilibi_agent_api::invalid(
                &format!("periods.{index}.to"),
                "End date must be on or after start date.",
            ));
        }
        periods.push(Period { from, to });
    }
    Ok(periods)
}

fn parse_dates(input: &Value) -> bilibi_agent_api::Result<Vec<Date>> {
    let items = input["dates"]
        .as_array()
        .filter(|arr| (1..=4).contains(&arr.len()))
        .ok_or_else(|| bilibi_agent_api::invalid("dates", "Choose 1 to 4 dates."))?;
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            item.as_str().and_then(|s| s.parse().ok()).ok_or_else(|| {
                bilibi_agent_api::invalid(&format!("dates.{index}"), "Enter a date.")
            })
        })
        .collect()
}

fn through_entry(input: &Value) -> bilibi_agent_api::Result<Option<i64>> {
    match &input["through_entry_number"] {
        Value::Null => Ok(None),
        Value::Number(n) => match n.as_i64() {
            Some(v) if v >= 0 => Ok(Some(v)),
            _ => Err(bilibi_agent_api::invalid(
                "through_entry_number",
                "Enter a non-negative entry number.",
            )),
        },
        _ => Err(bilibi_agent_api::invalid(
            "through_entry_number",
            "Enter a non-negative entry number.",
        )),
    }
}

fn parse_issue(input: &Value) -> bilibi_agent_api::Result<Issue> {
    match input["kind"].as_str() {
        Some("profit_and_loss") => Ok(Issue::ProfitAndLoss(parse_periods(input)?)),
        Some("balance_sheet") => Ok(Issue::BalanceSheet(parse_dates(input)?)),
        Some("cash_position") => Ok(Issue::CashPosition(parse_dates(input)?)),
        Some("cash_flow") => Ok(Issue::CashFlow(parse_periods(input)?)),
        Some("changes_in_equity") => Ok(Issue::ChangesInEquity(parse_periods(input)?)),
        Some("trial_balance") => {
            let as_of: Date = input["as_of"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| bilibi_agent_api::invalid("as_of", "Enter an as-of date."))?;
            Ok(Issue::TrialBalance(as_of))
        }
        _ => Err(bilibi_agent_api::invalid(
            "kind",
            "Choose a valid statement kind.",
        )),
    }
}

async fn fence(
    client: &dyn OperationClient,
    setting: &str,
    review: &Value,
    consume: bool,
) -> bilibi_agent_api::Result<()> {
    let encoded = review.to_string();
    let row = client
        .query_opt(
            &format!(
                "SELECT encode(sha256(convert_to($1,'UTF8')),'hex'), \
                 COALESCE(NULLIF(current_setting('{setting}',true),''),'[]')::jsonb"
            ),
            &[&encoded],
        )
        .await?
        .ok_or(Error::Internal)?;
    let hash: String = row.get(0);
    let mut pending: Vec<String> =
        serde_json::from_value(row.get(1)).map_err(|_| Error::Internal)?;
    if consume {
        if pending.first() != Some(&hash) {
            return Err(bilibi_agent_api::Error::Backend(
                bilibi_database::Error::Conflict,
            ));
        }
        pending.remove(0);
    } else {
        pending.push(hash);
    }
    client
        .query_opt(
            &format!("SELECT set_config('{setting}',$1,true)"),
            &[&json!(pending).to_string()],
        )
        .await?;
    Ok(())
}

struct CashFlowRead;
impl ReadHandler for CashFlowRead {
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
            let periods = parse_periods(input)?;
            let through = through_entry(input)?;
            let sql = client.sql_client().await?;
            authorize(sql, scope, company.get(), VIEW)
                .await
                .map_err(refusal)?;
            let (report, _, _, _) = owner()?
                .cash_flow_read(sql, scope, company.get(), &periods, through)
                .await
                .map_err(refusal)?;
            Ok(encode(&report).map_err(refusal)?.into())
        })
    }
}

struct ProfitAndLossRead;
impl ReadHandler for ProfitAndLossRead {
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
            let periods = parse_periods(input)?;
            let through = through_entry(input)?;
            let view =
                bilibi_finance_ledger::DimensionView::from_input(input).map_err(|errors| {
                    refusal(ReportsError::Ledger(
                        bilibi_finance_ledger::LedgerError::Invalid(errors),
                    ))
                })?;
            let sql = client.sql_client().await?;
            authorize(sql, scope, company.get(), VIEW)
                .await
                .map_err(refusal)?;
            let report = owner()?
                .profit_and_loss_view(sql, scope, company.get(), &periods, through, &view)
                .await
                .map_err(refusal)?;
            Ok(encode(&report).map_err(refusal)?.into())
        })
    }
}

struct EquityRead;
impl ReadHandler for EquityRead {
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
            let periods = parse_periods(input)?;
            let through = through_entry(input)?;
            let sql = client.sql_client().await?;
            authorize(sql, scope, company.get(), VIEW)
                .await
                .map_err(refusal)?;
            let (report, _, _) = owner()?
                .changes_in_equity_read(sql, scope, company.get(), &periods, through)
                .await
                .map_err(refusal)?;
            Ok(encode(&report).map_err(refusal)?.into())
        })
    }
}

struct Classifications;
impl ReadHandler for Classifications {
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
            let sql = client.sql_client().await?;
            authorize(sql, scope, company.get(), VIEW)
                .await
                .map_err(refusal)?;
            let (configured, accounts, unmatched_codes) = owner()?
                .cash_flow_classifications_read(sql, scope, company.get())
                .await
                .map_err(refusal)?;
            Ok(json!({
                "configured": configured,
                "accounts": accounts,
                "unmatched_codes": unmatched_codes,
            })
            .into())
        })
    }
}

async fn check_company_writable(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    capability: &str,
    lock: bool,
) -> bilibi_agent_api::Result<()> {
    bilibi_company::authorize_work_target(client, scope, company_id, capability).await?;
    bilibi_company::require_writable(client, scope, company_id, lock)
        .await
        .map(|_| ())
        .map_err(|error| match error {
            bilibi_company::WriteError::NotFound => bilibi_agent_api::Error::NotFound,
            bilibi_company::WriteError::Archived => {
                bilibi_agent_api::invalid("base", "This company is archived and read-only.")
            }
            bilibi_company::WriteError::Access(e) => bilibi_agent_api::Error::Backend(e),
            _ => bilibi_agent_api::Error::Backend(Error::Internal),
        })
}

async fn review_classifications(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
    lock: bool,
) -> bilibi_agent_api::Result<(OrganisationId, Value, Value)> {
    let company = company_id(scope, input)?;
    check_company_writable(client, scope, company.get(), MANAGE_ACCOUNTS, lock).await?;
    let before = owner()?
        .settings
        .get(
            client,
            scope,
            Target::Company(company),
            CASH_FLOW_CLASSIFICATIONS,
        )
        .await?
        .value;
    let items = input["classifications"].as_array().ok_or_else(|| {
        bilibi_agent_api::invalid(
            "classifications",
            "Provide a list of account classifications.",
        )
    })?;
    let mut errors: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut normalized = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let code = item["account"].as_str().unwrap_or_default().trim();
        if code.is_empty() || code.chars().count() > 50 {
            errors
                .entry(format!("classifications.{index}.account"))
                .or_default()
                .push("Enter an account code with 1 to 50 characters.".into());
        } else if !seen.insert(code.to_owned()) {
            errors
                .entry(format!("classifications.{index}.account"))
                .or_default()
                .push("Each account can be classified only once.".into());
        }
        let class = item["classification"]
            .as_str()
            .and_then(CashFlowClassification::parse);
        if class.is_none() {
            errors
                .entry(format!("classifications.{index}.classification"))
                .or_default()
                .push("Choose a valid cash flow classification.".into());
        }
        if let Some(class) = class {
            normalized.push(json!({"account": code, "classification": class.as_str()}));
        }
    }
    if !errors.is_empty() {
        return Err(bilibi_agent_api::Error::InvalidInput(errors));
    }
    let after = Value::Array(normalized);
    if !cash_flow::valid_classifications(&after) {
        return Err(bilibi_agent_api::invalid(
            "classifications",
            "Provide valid unique account classifications.",
        ));
    }
    Ok((company, json!({"before": before, "after": after}), after))
}

impl WriteHandler for Classifications {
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
            let lock = client.transaction().is_some();
            let (_, review, _) = review_classifications(client, scope, input, lock).await?;
            fence(client, "finance.report_cash_flow_reviews", &review, false).await?;
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let (company, review, after) =
                review_classifications(tx.sql(), scope, input, true).await?;
            fence(tx.sql(), "finance.report_cash_flow_reviews", &review, true).await?;
            owner()?
                .settings
                .put(
                    tx,
                    scope,
                    Target::Company(company),
                    CASH_FLOW_CLASSIFICATIONS,
                    after.clone(),
                )
                .await?;
            Ok(json!({"classifications": after}).into())
        })
    }
}

struct ClassificationUpdate;
async fn review_classification_update(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
    lock: bool,
) -> bilibi_agent_api::Result<(OrganisationId, Value, Value)> {
    let company = company_id(scope, input)?;
    check_company_writable(client, scope, company.get(), MANAGE_ACCOUNTS, lock).await?;
    let code = input["account"].as_str().unwrap_or_default().trim();
    if code.is_empty() || code.chars().count() > 50 {
        return Err(bilibi_agent_api::invalid(
            "account",
            "Enter an account code with 1 to 50 characters.",
        ));
    }
    let chosen = input["classification"].as_str().unwrap_or_default().trim();
    if chosen != "default" && CashFlowClassification::parse(chosen).is_none() {
        return Err(bilibi_agent_api::invalid(
            "classification",
            "Choose a valid cash flow classification.",
        ));
    }
    let before = owner()?
        .settings
        .get(
            client,
            scope,
            Target::Company(company),
            CASH_FLOW_CLASSIFICATIONS,
        )
        .await?
        .value;
    let mut items = before.as_array().cloned().unwrap_or_default();
    items.retain(|item| item["account"].as_str().map(str::trim) != Some(code));
    if chosen != "default" {
        items.push(json!({"account": code, "classification": chosen}));
    }
    let after = Value::Array(items);
    if !cash_flow::valid_classifications(&after) {
        return Err(bilibi_agent_api::invalid(
            "classifications",
            "Provide valid unique account classifications.",
        ));
    }
    Ok((company, json!({"before": before, "after": after}), after))
}

impl WriteHandler for ClassificationUpdate {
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
            let lock = client.transaction().is_some();
            let (_, review, _) = review_classification_update(client, scope, input, lock).await?;
            fence(
                client,
                "finance.report_cash_flow_update_reviews",
                &review,
                false,
            )
            .await?;
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let (company, review, after) =
                review_classification_update(tx.sql(), scope, input, true).await?;
            fence(
                tx.sql(),
                "finance.report_cash_flow_update_reviews",
                &review,
                true,
            )
            .await?;
            owner()?
                .settings
                .put(
                    tx,
                    scope,
                    Target::Company(company),
                    CASH_FLOW_CLASSIFICATIONS,
                    after.clone(),
                )
                .await?;
            Ok(json!({"classifications": after}).into())
        })
    }
}

struct IssueWrite;
async fn build_checked_issue_payload(
    client: &dyn OperationClient,
    sql: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    input: &Value,
    lock: bool,
) -> bilibi_agent_api::Result<(i64, issued::IssuedPayload, Value)> {
    let company = company_id(scope, input)?.get();
    let issue = parse_issue(input)?;
    let through = through_entry(input)?;
    let expected = input["expected_fingerprint"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let owner = owner()?;
    authorize(sql, scope, company, ISSUE)
        .await
        .map_err(refusal)?;
    check_company_writable(client, scope, company, ISSUE, lock).await?;
    let payload = owner
        .build_issued_payload(sql, scope, company, &issue, through)
        .await
        .map_err(refusal)?;
    if let Some(fp) = expected {
        if fp != payload.fingerprint {
            return Err(bilibi_agent_api::Error::Backend(
                bilibi_database::Error::Conflict,
            ));
        }
    }
    let mut review = json!({
        "company_id": company,
        "kind": payload.kind,
        "through_entry_number": payload.through_entry_number,
        "fingerprint": payload.fingerprint,
    });
    if payload.kind == "cash_flow" {
        if let Some(ambiguous) = payload
            .content
            .get("ambiguous_entries")
            .and_then(Value::as_array)
            .filter(|entries| !entries.is_empty())
        {
            review["ambiguous_entries"] = json!(ambiguous);
        }
    }
    Ok((company, payload, review))
}

impl WriteHandler for IssueWrite {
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
            let lock = client.transaction().is_some();
            let (_, _, review) = if let Some(tx) = client.transaction() {
                build_checked_issue_payload(tx, tx, scope, input, lock).await?
            } else {
                let sql = client.sql_client().await?;
                build_checked_issue_payload(client, sql, scope, input, false).await?
            };
            fence(client, "finance.report_issue_reviews", &review, false).await?;
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let (company, payload, review) =
                build_checked_issue_payload(tx.sql(), tx.sql(), scope, input, true).await?;
            fence(tx.sql(), "finance.report_issue_reviews", &review, true).await?;
            let stored = owner()?
                .insert_issued_payload_on(tx, scope, company, payload)
                .await
                .map_err(refusal)?;
            Ok(encode(&stored).map_err(refusal)?.into())
        })
    }
}

struct IssuedList;
impl ReadHandler for IssuedList {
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
            let after = input["after"].as_i64().unwrap_or(0);
            if after < 0 {
                return Err(bilibi_agent_api::invalid(
                    "after",
                    "Enter a non-negative id.",
                ));
            }
            let kind = input["kind"].as_str().filter(|s| !s.trim().is_empty());
            let sql = client.sql_client().await?;
            authorize(sql, scope, company.get(), VIEW)
                .await
                .map_err(refusal)?;
            let (records, next_after) = issued::list_summaries(
                sql,
                scope.tenant(),
                company.get(),
                kind,
                after,
                crate::conversion::KIND,
            )
            .await?;
            Ok(json!({"records": records, "next_after": next_after}).into())
        })
    }
}

struct IssuedGet;
impl ReadHandler for IssuedGet {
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
            let report_id = input["report_id"]
                .as_i64()
                .filter(|id| *id > 0)
                .ok_or_else(|| bilibi_agent_api::invalid("report_id", "Choose a report."))?;
            let sql = client.sql_client().await?;
            let stored = owner()?
                .get_issued_report_on(sql, scope, company.get(), report_id)
                .await
                .map_err(refusal)?;
            Ok(encode(&stored).map_err(refusal)?.into())
        })
    }
}

fn company_schema() -> Value {
    let mut s = json!({"type":"object","required":["company_id"],"properties":{"company_id":{"type":"integer","minimum":1}}});
    bilibi_finance_ledger::company_input::optional(&mut s);
    s
}
fn periods_schema() -> Value {
    let mut s = company_schema();
    s["required"] = json!(["periods"]);
    s["properties"]["periods"] = json!({"type":"array","items":{"type":"object","required":["from","to"],"properties":{"from":{"type":"string","format":"date"},"to":{"type":"string","format":"date"}}}});
    s["properties"]["through_entry_number"] = json!({"type":"integer","minimum":0,"nullable":true});
    s
}
fn profit_and_loss_schema() -> Value {
    let mut s = periods_schema();
    let extra = bilibi_finance_ledger::dimension_input_schema(json!({}), true);
    if let (Some(properties), Some(extra)) = (s["properties"].as_object_mut(), extra.as_object()) {
        properties.extend(extra.clone());
    }
    s
}
fn set_classifications_schema() -> Value {
    let mut s = company_schema();
    s["required"] = json!(["classifications"]);
    s["properties"]["classifications"] = json!({"type":"array","items":{"type":"object","required":["account","classification"],"properties":{"account":{"type":"string","maxLength":50},"classification":{"type":"string","enum":["operating_working_capital","non_cash_adjustment","investing","financing","cash_and_cash_equivalents","excluded"]}}}});
    s
}
fn update_classification_schema() -> Value {
    let mut s = company_schema();
    s["required"] = json!(["account", "classification"]);
    s["properties"]["account"] = json!({"type":"string","maxLength":50});
    s["properties"]["classification"] = json!({"type":"string","enum":["default","operating_working_capital","non_cash_adjustment","investing","financing","cash_and_cash_equivalents","excluded"]});
    s
}
fn issue_schema() -> Value {
    let mut s = company_schema();
    s["required"] = json!(["kind"]);
    s["properties"]["kind"] = json!({"type":"string","enum":["profit_and_loss","balance_sheet","cash_position","cash_flow","changes_in_equity","trial_balance"]});
    s["properties"]["periods"] = json!({"type":"array","items":{"type":"object","required":["from","to"],"properties":{"from":{"type":"string","format":"date"},"to":{"type":"string","format":"date"}}}});
    s["properties"]["dates"] = json!({"type":"array","items":{"type":"string","format":"date"}});
    s["properties"]["as_of"] = json!({"type":"string","format":"date"});
    s["properties"]["through_entry_number"] = json!({"type":"integer","minimum":0,"nullable":true});
    s["properties"]["expected_fingerprint"] =
        json!({"type":"string","maxLength":128,"nullable":true});
    s
}
fn issued_list_schema() -> Value {
    let mut s = company_schema();
    s["properties"]["kind"] = json!({"type":"string","nullable":true});
    s["properties"]["after"] = json!({"type":"integer","minimum":0,"nullable":true});
    s
}
fn issued_get_schema() -> Value {
    let mut s = company_schema();
    s["required"] = json!(["report_id"]);
    s["properties"]["report_id"] = json!({"type":"integer","minimum":1});
    s
}
fn output() -> Value {
    json!({"type":"object"})
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/reports.statement-operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation { key: "finance.reports.profit_and_loss.get", title: "Read profit and loss", summary: "Read income and expense by section for 1 to 4 periods, excluding year-end closing entries. Narrow to some values of an analytical dimension (dimension, values, include_untagged) and, for one period, split into a column per value with breakdown; the No value column holds untagged lines so the columns add up to the total. header.dimensions names the columns.", keywords: &["profit and loss", "income statement", "cost center", "dimension", "are we making money", "sales and costs this month"], capability: VIEW, input: profit_and_loss_schema, output, handler: Handler::Read(&ProfitAndLossRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.cash_flow.get", title: "Read statement of cash flows", summary: "Read the indirect statement of cash flows (MFRS 107 / IAS 7) for 1 to 4 periods, reconciled to opening and closing cash.", keywords: &["cash flow", "mfrs 107", "ias 7"], capability: VIEW, input: periods_schema, output, handler: Handler::Read(&CashFlowRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.changes_in_equity.get", title: "Read statement of changes in equity", summary: "Read opening equity, profit or loss, closing transfers, other movements and closing equity for 1 to 4 periods.", keywords: &["equity", "retained earnings"], capability: VIEW, input: periods_schema, output, handler: Handler::Read(&EquityRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.cash_flow_classifications.get", title: "Read cash flow classifications", summary: "Read each chart account's effective and default cash flow classification.", keywords: &["cash flow", "classification"], capability: VIEW, input: company_schema, output, handler: Handler::Read(&Classifications), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.cash_flow_classifications.set", title: "Set cash flow classifications", summary: "Replace the company's explicit cash flow classifications by account code.", keywords: &["cash flow", "classification"], capability: MANAGE_ACCOUNTS, input: set_classifications_schema, output, handler: Handler::SafeWrite(&Classifications), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.cash_flow_classifications.update", title: "Update one cash flow classification", summary: "Set or reset one account's cash flow classification without replacing unrelated overrides.", keywords: &["cash flow", "classification"], capability: MANAGE_ACCOUNTS, input: update_classification_schema, output, handler: Handler::SafeWrite(&ClassificationUpdate), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.issue", title: "Issue a report snapshot", summary: "Issue an immutable snapshot of profit and loss, balance sheet, cash position, cash flow, changes in equity or trial balance.", keywords: &["snapshot", "issue"], capability: ISSUE, input: issue_schema, output, handler: Handler::SafeWrite(&IssueWrite), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.issued.list", title: "List issued reports", summary: "List issued management report snapshots for the company, 100 at a time.", keywords: &["snapshot"], capability: VIEW, input: issued_list_schema, output, handler: Handler::Read(&IssuedList), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.reports.issued.get", title: "Read an issued report", summary: "Read an immutable issued management report snapshot without recomputing it.", keywords: &["snapshot"], capability: VIEW, input: issued_get_schema, output, handler: Handler::Read(&IssuedGet), channels: Channels::Every, step_up: &[] },
    ],
    guides: &[],
}) }
