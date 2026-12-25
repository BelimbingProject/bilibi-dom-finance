//! Payment batch file generation and retained `base/artifacts` storage/downloads.
use crate::{
    authorize, invalid, join, payment_batch_store as bstore,
    payment_batches::{BatchExportPreview, BatchFile, PaymentBatch},
    payment_formats::{
        BatchExportContext, BatchExportItem, ExportedPaymentFile, PaymentFileFormat,
        PaymentFormatReader,
    },
    store::{self, Table},
    Error, MutationTransaction, OperationClient, Payables, PayablesError, Result, Vendor, MODULE,
    POST_PAYMENTS, VIEW,
};
use bilibi_artifacts::{Operation, Owner, Reference};
use bilibi_company::Directory;
use bilibi_database::Db;
use bilibi_finance_ledger::{MinorUnits, PartyLinks};
use bilibi_party_ids::OrganisationId;
use bilibi_tenancy::{OrganisationDirectory, ProofFuture, Scope};
use jiff::{
    civil::{Date, DateTime},
    tz::TimeZone,
    Span, Timestamp,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc, time::SystemTime};

pub(crate) const EXPORT_KIND: &str = "payment-batch-export";
pub(crate) const CONFIRMATION_KIND: &str = "payment-batch-confirmation";
const RETENTION_YEARS: i64 = 7;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StagedArtifact {
    pub artifact_id: String,
    pub file_name: String,
    pub content_type: String,
    pub byte_size: i64,
    pub sha256: String,
}

pub(crate) struct BatchArtifactOwner;

impl Owner for BatchArtifactOwner {
    fn owner_id(&self) -> &'static str {
        MODULE
    }

    fn authorize<'a>(
        &'a self,
        client: &'a dyn bilibi_tenancy::ReadClient,
        scope: &'a Scope,
        company: OrganisationId,
        operation: Operation,
        reference: Option<&'a Reference>,
    ) -> ProofFuture<'a, ()> {
        Box::pin(async move {
            if operation != Operation::Purge
                && !reference.is_some_and(|r| {
                    matches!(r.kind.as_str(), EXPORT_KIND | CONFIRMATION_KIND)
                        && r.subject.parse::<i64>().is_ok_and(|id| id > 0)
                })
            {
                return Err(Error::Forbidden);
            }
            let capability = match operation {
                Operation::Read => VIEW,
                Operation::Create | Operation::Retain | Operation::Delete | Operation::Purge => {
                    POST_PAYMENTS
                }
            };
            bilibi_company::authorize_work_target(client, scope, company.get(), capability).await?;
            let target = Directory
                .lookup(client, scope, company)
                .await?
                .ok_or(Error::NotFound)?;
            if target.archived && operation != Operation::Read {
                return Err(Error::Forbidden);
            }
            Ok(())
        })
    }
}

pub(crate) fn retain_until(payment_date: Date, today: Date) -> SystemTime {
    let base_year = payment_date.year().max(today.year());
    let end = Date::constant(base_year, 12, 31)
        .checked_add(Span::new().years(RETENTION_YEARS))
        .unwrap_or_else(|_| Date::constant(2100, 12, 31));
    let stamp = DateTime::from(end)
        .with()
        .hour(23)
        .minute(59)
        .second(59)
        .subsec_nanosecond(999_999_000)
        .build()
        .ok()
        .and_then(|dt| dt.to_zoned(TimeZone::UTC).ok())
        .map_or(Timestamp::MAX, |z| z.timestamp());
    SystemTime::from(stamp)
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub(crate) fn content_type_shaped(value: &str) -> bool {
    let base = value.split(';').next().unwrap_or("").trim();
    let word = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
    };
    value.len() <= 128
        && base
            .split_once('/')
            .is_some_and(|(a, b)| word(a) && word(b))
}

pub(crate) fn artifact_error(error: bilibi_artifacts::Error) -> PayablesError {
    match error {
        bilibi_artifacts::Error::Database(Error::Forbidden | Error::Unauthorized) => {
            PayablesError::Unauthorized
        }
        bilibi_artifacts::Error::Database(Error::NotFound) => PayablesError::CompanyNotFound,
        bilibi_artifacts::Error::NotFound => PayablesError::PaymentBatchNotFound,
        other => PayablesError::BatchStorage(other.code()),
    }
}

impl Payables {
    pub(crate) async fn build_export_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        batch_id: i64,
    ) -> Result<(
        PaymentBatch,
        Arc<dyn PaymentFileFormat>,
        ExportedPaymentFile,
        MinorUnits,
    )> {
        let batch = bstore::fetch_batch(c, &self.formats, s.tenant(), company, batch_id).await?;
        if batch.status != "draft" {
            return Err(match batch.status.as_str() {
                "cancelled" => PayablesError::PaymentBatchCancelled,
                "confirmed" => PayablesError::PaymentBatchConfirmed,
                _ => PayablesError::PaymentBatchNotDraft,
            });
        }
        // A draft can predate the paid flag or the order supplier check.
        // Recheck before generating bytes and again in the locked commit.
        if let Some(row) = c.query_opt(
            "SELECT i.line_number, r.already_paid, r.needs_paid_review
             FROM finance_payables_payment_batch_items i
             JOIN finance_payables_payment_requests r
               ON r.tenant_id=i.tenant_id AND r.company_id=i.company_id AND r.id=i.request_id
             WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.batch_id=$3
               AND (r.already_paid OR r.needs_paid_review OR EXISTS (
                  SELECT 1 FROM finance_payables_request_supplier_issues x
                  WHERE x.tenant_id=r.tenant_id AND x.company_id=r.company_id AND x.request_id=r.id))
             ORDER BY i.line_number LIMIT 1",
            &[&s.tenant(),&company,&batch_id],
        ).await? {
            let line: i32 = row.get(0);
            let reason = if row.get::<_, bool>(1) {
                "was already paid"
            } else if row.get::<_, bool>(2) {
                "needs a bank statement check"
            } else {
                "needs a supplier check"
            };
            return Err(invalid("batch_id", format!("Cancel this batch and exclude line {line}, which {reason}.")));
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
        let mut export_items = Vec::with_capacity(batch.items.len());
        for item in &batch.items {
            let p = crate::payments::payment(c, s.tenant(), company, item.payment_id).await?;
            if p.reversed_by_payment_id.is_some() {
                return Err(PayablesError::AlreadyReversed);
            }
            let (
                party_kind,
                party_tax_id,
                party_registration_number,
                party_national_id,
                bank_account_number,
                bank_code,
                payee_id,
            ) = if let Some(vid) = item.vendor_id {
                let v = match vendors_by_id.get(&vid) {
                    Some(v) => v,
                    None => {
                        let loaded = self.vendor_read_on(c, s, company, vid).await?;
                        vendors_by_id.entry(vid).or_insert(loaded)
                    }
                };
                (
                    Some(v.record_kind.clone()),
                    v.party.tax_id.clone(),
                    v.party.registration_number.clone(),
                    v.national_id.clone(),
                    v.bank_account_number.clone(),
                    v.bank_code.clone(),
                    v.payee_id.clone(),
                )
            } else {
                let (tax_id, reg_id) = bstore::frozen_party_tax_facts_for_payment(
                    c,
                    s.tenant(),
                    company,
                    item.payment_id,
                )
                .await?;
                (None, tax_id, reg_id, None, None, None, None)
            };
            export_items.push(BatchExportItem {
                line_number: item.line_number,
                item_id: item.id,
                request_id: item.request_id,
                request_number: item.request_number,
                payment_id: item.payment_id,
                payment_number: item.payment_number,
                vendor_id: item.vendor_id,
                party_kind,
                party_key: item.party_key.clone(),
                party_code: item.party_code.clone(),
                party_name: item.party_name.clone(),
                party_tax_id,
                party_registration_number,
                party_national_id,
                bank_account_number,
                bank_code,
                payee_id,
                amount: item.amount,
                currency_code: item.currency_code.clone(),
                exchange_rate: item.exchange_rate,
                functional_amount: item.functional_amount,
                payment_reference: item.payment_reference.clone(),
                document_numbers: bstore::document_numbers_for_payment(
                    c,
                    s.tenant(),
                    company,
                    item.payment_id,
                )
                .await?,
            });
        }

        let context = BatchExportContext {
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
            total_amount: batch.total_amount,
            functional_total_amount: batch.functional_total_amount,
            items: export_items,
        };
        let reader = PaymentFormatReader {
            scope: s,
            client: c,
            settings: &self.settings,
        };
        let exported = format
            .generate_export(&reader, &context)
            .await
            .map_err(|e| PayablesError::PaymentFormatFailed(e.message))?;
        let file_name = exported.file_name.trim().to_owned();
        let media_type = exported.media_type.trim().to_owned();
        if file_name.is_empty()
            || file_name.chars().count() > 255
            || exported.bytes.is_empty()
            || !content_type_shaped(&media_type)
        {
            return Err(PayablesError::PaymentFormatFailed(
                "format adapter returned an empty or malformed payment file".into(),
            ));
        }
        Ok((
            batch,
            format,
            ExportedPaymentFile {
                file_name,
                media_type,
                bytes: exported.bytes,
            },
            batch_units,
        ))
    }

    pub async fn preview_payment_batch_export(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        batch_id: i64,
    ) -> Result<BatchExportPreview> {
        let c = db.get().await.map_err(Error::from)?;
        self.preview_payment_batch_export_on(&**c, s, company, batch_id)
            .await
    }

    pub(crate) async fn preview_payment_batch_export_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        batch_id: i64,
    ) -> Result<BatchExportPreview> {
        crate::agent_operations::authorize_on(c, s, company, POST_PAYMENTS).await?;
        let (batch, format, file, _) = self.build_export_on(c, s, company, batch_id).await?;
        let preview_lines = std::str::from_utf8(&file.bytes)
            .map(|text| text.lines().take(20).map(str::to_owned).collect())
            .unwrap_or_default();
        Ok(BatchExportPreview {
            batch_id: batch.id,
            batch_number: batch.batch_number,
            format_key: batch.format_key,
            format_display_name: format.display_name().to_owned(),
            file_name: file.file_name,
            media_type: file.media_type,
            byte_size: file.bytes.len() as i64,
            sha256: sha256_hex(&file.bytes),
            item_count: batch.item_count,
            total_amount: batch.total_amount,
            currency_code: batch.currency_code,
            preview_lines,
        })
    }

    pub(crate) async fn stage_export_artifact(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        batch_id: i64,
    ) -> Result<StagedArtifact> {
        let (_, _, file, _) = {
            let c = db.get().await.map_err(Error::from)?;
            authorize(&**c, s, company, POST_PAYMENTS).await?;
            self.build_export_on(&**c, s, company, batch_id).await?
        };
        self.put_batch_artifact(
            db,
            s,
            company,
            batch_id,
            EXPORT_KIND,
            &file.file_name,
            &file.media_type,
            &file.bytes,
        )
        .await
    }

    pub(crate) async fn put_batch_artifact(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        batch_id: i64,
        kind: &str,
        file_name: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> Result<StagedArtifact> {
        let org = OrganisationId::new(company).map_err(|_| PayablesError::CompanyNotFound)?;
        let metadata = self
            .artifacts
            .for_owner(s, org, &BatchArtifactOwner)
            .put(
                db,
                Reference {
                    subject: batch_id.to_string(),
                    kind: kind.to_owned(),
                },
                bytes,
                content_type,
            )
            .await
            .map_err(artifact_error)?;
        Ok(StagedArtifact {
            artifact_id: metadata.id,
            file_name: file_name.to_owned(),
            content_type: content_type.to_owned(),
            byte_size: metadata.byte_size,
            sha256: metadata.sha256,
        })
    }

    pub async fn export_payment_batch(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        batch_id: i64,
    ) -> Result<PaymentBatch> {
        {
            let c = db.get_mut().await.map_err(Error::from)?;
            let tx = self
                .write(
                    c,
                    s,
                    company,
                    POST_PAYMENTS,
                    "finance.payables.export_payment_batch_check",
                )
                .await?;
            let check = self.build_export_on(tx.sql(), s, company, batch_id).await;
            tx.rollback().await?;
            check?;
        }
        let staged = self.stage_export_artifact(db, s, company, batch_id).await?;
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.export_payment_batch",
            )
            .await?;
        let batch = self
            .export_payment_batch_on(&mut tx, s, company, batch_id, &staged)
            .await?;
        tx.commit().await?;
        Ok(batch)
    }

    pub(crate) async fn export_payment_batch_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        batch_id: i64,
        staged: &StagedArtifact,
    ) -> Result<PaymentBatch> {
        join(tx, s, company, POST_PAYMENTS).await?;
        let (batch, _, file, _) = self.build_export_on(tx.sql(), s, company, batch_id).await?;
        if sha256_hex(&file.bytes) != staged.sha256 {
            return Err(PayablesError::Failed(Error::Conflict));
        }
        let tenant = s.tenant();
        let actor_user = s.user();
        let actor_imp = s.impersonator().map(|p| p.user());
        let item_ids: Vec<i64> = batch.items.iter().map(|i| i.id).collect();
        let artifact_id = staged.artifact_id.clone();
        let file_name = staged.file_name.clone();
        let content_type = staged.content_type.clone();
        let byte_size = staged.byte_size;
        let sha256 = staged.sha256.clone();

        tx.mutate(move |sql| {
            Box::pin(async move {
                let before_batch =
                    store::raw(sql, Table::PaymentBatches, tenant, company, batch_id).await?;
                sql.execute(
                    "UPDATE finance_payables_payment_batches \
                     SET status='exported', export_artifact_id=$4, export_file_name=$5, \
                         export_content_type=$6, export_byte_size=$7, export_sha256=$8, \
                         exported_by_user_id=$9, exported_by_impersonator_id=$10 \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                    &[
                        &tenant,
                        &company,
                        &batch_id,
                        &artifact_id,
                        &file_name,
                        &content_type,
                        &byte_size,
                        &sha256,
                        &actor_user,
                        &actor_imp,
                    ],
                )
                .await?;
                let after_batch =
                    store::raw(sql, Table::PaymentBatches, tenant, company, batch_id).await?;
                let mut changes = vec![store::update_change(
                    Table::PaymentBatches,
                    batch_id,
                    before_batch,
                    after_batch,
                )];
                for item_id in item_ids {
                    let before_item =
                        store::raw(sql, Table::PaymentBatchItems, tenant, company, item_id).await?;
                    sql.execute(
                        "UPDATE finance_payables_payment_batch_items \
                         SET status='exported' \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        &[&tenant, &company, &item_id],
                    )
                    .await?;
                    let after_item =
                        store::raw(sql, Table::PaymentBatchItems, tenant, company, item_id).await?;
                    changes.push(store::update_change(
                        Table::PaymentBatchItems,
                        item_id,
                        before_item,
                        after_item,
                    ));
                }
                Ok(((), changes))
            })
        })
        .await?;

        let org = OrganisationId::new(company).map_err(|_| PayablesError::CompanyNotFound)?;
        let today = bilibi_datetime::company_today(tx.sql(), s, Some(org)).await?;
        self.artifacts
            .for_owner(s, org, &BatchArtifactOwner)
            .retain_in(
                tx,
                &staged.artifact_id,
                retain_until(batch.payment_date, today),
                Some("Payment batch export"),
            )
            .await
            .map_err(artifact_error)?;

        bstore::fetch_batch(tx.sql(), &self.formats, tenant, company, batch_id).await
    }

    pub async fn read_payment_batch_export(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        batch_id: i64,
    ) -> Result<BatchFile> {
        let batch = {
            let c = db.get().await.map_err(Error::from)?;
            authorize(&**c, s, company, VIEW).await?;
            bstore::fetch_batch(&**c, &self.formats, s.tenant(), company, batch_id).await?
        };
        let artifact_id = batch
            .export_artifact_id
            .ok_or(PayablesError::PaymentBatchNotExportedYet)?;
        let file_name = batch
            .export_file_name
            .ok_or(PayablesError::PaymentBatchNotExportedYet)?;
        let content_type = batch
            .export_content_type
            .ok_or(PayablesError::PaymentBatchNotExportedYet)?;
        let expected_sha = batch
            .export_sha256
            .ok_or(PayablesError::PaymentBatchNotExportedYet)?;
        let org = OrganisationId::new(company).map_err(|_| PayablesError::CompanyNotFound)?;
        let document = self
            .artifacts
            .for_owner(s, org, &BatchArtifactOwner)
            .read(db, &artifact_id)
            .await
            .map_err(artifact_error)?;
        if document.metadata.sha256 != expected_sha
            || document.metadata.reference.subject != batch_id.to_string()
        {
            return Err(PayablesError::BatchStorage("integrity"));
        }
        Ok(BatchFile {
            file_name,
            content_type,
            bytes: document.bytes,
        })
    }

    pub async fn read_payment_batch_confirmation(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        batch_id: i64,
    ) -> Result<BatchFile> {
        let batch = {
            let c = db.get().await.map_err(Error::from)?;
            authorize(&**c, s, company, VIEW).await?;
            bstore::fetch_batch(&**c, &self.formats, s.tenant(), company, batch_id).await?
        };
        let conf = batch
            .confirmation
            .ok_or(PayablesError::PaymentBatchConfirmationNotFound)?;
        let artifact_id = conf
            .artifact_id
            .ok_or(PayablesError::PaymentBatchConfirmationNotFound)?;
        let org = OrganisationId::new(company).map_err(|_| PayablesError::CompanyNotFound)?;
        let document = self
            .artifacts
            .for_owner(s, org, &BatchArtifactOwner)
            .read(db, &artifact_id)
            .await
            .map_err(artifact_error)?;
        if document.metadata.sha256 != conf.sha256
            || document.metadata.reference.subject != batch_id.to_string()
        {
            return Err(PayablesError::BatchStorage("integrity"));
        }
        Ok(BatchFile {
            file_name: conf.file_name,
            content_type: conf.content_type,
            bytes: document.bytes,
        })
    }
}
