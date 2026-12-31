//! Separation of duties and approval exceptions.
use crate::{
    agent_operations, authorize, duties, join, people, separation_view, Approval,
    ApprovalException, ApprovalExceptionQuery, DutySeparation, DutySeparationChange, Ledger,
    LedgerError, Result, MANAGE_DUTY_SEPARATION, REVIEW_EXCEPTIONS, VIEW,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

impl Ledger {
    /// Decides an approval without recording its exception. The exception includes
    /// its normalized reason and separation-change basis, not just its presence.
    pub async fn preview_approval_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        approval: &Approval,
    ) -> Result<Value> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        let exception =
            duties::decide(client, scope.tenant(), company_id, people(scope), approval).await?;
        Ok(json!({
            "approval_exception": exception,
            "duty_separation": separation_view(client, scope.tenant(), company_id).await?,
        }))
    }

    /// The company's separation of duties (`finance.ledger.view`): the
    /// setting and its latest change. No recorded change means someone else
    /// must approve. An authorized opener may allow self-approval.
    pub async fn get_duty_separation(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<DutySeparation> {
        let client = db.get().await.map_err(Error::from)?;
        self.get_duty_separation_on(&**client, scope, company_id)
            .await
    }

    /// Authorized duty separation read on the caller's connection.
    pub async fn get_duty_separation_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<DutySeparation> {
        authorize(client, scope, company_id, VIEW).await?;
        separation_view(client, scope.tenant(), company_id).await
    }

    /// Turns the company's separation of duties on or off
    /// (`finance.ledger.duty-separation.manage`); turning it off needs a
    /// `reason` (`reason is required to turn separation off`). The change is
    /// appended with the actor, any impersonator and the database's time; a
    /// call that changes nothing records nothing. While separation is off, an
    /// approval by the person who prepared the record is allowed and listed
    /// in the approval exceptions with this change's reason. The latest change
    /// comes back only to a person with `finance.ledger.view` in the company.
    pub async fn set_duty_separation(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        required: bool,
        reason: Option<&str>,
    ) -> Result<DutySeparation> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_DUTY_SEPARATION],
                "finance.ledger.set_duty_separation",
            )
            .await?;
        let (view, wrote) =
            Self::set_duty_separation_on(&mut tx, scope, company_id, Some(required), None, reason)
                .await?;
        if wrote {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(view)
    }

    /// Requires separation of duties with `people` to a payment
    /// (`finance.ledger.duty-separation.manage`): 2, so whoever recorded what
    /// a payment pays cannot release it, or 3, so neither can whoever
    /// approved it. Recorded as [`Ledger::set_duty_separation`] records a
    /// change; another number is `Invalid`.
    pub async fn set_payment_people(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        people: i16,
    ) -> Result<DutySeparation> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_DUTY_SEPARATION],
                "finance.ledger.set_duty_separation",
            )
            .await?;
        let (view, wrote) = Self::set_duty_separation_on(
            &mut tx,
            scope,
            company_id,
            Some(true),
            Some(people),
            None,
        )
        .await?;
        if wrote {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(view)
    }

    /// Whether the company takes three people to a payment
    /// (`finance.ledger.view`). The module that releases money then counts
    /// whoever approved what it pays among who prepared it: refused where
    /// separation is required, listed as a same-person approval where off.
    pub async fn three_people_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
    ) -> Result<bool> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        let latest = duties::latest_change(client, scope.tenant(), company_id).await?;
        Ok(duties::three_people(latest.as_ref()))
    }

    /// Every change of the company's separation of duties, oldest first
    /// (`finance.ledger.view`).
    pub async fn list_duty_separation_changes(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<DutySeparationChange>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        Ok(duties::changes(&**client, scope.tenant(), company_id).await?)
    }

    /// Whether the scope's actor may approve what `approval` describes, for
    /// the Finance modules that approve: called inside the transaction that
    /// records the approval, which it authorizes (`finance.ledger.view`, which
    /// the exceptions are read with) and locks the company on, so a refusal
    /// rolls the approval back. When the approver, or whoever impersonated
    /// them, is someone in `prepared_by` or impersonated someone there, the
    /// approval is `SamePerson` while the company requires separation; while
    /// it does not, it is allowed and recorded as a same-person approval
    /// exception with the reason separation was turned off. An override is
    /// always recorded with its `override_reason`. Anything else records
    /// nothing. A malformed `source`, code, subject or reason is
    /// [`LedgerError::Invalid`].
    pub async fn check_approval(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        approval: &Approval,
    ) -> Result<()> {
        join(tx, scope, company_id, VIEW).await?;
        let (tenant, approver) = (scope.tenant(), people(scope));
        if let Some(exception) =
            duties::decide(tx.sql(), tenant, company_id, approver, approval).await?
        {
            tx.mutate(move |sql| {
                Box::pin(async move {
                    let change =
                        duties::record_exception(sql, tenant, company_id, approver, &exception)
                            .await?;
                    Ok(((), vec![change]))
                })
            })
            .await?;
        }
        Ok(())
    }

    /// The company's approval exceptions, oldest first, each with its review
    /// (`finance.ledger.view`). An out-of-range option is `InvalidOption`.
    pub async fn list_approval_exceptions(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: &ApprovalExceptionQuery,
    ) -> Result<Vec<ApprovalException>> {
        let client = db.get().await.map_err(Error::from)?;
        Self::list_approval_exceptions_on(&**client, scope, company_id, query).await
    }

    pub(crate) async fn list_approval_exceptions_on(
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        query: &ApprovalExceptionQuery,
    ) -> Result<Vec<ApprovalException>> {
        authorize(client, scope, company_id, VIEW).await?;
        duties::exceptions(client, scope.tenant(), company_id, query).await
    }

    /// One approval exception, as [`Ledger::list_approval_exceptions`] shows
    /// it (`finance.ledger.view`), or `ExceptionNotFound`.
    pub async fn get_approval_exception(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        exception_id: i64,
    ) -> Result<ApprovalException> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        duties::exception(&**client, scope.tenant(), company_id, exception_id)
            .await?
            .ok_or(LedgerError::ExceptionNotFound)
    }

    /// Records an independent review of an approval exception with an
    /// optional `note` (`finance.ledger.approval-exceptions.review`): the
    /// reviewer, any impersonator and the database's time. An exception is
    /// reviewed once (`AlreadyReviewed`), and never by whoever approved or
    /// prepared what it records, nor anyone impersonating them or impersonated
    /// by them (`ReviewerNotIndependent`), whatever the company's separation
    /// setting.
    pub async fn review_approval_exception(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        exception_id: i64,
        note: Option<&str>,
    ) -> Result<ApprovalException> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[REVIEW_EXCEPTIONS],
                "finance.ledger.review_approval_exception",
            )
            .await?;
        let reviewed =
            Self::review_approval_exception_on(&mut tx, scope, company_id, exception_id, note)
                .await?;
        tx.commit().await?;
        Ok(reviewed)
    }
}
