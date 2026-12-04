//! Ordinary (not opening) unmatch. The matching page and an agent plan call it.
use super::{authorize_op, company, failure, fence, owner, positive_id, require_writable_op};
use crate::{matching, ReconciliationError, MANAGE_MATCHES, MODULE, VIEW};
use bilibi_agent_api::{OperationClient, OperationFuture, WriteHandler};
use bilibi_database::{Error, MutationTransaction};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(super) struct Unmatch;

pub(super) fn schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "match_id", "reason"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "match_id": {"type": "integer", "minimum": 1},
            "reason": {"type": "string", "maxLength": 500, "description": "Why the match is undone."}
        }
    })
}

fn reason(input: &Value) -> Option<&str> {
    input["reason"].as_str()
}

async fn prepare(
    sql: &tokio_postgres::Transaction<'_>,
    scope: &Scope,
    company_id: i64,
    match_id: i64,
    reason: Option<&str>,
) -> crate::Result<()> {
    authorize_op(sql, scope, company_id, MANAGE_MATCHES).await?;
    let found = matching::find(sql, scope.tenant(), company_id, match_id)
        .await?
        .ok_or(ReconciliationError::MatchNotFound)?;
    matching::check_unmatch(sql, scope.tenant(), company_id, &found).await?;
    matching::unmatch_reason(reason).map_err(|error| ReconciliationError::Invalid(vec![error]))?;
    Ok(())
}

impl WriteHandler for Unmatch {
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
            let _owner = owner().map_err(failure)?;
            let company_id = company(input).map_err(failure)?;
            let match_id = positive_id(input, "match_id").map_err(failure)?;
            authorize_op(client, scope, company_id, MANAGE_MATCHES)
                .await
                .map_err(failure)?;
            require_writable_op(client, scope, company_id, false)
                .await
                .map_err(failure)?;
            let sql = client.transaction().ok_or(Error::Internal)?;
            prepare(sql, scope, company_id, match_id, reason(input))
                .await
                .map_err(failure)?;
            let review =
                json!({"company_id": company_id, "match_id": match_id, "reason": reason(input)});
            fence(client, &review, false).await?;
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
            let service = owner().map_err(failure)?;
            let company_id = company(input).map_err(failure)?;
            let match_id = positive_id(input, "match_id").map_err(failure)?;
            let reason = reason(input);
            authorize_op(tx.sql(), scope, company_id, MANAGE_MATCHES)
                .await
                .map_err(failure)?;
            require_writable_op(tx.sql(), scope, company_id, true)
                .await
                .map_err(failure)?;
            prepare(tx.sql(), scope, company_id, match_id, reason)
                .await
                .map_err(failure)?;
            let can_read = match authorize_op(tx.sql(), scope, company_id, VIEW).await {
                Ok(()) => true,
                Err(ReconciliationError::Unauthorized) => false,
                Err(error) => return Err(failure(error)),
            };
            let review = json!({"company_id": company_id, "match_id": match_id, "reason": reason});
            fence(tx.sql(), &review, true).await?;
            let record = service
                .unmatch_on(tx, scope, company_id, match_id, reason)
                .await
                .map_err(failure)?;
            let record = if can_read {
                json!(record)
            } else {
                json!({"id": record.id, "status": record.status})
            };
            Ok(json!({"record": record}).into())
        })
    }
}
