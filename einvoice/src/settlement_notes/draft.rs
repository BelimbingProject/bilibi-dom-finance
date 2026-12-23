//! Draft construction, code-number allocation, original-invoice lookup, and
//! `Draft::validate` evaluation for cash-discount settlement fiscal notes.
use crate::authority::{Authority, Original, ValidationContext};
use crate::code_lists::Codes;
use crate::document::{Details, PartySnapshot};
use crate::documents::{self, SourceLink, STATUS_EVENTS, VALID_STATUSES};
use crate::draft::{Draft, DraftAddress, DraftLine, DraftParty};
use crate::fiscal::{replaceable, standing};
use crate::{Einvoice, EinvoiceError};
use bilibi_agent_api::OperationClient;
use bilibi_database::Error;
use bilibi_finance_ledger::{
    FiscalAdjustment, FiscalAdjustmentKind, FiscalStanding, FiscalTax, FISCAL_ADJUSTMENT_PAGE,
};
use bilibi_tenancy::Scope;
use jiff::Timestamp;
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

const MAX_CODE_LEN: usize = 50;
const BASE_CODE_LIMIT: usize = 44;

/// Prepared note ready to record inside a `MutationTransaction`.
pub(super) struct PreparedNote {
    pub(super) environment: String,
    pub(super) valid: crate::ValidDraft,
    pub(super) supplier: PartySnapshot,
    pub(super) buyer: PartySnapshot,
    pub(super) details: Details,
    pub(super) source: SourceLink,
    pub(super) original_document_id: i64,
    pub(super) original_code_number: String,
}

#[derive(Clone)]
pub(super) struct OriginalLine {
    classification_code: String,
    tax_type: String,
    tax_exemption_reason: Option<String>,
    tariff_code: Option<String>,
    tax_rate: Option<Decimal>,
}

pub(super) struct OriginalDocument {
    id: i64,
    environment: String,
    document_type: String,
    code_number: String,
    currency_code: String,
    exchange_rate: Option<Decimal>,
    buyer: PartySnapshot,
    status: String,
    document_uuid: String,
    lines: Vec<OriginalLine>,
}

pub(super) type OriginalsBySource = BTreeMap<String, BTreeMap<String, OriginalDocument>>;

pub(super) enum Evaluated {
    AlreadyStaged(FiscalStanding),
    Ready(Box<PreparedNote>),
    Skipped {
        original: Option<(i64, String)>,
        reason: String,
    },
}

pub(super) fn is_concrete_record(record: &str) -> bool {
    let Some((prefix, number)) = record.split_once(':') else {
        return false;
    };
    !prefix.is_empty()
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && number.parse::<i64>().is_ok_and(|id| id > 0)
}

fn party_from_snapshot(snapshot: &PartySnapshot) -> DraftParty {
    DraftParty {
        name: snapshot.name.clone(),
        tax_id: snapshot.tax_id.clone(),
        registration_type: snapshot.registration_type.clone(),
        registration_number: snapshot.registration_number.clone(),
        sales_tax_registration: snapshot.sales_tax_registration.clone(),
        email: snapshot.email.clone(),
        phone: snapshot.phone.clone(),
        industry_code: None,
        business_activity: None,
        address: Some(DraftAddress {
            lines: snapshot.address.lines.clone(),
            city: snapshot.address.city.clone(),
            postcode: snapshot.address.postcode.clone(),
            state_code: snapshot.address.state_code.clone(),
            country_code: snapshot.address.country_code.clone(),
        }),
    }
}

fn choose_classification(
    original: &OriginalDocument,
    codes: &BTreeMap<String, Codes>,
    authority: &impl Authority,
) -> String {
    let active = |code: &str| {
        code != "004"
            && codes
                .get("classification")
                .is_some_and(|list| list.contains_key(code))
    };
    let mut distinct = BTreeSet::new();
    let mut first_active = None;
    for line in &original.lines {
        if active(&line.classification_code) {
            if first_active.is_none() {
                first_active = Some(line.classification_code.clone());
            }
            distinct.insert(line.classification_code.as_str());
        }
    }
    if distinct.len() == 1 {
        if let Some(only) = first_active {
            return only;
        }
    }
    let fallback = authority.adjustment_classification_code();
    if active(fallback) {
        return fallback.to_owned();
    }
    first_active.unwrap_or_else(|| fallback.to_owned())
}

fn choose_tax(
    original: &OriginalDocument,
    codes: &BTreeMap<String, Codes>,
    authority: &impl Authority,
) -> (String, Option<String>) {
    let active = |code: &str| {
        codes
            .get("tax_type")
            .is_some_and(|list| list.contains_key(code))
    };
    if let Some(default_untaxed) = authority.tax_type_for(None) {
        if active(default_untaxed) {
            return (default_untaxed.to_owned(), None);
        }
    }
    for line in &original.lines {
        if authority.untaxed(&line.tax_type) && active(&line.tax_type) {
            let reason = authority
                .exempt(&line.tax_type)
                .then(|| line.tax_exemption_reason.clone())
                .flatten();
            return (line.tax_type.clone(), reason);
        }
    }
    (
        authority.tax_type_for(None).unwrap_or("06").to_owned(),
        None,
    )
}

/// The tax type of the original invoice's line at `tax`'s rate, preferring one
/// of its tariff code. A zero rate falls back to the untaxed choice.
fn taxed_type(
    original: &OriginalDocument,
    tax: &FiscalTax,
    codes: &BTreeMap<String, Codes>,
    authority: &impl Authority,
) -> Option<(String, Option<String>)> {
    let at_rate = || {
        original
            .lines
            .iter()
            .filter(|line| line.tax_rate.unwrap_or_default() == tax.tax_rate)
    };
    at_rate()
        .find(|line| line.tariff_code.as_deref().unwrap_or_default() == tax.tariff_code)
        .or_else(|| at_rate().next())
        .map(|line| (line.tax_type.clone(), line.tax_exemption_reason.clone()))
        .or_else(|| {
            tax.tax_rate
                .is_zero()
                .then(|| choose_tax(original, codes, authority))
        })
}

/// One line per tax the receipt gave up, then one for the untaxed rest, so the
/// note's total is the discount and its tax is what the books reversed.
fn note_lines(
    adjustment: &FiscalAdjustment,
    original: &OriginalDocument,
    codes: &BTreeMap<String, Codes>,
    authority: &impl Authority,
) -> std::result::Result<Vec<DraftLine>, String> {
    let classification_code = choose_classification(original, codes, authority);
    let unit_code = codes
        .get("unit")
        .is_some_and(|list| list.contains_key("C62"))
        .then(|| "C62".to_owned());
    let description: String = adjustment.description.chars().take(300).collect();
    let line = |amount: Decimal,
                tax: Decimal,
                rate: Decimal,
                tariff: &str,
                (tax_type, reason): (String, Option<String>)| DraftLine {
        description: Some(description.clone()),
        classification_code: Some(classification_code.clone()),
        tariff_code: (!tariff.is_empty()).then(|| tariff.to_owned()),
        quantity: Some(Decimal::ONE),
        unit_code: unit_code.clone(),
        unit_price: Some(amount),
        tax_type: Some(tax_type),
        tax_rate: Some(rate),
        tax_exemption_reason: reason,
        tax_amount: Some(tax),
        ..DraftLine::default()
    };
    let mut rest = adjustment.amount;
    let mut lines = Vec::new();
    for tax in &adjustment.taxes {
        if tax.taxable_amount.is_zero() && tax.tax_amount.is_zero() {
            continue;
        }
        let chosen = taxed_type(original, tax, codes, authority).ok_or_else(|| {
            format!(
                "Original e-invoice has no line taxed at {}%",
                tax.tax_rate.normalize()
            )
        })?;
        rest -= tax.taxable_amount + tax.tax_amount;
        lines.push(line(
            tax.taxable_amount.normalize(),
            tax.tax_amount.normalize(),
            tax.tax_rate.normalize(),
            &tax.tariff_code,
            chosen,
        ));
    }
    if !rest.is_zero() {
        lines.push(line(
            rest.normalize(),
            Decimal::ZERO,
            Decimal::ZERO,
            "",
            choose_tax(original, codes, authority),
        ));
    }
    Ok(lines)
}

fn base_code_number(adjustment: &FiscalAdjustment) -> String {
    let prefix = match adjustment.kind {
        FiscalAdjustmentKind::CreditNote => "CN-",
        FiscalAdjustmentKind::DebitNote => "DN-",
    };
    let raw = format!(
        "{prefix}{}-{}",
        adjustment.settlement_reference.trim(),
        adjustment.invoice_reference.trim()
    );
    if raw.chars().count() <= BASE_CODE_LIMIT {
        return raw;
    }
    let suffix = adjustment
        .record
        .rsplit_once(':')
        .map(|(_, id)| format!("-{id}"))
        .filter(|s| s.len() <= 16)
        .unwrap_or_default();
    let keep = BASE_CODE_LIMIT.saturating_sub(suffix.chars().count());
    let truncated: String = raw.chars().take(keep).collect();
    format!("{truncated}{suffix}")
}

async fn next_free_code_number(
    client: &dyn OperationClient,
    company_id: i64,
    environment: &str,
    adjustment: &FiscalAdjustment,
    reserved: &BTreeSet<String>,
) -> std::result::Result<String, Error> {
    let base = base_code_number(adjustment);
    if !reserved.contains(&base)
        && !documents::code_number_taken(client, company_id, environment, &base).await?
    {
        return Ok(base);
    }
    for attempt in 2..=999 {
        let suffix = format!("-{attempt}");
        let keep = MAX_CODE_LEN.saturating_sub(suffix.len());
        let stem: String = base.chars().take(keep).collect();
        let candidate = format!("{stem}{suffix}");
        if !reserved.contains(&candidate)
            && !documents::code_number_taken(client, company_id, environment, &candidate).await?
        {
            return Ok(candidate);
        }
    }
    Err(Error::Internal)
}

async fn load_validated_original_chunk(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    module: &str,
    records: &[String],
    invoice_type: &str,
    into: &mut BTreeMap<String, OriginalDocument>,
) -> std::result::Result<(), Error> {
    if records.is_empty() {
        return Ok(());
    }
    let rows = client
        .query(
            "SELECT DISTINCT ON (l.source_record) \
                    l.source_record, d.id, d.environment, d.document_type, d.code_number, \
                    d.currency_code, d.exchange_rate, d.buyer, \
                    (SELECT e.event FROM finance_einvoice_status_events e \
                     WHERE e.tenant_id = $1 AND e.company_id = $2 \
                       AND e.document_id = d.id AND e.event = ANY($6) \
                     ORDER BY e.sequence DESC LIMIT 1) AS status, \
                    (SELECT e.document_uuid FROM finance_einvoice_status_events e \
                     WHERE e.tenant_id = $1 AND e.company_id = $2 \
                       AND e.document_id = d.id AND e.event = 'submitted' \
                     ORDER BY e.sequence DESC LIMIT 1) AS document_uuid \
             FROM finance_einvoice_source_links l \
             JOIN finance_einvoice_documents d \
               ON d.id = l.document_id AND d.company_id = l.company_id \
             WHERE l.tenant_id = $1 AND l.company_id = $2 \
               AND l.source_module = $3 AND l.source_record = ANY($4) \
               AND d.tenant_id = $1 AND d.company_id = $2 \
               AND d.document_type = $5 \
               AND NOT (d.details ? 'consolidation_month') \
               AND (SELECT e.event FROM finance_einvoice_status_events e \
                    WHERE e.tenant_id = $1 AND e.company_id = $2 \
                      AND e.document_id = d.id AND e.event = ANY($6) \
                    ORDER BY e.sequence DESC LIMIT 1) = ANY($7) \
             ORDER BY l.source_record, d.id DESC",
            &[
                &tenant,
                &company_id,
                &module,
                &records,
                &invoice_type,
                &&STATUS_EVENTS[..],
                &&VALID_STATUSES[..],
            ],
        )
        .await?;

    let mut pending = Vec::new();
    let mut doc_ids = BTreeSet::new();
    for row in rows {
        let Some(status) = row
            .get::<_, Option<String>>("status")
            .filter(|s| VALID_STATUSES.contains(&s.as_str()))
        else {
            continue;
        };
        let Some(document_uuid) = row.get::<_, Option<String>>("document_uuid") else {
            continue;
        };
        let id: i64 = row.get("id");
        let buyer: PartySnapshot =
            serde_json::from_value(row.get("buyer")).map_err(|_| Error::Internal)?;
        doc_ids.insert(id);
        pending.push((
            row.get::<_, String>("source_record"),
            OriginalDocument {
                id,
                environment: row.get("environment"),
                document_type: row.get("document_type"),
                code_number: row.get("code_number"),
                currency_code: row.get("currency_code"),
                exchange_rate: row.get("exchange_rate"),
                buyer,
                status,
                document_uuid,
                lines: Vec::new(),
            },
        ));
    }
    if pending.is_empty() {
        return Ok(());
    }

    let doc_ids: Vec<i64> = doc_ids.into_iter().collect();
    let line_rows = client
        .query(
            "SELECT document_id, classification_code, tax_type, tax_exemption_reason, \
                    tariff_code, tax_rate \
             FROM finance_einvoice_document_lines \
             WHERE tenant_id = $1 AND company_id = $2 AND document_id = ANY($3) \
             ORDER BY document_id, line_number",
            &[&tenant, &company_id, &doc_ids],
        )
        .await?;
    let mut lines_by_doc: BTreeMap<i64, Vec<OriginalLine>> = BTreeMap::new();
    for row in line_rows {
        lines_by_doc
            .entry(row.get("document_id"))
            .or_default()
            .push(OriginalLine {
                classification_code: row.get("classification_code"),
                tax_type: row.get("tax_type"),
                tax_exemption_reason: row.get("tax_exemption_reason"),
                tariff_code: row.get("tariff_code"),
                tax_rate: row.get("tax_rate"),
            });
    }

    for (source_record, mut doc) in pending {
        if let Some(lines) = lines_by_doc.get(&doc.id) {
            doc.lines = lines.clone();
        }
        into.insert(source_record, doc);
    }
    Ok(())
}

pub(super) async fn validated_originals(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    invoice_type: &str,
    adjustments: &[FiscalAdjustment],
    known: &BTreeMap<String, (i64, String, String)>,
    require_concrete: bool,
) -> std::result::Result<OriginalsBySource, Error> {
    let mut grouped: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for adj in adjustments {
        if require_concrete && (!is_concrete_record(&adj.record) || adj.ledger_entry_id <= 0) {
            continue;
        }
        if is_concrete_record(&adj.record)
            && known
                .get(&adj.record)
                .is_some_and(|(_, _, status)| !replaceable(status))
        {
            continue;
        }
        grouped
            .entry(adj.module.as_str())
            .or_default()
            .insert(adj.original_record.clone());
    }
    let mut originals = OriginalsBySource::new();
    for (module, records) in grouped {
        let records: Vec<String> = records.into_iter().collect();
        let by_record = originals.entry(module.to_owned()).or_default();
        for chunk in records.chunks(FISCAL_ADJUSTMENT_PAGE as usize) {
            load_validated_original_chunk(
                client,
                tenant,
                company_id,
                module,
                chunk,
                invoice_type,
                by_record,
            )
            .await?;
        }
    }
    Ok(originals)
}

impl Einvoice {
    async fn resolve_note_exchange_rate(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        adjustment: &FiscalAdjustment,
        original: &OriginalDocument,
        authority: &impl Authority,
    ) -> std::result::Result<std::result::Result<Option<Decimal>, String>, Error> {
        let tax_currency = authority.tax_currency();
        if adjustment.currency_code == tax_currency {
            return Ok(Ok(None));
        }
        let candidate = if adjustment.functional_currency_code == tax_currency {
            Some(adjustment.exchange_rate)
        } else {
            let looked_up = adjustment
                .adjustment_date
                .parse::<jiff::civil::Date>()
                .ok()
                .map(|date| async move {
                    self.ledger
                        .lookup_exchange_rate_on(
                            client,
                            scope,
                            company_id,
                            &adjustment.currency_code,
                            tax_currency,
                            "spot",
                            date,
                            None,
                        )
                        .await
                        .ok()
                        .map(|found| found.rate)
                });
            let rate = match looked_up {
                Some(fut) => fut.await,
                None => None,
            };
            rate.or(original.exchange_rate)
        };
        let Some(rate) = candidate.filter(|r| *r > Decimal::ZERO) else {
            return Ok(Err(format!(
                "No exchange rate from {} to {tax_currency} is available",
                adjustment.currency_code
            )));
        };
        let rounded = crate::currency::document_rate(rate);
        if rounded <= Decimal::ZERO {
            return Ok(Err(format!(
                "Exchange rate from {} to {tax_currency} rounds to zero",
                adjustment.currency_code
            )));
        }
        Ok(Ok(Some(rounded)))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn evaluate_adjustment(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        adjustment: &FiscalAdjustment,
        profile: &crate::Supplier,
        environment: &str,
        codes: &BTreeMap<String, Codes>,
        staged_in_batch: &BTreeSet<String>,
        known: &BTreeMap<String, (i64, String, String)>,
        originals: &OriginalsBySource,
        reserved_codes: &BTreeSet<String>,
        now: Timestamp,
    ) -> std::result::Result<Evaluated, Error> {
        let authority = Self::authority();
        let debit = adjustment.kind == FiscalAdjustmentKind::DebitNote;

        // 1. Idempotency: if a non-replaceable fiscal document already exists
        // for this adjustment record, reuse it and write nothing.
        if is_concrete_record(&adjustment.record) {
            if let Some((id, number, status)) = known.get(&adjustment.record) {
                if !replaceable(status) {
                    return Ok(Evaluated::AlreadyStaged(standing(
                        adjustment.record.clone(),
                        *id,
                        number.clone(),
                        status.clone(),
                    )));
                }
            }
        }

        // 2. Original invoice must have a validated, non-consolidated Type 01
        // e-invoice in the same environment.
        let Some(original) = originals
            .get(adjustment.module.as_str())
            .and_then(|by_record| by_record.get(adjustment.original_record.as_str()))
        else {
            return Ok(Evaluated::Skipped {
                original: None,
                reason: "Original invoice has no validated e-invoice".into(),
            });
        };
        let orig_pair = (original.id, original.code_number.clone());
        if original.environment != environment {
            return Ok(Evaluated::Skipped {
                original: Some(orig_pair),
                reason: "Original e-invoice is in a different environment".into(),
            });
        }

        // 3. Reversal debit note requires an active (non-replaceable) credit
        // note for the reversed cash discount.
        if debit {
            let Some(cn_record) = adjustment.reverses_record.as_ref() else {
                return Ok(Evaluated::Skipped {
                    original: Some(orig_pair),
                    reason: "No cash-discount credit note reference was provided".into(),
                });
            };
            let has_active_cn = staged_in_batch.contains(cn_record)
                || known
                    .get(cn_record.as_str())
                    .is_some_and(|(_, _, status)| !replaceable(status));
            if !has_active_cn {
                return Ok(Evaluated::Skipped {
                    original: Some(orig_pair),
                    reason: "No active cash-discount credit note exists to reverse".into(),
                });
            }
        }

        // 4. Amount & exchange rate checks.
        if adjustment.amount <= Decimal::ZERO {
            return Ok(Evaluated::Skipped {
                original: Some(orig_pair),
                reason: "Adjustment amount must be greater than zero".into(),
            });
        }
        let places = self
            .draft_places(client, scope, Some(&adjustment.currency_code))
            .await
            .map_err(|error| match error {
                EinvoiceError::Failed(error) => error,
                _ => Error::Internal,
            })?;
        if places.check(adjustment.amount).is_err() {
            return Ok(Evaluated::Skipped {
                original: Some(orig_pair),
                reason: format!(
                    "Adjustment amount has more than {} decimal places",
                    places.get()
                ),
            });
        }
        let exchange_rate = match self
            .resolve_note_exchange_rate(client, scope, company_id, adjustment, original, &authority)
            .await?
        {
            Ok(rate) => rate,
            Err(reason) => {
                return Ok(Evaluated::Skipped {
                    original: Some(orig_pair),
                    reason,
                });
            }
        };

        // 5. Build and validate Draft through Draft::validate (single authority rule engine).
        let code_number =
            next_free_code_number(client, company_id, environment, adjustment, reserved_codes)
                .await?;
        let lines = match note_lines(adjustment, original, codes, &authority) {
            Ok(lines) => lines,
            Err(reason) => {
                return Ok(Evaluated::Skipped {
                    original: Some(orig_pair),
                    reason,
                });
            }
        };
        let issued_at = Timestamp::from_second(now.as_second()).unwrap_or(now);

        let draft = Draft {
            document_type: Some(authority.adjustment_document_type(debit).to_owned()),
            code_number: Some(code_number),
            issued_at: Some(issued_at),
            currency_code: Some(adjustment.currency_code.clone()),
            exchange_rate,
            original_document_id: Some(original.id),
            buyer: Some(party_from_snapshot(&original.buyer)),
            lines,
            ..Draft::default()
        };
        let original_rules = Original {
            document_type: original.document_type.clone(),
            currency_code: original.currency_code.clone(),
            status: original.status.clone(),
            document_uuid: Some(original.document_uuid.clone()),
        };
        let context = ValidationContext {
            supplier: profile,
            codes,
            original: Some(&original_rules),
            consolidated: false,
            places,
        };
        let mut valid = match draft.validate_taxed(issued_at, &authority, &context, true) {
            Ok(valid) => valid,
            Err(errors) => {
                let message = errors
                    .iter()
                    .map(|e| format!("{} {}", e.field, e.message))
                    .collect::<Vec<_>>()
                    .join("; ");
                return Ok(Evaluated::Skipped {
                    original: Some(orig_pair),
                    reason: format!("E-invoice validation failed: {message}"),
                });
            }
        };
        let posted = (adjustment.functional_currency_code == authority.tax_currency())
            .then_some(adjustment.taxes.as_slice());
        crate::currency::share_tax(&mut valid, posted).ok_or(Error::Internal)?;
        let counterparty = valid.buyer.as_ref().ok_or(Error::Internal)?;
        let supplier = PartySnapshot::of_profile(profile);
        let buyer = PartySnapshot::of_party(counterparty, false);
        let details = Details {
            original_code_number: Some(original.code_number.clone()),
            original_document_uuid: Some(original.document_uuid.clone()),
            ..Details::default()
        };
        let source = SourceLink {
            module: adjustment.module.clone(),
            record: adjustment.record.clone(),
            ledger_entry_id: adjustment.ledger_entry_id,
        };
        Ok(Evaluated::Ready(Box::new(PreparedNote {
            environment: environment.to_owned(),
            valid,
            supplier,
            buyer,
            details,
            source,
            original_document_id: original.id,
            original_code_number: original.code_number.clone(),
        })))
    }
}
