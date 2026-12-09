//! Agent contract for the intercompany check: one read of a group's company
//! pairs for a month, the same table the page shows.
use crate::agent_operations::{failure, id, owner};
use crate::elimination_types::parse_period;
use crate::{invalid, MODULE};
use bilibi_agent_api::{OperationClient, OperationFuture, ReadHandler};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) fn check_schema() -> Value {
    json!({"type": "object", "required": ["group_id", "period"], "properties": {
        "group_id": {"type": "integer", "minimum": 1},
        "period": {"type": "string", "description": "The month, YYYY-MM"}
    }})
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
            let period = input["period"]
                .as_str()
                .and_then(parse_period)
                .ok_or_else(|| failure(invalid("period", "Choose the month, like 2026-11.")))?;
            let conn = client.sql_client().await?;
            let check = owner()
                .map_err(failure)?
                .intercompany_check_on(conn, scope, group_id, period)
                .await
                .map_err(failure)?;
            Ok(json!({"check": check}).into())
        })
    }
}
