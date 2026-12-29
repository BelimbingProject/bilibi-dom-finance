//! Agent contract for the intercompany check: one read of a group's company
//! pairs for a run of months, the same table the page shows.
use crate::agent_operations::{failure, id, owner};
use crate::elimination_types::parse_period;
use crate::MODULE;
use bilibi_agent_api::{OperationClient, OperationFuture, ReadHandler};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) fn check_schema() -> Value {
    json!({"type": "object", "required": ["group_id"], "properties": {
        "group_id": {"type": "integer", "minimum": 1},
        "from": {"type": "string", "description": "First month, YYYY-MM"},
        "to": {"type": "string", "description": "Last month, YYYY-MM"},
        "period": {"type": "string", "description": "One month, YYYY-MM, when from and to are omitted"}
    }})
}

fn month_end(input: &Value, key: &'static str) -> crate::Result<Option<jiff::civil::Date>> {
    let Some(text) = input.get(key).and_then(Value::as_str).map(str::trim) else {
        return Ok(None);
    };
    if text.is_empty() {
        return Ok(None);
    }
    parse_period(text)
        .map(Some)
        .ok_or_else(|| crate::invalid(key, "Choose a month, like 2026-11."))
}

fn month_pair(input: &Value) -> crate::Result<(jiff::civil::Date, jiff::civil::Date)> {
    let from = month_end(input, "from")?;
    let to = month_end(input, "to")?;
    let period = month_end(input, "period")?;
    let (from, to) = match (from, to, period) {
        (Some(from), Some(to), _) => (from, to),
        (Some(from), None, _) => (from, from),
        (None, Some(to), _) => (to, to),
        (None, None, Some(period)) => (period, period),
        (None, None, None) => {
            return Err(crate::invalid("from", "Choose the months, like 2026-11."))
        }
    };
    if from > to {
        return Err(crate::invalid(
            "to",
            "Choose an end month on or after the start month.",
        ));
    }
    Ok((from, to))
}

pub(crate) struct IntercompanyCheckRead;
impl ReadHandler for IntercompanyCheckRead {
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
            let (from, to) = month_pair(input).map_err(failure)?;
            let conn = client.sql_client().await?;
            let check = owner()
                .map_err(failure)?
                .intercompany_check_on(conn, scope, group_id, from, to)
                .await
                .map_err(failure)?;
            Ok(json!({"check": check}).into())
        })
    }
}
