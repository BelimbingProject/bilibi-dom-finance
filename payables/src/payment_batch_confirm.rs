//! Bank confirmation return-file parsing, reconciliation and immutable commit.
use crate::{
    authorize, invalid, join,
    payment_batch_export::{
        artifact_error, content_type_shaped, retain_until, sha256_hex, BatchArtifactOwner,
        StagedArtifact, CONFIRMATION_KIND,
    },
    payment_batch_store::{self as bstore, sum_money},
    payment_batches::{
        BatchConfirmationInput, BatchConfirmationPreview, BatchConfirmationPreviewItem,
        PaymentBatch, PaymentBatchItem,
    },
    payment_formats::{BatchConfirmationOutcome, BatchConfirmationRow},
    settings::{optional, string},
    store::{self, Table},
    Error, MutationTransaction, OperationClient, Payables, PayablesError, Result, POST_PAYMENTS,
};
use bilibi_database::Db;
use bilibi_party_ids::OrganisationId;
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::BTreeMap;

const MAX_CONFIRMATION_BYTES: usize = 512 * 1024;

impl Payables {
    pub(crate) async fn evaluate_confirmation_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        batch_id: i64,
        input: &BatchConfirmationInput,
    ) -> Result<(PaymentBatch, BatchConfirmationPreview)> {
        let file_name = string(&input.file_name, "file_name", 255, true)?
            .ok_or_else(|| invalid("file_name", "is required"))?;
        if input.bytes.is_empty() {
            return Err(invalid("content", "confirmation file is empty"));
        }
        if input.bytes.len() > MAX_CONFIRMATION_BYTES {
            return Err(invalid(
                "content",
                "confirmation file must be at most 512 KiB",
            ));
        }
        let content_type = match input.content_type.as_deref().map(str::trim) {
            None | Some("") => "text/csv".to_owned(),
            Some(ct) => {
                if !content_type_shaped(ct) {
                    return Err(invalid("content_type", "is invalid"));
                }
                ct.to_owned()
            }
        };
        let batch = bstore::fetch_batch(c, &self.formats, s.tenant(), company, batch_id).await?;
        if batch.status != "exported" {
            return Err(match batch.status.as_str() {
                "confirmed" => PayablesError::PaymentBatchConfirmed,
                "cancelled" => PayablesError::PaymentBatchCancelled,
                _ => PayablesError::PaymentBatchNotExported,
            });
        }
        let format = self
            .formats
            .get(&batch.format_key)
            .ok_or(PayablesError::PaymentFormatUnavailable)?;
        let rows = format
            .parse_confirmation(&input.bytes)
            .map_err(|e| invalid("content", e.message))?;
        let preview = match_confirmation_rows(
            &batch,
            format.display_name(),
            file_name,
            content_type,
            &input.bytes,
            rows,
        )?;
        Ok((batch, preview))
    }

    pub async fn preview_payment_batch_confirmation(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        batch_id: i64,
        input: &BatchConfirmationInput,
    ) -> Result<BatchConfirmationPreview> {
        let c = db.get().await.map_err(Error::from)?;
        self.preview_payment_batch_confirmation_on(&**c, s, company, batch_id, input)
            .await
    }

    pub(crate) async fn preview_payment_batch_confirmation_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        batch_id: i64,
        input: &BatchConfirmationInput,
    ) -> Result<BatchConfirmationPreview> {
        crate::agent_operations::authorize_on(c, s, company, POST_PAYMENTS).await?;
        let (_, preview) = self
            .evaluate_confirmation_on(c, s, company, batch_id, input)
            .await?;
        Ok(preview)
    }

    pub(crate) async fn stage_confirmation_artifact(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        batch_id: i64,
        input: &BatchConfirmationInput,
    ) -> Result<StagedArtifact> {
        let preview = {
            let c = db.get().await.map_err(Error::from)?;
            authorize(&**c, s, company, POST_PAYMENTS).await?;
            self.evaluate_confirmation_on(&**c, s, company, batch_id, input)
                .await?
                .1
        };
        self.put_batch_artifact(
            db,
            s,
            company,
            batch_id,
            CONFIRMATION_KIND,
            &preview.file_name,
            &preview.content_type,
            &input.bytes,
        )
        .await
    }

    pub async fn confirm_payment_batch(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        batch_id: i64,
        input: &BatchConfirmationInput,
    ) -> Result<PaymentBatch> {
        {
            let c = db.get_mut().await.map_err(Error::from)?;
            let tx = self
                .write(
                    c,
                    s,
                    company,
                    POST_PAYMENTS,
                    "finance.payables.confirm_payment_batch_check",
                )
                .await?;
            let check = self
                .evaluate_confirmation_on(tx.sql(), s, company, batch_id, input)
                .await;
            tx.rollback().await?;
            check?;
        }
        let staged = self
            .stage_confirmation_artifact(db, s, company, batch_id, input)
            .await?;
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.confirm_payment_batch",
            )
            .await?;
        let batch = self
            .confirm_payment_batch_on(&mut tx, s, company, batch_id, input, Some(&staged))
            .await?;
        tx.commit().await?;
        Ok(batch)
    }

    pub(crate) async fn confirm_payment_batch_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        batch_id: i64,
        input: &BatchConfirmationInput,
        staged: Option<&StagedArtifact>,
    ) -> Result<PaymentBatch> {
        join(tx, s, company, POST_PAYMENTS).await?;
        let (batch, preview) = self
            .evaluate_confirmation_on(tx.sql(), s, company, batch_id, input)
            .await?;
        if let Some(staged) = staged {
            if staged.sha256 != preview.sha256 {
                return Err(PayablesError::Failed(Error::Conflict));
            }
        }
        let tenant = s.tenant();
        let actor_user = s.user();
        let actor_imp = s.impersonator().map(|p| p.user());
        let accepted_count = preview.accepted_count;
        let rejected_count = preview.rejected_count;
        let conf_record = json!({
            "tenant_id": tenant,
            "company_id": company,
            "batch_id": batch_id,
            "format_key": preview.format_key,
            "artifact_id": staged.map(|st| st.artifact_id.clone()),
            "file_name": preview.file_name,
            "content_type": preview.content_type,
            "byte_size": preview.byte_size,
            "sha256": preview.sha256,
            "accepted_count": accepted_count,
            "rejected_count": rejected_count,
            "imported_by_user_id": actor_user,
            "imported_by_impersonator_id": actor_imp,
        });
        let item_updates = preview.items;

        tx.mutate(move |sql| {
            Box::pin(async move {
                let (_, conf_change) =
                    store::insert(sql, Table::PaymentBatchConfirmations, conf_record).await?;
                let mut changes = vec![conf_change];
                for u in item_updates {
                    let before_item =
                        store::raw(sql, Table::PaymentBatchItems, tenant, company, u.item_id)
                            .await?;
                    sql.execute(
                        "UPDATE finance_payables_payment_batch_items \
                         SET status=$4, bank_reference=$5, confirmation_detail=$6 \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        &[
                            &tenant,
                            &company,
                            &u.item_id,
                            &u.outcome.as_str(),
                            &u.bank_reference,
                            &u.detail,
                        ],
                    )
                    .await?;
                    let after_item =
                        store::raw(sql, Table::PaymentBatchItems, tenant, company, u.item_id)
                            .await?;
                    changes.push(store::update_change(
                        Table::PaymentBatchItems,
                        u.item_id,
                        before_item,
                        after_item,
                    ));
                }
                let before_batch =
                    store::raw(sql, Table::PaymentBatches, tenant, company, batch_id).await?;
                sql.execute(
                    "UPDATE finance_payables_payment_batches \
                     SET status='confirmed', accepted_count=$4, rejected_count=$5, \
                         confirmed_by_user_id=$6, confirmed_by_impersonator_id=$7 \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                    &[
                        &tenant,
                        &company,
                        &batch_id,
                        &accepted_count,
                        &rejected_count,
                        &actor_user,
                        &actor_imp,
                    ],
                )
                .await?;
                let after_batch =
                    store::raw(sql, Table::PaymentBatches, tenant, company, batch_id).await?;
                changes.push(store::update_change(
                    Table::PaymentBatches,
                    batch_id,
                    before_batch,
                    after_batch,
                ));
                Ok(((), changes))
            })
        })
        .await?;

        if let Some(staged) = staged {
            let org = OrganisationId::new(company).map_err(|_| PayablesError::CompanyNotFound)?;
            self.artifacts
                .for_owner(s, org, &BatchArtifactOwner)
                .retain_in(
                    tx,
                    &staged.artifact_id,
                    retain_until(batch.payment_date),
                    Some("Payment batch confirmation"),
                )
                .await
                .map_err(artifact_error)?;
        }

        bstore::fetch_batch(tx.sql(), &self.formats, tenant, company, batch_id).await
    }
}

fn match_confirmation_rows(
    batch: &PaymentBatch,
    format_display_name: &str,
    file_name: String,
    content_type: String,
    bytes: &[u8],
    rows: Vec<BatchConfirmationRow>,
) -> Result<BatchConfirmationPreview> {
    if rows.is_empty() {
        return Err(invalid("content", "confirmation file contains no rows"));
    }
    let mut matched: BTreeMap<i64, (BatchConfirmationOutcome, Option<String>, Option<String>)> =
        BTreeMap::new();
    for (idx, row) in rows.into_iter().enumerate() {
        let row_label = idx + 1;
        let candidates: Vec<&PaymentBatchItem> = batch
            .items
            .iter()
            .filter(|item| {
                let by_line = row.line_number.is_some_and(|n| n == item.line_number);
                let by_pid = row.payment_id.is_some_and(|id| id == item.payment_id);
                let by_pno = row
                    .payment_number
                    .is_some_and(|no| no == item.payment_number);
                by_line || by_pid || by_pno
            })
            .collect();
        let item = match candidates.as_slice() {
            [one] => *one,
            [] => {
                return Err(invalid(
                    "content",
                    format!(
                        "confirmation row {row_label} matches no payment in batch #{}",
                        batch.batch_number
                    ),
                ))
            }
            _ => {
                return Err(invalid(
                    "content",
                    format!("confirmation row {row_label} has conflicting identifiers"),
                ))
            }
        };
        if row.line_number.is_some_and(|n| n != item.line_number)
            || row.payment_id.is_some_and(|id| id != item.payment_id)
            || row
                .payment_number
                .is_some_and(|no| no != item.payment_number)
        {
            return Err(invalid(
                "content",
                format!(
                    "confirmation row {row_label} identifiers disagree with batch line {}",
                    item.line_number
                ),
            ));
        }
        if let Some(amount) = row.amount {
            let expected: Decimal = item.amount.amount();
            if amount != expected {
                return Err(invalid(
                    "content",
                    format!(
                        "confirmation row {row_label} amount {amount} differs from batch line {} amount {expected}",
                        item.line_number
                    ),
                ));
            }
        }
        let bank_ref = optional(&row.bank_reference, "bank_reference", 120)?;
        let detail = optional(&row.detail, "detail", 500)?;
        if matched
            .insert(item.id, (row.outcome, bank_ref, detail))
            .is_some()
        {
            return Err(invalid(
                "content",
                format!(
                    "batch line {} appears twice in confirmation file",
                    item.line_number
                ),
            ));
        }
    }

    let mut preview_items = Vec::with_capacity(batch.items.len());
    let mut accepted_count = 0i32;
    let mut rejected_count = 0i32;
    let mut accepted_amounts = Vec::new();
    let mut rejected_amounts = Vec::new();

    for item in &batch.items {
        let Some((outcome, bank_reference, detail)) = matched.remove(&item.id) else {
            return Err(invalid(
                "content",
                format!(
                    "confirmation file omits batch line {} (payment #{})",
                    item.line_number, item.payment_number
                ),
            ));
        };
        match outcome {
            BatchConfirmationOutcome::Accepted => {
                accepted_count += 1;
                accepted_amounts.push(item.amount);
            }
            BatchConfirmationOutcome::Rejected => {
                rejected_count += 1;
                rejected_amounts.push(item.amount);
            }
        }
        preview_items.push(BatchConfirmationPreviewItem {
            item_id: item.id,
            line_number: item.line_number,
            payment_id: item.payment_id,
            payment_number: item.payment_number,
            request_id: item.request_id,
            request_number: item.request_number,
            party_code: item.party_code.clone(),
            party_name: item.party_name.clone(),
            amount: item.amount,
            outcome,
            bank_reference,
            detail,
        });
    }

    Ok(BatchConfirmationPreview {
        batch_id: batch.id,
        batch_number: batch.batch_number,
        format_key: batch.format_key.clone(),
        format_display_name: format_display_name.to_owned(),
        file_name,
        content_type,
        byte_size: bytes.len() as i64,
        sha256: sha256_hex(bytes),
        accepted_count,
        rejected_count,
        accepted_amount: sum_money(accepted_amounts),
        rejected_amount: sum_money(rejected_amounts),
        currency_code: batch.currency_code.clone(),
        items: preview_items,
    })
}
