//! Ordinary (not opening) unmatch. The matching page and an agent plan call it.
use super::{authorize_op, company, failure, fence, owner, positive_id, require_writable_op};
use crate::{
    authorize_match_details, matching, MatchStatus, PageOptions, ReconciliationError,
    MANAGE_MATCHES, MODULE,
};
use bilibi_agent_api::{OperationClient, OperationFuture, ReadHandler, WriteHandler};
use bilibi_database::{Error, MutationTransaction};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(super) struct Unmatch;
pub(super) struct ListStanding;

pub(super) fn list_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "bank_account_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "bank_account_id": {"type": "integer", "minimum": 1},
            "limit": {"type": "integer", "minimum": 1, "maximum": 500},
            "after": {"type": "integer", "minimum": 1, "description": "Use next_after from the previous page, even if that page contains no standing matches."}
        }
    })
}

impl ReadHandler for ListStanding {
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
            let company_id = company(input).map_err(failure)?;
            let bank_account_id = positive_id(input, "bank_account_id").map_err(failure)?;
            let page = PageOptions {
                limit: input["limit"].as_i64(),
                after: input["after"].as_i64(),
            };
            let sql = client.sql_client().await?;
            let matches = owner()
                .map_err(failure)?
                .list_matches_on(sql, scope, company_id, bank_account_id, &page)
                .await
                .map_err(failure)?;
            let next_after = matches
                .last()
                .filter(|_| matches.len() as i64 == page.limit.unwrap_or(100))
                .map(|row| row.id);
            let records: Vec<_> = matches.iter()
                .filter(|row| row.status == MatchStatus::Matched)
                .map(|row| {
                    let (amount, functional_amount) = row.amounts();
                    json!({
                        "id": row.id,
                        "match_number": row.match_number,
                        "matched_at": row.matched_at.to_string(),
                        "note": row.note,
                        "statement_line_count": row.statement_line_ids.len(),
                        "entry_numbers": row.entries.iter().map(|entry| entry.entry_number).collect::<Vec<_>>(),
                        "opening_items": row.opening_items.iter().map(|item| &item.source_id).collect::<Vec<_>>(),
                        "amount": amount.to_string(),
                        "functional_amount": functional_amount.to_string(),
                    })
                }).collect();
            Ok(json!({"records": records, "next_after": next_after}).into())
        })
    }
}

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
    can_read: bool,
) -> crate::Result<()> {
    authorize_op(sql, scope, company_id, MANAGE_MATCHES).await?;
    matching::unmatch_reason(reason).map_err(|error| ReconciliationError::Invalid(vec![error]))?;
    let result = async {
        let found = matching::find(sql, scope.tenant(), company_id, match_id)
            .await?
            .ok_or(ReconciliationError::MatchNotFound)?;
        matching::check_unmatch(sql, scope.tenant(), company_id, &found).await?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => Ok(()),
        Err(ReconciliationError::MatchNotStanding | ReconciliationError::MatchFinalised)
            if !can_read =>
        {
            Err(ReconciliationError::MatchNotFound)
        }
        Err(error) => Err(error),
    }
}

async fn can_read_match(
    sql: &tokio_postgres::Transaction<'_>,
    scope: &Scope,
    company_id: i64,
) -> bilibi_agent_api::Result<bool> {
    match authorize_match_details(sql, scope, company_id).await {
        Ok(()) => Ok(true),
        Err(ReconciliationError::Unauthorized) => Ok(false),
        Err(error) => Err(failure(error)),
    }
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
            let can_read = can_read_match(sql, scope, company_id).await?;
            prepare(sql, scope, company_id, match_id, reason(input), can_read)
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
            let can_read = can_read_match(tx.sql(), scope, company_id).await?;
            prepare(tx.sql(), scope, company_id, match_id, reason, can_read)
                .await
                .map_err(failure)?;
            let review = json!({"company_id": company_id, "match_id": match_id, "reason": reason});
            fence(tx.sql(), &review, true).await?;
            let record = service
                .unmatch_on(tx, scope, company_id, match_id, reason)
                .await
                .map_err(failure)?;
            let record = if can_read {
                let (amount, functional_amount) = record.amounts();
                json!({
                    "id": record.id,
                    "match_number": record.match_number,
                    "status": record.status,
                    "matched_at": record.matched_at.to_string(),
                    "note": record.note,
                    "statement_line_count": record.statement_line_ids.len(),
                    "entry_numbers": record.entries.iter().map(|entry| entry.entry_number).collect::<Vec<_>>(),
                    "opening_items": record.opening_items.iter().map(|item| &item.source_id).collect::<Vec<_>>(),
                    "amount": amount.to_string(),
                    "functional_amount": functional_amount.to_string(),
                })
            } else {
                json!({"id": record.id, "status": record.status})
            };
            Ok(json!({"record": record}).into())
        })
    }
}
