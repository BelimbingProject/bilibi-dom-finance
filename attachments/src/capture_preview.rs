//! Pre-commit preview for attaching source documents through AI Connect or
//! sibling create flows (`finance/payables`).
use crate::{
    files,
    operations::{authorize, ensure_writable},
    retention,
    source::SourceClient,
    staged::StageKey,
    store, AttachmentError, Attachments, NewFile, Result, SourceDocument, CREATE,
};
use bilibi_tenancy::Scope;
use jiff::{civil::Date, Timestamp};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio_postgres::GenericClient;

/// What capturing a file for a record of `source` dated `document_date` will
/// store: normalized file metadata, SHA-256 digest and statutory retention.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CapturePreview {
    pub source: String,
    pub source_label: String,
    #[serde(serialize_with = "crate::as_text")]
    pub document_date: Date,
    pub file_name: String,
    pub content_type: String,
    pub byte_size: i64,
    pub sha256: String,
    pub retention_years: i32,
    #[serde(serialize_with = "crate::as_text")]
    pub retain_until: Timestamp,
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(crate) struct AttachInput<'a> {
    pub company_id: i64,
    pub source: &'a str,
    pub document_id: i64,
    pub file: &'a NewFile,
    pub request_key: Option<&'a str>,
}

impl Attachments {
    /// Checks permissions, company writability, file rules and retention for
    /// capturing `file` against a record of `source` dated `document_date`,
    /// without storing any bytes.
    ///
    /// Authorizes `finance.attachments.create`, `finance.ledger.view` and
    /// every view capability declared by `source`, matching what
    /// [`Attachments::stage_file`] and [`Attachments::attach_staged`]
    /// enforce on commit.
    pub async fn preview_capture_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        source: &str,
        document_date: Date,
        file: &NewFile,
    ) -> Result<CapturePreview> {
        authorize(client, scope, company_id, CREATE).await?;
        authorize(client, scope, company_id, bilibi_finance_ledger::VIEW).await?;
        ensure_writable(client, scope, company_id, false).await?;
        let registered = self.registered(source)?;
        self.authorize_source(client, scope, company_id, registered)
            .await?;
        let valid = files::validate(file)?;
        let years = self.retention_years(client, scope, company_id).await?;
        let year_end = self
            .financial_year_end(client, scope, company_id, document_date)
            .await?;
        let retain_until = retention::until(year_end, years);
        let byte_size =
            i64::try_from(file.content.len()).map_err(|_| AttachmentError::FileTooLarge)?;
        Ok(CapturePreview {
            source: registered.id.to_owned(),
            source_label: registered.source.label().to_owned(),
            document_date,
            file_name: valid.file_name,
            content_type: valid.content_type,
            byte_size,
            sha256: sha256_hex(&file.content),
            retention_years: years,
            retain_until,
        })
    }

    /// Checks permissions, target record existence, standing SHA-256
    /// deduplication, request-key conflicts, pending caps and file rules for
    /// attaching `file` to an existing record without storing any bytes.
    pub(crate) async fn prepare_attach(
        &self,
        client: SourceClient<'_>,
        scope: &Scope,
        input: AttachInput<'_>,
    ) -> Result<(SourceDocument, CapturePreview)> {
        let registered = self.registered(input.source)?;
        crate::on_source_client!(client, |sql| {
            authorize(sql, scope, input.company_id, CREATE).await?;
            authorize(sql, scope, input.company_id, bilibi_finance_ledger::VIEW).await?;
            ensure_writable(sql, scope, input.company_id, false).await?;
        });
        let document = self
            .source_document(
                client,
                scope,
                input.company_id,
                registered,
                input.document_id,
            )
            .await?;
        let preview = crate::on_source_client!(client, |sql| {
            let preview = self
                .preview_capture_on(
                    sql,
                    scope,
                    input.company_id,
                    input.source,
                    document.date,
                    input.file,
                )
                .await?;
            if store::has_standing_sha256(
                sql,
                scope.tenant(),
                input.company_id,
                registered.id,
                input.document_id,
                &preview.sha256,
            )
            .await?
            {
                return Err(AttachmentError::DuplicateAttachment);
            }
            let target_key = format!("doc:{}", input.document_id);
            self.check_stage_on(
                sql,
                scope,
                input.company_id,
                registered.id,
                document.date,
                input.file,
                StageKey {
                    target_key: &target_key,
                    request_key: input.request_key,
                    slot_index: 0,
                },
            )
            .await?;
            preview
        });
        Ok((document, preview))
    }
}
