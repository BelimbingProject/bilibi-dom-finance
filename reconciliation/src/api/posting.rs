use super::*;

impl Reconciliation {
    /// Posts an unmatched statement line the books do not have as a bank
    /// charge or interest (`finance.reconciliation.statement-lines.post`),
    /// dated the line's date with the line's description unless one is
    /// given, as an entry the line owns, and matches the line to it in the
    /// same write. Posting goes through the ledger facade on this write, so
    /// the actor also needs `finance.ledger.entries.post` and
    /// `finance.ledger.view`, and the ledger's refusal (a closed period, an
    /// inactive account) is returned with nothing recorded. Other refusals:
    /// `InvalidKind`, `NoChargesAccount`, `NoInterestAccount`, `NotACharge`
    /// (the line is money in), `NotInterest` (money out),
    /// `StatementLineMatched`, and `StatementLinePosted` for a line that
    /// already posted an entry (the ledger holds that entry as this line's:
    /// match the line to it instead).
    pub async fn post_statement_line(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        statement_line_id: i64,
        post: &PostLine,
    ) -> Result<PostedStatementLine> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[POST_STATEMENT_LINES],
                "finance.reconciliation.post_statement_line",
            )
            .await?;
        let posted = self
            .post_statement_line_on(&mut tx, scope, company_id, statement_line_id, post)
            .await?;
        tx.commit().await?;
        Ok(posted)
    }

    pub(crate) async fn post_statement_line_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        statement_line_id: i64,
        post: &PostLine,
    ) -> Result<PostedStatementLine> {
        authorize(tx.sql(), scope, company_id, POST_STATEMENT_LINES).await?;
        let tenant = scope.tenant();
        let line = matching::find_line(tx.sql(), tenant, company_id, statement_line_id)
            .await?
            .ok_or(ReconciliationError::StatementLineNotFound)?;
        let account =
            crate::bank_accounts::find(tx.sql(), tenant, company_id, line.bank_account_id)
                .await?
                .ok_or(ReconciliationError::BankAccountNotFound)?;
        if !account.active {
            return Err(ReconciliationError::BankAccountInactive);
        }
        crate::posting::post(
            tx,
            &self.ledger,
            scope,
            company_id,
            &account,
            &line,
            &post.kind,
            post.description.as_deref(),
            post.exchange_rate,
        )
        .await
    }

    /// Reverses the charge or interest entry a statement line posted
    /// (`finance.reconciliation.statement-lines.manage`), with a needed
    /// reason (`InvalidReason` when blank or over 500 characters) and
    /// optionally the reversal's date (today, UTC, when none). The line must
    /// stand matched, alone, to the entry it posted
    /// (`StatementLineNotMatched`, or `StatementLineNotPosted` for any other
    /// match). In one write the match is unmatched, its `unmatched` event
    /// carrying the reason, and the entry is reversed through
    /// [`Ledger::reverse_owned_entry`] as the line's owner; the ledger's
    /// refusal (a closed period) rolls both back and is returned. A match a
    /// finalised reconciliation counted is kept (`MatchFinalised`). The line
    /// is not posted again: the ledger holds an entry for it
    /// (`StatementLinePosted`), so the right figure is booked by a manual
    /// journal and matched. Also needs `finance.ledger.entries.post` and
    /// `finance.ledger.view`.
    pub async fn reverse_statement_line(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        statement_line_id: i64,
        reverse: &ReverseLine,
    ) -> Result<ReversedStatementLine> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_STATEMENT_LINES],
                "finance.reconciliation.reverse_statement_line",
            )
            .await?;
        let tenant = scope.tenant();
        let line = matching::find_line(tx.sql(), tenant, company_id, statement_line_id)
            .await?
            .ok_or(ReconciliationError::StatementLineNotFound)?;
        let account =
            crate::bank_accounts::find(tx.sql(), tenant, company_id, line.bank_account_id)
                .await?
                .ok_or(ReconciliationError::BankAccountNotFound)?;
        let reversed = crate::posting::reverse(
            &mut tx,
            &self.ledger,
            scope,
            company_id,
            &account,
            &line,
            reverse.reason.as_deref(),
            reverse.entry_date,
        )
        .await?;
        tx.commit().await?;
        Ok(reversed)
    }
}
