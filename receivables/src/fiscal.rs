//! Issued invoices and credit notes and their fiscal documents (e-invoices),
//! through the ledger's seam (`bilibi_finance_ledger::FISCAL_SOURCES`,
//! `FISCAL_DOCUMENTS`): Receivables describes one issued document for the
//! module that issues its fiscal document, and reads back where that fiscal
//! document stands for its own list and page. It never names or depends on
//! that module, and shows nothing when none is mounted or the person may not
//! read it.
use crate::{documents, Document, Payment, ReceivableError, Receivables, Result, MODULE, VIEW};
use bilibi_agent_api::OperationClient;
use bilibi_finance_ledger::{
    FiscalAdjustment, FiscalAdjustmentKind, FiscalCharged, FiscalChoice, FiscalFuture, FiscalLine,
    FiscalParty, FiscalReference, FiscalSource, FiscalSourceKind, FiscalSources,
    FiscalSourcesDefinition, FiscalStanding, FiscalStart, FiscalTax, FISCAL_ADJUSTMENT_PAGE,
    FISCAL_SOURCES,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Where an issued document's fiscal document stands, and how to start one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fiscal {
    /// Its fiscal document, when one was issued for it.
    pub document: Option<FiscalStanding>,
    /// The address that starts one: only while none stands, the document can
    /// have one, and this person may issue and submit it.
    pub start: Option<String>,
}

impl Fiscal {
    pub(crate) fn is_empty(&self) -> bool {
        self.document.is_none() && self.start.is_none()
    }
}

/// The record name the ledger entry's owner uses for a document.
pub(crate) fn record(id: i64) -> String {
    format!("document:{id}")
}

/// Source record key for an early-payment cash discount granted on an allocation.
pub(crate) fn cash_discount_record(allocation_id: i64) -> String {
    format!("cash_discount:{allocation_id}")
}

/// Source record key for reversing an early-payment cash discount on an allocation.
pub(crate) fn cash_discount_reversal_record(allocation_id: i64) -> String {
    format!("cash_discount_reversal:{allocation_id}")
}

pub(crate) fn cash_discount_description(
    debit: bool,
    invoice_reference: &str,
    payment_reference: &str,
) -> String {
    if debit {
        format!(
            "Reversal of early-payment cash discount on {invoice_reference} ({payment_reference})"
        )
    } else {
        format!("Early-payment cash discount on {invoice_reference} ({payment_reference})")
    }
}

/// Whether a fiscal document can be made for it: an issued invoice or credit
/// note that posted its own entry (an opening balance did not).
fn eligible(kind: &str, status: &str, opening: bool) -> bool {
    status == "issued" && !opening && matches!(kind, "invoice" | "credit_note")
}

/// The tax each receipt's cash discounts gave up, by payment and invoice, as
/// the receipt posted it; a reversal takes back the same.
async fn discount_note_taxes(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    payments: &[i64],
) -> std::result::Result<HashMap<(i64, i64), Vec<FiscalTax>>, bilibi_database::Error> {
    let rows = client
        .query(
            "SELECT payment_id,document_id,tax_rate,tariff_code,txn_taxable_amount,txn_tax_amount,tax_amount \
             FROM finance_receivables_cash_discount_tax_lines \
             WHERE tenant_id=$1 AND company_id=$2 AND payment_id=ANY($3) AND direction='reversal' \
             ORDER BY id",
            &[&tenant, &company, &payments],
        )
        .await?;
    let mut taxes: HashMap<(i64, i64), Vec<FiscalTax>> = HashMap::new();
    for row in rows {
        taxes
            .entry((row.get(0), row.get(1)))
            .or_default()
            .push(FiscalTax {
                tax_rate: row.get(2),
                tariff_code: row.get(3),
                taxable_amount: row.get(4),
                tax_amount: row.get(5),
                functional_tax_amount: row.get(6),
            });
    }
    Ok(taxes)
}

impl Receivables {
    /// Where the fiscal documents of these documents stand: `(id, kind,
    /// status, opening)` each. The second answer is whether this person may
    /// read fiscal documents at all.
    pub(crate) async fn fiscal_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        documents: &[(i64, &str, &str, bool)],
    ) -> Result<(Vec<Fiscal>, bool)> {
        let records: Vec<String> = documents
            .iter()
            .filter(|(_, kind, status, opening)| eligible(kind, status, *opening))
            .map(|(id, ..)| record(*id))
            .collect();
        let standings = self
            .ledger
            .fiscal_standing_on(client, scope, company, MODULE, &records)
            .await
            .map_err(ReceivableError::Ledger)?;
        let fiscal = documents
            .iter()
            .map(|(id, kind, status, opening)| {
                if !eligible(kind, status, *opening) {
                    return Fiscal::default();
                }
                let name = record(*id);
                let document = standings
                    .documents
                    .iter()
                    .find(|standing| standing.record == name)
                    .cloned();
                let start = standings
                    .start
                    .as_deref()
                    .filter(|_| document.as_ref().is_none_or(|d| d.replaceable))
                    .map(|path| FiscalStart::href(path, MODULE, &name));
                Fiscal { document, start }
            })
            .collect();
        Ok((fiscal, standings.readable))
    }

    /// Populates staged fiscal credit/debit note standings on discounted
    /// allocations of `payment` through the ledger fiscal seam.
    pub(crate) async fn payment_fiscal_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        payment: &mut Payment,
    ) -> Result<()> {
        if !payment.discount_total.is_positive() {
            return Ok(());
        }
        let mut records = Vec::new();
        for a in &payment.allocations {
            if a.id > 0 && a.discount_amount.is_positive() {
                records.push(cash_discount_record(a.id));
                if payment.reversal.is_some() {
                    records.push(cash_discount_reversal_record(a.id));
                }
            }
        }
        if records.is_empty() {
            return Ok(());
        }
        let standings = self
            .ledger
            .fiscal_standing_on(client, scope, company, MODULE, &records)
            .await
            .map_err(ReceivableError::Ledger)?;
        for a in &mut payment.allocations {
            if a.id > 0 && a.discount_amount.is_positive() {
                let cn_key = cash_discount_record(a.id);
                a.fiscal_credit_note = standings
                    .documents
                    .iter()
                    .find(|s| s.record == cn_key)
                    .cloned();
                if payment.reversal.is_some() {
                    let dn_key = cash_discount_reversal_record(a.id);
                    a.fiscal_debit_note = standings
                        .documents
                        .iter()
                        .find(|s| s.record == dn_key)
                        .cloned();
                }
            }
        }
        Ok(())
    }

    /// Builds the fiscal settlement adjustments for a recorded receipt (credit
    /// notes) or its reversal (debit notes).
    pub(crate) async fn payment_adjustments_on(
        &self,
        client: &dyn OperationClient,
        tenant: i64,
        company: i64,
        payment: &Payment,
        reversal: bool,
        preview_date: Option<&str>,
    ) -> Result<Vec<FiscalAdjustment>> {
        let doc_ids: Vec<i64> = payment
            .allocations
            .iter()
            .filter(|a| a.discount_amount.is_positive())
            .map(|a| a.document_id)
            .collect();
        if doc_ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = client
            .query(
                "SELECT d.id, d.document_reference FROM finance_receivables_documents d \
                 WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=ANY($3) \
                   AND d.status='issued' AND d.kind='invoice' AND d.document_reference IS NOT NULL \
                   AND NOT EXISTS (SELECT 1 FROM finance_receivables_opening_items i \
                     WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id)",
                &[&tenant, &company, &doc_ids],
            )
            .await?;
        let refs: HashMap<i64, String> = rows
            .into_iter()
            .map(|r| (r.get::<_, i64>(0), r.get::<_, String>(1)))
            .collect();
        let (adjustment_date, ledger_entry_id) = if reversal {
            match &payment.reversal {
                Some(r) => (r.reversal_date.clone(), r.ledger_entry_id),
                None => (preview_date.unwrap_or(&payment.payment_date).to_owned(), 0),
            }
        } else {
            (payment.payment_date.clone(), payment.ledger_entry_id)
        };
        let taxes = discount_note_taxes(client, tenant, company, &[payment.id]).await?;
        let mut adjustments = Vec::new();
        for a in &payment.allocations {
            if !a.discount_amount.is_positive() {
                continue;
            }
            let Some(invoice_reference) = refs.get(&a.document_id) else {
                continue;
            };
            let (kind, rec, reverses_record) = if reversal {
                (
                    FiscalAdjustmentKind::DebitNote,
                    cash_discount_reversal_record(a.id),
                    Some(cash_discount_record(a.id)),
                )
            } else {
                (
                    FiscalAdjustmentKind::CreditNote,
                    cash_discount_record(a.id),
                    None,
                )
            };
            adjustments.push(FiscalAdjustment {
                module: MODULE.to_owned(),
                record: rec,
                kind,
                original_record: record(a.document_id),
                ledger_entry_id,
                settlement_reference: payment.payment_reference.clone(),
                invoice_reference: invoice_reference.clone(),
                adjustment_date: adjustment_date.clone(),
                currency_code: payment.currency_code.clone(),
                amount: a.discount_amount.amount(),
                taxes: taxes
                    .get(&(payment.id, a.document_id))
                    .cloned()
                    .unwrap_or_default(),
                exchange_rate: payment.exchange_rate,
                functional_amount: a.functional_discount_amount.amount(),
                functional_currency_code: payment.functional_currency_code.clone(),
                reverses_record,
                description: cash_discount_description(
                    reversal,
                    invoice_reference,
                    &payment.payment_reference,
                ),
            });
        }
        Ok(adjustments)
    }

    /// Read-only preview of fiscal credit notes for a receipt being prepared,
    /// before allocation IDs are assigned at commit.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn preview_draft_payment_adjustments_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        payment_reference: &str,
        payment_date: &str,
        currency_code: &str,
        functional_currency_code: &str,
        exchange_rate: Decimal,
        items: &[(
            &Document,
            bilibi_finance_ledger::Money,
            bilibi_finance_ledger::Money,
            Vec<FiscalTax>,
        )],
    ) -> Result<Vec<bilibi_finance_ledger::FiscalAdjustmentPreview>> {
        let mut adjustments = Vec::new();
        for (invoice, disc_txn, func_disc, taxes) in items {
            if !disc_txn.is_positive() || invoice.opening.is_some() {
                continue;
            }
            let Some(invoice_reference) = invoice.document_reference.as_deref() else {
                continue;
            };
            adjustments.push(FiscalAdjustment {
                module: MODULE.to_owned(),
                record: "cash_discount:<allocated at commit>".to_owned(),
                kind: FiscalAdjustmentKind::CreditNote,
                original_record: record(invoice.id),
                ledger_entry_id: 0,
                settlement_reference: payment_reference.to_owned(),
                invoice_reference: invoice_reference.to_owned(),
                adjustment_date: payment_date.to_owned(),
                currency_code: currency_code.to_owned(),
                amount: disc_txn.amount(),
                taxes: taxes.clone(),
                exchange_rate,
                functional_amount: func_disc.amount(),
                functional_currency_code: functional_currency_code.to_owned(),
                reverses_record: None,
                description: cash_discount_description(false, invoice_reference, payment_reference),
            });
        }
        if adjustments.is_empty() {
            return Ok(Vec::new());
        }
        self.ledger
            .fiscal_preview_adjustments_on(client, scope, company, &adjustments)
            .await
            .map_err(ReceivableError::Ledger)
    }
}

struct Issued;

inventory::submit! {
    Contribution::new(FISCAL_SOURCES, "finance/receivables/fiscal_sources",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &FiscalSourcesDefinition { sources: &Issued })
}

async fn may_view(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
) -> std::result::Result<bool, bilibi_database::Error> {
    match bilibi_company::authorize_work_target(client, scope, company_id, VIEW).await {
        Ok(_) => Ok(true),
        Err(
            bilibi_database::Error::Forbidden
            | bilibi_database::Error::Unauthorized
            | bilibi_database::Error::NotFound,
        ) => Ok(false),
        Err(other) => Err(other),
    }
}

fn describe(d: Document, linked: Option<(String, i64)>) -> Option<FiscalSource> {
    if !eligible(&d.kind, &d.status, d.opening.is_some()) {
        return None;
    }
    let (party_kind, party_id) = match linked {
        Some((kind, id)) => (Some(kind), Some(id)),
        None => (None, None),
    };
    Some(FiscalSource {
        record: record(d.id),
        kind: if d.kind == "credit_note" {
            FiscalSourceKind::CreditNote
        } else {
            FiscalSourceKind::Invoice
        },
        number: d.document_reference?,
        href: format!("/finance/receivables/invoices/{}", d.id),
        issue_date: d.issue_date?,
        currency_code: d.currency_code,
        total: d.total.amount(),
        functional_currency_code: d.functional_currency_code,
        exchange_rate: d.exchange_rate,
        ledger_entry_id: d.ledger_entry_id?,
        corrects: d.credited_document_id.map(record),
        party: FiscalParty {
            name: d.party_name,
            tax_id: d.party_tax_identifier,
            registration_number: d.party_registration_identifier,
            email: d.party_email,
            phone: d.party_phone,
            address_lines: [d.party_line1, d.party_line2, d.party_line3]
                .into_iter()
                .flatten()
                .collect(),
            city: d.party_locality,
            postcode: d.party_postcode,
            state: d.party_admin1_code,
            country: d.party_country_iso,
            party_kind,
            party_id,
        },
        lines: d
            .lines
            .into_iter()
            .map(|line| FiscalLine {
                description: line.description,
                quantity: line.quantity,
                unit_price: line.unit_price,
                price_includes_tax: line.price_includes_tax,
                tax_rate: line.tax_rate,
                amount: line.amount.amount(),
                tax_amount: line.tax_amount.amount(),
            })
            .collect(),
    })
}

impl FiscalSources for Issued {
    fn read<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        record: &'a str,
    ) -> FiscalFuture<'a, Option<FiscalSource>> {
        Box::pin(async move {
            let Some(id) = record
                .strip_prefix("document:")
                .and_then(|id| id.parse::<i64>().ok())
                .filter(|id| *id > 0)
            else {
                return Ok(None);
            };
            if !may_view(client, scope, company_id).await? {
                return Ok(None);
            }
            match documents::read(client, scope.tenant(), company_id, id).await {
                Ok(document) => {
                    let linked = client
                        .query_opt(
                            "SELECT record_kind, record_id FROM finance_receivables_customers \
                             WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                            &[&scope.tenant(), &company_id, &document.customer_id],
                        )
                        .await?
                        .and_then(|row| {
                            let kind: String = row.get(0);
                            let raw_id: String = row.get(1);
                            raw_id
                                .parse::<i64>()
                                .ok()
                                .filter(|n| *n > 0)
                                .map(|n| (kind, n))
                        });
                    Ok(describe(document, linked))
                }
                Err(ReceivableError::Failed(error)) => Err(error),
                Err(_) => Ok(None),
            }
        })
    }

    fn charged<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        record: &'a str,
    ) -> FiscalFuture<'a, FiscalCharged> {
        Box::pin(async move {
            let Some(id) = record
                .strip_prefix("document:")
                .and_then(|id| id.parse::<i64>().ok())
                .filter(|id| *id > 0)
            else {
                return Ok(FiscalCharged::Unrecorded);
            };
            if !may_view(client, scope, company_id).await? {
                return Ok(FiscalCharged::Hidden);
            }
            match documents::read(client, scope.tenant(), company_id, id).await {
                Ok(d) if eligible(&d.kind, &d.status, d.opening.is_some()) => Ok(d
                    .tax_lines
                    .into_iter()
                    .map(|tax| FiscalTax {
                        tax_rate: tax.tax_rate,
                        tariff_code: tax.tariff_code,
                        taxable_amount: tax.taxable_amount.amount(),
                        tax_amount: tax.tax_amount.amount(),
                        functional_tax_amount: tax.functional_tax_amount.amount(),
                    })
                    .collect::<Vec<_>>()
                    .into()),
                Err(ReceivableError::Failed(error)) => Err(error),
                _ => Ok(FiscalCharged::Unrecorded),
            }
        })
    }

    fn references<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        records: &'a [String],
    ) -> FiscalFuture<'a, Vec<FiscalReference>> {
        Box::pin(async move {
            if !may_view(client, scope, company_id).await? {
                return Ok(Vec::new());
            }
            let ids: Vec<i64> = records
                .iter()
                .filter_map(|record| record.strip_prefix("document:")?.parse().ok())
                .collect();
            let mut found = Vec::new();
            if !ids.is_empty() {
                let rows = client
                    .query(
                        "SELECT d.id, d.kind, d.document_reference FROM finance_receivables_documents d
                     WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=ANY($3) AND d.status='issued'
                       AND d.kind IN ('invoice','credit_note') AND d.ledger_entry_id IS NOT NULL
                       AND d.document_reference IS NOT NULL AND d.issue_date IS NOT NULL
                       AND NOT EXISTS (SELECT 1 FROM finance_receivables_opening_items i
                         WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id)",
                        &[&scope.tenant(), &company_id, &ids],
                    )
                    .await?;
                found.extend(rows.iter().map(|row| {
                    let id: i64 = row.get(0);
                    let kind = if row.get::<_, &str>(1) == "credit_note" {
                        "Credit note"
                    } else {
                        "Invoice"
                    };
                    let number: &str = row.get(2);
                    FiscalReference {
                        record: record(id),
                        label: format!("{kind} {number}"),
                        href: format!("/finance/receivables/invoices/{id}"),
                    }
                }));
            }
            let cd_ids: Vec<i64> = records
                .iter()
                .filter_map(|r| r.strip_prefix("cash_discount:")?.parse().ok())
                .collect();
            let rev_ids: Vec<i64> = records
                .iter()
                .filter_map(|r| r.strip_prefix("cash_discount_reversal:")?.parse().ok())
                .collect();
            let mut alloc_ids = cd_ids.clone();
            alloc_ids.extend(&rev_ids);
            alloc_ids.sort_unstable();
            alloc_ids.dedup();
            if !alloc_ids.is_empty() {
                let rows = client
                    .query(
                        "SELECT a.id, p.id, p.payment_reference, d.document_reference, r.id IS NOT NULL \
                         FROM finance_receivables_allocations a \
                         JOIN finance_receivables_payments p \
                           ON p.id = a.payment_id AND p.tenant_id = $1 AND p.company_id = $2 \
                         JOIN finance_receivables_documents d \
                           ON d.id = a.document_id AND d.tenant_id = $1 AND d.company_id = $2 \
                         LEFT JOIN finance_receivables_payment_reversals r \
                           ON r.payment_id = p.id AND r.tenant_id = $1 AND r.company_id = $2 \
                         WHERE a.tenant_id = $1 AND a.company_id = $2 AND a.id = ANY($3) \
                           AND a.discount_amount > 0 AND d.document_reference IS NOT NULL",
                        &[&scope.tenant(), &company_id, &alloc_ids],
                    )
                    .await?;
                for row in rows {
                    let alloc_id: i64 = row.get(0);
                    let payment_id: i64 = row.get(1);
                    let payment_ref: &str = row.get(2);
                    let doc_ref: &str = row.get(3);
                    let reversed: bool = row.get(4);
                    if cd_ids.contains(&alloc_id) {
                        found.push(FiscalReference {
                            record: cash_discount_record(alloc_id),
                            label: format!("Cash discount · {payment_ref} ({doc_ref})"),
                            href: format!("/finance/receivables/receipts/{payment_id}"),
                        });
                    }
                    if reversed && rev_ids.contains(&alloc_id) {
                        found.push(FiscalReference {
                            record: cash_discount_reversal_record(alloc_id),
                            label: format!("Cash discount reversal · {payment_ref} ({doc_ref})"),
                            href: format!("/finance/receivables/receipts/{payment_id}"),
                        });
                    }
                }
            }
            Ok(found)
        })
    }

    fn recent<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        limit: i64,
    ) -> FiscalFuture<'a, Vec<FiscalChoice>> {
        Box::pin(async move {
            if !may_view(client, scope, company_id).await? {
                return Ok(Vec::new());
            }
            let rows = client
                .query(
                    "SELECT d.id, d.document_reference, COALESCE(d.party_name,''), d.issue_date::text \
                     FROM finance_receivables_documents d \
                     WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.status='issued' \
                       AND d.kind IN ('invoice','credit_note') AND d.ledger_entry_id IS NOT NULL \
                       AND d.document_reference IS NOT NULL AND d.issue_date IS NOT NULL \
                       AND NOT EXISTS (SELECT 1 FROM finance_receivables_opening_items i \
                         WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id) \
                     ORDER BY d.id DESC LIMIT $3",
                    &[&scope.tenant(), &company_id, &limit.clamp(1, 500)],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| FiscalChoice {
                    record: record(row.get(0)),
                    number: row.get(1),
                    party_name: row.get(2),
                    issue_date: row.get(3),
                })
                .collect())
        })
    }

    fn adjustments<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        filter_record: Option<&'a str>,
        after_id: Option<i64>,
        limit: i64,
    ) -> FiscalFuture<'a, Vec<FiscalAdjustment>> {
        Box::pin(async move {
            if !may_view(client, scope, company_id).await? {
                return Ok(Vec::new());
            }
            let after_id = if filter_record.is_some() {
                None
            } else {
                after_id
            };
            let (only_alloc_id, only_kind) = match filter_record {
                Some(rec) => {
                    if let Some(id) = rec
                        .strip_prefix("cash_discount:")
                        .and_then(|s| s.parse::<i64>().ok())
                        .filter(|id| *id > 0)
                    {
                        (Some(id), Some(FiscalAdjustmentKind::CreditNote))
                    } else if let Some(id) = rec
                        .strip_prefix("cash_discount_reversal:")
                        .and_then(|s| s.parse::<i64>().ok())
                        .filter(|id| *id > 0)
                    {
                        (Some(id), Some(FiscalAdjustmentKind::DebitNote))
                    } else {
                        return Ok(Vec::new());
                    }
                }
                None => (None, None),
            };
            let rows = client
                .query(
                    "SELECT a.id, a.document_id, d.document_reference, \
                            p.payment_reference, p.payment_date::text, p.currency_code, \
                            a.discount_amount, p.exchange_rate, a.functional_discount_amount, \
                            p.functional_currency_code, p.ledger_entry_id, \
                            r.reversal_date::text, r.ledger_entry_id, p.id \
                     FROM finance_receivables_allocations a \
                     JOIN finance_receivables_payments p \
                       ON p.id = a.payment_id AND p.tenant_id = $1 AND p.company_id = $2 \
                     JOIN finance_receivables_documents d \
                       ON d.id = a.document_id AND d.tenant_id = $1 AND d.company_id = $2 \
                     LEFT JOIN finance_receivables_payment_reversals r \
                       ON r.payment_id = p.id AND r.tenant_id = $1 AND r.company_id = $2 \
                     WHERE a.tenant_id = $1 AND a.company_id = $2 AND a.discount_amount > 0 \
                       AND d.status = 'issued' AND d.kind = 'invoice' \
                       AND d.document_reference IS NOT NULL \
                       AND NOT EXISTS (SELECT 1 FROM finance_receivables_opening_items i \
                         WHERE i.tenant_id = $1 AND i.company_id = $2 AND i.document_id = d.id) \
                       AND ($3::bigint IS NULL OR a.id = $3) \
                       AND ($5::bigint IS NULL OR a.id > $5) \
                     ORDER BY a.id ASC LIMIT $4",
                    &[
                        &scope.tenant(),
                        &company_id,
                        &only_alloc_id,
                        &limit.clamp(1, FISCAL_ADJUSTMENT_PAGE),
                        &after_id,
                    ],
                )
                .await?;
            let payments: Vec<i64> = rows.iter().map(|r| r.get(13)).collect();
            let taxes = discount_note_taxes(client, scope.tenant(), company_id, &payments).await?;
            let mut credits = Vec::new();
            let mut debits = Vec::new();
            for row in rows {
                let alloc_id: i64 = row.get(0);
                let doc_id: i64 = row.get(1);
                let doc_ref: String = row.get(2);
                let pay_ref: String = row.get(3);
                let pay_date: String = row.get(4);
                let currency_code: String = row.get(5);
                let amount: Decimal = row.get(6);
                let exchange_rate: Decimal = row.get(7);
                let functional_amount: Decimal = row.get(8);
                let functional_currency_code: String = row.get(9);
                let pay_entry_id: i64 = row.get(10);
                let rev_date: Option<String> = row.get(11);
                let rev_entry_id: Option<i64> = row.get(12);
                let note_taxes = taxes
                    .get(&(row.get(13), doc_id))
                    .cloned()
                    .unwrap_or_default();
                if only_kind.is_none() || only_kind == Some(FiscalAdjustmentKind::CreditNote) {
                    credits.push(FiscalAdjustment {
                        module: MODULE.to_owned(),
                        record: cash_discount_record(alloc_id),
                        kind: FiscalAdjustmentKind::CreditNote,
                        original_record: record(doc_id),
                        ledger_entry_id: pay_entry_id,
                        settlement_reference: pay_ref.clone(),
                        invoice_reference: doc_ref.clone(),
                        adjustment_date: pay_date,
                        currency_code: currency_code.clone(),
                        amount,
                        taxes: note_taxes.clone(),
                        exchange_rate,
                        functional_amount,
                        functional_currency_code: functional_currency_code.clone(),
                        reverses_record: None,
                        description: cash_discount_description(false, &doc_ref, &pay_ref),
                    });
                }
                if only_kind.is_none() || only_kind == Some(FiscalAdjustmentKind::DebitNote) {
                    if let (Some(reversal_date), Some(reversal_entry_id)) = (rev_date, rev_entry_id)
                    {
                        debits.push(FiscalAdjustment {
                            module: MODULE.to_owned(),
                            record: cash_discount_reversal_record(alloc_id),
                            kind: FiscalAdjustmentKind::DebitNote,
                            original_record: record(doc_id),
                            ledger_entry_id: reversal_entry_id,
                            settlement_reference: pay_ref.clone(),
                            invoice_reference: doc_ref.clone(),
                            adjustment_date: reversal_date,
                            currency_code,
                            amount,
                            taxes: note_taxes,
                            exchange_rate,
                            functional_amount,
                            functional_currency_code,
                            reverses_record: Some(cash_discount_record(alloc_id)),
                            description: cash_discount_description(true, &doc_ref, &pay_ref),
                        });
                    }
                }
            }
            credits.extend(debits);
            Ok(credits)
        })
    }
}
