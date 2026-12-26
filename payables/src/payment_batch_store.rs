//! Private SQL queries and hydration for payment batches.
use crate::{
    payment_batches::{
        PaymentBatch, PaymentBatchCandidate, PaymentBatchConfirmation, PaymentBatchItem,
        PaymentBatchLink, PaymentBatchPage, PaymentBatchPageQuery, PaymentBatchQuery,
        PaymentBatchSummary,
    },
    payment_formats::PaymentFileRegistry,
    store, vendors, Error, OperationClient, PayablesError, Result,
};
use bilibi_finance_ledger::Money;
use jiff::civil::Date;
use std::collections::BTreeMap;
use tokio_postgres::Row;

const ISO: &str = "YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"";

pub(crate) async fn ensure_payment_reversible(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    payment_id: i64,
) -> Result<()> {
    let active = c
        .query_opt(
            "SELECT id FROM finance_payables_payment_batch_items \
             WHERE tenant_id=$1 AND company_id=$2 AND payment_id=$3 \
               AND status IN ('pending','exported','accepted') LIMIT 1",
            &[&tenant, &company, &payment_id],
        )
        .await?;
    if active.is_some() {
        return Err(PayablesError::PaymentInBatch);
    }
    Ok(())
}

/// Why a rejection marked by hand can no longer be undone, if it cannot.
pub(crate) async fn rejection_undo_blocker(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    item: &PaymentBatchItem,
) -> Result<Option<String>> {
    if item.blocks_standalone_undo() {
        return Ok(Some(if item.needs_paid_review {
            "Check the bank statement before changing this payment."
        } else if item.bank_review_resolved {
            "This payment has already been reconciled with the bank."
        } else {
            "This payment is marked as already paid outside a payment file. If that is wrong, update the payment request first."
        }.into()));
    }
    let reversed = c
        .query_opt(
            "SELECT id FROM finance_payables_payments \
             WHERE tenant_id=$1 AND company_id=$2 AND reverses_payment_id=$3",
            &[&tenant, &company, &item.payment_id],
        )
        .await?;
    if reversed.is_some() {
        return Ok(Some(
            "This payment has been reversed, so the rejection cannot be undone. Check with your bank"
                .into(),
        ));
    }
    let newer = c
        .query_opt(
            "SELECT b.batch_number, b.status \
             FROM finance_payables_payment_batch_items i \
             JOIN finance_payables_payment_batches b \
               ON b.id=i.batch_id AND b.tenant_id=i.tenant_id AND b.company_id=i.company_id \
             WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.payment_id=$3 AND i.id>$4 \
               AND i.status<>'cancelled' \
             ORDER BY i.id DESC LIMIT 1",
            &[&tenant, &company, &item.payment_id, &item.id],
        )
        .await?;
    Ok(newer.map(|row| {
        let number: i64 = row.get(0);
        if row.get::<_, &str>(1) == "draft" {
            format!("This payment is already in draft payment batch #{number}. Cancel that batch first, then undo the rejection")
        } else {
            format!("This payment is in a newer payment batch, #{number}, so the rejection cannot be undone. Check with your bank before paying it again")
        }
    }))
}

pub(crate) async fn batch_links_for_requests(
    c: &(impl tokio_postgres::GenericClient + Sync),
    tenant: i64,
    company: i64,
    request_ids: &[i64],
) -> Result<BTreeMap<i64, PaymentBatchLink>> {
    if request_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows = c
        .query(
            "SELECT DISTINCT ON (i.request_id) i.request_id, b.id, b.batch_number, b.status, i.status \
             FROM finance_payables_payment_batch_items i \
             JOIN finance_payables_payment_batches b \
               ON b.id=i.batch_id AND b.tenant_id=i.tenant_id AND b.company_id=i.company_id \
             WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.request_id=ANY($3) \
             ORDER BY i.request_id, (i.status IN ('pending','exported','accepted')) DESC, i.id DESC",
            &[&tenant, &company, &request_ids],
        )
        .await?;
    let mut links = BTreeMap::new();
    for r in rows {
        links.insert(
            r.get(0),
            PaymentBatchLink {
                batch_id: r.get(1),
                batch_number: r.get(2),
                batch_status: r.get(3),
                item_status: r.get(4),
            },
        );
    }
    Ok(links)
}

pub(crate) async fn document_numbers_for_payment(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    payment_id: i64,
) -> Result<Vec<String>> {
    let rows = c
        .query(
            "SELECT COALESCE(d.party_document_number, '#' || d.document_number::text) \
             FROM finance_payables_payment_allocations a \
             JOIN finance_payables_documents d \
               ON d.id=a.document_id AND d.tenant_id=a.tenant_id AND d.company_id=a.company_id \
             WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.payment_id=$3 \
             ORDER BY a.line_number",
            &[&tenant, &company, &payment_id],
        )
        .await?;
    Ok(rows.into_iter().map(|r| r.get(0)).collect())
}

pub(crate) async fn frozen_party_tax_facts_for_payment(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    payment_id: i64,
) -> Result<(Option<String>, Option<String>)> {
    let row = c
        .query_opt(
            "SELECT d.party_tax_id, d.party_registration_id \
             FROM finance_payables_payment_allocations a \
             JOIN finance_payables_documents d \
               ON d.id=a.document_id AND d.tenant_id=a.tenant_id AND d.company_id=a.company_id \
             WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.payment_id=$3 \
             ORDER BY a.line_number LIMIT 1",
            &[&tenant, &company, &payment_id],
        )
        .await?;
    Ok(row.map_or((None, None), |r| (r.get(0), r.get(1))))
}

pub(crate) async fn candidates(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    paid_from_account_id: Option<i64>,
    request_ids: Option<&[i64]>,
) -> Result<Vec<PaymentBatchCandidate>> {
    let rows = c
        .query(
            "SELECT p.id, p.payment_number, r.id, r.request_number, p.payment_date::text, \
                    p.party_key, p.party_name, p.paid_from_account_id, p.amount, \
                    p.currency_code, p.exchange_rate, p.functional_amount, p.reference \
             FROM finance_payables_payments p \
             JOIN finance_payables_payment_request_events e \
               ON e.tenant_id=p.tenant_id AND e.company_id=p.company_id \
              AND e.payment_id=p.id AND e.event='posted' \
             JOIN finance_payables_payment_requests r \
               ON r.id=e.request_id AND r.tenant_id=p.tenant_id AND r.company_id=p.company_id \
             WHERE p.tenant_id=$1 AND p.company_id=$2 \
               AND p.reverses_payment_id IS NULL \
               AND NOT r.already_paid AND NOT r.needs_paid_review AND NOT r.bank_review_resolved \
               AND NOT EXISTS (SELECT 1 FROM finance_payables_request_supplier_issues x \
                 WHERE x.tenant_id=r.tenant_id AND x.company_id=r.company_id AND x.request_id=r.id) \
               AND ($3::bigint IS NULL OR p.paid_from_account_id=$3) \
               AND NOT EXISTS ( \
                 SELECT 1 FROM finance_payables_payments rev \
                 WHERE rev.tenant_id=p.tenant_id AND rev.company_id=p.company_id \
                   AND rev.reverses_payment_id=p.id \
               ) \
               AND NOT EXISTS ( \
                 SELECT 1 FROM finance_payables_payment_batch_items bi \
                 WHERE bi.tenant_id=p.tenant_id AND bi.company_id=p.company_id \
                   AND bi.payment_id=p.id AND bi.status IN ('pending','exported','accepted') \
               ) \
               AND ($4::bigint[] IS NULL OR r.id = ANY($4)) \
             ORDER BY p.payment_number DESC \
             LIMIT CASE WHEN $4::bigint[] IS NULL THEN 500 END",
            &[&tenant, &company, &paid_from_account_id, &request_ids],
        )
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let payment_id: i64 = row.get(0);
        let party_key: String = row.get(5);
        let party_code_row = c
            .query_opt(
                "SELECT d.party_code \
                 FROM finance_payables_payment_allocations a \
                 JOIN finance_payables_documents d \
                   ON d.id=a.document_id AND d.tenant_id=a.tenant_id AND d.company_id=a.company_id \
                 WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.payment_id=$3 \
                 ORDER BY a.line_number LIMIT 1",
                &[&tenant, &company, &payment_id],
            )
            .await?
            .ok_or(Error::Internal)?;
        let payment_date: Date = row
            .get::<_, String>(4)
            .parse()
            .map_err(|_| Error::Invalid)?;
        out.push(PaymentBatchCandidate {
            payment_id,
            payment_number: row.get(1),
            request_id: row.get(2),
            request_number: row.get(3),
            payment_date,
            vendor_id: vendors::of_key(c, tenant, company, &party_key).await?,
            party_key,
            party_code: party_code_row.get(0),
            party_name: row.get(6),
            paid_from_account_id: row.get(7),
            amount: store::money(row.get(8))?,
            currency_code: row.get(9),
            exchange_rate: row.get(10),
            functional_amount: store::money(row.get(11))?,
            reference: row.get(12),
            document_numbers: document_numbers_for_payment(c, tenant, company, payment_id).await?,
        });
    }
    Ok(out)
}

pub(crate) async fn resolve_payment_ids_from_requests(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    request_ids: &[i64],
) -> Result<Vec<i64>> {
    let mut payment_ids = Vec::with_capacity(request_ids.len());
    for (idx, req_id) in request_ids.iter().enumerate() {
        let row = c
            .query_opt(
                "SELECT e.payment_id \
                 FROM finance_payables_payment_requests r \
                 LEFT JOIN finance_payables_payment_request_events e \
                   ON e.tenant_id=r.tenant_id AND e.company_id=r.company_id AND e.request_id=r.id \
                 WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=$3",
                &[&tenant, &company, req_id],
            )
            .await?;
        let Some(row) = row else {
            return Err(line_invalid(
                idx,
                "request_id",
                "is not a payment request of this company",
            ));
        };
        let Some(payment_id) = row.get::<_, Option<i64>>(0) else {
            return Err(line_invalid(
                idx,
                "request_id",
                "is not an approved payment request",
            ));
        };
        payment_ids.push(payment_id);
    }
    Ok(payment_ids)
}

pub(crate) fn line_invalid(
    idx: usize,
    field: &'static str,
    message: impl Into<String>,
) -> PayablesError {
    let mut err = bilibi_finance_ledger::FieldError::new(field, message);
    err.line = Some(idx + 1);
    PayablesError::Invalid(vec![err])
}

pub(crate) async fn fetch_batch(
    c: &dyn OperationClient,
    formats: &PaymentFileRegistry,
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<PaymentBatch> {
    let row = c
        .query_opt(
            &format!(
                "SELECT id, batch_number, payment_date::text, paid_from_account_id, currency_code, \
                        format_key, status, reference, description, item_count, total_amount, \
                        functional_total_amount, \
                        export_artifact_id, export_file_name, export_content_type, export_byte_size, \
                        export_sha256, exported_by_user_id, exported_by_impersonator_id, \
                        to_char(exported_at AT TIME ZONE 'UTC','{ISO}'), \
                        confirmed_by_user_id, confirmed_by_impersonator_id, \
                        to_char(confirmed_at AT TIME ZONE 'UTC','{ISO}'), \
                        accepted_count, rejected_count, \
                        cancelled_by_user_id, cancelled_by_impersonator_id, \
                        to_char(cancelled_at AT TIME ZONE 'UTC','{ISO}'), cancel_reason, \
                        created_by_user_id, created_by_impersonator_id, \
                        to_char(created_at AT TIME ZONE 'UTC','{ISO}') \
                 FROM finance_payables_payment_batches \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3"
            ),
            &[&tenant, &company, &id],
        )
        .await?
        .ok_or(PayablesError::PaymentBatchNotFound)?;

    let item_rows = c
        .query(
            &format!(
                "SELECT i.id, i.line_number, i.request_id, r.request_number, i.payment_id, p.payment_number, \
                        i.party_key, i.party_code, i.party_name, i.amount, i.currency_code, \
                        i.exchange_rate, i.functional_amount, \
                        i.payment_reference, i.status, i.bank_reference, i.confirmation_detail, \
                        to_char(i.confirmed_at AT TIME ZONE 'UTC','{ISO}'), \
                        c.imported_by_user_id, c.imported_by_impersonator_id, \
                        EXISTS (SELECT 1 FROM finance_payables_payments rev \
                                WHERE rev.tenant_id=i.tenant_id AND rev.company_id=i.company_id \
                                  AND rev.reverses_payment_id=i.payment_id), \
                        r.already_paid, r.needs_paid_review, r.bank_review_resolved, \
                        EXISTS (SELECT 1 FROM finance_payables_request_supplier_issues x \
                                WHERE x.tenant_id=r.tenant_id AND x.company_id=r.company_id AND x.request_id=r.id), \
                        r.legacy_paid_review, EXISTS (SELECT 1 FROM finance_payables_current_batch_attempt a \
                            WHERE a.tenant_id=i.tenant_id AND a.company_id=i.company_id AND a.id=i.id) \
                 FROM finance_payables_payment_batch_items i \
                 JOIN finance_payables_payment_requests r \
                   ON r.id=i.request_id AND r.tenant_id=i.tenant_id AND r.company_id=i.company_id \
                 JOIN finance_payables_payments p \
                   ON p.id=i.payment_id AND p.tenant_id=i.tenant_id AND p.company_id=i.company_id \
                 LEFT JOIN finance_payables_payment_batch_confirmations c \
                   ON c.rejected_item_id=i.id AND c.tenant_id=i.tenant_id AND c.company_id=i.company_id \
                 WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.batch_id=$3 \
                 ORDER BY i.line_number"
            ),
            &[&tenant, &company, &id],
        )
        .await?;

    let mut items = Vec::with_capacity(item_rows.len());
    for ir in item_rows {
        let party_key: String = ir.get(6);
        items.push(PaymentBatchItem {
            id: ir.get(0),
            line_number: ir.get(1),
            request_id: ir.get(2),
            request_number: ir.get(3),
            payment_id: ir.get(4),
            payment_number: ir.get(5),
            vendor_id: vendors::of_key(c, tenant, company, &party_key).await?,
            party_key,
            party_code: ir.get(7),
            party_name: ir.get(8),
            amount: store::money(ir.get(9))?,
            currency_code: ir.get(10),
            exchange_rate: ir.get(11),
            functional_amount: store::money(ir.get(12))?,
            payment_reference: ir.get(13),
            status: ir.get(14),
            bank_reference: ir.get(15),
            confirmation_detail: ir.get(16),
            confirmed_at: ir.get(17),
            rejected_by_user_id: ir.get(18),
            rejected_by_impersonator_id: ir.get(19),
            reversed: ir.get(20),
            already_paid: ir.get(21),
            needs_paid_review: ir.get(22),
            bank_review_resolved: ir.get(23),
            supplier_check: ir.get(24),
            legacy_paid_review: ir.get(25),
            current_attempt: ir.get(26),
        });
    }

    let confirmations: Vec<PaymentBatchConfirmation> = c
        .query(
            &format!(
                "SELECT id, format_key, artifact_id, file_name, content_type, byte_size, sha256, \
                        accepted_count, rejected_count, imported_by_user_id, imported_by_impersonator_id, \
                        to_char(imported_at AT TIME ZONE 'UTC','{ISO}') \
                 FROM finance_payables_payment_batch_confirmations \
                 WHERE tenant_id=$1 AND company_id=$2 AND batch_id=$3 \
                   AND rejected_item_id IS NULL \
                 ORDER BY id"
            ),
            &[&tenant, &company, &id],
        )
        .await?
        .into_iter()
        .map(|cr| PaymentBatchConfirmation {
            id: cr.get(0),
            format_key: cr.get(1),
            artifact_id: cr.get(2),
            file_name: cr.get(3),
            content_type: cr.get(4),
            byte_size: cr.get(5),
            sha256: cr.get(6),
            accepted_count: cr.get(7),
            rejected_count: cr.get(8),
            imported_by_user_id: cr.get(9),
            imported_by_impersonator_id: cr.get(10),
            imported_at: cr.get(11),
        })
        .collect();
    let confirmation = confirmations.last().cloned();

    hydrate_header(&row, formats, items, confirmation, confirmations)
}

fn hydrate_header(
    row: &Row,
    formats: &PaymentFileRegistry,
    items: Vec<PaymentBatchItem>,
    confirmation: Option<PaymentBatchConfirmation>,
    confirmations: Vec<PaymentBatchConfirmation>,
) -> Result<PaymentBatch> {
    let format_key: String = row.get(5);
    let format_display_name = formats
        .get(&format_key)
        .map_or_else(|| format_key.clone(), |f| f.display_name().to_owned());
    Ok(PaymentBatch {
        id: row.get(0),
        batch_number: row.get(1),
        payment_date: row
            .get::<_, String>(2)
            .parse()
            .map_err(|_| Error::Invalid)?,
        paid_from_account_id: row.get(3),
        currency_code: row.get(4),
        format_key,
        format_display_name,
        status: row.get(6),
        reference: row.get(7),
        description: row.get(8),
        item_count: row.get(9),
        total_amount: store::money(row.get(10))?,
        functional_total_amount: store::money(row.get(11))?,
        export_artifact_id: row.get(12),
        export_file_name: row.get(13),
        export_content_type: row.get(14),
        export_byte_size: row.get(15),
        export_sha256: row.get(16),
        exported_by_user_id: row.get(17),
        exported_by_impersonator_id: row.get(18),
        exported_at: row.get(19),
        confirmed_by_user_id: row.get(20),
        confirmed_by_impersonator_id: row.get(21),
        confirmed_at: row.get(22),
        accepted_count: row.get(23),
        rejected_count: row.get(24),
        cancelled_by_user_id: row.get(25),
        cancelled_by_impersonator_id: row.get(26),
        cancelled_at: row.get(27),
        cancel_reason: row.get(28),
        created_by_user_id: row.get(29),
        created_by_impersonator_id: row.get(30),
        created_at: row.get(31),
        items,
        confirmation,
        confirmations,
    })
}

pub(crate) fn valid_batch_status(status: &Option<String>) -> bool {
    status
        .as_deref()
        .is_none_or(|s| matches!(s, "draft" | "exported" | "confirmed" | "cancelled"))
}

pub(crate) async fn list_batches(
    c: &dyn OperationClient,
    formats: &PaymentFileRegistry,
    tenant: i64,
    company: i64,
    q: &PaymentBatchQuery,
) -> Result<Vec<PaymentBatch>> {
    let limit = q.limit.unwrap_or(100);
    if !(1..=500).contains(&limit)
        || q.after_id.is_some_and(|a| a < 0)
        || !valid_batch_status(&q.status)
    {
        return Err(PayablesError::InvalidOption);
    }
    let (cmp, order) = if q.newest_first {
        ("<", "DESC")
    } else {
        (">", "ASC")
    };
    let rows = c
        .query(
            &format!(
                "SELECT id FROM finance_payables_payment_batches \
                 WHERE tenant_id=$1 AND company_id=$2 \
                   AND ($3::text IS NULL OR status=$3) \
                   AND ($4::text IS NULL OR format_key=$4) \
                   AND ($5::bigint IS NULL OR id {cmp} $5) \
                 ORDER BY id {order} LIMIT $6"
            ),
            &[
                &tenant,
                &company,
                &q.status,
                &q.format_key,
                &q.after_id,
                &limit,
            ],
        )
        .await?;
    let mut batches = Vec::with_capacity(rows.len());
    for row in rows {
        batches.push(fetch_batch(c, formats, tenant, company, row.get(0)).await?);
    }
    Ok(batches)
}

pub(crate) async fn page_batches(
    c: &dyn OperationClient,
    formats: &PaymentFileRegistry,
    tenant: i64,
    company: i64,
    q: &PaymentBatchPageQuery,
) -> Result<PaymentBatchPage> {
    if q.page < 1
        || ![25, 50, 100].contains(&q.page_size)
        || q.search.chars().count() > 255
        || !valid_batch_status(&q.status)
    {
        return Err(PayablesError::InvalidOption);
    }
    let search = q.search.trim();
    let total: i64 = c
        .query_opt(
            "SELECT count(*) FROM finance_payables_payment_batches b \
             WHERE b.tenant_id=$1 AND b.company_id=$2 \
               AND ($3::text IS NULL OR b.status=$3) \
               AND ($4::text IS NULL OR b.format_key=$4) \
               AND ($5 = '' \
                 OR strpos(b.batch_number::text, $5) > 0 \
                 OR strpos(lower(COALESCE(b.reference, '')), lower($5)) > 0 \
                 OR strpos(lower(COALESCE(b.description, '')), lower($5)) > 0 \
                 OR EXISTS ( \
                   SELECT 1 FROM finance_payables_payment_batch_items i \
                   WHERE i.tenant_id=b.tenant_id AND i.company_id=b.company_id \
                     AND i.batch_id=b.id \
                     AND (strpos(lower(i.party_name), lower($5)) > 0 \
                          OR strpos(lower(i.party_code), lower($5)) > 0) \
                 ))",
            &[&tenant, &company, &q.status, &q.format_key, &search],
        )
        .await?
        .map_or(0, |row| row.get(0));
    let page = q.page.min(((total + q.page_size - 1) / q.page_size).max(1));
    let offset = (page - 1) * q.page_size;
    let rows = c
        .query(
            "SELECT b.id, b.batch_number, b.payment_date::text, b.paid_from_account_id, \
                    b.currency_code, b.format_key, b.status, b.reference, b.item_count, \
                    b.total_amount, b.functional_total_amount, b.accepted_count, \
                    b.rejected_count, b.export_artifact_id IS NOT NULL, \
                    b.export_artifact_id IS NOT NULL AND EXISTS ( \
                      SELECT 1 FROM finance_payables_payment_batch_items i \
                      JOIN finance_payables_payment_requests r \
                        ON r.tenant_id=i.tenant_id AND r.company_id=i.company_id AND r.id=i.request_id \
                      WHERE i.tenant_id=b.tenant_id AND i.company_id=b.company_id AND i.batch_id=b.id \
                        AND (r.already_paid OR r.needs_paid_review OR r.bank_review_resolved OR EXISTS ( \
                          SELECT 1 FROM finance_payables_request_supplier_issues x \
                          WHERE x.tenant_id=r.tenant_id AND x.company_id=r.company_id AND x.request_id=r.id \
                        )) \
                    ) \
             FROM finance_payables_payment_batches b \
             WHERE b.tenant_id=$1 AND b.company_id=$2 \
               AND ($3::text IS NULL OR b.status=$3) \
               AND ($4::text IS NULL OR b.format_key=$4) \
               AND ($5 = '' \
                 OR strpos(b.batch_number::text, $5) > 0 \
                 OR strpos(lower(COALESCE(b.reference, '')), lower($5)) > 0 \
                 OR strpos(lower(COALESCE(b.description, '')), lower($5)) > 0 \
                 OR EXISTS ( \
                   SELECT 1 FROM finance_payables_payment_batch_items i \
                   WHERE i.tenant_id=b.tenant_id AND i.company_id=b.company_id \
                     AND i.batch_id=b.id \
                     AND (strpos(lower(i.party_name), lower($5)) > 0 \
                          OR strpos(lower(i.party_code), lower($5)) > 0) \
                 )) \
             ORDER BY b.batch_number DESC LIMIT $6 OFFSET $7",
            &[
                &tenant,
                &company,
                &q.status,
                &q.format_key,
                &search,
                &q.page_size,
                &offset,
            ],
        )
        .await?;
    let mut batches = Vec::with_capacity(rows.len());
    for r in rows {
        let format_key: String = r.get(5);
        let format_display_name = formats
            .get(&format_key)
            .map_or_else(|| format_key.clone(), |f| f.display_name().to_owned());
        batches.push(PaymentBatchSummary {
            id: r.get(0),
            batch_number: r.get(1),
            payment_date: r.get::<_, String>(2).parse().map_err(|_| Error::Invalid)?,
            paid_from_account_id: r.get(3),
            currency_code: r.get(4),
            format_key,
            format_display_name,
            status: r.get(6),
            reference: r.get(7),
            item_count: r.get(8),
            total_amount: store::money(r.get(9))?,
            functional_total_amount: store::money(r.get(10))?,
            accepted_count: r.get(11),
            rejected_count: r.get(12),
            has_export: r.get(13),
            affected_export: r.get(14),
        });
    }
    Ok(PaymentBatchPage {
        batches,
        total,
        page,
        page_size: q.page_size,
    })
}

pub(crate) fn sum_money(amounts: impl IntoIterator<Item = Money>) -> Money {
    amounts.into_iter().sum()
}
