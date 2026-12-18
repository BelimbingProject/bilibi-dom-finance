//! Optional receipt-to-draft-bill source document capture on
//! `finance.payables.bill.create`.
//!
//! Files are staged as expiring, non-retained artifacts during `prepare`
//! (idempotent by `request_key` or file digest), then promoted to statutory
//! retention via `Attachments::attach_staged` inside the bill creation
//! `MutationTransaction`.
use crate::{Payables, CREATE_DOCUMENTS, DOCUMENT_SOURCE};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use bilibi_agent_api::{OperationClient, INLINE_FILE_BASE64, INLINE_FILE_BYTES};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_attachments::{
    Attachment, AttachmentError, CapturePreview, NewFile, StageKey, StagedCapture,
};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum number of source files linked in one `bill.create` call.
const MAX_BILL_ATTACHMENTS: usize = 10;

pub(crate) fn has_attachments(input: &Value) -> bool {
    match input.get("attachments") {
        None | Some(Value::Null) => false,
        Some(Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
    }
}

pub(crate) fn inline_file_len(input: &Value) -> usize {
    input
        .get("attachments")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("content").and_then(Value::as_str))
                .map(str::len)
                .sum()
        })
        .unwrap_or(0)
}

/// Strips raw base64 `content` from `attachments` before hashing the review
/// fence; the review already binds every attachment's exact SHA-256 digest.
pub(crate) fn fence_input(input: &Value) -> Value {
    if !has_attachments(input) {
        return input.clone();
    }
    let mut cleaned = input.clone();
    if let Some(items) = cleaned.get_mut("attachments").and_then(Value::as_array_mut) {
        for item in items {
            if let Some(map) = item.as_object_mut() {
                map.remove("content");
            }
        }
    }
    cleaned
}

fn parse_request_key(input: &Value) -> bilibi_agent_api::Result<Option<String>> {
    let Some(raw) = input.get("request_key") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let Some(text) = raw.as_str() else {
        return Err(bilibi_agent_api::invalid(
            "request_key",
            "must be a string of 1 to 128 characters",
        ));
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
        return Err(bilibi_agent_api::invalid(
            "request_key",
            "must be 1 to 128 printable characters",
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

fn target_key(input: &Value) -> String {
    let vendor = input["vendor_id"].as_i64().unwrap_or(0);
    let number = input["party_document_number"]
        .as_str()
        .map(str::trim)
        .unwrap_or("");
    format!("bill:{vendor}:{number}")
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) fn parse(input: &Value) -> bilibi_agent_api::Result<Vec<NewFile>> {
    let Some(raw) = input.get("attachments") else {
        return Ok(Vec::new());
    };
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let Some(items) = raw.as_array() else {
        return Err(bilibi_agent_api::invalid(
            "attachments",
            "must be a list of source files",
        ));
    };
    if items.is_empty() {
        return Ok(Vec::new());
    }
    if items.len() > MAX_BILL_ATTACHMENTS {
        return Err(bilibi_agent_api::invalid(
            "attachments",
            format!("can include at most {MAX_BILL_ATTACHMENTS} files per bill"),
        ));
    }
    let mut files = Vec::with_capacity(items.len());
    let mut seen_digests = BTreeSet::new();
    let mut total_bytes: usize = 0;
    for (index, item) in items.iter().enumerate() {
        let prefix = format!("attachments.{index}");
        let file_name = item["file_name"]
            .as_str()
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| {
                bilibi_agent_api::invalid(&format!("{prefix}.file_name"), "is required")
            })?;
        let content = item["content"].as_str().ok_or_else(|| {
            bilibi_agent_api::invalid(&format!("{prefix}.content"), "is required as base64")
        })?;
        let padding = content
            .as_bytes()
            .iter()
            .rev()
            .take(2)
            .take_while(|&&b| b == b'=')
            .count();
        if content.len() > INLINE_FILE_BASE64
            || (content.len() == INLINE_FILE_BASE64 && padding == 0)
        {
            return Err(bilibi_agent_api::invalid(
                &format!("{prefix}.content"),
                format!("must be at most 8 MiB ({INLINE_FILE_BYTES} bytes) decoded"),
            ));
        }
        let bytes = STANDARD.decode(content).map_err(|_| {
            bilibi_agent_api::invalid(&format!("{prefix}.content"), "is not valid base64")
        })?;
        if bytes.is_empty() {
            return Err(bilibi_agent_api::invalid(
                &format!("{prefix}.content"),
                "The file is empty.",
            ));
        }
        let digest = sha256_hex(&bytes);
        if !seen_digests.insert(digest) {
            return Err(bilibi_agent_api::invalid(
                &format!("{prefix}.content"),
                "This file is duplicated in this request.",
            ));
        }
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > INLINE_FILE_BYTES {
            return Err(bilibi_agent_api::invalid(
                &format!("{prefix}.content"),
                format!(
                    "combined attachments must be at most 8 MiB ({INLINE_FILE_BYTES} bytes) decoded"
                ),
            ));
        }
        let content_type = match item.get("content_type") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| {
                        bilibi_agent_api::invalid(
                            &format!("{prefix}.content_type"),
                            "must be a MIME type",
                        )
                    })?
                    .to_owned(),
            ),
        };
        files.push(NewFile {
            file_name: file_name.to_owned(),
            content: bytes,
            content_type,
        });
    }
    Ok(files)
}

pub(crate) async fn preview(
    payables: &Payables,
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    document_date: Date,
    input: &Value,
    files: &[NewFile],
) -> bilibi_agent_api::Result<Vec<CapturePreview>> {
    let request_key = parse_request_key(input)?;
    let tkey = target_key(input);
    let sql = client.sql_client().await?;
    let mut previews = Vec::with_capacity(files.len());
    for (index, file) in files.iter().enumerate() {
        let preview = payables
            .attachments
            .preview_capture_on(sql, scope, company, DOCUMENT_SOURCE, document_date, file)
            .await
            .map_err(|err| map_error(err, index))?;
        payables
            .attachments
            .check_stage_on(
                sql,
                scope,
                company,
                DOCUMENT_SOURCE,
                document_date,
                file,
                StageKey {
                    target_key: &tkey,
                    request_key: request_key.as_deref(),
                    slot_index: index as i32,
                },
            )
            .await
            .map_err(|err| map_error(err, index))?;
        previews.push(preview);
    }
    Ok(previews)
}

pub(crate) async fn prepare(
    payables: &Payables,
    db: &mut Db,
    scope: &Scope,
    company: i64,
    document_date: Date,
    input: &Value,
    files: &[NewFile],
) -> bilibi_agent_api::Result<Option<Value>> {
    if files.is_empty() {
        return Ok(None);
    }
    let request_key = parse_request_key(input)?;
    let tkey = target_key(input);
    {
        let client = db.get().await.map_err(Error::from)?;
        crate::authorize(&**client, scope, company, CREATE_DOCUMENTS)
            .await
            .map_err(|err| crate::agent_operations::error(err, "lines"))?;
        for (index, file) in files.iter().enumerate() {
            payables
                .attachments
                .preview_capture_on(
                    &**client,
                    scope,
                    company,
                    DOCUMENT_SOURCE,
                    document_date,
                    file,
                )
                .await
                .map_err(|err| map_error(err, index))?;
        }
    }
    let mut staged = Vec::with_capacity(files.len());
    for (index, file) in files.iter().enumerate() {
        let capture = payables
            .attachments
            .stage_file(
                db,
                scope,
                company,
                DOCUMENT_SOURCE,
                document_date,
                file,
                StageKey {
                    target_key: &tkey,
                    request_key: request_key.as_deref(),
                    slot_index: index as i32,
                },
            )
            .await
            .map_err(|err| map_error(err, index))?;
        staged.push(capture);
    }
    Ok(Some(
        serde_json::to_value(&staged).map_err(|_| Error::Internal)?,
    ))
}

pub(crate) async fn attach_on(
    payables: &Payables,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    document_id: i64,
    previews: &[CapturePreview],
    prepared: Option<&Value>,
) -> bilibi_agent_api::Result<Vec<Value>> {
    if previews.is_empty() {
        return Ok(Vec::new());
    }
    let staged = prepared.ok_or_else(|| {
        bilibi_agent_api::invalid(
            "attachments",
            "were not staged; send them through plan and commit",
        )
    })?;
    let captures: Vec<StagedCapture> =
        serde_json::from_value(staged.clone()).map_err(|_| Error::Internal)?;
    if captures.len() != previews.len() {
        return Err(bilibi_agent_api::invalid(
            "attachments",
            "stored files do not match this bill; upload them again",
        ));
    }
    let mut records = Vec::with_capacity(captures.len());
    for (index, (capture, expected)) in captures.iter().zip(previews).enumerate() {
        if capture.source() != expected.source
            || capture.document_date() != expected.document_date
            || capture.sha256() != expected.sha256
            || capture.file_name() != expected.file_name
            || capture.content_type() != expected.content_type
            || capture.byte_size() != expected.byte_size
        {
            return Err(bilibi_agent_api::invalid(
                &format!("attachments.{index}"),
                "This file does not match the bill. Upload it again.",
            ));
        }
        let attached = payables
            .attachments
            .attach_staged(tx, scope, company, DOCUMENT_SOURCE, document_id, capture)
            .await
            .map_err(|err| map_error(err, index))?;
        records.push(redacted(&attached));
    }
    Ok(records)
}

pub(crate) fn schema_property() -> Value {
    json!({
        "type": "array",
        "description": "Optional source documents (such as a supplier invoice or receipt PDF/image) staged as expiring uploads and linked atomically with this draft bill on commit. Requires finance.attachments.create and finance.payables.view. Up to 10 files, 8 MiB decoded combined; use plan and commit when supplied.",
        "items": {
            "type": "object",
            "required": ["file_name", "content"],
            "properties": {
                "file_name": {
                    "type": "string",
                    "maxLength": 255,
                    "description": "The source file name with its extension, for example receipt-123.pdf."
                },
                "content": {
                    "type": "string",
                    "writeOnly": true,
                    "maxLength": INLINE_FILE_BASE64,
                    "description": "The file bytes encoded as standard base64, at most 8 MiB (8388608 bytes) decoded combined. Use plan and commit, sending content in both; plan does not echo it."
                },
                "content_type": {
                    "type": "string",
                    "maxLength": 255,
                    "description": "Optional MIME type such as application/pdf or image/jpeg; defaults to application/octet-stream when omitted."
                }
            }
        }
    })
}

pub(crate) fn request_key_property() -> Value {
    json!({
        "type": "string",
        "maxLength": 128,
        "description": "Optional idempotency key (1 to 128 printable characters) when sending attachments so retries reuse pending staged uploads; reusing a key with different bytes is refused."
    })
}

fn redacted(record: &Attachment) -> Value {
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

fn map_error(error: AttachmentError, index: usize) -> bilibi_agent_api::Error {
    use bilibi_agent_api::Error as E;
    let prefix = format!("attachments.{index}");
    match error {
        AttachmentError::Unauthorized => E::Forbidden,
        AttachmentError::CompanyNotFound
        | AttachmentError::NotFound
        | AttachmentError::AttachmentNotFound => E::NotFound,
        AttachmentError::Failed(error) => error.into(),
        AttachmentError::InvalidFileName => bilibi_agent_api::invalid(
            &format!("{prefix}.file_name"),
            "The file needs a name of at most 255 characters.",
        ),
        AttachmentError::EmptyFile => {
            bilibi_agent_api::invalid(&format!("{prefix}.content"), "The file is empty.")
        }
        AttachmentError::FileTooLarge | AttachmentError::InvalidSize => bilibi_agent_api::invalid(
            &format!("{prefix}.content"),
            "The file is larger than the storage limit.",
        ),
        AttachmentError::DuplicateAttachment => bilibi_agent_api::invalid(
            &format!("{prefix}.content"),
            "This file is already attached to this record.",
        ),
        AttachmentError::RequestKeyConflict => bilibi_agent_api::invalid(
            "request_key",
            "This request key was already used for a different pending upload; use a new request key or wait for it to expire.",
        ),
        AttachmentError::TooManyStagedUploads => bilibi_agent_api::invalid(
            &format!("{prefix}.content"),
            "Too many pending uploads; commit an existing upload or wait for older ones to expire.",
        ),
        AttachmentError::StagedStorageQuotaExceeded => bilibi_agent_api::invalid(
            &format!("{prefix}.content"),
            "Pending upload storage limit reached; commit an existing upload or wait for older ones to expire.",
        ),
        AttachmentError::InvalidContentType => bilibi_agent_api::invalid(
            &format!("{prefix}.content_type"),
            "The file's type could not be read.",
        ),
        AttachmentError::Invalid(errors) => {
            let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for err in errors {
                fields
                    .entry(format!("{prefix}.{}", err.field))
                    .or_default()
                    .push(err.message);
            }
            E::InvalidInput(fields)
        }
        other => bilibi_agent_api::invalid("base", other.to_string()),
    }
}
