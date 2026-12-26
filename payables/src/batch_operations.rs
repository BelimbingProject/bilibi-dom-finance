//! Reviewed agent operations for multi-supplier payment batches, retained
//! file exports and bank confirmation imports (`finance.payables.payment_batch.*`).
use crate::{
    invalid,
    payment_batch_export::StagedArtifact,
    payment_batch_store as bstore,
    payment_batches::{
        BatchConfirmationInput, NewPaymentBatch, PaymentBatchPageQuery, PaymentBatchQuery,
    },
    Error, MutationTransaction, OperationClient, Payables, PayablesError, Result, MODULE,
    POST_PAYMENTS, VIEW,
};
use bilibi_agent_api::{
    Channels, CreatedRecord, Definitions, Handler, Operation, OperationFuture, PrepareFuture,
    ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use data_encoding::BASE64;
use jiff::civil::Date;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Payables>> = OnceLock::new();

pub(super) fn bind(owner: Arc<Payables>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate payment batch operation binding".into()))
}

fn owner() -> Result<&'static Payables> {
    OWNER
        .get()
        .map(Arc::as_ref)
        .ok_or_else(|| Error::Internal.into())
}

fn failure(e: PayablesError) -> bilibi_agent_api::Error {
    failure_in(e, "payment_ids")
}

fn failure_in(e: PayablesError, array: &str) -> bilibi_agent_api::Error {
    match e {
        PayablesError::PaymentBatchNotFound | PayablesError::PaymentBatchConfirmationNotFound => {
            bilibi_agent_api::Error::NotFound
        }
        other => crate::agent_operations::error(other, array),
    }
}

fn company(scope: &Scope, input: &Value) -> Result<i64> {
    bilibi_finance_ledger::company_input::target(scope, input)
        .map_err(|_| PayablesError::InvalidOption)
}
fn id_field(v: &Value, field: &'static str) -> Result<i64> {
    v[field]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid(field, "is required"))
}

fn opt_id(v: &Value, field: &'static str) -> Result<Option<i64>> {
    match v.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(val) => val
            .as_i64()
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| invalid(field, "must be positive")),
    }
}

fn text_req<'a>(v: &'a Value, field: &'static str) -> Result<&'a str> {
    v[field]
        .as_str()
        .ok_or_else(|| invalid(field, "is required"))
}

fn opt_text(v: &Value, field: &str) -> Option<String> {
    v[field].as_str().map(str::to_owned)
}

fn date_req(v: &Value, field: &'static str) -> Result<Date> {
    text_req(v, field)?
        .parse()
        .map_err(|_| invalid(field, "has invalid format"))
}

async fn fence(
    c: &dyn OperationClient,
    facts: &Value,
    consume: bool,
) -> bilibi_agent_api::Result<()> {
    let row = c
        .query_opt(
            "SELECT encode(sha256(convert_to($1,'UTF8')),'hex'), \
                    COALESCE(NULLIF(current_setting('finance.payables_reviews',true),''),'[]')::jsonb",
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

fn request_ids(v: &Value) -> Result<Vec<i64>> {
    v["request_ids"]
        .as_array()
        .ok_or_else(|| invalid("request_ids", "is required"))?
        .iter()
        .map(|item| {
            item.as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| invalid("request_ids", "must contain positive request IDs"))
        })
        .collect()
}

async fn parse_new_batch(
    c: &dyn OperationClient,
    s: &bilibi_tenancy::Scope,
    company: i64,
    v: &Value,
) -> Result<(NewPaymentBatch, &'static str)> {
    let has_payments = v.get("payment_ids").is_some_and(|x| !x.is_null());
    let has_requests = v.get("request_ids").is_some_and(|x| !x.is_null());
    if has_payments && has_requests {
        return Err(invalid(
            "request_ids",
            "supply either payment_ids or request_ids, not both",
        ));
    }
    let (payment_ids, array_name) = if has_requests {
        let req_ids = request_ids(v)?;
        let ids =
            bstore::resolve_payment_ids_from_requests(c, s.tenant(), company, &req_ids).await?;
        (ids, "request_ids")
    } else {
        let ids: Vec<i64> = v["payment_ids"]
            .as_array()
            .ok_or_else(|| invalid("payment_ids", "select at least one payment"))?
            .iter()
            .map(|item| {
                item.as_i64()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| invalid("payment_ids", "must contain positive payment IDs"))
            })
            .collect::<Result<_>>()?;
        (ids, "payment_ids")
    };
    Ok((
        NewPaymentBatch {
            payment_date: date_req(v, "payment_date")?,
            paid_from_account_id: id_field(v, "paid_from_account_id")?,
            format_key: text_req(v, "format_key")?.trim().to_owned(),
            payment_ids,
            reference: opt_text(v, "reference"),
            description: opt_text(v, "description"),
        },
        array_name,
    ))
}

fn parse_confirmation_input(v: &Value) -> Result<BatchConfirmationInput> {
    let file_name = text_req(v, "file_name")?.to_owned();
    let content = v.get("content").and_then(Value::as_str);
    let content_b64 = v.get("content_base64").and_then(Value::as_str);
    let bytes = match (content, content_b64) {
        (Some(_), Some(_)) => {
            return Err(invalid(
                "content_base64",
                "supply either content or content_base64, not both",
            ))
        }
        (Some(text), None) => text.as_bytes().to_vec(),
        (None, Some(encoded)) => BASE64
            .decode(encoded.trim().as_bytes())
            .map_err(|_| invalid("content_base64", "is not valid base64"))?,
        (None, None) => return Err(invalid("content", "is required")),
    };
    Ok(BatchConfirmationInput {
        file_name,
        content_type: opt_text(v, "content_type"),
        bytes,
    })
}

struct FormatsRead;
impl ReadHandler for FormatsRead {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            crate::agent_operations::authorize_on(c, s, company, VIEW)
                .await
                .map_err(failure)?;
            let formats = owner().map_err(failure)?.formats.list();
            Ok(json!({ "formats": formats }).into())
        })
    }
}

struct CandidatesRead;
impl ReadHandler for CandidatesRead {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let paid_from = opt_id(input, "paid_from_account_id").map_err(failure)?;
            let requests = input
                .get("request_ids")
                .filter(|v| !v.is_null())
                .map(|_| request_ids(input))
                .transpose()
                .map_err(failure)?;
            let candidates = owner()
                .map_err(failure)?
                .list_payment_batch_candidates_on(c, s, company, paid_from, requests.as_deref())
                .await
                .map_err(failure)?;
            let last_paid_from: Option<i64> = c
                .query_opt(
                    "SELECT paid_from_account_id FROM finance_payables_payment_requests \
                     WHERE tenant_id=$1 AND company_id=$2 ORDER BY id DESC LIMIT 1",
                    &[&s.tenant(), &company],
                )
                .await?
                .map(|r| r.get(0));
            Ok(json!({
                "candidates": candidates,
                "last_paid_from_account_id": last_paid_from,
            })
            .into())
        })
    }
}

struct GetRead;
impl ReadHandler for GetRead {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let batch_id = id_field(input, "batch_id").map_err(failure)?;
            let batch = owner()
                .map_err(failure)?
                .get_payment_batch_on(c, s, company, batch_id)
                .await
                .map_err(failure)?;
            let download_export_path = batch
                .export_artifact_id
                .as_ref()
                .map(|_| format!("/finance/payables/payment-batches/{}/export", batch.id));
            let download_confirmation_path = batch
                .confirmation
                .as_ref()
                .and_then(|conf| conf.artifact_id.as_ref())
                .map(|_| {
                    format!(
                        "/finance/payables/payment-batches/{}/confirmation",
                        batch.id
                    )
                });
            Ok(json!({
                "record": batch,
                "download_export_path": download_export_path,
                "download_confirmation_path": download_confirmation_path,
            })
            .into())
        })
    }
}

struct ListRead;
impl ReadHandler for ListRead {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let page_size = input
                .get("page_size")
                .and_then(Value::as_i64)
                .unwrap_or(100);
            if !(1..=100).contains(&page_size) {
                return Err(failure(PayablesError::InvalidOption));
            }
            let after_id = match input.get("after_id") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_i64()
                        .filter(|n| *n >= 0)
                        .ok_or_else(|| failure(PayablesError::InvalidOption))?,
                ),
            };
            let query = PaymentBatchQuery {
                status: opt_text(input, "status"),
                format_key: opt_text(input, "format_key"),
                after_id,
                limit: Some(page_size),
                newest_first: input["newest_first"].as_bool() == Some(true),
            };
            let records = owner()
                .map_err(failure)?
                .list_payment_batches_on(c, s, company, &query)
                .await
                .map_err(failure)?;
            let next_after_id = (records.len() as i64 == page_size)
                .then(|| records.last().map(|r| r.id))
                .flatten();
            Ok(json!({ "records": records, "next_after_id": next_after_id }).into())
        })
    }
}

struct PageRead;
impl ReadHandler for PageRead {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let query = PaymentBatchPageQuery {
                status: opt_text(input, "status"),
                format_key: opt_text(input, "format_key"),
                search: opt_text(input, "search").unwrap_or_default(),
                page: input.get("page").and_then(Value::as_i64).unwrap_or(1),
                page_size: input.get("page_size").and_then(Value::as_i64).unwrap_or(25),
            };
            let page = owner()
                .map_err(failure)?
                .page_payment_batches_on(c, s, company, &query)
                .await
                .map_err(failure)?;
            Ok(json!(page).into())
        })
    }
}

struct CreateWrite;
impl WriteHandler for CreateWrite {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: "finance.payables.payment_batch",
            id_pointer: "/record/id",
        })
    }
    fn in_import_picker(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            crate::agent_operations::authorize_on(c, s, company, POST_PAYMENTS)
                .await
                .map_err(failure)?;
            let (parsed, arr) = parse_new_batch(c, s, company, input)
                .await
                .map_err(|e| failure_in(e, arr_hint(input)))?;
            let prepared = owner()
                .map_err(failure)?
                .prepare_create_batch(c, s, company, &parsed)
                .await
                .map_err(|e| failure_in(e, arr))?;
            fence(
                c,
                &json!({ "op": "batch.create", "review": prepared.review }),
                false,
            )
            .await?;
            Ok(json!({ "changes": prepared.review }).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let owner = owner().map_err(failure)?;
            let (parsed, arr) = parse_new_batch(tx.sql(), s, company, input)
                .await
                .map_err(|e| failure_in(e, arr_hint(input)))?;
            let prepared = owner
                .prepare_create_batch(tx.sql(), s, company, &parsed)
                .await
                .map_err(|e| failure_in(e, arr))?;
            fence(
                tx.sql(),
                &json!({ "op": "batch.create", "review": prepared.review }),
                true,
            )
            .await?;
            let batch = owner
                .create_payment_batch_on(tx, s, company, &parsed)
                .await
                .map_err(|e| failure_in(e, arr))?;
            let id = batch.id;
            Ok(json!({
                "id": id,
                "record": batch,
                "path": format!("/finance/payables/payment-batches/{id}"),
            })
            .into())
        })
    }
}

fn arr_hint(input: &Value) -> &'static str {
    if input.get("request_ids").is_some_and(|x| !x.is_null()) {
        "request_ids"
    } else {
        "payment_ids"
    }
}

struct ExportWrite;
impl WriteHandler for ExportWrite {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn prepares(&self) -> bool {
        true
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let batch_id = id_field(input, "batch_id").map_err(failure)?;
            let preview = owner()
                .map_err(failure)?
                .preview_payment_batch_export_on(c, s, company, batch_id)
                .await
                .map_err(failure)?;
            let review = json!(preview);
            fence(c, &json!({ "op": "batch.export", "review": review }), false).await?;
            Ok(json!({ "changes": review }).into())
        })
    }
    fn prepare<'a>(
        &'a self,
        db: &'a mut bilibi_database::Db,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
        _authority: &'a dyn bilibi_agent_api::plans::PlanAuthority,
    ) -> PrepareFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let batch_id = id_field(input, "batch_id").map_err(failure)?;
            let staged = owner()
                .map_err(failure)?
                .stage_export_artifact(db, s, company, batch_id)
                .await
                .map_err(failure)?;
            Ok(Some(json!(staged)))
        })
    }
    fn commit<'a>(
        &'a self,
        _tx: &'a mut MutationTransaction<'_>,
        _s: &'a bilibi_tenancy::Scope,
        _input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async { Err(failure(PayablesError::InvalidOption)) })
    }
    fn commit_prepared<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
        prepared: Option<&'a Value>,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let batch_id = id_field(input, "batch_id").map_err(failure)?;
            let staged: StagedArtifact = prepared
                .cloned()
                .ok_or_else(|| failure(PayablesError::InvalidOption))
                .and_then(|v| serde_json::from_value(v).map_err(|_| Error::Internal.into()))?;
            let owner = owner().map_err(failure)?;
            let preview = owner
                .preview_payment_batch_export_on(tx.sql(), s, company, batch_id)
                .await
                .map_err(failure)?;
            fence(
                tx.sql(),
                &json!({ "op": "batch.export", "review": preview }),
                true,
            )
            .await?;
            let batch = owner
                .export_payment_batch_on(tx, s, company, batch_id, &staged)
                .await
                .map_err(failure)?;
            Ok(json!({
                "record": batch,
                "download_path": format!("/finance/payables/payment-batches/{batch_id}/export"),
            })
            .into())
        })
    }
}

struct ConfirmWrite;
impl WriteHandler for ConfirmWrite {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn prepares(&self) -> bool {
        true
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let batch_id = id_field(input, "batch_id").map_err(failure)?;
            let parsed = parse_confirmation_input(input).map_err(failure)?;
            let preview = owner()
                .map_err(failure)?
                .preview_payment_batch_confirmation_on(c, s, company, batch_id, &parsed)
                .await
                .map_err(failure)?;
            let review = json!(preview);
            fence(
                c,
                &json!({ "op": "batch.confirm", "review": review }),
                false,
            )
            .await?;
            Ok(json!({ "changes": review }).into())
        })
    }
    fn prepare<'a>(
        &'a self,
        db: &'a mut bilibi_database::Db,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
        _authority: &'a dyn bilibi_agent_api::plans::PlanAuthority,
    ) -> PrepareFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let batch_id = id_field(input, "batch_id").map_err(failure)?;
            let parsed = parse_confirmation_input(input).map_err(failure)?;
            let staged = owner()
                .map_err(failure)?
                .stage_confirmation_artifact(db, s, company, batch_id, &parsed)
                .await
                .map_err(failure)?;
            Ok(Some(json!(staged)))
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        self.commit_prepared(tx, s, input, None)
    }
    fn commit_prepared<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
        prepared: Option<&'a Value>,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let batch_id = id_field(input, "batch_id").map_err(failure)?;
            let parsed = parse_confirmation_input(input).map_err(failure)?;
            let staged: Option<StagedArtifact> = prepared
                .cloned()
                .map(|v| {
                    serde_json::from_value(v)
                        .map_err(|_| bilibi_agent_api::Error::from(Error::Internal))
                })
                .transpose()?;
            let owner = owner().map_err(failure)?;
            let preview = owner
                .preview_payment_batch_confirmation_on(tx.sql(), s, company, batch_id, &parsed)
                .await
                .map_err(failure)?;
            fence(
                tx.sql(),
                &json!({ "op": "batch.confirm", "review": preview }),
                true,
            )
            .await?;
            let batch = owner
                .confirm_payment_batch_on(tx, s, company, batch_id, &parsed, staged.as_ref())
                .await
                .map_err(failure)?;
            Ok(json!({ "record": batch }).into())
        })
    }
}

/// What the review shows for one payment the bank rejected.
async fn rejection_review(
    c: &dyn OperationClient,
    s: &Scope,
    input: &Value,
) -> bilibi_agent_api::Result<Value> {
    let company = company(s, input).map_err(failure)?;
    let (batch, item, reason) = owner()
        .map_err(failure)?
        .prepare_reject_batch_payment(
            c,
            s,
            company,
            id_field(input, "batch_id").map_err(failure)?,
            id_field(input, "payment_id").map_err(failure)?,
            text_req(input, "reason").map_err(failure)?,
        )
        .await
        .map_err(failure)?;
    Ok(json!({
        "batch_id": batch.id,
        "batch_number": batch.batch_number,
        "line_number": item.line_number,
        "payment_id": item.payment_id,
        "payment_number": item.payment_number,
        "party_code": item.party_code,
        "party_name": item.party_name,
        "amount": item.amount,
        "currency_code": item.currency_code,
        "previous_status": item.status,
        "status": "rejected",
        "reason": reason,
    }))
}

struct RejectPaymentWrite;
impl WriteHandler for RejectPaymentWrite {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            crate::agent_operations::authorize_on(c, s, company, POST_PAYMENTS)
                .await
                .map_err(failure)?;
            let review = rejection_review(c, s, input).await?;
            fence(
                c,
                &json!({ "op": "batch.reject_payment", "review": review }),
                false,
            )
            .await?;
            Ok(json!({ "changes": review }).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let review = rejection_review(tx.sql(), s, input).await?;
            fence(
                tx.sql(),
                &json!({ "op": "batch.reject_payment", "review": review }),
                true,
            )
            .await?;
            let batch = owner()
                .map_err(failure)?
                .reject_batch_payment_on(
                    tx,
                    s,
                    company,
                    id_field(input, "batch_id").map_err(failure)?,
                    id_field(input, "payment_id").map_err(failure)?,
                    text_req(input, "reason").map_err(failure)?,
                )
                .await
                .map_err(failure)?;
            Ok(json!({ "record": batch }).into())
        })
    }
}

/// What the review shows for one rejection being undone.
async fn undo_rejection_review(
    c: &dyn OperationClient,
    s: &Scope,
    input: &Value,
) -> bilibi_agent_api::Result<Value> {
    let company = company(s, input).map_err(failure)?;
    let (batch, item) = owner()
        .map_err(failure)?
        .prepare_undo_batch_rejection(
            c,
            s,
            company,
            id_field(input, "batch_id").map_err(failure)?,
            id_field(input, "payment_id").map_err(failure)?,
        )
        .await
        .map_err(failure)?;
    Ok(json!({
        "batch_id": batch.id,
        "batch_number": batch.batch_number,
        "previous_batch_status": batch.status,
        "batch_status": "exported",
        "line_number": item.line_number,
        "payment_id": item.payment_id,
        "payment_number": item.payment_number,
        "party_code": item.party_code,
        "party_name": item.party_name,
        "amount": item.amount,
        "currency_code": item.currency_code,
        "previous_status": item.status,
        "status": "exported",
        "rejection_reason": item.confirmation_detail,
    }))
}

struct UndoRejectionWrite;
impl WriteHandler for UndoRejectionWrite {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            crate::agent_operations::authorize_on(c, s, company, POST_PAYMENTS)
                .await
                .map_err(failure)?;
            let review = undo_rejection_review(c, s, input).await?;
            fence(
                c,
                &json!({ "op": "batch.undo_rejection", "review": review }),
                false,
            )
            .await?;
            Ok(json!({ "changes": review }).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let review = undo_rejection_review(tx.sql(), s, input).await?;
            fence(
                tx.sql(),
                &json!({ "op": "batch.undo_rejection", "review": review }),
                true,
            )
            .await?;
            let batch = owner()
                .map_err(failure)?
                .undo_batch_rejection_on(
                    tx,
                    s,
                    company,
                    id_field(input, "batch_id").map_err(failure)?,
                    id_field(input, "payment_id").map_err(failure)?,
                )
                .await
                .map_err(failure)?;
            Ok(json!({ "record": batch }).into())
        })
    }
}

struct CancelWrite;
impl WriteHandler for CancelWrite {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let batch_id = id_field(input, "batch_id").map_err(failure)?;
            crate::agent_operations::authorize_on(c, s, company, POST_PAYMENTS)
                .await
                .map_err(failure)?;
            let reason = text_req(input, "reason").map_err(failure)?;
            let (batch, normalized) = owner()
                .map_err(failure)?
                .prepare_cancel_batch(c, s, company, batch_id, reason)
                .await
                .map_err(failure)?;
            let review = json!({
                "batch_id": batch.id,
                "batch_number": batch.batch_number,
                "previous_status": batch.status,
                "status": "cancelled",
                "item_count": batch.item_count,
                "reason": normalized,
            });
            fence(c, &json!({ "op": "batch.cancel", "review": review }), false).await?;
            Ok(json!({ "changes": review }).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a bilibi_tenancy::Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(s, input).map_err(failure)?;
            let batch_id = id_field(input, "batch_id").map_err(failure)?;
            let reason = text_req(input, "reason").map_err(failure)?;
            let owner = owner().map_err(failure)?;
            let (batch_before, normalized) = owner
                .prepare_cancel_batch(tx.sql(), s, company, batch_id, reason)
                .await
                .map_err(failure)?;
            let review = json!({
                "batch_id": batch_before.id,
                "batch_number": batch_before.batch_number,
                "previous_status": batch_before.status,
                "status": "cancelled",
                "item_count": batch_before.item_count,
                "reason": normalized,
            });
            fence(
                tx.sql(),
                &json!({ "op": "batch.cancel", "review": review }),
                true,
            )
            .await?;
            let batch = owner
                .cancel_payment_batch_on(tx, s, company, batch_id, reason)
                .await
                .map_err(failure)?;
            Ok(json!({ "record": batch }).into())
        })
    }
}

fn company_schema() -> Value {
    json!({"type":"object","required": [],"properties":{"company_id":{"type":"integer","minimum":1}}})
}
fn candidates_schema() -> Value {
    json!({"type":"object","required": [],"properties":{"company_id":{"type":"integer","minimum":1},"paid_from_account_id":{"type":"integer","minimum":1},"request_ids":{"type":"array","items":{"type":"integer","minimum":1}}}})
}
fn batch_target_schema() -> Value {
    json!({"type":"object","required": ["batch_id"],"properties":{"company_id":{"type":"integer","minimum":1},"batch_id":{"type":"integer","minimum":1}}})
}
fn list_schema() -> Value {
    json!({"type":"object","required": [],"properties":{"company_id":{"type":"integer","minimum":1},"status":{"type":"string","enum":["draft","exported","confirmed","cancelled"]},"format_key":{"type":"string","maxLength":64},"after_id":{"type":"integer","minimum":0},"page_size":{"type":"integer","minimum":1,"maximum":100},"newest_first":{"type":"boolean"}}})
}
fn page_schema() -> Value {
    json!({"type":"object","required": [],"properties":{"company_id":{"type":"integer","minimum":1},"status":{"type":"string","enum":["draft","exported","confirmed","cancelled"]},"format_key":{"type":"string","maxLength":64},"search":{"type":"string","maxLength":255},"page":{"type":"integer","minimum":1},"page_size":{"type":"integer","enum":[25,50,100]}}})
}
fn create_schema() -> Value {
    json!({"type":"object","required": ["payment_date","paid_from_account_id","format_key"],"properties":{"company_id":{"type":"integer","minimum":1},"payment_date":{"type":"string","format":"date"},"paid_from_account_id":{"type":"integer","minimum":1},"format_key":{"type":"string","maxLength":64},"payment_ids":{"type":"array","items":{"type":"integer","minimum":1}},"request_ids":{"type":"array","items":{"type":"integer","minimum":1}},"reference":{"type":"string","maxLength":100,"nullable":true},"description":{"type":"string","maxLength":500,"nullable":true}}})
}
fn confirm_schema() -> Value {
    json!({"type":"object","required": ["batch_id","file_name"],"properties":{"company_id":{"type":"integer","minimum":1},"batch_id":{"type":"integer","minimum":1},"file_name":{"type":"string","maxLength":255},"content":{"type":"string","maxLength":524288},"content_base64":{"type":"string","maxLength":699056},"content_type":{"type":"string","maxLength":128,"nullable":true}}})
}
fn cancel_schema() -> Value {
    json!({"type":"object","required": ["batch_id","reason"],"properties":{"company_id":{"type":"integer","minimum":1},"batch_id":{"type":"integer","minimum":1},"reason":{"type":"string","maxLength":500}}})
}
fn reject_payment_schema() -> Value {
    json!({"type":"object","required": ["batch_id","payment_id","reason"],"properties":{"company_id":{"type":"integer","minimum":1},"batch_id":{"type":"integer","minimum":1},"payment_id":{"type":"integer","minimum":1},"reason":{"type":"string","maxLength":500}}})
}
fn undo_rejection_schema() -> Value {
    json!({"type":"object","required": ["batch_id","payment_id"],"properties":{"company_id":{"type":"integer","minimum":1},"batch_id":{"type":"integer","minimum":1},"payment_id":{"type":"integer","minimum":1}}})
}
fn output_schema() -> Value {
    json!({"type":"object"})
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/payables.payment-batch-operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation { key: "finance.payables.payment_batch.formats", title: "List payment batch file formats", summary: "List installed bank-payment export and confirmation formats.", keywords: &["payment", "batch", "bank", "format"], capability: VIEW, input: company_schema, output: output_schema, handler: Handler::Read(&FormatsRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.payables.payment_batch.candidates", title: "List payments eligible for a payment batch", summary: "List eligible payments for a new batch. Returns the newest 500, or every eligible payment for the supplied request_ids.", keywords: &["payment", "batch", "eligible", "supplier"], capability: VIEW, input: candidates_schema, output: output_schema, handler: Handler::Read(&CandidatesRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.payables.payment_batch.get", title: "Read a payment batch", summary: "Read a multi-supplier payment batch, its items, exported file details and bank confirmation record.", keywords: &["payment", "batch", "export", "confirmation"], capability: VIEW, input: batch_target_schema, output: output_schema, handler: Handler::Read(&GetRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.payables.payment_batch.list", title: "List payment batches", summary: "List a company's multi-supplier payment batches by ID cursor.", keywords: &["payment", "batch", "list"], capability: VIEW, input: list_schema, output: output_schema, handler: Handler::Read(&ListRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.payables.payment_batch.page", title: "Page payment batches", summary: "Read one newest-first page of payment batches with search and status filters.", keywords: &["payment", "batch", "page"], capability: VIEW, input: page_schema, output: output_schema, handler: Handler::Read(&PageRead), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.payables.payment_batch.create", title: "Create a payment batch", summary: "Group eligible supplier payments from one account into a draft batch. Use payment_batch.candidates to check eligibility.", keywords: &["payment", "batch", "create", "run"], capability: POST_PAYMENTS, input: create_schema, output: output_schema, handler: Handler::SafeWrite(&CreateWrite), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.payables.payment_batch.export", title: "Export a payment batch file", summary: "Generate the batch's payment file using its chosen format adapter and retain it in storage.", keywords: &["payment", "batch", "export", "bank", "file"], capability: POST_PAYMENTS, input: batch_target_schema, output: output_schema, handler: Handler::SafeWrite(&ExportWrite), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.payables.payment_batch.confirm", title: "Import bank confirmation for a payment batch", summary: "Record accepted and rejected payments from the bank's return file. The return can also reconcile eligible manual rejections on affected legacy exports.", keywords: &["payment", "batch", "confirm", "reconcile", "return"], capability: POST_PAYMENTS, input: confirm_schema, output: output_schema, handler: Handler::SafeWrite(&ConfirmWrite), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.payables.payment_batch.reject_payment", title: "Mark a batch payment rejected by the bank", summary: "Record the reason the bank rejected one exported payment when no return file is available. Check payment_batch.candidates before batching it again.", keywords: &["payment", "batch", "bank", "rejected", "bounced", "failed", "release"], capability: POST_PAYMENTS, input: reject_payment_schema, output: output_schema, handler: Handler::SafeWrite(&RejectPaymentWrite), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.payables.payment_batch.undo_rejection", title: "Undo a payment's rejection", summary: "Restore an eligible manually rejected payment to awaiting bank confirmation. For eligible manual rejections on affected legacy exports, import the bank return instead.", keywords: &["payment", "batch", "bank", "rejected", "undo", "mistake"], capability: POST_PAYMENTS, input: undo_rejection_schema, output: output_schema, handler: Handler::SafeWrite(&UndoRejectionWrite), channels: Channels::Every, step_up: &[] },
        Operation { key: "finance.payables.payment_batch.cancel", title: "Cancel a payment batch", summary: "Cancel a draft or unconfirmed exported batch with a reason. Check payment_batch.candidates before batching any of its payments again.", keywords: &["payment", "batch", "cancel"], capability: POST_PAYMENTS, input: cancel_schema, output: output_schema, handler: Handler::SafeWrite(&CancelWrite), channels: Channels::Every, step_up: &[] },
    ],
    guides: &[bilibi_agent_api::Guide {
        key: "finance.payables.payment_batch",
        title: "Payment batches",
        summary: "Group approved supplier payments into bank payment file runs and import confirmation return files.",
        keywords: &["payment", "batch", "export", "confirmation"],
        capability: VIEW,
        body: include_str!("../payment-batch-guide.md"),
    }],
}) }
