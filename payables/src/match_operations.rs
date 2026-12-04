//! Approving a held bill's match exceptions. The page and an agent plan call
//! the same reviewed write; the transaction-local fence keeps one plan ordered
//! with the other Payables reviews.
use crate::agent_operations::{authorize_on, error, fence};
use crate::*;
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Payables>> = OnceLock::new();
const KEY: &str = "finance.payables.match_exception.approve";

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

async fn can_read(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
) -> bilibi_agent_api::Result<bool> {
    match authorize_on(c, s, company, VIEW).await {
        Ok(()) => Ok(true),
        Err(PayablesError::Unauthorized) => Ok(false),
        Err(error) => Err(failure(error)),
    }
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
            let company = company(input).map_err(failure)?;
            let id = document_id(input).map_err(failure)?;
            let approval = approval_of(input).map_err(failure)?;
            let review = owner
                .prepare_match_exception(c, s, company, id, &approval)
                .await
                .map_err(failure)?;
            let can_read = can_read(c, s, company).await?;
            fence(
                c,
                &json!({"operation": KEY, "input": input, "review": review}),
                false,
            )
            .await?;
            let review = if can_read {
                review
            } else {
                json!({"document_id": id, "held_event_id": approval.held_event_id, "outcome": "exception_approved"})
            };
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
            let can_read = can_read(tx.sql(), s, company).await?;
            fence(
                tx.sql(),
                &json!({"operation": KEY, "input": input, "review": review}),
                true,
            )
            .await?;
            let record = owner
                .approve_match_exception_on(tx, s, company, id, &approval)
                .await
                .map_err(failure)?;
            let record = if can_read {
                json!(record)
            } else {
                json!({"id": record.id, "held_event_id": approval.held_event_id, "outcome": "exception_approved"})
            };
            Ok(json!({"record": record}).into())
        })
    }
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/payables.match", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions { operations: &[
    Operation {
        key: KEY,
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
