//! Automatic and idempotent staging of fiscal credit and debit notes for
//! posted settlement adjustments (such as early-payment cash discounts and
//! their reversals), through the ledger's fiscal seam.
//!
//! When Receivables posts a cash-discount settlement, it hands the discounted
//! allocations to this module inside the settlement's own audited transaction.
//! For each allocation whose settled invoice has a validated (non-consolidated)
//! sale e-invoice, a Type 02 Credit Note is staged (`issued`, linked to
//! `cash_discount:<allocation_id>` and the receipt's ledger entry) referencing
//! that original invoice's code number and UUID. On receipt reversal, a
//! matching Type 03 Debit Note is staged (`cash_discount_reversal:<allocation_id>`,
//! linked to the reversal entry) referencing the same original invoice.
//!
//! Staging is idempotent: re-running or retrying while a non-replaceable note
//! (`issued`, `released`, `submitted`, `valid`, `rejected`, `consolidated`)
//! already exists for that source record writes nothing and returns the
//! existing note with `created: false`. If an earlier note was refused, found
//! invalid, or cancelled, retrying stages a replacement under the next free
//! code number.
mod draft;

use self::draft::{is_concrete_record, validated_originals, Evaluated, PreparedNote};
use crate::authority::Authority;
use crate::code_lists::{self, Codes};
use crate::documents;
use crate::fiscal::{ledger_error, may, newest, production_first, replaceable, standing, START};
use crate::source_links;
use crate::{authorize, Einvoice, EinvoiceError, FieldError, Result, ISSUE, VIEW};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_ledger::{
    FiscalAdjustment, FiscalAdjustmentKind, FiscalAdjustmentPreview, FiscalStagingResult,
    FiscalStanding, SkippedFiscalNote, StagedFiscalNote, FISCAL_ADJUSTMENT_PAGE,
};
use bilibi_module_registry::RegistryError;
use bilibi_party_ids::OrganisationId;
use bilibi_tenancy::{OrganisationDirectory, Scope};
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Einvoice>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Einvoice>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate e-invoice settlement notes binding".into()))
}

pub(crate) fn bound() -> Option<&'static Einvoice> {
    OWNER.get().map(Arc::as_ref)
}

/// Standing and staging readiness of one posted settlement adjustment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SettlementNoteStatus {
    pub module: String,
    pub record: String,
    pub kind: FiscalAdjustmentKind,
    pub settlement_reference: String,
    pub invoice_reference: String,
    pub adjustment_date: String,
    pub currency_code: String,
    pub amount: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exchange_rate: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_document_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_code_number: Option<String>,
    pub document_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<FiscalStanding>,
    pub ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
}

impl Einvoice {
    async fn company_name_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
    ) -> std::result::Result<Option<String>, Error> {
        let Ok(org_id) = OrganisationId::new(company_id) else {
            return Ok(None);
        };
        Ok(bilibi_company::Directory
            .lookup(client, scope, org_id)
            .await?
            .map(|org| org.name))
    }

    async fn issue_settings_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        name: String,
    ) -> Result<(crate::Supplier, String)> {
        match client.transaction() {
            Some(tx) => self.issue_settings(tx, scope, company_id, name).await,
            None => {
                self.issue_settings(client.sql_client().await?, scope, company_id, name)
                    .await
            }
        }
    }

    async fn load_codes_on(
        client: &dyn OperationClient,
        tenant: i64,
        company_id: i64,
        authority_id: &str,
    ) -> std::result::Result<BTreeMap<String, Codes>, Error> {
        let mut codes = BTreeMap::new();
        for list in code_lists::lists(authority_id) {
            codes.insert(
                list.to_owned(),
                code_lists::codes(client, tenant, company_id, authority_id, list).await?,
            );
        }
        Ok(codes)
    }

    /// Read-only preview of staging fiscal adjustment notes.
    pub(crate) async fn preview_adjustments_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        adjustments: &[FiscalAdjustment],
    ) -> std::result::Result<Vec<FiscalAdjustmentPreview>, Error> {
        if adjustments.is_empty() {
            return Ok(Vec::new());
        }
        let authority = Self::authority();
        let can_issue = may(client, scope, company_id, ISSUE).await?;
        let can_view = can_issue || may(client, scope, company_id, VIEW).await?;
        if !can_view {
            return Ok(Vec::new());
        }
        let Some(name) = self.company_name_on(client, scope, company_id).await? else {
            return Ok(Vec::new());
        };
        let (profile, environment) = self
            .issue_settings_on(client, scope, company_id, name)
            .await
            .map_err(einvoice_to_db)?;
        let codes = Self::load_codes_on(client, scope.tenant(), company_id, authority.id()).await?;
        let now = Timestamp::now();
        let mut staged_in_batch = BTreeSet::new();
        let mut reserved_codes = BTreeSet::new();
        let mut previews = Vec::with_capacity(adjustments.len());
        let known =
            known_notes(client, scope, company_id, &environment, adjustments, false).await?;
        let originals = if can_issue {
            validated_originals(
                client,
                scope.tenant(),
                company_id,
                &environment,
                adjustments,
                &known,
                false,
            )
            .await?
        } else {
            BTreeMap::new()
        };

        for adj in adjustments {
            let debit = adj.kind == FiscalAdjustmentKind::DebitNote;
            let doc_type = authority.adjustment_document_type(debit).to_owned();
            if !can_issue {
                // Still check whether a note already exists so viewers see standing.
                let already = if is_concrete_record(&adj.record) {
                    known.get(&adj.record).and_then(|(id, number, status)| {
                        if replaceable(status) {
                            None
                        } else {
                            Some(standing(
                                adj.record.clone(),
                                *id,
                                number.clone(),
                                status.clone(),
                            ))
                        }
                    })
                } else {
                    None
                };
                previews.push(FiscalAdjustmentPreview {
                    record: adj.record.clone(),
                    kind: adj.kind,
                    settlement_reference: adj.settlement_reference.clone(),
                    invoice_reference: adj.invoice_reference.clone(),
                    currency_code: adj.currency_code.clone(),
                    amount: adj.amount,
                    exchange_rate: None,
                    original_document_id: None,
                    original_code_number: None,
                    document_type: doc_type,
                    code_number: None,
                    will_stage: false,
                    skip_reason: already
                        .is_none()
                        .then(|| bilibi_ui::forbidden("issue e-invoices")),
                    already_staged: already,
                });
                continue;
            }
            match self
                .evaluate_adjustment(
                    client,
                    scope,
                    company_id,
                    adj,
                    &profile,
                    &environment,
                    &codes,
                    &staged_in_batch,
                    &known,
                    &originals,
                    &reserved_codes,
                    now,
                )
                .await?
            {
                Evaluated::AlreadyStaged(existing) => {
                    previews.push(FiscalAdjustmentPreview {
                        record: adj.record.clone(),
                        kind: adj.kind,
                        settlement_reference: adj.settlement_reference.clone(),
                        invoice_reference: adj.invoice_reference.clone(),
                        currency_code: adj.currency_code.clone(),
                        amount: adj.amount,
                        exchange_rate: None,
                        original_document_id: None,
                        original_code_number: None,
                        document_type: doc_type,
                        code_number: Some(existing.number.clone()),
                        already_staged: Some(existing),
                        will_stage: false,
                        skip_reason: None,
                    });
                }
                Evaluated::Ready(prepared) => {
                    if !debit && is_concrete_record(&adj.record) {
                        staged_in_batch.insert(adj.record.clone());
                    }
                    reserved_codes.insert(prepared.valid.code_number.clone());
                    previews.push(FiscalAdjustmentPreview {
                        record: adj.record.clone(),
                        kind: adj.kind,
                        settlement_reference: adj.settlement_reference.clone(),
                        invoice_reference: adj.invoice_reference.clone(),
                        currency_code: prepared.valid.currency_code,
                        amount: prepared.valid.line_extension_amount,
                        exchange_rate: prepared.valid.exchange_rate,
                        original_document_id: Some(prepared.original_document_id),
                        original_code_number: Some(prepared.original_code_number),
                        document_type: prepared.valid.document_type,
                        code_number: Some(prepared.valid.code_number),
                        already_staged: None,
                        will_stage: true,
                        skip_reason: None,
                    });
                }
                Evaluated::Skipped { original, reason } => {
                    previews.push(FiscalAdjustmentPreview {
                        record: adj.record.clone(),
                        kind: adj.kind,
                        settlement_reference: adj.settlement_reference.clone(),
                        invoice_reference: adj.invoice_reference.clone(),
                        currency_code: adj.currency_code.clone(),
                        amount: adj.amount,
                        exchange_rate: None,
                        original_document_id: original.as_ref().map(|(id, _)| *id),
                        original_code_number: original.map(|(_, code)| code),
                        document_type: doc_type,
                        code_number: None,
                        already_staged: None,
                        will_stage: false,
                        skip_reason: Some(reason),
                    });
                }
            }
        }
        Ok(previews)
    }

    /// Stages fiscal adjustment notes inside the caller's audited
    /// `MutationTransaction` (which already holds the company's write lock).
    /// Never fails the caller when an adjustment is ineligible or the actor
    /// lacks `finance.einvoice.documents.issue`; ineligible items are reported
    /// in `skipped`. Idempotent for already-staged non-replaceable notes.
    pub(crate) async fn stage_adjustments_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        adjustments: &[FiscalAdjustment],
    ) -> std::result::Result<FiscalStagingResult, Error> {
        let mut outcome = FiscalStagingResult::default();
        if adjustments.is_empty() {
            return Ok(outcome);
        }
        if !may(tx.sql(), scope, company_id, ISSUE).await? {
            for adj in adjustments {
                outcome.skipped.push(SkippedFiscalNote {
                    record: adj.record.clone(),
                    kind: adj.kind,
                    reason: bilibi_ui::forbidden("issue e-invoices"),
                });
            }
            return Ok(outcome);
        }
        let Some(name) = self.company_name_on(tx.sql(), scope, company_id).await? else {
            return Ok(outcome);
        };
        let (profile, environment) = self
            .issue_settings_on(tx.sql(), scope, company_id, name)
            .await
            .map_err(einvoice_to_db)?;
        let authority = Self::authority();
        let codes =
            Self::load_codes_on(tx.sql(), scope.tenant(), company_id, authority.id()).await?;
        let now = Timestamp::now();
        let mut staged_in_batch = BTreeSet::new();
        let reserved_codes = BTreeSet::new();
        let known = known_notes(
            tx.sql(),
            scope,
            company_id,
            &environment,
            adjustments,
            false,
        )
        .await?;
        let originals = validated_originals(
            tx.sql(),
            scope.tenant(),
            company_id,
            &environment,
            adjustments,
            &known,
            true,
        )
        .await?;

        for adj in adjustments {
            if !is_concrete_record(&adj.record) || adj.ledger_entry_id <= 0 {
                outcome.skipped.push(SkippedFiscalNote {
                    record: adj.record.clone(),
                    kind: adj.kind,
                    reason: "Adjustment source reference is incomplete".into(),
                });
                continue;
            }
            match self
                .evaluate_adjustment(
                    tx.sql(),
                    scope,
                    company_id,
                    adj,
                    &profile,
                    &environment,
                    &codes,
                    &staged_in_batch,
                    &known,
                    &originals,
                    &reserved_codes,
                    now,
                )
                .await?
            {
                Evaluated::AlreadyStaged(existing) => {
                    outcome.staged.push(StagedFiscalNote {
                        record: adj.record.clone(),
                        kind: adj.kind,
                        document_id: existing
                            .href
                            .rsplit('/')
                            .next()
                            .and_then(|id| id.parse().ok())
                            .unwrap_or_default(),
                        code_number: existing.number,
                        status: existing.status,
                        href: existing.href,
                        created: false,
                    });
                }
                Evaluated::Ready(prepared) => {
                    let PreparedNote {
                        environment,
                        valid,
                        supplier,
                        buyer,
                        details,
                        source,
                        original_document_id,
                        ..
                    } = *prepared;
                    let document_type = valid.document_type.clone();
                    let code_number = valid.code_number.clone();
                    let document_id = documents::insert_document(
                        tx,
                        scope,
                        company_id,
                        authority.id(),
                        environment.clone(),
                        valid,
                        supplier,
                        buyer,
                        details,
                    )
                    .await?;
                    let (src_module, src_record, src_entry) = (
                        source.module.clone(),
                        source.record.clone(),
                        source.ledger_entry_id,
                    );
                    source_links::record_source_link(tx, scope, company_id, document_id, source)
                        .await?;
                    crate::clearance::action(
                        tx,
                        "finance.einvoice.document.issued",
                        json!({
                            "document_id": document_id,
                            "document_type": document_type,
                            "code_number": code_number,
                            "environment": environment,
                            "original_document_id": original_document_id,
                            "source_module": src_module,
                            "source_record": src_record,
                            "source_ledger_entry_id": src_entry,
                            "staged_from": "cash_discount_settlement",
                        }),
                    )
                    .await?;
                    if adj.kind == FiscalAdjustmentKind::CreditNote {
                        staged_in_batch.insert(adj.record.clone());
                    }
                    outcome.staged.push(StagedFiscalNote {
                        record: adj.record.clone(),
                        kind: adj.kind,
                        document_id,
                        code_number,
                        status: "issued".into(),
                        href: format!("{START}/{document_id}"),
                        created: true,
                    });
                }
                Evaluated::Skipped { reason, .. } => {
                    outcome.skipped.push(SkippedFiscalNote {
                        record: adj.record.clone(),
                        kind: adj.kind,
                        reason,
                    });
                }
            }
        }
        Ok(outcome)
    }

    /// Posted cash-discount adjustments: one named record, or every allocation
    /// oldest-first in allocation-id pages.
    async fn posted_adjustments(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        record: Option<&str>,
    ) -> Result<Vec<FiscalAdjustment>> {
        if record.is_some() {
            return self
                .ledger
                .fiscal_adjustments_on(
                    client,
                    scope,
                    company_id,
                    record,
                    None,
                    FISCAL_ADJUSTMENT_PAGE,
                )
                .await
                .map_err(ledger_error);
        }
        let mut after: Option<i64> = None;
        let mut all = Vec::new();
        loop {
            let page = self
                .ledger
                .fiscal_adjustments_on(
                    client,
                    scope,
                    company_id,
                    None,
                    after,
                    FISCAL_ADJUSTMENT_PAGE,
                )
                .await
                .map_err(ledger_error)?;
            if page.is_empty() {
                break;
            }
            let mut ids = BTreeSet::new();
            let mut max_id = 0_i64;
            for adj in &page {
                if let Some(id) = allocation_id(&adj.record) {
                    ids.insert(id);
                    max_id = max_id.max(id);
                }
            }
            let advanced = after.is_none_or(|prev| max_id > prev);
            if !advanced {
                break;
            }
            let full = ids.len() >= FISCAL_ADJUSTMENT_PAGE as usize;
            all.extend(page);
            if !full || max_id <= 0 {
                break;
            }
            after = Some(max_id);
        }
        Ok(all)
    }

    /// Reads cash-discount settlement adjustments and their fiscal note
    /// standing (`finance.einvoice.view`).
    pub async fn pending_settlement_notes(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<SettlementNoteStatus>> {
        let client = db.get().await.map_err(Error::from)?;
        self.list_settlement_notes_on(&**client, scope, company_id, None, true)
            .await
    }

    pub(crate) async fn list_settlement_notes_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        record: Option<&str>,
        pending_only: bool,
    ) -> Result<Vec<SettlementNoteStatus>> {
        bilibi_company::authorize_work_target(client, scope, company_id, VIEW)
            .await
            .map_err(crate::refusal)?;
        let adjustments = self
            .posted_adjustments(client, scope, company_id, record)
            .await?;
        let previews = self
            .preview_adjustments_on(client, scope, company_id, &adjustments)
            .await?;
        let environment = self.environment(client, scope, company_id).await?;
        let existing =
            known_notes(client, scope, company_id, &environment, &adjustments, true).await?;
        let mut items = Vec::new();
        for (adj, preview) in adjustments.into_iter().zip(previews) {
            let document = existing
                .get(&adj.record)
                .filter(|(_, _, status)| !replaceable(status))
                .map(|(id, number, status)| {
                    standing(adj.record.clone(), *id, number.clone(), status.clone())
                });
            if pending_only
                && !preview.will_stage
                && (preview.already_staged.is_some() || document.is_some())
            {
                continue;
            }
            items.push(SettlementNoteStatus {
                module: adj.module,
                record: adj.record,
                kind: adj.kind,
                settlement_reference: adj.settlement_reference,
                invoice_reference: adj.invoice_reference,
                adjustment_date: adj.adjustment_date,
                currency_code: adj.currency_code,
                amount: adj.amount,
                exchange_rate: preview.exchange_rate,
                original_document_id: preview.original_document_id,
                original_code_number: preview.original_code_number,
                document_type: preview.document_type,
                ready: preview.will_stage,
                skip_reason: preview.skip_reason.filter(|_| document.is_none()),
                document,
            });
        }
        Ok(items)
    }

    /// Stages missing fiscal credit/debit notes for posted cash-discount
    /// settlements and their reversals (`finance.einvoice.documents.issue`).
    /// Idempotent: already-staged notes are returned with `created: false`.
    pub async fn stage_settlement_notes(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        record: Option<&str>,
    ) -> Result<FiscalStagingResult> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                ISSUE,
                "finance.einvoice.stage_settlement_notes",
            )
            .await?;
        let outcome = self
            .stage_settlement_notes_on(&mut tx, scope, company_id, record)
            .await?;
        tx.commit().await?;
        Ok(outcome)
    }

    pub(crate) async fn preview_stage_settlement_notes_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        record: Option<&str>,
    ) -> Result<Vec<FiscalAdjustmentPreview>> {
        let adjustments = self
            .posted_adjustments(client, scope, company_id, record)
            .await?;
        if let Some(rec) = record {
            if adjustments.is_empty() {
                return Err(EinvoiceError::Invalid(vec![FieldError::new(
                    "record",
                    format!("{rec} is not a cash-discount settlement adjustment you can read"),
                )]));
            }
        }
        Ok(self
            .preview_adjustments_on(client, scope, company_id, &adjustments)
            .await?)
    }

    pub(crate) async fn stage_settlement_notes_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        record: Option<&str>,
    ) -> Result<FiscalStagingResult> {
        authorize(tx.sql(), scope, company_id, ISSUE).await?;
        bilibi_company::require_writable(tx.sql(), scope, company_id, true)
            .await
            .map_err(crate::company_write)?;
        let adjustments = self
            .posted_adjustments(tx.sql(), scope, company_id, record)
            .await?;
        if let Some(rec) = record {
            if adjustments.is_empty() {
                return Err(EinvoiceError::Invalid(vec![FieldError::new(
                    "record",
                    format!("{rec} is not a cash-discount settlement adjustment you can read"),
                )]));
            }
        }
        Ok(self
            .stage_adjustments_on(tx, scope, company_id, &adjustments)
            .await?)
    }
}

fn allocation_id(record: &str) -> Option<i64> {
    let rest = record
        .strip_prefix("cash_discount_reversal:")
        .or_else(|| record.strip_prefix("cash_discount:"))?;
    rest.parse().ok().filter(|id| *id > 0)
}

async fn known_notes(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    environment: &str,
    adjustments: &[FiscalAdjustment],
    reading: bool,
) -> std::result::Result<BTreeMap<String, (i64, String, String)>, Error> {
    let mut grouped: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for adj in adjustments {
        let records = grouped.entry(adj.module.as_str()).or_default();
        if is_concrete_record(&adj.record) {
            records.insert(adj.record.clone());
        }
        if let Some(reversed) = &adj.reverses_record {
            if is_concrete_record(reversed) {
                records.insert(reversed.clone());
            }
        }
    }
    let mut known = BTreeMap::new();
    for (module, records) in grouped {
        let records: Vec<String> = records.into_iter().collect();
        for chunk in records.chunks(FISCAL_ADJUSTMENT_PAGE as usize) {
            let tenant = scope.tenant();
            let found = if reading {
                production_first(client, tenant, company_id, environment, module, chunk).await?
            } else {
                newest(client, tenant, company_id, environment, module, chunk).await?
            };
            for (record, id, number, status) in found {
                known.insert(record, (id, number, status));
            }
        }
    }
    Ok(known)
}

pub(crate) fn einvoice_to_db(error: EinvoiceError) -> Error {
    match error {
        EinvoiceError::Failed(err) => err,
        EinvoiceError::Unauthorized => Error::Forbidden,
        EinvoiceError::CompanyNotFound | EinvoiceError::DocumentNotFound => Error::NotFound,
        _ => Error::Internal,
    }
}
