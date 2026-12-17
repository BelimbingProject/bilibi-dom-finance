//! Retention and source-document removal. The pages and an agent plan call
//! these; each write joins the plan transaction and rechecks its capability.
use crate::{
    web::refusal, AttachmentError, Attachments, FieldError, DELETE, MANAGE_RETENTION, MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, ReadHandler,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::Error;
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

static OWNER: OnceLock<Arc<Attachments>> = OnceLock::new();

pub(super) fn bind(owner: Arc<Attachments>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate attachments operation binding".into()))
}

fn owner() -> bilibi_agent_api::Result<&'static Attachments> {
    OWNER
        .get()
        .map(Arc::as_ref)
        .ok_or_else(|| Error::Internal.into())
}

fn failure(error: AttachmentError) -> bilibi_agent_api::Error {
    use bilibi_agent_api::Error as E;
    match error {
        AttachmentError::Unauthorized => E::Forbidden,
        AttachmentError::AttachmentNotFound
        | AttachmentError::CompanyNotFound
        | AttachmentError::NotFound => E::NotFound,
        AttachmentError::Failed(error) => error.into(),
        AttachmentError::Invalid(errors) => {
            let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for error in errors {
                fields
                    .entry(error.field.to_owned())
                    .or_default()
                    .push(error.message);
            }
            E::InvalidInput(fields)
        }
        other => match refusal(other) {
            Ok(text) => E::InvalidInput(BTreeMap::from([("base".into(), vec![text])])),
            Err(error) => error.into(),
        },
    }
}

fn company_id(scope: &Scope, input: &Value) -> Result<i64, AttachmentError> {
    bilibi_finance_ledger::company_input::target(scope, input)
        .map_err(|_| AttachmentError::InvalidOption)
}

fn attachment_id(input: &Value) -> Result<i64, AttachmentError> {
    input["attachment_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            AttachmentError::Invalid(vec![FieldError::new("attachment_id", "is required")])
        })
}

fn years_of(input: &Value) -> Result<i32, AttachmentError> {
    let years = input["years"]
        .as_i64()
        .ok_or_else(|| AttachmentError::Invalid(vec![FieldError::new("years", "is invalid")]))?;
    i32::try_from(years)
        .map_err(|_| AttachmentError::Invalid(vec![FieldError::new("years", "is invalid")]))
}

fn reason_of(input: &Value) -> &str {
    input["reason"].as_str().unwrap_or("")
}

fn sql<'a>(
    client: &'a dyn OperationClient,
) -> bilibi_agent_api::Result<&'a tokio_postgres::Transaction<'a>> {
    client.transaction().ok_or_else(|| Error::Internal.into())
}

/// The company row, tried and never waited for.
async fn preview_lock(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    capability: &str,
) -> Result<(), AttachmentError> {
    let sql = match sql(client) {
        Ok(sql) => sql,
        Err(bilibi_agent_api::Error::Backend(error)) => {
            return Err(AttachmentError::Failed(error));
        }
        Err(_) => return Err(AttachmentError::Failed(Error::Internal)),
    };
    crate::operations::authorize(sql, scope, company_id, capability).await?;
    let Some(row) = sql
        .query_opt(
            "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR NO KEY UPDATE SKIP LOCKED",
            &[&scope.tenant(), &company_id],
        )
        .await
        .map_err(Error::from)?
    else {
        let live = sql
            .query_opt(
                "SELECT 1 FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL",
                &[&scope.tenant(), &company_id],
            )
            .await
            .map_err(Error::from)?
            .is_some();
        return Err(if live {
            AttachmentError::Failed(Error::Conflict)
        } else {
            AttachmentError::CompanyNotFound
        });
    };
    if row.get::<_, String>(0) == "archived" {
        return Err(AttachmentError::CompanyArchived);
    }
    Ok(())
}

async fn fence(
    client: &dyn OperationClient,
    facts: &Value,
    consume: bool,
) -> bilibi_agent_api::Result<()> {
    let row = client
        .query_opt(
            "SELECT encode(sha256(convert_to($1,'UTF8')),'hex'),COALESCE(NULLIF(current_setting('finance.attachments_reviews',true),''),'[]')::jsonb",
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
    client
        .query_opt(
            "SELECT set_config('finance.attachments_reviews',$1,true)",
            &[&json!(pending).to_string()],
        )
        .await?;
    Ok(())
}

fn output() -> Value {
    json!({"type": "object"})
}

struct RetentionSet;
struct Remove;
struct ListAttachments;

impl ReadHandler for ListAttachments {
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
            let company = company_id(scope, input).map_err(failure)?;
            let source = input["source"]
                .as_str()
                .ok_or_else(|| failure(AttachmentError::InvalidSource))?;
            let document = input["document_id"]
                .as_i64()
                .filter(|id| *id > 0)
                .ok_or_else(|| failure(AttachmentError::InvalidOption))?;
            let sql = client.sql_client().await?;
            let attachments = owner()?
                .list_attachments_on(sql, scope, company, source, document)
                .await
                .map_err(failure)?;
            let records: Vec<_> = attachments
                .iter()
                .map(|row| {
                    json!({
                        "id": row.id,
                        "file_name": row.file_name,
                        "captured_at": row.captured_at.to_string()
                    })
                })
                .collect();
            Ok(json!({"records": records}).into())
        })
    }
}

impl WriteHandler for RetentionSet {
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
            let service = owner()?;
            let company = company_id(scope, input).map_err(failure)?;
            let years = years_of(input).map_err(failure)?;
            preview_lock(client, scope, company, MANAGE_RETENTION)
                .await
                .map_err(failure)?;
            let sql = sql(client)?;
            let can_read = match crate::operations::authorize(sql, scope, company, VIEW).await {
                Ok(()) => true,
                Err(AttachmentError::Unauthorized) => false,
                Err(error) => return Err(failure(error)),
            };
            service
                .prepare_retention(sql, scope, company, years, reason_of(input), can_read)
                .await
                .map_err(failure)?;
            let review = json!({"company_id": company, "years": years, "reason": reason_of(input)});
            fence(client, &review, false).await?;
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut bilibi_database::MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company_id(scope, input).map_err(failure)?;
            let years = years_of(input).map_err(failure)?;
            let reason = reason_of(input);
            // Recheck before the fence, so a caller without the capability
            // is refused even when this step was not previewed.
            crate::operations::authorize(tx.sql(), scope, company, MANAGE_RETENTION)
                .await
                .map_err(failure)?;
            crate::operations::lock_writable(tx, scope, company)
                .await
                .map_err(failure)?;
            let can_read = match crate::operations::authorize(tx.sql(), scope, company, VIEW).await
            {
                Ok(()) => true,
                Err(AttachmentError::Unauthorized) => false,
                Err(error) => return Err(failure(error)),
            };
            service
                .prepare_retention(tx.sql(), scope, company, years, reason, can_read)
                .await
                .map_err(failure)?;
            let review = json!({"company_id": company, "years": years, "reason": reason});
            fence(tx.sql(), &review, true).await?;
            let record = service
                .set_retention_on(tx, scope, company, years, reason)
                .await
                .map_err(failure)?;
            let record = if can_read {
                json!({
                    "years": record.years,
                    "change": record.change.as_ref().map(|change| json!({
                        "change_number": change.change_number,
                        "years": change.years,
                        "reason": change.reason,
                        "changed_at": change.changed_at.to_string(),
                    })),
                })
            } else {
                json!({"years": record.years})
            };
            Ok(json!({"record": record}).into())
        })
    }
}

impl WriteHandler for Remove {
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
            let service = owner()?;
            let company = company_id(scope, input).map_err(failure)?;
            let attachment = attachment_id(input).map_err(failure)?;
            preview_lock(client, scope, company, DELETE)
                .await
                .map_err(failure)?;
            let sql = sql(client)?;
            service
                .prepare_remove(sql, scope, company, attachment, reason_of(input))
                .await
                .map_err(failure)?;
            let review = json!({"company_id": company, "attachment_id": attachment, "reason": reason_of(input)});
            fence(client, &review, false).await?;
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut bilibi_database::MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company_id(scope, input).map_err(failure)?;
            let attachment = attachment_id(input).map_err(failure)?;
            let reason = reason_of(input);
            crate::operations::authorize(tx.sql(), scope, company, DELETE)
                .await
                .map_err(failure)?;
            crate::operations::lock_writable(tx, scope, company)
                .await
                .map_err(failure)?;
            service
                .prepare_remove(tx.sql(), scope, company, attachment, reason)
                .await
                .map_err(failure)?;
            let review =
                json!({"company_id": company, "attachment_id": attachment, "reason": reason});
            fence(tx.sql(), &review, true).await?;
            let record = service
                .remove_on(tx, scope, company, attachment, reason)
                .await
                .map_err(failure)?;
            let record = json!({
                "id": record.id,
                "attachment_number": record.attachment_number,
                "source": record.source,
                "source_label": record.source_label,
                "document_id": record.document_id,
                "document_label": record.document_label,
                "document_date": record.document_date.to_string(),
                "file_name": record.file_name,
                "content_type": record.content_type,
                "byte_size": record.byte_size,
                "sha256": record.sha256,
                "retain_until": record.retain_until.to_string(),
                "captured_at": record.captured_at.to_string(),
                "status": record.status,
                "on_hold": record.on_hold,
            });
            Ok(json!({"record": record}).into())
        })
    }
}

fn retention_schema() -> Value {
    json!({
        "type": "object",
        "required": ["years", "reason"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "years": {"type": "integer", "minimum": 1, "maximum": 100, "description": "How many years source documents are kept. Only a longer period is accepted."},
            "reason": {"type": "string", "maxLength": 500}
        }
    })
}

fn remove_schema() -> Value {
    json!({
        "type": "object",
        "required": ["attachment_id", "reason"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "attachment_id": {"type": "integer", "minimum": 1},
            "reason": {"type": "string", "maxLength": 500}
        }
    })
}

fn list_schema() -> Value {
    json!({
        "type": "object",
        "required": ["source", "document_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "source": {"type": "string", "maxLength": 100, "description": "The source record kind, for example finance/payables/document."},
            "document_id": {"type": "integer", "minimum": 1, "description": "The ID of the record the files are attached to."}
        }
    })
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/attachments.operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions { operations: &[
    Operation {
        key: "finance.attachments.set_retention",
        title: "Lengthen source-document retention",
        summary: "Keep the company's source documents for more years. A shorter period is refused, and documents already captured keep their date unless it is extended.",
        keywords: &["retention", "attachment", "years"],
        capability: MANAGE_RETENTION,
        input: retention_schema,
        output,
        handler: Handler::SafeWrite(&RetentionSet),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.attachments.list",
        title: "List a record's source documents",
        summary: "Find standing source documents by filename and use the attachment ID to remove a file from a record that is not final.",
        keywords: &["attachment", "list", "file", "source document"],
        capability: VIEW,
        input: list_schema,
        output,
        handler: Handler::Read(&ListAttachments),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.attachments.remove",
        title: "Remove a source document",
        summary: "Remove a standing source document from a record that is not final. The file's bytes stay retained.",
        keywords: &["attachment", "remove", "source document"],
        capability: DELETE,
        input: remove_schema,
        output,
        handler: Handler::SafeWrite(&Remove),
        channels: Channels::Every,
        step_up: &[],
    },
], guides: &[] }) }
