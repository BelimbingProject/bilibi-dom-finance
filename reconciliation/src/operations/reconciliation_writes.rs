//! Match creation, reconciliation opening, finalisation, and abandonment
//! shared between the Reconciliation pages and AI Connect.
use super::{authorize_op, company, failure, fence, owner, positive_id, require_writable_op};
use crate::{
    BankReconciliation, FieldError, Match, NewMatch, NewReconciliation, ReconciliationError,
    FINALISE_RECONCILIATIONS, MANAGE_MATCHES, MANAGE_RECONCILIATIONS, MODULE, VIEW,
};
use bilibi_agent_api::{CreatedRecord, OperationClient, OperationFuture, WriteHandler};
use bilibi_database::Error;
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};

pub(super) struct CreateMatch;
pub(super) struct OpenReconciliation;
pub(super) struct FinaliseReconciliation;
pub(super) struct AbandonReconciliation;

pub(super) fn match_create_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "bank_account_id", "statement_line_ids", "entry_ids"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "bank_account_id": {"type": "integer", "minimum": 1},
            "statement_line_ids": {"type": "array", "items": {"type": "integer", "minimum": 1}},
            "entry_ids": {"type": "array", "items": {"type": "integer", "minimum": 1}},
            "note": {"type": "string", "maxLength": 500, "nullable": true}
        }
    })
}

pub(super) fn reconciliation_open_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "bank_account_id", "statement_balance"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "bank_account_id": {"type": "integer", "minimum": 1},
            "end_date": {"type": "string", "nullable": true},
            "statement_balance": {"type": "string"}
        }
    })
}

pub(super) fn reconciliation_finalise_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "reconciliation_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "reconciliation_id": {"type": "integer", "minimum": 1},
            "reason": {"type": "string", "maxLength": 500, "nullable": true}
        }
    })
}

pub(super) fn reconciliation_abandon_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "reconciliation_id", "reason"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "reconciliation_id": {"type": "integer", "minimum": 1},
            "reason": {"type": "string", "maxLength": 500}
        }
    })
}

fn tx<'a>(
    c: &'a dyn OperationClient,
) -> bilibi_agent_api::Result<&'a tokio_postgres::Transaction<'a>> {
    c.transaction()
        .ok_or_else(|| bilibi_agent_api::Error::from(Error::Internal))
}

async fn can_read_view(
    sql: &tokio_postgres::Transaction<'_>,
    scope: &Scope,
    company_id: i64,
) -> bilibi_agent_api::Result<bool> {
    match authorize_op(sql, scope, company_id, VIEW).await {
        Ok(()) => Ok(true),
        Err(ReconciliationError::Unauthorized) => Ok(false),
        Err(error) => Err(failure(error)),
    }
}

fn id_list(input: &Value, key: &str) -> crate::Result<Vec<i64>> {
    let arr = input[key]
        .as_array()
        .ok_or(ReconciliationError::InvalidSelection)?;
    arr.iter()
        .map(|v| v.as_i64().ok_or(ReconciliationError::InvalidSelection))
        .collect()
}

fn parse_match(input: &Value) -> crate::Result<NewMatch> {
    Ok(NewMatch {
        statement_line_ids: id_list(input, "statement_line_ids")?,
        entry_ids: id_list(input, "entry_ids")?,
        note: match &input["note"] {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            _ => {
                return Err(ReconciliationError::Invalid(vec![FieldError::new(
                    "note",
                    "must be a string",
                )]));
            }
        },
    })
}

fn parse_open(input: &Value) -> crate::Result<NewReconciliation> {
    let end_date = match input.get("end_date") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(s.trim().parse::<Date>().map_err(|_| {
            ReconciliationError::Invalid(vec![FieldError::new("end_date", "is invalid")])
        })?),
        Some(_) => {
            return Err(ReconciliationError::Invalid(vec![FieldError::new(
                "end_date",
                "is invalid",
            )]));
        }
    };
    let statement_balance = match input.get("statement_balance") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => {
            return Err(ReconciliationError::Invalid(vec![FieldError::new(
                "statement_balance",
                "is invalid",
            )]));
        }
    };
    Ok(NewReconciliation {
        end_date,
        statement_balance,
    })
}

fn match_view(m: &Match) -> Value {
    let (amount, functional_amount) = m.amounts();
    json!({
        "id": m.id,
        "bank_account_id": m.bank_account_id,
        "match_number": m.match_number,
        "status": m.status,
        "matched_at": m.matched_at.to_string(),
        "note": m.note,
        "statement_line_ids": m.statement_line_ids,
        "statement_line_count": m.statement_line_ids.len(),
        "entries": m.entries,
        "entry_count": m.entries.len(),
        "entry_numbers": m.entries.iter().map(|entry| entry.entry_number).collect::<Vec<_>>(),
        "amount": amount.to_string(),
        "functional_amount": functional_amount.to_string(),
    })
}

fn reconciliation_view(r: &BankReconciliation, include_figures: bool) -> Value {
    let mut view = json!({
        "id": r.id,
        "bank_account_id": r.bank_account_id,
        "reconciliation_number": r.reconciliation_number,
        "currency_code": r.currency_code,
        "book_currency_code": r.book_currency_code,
        "end_date": r.end_date.to_string(),
        "statement_balance": r.statement_balance,
        "opened_at": r.opened_at.to_string(),
        "status": r.status,
    });
    if include_figures {
        if let Some(figures) = &r.figures {
            view["figures"] = json!(figures);
        }
    }
    view
}

impl WriteHandler for CreateMatch {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: "finance.reconciliation.match",
            id_pointer: "/record/id",
        })
    }
    fn in_import_picker(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner().map_err(failure)?;
            let company_id = company(input).map_err(failure)?;
            let bank_account_id = positive_id(input, "bank_account_id").map_err(failure)?;
            let new = parse_match(input).map_err(failure)?;
            let sql = tx(c)?;
            authorize_op(sql, s, company_id, MANAGE_MATCHES)
                .await
                .map_err(failure)?;
            require_writable_op(sql, s, company_id, false)
                .await
                .map_err(failure)?;
            let can_read = can_read_view(sql, s, company_id).await?;
            let (account, lines, items, note) = service
                .prepare_match_on(sql, s, company_id, bank_account_id, &new, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company_id,
                "bank_account_id": account.id,
                "statement_line_ids": lines.iter().map(|l| l.id).collect::<Vec<_>>(),
                "entry_ids": items.iter().map(|i| i.entry_id).collect::<Vec<_>>(),
                "note": note,
            });
            fence(c, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company_id,
                    "bank_account_id": account.id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner().map_err(failure)?;
            let company_id = company(input).map_err(failure)?;
            let bank_account_id = positive_id(input, "bank_account_id").map_err(failure)?;
            let new = parse_match(input).map_err(failure)?;
            authorize_op(tx.sql(), s, company_id, MANAGE_MATCHES)
                .await
                .map_err(failure)?;
            require_writable_op(tx.sql(), s, company_id, true)
                .await
                .map_err(failure)?;
            let can_read = can_read_view(tx.sql(), s, company_id).await?;
            let (account, lines, items, note) = service
                .prepare_match_on(tx.sql(), s, company_id, bank_account_id, &new, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company_id,
                "bank_account_id": account.id,
                "statement_line_ids": lines.iter().map(|l| l.id).collect::<Vec<_>>(),
                "entry_ids": items.iter().map(|i| i.entry_id).collect::<Vec<_>>(),
                "note": note,
            });
            fence(tx.sql(), &review, true).await?;
            let recorded = service
                .record_match_on(tx, s, company_id, account.id, &lines, &items, note)
                .await
                .map_err(failure)?;
            let record = if can_read {
                match_view(&recorded)
            } else {
                json!({
                    "id": recorded.id,
                    "match_number": recorded.match_number,
                    "status": recorded.status,
                })
            };
            Ok(json!({ "record": record }).into())
        })
    }
}

impl WriteHandler for OpenReconciliation {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: "finance.reconciliation.reconciliation",
            id_pointer: "/record/id",
        })
    }
    fn in_import_picker(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner().map_err(failure)?;
            let company_id = company(input).map_err(failure)?;
            let bank_account_id = positive_id(input, "bank_account_id").map_err(failure)?;
            let new = parse_open(input).map_err(failure)?;
            let sql = tx(c)?;
            authorize_op(sql, s, company_id, MANAGE_RECONCILIATIONS)
                .await
                .map_err(failure)?;
            require_writable_op(sql, s, company_id, false)
                .await
                .map_err(failure)?;
            let can_read = can_read_view(sql, s, company_id).await?;
            let (account, end_date, balance) = service
                .prepare_open_reconciliation_on(sql, s, company_id, bank_account_id, &new, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company_id,
                "bank_account_id": account.id,
                "end_date": end_date.to_string(),
                "statement_balance": balance,
            });
            fence(c, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company_id,
                    "bank_account_id": account.id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner().map_err(failure)?;
            let company_id = company(input).map_err(failure)?;
            let bank_account_id = positive_id(input, "bank_account_id").map_err(failure)?;
            let new = parse_open(input).map_err(failure)?;
            authorize_op(tx.sql(), s, company_id, MANAGE_RECONCILIATIONS)
                .await
                .map_err(failure)?;
            require_writable_op(tx.sql(), s, company_id, true)
                .await
                .map_err(failure)?;
            let can_read = can_read_view(tx.sql(), s, company_id).await?;
            let (account, end_date, balance) = service
                .prepare_open_reconciliation_on(
                    tx.sql(),
                    s,
                    company_id,
                    bank_account_id,
                    &new,
                    can_read,
                )
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company_id,
                "bank_account_id": account.id,
                "end_date": end_date.to_string(),
                "statement_balance": balance,
            });
            fence(tx.sql(), &review, true).await?;
            let opened = service
                .open_reconciliation_on(tx, s, company_id, &account, end_date, balance)
                .await
                .map_err(failure)?;
            let record = if can_read {
                reconciliation_view(&opened, false)
            } else {
                json!({
                    "id": opened.id,
                    "reconciliation_number": opened.reconciliation_number,
                    "status": opened.status,
                })
            };
            Ok(json!({ "record": record }).into())
        })
    }
}

impl WriteHandler for FinaliseReconciliation {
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
            let service = owner().map_err(failure)?;
            let company_id = company(input).map_err(failure)?;
            let reconciliation_id = positive_id(input, "reconciliation_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            let sql = tx(c)?;
            authorize_op(sql, s, company_id, FINALISE_RECONCILIATIONS)
                .await
                .map_err(failure)?;
            require_writable_op(sql, s, company_id, false)
                .await
                .map_err(failure)?;
            let can_read = can_read_view(sql, s, company_id).await?;
            let (open, _, reason, figures, _) = service
                .prepare_finalise_reconciliation_on(
                    sql,
                    s,
                    company_id,
                    reconciliation_id,
                    reason,
                    can_read,
                )
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company_id,
                "reconciliation_id": open.id,
                "reconciliation_number": open.reconciliation_number,
                "end_date": open.end_date.to_string(),
                "reason": reason,
                "difference": figures.difference,
                "lines_not_in_books": figures.lines_not_in_books(),
            });
            fence(c, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company_id,
                    "reconciliation_id": open.id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner().map_err(failure)?;
            let company_id = company(input).map_err(failure)?;
            let reconciliation_id = positive_id(input, "reconciliation_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            authorize_op(tx.sql(), s, company_id, FINALISE_RECONCILIATIONS)
                .await
                .map_err(failure)?;
            require_writable_op(tx.sql(), s, company_id, true)
                .await
                .map_err(failure)?;
            let can_read = can_read_view(tx.sql(), s, company_id).await?;
            let (open, _, reason, figures, approval) = service
                .prepare_finalise_reconciliation_on(
                    tx.sql(),
                    s,
                    company_id,
                    reconciliation_id,
                    reason,
                    can_read,
                )
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company_id,
                "reconciliation_id": open.id,
                "reconciliation_number": open.reconciliation_number,
                "end_date": open.end_date.to_string(),
                "reason": reason,
                "difference": figures.difference,
                "lines_not_in_books": figures.lines_not_in_books(),
            });
            fence(tx.sql(), &review, true).await?;
            let finalised = service
                .finalise_reconciliation_on(tx, s, company_id, &open, reason, figures, &approval)
                .await
                .map_err(failure)?;
            let record = if can_read {
                reconciliation_view(&finalised, true)
            } else {
                json!({
                    "id": finalised.id,
                    "reconciliation_number": finalised.reconciliation_number,
                    "status": finalised.status,
                })
            };
            Ok(json!({ "record": record }).into())
        })
    }
}

impl WriteHandler for AbandonReconciliation {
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
            let service = owner().map_err(failure)?;
            let company_id = company(input).map_err(failure)?;
            let reconciliation_id = positive_id(input, "reconciliation_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            let sql = tx(c)?;
            authorize_op(sql, s, company_id, MANAGE_RECONCILIATIONS)
                .await
                .map_err(failure)?;
            require_writable_op(sql, s, company_id, false)
                .await
                .map_err(failure)?;
            let can_read = can_read_view(sql, s, company_id).await?;
            let (open, reason) = service
                .prepare_abandon_reconciliation_on(
                    sql,
                    s,
                    company_id,
                    reconciliation_id,
                    reason,
                    can_read,
                )
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company_id,
                "reconciliation_id": open.id,
                "reconciliation_number": open.reconciliation_number,
                "reason": reason,
            });
            fence(c, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company_id,
                    "reconciliation_id": open.id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner().map_err(failure)?;
            let company_id = company(input).map_err(failure)?;
            let reconciliation_id = positive_id(input, "reconciliation_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            authorize_op(tx.sql(), s, company_id, MANAGE_RECONCILIATIONS)
                .await
                .map_err(failure)?;
            require_writable_op(tx.sql(), s, company_id, true)
                .await
                .map_err(failure)?;
            let can_read = can_read_view(tx.sql(), s, company_id).await?;
            let (open, reason) = service
                .prepare_abandon_reconciliation_on(
                    tx.sql(),
                    s,
                    company_id,
                    reconciliation_id,
                    reason,
                    can_read,
                )
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company_id,
                "reconciliation_id": open.id,
                "reconciliation_number": open.reconciliation_number,
                "reason": reason,
            });
            fence(tx.sql(), &review, true).await?;
            let abandoned = service
                .abandon_reconciliation_on(tx, s, company_id, open.id, reason)
                .await
                .map_err(failure)?;
            let record = if can_read {
                reconciliation_view(&abandoned, false)
            } else {
                json!({
                    "id": abandoned.id,
                    "reconciliation_number": abandoned.reconciliation_number,
                    "status": abandoned.status,
                })
            };
            Ok(json!({ "record": record }).into())
        })
    }
}
