//! Expiring staged uploads for AI Connect writes (`finance.attachments.attach`
//! and `finance.payables.bill.create`).
//!
//! Files prepared before the write transaction are stored in Base Artifacts as
//! ordinary expiring documents (`expires_in_days(1)`, never records-grade
//! retained) and tracked in `finance_attachments_staged` keyed by
//! `(tenant_id, company_id, uploaded_by_user_id, source, target_key, request_key, slot_index)`.
//! Retries with the same `request_key` (or identical bytes when omitted) reuse
//! the live staged artifact. Inside the real commit transaction,
//! [`Attachments::attach_staged`] promotes the staged artifact to statutory
//! records-grade retention via `Artifacts::retain_in`, removes its staging row
//! and records the attachment atomically; a rolled-back or abandoned commit
//! leaves no retained artifact and expires for scheduled purge.
use crate::{
    capture_preview::sha256_hex,
    files,
    operations::{authorize, ensure_writable, lock_writable},
    owner, retention,
    staged_store::{check_caps, find_staged, prune_expired_on, StageLookup},
    store, Attachment, AttachmentError, Attachments, Capture, NewFile, Result, SourceClient,
    CREATE,
};
use bilibi_database::{Change, Db, Error, MutationTransaction};
use bilibi_party_ids::OrganisationId;
use bilibi_tenancy::Scope;
use jiff::{civil::Date, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::SystemTime;
use tokio_postgres::GenericClient;

/// Days an unbound staged artifact is kept before Base Artifacts expires it.
pub const STAGED_EXPIRY_DAYS: i64 = 1;
/// Live pending staged uploads one uploader may hold in a tenant at once.
pub const MAX_STAGED_PER_UPLOADER: i64 = 20;
/// Live pending staged uploads a tenant may hold across all uploaders at once.
pub const MAX_STAGED_PER_TENANT: i64 = 60;
/// Live pending staged bytes one uploader may hold in a tenant at once (32 MiB).
pub const MAX_STAGED_BYTES_PER_UPLOADER: i64 = 32 * 1024 * 1024;
/// Live pending staged bytes a tenant may hold across all uploaders at once (128 MiB).
pub const MAX_STAGED_BYTES_PER_TENANT: i64 = 128 * 1024 * 1024;

/// Scope and idempotency slot of a staged upload.
#[derive(Clone, Copy, Debug)]
pub struct StageKey<'a> {
    pub target_key: &'a str,
    pub request_key: Option<&'a str>,
    pub slot_index: i32,
}

/// An expiring staged upload awaiting atomic promotion and linking inside a
/// commit transaction via [`Attachments::attach_staged`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StagedCapture {
    pub(crate) source: String,
    #[serde(
        serialize_with = "crate::as_text",
        deserialize_with = "crate::from_text"
    )]
    pub(crate) document_date: Date,
    pub(crate) artifact_id: String,
    pub(crate) file_name: String,
    pub(crate) content_type: String,
    pub(crate) byte_size: i64,
    pub(crate) sha256: String,
    pub(crate) retention_years: i32,
    #[serde(
        serialize_with = "crate::as_text",
        deserialize_with = "crate::from_text"
    )]
    pub(crate) retain_until: Timestamp,
}

impl StagedCapture {
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
    pub fn file_name(&self) -> &str {
        &self.file_name
    }
    pub fn content_type(&self) -> &str {
        &self.content_type
    }
    pub fn byte_size(&self) -> i64 {
        self.byte_size
    }
    pub fn source(&self) -> &str {
        &self.source
    }
    pub fn document_date(&self) -> Date {
        self.document_date
    }
}

pub(crate) fn parse_request_key(input: &Value) -> bilibi_agent_api::Result<Option<String>> {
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

fn stored_request_key(explicit: Option<&str>, sha256: &str) -> String {
    match explicit {
        Some(key) => format!("key:{key}"),
        None => format!("sha:{sha256}"),
    }
}

fn normalized_target_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() <= 160 {
        trimmed.to_owned()
    } else {
        format!("hash:{}", sha256_hex(trimmed.as_bytes()))
    }
}

fn matches_request(
    existing: &StagedCapture,
    document_date: Date,
    sha256: &str,
    file_name: &str,
    content_type: &str,
) -> bool {
    existing.document_date == document_date
        && existing.sha256 == sha256
        && existing.file_name == file_name
        && existing.content_type == content_type
}

impl Attachments {
    /// Checks `request_key` conflicts and pending staging caps during preview
    /// without storing any bytes.
    pub async fn check_stage_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        source: &str,
        document_date: Date,
        file: &NewFile,
        key: StageKey<'_>,
    ) -> Result<()> {
        let valid = files::validate(file)?;
        let sha256 = sha256_hex(&file.content);
        let request_key = stored_request_key(key.request_key, &sha256);
        let target_key = normalized_target_key(key.target_key);
        if let Some(existing) = find_staged(
            client,
            StageLookup {
                tenant: scope.tenant(),
                company_id,
                user: scope.user(),
                source,
                target_key: &target_key,
                request_key: &request_key,
                slot_index: key.slot_index,
            },
        )
        .await?
        {
            if existing.live {
                if matches_request(
                    &existing.capture,
                    document_date,
                    &sha256,
                    &valid.file_name,
                    &valid.content_type,
                ) {
                    return Ok(());
                }
                return Err(AttachmentError::RequestKeyConflict);
            }
        }
        let add_bytes =
            i64::try_from(file.content.len()).map_err(|_| AttachmentError::FileTooLarge)?;
        check_caps(client, scope.tenant(), scope.user(), add_bytes).await
    }

    /// Stages `file` as an ordinary expiring artifact in Base Artifacts outside
    /// the write transaction, idempotent by `key` (reusing an existing live
    /// staged artifact on retry instead of writing a duplicate copy).
    pub async fn stage_file(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        source: &str,
        document_date: Date,
        file: &NewFile,
        key: StageKey<'_>,
    ) -> Result<StagedCapture> {
        let registered = self.registered(source)?;
        let valid = files::validate(file)?;
        let sha256 = sha256_hex(&file.content);
        let request_key = stored_request_key(key.request_key, &sha256);
        let target_key = normalized_target_key(key.target_key);
        let byte_size =
            i64::try_from(file.content.len()).map_err(|_| AttachmentError::FileTooLarge)?;

        let (years, until) = {
            let client = db.get().await.map_err(Error::from)?;
            authorize(&**client, scope, company_id, CREATE).await?;
            authorize(&**client, scope, company_id, bilibi_finance_ledger::VIEW).await?;
            ensure_writable(&**client, scope, company_id, false).await?;
            self.authorize_source(&**client, scope, company_id, registered)
                .await?;
            if let Some(existing) = find_staged(
                &**client,
                StageLookup {
                    tenant: scope.tenant(),
                    company_id,
                    user: scope.user(),
                    source: registered.id,
                    target_key: &target_key,
                    request_key: &request_key,
                    slot_index: key.slot_index,
                },
            )
            .await?
            {
                if existing.live {
                    if matches_request(
                        &existing.capture,
                        document_date,
                        &sha256,
                        &valid.file_name,
                        &valid.content_type,
                    ) {
                        return Ok(existing.capture);
                    }
                    return Err(AttachmentError::RequestKeyConflict);
                }
            }
            check_caps(&**client, scope.tenant(), scope.user(), byte_size).await?;
            let years = self.retention_years(&**client, scope, company_id).await?;
            let year_end = self
                .financial_year_end(&**client, scope, company_id, document_date)
                .await?;
            (years, retention::until(year_end, years))
        };

        db.release();
        let owner = owner::ArtifactOwner::user();
        let company =
            OrganisationId::new(company_id).map_err(|_| AttachmentError::CompanyNotFound)?;
        let stored = self
            .artifacts
            .for_owner(scope, company, &owner)
            .put_expiring(
                db,
                owner::reference(registered.id),
                &file.content,
                &valid.content_type,
                STAGED_EXPIRY_DAYS,
            )
            .await?;

        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                CREATE,
                "finance.attachments.stage",
            )
            .await?;
        authorize(tx.sql(), scope, company_id, bilibi_finance_ledger::VIEW).await?;
        self.authorize_source(tx.sql(), scope, company_id, registered)
            .await?;
        prune_expired_on(&mut tx, scope.tenant(), company_id).await?;

        if let Some(existing) = find_staged(
            tx.sql(),
            StageLookup {
                tenant: scope.tenant(),
                company_id,
                user: scope.user(),
                source: registered.id,
                target_key: &target_key,
                request_key: &request_key,
                slot_index: key.slot_index,
            },
        )
        .await?
        {
            if existing.live {
                if matches_request(
                    &existing.capture,
                    document_date,
                    &sha256,
                    &valid.file_name,
                    &valid.content_type,
                ) {
                    tx.commit().await?;
                    return Ok(existing.capture);
                }
                return Err(AttachmentError::RequestKeyConflict);
            }
            let stale_id = existing.id;
            tx.mutate(move |sql| {
                Box::pin(async move {
                    sql.execute(
                        "DELETE FROM finance_attachments_staged WHERE id=$1",
                        &[&stale_id],
                    )
                    .await?;
                    Ok((
                        (),
                        vec![Change {
                            kind: "finance.attachments.staged".into(),
                            id: stale_id,
                            old: json!({"expired": true}),
                            new: Value::Null,
                        }],
                    ))
                })
            })
            .await?;
        }
        check_caps(tx.sql(), scope.tenant(), scope.user(), stored.byte_size).await?;

        let capture = StagedCapture {
            source: registered.id.to_owned(),
            document_date,
            artifact_id: stored.id,
            file_name: valid.file_name,
            content_type: stored.content_type,
            byte_size: stored.byte_size,
            sha256: stored.sha256,
            retention_years: years,
            retain_until: until,
        };
        let tenant = scope.tenant();
        let user = scope.user();
        let slot_index = key.slot_index;
        let expires_at = stored.expires_at;
        let record = capture.clone();
        let tkey = target_key.clone();
        let rkey = request_key.clone();
        tx.mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        "INSERT INTO finance_attachments_staged(\
                           tenant_id, company_id, uploaded_by_user_id, source, target_key, \
                           request_key, slot_index, document_date, artifact_id, file_name, \
                           content_type, byte_size, sha256, retention_years, retain_until, \
                           expires_at\
                         ) VALUES(\
                           $1,$2,$3,$4,$5,$6,$7,$8::text::date,$9::text::uuid,$10,$11,$12,$13,$14,\
                           $15::text::timestamptz,\
                           COALESCE($16::text::timestamptz, clock_timestamp() + interval '1 day')\
                         ) RETURNING id",
                        &[
                            &tenant,
                            &company_id,
                            &user,
                            &record.source,
                            &tkey,
                            &rkey,
                            &slot_index,
                            &record.document_date.to_string(),
                            &record.artifact_id,
                            &record.file_name,
                            &record.content_type,
                            &record.byte_size,
                            &record.sha256,
                            &record.retention_years,
                            &store::iso(record.retain_until),
                            &expires_at,
                        ],
                    )
                    .await?;
                let id: i64 = row.get(0);
                Ok((
                    (),
                    vec![Change {
                        kind: "finance.attachments.staged".into(),
                        id,
                        old: Value::Null,
                        new: json!({
                            "source": record.source,
                            "target_key": tkey,
                            "slot_index": slot_index,
                            "file_name": record.file_name,
                            "byte_size": record.byte_size,
                            "sha256": record.sha256,
                        }),
                    }],
                ))
            })
        })
        .await?;
        tx.commit().await?;
        Ok(capture)
    }

    /// Stages `file` for an existing Finance record after verifying permissions,
    /// record existence and standing SHA-256 deduplication.
    pub(crate) async fn stage_for_document(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        source: &str,
        document_id: i64,
        file: &NewFile,
        request_key: Option<&str>,
    ) -> Result<StagedCapture> {
        let registered = self.registered(source)?;
        let sha256 = sha256_hex(&file.content);
        let document = {
            let client = db.get().await.map_err(Error::from)?;
            authorize(&**client, scope, company_id, CREATE).await?;
            authorize(&**client, scope, company_id, bilibi_finance_ledger::VIEW).await?;
            ensure_writable(&**client, scope, company_id, false).await?;
            let document = self
                .source_document(
                    SourceClient::Client(client),
                    scope,
                    company_id,
                    registered,
                    document_id,
                )
                .await?;
            if store::has_standing_sha256(
                &**client,
                scope.tenant(),
                company_id,
                registered.id,
                document_id,
                &sha256,
            )
            .await?
            {
                return Err(AttachmentError::DuplicateAttachment);
            }
            document
        };
        let target_key = format!("doc:{document_id}");
        self.stage_file(
            db,
            scope,
            company_id,
            registered.id,
            document.date,
            file,
            StageKey {
                target_key: &target_key,
                request_key,
                slot_index: 0,
            },
        )
        .await
    }

    /// Promotes a staged artifact to statutory records-grade retention via
    /// `Artifacts::retain_in`, consumes its staging row and links it to
    /// `document_id` atomically inside `tx`. A rollback undoes both retention
    /// and the attachment link.
    pub async fn attach_staged(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        source: &str,
        document_id: i64,
        staged: &StagedCapture,
    ) -> Result<Attachment> {
        authorize(tx.sql(), scope, company_id, CREATE).await?;
        authorize(tx.sql(), scope, company_id, bilibi_finance_ledger::VIEW).await?;
        lock_writable(tx, scope, company_id).await?;
        let registered = self.registered(source)?;
        if staged.source != registered.id {
            return Err(AttachmentError::CaptureMismatch);
        }
        let locked = tx
            .sql()
            .query_opt(
                &format!(
                    "SELECT id, document_date::text AS document_date, \
                     file_name, content_type, byte_size, sha256, retention_years, \
                     to_char(retain_until AT TIME ZONE 'UTC','{}') AS retain_until, \
                     target_key, slot_index \
                     FROM finance_attachments_staged \
                     WHERE tenant_id=$1 AND company_id=$2 AND uploaded_by_user_id=$3 \
                       AND source=$4 AND artifact_id=$5::text::uuid \
                       AND expires_at > clock_timestamp() \
                     FOR UPDATE",
                    store::ISO
                ),
                &[
                    &scope.tenant(),
                    &company_id,
                    &scope.user(),
                    &registered.id,
                    &staged.artifact_id,
                ],
            )
            .await
            .map_err(Error::from)?
            .ok_or(AttachmentError::CaptureMismatch)?;
        let staged_row_id: i64 = locked.get("id");
        let db_date = store::date(locked.get("document_date"));
        let db_name: String = locked.get("file_name");
        let db_type: String = locked.get("content_type");
        let db_size: i64 = locked.get("byte_size");
        let db_sha: String = locked.get("sha256");
        let db_years: i32 = locked.get("retention_years");
        let db_until = store::timestamp(locked.get("retain_until"));
        let db_target: String = locked.get("target_key");
        let db_slot: i32 = locked.get("slot_index");
        if db_date != staged.document_date
            || db_name != staged.file_name
            || db_type != staged.content_type
            || db_size != staged.byte_size
            || db_sha != staged.sha256
        {
            return Err(AttachmentError::CaptureMismatch);
        }

        let document = self
            .source_document(
                SourceClient::Transaction(tx.sql()),
                scope,
                company_id,
                registered,
                document_id,
            )
            .await?;
        if document.date != db_date {
            return Err(AttachmentError::CaptureMismatch);
        }
        if store::has_standing_sha256(
            tx.sql(),
            scope.tenant(),
            company_id,
            registered.id,
            document_id,
            &db_sha,
        )
        .await?
        {
            return Err(AttachmentError::DuplicateAttachment);
        }

        // Recompute retention from the live company setting inside the locked
        // write transaction so a concurrent retention lengthening is honored.
        let years = self
            .retention_years(tx.sql(), scope, company_id)
            .await?
            .max(db_years);
        let year_end = self
            .financial_year_end(tx.sql(), scope, company_id, document.date)
            .await?;
        let until = retention::until(year_end, years).max(db_until);
        let reason = format!(
            "{}: kept {years} years after the financial year ending {year_end}",
            registered.id
        );
        let owner = owner::ArtifactOwner::user();
        let company =
            OrganisationId::new(company_id).map_err(|_| AttachmentError::CompanyNotFound)?;
        self.artifacts
            .for_owner(scope, company, &owner)
            .retain_in(
                tx,
                &staged.artifact_id,
                SystemTime::from(until),
                Some(&reason),
            )
            .await?;

        let source_id = registered.id;
        tx.mutate(move |sql| {
            Box::pin(async move {
                sql.execute(
                    "DELETE FROM finance_attachments_staged WHERE id=$1",
                    &[&staged_row_id],
                )
                .await?;
                Ok((
                    (),
                    vec![Change {
                        kind: "finance.attachments.staged".into(),
                        id: staged_row_id,
                        old: json!({
                            "source": source_id,
                            "target_key": db_target,
                            "slot_index": db_slot,
                        }),
                        new: Value::Null,
                    }],
                ))
            })
        })
        .await?;

        let capture = Capture {
            source: registered.id.to_owned(),
            document_date: document.date,
            artifact_id: staged.artifact_id.clone(),
            file_name: db_name,
            content_type: db_type,
            byte_size: db_size,
            sha256: db_sha,
            retention_years: years,
            retain_until: until,
        };
        let attachment = self
            .insert(
                tx,
                scope,
                company_id,
                registered,
                document_id,
                &document,
                &capture,
            )
            .await?;
        Ok(self.present(attachment))
    }
}
