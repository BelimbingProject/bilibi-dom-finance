//! Retention and source-document removal. The pages and an agent plan call
//! these; each write joins the plan transaction and rechecks its capability.
use crate::{
    capture_preview::AttachInput, staged::parse_request_key, web::refusal, Attachment,
    AttachmentError, Attachments, FieldError, NewFile, SourceClient, StagedCapture, CREATE, DELETE,
    MANAGE_RETENTION, MODULE, VIEW,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use bilibi_agent_api::{
    Channels, Definitions, Guide, Handler, Operation, OperationClient, OperationFuture,
    PrepareFuture, ReadHandler, WriteHandler, DEFINITIONS, INLINE_FILE_BASE64, INLINE_FILE_BYTES,
};
use bilibi_database::{Db, Error};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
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
        AttachmentError::InvalidSource => field_refusal("source", AttachmentError::InvalidSource),
        AttachmentError::InvalidFileName => {
            field_refusal("file_name", AttachmentError::InvalidFileName)
        }
        error @ (AttachmentError::EmptyFile
        | AttachmentError::FileTooLarge
        | AttachmentError::InvalidSize
        | AttachmentError::DuplicateAttachment
        | AttachmentError::TooManyStagedUploads
        | AttachmentError::StagedStorageQuotaExceeded) => field_refusal("content", error),
        AttachmentError::RequestKeyConflict => {
            field_refusal("request_key", AttachmentError::RequestKeyConflict)
        }
        AttachmentError::InvalidContentType => {
            field_refusal("content_type", AttachmentError::InvalidContentType)
        }
        other => match refusal(other) {
            Ok(text) => E::InvalidInput(BTreeMap::from([("base".into(), vec![text])])),
            Err(error) => error.into(),
        },
    }
}

fn field_refusal(field: &str, error: AttachmentError) -> bilibi_agent_api::Error {
    match refusal(error) {
        Ok(text) => bilibi_agent_api::invalid(field, text),
        Err(error) => error.into(),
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

fn source_of(input: &Value) -> bilibi_agent_api::Result<&str> {
    input["source"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| bilibi_agent_api::invalid("source", "is required"))
}

fn document_id_of(input: &Value) -> bilibi_agent_api::Result<i64> {
    input["document_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| bilibi_agent_api::invalid("document_id", "must be a positive integer"))
}

fn decode_inline_file(input: &Value) -> bilibi_agent_api::Result<NewFile> {
    let file_name = input["file_name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| bilibi_agent_api::invalid("file_name", "is required"))?;
    let content = input["content"]
        .as_str()
        .ok_or_else(|| bilibi_agent_api::invalid("content", "is required as base64"))?;
    let padding = content
        .as_bytes()
        .iter()
        .rev()
        .take(2)
        .take_while(|&&b| b == b'=')
        .count();
    if content.len() > INLINE_FILE_BASE64 || (content.len() == INLINE_FILE_BASE64 && padding == 0) {
        return Err(bilibi_agent_api::invalid(
            "content",
            format!("must be at most 8 MiB ({INLINE_FILE_BYTES} bytes) decoded"),
        ));
    }
    let bytes = STANDARD
        .decode(content)
        .map_err(|_| bilibi_agent_api::invalid("content", "is not valid base64"))?;
    if bytes.is_empty() {
        return Err(field_refusal("content", AttachmentError::EmptyFile));
    }
    if bytes.len() > INLINE_FILE_BYTES {
        return Err(bilibi_agent_api::invalid(
            "content",
            format!("must be at most 8 MiB ({INLINE_FILE_BYTES} bytes) decoded"),
        ));
    }
    let content_type = match input.get("content_type") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| bilibi_agent_api::invalid("content_type", "must be a MIME type"))?
                .to_owned(),
        ),
    };
    Ok(NewFile {
        file_name: file_name.to_owned(),
        content: bytes,
        content_type,
    })
}

fn attachment_record(record: &Attachment) -> Value {
    json!({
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
    })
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
struct Attach;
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
            Ok(json!({"record": attachment_record(&record)}).into())
        })
    }
}

impl WriteHandler for Attach {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn inline_file_len(&self, input: &Value) -> usize {
        input["content"].as_str().map_or(0, str::len)
    }
    fn check_review_draft<'a>(
        &'a self,
        _client: &'a dyn OperationClient,
        _scope: &'a Scope,
        _input: &'a Value,
        _review_schema: &'a mut Value,
    ) -> Pin<Box<dyn Future<Output = bilibi_agent_api::Result<()>> + Send + 'a>> {
        Box::pin(async {
            Err(bilibi_agent_api::invalid(
                "content",
                "cannot go through a review card; use plan and commit",
            ))
        })
    }
    fn prepares(&self) -> bool {
        true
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
            let source = source_of(input)?;
            let document_id = document_id_of(input)?;
            let file = decode_inline_file(input)?;
            let request_key = parse_request_key(input)?;
            preview_lock(client, scope, company, CREATE)
                .await
                .map_err(failure)?;
            let sql = sql(client)?;
            let (document, preview) = service
                .prepare_attach(
                    SourceClient::Transaction(sql),
                    scope,
                    AttachInput {
                        company_id: company,
                        source,
                        document_id,
                        file: &file,
                        request_key: request_key.as_deref(),
                    },
                )
                .await
                .map_err(failure)?;
            let review = attach_review(company, document_id, &document.label, &preview);
            fence(client, &review, false).await?;
            Ok(review.into())
        })
    }
    fn prepare<'a>(
        &'a self,
        db: &'a mut Db,
        scope: &'a Scope,
        input: &'a Value,
        _authority: &'a dyn bilibi_agent_api::plans::PlanAuthority,
    ) -> PrepareFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company_id(scope, input).map_err(failure)?;
            let source = source_of(input)?;
            let document_id = document_id_of(input)?;
            let file = decode_inline_file(input)?;
            let request_key = parse_request_key(input)?;
            let staged = service
                .stage_for_document(
                    db,
                    scope,
                    company,
                    source,
                    document_id,
                    &file,
                    request_key.as_deref(),
                )
                .await
                .map_err(failure)?;
            Ok(Some(
                serde_json::to_value(&staged).map_err(|_| Error::Internal)?,
            ))
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut bilibi_database::MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        self.commit_prepared(tx, scope, input, None)
    }
    fn commit_prepared<'a>(
        &'a self,
        tx: &'a mut bilibi_database::MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
        prepared: Option<&'a Value>,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company_id(scope, input).map_err(failure)?;
            let source = source_of(input)?;
            let document_id = document_id_of(input)?;
            let file = decode_inline_file(input)?;
            let request_key = parse_request_key(input)?;
            crate::operations::authorize(tx.sql(), scope, company, CREATE)
                .await
                .map_err(failure)?;
            crate::operations::lock_writable(tx, scope, company)
                .await
                .map_err(failure)?;
            let (document, preview) = service
                .prepare_attach(
                    SourceClient::Transaction(tx.sql()),
                    scope,
                    AttachInput {
                        company_id: company,
                        source,
                        document_id,
                        file: &file,
                        request_key: request_key.as_deref(),
                    },
                )
                .await
                .map_err(failure)?;
            let review = attach_review(company, document_id, &document.label, &preview);
            fence(tx.sql(), &review, true).await?;
            let staged = prepared.ok_or_else(|| {
                bilibi_agent_api::invalid(
                    "content",
                    "was not staged; send it through plan and commit",
                )
            })?;
            let staged: StagedCapture =
                serde_json::from_value(staged.clone()).map_err(|_| Error::Internal)?;
            if staged.source() != preview.source
                || staged.document_date() != preview.document_date
                || staged.sha256() != preview.sha256
                || staged.file_name() != preview.file_name
                || staged.content_type() != preview.content_type
                || staged.byte_size() != preview.byte_size
            {
                return Err(failure(AttachmentError::CaptureMismatch));
            }
            let record = service
                .attach_staged(tx, scope, company, source, document_id, &staged)
                .await
                .map_err(failure)?;
            Ok(json!({"record": attachment_record(&record)}).into())
        })
    }
}

fn attach_review(
    company_id: i64,
    document_id: i64,
    document_label: &str,
    preview: &crate::CapturePreview,
) -> Value {
    json!({
        "company_id": company_id,
        "source": preview.source,
        "source_label": preview.source_label,
        "document_id": document_id,
        "document_label": document_label,
        "document_date": preview.document_date.to_string(),
        "file_name": preview.file_name,
        "content_type": preview.content_type,
        "byte_size": preview.byte_size,
        "sha256": preview.sha256,
        "retention_years": preview.retention_years,
        "retain_until": preview.retain_until.to_string(),
    })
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

fn attach_schema() -> Value {
    json!({
        "type": "object",
        "required": ["source", "document_id", "file_name", "content"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "source": {"type": "string", "maxLength": 100, "description": "The source record kind, for example finance/payables/document, finance/payables/payment, finance/receivables/document or finance/ledger/journal."},
            "document_id": {"type": "integer", "minimum": 1, "description": "The ID of the Finance record to attach the file to."},
            "file_name": {"type": "string", "maxLength": 255, "description": "The file name with its extension, for example supplier-invoice-123.pdf."},
            "content": {"type": "string", "writeOnly": true, "maxLength": INLINE_FILE_BASE64, "description": "The file bytes encoded as standard base64, at most 8 MiB (8388608 bytes) decoded. Use plan and commit, sending content in both; plan does not echo it."},
            "content_type": {"type": "string", "maxLength": 255, "description": "Optional MIME type such as application/pdf or image/png; defaults to application/octet-stream when omitted."},
            "request_key": {"type": "string", "maxLength": 128, "description": "Optional idempotency key (1 to 128 printable characters) so retries reuse the same pending staged upload; reusing a key with different bytes is refused."}
        }
    })
}

fn attach_output() -> Value {
    json!({
        "type": "object",
        "x-plan-only": true,
        "description": "Never opened in a review card: use plan and commit. Preview returns the target record, file digest and statutory retain_until without storing bytes; commit returns the recorded attachment under record."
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
        key: "finance.attachments.attach",
        title: "Attach a source document",
        summary: "Store a file as a retained source document and link it to a Finance record such as a payable bill, payment, invoice or journal. Send the bytes as base64 content (at most 8 MiB decoded) through plan and commit.",
        keywords: &["attachment", "attach", "upload", "receipt", "source document", "file"],
        capability: CREATE,
        input: attach_schema,
        output: attach_output,
        handler: Handler::SafeWrite(&Attach),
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
], guides: &[Guide {
    key: "finance.attachments",
    title: "Finance source documents",
    summary: "Attach, list, remove and set statutory retention on source documents behind Finance records.",
    keywords: &["attachment", "attach", "receipt", "source document", "retention"],
    capability: VIEW,
    body: include_str!("../guide.md"),
}] }) }
