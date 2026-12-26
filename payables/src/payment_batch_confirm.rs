//! Bank outcomes of a payment batch: return-file parsing, reconciliation and
//! immutable commit, and one payment marked rejected by hand, with its undo.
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
    payment_formats::{
        BatchConfirmationContext, BatchConfirmationItem, BatchConfirmationOutcome,
        BatchConfirmationRow, PaymentFormatReader,
    },
    settings::{optional, string},
    store::{self, Table},
    Error, MutationTransaction, OperationClient, Payables, PayablesError, Result, Vendor,
    POST_PAYMENTS,
};
use bilibi_database::Db;
use bilibi_finance_ledger::PartyLinks;
use bilibi_party_ids::OrganisationId;
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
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
        if batch.status != "exported"
            && !(batch.status == "confirmed"
                && batch
                    .items
                    .iter()
                    .any(PaymentBatchItem::can_replace_manual_rejection))
        {
            return Err(match batch.status.as_str() {
                "confirmed" if batch.items.iter().any(|i| i.rejected_by_user_id.is_some()) => {
                    PayablesError::PaymentBatchConfirmedByHand
                }
                "confirmed" => PayablesError::PaymentBatchConfirmed,
                "cancelled" => PayablesError::PaymentBatchCancelled,
                _ => PayablesError::PaymentBatchNotExported,
            });
        }
        let format = self
            .formats
            .get(&batch.format_key)
            .ok_or(PayablesError::PaymentFormatUnavailable)?;

        let book = self.ledger.get_book_on(c, s, company).await?;
        let batch_units = crate::currency::minor_units_for(c, &book, &batch.currency_code).await?;
        let accounts = self.ledger.list_accounts_on(c, s, company).await?;
        let paid_from = accounts
            .iter()
            .find(|a| a.id == batch.paid_from_account_id)
            .ok_or_else(|| invalid("paid_from_account_id", "is not an account of this company"))?;
        let company_facts = PartyLinks::new(&self.parties)
            .summary(c, s, "company", company)
            .await?;
        let paid_from_bank = crate::bank_accounts::find_by_ledger_account(
            c,
            s.tenant(),
            company,
            batch.paid_from_account_id,
        )
        .await?;

        let mut vendors_by_id: BTreeMap<i64, Vendor> = BTreeMap::new();
        let mut confirm_items = Vec::with_capacity(batch.items.len());
        for item in &batch.items {
            let (bank_account_number, bank_code, payee_id) = if let Some(vid) = item.vendor_id {
                let v = match vendors_by_id.get(&vid) {
                    Some(v) => v,
                    None => {
                        let loaded = self.vendor_read_on(c, s, company, vid).await?;
                        vendors_by_id.entry(vid).or_insert(loaded)
                    }
                };
                (
                    v.bank_account_number.clone(),
                    v.bank_code.clone(),
                    v.payee_id.clone(),
                )
            } else {
                (None, None, None)
            };
            confirm_items.push(BatchConfirmationItem {
                line_number: item.line_number,
                item_id: item.id,
                request_id: item.request_id,
                request_number: item.request_number,
                payment_id: item.payment_id,
                payment_number: item.payment_number,
                vendor_id: item.vendor_id,
                party_key: item.party_key.clone(),
                party_code: item.party_code.clone(),
                party_name: item.party_name.clone(),
                amount: item.amount,
                currency_code: item.currency_code.clone(),
                payment_reference: item.payment_reference.clone(),
                status: item.status.clone(),
                bank_account_number,
                bank_code,
                payee_id,
            });
        }

        let confirm_context = BatchConfirmationContext {
            company_id: company,
            company_code: company_facts.code,
            company_name: company_facts.name,
            company_tax_id: company_facts.tax_id,
            company_registration_number: company_facts.registration_number,
            batch_id: batch.id,
            batch_number: batch.batch_number,
            payment_date: batch.payment_date,
            paid_from_account_id: paid_from.id,
            paid_from_account_code: paid_from.code.clone(),
            paid_from_account_name: paid_from.name.clone(),
            paid_from_bank_account_number: paid_from_bank
                .as_ref()
                .and_then(|b| b.bank_account_number.clone()),
            paid_from_bank_code: paid_from_bank.as_ref().and_then(|b| b.bank_code.clone()),
            paid_from_payer_id: paid_from_bank.as_ref().and_then(|b| b.payer_id.clone()),
            currency_code: batch.currency_code.clone(),
            minor_units: batch_units,
            reference: batch.reference.clone(),
            description: batch.description.clone(),
            items: confirm_items,
        };
        let reader = PaymentFormatReader {
            scope: s,
            client: c,
            settings: &self.settings,
        };
        let rows = format
            .parse_confirmation(&reader, &confirm_context, &input.bytes)
            .await
            .map_err(|e| invalid("content", e.message))?;
        let mut undo_blockers = BTreeMap::new();
        for item in batch
            .items
            .iter()
            .filter(|i| i.rejected_by_user_id.is_some() && !i.can_replace_manual_rejection())
        {
            if let Some(why) = bstore::rejection_undo_blocker(c, s.tenant(), company, item).await? {
                undo_blockers.insert(item.id, why);
            }
        }
        let preview = match_confirmation_rows(
            &batch,
            &undo_blockers,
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
        let conf_record = json!({
            "format_key": preview.format_key,
            "artifact_id": staged.map(|st| st.artifact_id.clone()),
            "file_name": preview.file_name,
            "content_type": preview.content_type,
            "byte_size": preview.byte_size,
            "sha256": preview.sha256,
        });
        let outcomes = preview
            .items
            .into_iter()
            .map(|i| ItemOutcome {
                item_id: i.item_id,
                outcome: i.outcome,
                bank_reference: i.bank_reference,
                detail: i.detail,
            })
            .collect();
        record_outcomes(tx, s, company, &batch, conf_record, outcomes).await?;

        if let Some(staged) = staged {
            let org = OrganisationId::new(company).map_err(|_| PayablesError::CompanyNotFound)?;
            let today = bilibi_datetime::company_today(tx.sql(), s, Some(org)).await?;
            self.artifacts
                .for_owner(s, org, &BatchArtifactOwner)
                .retain_in(
                    tx,
                    &staged.artifact_id,
                    retain_until(batch.payment_date, today),
                    Some("Payment batch confirmation"),
                )
                .await
                .map_err(artifact_error)?;
        }

        bstore::fetch_batch(tx.sql(), &self.formats, s.tenant(), company, batch_id).await
    }

    /// The batch, its item and the reason of one payment the bank rejected.
    /// Refuses a payment that is not waiting for the bank.
    pub(crate) async fn prepare_reject_batch_payment(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        batch_id: i64,
        payment_id: i64,
        reason: &str,
    ) -> Result<(PaymentBatch, PaymentBatchItem, String)> {
        let batch = bstore::fetch_batch(c, &self.formats, s.tenant(), company, batch_id).await?;
        let item = batch
            .items
            .iter()
            .find(|i| i.payment_id == payment_id)
            .cloned()
            .ok_or_else(|| invalid("payment_id", "is not in this payment batch"))?;
        match item.status.as_str() {
            "exported" => {}
            "accepted" => return Err(PayablesError::PaymentAcceptedByBank),
            "rejected" => return Err(PayablesError::PaymentRejectedByBank),
            "cancelled" => return Err(PayablesError::PaymentBatchCancelled),
            _ => return Err(PayablesError::PaymentBatchNotExportedYet),
        }
        let reason = string(reason, "reason", 500, true)?
            .ok_or_else(|| invalid("reason", "cannot be blank"))?;
        Ok((batch, item, reason))
    }

    /// The batch and its item of one rejection marked by hand that can still
    /// be undone.
    pub(crate) async fn prepare_undo_batch_rejection(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        batch_id: i64,
        payment_id: i64,
    ) -> Result<(PaymentBatch, PaymentBatchItem)> {
        let batch = bstore::fetch_batch(c, &self.formats, s.tenant(), company, batch_id).await?;
        let item = batch
            .items
            .iter()
            .find(|i| i.payment_id == payment_id)
            .cloned()
            .ok_or_else(|| invalid("payment_id", "is not in this payment batch"))?;
        if item.status != "rejected" {
            return Err(PayablesError::PaymentNotRejected);
        }
        if item.rejected_by_user_id.is_none() {
            return Err(PayablesError::RejectionFromBankFile);
        }
        if let Some(why) = bstore::rejection_undo_blocker(c, s.tenant(), company, &item).await? {
            return Err(PayablesError::RejectionUndoBlocked(why));
        }
        Ok((batch, item))
    }

    /// Takes back a rejection marked by hand: the payment waits for the bank
    /// again, and a batch it had confirmed is exported again.
    pub async fn undo_batch_rejection(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        batch_id: i64,
        payment_id: i64,
    ) -> Result<PaymentBatch> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.undo_batch_rejection",
            )
            .await?;
        let batch = self
            .undo_batch_rejection_on(&mut tx, s, company, batch_id, payment_id)
            .await?;
        tx.commit().await?;
        Ok(batch)
    }

    pub(crate) async fn undo_batch_rejection_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        batch_id: i64,
        payment_id: i64,
    ) -> Result<PaymentBatch> {
        join(tx, s, company, POST_PAYMENTS).await?;
        let (batch, item) = self
            .prepare_undo_batch_rejection(tx.sql(), s, company, batch_id, payment_id)
            .await?;
        remove_rejection(tx, s, company, &batch, item.id).await?;
        bstore::fetch_batch(tx.sql(), &self.formats, s.tenant(), company, batch_id).await
    }

    /// Records a manual bank rejection and releases the active batch line.
    /// A new batch still checks the payment against current eligibility rules.
    pub async fn reject_batch_payment(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        batch_id: i64,
        payment_id: i64,
        reason: &str,
    ) -> Result<PaymentBatch> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.reject_batch_payment",
            )
            .await?;
        let batch = self
            .reject_batch_payment_on(&mut tx, s, company, batch_id, payment_id, reason)
            .await?;
        tx.commit().await?;
        Ok(batch)
    }

    pub(crate) async fn reject_batch_payment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        batch_id: i64,
        payment_id: i64,
        reason: &str,
    ) -> Result<PaymentBatch> {
        // The company lock comes first, so a confirmation import running at
        // the same time has either committed or waits for this one.
        join(tx, s, company, POST_PAYMENTS).await?;
        let (batch, item, reason) = self
            .prepare_reject_batch_payment(tx.sql(), s, company, batch_id, payment_id, reason)
            .await?;
        record_outcomes(
            tx,
            s,
            company,
            &batch,
            json!({"format_key": batch.format_key, "rejected_item_id": item.id}),
            vec![ItemOutcome {
                item_id: item.id,
                outcome: BatchConfirmationOutcome::Rejected,
                bank_reference: None,
                detail: Some(reason),
            }],
        )
        .await?;
        bstore::fetch_batch(tx.sql(), &self.formats, s.tenant(), company, batch_id).await
    }
}

/// What the bank did with one batch line.
struct ItemOutcome {
    item_id: i64,
    outcome: BatchConfirmationOutcome,
    bank_reference: Option<String>,
    detail: Option<String>,
}

/// Writes bank outcomes: the append-only record saying where they came from
/// (`record`: a return file, or the one item a person marked rejected), each
/// item, and the batch's counts and status.
async fn record_outcomes(
    tx: &mut MutationTransaction<'_>,
    s: &Scope,
    company: i64,
    batch: &PaymentBatch,
    mut record: Value,
    outcomes: Vec<ItemOutcome>,
) -> Result<()> {
    let tenant = s.tenant();
    let batch_id = batch.id;
    let actor_user = s.user();
    let actor_imp = s.impersonator().map(|p| p.user());
    let settled = |status: &str| batch.items.iter().filter(|i| i.status == status).count() as i32;
    let accepted = outcomes
        .iter()
        .filter(|o| o.outcome == BatchConfirmationOutcome::Accepted)
        .count() as i32;
    let rejected = outcomes.len() as i32 - accepted;
    let replaces = |item: &PaymentBatchItem| {
        item.can_replace_manual_rejection() && outcomes.iter().any(|o| o.item_id == item.id)
    };
    let replaced_count = batch.items.iter().filter(|item| replaces(item)).count() as i32;
    let was_confirmed = batch.status == "confirmed";
    let total_accepted = settled("accepted") + accepted;
    let total_rejected = settled("rejected") + rejected - replaced_count;
    let next_status = if total_accepted + total_rejected == batch.item_count {
        "confirmed"
    } else {
        "exported"
    };
    let confirmed_by_user = (next_status == "confirmed").then_some(actor_user);
    let confirmed_by_imp = (next_status == "confirmed").then_some(actor_imp).flatten();
    let reconciled_requests: Vec<i64> = if record["rejected_item_id"].is_null() {
        batch
            .items
            .iter()
            .filter(|item| {
                item.needs_bank_reconciliation()
                    && outcomes.iter().any(|outcome| outcome.item_id == item.id)
            })
            .map(|item| item.request_id)
            .collect()
    } else {
        Vec::new()
    };
    let replaced_ids: Vec<i64> = batch
        .items
        .iter()
        .filter(|item| replaces(item))
        .map(|item| item.id)
        .collect();
    record["tenant_id"] = json!(tenant);
    record["company_id"] = json!(company);
    record["batch_id"] = json!(batch_id);
    record["accepted_count"] = json!(accepted);
    record["rejected_count"] = json!(rejected);
    record["imported_by_user_id"] = json!(actor_user);
    record["imported_by_impersonator_id"] = json!(actor_imp);

    tx.mutate(move |sql| {
        Box::pin(async move {
            let (_, conf_change) =
                store::insert(sql, Table::PaymentBatchConfirmations, record).await?;
            let mut changes = vec![conf_change];
            for u in outcomes {
                let before_item =
                    store::raw(sql, Table::PaymentBatchItems, tenant, company, u.item_id).await?;
                if replaced_ids.contains(&u.item_id) {
                    sql.execute(
                        "UPDATE finance_payables_payment_batch_items
                         SET status='exported', bank_reference=NULL, confirmation_detail=NULL
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        &[&tenant, &company, &u.item_id],
                    ).await?;
                    let removed = sql.query_one(
                        "DELETE FROM finance_payables_payment_batch_confirmations c
                         WHERE tenant_id=$1 AND company_id=$2 AND rejected_item_id=$3
                         RETURNING c.id, to_jsonb(c)",
                        &[&tenant, &company, &u.item_id],
                    ).await?;
                    changes.push(store::update_change(
                        Table::PaymentBatchConfirmations, removed.get(0), removed.get(1), Value::Null,
                    ));
                }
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
                    store::raw(sql, Table::PaymentBatchItems, tenant, company, u.item_id).await?;
                changes.push(store::update_change(
                    Table::PaymentBatchItems,
                    u.item_id,
                    before_item,
                    after_item,
                ));
            }
            let reviewed = sql
                .query(
                    "WITH prior AS MATERIALIZED (
                   SELECT id, to_jsonb(r) AS before FROM finance_payables_payment_requests r
                   WHERE tenant_id=$1 AND company_id=$2 AND id=ANY($3)
                 )
                 UPDATE finance_payables_payment_requests r
                 SET needs_paid_review=false, bank_review_resolved=true
                 FROM prior WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=prior.id
                 RETURNING r.id, prior.before, to_jsonb(r)",
                    &[&tenant, &company, &reconciled_requests],
                )
                .await?;
            changes.extend(reviewed.iter().map(|row| {
                store::update_change(Table::Requests, row.get(0), row.get(1), row.get(2))
            }));
            let before_batch =
                store::raw(sql, Table::PaymentBatches, tenant, company, batch_id).await?;
            if was_confirmed {
                sql.execute(
                    "UPDATE finance_payables_payment_batches
                     SET status='exported', confirmed_by_user_id=NULL, confirmed_by_impersonator_id=NULL
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                    &[&tenant, &company, &batch_id],
                ).await?;
            }
            sql.execute(
                "UPDATE finance_payables_payment_batches \
                 SET status=$4, accepted_count=$5, rejected_count=$6, \
                     confirmed_by_user_id=$7, confirmed_by_impersonator_id=$8 \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                &[
                    &tenant,
                    &company,
                    &batch_id,
                    &next_status,
                    &total_accepted,
                    &total_rejected,
                    &confirmed_by_user,
                    &confirmed_by_imp,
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
    Ok(())
}

/// Takes one rejection marked by hand out of the bank outcomes: its item
/// waits for the bank again and the batch's counts and status follow.
async fn remove_rejection(
    tx: &mut MutationTransaction<'_>,
    s: &Scope,
    company: i64,
    batch: &PaymentBatch,
    item_id: i64,
) -> Result<()> {
    let tenant = s.tenant();
    let batch_id = batch.id;
    let accepted = batch.accepted_count.unwrap_or(0);
    let rejected = batch.rejected_count.unwrap_or(0) - 1;
    let settled = accepted + rejected > 0;
    let accepted = settled.then_some(accepted);
    let rejected = settled.then_some(rejected);

    tx.mutate(move |sql| {
        Box::pin(async move {
            let before_item =
                store::raw(sql, Table::PaymentBatchItems, tenant, company, item_id).await?;
            sql.execute(
                "UPDATE finance_payables_payment_batch_items \
                 SET status='exported', bank_reference=NULL, confirmation_detail=NULL \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                &[&tenant, &company, &item_id],
            )
            .await?;
            let after_item =
                store::raw(sql, Table::PaymentBatchItems, tenant, company, item_id).await?;
            let removed = sql
                .query_one(
                    "DELETE FROM finance_payables_payment_batch_confirmations c \
                     WHERE tenant_id=$1 AND company_id=$2 AND rejected_item_id=$3 \
                     RETURNING c.id, to_jsonb(c)",
                    &[&tenant, &company, &item_id],
                )
                .await?;
            let before_batch =
                store::raw(sql, Table::PaymentBatches, tenant, company, batch_id).await?;
            sql.execute(
                "UPDATE finance_payables_payment_batches \
                 SET status='exported', accepted_count=$4, rejected_count=$5, \
                     confirmed_by_user_id=NULL, confirmed_by_impersonator_id=NULL \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                &[&tenant, &company, &batch_id, &accepted, &rejected],
            )
            .await?;
            let after_batch =
                store::raw(sql, Table::PaymentBatches, tenant, company, batch_id).await?;
            Ok((
                (),
                vec![
                    store::update_change(
                        Table::PaymentBatchItems,
                        item_id,
                        before_item,
                        after_item,
                    ),
                    store::update_change(
                        Table::PaymentBatchConfirmations,
                        removed.get(0),
                        removed.get(1),
                        Value::Null,
                    ),
                    store::update_change(
                        Table::PaymentBatches,
                        batch_id,
                        before_batch,
                        after_batch,
                    ),
                ],
            ))
        })
    })
    .await?;
    Ok(())
}

fn find_item_for_row<'a>(
    batch: &'a PaymentBatch,
    row_label: usize,
    row: &BatchConfirmationRow,
    row_ref: Option<&str>,
) -> Result<&'a PaymentBatchItem> {
    let has_numeric =
        row.line_number.is_some() || row.payment_id.is_some() || row.payment_number.is_some();
    let candidates: Vec<&PaymentBatchItem> = if has_numeric {
        batch
            .items
            .iter()
            .filter(|item| {
                row.line_number.is_some_and(|n| n == item.line_number)
                    || row.payment_id.is_some_and(|id| id == item.payment_id)
                    || row
                        .payment_number
                        .is_some_and(|no| no == item.payment_number)
            })
            .collect()
    } else if let Some(ref_text) = row_ref {
        let exact: Vec<&PaymentBatchItem> = batch
            .items
            .iter()
            .filter(|item| item.payment_reference.as_deref().map(str::trim) == Some(ref_text))
            .collect();
        if !exact.is_empty() {
            exact
        } else {
            batch
                .items
                .iter()
                .filter(|item| {
                    item.payment_reference
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|ir| ir.eq_ignore_ascii_case(ref_text))
                })
                .collect()
        }
    } else {
        return Err(invalid(
            "content",
            format!("confirmation row {row_label} has no payment identifier"),
        ));
    };

    match candidates.as_slice() {
        [one] => Ok(*one),
        [] => Err(invalid(
            "content",
            format!(
                "confirmation row {row_label} matches no payment in batch #{}",
                batch.batch_number
            ),
        )),
        _ => Err(invalid(
            "content",
            format!(
                "confirmation row {row_label} matches multiple payments in batch #{}",
                batch.batch_number
            ),
        )),
    }
}

fn match_confirmation_rows(
    batch: &PaymentBatch,
    undo_blockers: &BTreeMap<i64, String>,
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
        let row_ref = row
            .payment_reference
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let item = find_item_for_row(batch, row_label, &row, row_ref)?;
        let ref_disagrees = row_ref.is_some_and(|r| {
            !item
                .payment_reference
                .as_deref()
                .map(str::trim)
                .is_some_and(|ir| ir.eq_ignore_ascii_case(r))
        });
        if row.line_number.is_some_and(|n| n != item.line_number)
            || row.payment_id.is_some_and(|id| id != item.payment_id)
            || row
                .payment_number
                .is_some_and(|no| no != item.payment_number)
            || ref_disagrees
        {
            return Err(invalid(
                "content",
                format!(
                    "confirmation row {row_label} identifiers disagree with batch line {}",
                    item.line_number
                ),
            ));
        }
        // A person may mark a payment rejected before the bank's file arrives;
        // the file saying the same must still settle the other lines.
        let marked_rejected = item.rejected_by_user_id.is_some();
        let replaces_rejection = item.can_replace_manual_rejection();
        if marked_rejected
            && row.outcome == BatchConfirmationOutcome::Accepted
            && !replaces_rejection
        {
            let next = undo_blockers.get(&item.id).map_or_else(
                || "Choose Undo rejection on that line, then import the file again".to_owned(),
                |why| format!("{why}. To import the other lines, remove this one from the file"),
            );
            return Err(invalid(
                "content",
                format!(
                    "batch line {} was marked as rejected, but this file says the bank paid it. {next}",
                    item.line_number
                ),
            ));
        }
        if item.status != "exported" && !marked_rejected {
            return Err(invalid(
                "content",
                format!(
                    "batch line {} is already confirmed ({})",
                    item.line_number, item.status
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
        if marked_rejected && !replaces_rejection {
            continue;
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

    if matched.is_empty() {
        return Err(invalid(
            "content",
            "every payment in this file is already marked as rejected",
        ));
    }

    let mut preview_items = Vec::new();
    let mut accepted_count = 0i32;
    let mut rejected_count = 0i32;
    let mut pending_count = 0i32;
    let mut accepted_amounts = Vec::new();
    let mut rejected_amounts = Vec::new();
    let mut pending_amounts = Vec::new();

    for item in &batch.items {
        if let Some((outcome, bank_reference, detail)) = matched.remove(&item.id) {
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
        } else if item.status == "exported" {
            // Omitted lines stay pending (exported) with no rejection.
            pending_count += 1;
            pending_amounts.push(item.amount);
        }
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
        pending_count,
        accepted_amount: sum_money(accepted_amounts),
        rejected_amount: sum_money(rejected_amounts),
        pending_amount: sum_money(pending_amounts),
        currency_code: batch.currency_code.clone(),
        items: preview_items,
    })
}
