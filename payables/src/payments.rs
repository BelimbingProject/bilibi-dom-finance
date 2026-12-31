//! Bilimbi.Finance.Payables payment requests, decisions and owned reversals.
use crate::*;
use crate::{
    settings::{account, optional, string},
    store::Table,
};
use bilibi_database::Db;
use bilibi_finance_ledger::{
    AccountType, Approval, EntryOwner, NewEntry, PostOptions, Preparer, Reversal,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Serialize)]
pub struct AllocationInput {
    pub document_id: i64,
    pub amount: Money,
}
#[derive(Clone, Debug, Serialize)]
pub struct Allocation {
    pub line_number: i32,
    pub document_id: i64,
    pub amount: Money,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub functional_booking_amount: Option<Money>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub functional_settlement_amount: Option<Money>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realized_fx_gain_loss: Option<Money>,
}
#[derive(Clone, Debug)]
pub struct NewPayment {
    pub payment_date: Date,
    pub vendor_id: Option<i64>,
    pub supplier_key: Option<String>,
    pub paid_from_account_id: i64,
    /// Optional settlement exchange rate (`1 payment_currency = rate book`).
    /// When omitted on foreign-currency payments, resolved from Ledger's `spot`
    /// rate on or before `payment_date`.
    pub exchange_rate: Option<Decimal>,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub allocations: Vec<AllocationInput>,
    /// Paid already, outside a bank payment file (cheque, cash, online
    /// banking, a direct expense): its payment never joins a payment batch.
    pub already_paid: bool,
}
#[derive(Clone, Debug, Serialize)]
pub struct PaymentRequest {
    pub id: i64,
    pub vendor_id: Option<i64>,
    pub request_number: i64,
    #[serde(serialize_with = "as_text")]
    pub payment_date: Date,
    pub party_key: String,
    pub party_name: String,
    pub party_code: String,
    pub paid_from_account_id: i64,
    pub amount: Money,
    pub currency_code: String,
    pub book_currency_code: String,
    #[serde(serialize_with = "bilibi_finance_ledger::as_decimal_text")]
    pub exchange_rate: Decimal,
    pub functional_amount: Money,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub allocations: Vec<Allocation>,
    pub already_paid: bool,
    pub needs_paid_review: bool,
    pub bank_review_resolved: bool,
    pub submitted_by_user_id: i64,
    pub submitted_by_impersonator_id: Option<i64>,
    pub submitted_at: String,
    pub status: String,
    pub decision: Option<PaymentDecision>,
}
#[derive(Clone, Debug, Serialize)]
pub struct PaymentDecision {
    pub event: String,
    pub reason: Option<String>,
    pub payment_id: Option<i64>,
    pub actor_user_id: i64,
    pub actor_impersonator_id: Option<i64>,
    pub occurred_at: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct Payment {
    pub id: i64,
    /// The request that posted this payment or, for a reversal, its original.
    pub request_id: i64,
    pub vendor_id: Option<i64>,
    pub payment_number: i64,
    #[serde(serialize_with = "as_text")]
    pub payment_date: Date,
    pub party_key: String,
    pub party_name: String,
    pub party_code: String,
    pub paid_from_account_id: i64,
    pub amount: Money,
    pub currency_code: String,
    pub book_currency_code: String,
    #[serde(serialize_with = "bilibi_finance_ledger::as_decimal_text")]
    pub exchange_rate: Decimal,
    pub functional_amount: Money,
    pub realized_fx_gain_loss: Money,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub reverses_payment_id: Option<i64>,
    pub reversed_by_payment_id: Option<i64>,
    pub entry_id: i64,
    pub entry_number: i64,
    pub posted_by_user_id: i64,
    pub posted_by_impersonator_id: Option<i64>,
    pub posted_at: String,
    pub allocations: Vec<Allocation>,
}
/// Oldest first by request number, `after` being the last number seen. With
/// `newest_first` the order is reversed and `after` is the last (lowest)
/// number seen, so the next page holds the lower ones; no `after` starts at
/// the newest.
#[derive(Clone, Debug, Default)]
pub struct PaymentRequestQuery {
    pub status: Option<String>,
    pub after: Option<i64>,
    pub limit: Option<i64>,
    pub newest_first: bool,
}
/// Oldest first by `(payment_date, id)`, `after` being the last pair seen.
/// With `newest_first` the order is reversed and `after` is the last (lowest)
/// pair seen; no `after` starts at the newest.
#[derive(Clone, Debug, Default)]
pub struct PaymentQuery {
    pub party_key: Option<String>,
    pub document_id: Option<i64>,
    pub from: Option<Date>,
    pub to: Option<Date>,
    pub after: Option<(Date, i64)>,
    pub limit: Option<i64>,
    pub newest_first: bool,
}
/// One page of payment requests, newest first, by page number and size.
#[derive(Clone, Debug)]
pub struct PaymentRequestPageQuery {
    pub status: Option<String>,
    /// Case-insensitive literal search in the supplier's name and code, the
    /// reference and the request number (up to 255 characters).
    pub search: String,
    pub page: i64,
    pub page_size: i64,
}
impl Default for PaymentRequestPageQuery {
    fn default() -> Self {
        Self {
            status: None,
            search: String::new(),
            page: 1,
            page_size: 25,
        }
    }
}
/// One request the list's status and search match, with what a selection of
/// it adds up to.
#[derive(Clone, Debug)]
pub struct PaymentRequestMatch {
    pub id: i64,
    pub amount: Money,
    pub currency_code: String,
}
#[derive(Clone, Debug)]
pub struct PaymentRequestPage {
    pub requests: Vec<PaymentRequest>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
}

/// The requests a status (`$3`) and search (`$4`) match, so a page of the
/// list, its total and a selection of every match cannot disagree.
const MATCHING: &str = "FROM finance_payables_payment_requests r LEFT JOIN finance_payables_payment_request_events e ON e.tenant_id=r.tenant_id AND e.company_id=r.company_id AND e.request_id=r.id WHERE r.tenant_id=$1 AND r.company_id=$2 AND ($3::text IS NULL OR COALESCE(e.event,'submitted')=$3) AND (strpos(lower(r.party_name),lower($4))>0 OR EXISTS(SELECT 1 FROM finance_payables_payment_request_allocations a JOIN finance_payables_documents d ON d.tenant_id=a.tenant_id AND d.company_id=a.company_id AND d.id=a.document_id WHERE a.tenant_id=r.tenant_id AND a.company_id=r.company_id AND a.request_id=r.id AND strpos(lower(d.party_code),lower($4))>0) OR strpos(lower(COALESCE(r.reference,'')),lower($4))>0 OR strpos(r.request_number::text,$4)>0)";

fn searchable(q: &PaymentRequestPageQuery) -> Result<&str> {
    if q.search.chars().count() > 255 || !valid_status(&q.status) {
        return Err(PayablesError::InvalidOption);
    }
    Ok(q.search.trim())
}

fn limit(value: Option<i64>) -> Result<i64> {
    let n = value.unwrap_or(100);
    if !(1..=500).contains(&n) {
        return Err(PayablesError::InvalidOption);
    }
    Ok(n)
}
impl Payables {
    pub fn payment_request_statuses() -> &'static [&'static str] {
        &["submitted", "posted", "rejected"]
    }
    pub async fn submit_payment(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        input: &NewPayment,
    ) -> Result<PaymentRequest> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                SUBMIT_PAYMENTS,
                "finance.payables.submit_payment",
            )
            .await?;
        let result = self.submit_payment_on(&mut tx, s, company, input).await?;
        tx.commit().await?;
        Ok(result)
    }
    pub(super) async fn submit_payment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &NewPayment,
    ) -> Result<PaymentRequest> {
        join(tx, s, company, SUBMIT_PAYMENTS).await?;
        let (mut value, plan) = self
            .validate_payment(tx.sql(), s, company, input, false)
            .await?;
        currency::mark_used_on(
            &self.ledger,
            tx,
            s,
            &plan.book_currency_code,
            &plan.currency_code,
            "currency_code",
        )
        .await?;
        value["already_paid"] = json!(input.already_paid);
        value["needs_paid_review"] = json!(false);
        value["bank_review_resolved"] = json!(false);
        value["legacy_paid_review"] = json!(false);
        value["submitted_by_user_id"] = json!(s.user());
        value["submitted_by_impersonator_id"] = json!(s.impersonator().map(|p| p.user()));
        let allocations = input.allocations.clone();
        let tenant = s.tenant();
        let id=tx.mutate(move |sql| Box::pin(async move {
            let (row,change)=store::insert(sql,Table::Requests,value).await?;
            let id=row["id"].as_i64().ok_or(Error::Invalid)?;
            let mut changes=vec![change];
            for (i,a) in allocations.iter().enumerate() {
                let (_,change)=store::insert(sql,Table::RequestAllocations,json!({"tenant_id":tenant,"company_id":company,"request_id":id,"line_number":i+1,"document_id":a.document_id,"amount":a.amount})).await?;
                changes.push(change);
            }
            Ok((id,changes))
        })).await?;
        let result = request(tx.sql(), tenant, company, id).await?;
        Ok(result)
    }
    pub async fn set_payment_already_paid(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        id: i64,
        already_paid: bool,
    ) -> Result<PaymentRequest> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.set_payment_already_paid",
            )
            .await?;
        let result = self
            .set_payment_already_paid_on(&mut tx, s, company, id, already_paid)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
    pub(super) async fn prepare_set_payment_already_paid(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        id: i64,
        already_paid: bool,
    ) -> Result<PaymentRequest> {
        let r = request(c, s.tenant(), company, id).await?;
        if r.status == "rejected" || r.bank_review_resolved {
            return Err(PayablesError::PaymentRequestDecided);
        }
        if let Some(payment_id) = r.decision.as_ref().and_then(|d| d.payment_id) {
            let p = payment(c, s.tenant(), company, payment_id).await?;
            if p.reversed_by_payment_id.is_some() {
                return Err(PayablesError::AlreadyReversed);
            }
            if already_paid || r.already_paid || r.needs_paid_review {
                crate::payment_batch_store::ensure_payment_reversible(
                    c,
                    s.tenant(),
                    company,
                    payment_id,
                )
                .await?;
            }
        }
        Ok(r)
    }
    pub(super) async fn set_payment_already_paid_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        id: i64,
        already_paid: bool,
    ) -> Result<PaymentRequest> {
        join(tx, s, company, POST_PAYMENTS).await?;
        let current = self
            .prepare_set_payment_already_paid(tx.sql(), s, company, id, already_paid)
            .await?;
        if current.already_paid == already_paid && !current.needs_paid_review {
            return Ok(current);
        }
        let tenant = s.tenant();
        tx.mutate(move |sql| {
            Box::pin(async move {
                let before = store::raw(sql, Table::Requests, tenant, company, id).await?;
                sql.execute(
                    "UPDATE finance_payables_payment_requests SET already_paid=$4, needs_paid_review=false, legacy_paid_review=false \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                    &[&tenant, &company, &id, &already_paid],
                )
                .await?;
                let after = store::raw(sql, Table::Requests, tenant, company, id).await?;
                Ok((
                    (),
                    vec![store::update_change(Table::Requests, id, before, after)],
                ))
            })
        })
        .await?;
        request(tx.sql(), tenant, company, id).await
    }
    pub async fn approve_payment(
        &self,
        db: &mut bilibi_database::Db,
        s: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Payment> {
        self.approve_payment_with_override(db, s, company, id, None)
            .await
    }
    pub async fn approve_payment_with_override(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        id: i64,
        override_reason: Option<String>,
    ) -> Result<Payment> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.approve_payment",
            )
            .await?;
        let result = self
            .approve_payment_on(&mut tx, s, company, id, override_reason)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
    pub(super) async fn approve_payment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        id: i64,
        override_reason: Option<String>,
    ) -> Result<Payment> {
        join(tx, s, company, POST_PAYMENTS).await?;
        let r = request(tx.sql(), s.tenant(), company, id).await?;
        if r.status != "submitted" {
            return Err(PayablesError::PaymentRequestDecided);
        }
        let release = approval(&self.ledger, tx.sql(), s, company, &r, override_reason).await?;
        self.ledger.check_approval(tx, s, company, &release).await?;
        let input = requested(&r);
        let (mut value, plan) = self
            .validate_payment(tx.sql(), s, company, &input, true)
            .await?;
        // Reserve only the record ID; the database assigns the payment number.
        let payment_id: i64 = tx
            .sql()
            .query_one(
                "SELECT nextval(pg_get_serial_sequence('finance_payables_payments','id'))",
                &[],
            )
            .await?
            .get(0);
        let (new, mut options) = posting(&input, &value, &plan)?;
        options.owner = Some(owner(payment_id));
        let entry = self
            .ledger
            .post_entry_in(tx, s, company, &new, &options)
            .await?;
        value["realized_fx_gain_loss"] = json!(plan.total_realized_fx);
        value["entry_id"] = json!(entry.id);
        value["entry_number"] = json!(entry.entry_number);
        value["posted_by_user_id"] = json!(s.user());
        value["posted_by_impersonator_id"] = json!(s.impersonator().map(|p| p.user()));
        insert_payment(tx, s, company, payment_id, value, plan.allocations).await?;
        decide(tx, s, company, id, "posted", None, Some(payment_id)).await?;
        payment(tx.sql(), s.tenant(), company, payment_id).await
    }
    pub async fn reject_payment(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        id: i64,
        reason: &str,
    ) -> Result<PaymentRequest> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.reject_payment",
            )
            .await?;
        let result = self
            .reject_payment_on(&mut tx, s, company, id, reason)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
    pub(super) async fn reject_payment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        id: i64,
        reason: &str,
    ) -> Result<PaymentRequest> {
        join(tx, s, company, POST_PAYMENTS).await?;
        let r = request(tx.sql(), s.tenant(), company, id).await?;
        if r.status != "submitted" {
            return Err(PayablesError::PaymentRequestDecided);
        }
        let reason = string(reason, "reason", 500, true)?;
        decide(tx, s, company, id, "rejected", reason, None).await?;
        let result = request(tx.sql(), s.tenant(), company, id).await?;
        Ok(result)
    }
    pub async fn reverse_payment(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        id: i64,
        date: Date,
        description: Option<String>,
    ) -> Result<Payment> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.reverse_payment",
            )
            .await?;
        let result = self
            .reverse_payment_on(&mut tx, s, company, id, date, description)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
    pub(super) async fn prepare_payment_reversal(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        id: i64,
        date: Date,
        description: Option<String>,
    ) -> Result<(Payment, Reversal)> {
        let p = payment(c, s.tenant(), company, id).await?;
        if p.reverses_payment_id.is_some() {
            return Err(PayablesError::ReversalNotReversible);
        }
        if p.reversed_by_payment_id.is_some() {
            return Err(PayablesError::AlreadyReversed);
        }
        crate::payment_batch_store::ensure_payment_reversible(c, s.tenant(), company, id).await?;
        if date < p.payment_date {
            return Err(invalid(
                "payment_date",
                "cannot be before the reversed payment's date",
            ));
        }
        let description = optional(&description, "description", 500)?
            .unwrap_or_else(|| format!("Reversal of payment {}", p.payment_number));
        Ok((
            p,
            Reversal {
                entry_date: date,
                description,
                reference: None,
            },
        ))
    }
    pub(super) async fn reverse_payment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        id: i64,
        date: Date,
        description: Option<String>,
    ) -> Result<Payment> {
        join(tx, s, company, POST_PAYMENTS).await?;
        let (p, reversal) = self
            .prepare_payment_reversal(tx.sql(), s, company, id, date, description)
            .await?;
        let description = reversal.description.clone();
        let entry = self
            .ledger
            .reverse_owned_entry(tx, s, company, p.entry_id, &owner(id), &reversal)
            .await?;
        let payment_id = tx
            .sql()
            .query_one(
                "SELECT nextval(pg_get_serial_sequence('finance_payables_payments','id'))",
                &[],
            )
            .await?
            .get(0);
        insert_payment(tx,s,company,payment_id,json!({"tenant_id":s.tenant(),"company_id":company,"payment_date":date.to_string(),"party_key":p.party_key,"party_name":p.party_name,"paid_from_account_id":p.paid_from_account_id,"amount":p.amount,"currency_code":p.currency_code,"book_currency_code":p.book_currency_code,"exchange_rate":p.exchange_rate.normalize().to_string(),"functional_amount":p.functional_amount,"realized_fx_gain_loss":-p.realized_fx_gain_loss,"reference":p.reference,"description":description,"reverses_payment_id":id,"entry_id":entry.id,"entry_number":entry.entry_number,"posted_by_user_id":s.user(),"posted_by_impersonator_id":s.impersonator().map(|p|p.user())}),vec![]).await?;
        payment(tx.sql(), s.tenant(), company, payment_id).await
    }
    pub(super) async fn validate_payment(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &NewPayment,
        decided_request: bool,
    ) -> Result<(Value, fx_posting::PaymentPlan)> {
        let book = self.ledger.get_book_on(c, s, company).await?;
        let accounts = self.ledger.list_accounts_on(c, s, company).await?;
        account(
            &accounts,
            input.paid_from_account_id,
            "paid_from_account_id",
            &[AccountType::Asset, AccountType::Liability],
        )?;
        let first = input
            .allocations
            .first()
            .ok_or_else(|| invalid("allocations", "needs at least one allocation"))?;
        let first_bill = store::document_record(c, s.tenant(), company, first.document_id)
            .await?
            .ok_or_else(|| invalid("allocations", "is not a document of this company"))?;
        let key = first_bill.party.key.clone();
        let pay_currency = first_bill.currency_code.clone();
        let txn_units = book.units_of(c, &pay_currency).await?;
        let currency_spec = bilibi_finance_ledger::TransactionCurrency {
            code: pay_currency.clone(),
            minor_units: txn_units,
            is_foreign: pay_currency != book.currency_code,
        };
        let exchange_rate = currency::resolve_exchange_rate_on(
            &self.ledger,
            c,
            s,
            company,
            &book,
            &currency_spec.code,
            input.exchange_rate,
            input.payment_date,
        )
        .await?;
        let owner = vendors::of_key(c, s.tenant(), company, &key).await?;
        if let Some(vendor) = input.vendor_id {
            self.vendor_read_on(c, s, company, vendor).await?;
            if owner != Some(vendor) {
                return Err(invalid(
                    "vendor_id",
                    "does not match the allocated bill's supplier",
                ));
            }
        } else if input.supplier_key.as_deref() != Some(key.as_str()) {
            return Err(invalid(
                "vendor_id",
                "is required; a bill group that belongs to no vendor may instead name its supplier_key",
            ));
        }
        if input.vendor_id.is_none() && !decided_request && owner.is_some() {
            return Err(invalid(
                "vendor_id",
                "is required for a linked vendor's bills",
            ));
        }
        if input.supplier_key.as_ref().is_some_and(|k| k != &key) {
            return Err(invalid(
                "supplier_key",
                "does not match the allocated bills",
            ));
        }
        let reference = optional(&input.reference, "reference", 100)?;
        let description = optional(&input.description, "description", 500)?;
        if input.allocations.is_empty() {
            return Err(invalid("allocations", "needs at least one allocation"));
        }
        if input.allocations.len() > 500 {
            return Err(invalid("allocations", "should have at most 500 item(s)"));
        }
        let mut seen = BTreeSet::new();
        let mut items = Vec::with_capacity(input.allocations.len());
        let mut total = Money::ZERO;
        let mut latest: Option<(Date, i64, String)> = None;
        for (i, a) in input.allocations.iter().enumerate() {
            let checked: Result<(Document, Money, Money, Money)> = async {
                if !seen.insert(a.document_id) {
                    return Err(invalid("document_id", "is allocated twice"));
                }
                let b = store::document(c, s.tenant(), company, a.document_id)
                    .await?
                    .ok_or_else(|| invalid("document_id", "is not a document of this company"))?;
                if b.document_type != "bill" || b.status != "posted" {
                    return Err(invalid("document_id", "is not a posted bill"));
                }
                orders::check_settlement_supplier(c, s.tenant(), company, b.id, "document_id")
                    .await?;
                if b.party.key != key {
                    return Err(invalid(
                        "document_id",
                        "has another supplier key; pay each supplier key separately",
                    ));
                }
                if b.currency_code != pay_currency {
                    return Err(invalid(
                        "document_id",
                        "has another currency; pay each currency separately",
                    ));
                }
                crate::opening::settlement_date(
                    c,
                    s.tenant(),
                    company,
                    b.id,
                    input.payment_date,
                    "document_id",
                )
                .await?;
                if b.document_date > input.payment_date {
                    return Err(invalid("document_id", "is dated after the payment"));
                }
                let amount = Money::new(a.amount.amount(), txn_units)
                    .map_err(|e| invalid("amount", e.to_string()))?;
                if !amount.is_positive() {
                    return Err(invalid("amount", "must be greater than 0"));
                }
                let (txn_rem, func_rem) =
                    crate::settlements::lowest(c, s.tenant(), company, b.id, input.payment_date)
                        .await?;
                if amount > txn_rem {
                    return Err(invalid("amount", "exceeds what is owed on the bill"));
                }
                Ok((b, amount, txn_rem, func_rem))
            }
            .await;
            let (b, amount, txn_rem, func_rem) = checked.map_err(|e| match e {
                PayablesError::Invalid(mut es) => {
                    for e in &mut es {
                        e.line = Some(i + 1);
                    }
                    PayablesError::Invalid(es)
                }
                e => e,
            })?;
            // Use the account frozen at posting, even after a supplier or
            // company default changes. This is a payment field, not a line error.
            if b.payable_account_id == Some(input.paid_from_account_id) {
                return Err(invalid(
                    "paid_from_account_id",
                    if decided_request {
                        "Reject this request because it pays a bill from its own payable account."
                    } else {
                        "Choose a bank, cash, card or clearing account instead of the bill's payable account."
                    },
                ));
            }
            total = total + amount;
            if latest
                .as_ref()
                .is_none_or(|(date, id, _)| (b.document_date, b.id) > (*date, *id))
            {
                latest = Some((b.document_date, b.id, b.party.name.clone()));
            }
            items.push((b, amount, txn_rem, func_rem));
        }
        let total =
            Money::new(total.amount(), txn_units).map_err(|e| invalid("amount", e.to_string()))?;
        let settings = store::settings(c, s.tenant(), company)
            .await?
            .map(|(_, st)| st);
        let plan = fx_posting::plan_payment(
            &pay_currency,
            &book.currency_code,
            book.minor_units,
            exchange_rate,
            total,
            &items,
            settings.as_ref(),
            &accounts,
        )?;
        let name = latest.ok_or(PayablesError::InvalidOption)?.2;
        Ok((
            json!({"tenant_id":s.tenant(),"company_id":company,"payment_date":input.payment_date.to_string(),"party_key":key,"party_name":name,"paid_from_account_id":input.paid_from_account_id,"amount":total,"currency_code":pay_currency,"book_currency_code":book.currency_code,"exchange_rate":exchange_rate.normalize().to_string(),"functional_amount":plan.total_functional,"reference":reference,"description":description}),
            plan,
        ))
    }
    pub async fn get_payment_request(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        id: i64,
    ) -> Result<PaymentRequest> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        request(&**c, s.tenant(), company, id).await
    }
    /// Whether the caller must leave this waiting request to someone else:
    /// they requested it or recorded a bill it pays (or approved one, where
    /// the company takes three people), or acted for whoever did, and the
    /// company requires separation of duties. It is the ledger's own
    /// decision, read without recording anything, so a page offers Approve only to someone whose
    /// approval the ledger would take. False for a decided request.
    pub async fn payment_awaits_someone_else(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        id: i64,
    ) -> Result<bool> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        let r = request(&**c, s.tenant(), company, id).await?;
        if r.status != "submitted" {
            return Ok(false);
        }
        let release = approval(&self.ledger, &**c, s, company, &r, None).await?;
        match self
            .ledger
            .preview_approval_on(&**c, s, company, &release)
            .await
        {
            Err(bilibi_finance_ledger::LedgerError::SamePerson) => Ok(true),
            Err(e) => Err(e.into()),
            Ok(_) => Ok(false),
        }
    }
    /// Whether the company takes three people to pay a bill, so whoever
    /// approved it cannot release its payment either.
    pub async fn payment_takes_three(&self, db: &Db, s: &Scope, company: i64) -> Result<bool> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        Ok(self.ledger.three_people_on(&**c, s, company).await?)
    }
    /// The account the company's latest payment request was paid from, for a
    /// new request to start on (`finance.payables.view`).
    pub async fn last_paid_from(&self, db: &Db, s: &Scope, company: i64) -> Result<Option<i64>> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        Ok(c
            .query_opt(
                "SELECT paid_from_account_id FROM finance_payables_payment_requests WHERE tenant_id=$1 AND company_id=$2 ORDER BY id DESC LIMIT 1",
                &[&s.tenant(), &company],
            )
            .await?
            .map(|row| row.get(0)))
    }
    pub async fn get_payment(&self, db: &Db, s: &Scope, company: i64, id: i64) -> Result<Payment> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        payment(&**c, s.tenant(), company, id).await
    }
    pub async fn list_payment_requests(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        q: &PaymentRequestQuery,
    ) -> Result<Vec<PaymentRequest>> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        let n = limit(q.limit)?;
        if q.after.is_some_and(|a| a < 0) || !valid_status(&q.status) {
            return Err(PayablesError::InvalidOption);
        }
        let (cmp, order) = if q.newest_first {
            ("<", "DESC")
        } else {
            (">", "")
        };
        let rows=c.query(&format!("SELECT r.id FROM finance_payables_payment_requests r LEFT JOIN finance_payables_payment_request_events e ON e.tenant_id=r.tenant_id AND e.company_id=r.company_id AND e.request_id=r.id WHERE r.tenant_id=$1 AND r.company_id=$2 AND ($3::text IS NULL OR COALESCE(e.event,'submitted')=$3) AND ($4::bigint IS NULL OR r.request_number{cmp}$4) ORDER BY r.request_number {order} LIMIT $5"),&[&s.tenant(),&company,&q.status,&q.after,&n]).await?;
        let mut result = Vec::new();
        for row in rows {
            result.push(request(&**c, s.tenant(), company, row.get(0)).await?);
        }
        Ok(result)
    }
    pub async fn page_payment_requests(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        q: &PaymentRequestPageQuery,
    ) -> Result<PaymentRequestPage> {
        let c = db.get().await.map_err(Error::from)?;
        self.page_payment_requests_on(&**c, s, company, q).await
    }

    /// Authorized payment-request page on the caller's connection.
    pub async fn page_payment_requests_on(
        &self,
        c: &(impl tokio_postgres::GenericClient + Sync),
        s: &Scope,
        company: i64,
        q: &PaymentRequestPageQuery,
    ) -> Result<PaymentRequestPage> {
        authorize(c, s, company, VIEW).await?;
        if q.page < 1 || ![25, 50, 100].contains(&q.page_size) {
            return Err(PayablesError::InvalidOption);
        }
        let search = searchable(q)?;
        let total: i64 = c
            .query_one(
                &format!("SELECT count(*) {MATCHING}"),
                &[&s.tenant(), &company, &q.status, &search],
            )
            .await?
            .get(0);
        let page = q.page.min(((total + q.page_size - 1) / q.page_size).max(1));
        let offset = (page - 1) * q.page_size;
        let rows = c
            .query(
                &format!(
                    "SELECT r.id {MATCHING} ORDER BY r.request_number DESC LIMIT $5 OFFSET $6"
                ),
                &[
                    &s.tenant(),
                    &company,
                    &q.status,
                    &search,
                    &q.page_size,
                    &offset,
                ],
            )
            .await?;
        let mut requests = Vec::new();
        for row in rows {
            requests.push(request(c, s.tenant(), company, row.get(0)).await?);
        }
        Ok(PaymentRequestPage {
            requests,
            total,
            page,
            page_size: q.page_size,
        })
    }
    /// Every request the list's status and search match, newest first and
    /// without a limit: what "select all matching" selects. The query's page
    /// and size are ignored.
    pub async fn matching_payment_requests(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        q: &PaymentRequestPageQuery,
    ) -> Result<Vec<PaymentRequestMatch>> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        let search = searchable(q)?;
        c.query(
            &format!(
                "SELECT r.id,r.amount,r.currency_code {MATCHING} ORDER BY r.request_number DESC"
            ),
            &[&s.tenant(), &company, &q.status, &search],
        )
        .await?
        .into_iter()
        .map(|row| {
            Ok(PaymentRequestMatch {
                id: row.get(0),
                amount: store::money(row.get(1))?,
                currency_code: row.get(2),
            })
        })
        .collect()
    }
    pub async fn list_payments(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        q: &PaymentQuery,
    ) -> Result<Vec<Payment>> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        let n = limit(q.limit)?;
        if q.from.zip(q.to).is_some_and(|(f, t)| f > t) || q.after.is_some_and(|(_, id)| id <= 0) {
            return Err(PayablesError::InvalidOption);
        }
        let (cmp, order) = if q.newest_first {
            ("<", "DESC")
        } else {
            (">", "")
        };
        let from = q.from.map(|d| d.to_string());
        let to = q.to.map(|d| d.to_string());
        let after = q.after.map(|(d, _)| d.to_string());
        let after_id = q.after.map(|(_, id)| id);
        let rows=c.query(&format!("SELECT p.id FROM finance_payables_payments p WHERE p.tenant_id=$1 AND p.company_id=$2 AND ($3::text IS NULL OR p.party_key=$3) AND ($4::bigint IS NULL OR EXISTS (SELECT 1 FROM finance_payables_payment_allocations a WHERE a.tenant_id=p.tenant_id AND a.company_id=p.company_id AND a.document_id=$4 AND a.payment_id=COALESCE(p.reverses_payment_id,p.id))) AND ($5::text IS NULL OR p.payment_date >= $5::text::date) AND ($6::text IS NULL OR p.payment_date <= $6::text::date) AND ($7::text IS NULL OR (p.payment_date,p.id){cmp}($7::text::date,$8)) ORDER BY p.payment_date {order},p.id {order} LIMIT $9"),&[&s.tenant(),&company,&q.party_key,&q.document_id,&from,&to,&after,&after_id,&n]).await?;
        let mut result = Vec::new();
        for row in rows {
            result.push(payment(&**c, s.tenant(), company, row.get(0)).await?);
        }
        Ok(result)
    }
}
fn valid_status(status: &Option<String>) -> bool {
    status
        .as_ref()
        .is_none_or(|v| Payables::payment_request_statuses().contains(&v.as_str()))
}
/// What releasing `r` approves. A payment takes at least two people: besides
/// whoever requested it, whoever recorded a bill it pays prepared the money
/// leaving. Where the company takes three, so did whoever approved the bill or
/// its match exception.
pub(super) async fn approval(
    ledger: &Ledger,
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    r: &PaymentRequest,
    override_reason: Option<String>,
) -> Result<Approval> {
    let tenant = s.tenant();
    let three = ledger.three_people_on(c, s, company).await?;
    let bills: Vec<i64> = r.allocations.iter().map(|a| a.document_id).collect();
    let billed = c
        .query(
            "SELECT created_by_user_id, created_by_impersonator_id FROM finance_payables_documents WHERE tenant_id=$1 AND company_id=$2 AND id=ANY($3) \
             UNION SELECT approved_by_user_id, approved_by_impersonator_id FROM finance_payables_documents WHERE tenant_id=$1 AND company_id=$2 AND id=ANY($3) AND approved_by_user_id IS NOT NULL AND $4 \
             UNION SELECT actor_user_id, actor_impersonator_id FROM finance_payables_match_events WHERE tenant_id=$1 AND company_id=$2 AND document_id=ANY($3) AND event='exception_approved' AND $4",
            &[&tenant, &company, &bills, &three],
        )
        .await?;
    let requester = Preparer {
        user_id: r.submitted_by_user_id,
        impersonator_id: r.submitted_by_impersonator_id,
    };
    let prepared_by = std::iter::once(requester)
        .chain(billed.iter().map(|row| Preparer {
            user_id: row.get(0),
            impersonator_id: row.get(1),
        }))
        .collect();
    Ok(Approval {
        source: MODULE.into(),
        action: "payment_approval".into(),
        subject_type: "payment_request".into(),
        subject_id: r.id,
        subject: format!(
            "Payment request {} to {}, {} {}",
            r.request_number, r.party_name, r.amount, r.currency_code
        )
        .chars()
        .take(200)
        .collect(),
        prepared_by,
        override_reason,
    })
}
pub(super) fn requested(r: &PaymentRequest) -> NewPayment {
    NewPayment {
        payment_date: r.payment_date,
        vendor_id: r.vendor_id,
        supplier_key: Some(r.party_key.clone()),
        paid_from_account_id: r.paid_from_account_id,
        exchange_rate: Some(r.exchange_rate),
        reference: r.reference.clone(),
        description: r.description.clone(),
        allocations: r
            .allocations
            .iter()
            .map(|a| AllocationInput {
                document_id: a.document_id,
                amount: a.amount,
            })
            .collect(),
        already_paid: r.already_paid,
    }
}
pub(super) fn posting(
    input: &NewPayment,
    value: &Value,
    plan: &fx_posting::PaymentPlan,
) -> Result<(NewEntry, PostOptions)> {
    let name = value["party_name"]
        .as_str()
        .ok_or(PayablesError::InvalidOption)?;
    Ok(fx_posting::payment_entry(
        input.payment_date,
        input.paid_from_account_id,
        name,
        input.reference.clone(),
        input.description.clone(),
        plan,
    ))
}
pub(super) fn owner(id: i64) -> EntryOwner {
    EntryOwner {
        module: MODULE.into(),
        record: format!("payment:{id}"),
    }
}
async fn insert_payment(
    tx: &mut MutationTransaction<'_>,
    s: &Scope,
    company: i64,
    id: i64,
    mut value: Value,
    allocations: Vec<fx_posting::PlannedAllocation>,
) -> Result<()> {
    let tenant = s.tenant();
    value["id"] = json!(id);
    tx.mutate(move |sql|Box::pin(async move {
        // The reserved ID links the original entry and payment atomically.
        let row=sql.query_one("INSERT INTO finance_payables_payments SELECT (jsonb_populate_record(NULL::finance_payables_payments,$1)).* RETURNING to_jsonb(finance_payables_payments)",&[&value]).await?;
        let row:Value=row.get(0);
        let mut changes=vec![bilibi_database::Change {kind:"finance.payables.payment".into(),id,old:Value::Null,new:row}];
        for (i,a) in allocations.iter().enumerate() {let (_,change)=store::insert(sql,Table::Allocations,json!({"tenant_id":tenant,"company_id":company,"payment_id":id,"line_number":i+1,"document_id":a.document_id,"amount":a.txn_amount,"functional_booking_amount":a.functional_booking_amount,"functional_settlement_amount":a.functional_settlement_amount,"realized_fx_gain_loss":a.realized_fx_gain_loss})).await?;changes.push(change);}
        Ok(((),changes))
    })).await?;
    Ok(())
}
async fn decide(
    tx: &mut MutationTransaction<'_>,
    s: &Scope,
    company: i64,
    id: i64,
    event: &str,
    reason: Option<String>,
    payment_id: Option<i64>,
) -> Result<()> {
    let value = json!({"tenant_id":s.tenant(),"company_id":company,"request_id":id,"event":event,"reason":reason,"payment_id":payment_id,"actor_user_id":s.user(),"actor_impersonator_id":s.impersonator().map(|p|p.user())});
    tx.mutate(move |sql| {
        Box::pin(async move {
            let (_, change) = store::insert(sql, Table::RequestEvents, value).await?;
            Ok(((), vec![change]))
        })
    })
    .await?;
    Ok(())
}
async fn allocations(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
    requests: bool,
) -> Result<Vec<Allocation>> {
    if requests {
        let rows=c.query("SELECT line_number,document_id,amount FROM finance_payables_payment_request_allocations WHERE tenant_id=$1 AND company_id=$2 AND request_id=$3 ORDER BY line_number",&[&tenant,&company,&id]).await?;
        rows.iter()
            .map(|r| {
                Ok(Allocation {
                    line_number: r.get(0),
                    document_id: r.get(1),
                    amount: store::money(r.get(2))?,
                    functional_booking_amount: None,
                    functional_settlement_amount: None,
                    realized_fx_gain_loss: None,
                })
            })
            .collect()
    } else {
        let rows=c.query("SELECT line_number,document_id,amount,functional_booking_amount,functional_settlement_amount,realized_fx_gain_loss FROM finance_payables_payment_allocations WHERE tenant_id=$1 AND company_id=$2 AND payment_id=$3 ORDER BY line_number",&[&tenant,&company,&id]).await?;
        rows.iter()
            .map(|r| {
                Ok(Allocation {
                    line_number: r.get(0),
                    document_id: r.get(1),
                    amount: store::money(r.get(2))?,
                    functional_booking_amount: Some(store::money(r.get(3))?),
                    functional_settlement_amount: Some(store::money(r.get(4))?),
                    realized_fx_gain_loss: Some(store::money(r.get(5))?),
                })
            })
            .collect()
    }
}
// Codes are immutable Core facts already frozen on the allocated bills.
async fn allocation_code(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
    requests: bool,
) -> Result<String> {
    let (table, key) = if requests {
        ("finance_payables_payment_request_allocations", "request_id")
    } else {
        ("finance_payables_payment_allocations", "payment_id")
    };
    let row=c.query_opt(&format!("SELECT d.party_code FROM {table} a JOIN finance_payables_documents d ON d.tenant_id=a.tenant_id AND d.company_id=a.company_id AND d.id=a.document_id WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.{key}=$3 ORDER BY a.line_number LIMIT 1"),&[&tenant,&company,&id]).await?.ok_or(Error::Internal)?;
    Ok(row.get(0))
}
pub(crate) async fn request(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<PaymentRequest> {
    let r=c.query_opt("SELECT request_number,payment_date::text,party_key,party_name,paid_from_account_id,amount,currency_code,book_currency_code,exchange_rate,functional_amount,reference,description,submitted_by_user_id,submitted_by_impersonator_id,submitted_at::text,already_paid,needs_paid_review,bank_review_resolved FROM finance_payables_payment_requests WHERE tenant_id=$1 AND company_id=$2 AND id=$3",&[&tenant,&company,&id]).await?.ok_or(PayablesError::PaymentRequestNotFound)?;
    let decision=c.query_opt("SELECT event,reason,payment_id,actor_user_id,actor_impersonator_id,occurred_at::text FROM finance_payables_payment_request_events WHERE tenant_id=$1 AND company_id=$2 AND request_id=$3",&[&tenant,&company,&id]).await?.map(|e|PaymentDecision {event:e.get(0),reason:e.get(1),payment_id:e.get(2),actor_user_id:e.get(3),actor_impersonator_id:e.get(4),occurred_at:e.get(5)});
    Ok(PaymentRequest {
        id,
        vendor_id: vendors::of_key(c, tenant, company, &r.get::<_, String>(2)).await?,
        request_number: r.get(0),
        payment_date: r.get::<_, String>(1).parse().map_err(|_| Error::Invalid)?,
        party_key: r.get(2),
        party_name: r.get(3),
        party_code: allocation_code(c, tenant, company, id, true).await?,
        paid_from_account_id: r.get(4),
        amount: store::money(r.get(5))?,
        currency_code: r.get(6),
        book_currency_code: r.get(7),
        exchange_rate: r.get::<_, Decimal>(8).normalize(),
        functional_amount: store::money(r.get(9))?,
        reference: r.get(10),
        description: r.get(11),
        submitted_by_user_id: r.get(12),
        submitted_by_impersonator_id: r.get(13),
        submitted_at: r.get(14),
        already_paid: r.get(15),
        needs_paid_review: r.get(16),
        bank_review_resolved: r.get(17),
        status: decision.as_ref().map_or("submitted", |e| &e.event).into(),
        decision,
        allocations: allocations(c, tenant, company, id, true).await?,
    })
}
pub(crate) async fn payment(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<Payment> {
    let r = c
        .query_opt(
            "SELECT p.payment_number, p.payment_date::text, p.party_key, p.party_name,
                    p.paid_from_account_id, p.amount, p.currency_code, p.book_currency_code,
                    p.exchange_rate, p.functional_amount, p.realized_fx_gain_loss, p.reference,
                    p.description, p.reverses_payment_id, p.entry_id, p.entry_number,
                    p.posted_by_user_id, p.posted_by_impersonator_id, p.posted_at::text, e.request_id
             FROM finance_payables_payments p
             JOIN finance_payables_payment_request_events e
               ON e.tenant_id=p.tenant_id AND e.company_id=p.company_id
              AND e.payment_id=COALESCE(p.reverses_payment_id,p.id)
             WHERE p.tenant_id=$1 AND p.company_id=$2 AND p.id=$3",
            &[&tenant, &company, &id],
        )
        .await?
        .ok_or(PayablesError::PaymentNotFound)?;
    let reversed=c.query_opt("SELECT id FROM finance_payables_payments WHERE tenant_id=$1 AND company_id=$2 AND reverses_payment_id=$3",&[&tenant,&company,&id]).await?.map(|r|r.get(0));
    Ok(Payment {
        id,
        request_id: r.get(19),
        vendor_id: vendors::of_key(c, tenant, company, &r.get::<_, String>(2)).await?,
        payment_number: r.get(0),
        payment_date: r.get::<_, String>(1).parse().map_err(|_| Error::Invalid)?,
        party_key: r.get(2),
        party_name: r.get(3),
        party_code: allocation_code(
            c,
            tenant,
            company,
            r.get::<_, Option<i64>>(13).unwrap_or(id),
            false,
        )
        .await?,
        paid_from_account_id: r.get(4),
        amount: store::money(r.get(5))?,
        currency_code: r.get(6),
        book_currency_code: r.get(7),
        exchange_rate: r.get::<_, Decimal>(8).normalize(),
        functional_amount: store::money(r.get(9))?,
        realized_fx_gain_loss: store::money(r.get(10))?,
        reference: r.get(11),
        description: r.get(12),
        reverses_payment_id: r.get(13),
        entry_id: r.get(14),
        entry_number: r.get(15),
        posted_by_user_id: r.get(16),
        posted_by_impersonator_id: r.get(17),
        posted_at: r.get(18),
        reversed_by_payment_id: reversed,
        allocations: allocations(c, tenant, company, id, false).await?,
    })
}
