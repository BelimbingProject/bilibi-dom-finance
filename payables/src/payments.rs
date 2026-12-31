//! Bilimbi.Finance.Payables payment requests, decisions and owned reversals.
mod reads;
mod types;

pub(crate) use reads::{payment, request};
pub use types::{
    Allocation, AllocationInput, NewPayment, Payment, PaymentDecision, PaymentQuery,
    PaymentRequest, PaymentRequestMatch, PaymentRequestPage, PaymentRequestPageQuery,
    PaymentRequestQuery,
};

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
