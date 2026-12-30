//! Manual journals: submit, decide, withdraw and replace.
use crate::{
    authorize, books, entries, entry_changes, join, journal_approvals, journals, line_currency,
    opening, people, Journal, JournalQuery, JournalStatus, Ledger, LedgerError, NewEntry, Result,
    APPROVE_JOURNALS, SUBMIT_JOURNALS, VIEW,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_tenancy::Scope;

impl Ledger {
    /// Submits or posts a manual journal (`finance.ledger.journals.submit`):
    /// `entry_date`, `description`, an optional `reference` and `lines`, as
    /// [`Ledger::post_entry`] takes them. Checked as an entry (balanced, active
    /// accounts, open period) and numbered per company; posts directly under the
    /// submitter when no approval rule is published (`APPROVE_JOURNALS`), or
    /// waits for [`Ledger::approve_journal`]. `BookNotOpen` before opening.
    pub async fn submit_journal(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewEntry,
    ) -> Result<Journal> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[SUBMIT_JOURNALS],
                "finance.ledger.submit_journal",
            )
            .await?;
        let journal = Self::submit_journal_on(&mut tx, scope, company_id, new).await?;
        tx.commit().await?;
        Ok(journal)
    }

    pub(crate) async fn submit_journal_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewEntry,
    ) -> Result<Journal> {
        join(tx, scope, company_id, SUBMIT_JOURNALS).await?;
        let tenant = scope.tenant();
        let book = books::find(tx.sql(), tenant, company_id)
            .await?
            .ok_or(LedgerError::BookNotOpen)?;
        let valid = entries::validate(
            tx.sql(),
            scope,
            company_id,
            &book,
            new,
            None,
            entries::Inactive::Listed(&[]),
            line_currency::CurrencyPolicy::CurrentOnly,
            true,
        )
        .await?
        .map_err(LedgerError::Invalid)?;
        let requires_approval =
            journal_approvals::optional_submission_policy(tx.sql(), scope, company_id)
                .await?
                .is_some();
        line_currency::mark_used_on(tx, scope, &book.currency_code, &valid).await?;
        let submitter = people(scope);
        let journal = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    journals::insert_with_direct_entry(
                        sql,
                        tenant,
                        company_id,
                        &book.currency_code,
                        submitter,
                        &valid,
                        !requires_approval,
                    )
                    .await
                })
            })
            .await?;
        if requires_approval {
            journal_approvals::submit(tx, scope, company_id, journal.id).await?;
        }
        Ok(journal)
    }

    /// Approves a submitted journal (`finance.ledger.journals.approve`), which
    /// posts it as an entry on its date with its lines, by the approver, and
    /// records the `approved` decision naming the entry. The entry is checked
    /// as [`Ledger::post_entry`] checks one, now: a period closed or an
    /// account deactivated since submission is [`LedgerError::Invalid`], and
    /// the journal stays submitted. Workflow proves live eligibility and
    /// independence under the journal's saved rules and current safety floors.
    /// A permitted preparer approval records one Workflow exception. An
    /// intermediate vote leaves the journal waiting; only the final vote posts.
    /// Anything but a submitted journal is `JournalDecided`.
    pub async fn approve_journal(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        journal_id: i64,
    ) -> Result<Journal> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[APPROVE_JOURNALS],
                "finance.ledger.approve_journal",
            )
            .await?;
        let journal = Self::approve_journal_on(&mut tx, scope, company_id, journal_id).await?;
        tx.commit().await?;
        Ok(journal)
    }

    pub(crate) async fn approve_journal_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        journal_id: i64,
    ) -> Result<Journal> {
        journal_approvals::decide(tx, scope, company_id, journal_id, true, "").await
    }

    pub(crate) async fn apply_journal_approval_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        journal_id: i64,
    ) -> Result<()> {
        join(tx, scope, company_id, APPROVE_JOURNALS).await?;
        let tenant = scope.tenant();
        let book = books::find(tx.sql(), tenant, company_id)
            .await?
            .ok_or(LedgerError::BookNotOpen)?;
        let journal = submitted_journal(tx.sql(), tenant, company_id, journal_id).await?;
        let approver = people(scope);
        let valid = entries::validate(
            tx.sql(),
            scope,
            company_id,
            &book,
            &journals::entry_for_approval(tx.sql(), tenant, company_id, &journal).await?,
            None,
            entries::Inactive::Listed(&[]),
            line_currency::CurrencyPolicy::AllowWithdrawn,
            true,
        )
        .await?
        .map_err(LedgerError::Invalid)?;
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                let posted = entries::insert(
                    sql,
                    tenant,
                    company_id,
                    &book.currency_code,
                    approver.0,
                    approver.1,
                    &valid,
                )
                .await?;
                let entry_id = posted.entry.id;
                changes.extend(entry_changes(posted));
                changes.push(
                    journals::decide(
                        sql,
                        tenant,
                        company_id,
                        journal_id,
                        approver,
                        JournalStatus::Approved,
                        None,
                        Some(entry_id),
                    )
                    .await?,
                );
                Ok(((), changes))
            })
        })
        .await?;
        Ok(())
    }

    /// Rejects a submitted journal with a `reason`
    /// (`finance.ledger.journals.approve`; `reason is required to reject a
    /// journal`): it never posts. Anything but a submitted journal is
    /// `JournalDecided`.
    pub async fn reject_journal(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        journal_id: i64,
        reason: &str,
    ) -> Result<Journal> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[APPROVE_JOURNALS],
                "finance.ledger.reject_journal",
            )
            .await?;
        let journal =
            Self::reject_journal_on(&mut tx, scope, company_id, journal_id, reason).await?;
        tx.commit().await?;
        Ok(journal)
    }

    pub(crate) async fn reject_journal_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        journal_id: i64,
        reason: &str,
    ) -> Result<Journal> {
        journals::validate_reason(reason).map_err(LedgerError::Invalid)?;
        journal_approvals::decide(tx, scope, company_id, journal_id, false, reason).await
    }

    pub(crate) async fn apply_journal_rejection_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        journal_id: i64,
        reason: &str,
    ) -> Result<()> {
        join(tx, scope, company_id, APPROVE_JOURNALS).await?;
        let tenant = scope.tenant();
        journals::require_submitted(tx.sql(), tenant, company_id, journal_id).await?;
        let reason = journals::validate_reason(reason).map_err(LedgerError::Invalid)?;
        let actor = people(scope);
        tx.mutate(move |sql| {
            Box::pin(async move {
                let change = journals::decide(
                    sql,
                    tenant,
                    company_id,
                    journal_id,
                    actor,
                    JournalStatus::Rejected,
                    Some(&reason),
                    None,
                )
                .await?;
                Ok(((), vec![change]))
            })
        })
        .await?;
        Ok(())
    }

    /// Takes back a submitted journal its submitter no longer wants approved
    /// (`finance.ledger.journals.submit`), with an optional `reason`. Nothing
    /// posts; the journal stays on record, `withdrawn`, with who withdrew it
    /// and when, and cannot be approved. Only the person who submitted it can
    /// withdraw it (`NotSubmitter`); anything but a submitted journal is
    /// `JournalDecided`. To correct it, use [`Ledger::replace_journal`].
    pub async fn withdraw_journal(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        journal_id: i64,
        reason: Option<&str>,
    ) -> Result<Journal> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[SUBMIT_JOURNALS],
                "finance.ledger.withdraw_journal",
            )
            .await?;
        let journal =
            Self::withdraw_journal_on(&mut tx, scope, company_id, journal_id, reason).await?;
        tx.commit().await?;
        Ok(journal)
    }

    pub(crate) async fn withdraw_journal_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        journal_id: i64,
        reason: Option<&str>,
    ) -> Result<Journal> {
        join(tx, scope, company_id, SUBMIT_JOURNALS).await?;
        let tenant = scope.tenant();
        journals::require_withdrawable(tx.sql(), scope, company_id, journal_id).await?;
        let reason = journals::validate_withdrawal_reason(reason).map_err(LedgerError::Invalid)?;
        Self::record_withdrawal(tx, scope, company_id, journal_id, reason).await?;
        let journal = journals::find(tx.sql(), tenant, company_id, journal_id)
            .await?
            .ok_or(Error::Internal)?;
        Ok(journal)
    }

    pub(crate) async fn record_withdrawal(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        journal_id: i64,
        reason: Option<String>,
    ) -> Result<()> {
        journal_approvals::recall(tx, scope, company_id, journal_id, reason.as_deref()).await
    }

    pub(crate) async fn apply_journal_withdrawal_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        journal_id: i64,
        reason: Option<String>,
    ) -> Result<()> {
        let tenant = scope.tenant();
        let actor = people(scope);
        tx.mutate(move |sql| {
            Box::pin(async move {
                let change = journals::decide(
                    sql,
                    tenant,
                    company_id,
                    journal_id,
                    actor,
                    JournalStatus::Withdrawn,
                    reason.as_deref(),
                    None,
                )
                .await?;
                Ok(((), vec![change]))
            })
        })
        .await?;
        Ok(())
    }

    /// Corrects a submitted journal (`finance.ledger.journals.submit`): withdraws
    /// it and submits `new` in its place in one transaction, so a refusal of
    /// either leaves the journal waiting as it was. The replacement follows
    /// [`Ledger::submit_journal`] under the current approval rule, and the
    /// withdrawn journal can never post. Same rules as [`Ledger::withdraw_journal`].
    pub async fn replace_journal(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        journal_id: i64,
        new: &NewEntry,
        reason: Option<&str>,
    ) -> Result<Journal> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[SUBMIT_JOURNALS],
                "finance.ledger.replace_journal",
            )
            .await?;
        let journal =
            Self::replace_journal_on(&mut tx, scope, company_id, journal_id, new, reason).await?;
        tx.commit().await?;
        Ok(journal)
    }

    pub(crate) async fn replace_journal_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        journal_id: i64,
        new: &NewEntry,
        reason: Option<&str>,
    ) -> Result<Journal> {
        join(tx, scope, company_id, SUBMIT_JOURNALS).await?;
        let tenant = scope.tenant();
        journals::require_withdrawable(tx.sql(), scope, company_id, journal_id).await?;
        opening::refuse_manual_replacement(tx.sql(), scope, company_id, journal_id).await?;
        let reason = journals::validate_withdrawal_reason(reason).map_err(LedgerError::Invalid)?;
        // The replacement is checked and kept first, so a refusal of it
        // leaves nothing recorded; the withdrawal then names it.
        let replacement = Self::submit_journal_on(tx, scope, company_id, new).await?;
        Self::record_withdrawal(tx, scope, company_id, journal_id, reason).await?;
        let replacement_id = replacement.id;
        tx.mutate(move |sql| {
            Box::pin(async move {
                let change =
                    journals::link(sql, tenant, company_id, replacement_id, journal_id).await?;
                Ok(((), vec![change]))
            })
        })
        .await?;
        let journal = journals::find(tx.sql(), tenant, company_id, replacement_id)
            .await?
            .ok_or(Error::Internal)?;
        Ok(journal)
    }

    /// One journal with its lines, status and decision
    /// (`finance.ledger.view`), or `JournalNotFound`.
    pub async fn get_journal(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        journal_id: i64,
    ) -> Result<Journal> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        journals::find(&**client, scope.tenant(), company_id, journal_id)
            .await?
            .ok_or(LedgerError::JournalNotFound)
    }

    /// The company's journals by number, as [`Ledger::get_journal`] shows
    /// them (`finance.ledger.view`). An out-of-range option is
    /// `InvalidOption`.
    pub async fn list_journals(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: &JournalQuery,
    ) -> Result<Vec<Journal>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        journals::list(&**client, scope.tenant(), company_id, query).await
    }

    /// Count journals awaiting a decision (`finance.ledger.view`).
    pub async fn pending_journal_count(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<i64> {
        let client = db.get().await.map_err(Error::from)?;
        self.pending_journal_count_on(&**client, scope, company_id)
            .await
    }

    /// Authorized pending-journal count on the caller's connection.
    pub async fn pending_journal_count_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<i64> {
        authorize(client, scope, company_id, VIEW).await?;
        let row = client.query_one("SELECT count(*) FROM finance_ledger_journals j WHERE j.tenant_id=$1 AND j.company_id=$2 AND NOT EXISTS (SELECT 1 FROM finance_ledger_journal_events e WHERE e.tenant_id=j.tenant_id AND e.company_id=j.company_id AND e.journal_id=j.id)", &[&scope.tenant(), &company_id]).await.map_err(Error::from)?;
        Ok(row.get(0))
    }

    /// The statuses a journal moves through.
    pub fn journal_statuses() -> &'static [JournalStatus] {
        &JournalStatus::ALL
    }
}

/// A journal of the company that is still submitted.
pub(crate) async fn submitted_journal(
    client: &dyn bilibi_agent_api::OperationClient,
    tenant: i64,
    company_id: i64,
    journal_id: i64,
) -> Result<Journal> {
    let journal = journals::find(client, tenant, company_id, journal_id)
        .await?
        .ok_or(LedgerError::JournalNotFound)?;
    if journal.status != JournalStatus::Submitted {
        return Err(LedgerError::JournalDecided);
    }
    Ok(journal)
}

/// A submitted journal the signed-in person submitted, so may take back.
pub(crate) async fn withdrawable_journal(
    client: &dyn bilibi_agent_api::OperationClient,
    scope: &Scope,
    company_id: i64,
    journal_id: i64,
) -> Result<Journal> {
    let journal = submitted_journal(client, scope.tenant(), company_id, journal_id).await?;
    if journal.submitted_by_user_id != scope.user() {
        return Err(LedgerError::NotSubmitter);
    }
    Ok(journal)
}
