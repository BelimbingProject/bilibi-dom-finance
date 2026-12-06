//! Draft construction, code-number allocation, original-invoice lookup, and
//! `Draft::validate` evaluation for cash-discount settlement fiscal notes.
use crate::authority::{Authority, Original, ValidationContext};
use crate::code_lists::Codes;
use crate::document::{Details, PartySnapshot};
use crate::documents::{self, Recorded, SourceLink, STATUS_EVENTS, VALID_STATUSES};
use crate::draft::{Draft, DraftAddress, DraftLine, DraftParty};
use crate::fiscal::{newest, replaceable, standing};
use crate::Einvoice;
use bilibi_agent_api::OperationClient;
use bilibi_database::Error;
use bilibi_finance_ledger::{FiscalAdjustment, FiscalAdjustmentKind, FiscalStanding};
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
    original: &Recorded,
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
    for line in &original.document.lines {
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
    original: &Recorded,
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
    for line in &original.document.lines {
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

async fn validated_original(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    module: &str,
    original_record: &str,
    invoice_type: &str,
) -> std::result::Result<Option<Recorded>, Error> {
    let row = client
        .query_opt(
            "SELECT d.id \
             FROM finance_einvoice_source_links l \
             JOIN finance_einvoice_documents d \
               ON d.id = l.document_id AND d.company_id = l.company_id \
             WHERE l.tenant_id = $1 AND l.company_id = $2 \
               AND l.source_module = $3 AND l.source_record = $4 \
               AND d.document_type = $5 \
               AND NOT (d.details ? 'consolidation_month') \
               AND (SELECT e.event FROM finance_einvoice_status_events e \
                    WHERE e.document_id = d.id AND e.event = ANY($6) \
                    ORDER BY e.sequence DESC LIMIT 1) = ANY($7) \
             ORDER BY d.id DESC LIMIT 1",
            &[
                &tenant,
                &company_id,
                &module,
                &original_record,
                &invoice_type,
                &&STATUS_EVENTS[..],
                &&VALID_STATUSES[..],
            ],
        )
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let doc_id: i64 = row.get(0);
    let recorded = documents::fetch(client, tenant, company_id, doc_id).await?;
    Ok(recorded
        .filter(|doc| VALID_STATUSES.contains(&doc.status()) && doc.document_uuid().is_some()))
}

impl Einvoice {
    async fn resolve_note_exchange_rate(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        adjustment: &FiscalAdjustment,
        original: &Recorded,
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
            rate.or(original.document.exchange_rate)
        };
        let Some(rate) = candidate.filter(|r| *r > Decimal::ZERO) else {
            return Ok(Err(format!(
                "No exchange rate from {} to {tax_currency} is available",
                adjustment.currency_code
            )));
        };
        let rounded = crate::currency::round_money(rate, 6);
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
        reserved_codes: &BTreeSet<String>,
        now: Timestamp,
    ) -> std::result::Result<Evaluated, Error> {
        let tenant = scope.tenant();
        let authority = Self::authority();
        let debit = adjustment.kind == FiscalAdjustmentKind::DebitNote;

        // 1. Idempotency: if a non-replaceable fiscal document already exists
        // for this adjustment record, reuse it and write nothing.
        if is_concrete_record(&adjustment.record) {
            if let Some((rec, id, number, status)) = newest(
                client,
                tenant,
                company_id,
                &adjustment.module,
                std::slice::from_ref(&adjustment.record),
            )
            .await?
            .pop()
            {
                if !replaceable(&status) {
                    return Ok(Evaluated::AlreadyStaged(standing(rec, id, number, status)));
                }
            }
        }

        // 2. Original invoice must have a validated, non-consolidated Type 01
        // e-invoice in the same environment.
        let Some(original) = validated_original(
            client,
            tenant,
            company_id,
            &adjustment.module,
            &adjustment.original_record,
            authority.source_document_type(false),
        )
        .await?
        else {
            return Ok(Evaluated::Skipped {
                original: None,
                reason: "Original invoice has no validated e-invoice".into(),
            });
        };
        let orig_pair = (original.document.id, original.document.code_number.clone());
        if original.document.environment != environment {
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
                || newest(
                    client,
                    tenant,
                    company_id,
                    &adjustment.module,
                    std::slice::from_ref(cn_record),
                )
                .await?
                .pop()
                .is_some_and(|(_, _, _, status)| !replaceable(&status));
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
        if adjustment.amount.round_dp(2) != adjustment.amount {
            return Ok(Evaluated::Skipped {
                original: Some(orig_pair),
                reason: "Adjustment amount has more than 2 decimal places".into(),
            });
        }
        let exchange_rate = match self
            .resolve_note_exchange_rate(
                client, scope, company_id, adjustment, &original, &authority,
            )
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
        let classification_code = choose_classification(&original, codes, &authority);
        let (tax_type, tax_exemption_reason) = choose_tax(&original, codes, &authority);
        let unit_code = codes
            .get("unit")
            .is_some_and(|list| list.contains_key("C62"))
            .then(|| "C62".to_owned());
        let description: String = adjustment.description.chars().take(300).collect();
        let issued_at = Timestamp::from_second(now.as_second()).unwrap_or(now);

        let draft = Draft {
            document_type: Some(authority.adjustment_document_type(debit).to_owned()),
            code_number: Some(code_number),
            issued_at: Some(issued_at),
            currency_code: Some(adjustment.currency_code.clone()),
            exchange_rate,
            original_document_id: Some(original.document.id),
            buyer: Some(party_from_snapshot(&original.document.buyer)),
            lines: vec![DraftLine {
                description: Some(description),
                classification_code: Some(classification_code),
                quantity: Some(Decimal::ONE),
                unit_code,
                unit_price: Some(adjustment.amount),
                tax_type: Some(tax_type),
                tax_rate: Some(Decimal::ZERO),
                tax_exemption_reason,
                ..DraftLine::default()
            }],
            ..Draft::default()
        };
        let original_rules = Original {
            document_type: original.document.document_type.clone(),
            currency_code: original.document.currency_code.clone(),
            status: original.status().to_owned(),
            document_uuid: original.document_uuid().map(str::to_owned),
        };
        let context = ValidationContext {
            supplier: profile,
            codes,
            original: Some(&original_rules),
            consolidated: false,
        };
        let valid = match draft.validate(issued_at, &authority, &context) {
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
        let counterparty = valid.buyer.as_ref().ok_or(Error::Internal)?;
        let supplier = PartySnapshot::of_profile(profile);
        let buyer = PartySnapshot::of_party(counterparty, false);
        let details = Details {
            original_code_number: Some(original.document.code_number.clone()),
            original_document_uuid: original.document_uuid().map(str::to_owned),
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
            original_document_id: original.document.id,
            original_code_number: original.document.code_number,
        })))
    }
}
