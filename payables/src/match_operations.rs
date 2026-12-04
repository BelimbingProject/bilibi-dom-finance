//! Approving a held bill's match exceptions. The page and an agent plan call
//! the same reviewed write; the transaction-local fence keeps one plan ordered
//! with the other Payables reviews.
use crate::agent_operations::error;
use crate::*;
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Payables>> = OnceLock::new();

pub(super) fn bind(owner: Arc<Payables>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate match approval binding".into()))
}

fn owner() -> Result<&'static Payables> {
    OWNER
        .get()
        .map(Arc::as_ref)
        .ok_or_else(|| Error::Internal.into())
}

fn failure(e: PayablesError) -> bilibi_agent_api::Error {
    error(e, "lines")
}

fn company(input: &Value) -> Result<i64> {
    input["company_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid("company_id", "must identify the current company"))
}

fn document_id(input: &Value) -> Result<i64> {
    input["document_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid("document_id", "is required"))
}

fn approval_of(input: &Value) -> Result<MatchApproval> {
    let held_event_id = input["held_event_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid("held_event_id", "is required"))?;
    Ok(MatchApproval {
        held_event_id,
        reason: input["reason"].as_str().unwrap_or("").to_owned(),
    })
}

fn schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "document_id", "held_event_id", "reason"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "document_id": {"type": "integer", "minimum": 1},
            "held_event_id": {"type": "integer", "minimum": 1, "description": "The held match event the approver reviewed."},
            "reason": {"type": "string", "maxLength": 500, "description": "Why these match exceptions may be posted over."}
        }
    })
}

fn output() -> Value {
    json!({"type": "object"})
}

async fn fence(
    c: &dyn OperationClient,
    facts: &Value,
    consume: bool,
) -> bilibi_agent_api::Result<()> {
    let row = c
        .query_opt(
            "SELECT encode(sha256(convert_to($1,'UTF8')),'hex'),COALESCE(NULLIF(current_setting('finance.payables_reviews',true),''),'[]')::jsonb",
            &[&facts.to_string()],
        )
        .await?
        .ok_or(Error::Internal)?;
    let digest: String = row.get(0);
    let mut pending: Vec<String> =
        serde_json::from_value(row.get(1)).map_err(|_| Error::Internal)?;
    if consume {
        if pending.first() != Some(&digest) {
            return Err(bilibi_agent_api::Error::Backend(Error::Conflict));
        }
        pending.remove(0);
    } else {
        pending.push(digest);
    }
    c.query_opt(
        "SELECT set_config('finance.payables_reviews',$1,true)",
        &[&json!(pending).to_string()],
    )
    .await?;
    Ok(())
}

struct Approve;

impl WriteHandler for Approve {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let approval = approval_of(input).map_err(failure)?;
            let review = owner
                .prepare_match_exception(
                    c,
                    s,
                    company(input).map_err(failure)?,
                    document_id(input).map_err(failure)?,
                    &approval,
                )
                .await
                .map_err(failure)?;
            fence(c, &json!({"input": input, "review": review}), false).await?;
            Ok(json!({"changes": review}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let company = company(input).map_err(failure)?;
            let id = document_id(input).map_err(failure)?;
            let approval = approval_of(input).map_err(failure)?;
            // Recheck the live capability before the fence, so a caller who
            // cannot approve is refused even without a prior preview.
            let review = owner
                .prepare_match_exception(tx.sql(), s, company, id, &approval)
                .await
                .map_err(failure)?;
            fence(tx.sql(), &json!({"input": input, "review": review}), true).await?;
            let record = owner
                .approve_match_exception_on(tx, s, company, id, &approval)
                .await
                .map_err(failure)?;
            Ok(json!({"record": record}).into())
        })
    }
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/payables.match", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions { operations: &[
    Operation {
        key: "finance.payables.match_exception.approve",
        title: "Approve match exceptions",
        summary: "Approve a held bill's match exceptions with the reason and the hold the approver saw, so the next posting may post over them. Separation of duties applies.",
        keywords: &["bill", "match", "approval"],
        capability: APPROVE_MATCH,
        input: schema,
        output,
        handler: Handler::SafeWrite(&Approve),
        channels: Channels::Every,
        step_up: &[],
    },
], guides: &[] }) }
