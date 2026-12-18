//! SQL helpers for `finance_attachments_staged`: lookup, quota checks,
//! expired-row pruning and `ArtifactOwner::expire` cleanup.
use crate::{
    staged::{
        StagedCapture, MAX_STAGED_BYTES_PER_TENANT, MAX_STAGED_BYTES_PER_UPLOADER,
        MAX_STAGED_PER_TENANT, MAX_STAGED_PER_UPLOADER,
    },
    store, AttachmentError, Result,
};
use bilibi_database::{Change, Error, MutationTransaction};
use serde_json::{json, Value};
use tokio_postgres::GenericClient;

pub(crate) struct ExistingStage {
    pub(crate) id: i64,
    pub(crate) capture: StagedCapture,
    pub(crate) live: bool,
}

pub(crate) struct StageLookup<'a> {
    pub(crate) tenant: i64,
    pub(crate) company_id: i64,
    pub(crate) user: i64,
    pub(crate) source: &'a str,
    pub(crate) target_key: &'a str,
    pub(crate) request_key: &'a str,
    pub(crate) slot_index: i32,
}

pub(crate) async fn find_staged(
    client: &(impl GenericClient + Sync),
    key: StageLookup<'_>,
) -> bilibi_database::Result<Option<ExistingStage>> {
    let row = client
        .query_opt(
            &format!(
                "SELECT id, source, document_date::text AS document_date, \
                 artifact_id::text AS artifact_id, file_name, content_type, byte_size, sha256, \
                 retention_years, to_char(retain_until AT TIME ZONE 'UTC','{}') AS retain_until, \
                 (expires_at > clock_timestamp()) AS live \
                 FROM finance_attachments_staged \
                 WHERE tenant_id=$1 AND company_id=$2 AND uploaded_by_user_id=$3 \
                   AND source=$4 AND target_key=$5 AND request_key=$6 AND slot_index=$7",
                store::ISO
            ),
            &[
                &key.tenant,
                &key.company_id,
                &key.user,
                &key.source,
                &key.target_key,
                &key.request_key,
                &key.slot_index,
            ],
        )
        .await?;
    Ok(row.map(|row| ExistingStage {
        id: row.get("id"),
        live: row.get("live"),
        capture: StagedCapture {
            source: row.get("source"),
            document_date: store::date(row.get("document_date")),
            artifact_id: row.get("artifact_id"),
            file_name: row.get("file_name"),
            content_type: row.get("content_type"),
            byte_size: row.get("byte_size"),
            sha256: row.get("sha256"),
            retention_years: row.get("retention_years"),
            retain_until: store::timestamp(row.get("retain_until")),
        },
    }))
}

pub(crate) async fn check_caps(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    user: i64,
    add_bytes: i64,
) -> Result<()> {
    let row = client
        .query_one(
            "SELECT \
               count(*) FILTER (WHERE uploaded_by_user_id=$2)::bigint, \
               count(*)::bigint, \
               COALESCE(sum(byte_size) FILTER (WHERE uploaded_by_user_id=$2), 0)::bigint, \
               COALESCE(sum(byte_size), 0)::bigint \
             FROM finance_attachments_staged \
             WHERE tenant_id=$1 AND expires_at > clock_timestamp()",
            &[&tenant, &user],
        )
        .await
        .map_err(Error::from)?;
    let user_count: i64 = row.get(0);
    let tenant_count: i64 = row.get(1);
    let user_bytes: i64 = row.get(2);
    let tenant_bytes: i64 = row.get(3);
    if user_count >= MAX_STAGED_PER_UPLOADER || tenant_count >= MAX_STAGED_PER_TENANT {
        return Err(AttachmentError::TooManyStagedUploads);
    }
    if user_bytes.saturating_add(add_bytes) > MAX_STAGED_BYTES_PER_UPLOADER
        || tenant_bytes.saturating_add(add_bytes) > MAX_STAGED_BYTES_PER_TENANT
    {
        return Err(AttachmentError::StagedStorageQuotaExceeded);
    }
    Ok(())
}

pub(crate) async fn prune_expired_on(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    company_id: i64,
) -> Result<()> {
    let has_expired = tx
        .sql()
        .query_opt(
            "SELECT 1 FROM finance_attachments_staged \
             WHERE tenant_id=$1 AND company_id=$2 AND expires_at <= clock_timestamp() LIMIT 1",
            &[&tenant, &company_id],
        )
        .await
        .map_err(Error::from)?
        .is_some();
    if !has_expired {
        return Ok(());
    }
    tx.mutate(move |sql| {
        Box::pin(async move {
            let rows = sql
                .query(
                    "DELETE FROM finance_attachments_staged \
                     WHERE tenant_id=$1 AND company_id=$2 AND expires_at <= clock_timestamp() \
                     RETURNING id, source, target_key, slot_index",
                    &[&tenant, &company_id],
                )
                .await?;
            let changes = rows
                .into_iter()
                .map(|row| Change {
                    kind: "finance.attachments.staged".into(),
                    id: row.get(0),
                    old: json!({
                        "source": row.get::<_, String>(1),
                        "target_key": row.get::<_, String>(2),
                        "slot_index": row.get::<_, i32>(3),
                    }),
                    new: Value::Null,
                })
                .collect();
            Ok(((), changes))
        })
    })
    .await?;
    Ok(())
}

/// Removes the staging row of an expired artifact inside Base Artifacts'
/// scheduled sweep transaction (`ArtifactOwner::expire`).
pub(crate) async fn expire_artifact_on(
    tx: &mut MutationTransaction<'_>,
    company_id: i64,
    artifact_id: &str,
) -> bilibi_database::Result<()> {
    let existing = tx
        .sql()
        .query_opt(
            "SELECT id, source, target_key, slot_index FROM finance_attachments_staged \
             WHERE company_id=$1 AND artifact_id=$2::text::uuid",
            &[&company_id, &artifact_id],
        )
        .await?;
    let Some(row) = existing else {
        return Ok(());
    };
    let id: i64 = row.get(0);
    let old = json!({
        "source": row.get::<_, String>(1),
        "target_key": row.get::<_, String>(2),
        "slot_index": row.get::<_, i32>(3),
    });
    tx.mutate(move |sql| {
        Box::pin(async move {
            sql.execute("DELETE FROM finance_attachments_staged WHERE id=$1", &[&id])
                .await?;
            Ok((
                (),
                vec![Change {
                    kind: "finance.attachments.staged".into(),
                    id,
                    old,
                    new: Value::Null,
                }],
            ))
        })
    })
    .await?;
    Ok(())
}
