//! Agent contracts for elimination books and entries. A page and an agent call
//! the same operations: the book and entries read, and the writes preview their
//! facts on the plan's transaction before committing there.
use crate::agent_operations::{failure, flag, id, owner, preview_connection, text};
use crate::elimination_store as store;
use crate::elimination_types::{
    parse_period, EntryFilter, EntryStatus, LineRole, LineSide, NewBook, NewEntry, NewEntryLine,
    TemplateChange, TemplateLineChange,
};
use crate::{ConsolidationError, APPROVE, MANAGE, MODULE};
use bilibi_agent_api::{OperationClient, OperationFuture, ReadHandler, WriteHandler};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

async fn authorize_for(
    client: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    capability: &str,
) -> bilibi_agent_api::Result<()> {
    bilibi_authz::authorize_key(client, scope, capability)
        .await
        .map_err(|error| failure(crate::access(error)))
}

fn period(input: &Value, key: &'static str) -> crate::Result<jiff::civil::Date> {
    let text = input[key]
        .as_str()
        .ok_or_else(|| crate::invalid(key, "Choose the month."))?;
    parse_period(text).ok_or_else(|| crate::invalid(key, "Choose the month, like 2026-11."))
}

fn side(input: &Value) -> crate::Result<LineSide> {
    let text = text(input, "side")?;
    LineSide::parse(&text).ok_or_else(|| crate::invalid("side", "Choose debit or credit."))
}

fn template_change(input: &Value) -> crate::Result<TemplateChange> {
    let lines = input["lines"]
        .as_array()
        .ok_or_else(|| crate::invalid("lines", "Keep at least one account line."))?
        .iter()
        .map(|line| {
            Ok(TemplateLineChange {
                line_id: line
                    .get("line_id")
                    .and_then(Value::as_i64)
                    .filter(|id| *id > 0),
                account_code: text(line, "account_code")?,
                side: side(line)?,
                role: line
                    .get("role")
                    .and_then(Value::as_str)
                    .map(|role| {
                        LineRole::parse(role).ok_or_else(|| {
                            crate::invalid("role", "Choose what the line stands for.")
                        })
                    })
                    .transpose()?,
            })
        })
        .collect::<crate::Result<Vec<_>>>()?;
    Ok(TemplateChange {
        template_id: id(input, "template_id")?,
        name: text(input, "name")?,
        active: flag(input, "active"),
        lines,
    })
}

fn new_entry(input: &Value) -> crate::Result<NewEntry> {
    let lines = input["lines"]
        .as_array()
        .ok_or_else(|| crate::invalid("lines", "Fill every line of the template."))?
        .iter()
        .map(|line| {
            Ok(NewEntryLine {
                template_line_id: id(line, "template_line_id")?,
                // An unchosen counterpart reaches the facade, which says what to choose.
                counterpart_member_id: line["counterpart_member_id"].as_i64().unwrap_or(0),
                amount: line.get("amount").and_then(|amount| {
                    amount
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| amount.as_number().map(|n| n.to_string()))
                }),
                side: line.get("side").map(|_| side(line)).transpose()?,
            })
        })
        .collect::<crate::Result<Vec<_>>>()?;
    Ok(NewEntry {
        group_id: id(input, "group_id")?,
        template_id: id(input, "template_id")?,
        period: period(input, "period")?,
        description: text(input, "description")?,
        lines,
    })
}

fn entry_filter(input: &Value) -> crate::Result<EntryFilter> {
    let from = input["from"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(|text| parse_period(text).ok_or_else(|| crate::invalid("from", "Choose a month.")))
        .transpose()?;
    let to = input["to"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(|text| parse_period(text).ok_or_else(|| crate::invalid("to", "Choose a month.")))
        .transpose()?;
    let status = input["status"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(|text| {
            EntryStatus::parse(text).ok_or_else(|| crate::invalid("status", "Choose a status."))
        })
        .transpose()?;
    Ok(EntryFilter {
        group_id: id(input, "group_id")?,
        from,
        to,
        counterpart_company_id: input["counterpart_company_id"]
            .as_i64()
            .filter(|id| *id > 0),
        status,
    })
}

pub(crate) fn group_id_schema() -> Value {
    json!({"type": "object", "required": ["group_id"], "properties": {"group_id": {"type": "integer", "minimum": 1}}})
}

pub(crate) fn entry_list_schema() -> Value {
    json!({"type": "object", "required": ["group_id"], "properties": {
        "group_id": {"type": "integer", "minimum": 1},
        "from": {"type": "string", "description": "First month, YYYY-MM"},
        "to": {"type": "string", "description": "Last month, YYYY-MM"},
        "counterpart_company_id": {"type": "integer", "minimum": 1},
        "status": {"type": "string", "enum": ["prepared", "posted", "reversed"]}
    }})
}

pub(crate) fn book_open_schema() -> Value {
    json!({"type": "object", "required": ["group_id", "name", "currency_code"], "properties": {
        "group_id": {"type": "integer", "minimum": 1},
        "name": {"type": "string", "maxLength": 120},
        "currency_code": {"type": "string", "description": "A code of the currency catalog, like MYR"},
        "minor_units": {"type": "integer", "minimum": 0, "maximum": 4, "description": "Only when the currency list is not installed"}
    }})
}

pub(crate) fn template_update_schema() -> Value {
    json!({"type": "object", "required": ["template_id", "name", "active", "lines"], "properties": {
        "template_id": {"type": "integer", "minimum": 1},
        "name": {"type": "string", "maxLength": 120},
        "active": {"type": "boolean"},
        "lines": {"type": "array", "items": {"type": "object", "required": ["account_code", "side"], "properties": {
            "line_id": {"type": "integer", "minimum": 1, "description": "An existing line; leave out for a new one"},
            "account_code": {"type": "string", "maxLength": 40},
            "side": {"type": "string", "enum": ["debit", "credit"]},
            "role": {"type": "string", "enum": ["income", "expense", "receivable", "payable", "other"], "description": "What the intercompany check compares the line as; an existing line keeps its role when left out"}
        }}}
    }})
}

pub(crate) fn prepare_schema() -> Value {
    json!({"type": "object", "required": ["group_id", "template_id", "period", "description", "lines"], "properties": {
        "group_id": {"type": "integer", "minimum": 1},
        "template_id": {"type": "integer", "minimum": 1},
        "period": {"type": "string", "description": "The month, YYYY-MM"},
        "description": {"type": "string", "maxLength": 240},
        "lines": {"type": "array", "items": {"type": "object", "required": ["template_line_id", "counterpart_member_id"], "properties": {
            "template_line_id": {"type": "integer", "minimum": 1},
            "counterpart_member_id": {"type": "integer"},
            "amount": {"type": "string", "description": "As typed, with thousands commas allowed"},
            "side": {"type": "string", "enum": ["debit", "credit"], "description": "Overrides the template line's side"}
        }}}
    }})
}

pub(crate) fn repeat_schema() -> Value {
    json!({"type": "object", "required": ["group_id", "period"], "properties": {
        "group_id": {"type": "integer", "minimum": 1},
        "period": {"type": "string", "description": "The target month, YYYY-MM"}
    }})
}

pub(crate) fn entry_schema() -> Value {
    json!({"type": "object", "required": ["entry_id"], "properties": {"entry_id": {"type": "integer", "minimum": 1}}})
}

pub(crate) fn reject_schema() -> Value {
    json!({"type": "object", "required": ["entry_id", "reason"], "properties": {
        "entry_id": {"type": "integer", "minimum": 1},
        "reason": {"type": "string", "maxLength": 240}
    }})
}

pub(crate) struct BookRead;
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
            let group_id = id(input, "group_id").map_err(failure)?;
            let conn = client.sql_client().await?;
            let book = owner()
                .map_err(failure)?
                .book_on(conn, scope, group_id)
                .await
                .map_err(failure)?;
            Ok(json!({"book": book}).into())
        })
    }
}

pub(crate) struct EntryList;
impl ReadHandler for EntryList {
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
            let filter = entry_filter(input).map_err(failure)?;
            let conn = client.sql_client().await?;
            let entries = owner()
                .map_err(failure)?
                .list_entries_on(conn, scope, &filter)
                .await
                .map_err(failure)?;
            Ok(json!({"entries": entries}).into())
        })
    }
}

pub(crate) struct OpenBook;
impl WriteHandler for OpenBook {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_work_company(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let group_id = id(input, "group_id").map_err(failure)?;
            let name = text(input, "name").map_err(failure)?;
            let currency_code = text(input, "currency_code").map_err(failure)?;
            let minor_units = input["minor_units"].as_i64();
            let conn = preview_connection(client).await?;
            authorize_for(conn, scope, MANAGE).await?;
            let currency = owner()
                .map_err(failure)?
                .currencies()
                .get(conn, scope, &currency_code)
                .await
                .map_err(|_| {
                    failure(ConsolidationError::Failed(bilibi_database::Error::Internal))
                })?;
            let (currency_code, minor_units) = match currency {
                Some(currency) if currency.withdrawn => {
                    return Err(failure(crate::invalid(
                        "currency_code",
                        "That currency is withdrawn. Choose another.",
                    )));
                }
                Some(currency) => (currency.code, i64::from(currency.minor_units)),
                None => {
                    let installed = owner()
                        .map_err(failure)?
                        .currencies()
                        .is_installed(conn)
                        .await
                        .map_err(|_| {
                            failure(ConsolidationError::Failed(bilibi_database::Error::Internal))
                        })?;
                    if installed {
                        return Err(failure(crate::invalid(
                            "currency_code",
                            "Choose a currency from the list.",
                        )));
                    }
                    let units = minor_units.ok_or_else(|| {
                        failure(crate::invalid(
                            "minor_units",
                            "Enter the currency's decimal places, 0 to 4.",
                        ))
                    })?;
                    if !(0..=4).contains(&units) {
                        return Err(failure(crate::invalid(
                            "minor_units",
                            "Enter 0 to 4 decimal places.",
                        )));
                    }
                    (currency_code.trim().to_ascii_uppercase(), units)
                }
            };
            let group = crate::store::group(conn, scope.tenant(), group_id)
                .await
                .map_err(failure)?
                .ok_or_else(|| failure(ConsolidationError::NotFound))?;
            if store::book(conn, scope.tenant(), group_id)
                .await
                .map_err(failure)?
                .is_some()
            {
                return Err(failure(crate::invalid(
                    "group_id",
                    "This group already has an adjustment book.",
                )));
            }
            if group.adjustment_company_id.is_none() {
                return Err(failure(crate::invalid(
                    "group_id",
                    "Flag one member as the adjustment company before opening its adjustment book.",
                )));
            }
            Ok(json!({"changes": {"group_id": group_id, "name": name,
                "currency_code": currency_code, "minor_units": minor_units}})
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
            let book = owner()
                .map_err(failure)?
                .open_book_on(
                    tx,
                    scope,
                    &NewBook {
                        group_id: id(input, "group_id").map_err(failure)?,
                        name: text(input, "name").map_err(failure)?,
                        currency_code: text(input, "currency_code").map_err(failure)?,
                        minor_units: input["minor_units"].as_i64(),
                    },
                )
                .await
                .map_err(failure)?;
            Ok(json!({"record": book}).into())
        })
    }
}

pub(crate) struct UpdateTemplate;
impl WriteHandler for UpdateTemplate {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_work_company(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let change = template_change(input).map_err(failure)?;
            let conn = preview_connection(client).await?;
            authorize_for(conn, scope, MANAGE).await?;
            let template = store::template(conn, scope.tenant(), change.template_id)
                .await
                .map_err(failure)?
                .ok_or_else(|| failure(ConsolidationError::NotFound))?;
            Ok(json!({"changes": {
                "template_id": template.id, "name": change.name, "active": change.active,
                "lines": change.lines.len(),
            }})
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
            let change = template_change(input).map_err(failure)?;
            let template = owner()
                .map_err(failure)?
                .change_template_on(tx, scope, &change)
                .await
                .map_err(failure)?;
            Ok(json!({"record": template}).into())
        })
    }
}

pub(crate) struct PrepareEntry;
impl WriteHandler for PrepareEntry {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_work_company(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input = new_entry(input).map_err(failure)?;
            let conn = preview_connection(client).await?;
            authorize_for(conn, scope, MANAGE).await?;
            let book = store::book(conn, scope.tenant(), input.group_id)
                .await
                .map_err(failure)?
                .ok_or_else(|| {
                    failure(crate::invalid(
                        "group_id",
                        "Open the group's adjustment book first.",
                    ))
                })?;
            let template = store::template(conn, scope.tenant(), input.template_id)
                .await
                .map_err(failure)?
                .filter(|template| template.book_id == book.id)
                .ok_or_else(|| failure(ConsolidationError::NotFound))?;
            if !template.active {
                return Err(failure(crate::invalid(
                    "template_id",
                    "This template is turned off.",
                )));
            }
            if store::entry_of_month(conn, book.id, template.id, input.period)
                .await
                .map_err(failure)?
                .is_some()
            {
                return Err(failure(crate::invalid(
                    "period",
                    "This template already has an entry for that month. Reverse it to correct it.",
                )));
            }
            Ok(json!({"changes": {
                "group_id": input.group_id, "template_id": template.id,
                "period": input.period.to_string(), "description": input.description,
                "lines": input.lines.len(),
            }})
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
            let input = new_entry(input).map_err(failure)?;
            let entry = owner()
                .map_err(failure)?
                .prepare_entry_on(tx, scope, &input)
                .await
                .map_err(failure)?;
            Ok(json!({"record": entry}).into())
        })
    }
}

pub(crate) struct RepeatMonth;
impl WriteHandler for RepeatMonth {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_work_company(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let group_id = id(input, "group_id").map_err(failure)?;
            let period = period(input, "period").map_err(failure)?;
            let conn = preview_connection(client).await?;
            authorize_for(conn, scope, MANAGE).await?;
            let book = store::book(conn, scope.tenant(), group_id)
                .await
                .map_err(failure)?
                .ok_or_else(|| {
                    failure(crate::invalid(
                        "group_id",
                        "Open the group's adjustment book first.",
                    ))
                })?;
            let source = store::latest_period_before(conn, book.id, period)
                .await
                .map_err(failure)?
                .ok_or_else(|| {
                    failure(crate::invalid(
                        "period",
                        "There is no earlier month to repeat.",
                    ))
                })?;
            let entries = store::entries_of_month(conn, scope.tenant(), book.id, source)
                .await
                .map_err(failure)?;
            Ok(json!({"changes": {
                "group_id": group_id, "period": period.to_string(),
                "from_period": source.to_string(), "entries": entries.len(),
            }})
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
            let group_id = id(input, "group_id").map_err(failure)?;
            let period = period(input, "period").map_err(failure)?;
            let entries = owner()
                .map_err(failure)?
                .repeat_month_on(tx, scope, group_id, period)
                .await
                .map_err(failure)?;
            Ok(json!({"records": entries}).into())
        })
    }
}

pub(crate) struct PostEntry;
impl WriteHandler for PostEntry {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_work_company(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let entry_id = id(input, "entry_id").map_err(failure)?;
            let conn = preview_connection(client).await?;
            authorize_for(conn, scope, APPROVE).await?;
            let entry = store::entry(conn, scope.tenant(), entry_id)
                .await
                .map_err(failure)?
                .ok_or_else(|| failure(ConsolidationError::NotFound))?;
            if entry.status != "prepared" {
                return Err(failure(crate::invalid(
                    "base",
                    "Only a prepared entry can be posted.",
                )));
            }
            Ok(json!({"changes": {"entry_id": entry_id, "status": "posted"}}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let entry = owner()
                .map_err(failure)?
                .post_entry_on(tx, scope, id(input, "entry_id").map_err(failure)?)
                .await
                .map_err(failure)?;
            Ok(json!({"record": entry}).into())
        })
    }
}

pub(crate) struct ReverseEntry;
impl WriteHandler for ReverseEntry {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_work_company(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let entry_id = id(input, "entry_id").map_err(failure)?;
            let conn = preview_connection(client).await?;
            authorize_for(conn, scope, APPROVE).await?;
            let entry = store::entry(conn, scope.tenant(), entry_id)
                .await
                .map_err(failure)?
                .ok_or_else(|| failure(ConsolidationError::NotFound))?;
            if entry.status != "posted" {
                return Err(failure(crate::invalid(
                    "base",
                    "Only a posted entry can be reversed.",
                )));
            }
            Ok(json!({"changes": {"entry_id": entry_id, "reverses": entry.lines.len()}}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let entry = owner()
                .map_err(failure)?
                .reverse_entry_on(tx, scope, id(input, "entry_id").map_err(failure)?)
                .await
                .map_err(failure)?;
            Ok(json!({"record": entry}).into())
        })
    }
}

pub(crate) struct RejectEntry;
impl WriteHandler for RejectEntry {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_work_company(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let entry_id = id(input, "entry_id").map_err(failure)?;
            let reason = text(input, "reason").map_err(failure)?;
            let conn = preview_connection(client).await?;
            authorize_for(conn, scope, APPROVE).await?;
            let entry = store::entry(conn, scope.tenant(), entry_id)
                .await
                .map_err(failure)?
                .ok_or_else(|| failure(ConsolidationError::NotFound))?;
            if entry.status != "prepared" {
                return Err(failure(crate::invalid(
                    "base",
                    "Only a prepared entry can be discarded.",
                )));
            }
            Ok(
                json!({"changes": {"entry_id": entry_id, "status": "discarded",
                "reason": reason}})
                .into(),
            )
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let entry = owner()
                .map_err(failure)?
                .reject_entry_on(
                    tx,
                    scope,
                    id(input, "entry_id").map_err(failure)?,
                    &text(input, "reason").map_err(failure)?,
                )
                .await
                .map_err(failure)?;
            Ok(json!({"record": entry}).into())
        })
    }
}
