//! Multi-supplier payment batch creation, cancellation and queries.
pub use crate::payment_batch_types::*;
use crate::{
    authorize, invalid, join,
    payment_batch_store::{self as bstore, line_invalid},
    payment_formats::{
        valid_format_key, PaymentFileFormat, PaymentFileFormatInfo, PaymentFileRegistry,
        PaymentFormatError,
    },
    settings::{account, optional, string},
    store::{self, Table},
    Error, Money, MutationTransaction, OperationClient, Payables, PayablesError, Result,
    POST_PAYMENTS, VIEW,
};
use bilibi_database::Db;
use bilibi_finance_ledger::AccountType;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub(crate) const MAX_BATCH_ITEMS: usize = 500;

pub(crate) struct PreparedBatch {
    pub header: Value,
    pub items: Vec<Value>,
    pub review: Value,
}

impl Payables {
    pub fn payment_batch_statuses() -> &'static [&'static str] {
        &["draft", "exported", "confirmed", "cancelled"]
    }

    pub fn payment_file_formats(&self) -> &PaymentFileRegistry {
        &self.formats
    }

    pub fn register_payment_file_format(
        &self,
        format: Arc<dyn PaymentFileFormat>,
    ) -> std::result::Result<(), PaymentFormatError> {
        self.formats.register(format)
    }

    pub async fn list_payment_file_formats(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
    ) -> Result<Vec<PaymentFileFormatInfo>> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        Ok(self.formats.list())
    }

    pub async fn list_payment_batch_candidates(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        paid_from_account_id: Option<i64>,
    ) -> Result<Vec<PaymentBatchCandidate>> {
        let c = db.get().await.map_err(Error::from)?;
        self.list_payment_batch_candidates_on(&**c, s, company, paid_from_account_id, None)
            .await
    }

    pub(crate) async fn list_payment_batch_candidates_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        paid_from_account_id: Option<i64>,
        request_ids: Option<&[i64]>,
    ) -> Result<Vec<PaymentBatchCandidate>> {
        crate::agent_operations::authorize_on(c, s, company, VIEW).await?;
        bstore::candidates(c, s.tenant(), company, paid_from_account_id, request_ids).await
    }

    pub(crate) async fn batch_links_for_requests(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        request_ids: &[i64],
    ) -> Result<BTreeMap<i64, PaymentBatchLink>> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        bstore::batch_links_for_requests(&**c, s.tenant(), company, request_ids).await
    }

    pub(crate) async fn prepare_create_batch(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &NewPaymentBatch,
    ) -> Result<PreparedBatch> {
        if !valid_format_key(&input.format_key) {
            return Err(invalid("format_key", "is invalid"));
        }
        let Some(format) = self.formats.get(&input.format_key) else {
            return Err(invalid(
                "format_key",
                "names no installed payment file format",
            ));
        };
        let book = self.ledger.get_book_on(c, s, company).await?;
        let accounts = self.ledger.list_accounts_on(c, s, company).await?;
        account(
            &accounts,
            input.paid_from_account_id,
            "paid_from_account_id",
            &[AccountType::Asset, AccountType::Liability],
        )?;
        let paid_from = accounts
            .iter()
            .find(|a| a.id == input.paid_from_account_id)
            .ok_or_else(|| invalid("paid_from_account_id", "is not an account of this company"))?;
        let reference = optional(&input.reference, "reference", 100)?;
        let description = optional(&input.description, "description", 500)?;
        if input.payment_ids.is_empty() {
            return Err(invalid("payment_ids", "select at least one payment"));
        }
        if input.payment_ids.len() > MAX_BATCH_ITEMS {
            return Err(invalid("payment_ids", "should have at most 500 item(s)"));
        }

        let mut seen = BTreeSet::new();
        let mut items = Vec::with_capacity(input.payment_ids.len());
        let mut review_items = Vec::with_capacity(input.payment_ids.len());
        let mut total = Money::ZERO;
        let mut functional_total = Money::ZERO;
        let mut batch_currency: Option<(String, bilibi_finance_ledger::MinorUnits)> = None;

        for (idx, &payment_id) in input.payment_ids.iter().enumerate() {
            if payment_id <= 0 {
                return Err(line_invalid(idx, "payment_id", "must be positive"));
            }
            if !seen.insert(payment_id) {
                return Err(line_invalid(
                    idx,
                    "payment_id",
                    "is included twice in this batch",
                ));
            }
            let p = crate::payments::payment(c, s.tenant(), company, payment_id)
                .await
                .map_err(|e| match e {
                    PayablesError::PaymentNotFound => line_invalid(
                        idx,
                        "payment_id",
                        "is not a supplier payment of this company",
                    ),
                    other => other,
                })?;
            if p.reverses_payment_id.is_some() {
                return Err(line_invalid(
                    idx,
                    "payment_id",
                    "is a payment reversal and cannot join a batch",
                ));
            }
            if p.reversed_by_payment_id.is_some() {
                return Err(line_invalid(
                    idx,
                    "payment_id",
                    "is already reversed and cannot join a batch",
                ));
            }
            if p.paid_from_account_id != input.paid_from_account_id {
                return Err(line_invalid(
                    idx,
                    "payment_id",
                    "uses a different paid-from account than this batch",
                ));
            }
            let batch_units = if let Some((ref cur, units)) = batch_currency {
                if p.currency_code != *cur {
                    return Err(line_invalid(
                        idx,
                        "payment_id",
                        format!(
                            "uses {} instead of the batch currency {}",
                            p.currency_code, cur
                        ),
                    ));
                }
                units
            } else {
                let units = crate::currency::minor_units_for(c, &book, &p.currency_code).await?;
                batch_currency = Some((p.currency_code.clone(), units));
                units
            };
            let req_row = c
                .query_opt(
                    "SELECT e.request_id, r.request_number, r.already_paid, \
                       EXISTS (SELECT 1 FROM finance_payables_request_supplier_issues x \
                         WHERE x.tenant_id=r.tenant_id AND x.company_id=r.company_id AND x.request_id=r.id), r.needs_paid_review, r.bank_review_resolved \
                     FROM finance_payables_payment_request_events e \
                     JOIN finance_payables_payment_requests r \
                       ON r.id=e.request_id AND r.tenant_id=e.tenant_id AND r.company_id=e.company_id \
                     WHERE e.tenant_id=$1 AND e.company_id=$2 AND e.payment_id=$3 AND e.event='posted'",
                    &[&s.tenant(), &company, &payment_id],
                )
                .await?
                .ok_or_else(|| {
                    line_invalid(
                        idx,
                        "payment_id",
                        "has no approved supplier payment request",
                    )
                })?;
            let request_id: i64 = req_row.get(0);
            let request_number: i64 = req_row.get(1);
            if req_row.get::<_, bool>(5) {
                return Err(line_invalid(
                    idx,
                    "payment_id",
                    "was reconciled with the bank and cannot join another payment batch",
                ));
            }
            if req_row.get::<_, bool>(2) {
                return Err(line_invalid(
                    idx,
                    "payment_id",
                    "was already paid outside a payment file and cannot join a batch",
                ));
            }

            if req_row.get::<_, bool>(4) {
                return Err(line_invalid(
                    idx,
                    "payment_id",
                    "Check the bank statement and set Already paid on the payment request first.",
                ));
            }
            if req_row.get::<_, bool>(3) {
                return Err(line_invalid(
                    idx,
                    "payment_id",
                    "Check the bill supplier against the purchase order before paying.",
                ));
            }
            if c.query_opt(
                "SELECT id FROM finance_payables_payment_batch_items \
                 WHERE tenant_id=$1 AND company_id=$2 AND payment_id=$3 \
                   AND status IN ('pending','exported','accepted') LIMIT 1",
                &[&s.tenant(), &company, &payment_id],
            )
            .await?
            .is_some()
            {
                return Err(PayablesError::PaymentInBatch);
            }

            let amount = Money::new(p.amount.amount(), batch_units)
                .map_err(|e| line_invalid(idx, "amount", e.to_string()))?;
            let functional_amount = Money::new(p.functional_amount.amount(), book.minor_units)
                .map_err(|e| line_invalid(idx, "functional_amount", e.to_string()))?;
            total = total + amount;
            functional_total = functional_total + functional_amount;
            let line_number = (idx + 1) as i32;
            items.push(json!({
                "tenant_id": s.tenant(),
                "company_id": company,
                "line_number": line_number,
                "request_id": request_id,
                "payment_id": payment_id,
                "party_key": p.party_key,
                "party_code": p.party_code,
                "party_name": p.party_name,
                "amount": amount,
                "currency_code": p.currency_code,
                "exchange_rate": p.exchange_rate.to_string(),
                "functional_amount": functional_amount,
                "payment_reference": p.reference,
                "status": "pending",
            }));
            review_items.push(json!({
                "line_number": line_number,
                "payment_id": payment_id,
                "payment_number": p.payment_number,
                "request_id": request_id,
                "request_number": request_number,
                "party_code": p.party_code,
                "party_name": p.party_name,
                "amount": amount.shown(batch_units),
                "currency_code": p.currency_code,
                "exchange_rate": p.exchange_rate.to_string(),
                "functional_amount": functional_amount.shown(book.minor_units),
                "payment_reference": p.reference,
            }));
        }

        let (currency_code, batch_units) =
            batch_currency.ok_or_else(|| invalid("payment_ids", "select at least one payment"))?;
        Money::new(total.amount(), batch_units)
            .map_err(|e| invalid("total_amount", e.to_string()))?;
        Money::new(functional_total.amount(), book.minor_units)
            .map_err(|e| invalid("functional_total_amount", e.to_string()))?;
        let item_count = items.len() as i32;
        let header = json!({
            "tenant_id": s.tenant(),
            "company_id": company,
            "payment_date": input.payment_date.to_string(),
            "paid_from_account_id": input.paid_from_account_id,
            "currency_code": currency_code,
            "format_key": input.format_key,
            "status": "draft",
            "reference": reference,
            "description": description,
            "item_count": item_count,
            "total_amount": total,
            "functional_total_amount": functional_total,
            "created_by_user_id": s.user(),
            "created_by_impersonator_id": s.impersonator().map(|p| p.user()),
        });
        let review = json!({
            "payment_date": input.payment_date.to_string(),
            "paid_from_account": {
                "id": paid_from.id,
                "code": paid_from.code,
                "name": paid_from.name,
            },
            "format_key": format.format_key(),
            "format_display_name": format.display_name(),
            "currency_code": currency_code,
            "book_currency_code": book.currency_code,
            "item_count": item_count,
            "total_amount": total.shown(batch_units),
            "functional_total_amount": functional_total.shown(book.minor_units),
            "reference": reference,
            "description": description,
            "items": review_items,
        });
        Ok(PreparedBatch {
            header,
            items,
            review,
        })
    }

    pub async fn create_payment_batch(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        input: &NewPaymentBatch,
    ) -> Result<PaymentBatch> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.create_payment_batch",
            )
            .await?;
        let batch = self
            .create_payment_batch_on(&mut tx, s, company, input)
            .await?;
        tx.commit().await?;
        Ok(batch)
    }

    pub(crate) async fn create_payment_batch_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &NewPaymentBatch,
    ) -> Result<PaymentBatch> {
        join(tx, s, company, POST_PAYMENTS).await?;
        let prepared = self
            .prepare_create_batch(tx.sql(), s, company, input)
            .await?;
        let header = prepared.header;
        let items = prepared.items;
        let tenant = s.tenant();
        let batch_id = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let (row, change) = store::insert(sql, Table::PaymentBatches, header).await?;
                    let id = row["id"].as_i64().ok_or(Error::Invalid)?;
                    let mut changes = vec![change];
                    for mut item in items {
                        item["batch_id"] = json!(id);
                        let (_, item_change) =
                            store::insert(sql, Table::PaymentBatchItems, item).await?;
                        changes.push(item_change);
                    }
                    Ok((id, changes))
                })
            })
            .await
            .map_err(|e| {
                if matches!(e, Error::Conflict) {
                    PayablesError::PaymentInBatch
                } else {
                    PayablesError::Failed(e)
                }
            })?;
        bstore::fetch_batch(tx.sql(), &self.formats, tenant, company, batch_id).await
    }

    pub async fn cancel_payment_batch(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        batch_id: i64,
        reason: &str,
    ) -> Result<PaymentBatch> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.cancel_payment_batch",
            )
            .await?;
        let batch = self
            .cancel_payment_batch_on(&mut tx, s, company, batch_id, reason)
            .await?;
        tx.commit().await?;
        Ok(batch)
    }

    pub(crate) async fn prepare_cancel_batch(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        batch_id: i64,
        reason: &str,
    ) -> Result<(PaymentBatch, String)> {
        let batch = bstore::fetch_batch(c, &self.formats, s.tenant(), company, batch_id).await?;
        match batch.status.as_str() {
            "draft" => {}
            "exported" => {
                if !batch.confirmations.is_empty()
                    || batch
                        .items
                        .iter()
                        .any(|i| matches!(i.status.as_str(), "accepted" | "rejected"))
                {
                    return Err(PayablesError::PaymentBatchPartiallyConfirmed);
                }
            }
            "confirmed" => return Err(PayablesError::PaymentBatchConfirmed),
            "cancelled" => return Err(PayablesError::PaymentBatchCancelled),
            _ => return Err(PayablesError::InvalidOption),
        }
        let reason = string(reason, "reason", 500, true)?
            .ok_or_else(|| invalid("reason", "cannot be blank"))?;
        Ok((batch, reason))
    }

    pub(crate) async fn cancel_payment_batch_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        batch_id: i64,
        reason: &str,
    ) -> Result<PaymentBatch> {
        join(tx, s, company, POST_PAYMENTS).await?;
        let (batch, reason) = self
            .prepare_cancel_batch(tx.sql(), s, company, batch_id, reason)
            .await?;
        let tenant = s.tenant();
        let actor_user = s.user();
        let actor_imp = s.impersonator().map(|p| p.user());
        let item_ids: Vec<i64> = batch.items.iter().map(|i| i.id).collect();

        tx.mutate(move |sql| {
            Box::pin(async move {
                let before_batch =
                    store::raw(sql, Table::PaymentBatches, tenant, company, batch_id).await?;
                sql.execute(
                    "UPDATE finance_payables_payment_batches \
                     SET status='cancelled', cancelled_by_user_id=$4, \
                         cancelled_by_impersonator_id=$5, cancel_reason=$6 \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                    &[
                        &tenant,
                        &company,
                        &batch_id,
                        &actor_user,
                        &actor_imp,
                        &reason,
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
                         SET status='cancelled' \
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

        bstore::fetch_batch(tx.sql(), &self.formats, tenant, company, batch_id).await
    }

    pub async fn get_payment_batch(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        batch_id: i64,
    ) -> Result<PaymentBatch> {
        let c = db.get().await.map_err(Error::from)?;
        self.get_payment_batch_on(&**c, s, company, batch_id).await
    }

    pub(crate) async fn get_payment_batch_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        batch_id: i64,
    ) -> Result<PaymentBatch> {
        crate::agent_operations::authorize_on(c, s, company, VIEW).await?;
        bstore::fetch_batch(c, &self.formats, s.tenant(), company, batch_id).await
    }

    pub async fn list_payment_batches(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        q: &PaymentBatchQuery,
    ) -> Result<Vec<PaymentBatch>> {
        let c = db.get().await.map_err(Error::from)?;
        self.list_payment_batches_on(&**c, s, company, q).await
    }

    pub(crate) async fn list_payment_batches_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        q: &PaymentBatchQuery,
    ) -> Result<Vec<PaymentBatch>> {
        crate::agent_operations::authorize_on(c, s, company, VIEW).await?;
        bstore::list_batches(c, &self.formats, s.tenant(), company, q).await
    }

    pub async fn page_payment_batches(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        q: &PaymentBatchPageQuery,
    ) -> Result<PaymentBatchPage> {
        let c = db.get().await.map_err(Error::from)?;
        self.page_payment_batches_on(&**c, s, company, q).await
    }

    pub(crate) async fn page_payment_batches_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        q: &PaymentBatchPageQuery,
    ) -> Result<PaymentBatchPage> {
        crate::agent_operations::authorize_on(c, s, company, VIEW).await?;
        bstore::page_batches(c, &self.formats, s.tenant(), company, q).await
    }
}
