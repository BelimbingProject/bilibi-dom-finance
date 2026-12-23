//! Reviewed AI Connect contract for `finance.reconciliation.statement.import`.
//!
//! Accepts a base64-encoded uploaded statement file (`content` + `file_name`, read as CSV like the upload screen).
//! Uploaded files are staged privately in `WriteHandler::prepare` as expiring,
//! non-retained Base Artifacts keyed idempotently by `request_key`, then
//! linked and promoted to statutory retention via `retain_in` inside
//! `commit_prepared`'s `MutationTransaction`.
use super::{
    authorize_op, company, failure, fence, import_mapping_schema, owner, positive_id,
    require_writable_op,
};
use crate::{
    bank_accounts, csv, currency, import, people,
    statement_import::{prepare_import, PreparedImport},
    statements, BankAccount, FieldError, ImportMapping, Reconciliation, ReconciliationError,
    Result, IMPORT_STATEMENTS, MANAGE_BANK_ACCOUNTS, MODULE, STATEMENT_SOURCE, VIEW,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use bilibi_agent_api::{
    plans::PlanAuthority, CreatedRecord, OperationClient, OperationFuture, PrepareFuture,
    WriteHandler,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_attachments::{NewFile, StageKey, StagedCapture};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::{future::Future, pin::Pin};

pub(super) struct ImportStatement;

pub(super) fn statement_import_schema() -> Value {
    json!({
        "type": "object",
        "required": ["bank_account_id", "file_name", "content"],
        "properties": {
            "company_id": { "type": "integer", "minimum": 1 },
            "bank_account_id": { "type": "integer", "minimum": 1 },
            "file_name": { "type": "string", "maxLength": 255, "description": "Source statement file name." },
            "content": { "type": "string", "writeOnly": true, "maxLength": csv::MAX_BYTES.div_ceil(3) * 4, "description": "Base64-encoded CSV bank statement file, named .csv or .txt (at most 5 MiB decoded). Retained as source evidence on commit." },
            "import_mapping": import_mapping_schema(),
            "request_key": { "type": "string", "maxLength": 128, "nullable": true, "description": "Caller idempotency key for staging uploaded files across retries." }
        }
    })
}

struct ParsedInput {
    bank_account_id: i64,
    explicit_mapping: Option<ImportMapping>,
    explicit_request_key: Option<String>,
    file: NewFile,
}

fn parse_input(input: &Value) -> Result<ParsedInput> {
    let bank_account_id = positive_id(input, "bank_account_id")?;

    let explicit_mapping = match input.get("import_mapping") {
        None | Some(Value::Null) => None,
        Some(value) => Some(ImportMapping::parse(value).map_err(|msg| {
            ReconciliationError::Invalid(vec![FieldError::new("import_mapping", msg)])
        })?),
    };
    let explicit_request_key = match input.get("request_key") {
        None | Some(Value::Null) => None,
        Some(raw) => {
            let Some(text) = raw.as_str() else {
                return Err(ReconciliationError::Invalid(vec![FieldError::new(
                    "request_key",
                    "must be a string of 1 to 128 characters",
                )]));
            };
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
                return Err(ReconciliationError::Invalid(vec![FieldError::new(
                    "request_key",
                    "must be 1 to 128 printable characters",
                )]));
            }
            Some(trimmed.to_owned())
        }
    };
    let file_name = input["file_name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ReconciliationError::Invalid(vec![FieldError::new(
                "file_name",
                "is required when uploading file content",
            )])
        })?
        .to_owned();
    let b64 = input["content"].as_str().ok_or_else(|| {
        ReconciliationError::Invalid(vec![FieldError::new("content", "must be base64 text")])
    })?;
    let bytes = BASE64.decode(b64.trim()).map_err(|_| {
        ReconciliationError::Invalid(vec![FieldError::new("content", "is not valid base64")])
    })?;

    Ok(ParsedInput {
        bank_account_id,
        explicit_mapping,
        explicit_request_key,
        file: NewFile {
            file_name,
            content: bytes,
            content_type: None,
        },
    })
}

async fn evaluate_on(
    service: &Reconciliation,
    c: &dyn OperationClient,
    s: &Scope,
    company_id: i64,
    parsed: ParsedInput,
) -> Result<(BankAccount, PreparedImport)> {
    authorize_op(c, s, company_id, IMPORT_STATEMENTS).await?;
    authorize_op(c, s, company_id, VIEW).await?;
    let sql = c.sql_client().await.map_err(ReconciliationError::Failed)?;
    let account = bank_accounts::find(sql, s.tenant(), company_id, parsed.bank_account_id)
        .await?
        .ok_or(ReconciliationError::BankAccountNotFound)?;
    if !account.active {
        return Err(ReconciliationError::BankAccountInactive);
    }
    let book = service.ledger.get_book_on(c, s, company_id).await?;
    let units = currency::minor_units_for_op(c, &book, &account.currency_code).await?;

    if let (Some(saved), Some(given)) = (&account.import_mapping, &parsed.explicit_mapping) {
        if saved != given {
            authorize_op(c, s, company_id, MANAGE_BANK_ACCOUNTS).await?;
        }
    }

    let prepared_import = prepare_import(
        sql,
        s.tenant(),
        company_id,
        &account,
        units,
        &parsed.file,
        parsed.explicit_mapping,
    )
    .await?;

    service
        .attachments
        .preview_capture_on(
            sql,
            s,
            company_id,
            STATEMENT_SOURCE,
            prepared_import.prepared.end_date,
            &prepared_import.prepared.file,
        )
        .await?;
    let target_key = format!("bank_account:{}", account.id);
    service
        .attachments
        .check_stage_on(
            sql,
            s,
            company_id,
            STATEMENT_SOURCE,
            prepared_import.prepared.end_date,
            &prepared_import.prepared.file,
            StageKey {
                target_key: &target_key,
                request_key: parsed.explicit_request_key.as_deref(),
                slot_index: 0,
            },
        )
        .await?;

    Ok((account, prepared_import))
}

impl WriteHandler for ImportStatement {
    fn owner(&self) -> &'static str {
        MODULE
    }

    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: "finance.reconciliation.statement",
            id_pointer: "/record/id",
        })
    }

    fn in_import_picker(&self) -> bool {
        false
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
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner().map_err(failure)?;
            let company_id = company(s, input).map_err(failure)?;
            require_writable_op(c, s, company_id, false)
                .await
                .map_err(failure)?;
            let parsed = parse_input(input).map_err(failure)?;
            let (_, evaluated) = evaluate_on(service, c, s, company_id, parsed)
                .await
                .map_err(failure)?;
            let review = json!(evaluated.preview);
            fence(
                c,
                &json!({ "op": "statement.import", "review": review }),
                false,
            )
            .await?;
            Ok(json!({ "changes": review }).into())
        })
    }

    fn prepare<'a>(
        &'a self,
        db: &'a mut Db,
        _s: &'a Scope,
        input: &'a Value,
        authority: &'a dyn PlanAuthority,
    ) -> PrepareFuture<'a> {
        Box::pin(async move {
            let service = owner().map_err(failure)?;
            let parsed = parse_input(input).map_err(failure)?;

            // Verify live plan authority and validate statement payload before
            // writing any expiring staging bytes to disk.
            let (live_scope, company_id, account_id, file, end_date, explicit_request_key) = {
                let explicit_request_key = parsed.explicit_request_key.clone();
                let client = db.get_mut().await.map_err(Error::from)?;
                let tx = client.transaction().await.map_err(Error::from)?;
                let verified = authority.verify(&tx).await?;
                let company_id = company(&verified.scope, input).map_err(failure)?;
                require_writable_op(&*tx, &verified.scope, company_id, false)
                    .await
                    .map_err(failure)?;
                let (account, evaluated) =
                    evaluate_on(service, &*tx, &verified.scope, company_id, parsed)
                        .await
                        .map_err(failure)?;
                tx.rollback().await.map_err(Error::from)?;
                (
                    verified.scope,
                    company_id,
                    account.id,
                    evaluated.prepared.file,
                    evaluated.prepared.end_date,
                    explicit_request_key,
                )
            };

            let target_key = format!("bank_account:{account_id}");
            let staged = service
                .attachments
                .stage_file(
                    db,
                    &live_scope,
                    company_id,
                    STATEMENT_SOURCE,
                    end_date,
                    &file,
                    StageKey {
                        target_key: &target_key,
                        request_key: explicit_request_key.as_deref(),
                        slot_index: 0,
                    },
                )
                .await
                .map_err(ReconciliationError::from)
                .map_err(failure)?;
            Ok(Some(json!(staged)))
        })
    }

    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        self.commit_prepared(tx, s, input, None)
    }

    fn commit_prepared<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        input: &'a Value,
        prepared: Option<&'a Value>,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner().map_err(failure)?;
            let company_id = company(s, input).map_err(failure)?;
            require_writable_op(tx.sql(), s, company_id, true)
                .await
                .map_err(failure)?;
            let parsed = parse_input(input).map_err(failure)?;
            let (account, evaluated) = evaluate_on(service, tx.sql(), s, company_id, parsed)
                .await
                .map_err(failure)?;
            let review = json!(evaluated.preview);
            fence(
                tx.sql(),
                &json!({ "op": "statement.import", "review": review }),
                true,
            )
            .await?;

            let raw = prepared.ok_or_else(|| {
                bilibi_agent_api::invalid(
                    "content",
                    "uploaded file was not staged; run through plan and commit",
                )
            })?;
            let staged: StagedCapture =
                serde_json::from_value(raw.clone()).map_err(|_| Error::Internal)?;
            if staged.source() != STATEMENT_SOURCE
                || staged.sha256() != evaluated.prepared.sha256
                || staged.document_date() != evaluated.prepared.end_date
            {
                return Err(bilibi_agent_api::Error::Backend(Error::Conflict));
            }

            let tenant = s.tenant();
            let (actor, impersonator) = people(s);
            let statement_id = import::insert(
                tx,
                tenant,
                company_id,
                actor,
                impersonator,
                &account,
                &evaluated.prepared,
            )
            .await?;

            let reason = format!(
                "Mapped when importing {}",
                evaluated.prepared.file.file_name
            );
            if let Some(next) = bank_accounts::remap(&account, &evaluated.prepared.mapping, &reason)
            {
                tx.mutate(move |sql| {
                    Box::pin(async move {
                        bank_accounts::update(
                            sql,
                            tenant,
                            company_id,
                            actor,
                            impersonator,
                            &account,
                            &next,
                        )
                        .await
                    })
                })
                .await?;
            }

            let linked = service
                .attachments
                .attach_staged(tx, s, company_id, STATEMENT_SOURCE, statement_id, &staged)
                .await
                .map_err(ReconciliationError::from)
                .map_err(failure)?;
            let attachment = json!({
                "id": linked.id,
                "attachment_number": linked.attachment_number,
                "source": linked.source,
                "source_label": linked.source_label,
                "document_id": linked.document_id,
                "document_label": linked.document_label,
                "document_date": linked.document_date.to_string(),
                "file_name": linked.file_name,
                "content_type": linked.content_type,
                "byte_size": linked.byte_size,
                "sha256": linked.sha256,
                "retain_until": linked.retain_until.to_string(),
                "captured_at": linked.captured_at.to_string(),
                "status": linked.status,
                "on_hold": linked.on_hold,
            });

            let statement = statements::find(tx.sql(), tenant, company_id, statement_id, true)
                .await?
                .ok_or(Error::Internal)?;

            Ok(json!({
                "record": statement,
                "skipped_count": evaluated.prepared.skipped,
                "attachment": attachment,
            })
            .into())
        })
    }
}
