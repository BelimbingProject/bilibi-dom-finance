//! Payables payment request and posted payment reads, listing and pagination.
use super::{
    approval, Allocation, Payment, PaymentDecision, PaymentQuery, PaymentRequest,
    PaymentRequestMatch, PaymentRequestPage, PaymentRequestPageQuery, PaymentRequestQuery,
};
use crate::{authorize, store, vendors, Payables, PayablesError, Result, VIEW};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;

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

fn valid_status(status: &Option<String>) -> bool {
    status
        .as_ref()
        .is_none_or(|v| Payables::payment_request_statuses().contains(&v.as_str()))
}

impl Payables {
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
