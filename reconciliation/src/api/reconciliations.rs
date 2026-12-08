use super::*;

impl Reconciliation {
    /// The figures a reconciliation of the bank account would show as of the
    /// end date against the statement balance, without opening one
    /// (`finance.reconciliation.view`). `pins` fix the reading to a
    /// `through_entry_number`, `through_statement_number` and
    /// `through_match_event_number` (each 0 or more), which is how a
    /// finalised reconciliation's figures are reproduced. A missing end
    /// date, a balance that is not money of the book, or a negative pin is
    /// `InvalidOption`. Reads the ledger, so it also needs
    /// `finance.ledger.view`.
    pub async fn preview_reconciliation(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        figures: &NewReconciliation,
        pins: &Pins,
    ) -> Result<ReconciliationPreview> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        let account =
            crate::bank_accounts::find(&**client, scope.tenant(), company_id, bank_account_id)
                .await?
                .ok_or(ReconciliationError::BankAccountNotFound)?;
        if [
            pins.through_entry_number,
            pins.through_statement_number,
            pins.through_match_event_number,
            pins.through_opening_id,
        ]
        .into_iter()
        .flatten()
        .any(|pin| pin < 0)
        {
            return Err(ReconciliationError::InvalidOption);
        }
        let book = self
            .ledger
            .get_book_on(&**client, scope, company_id)
            .await?;
        let account_units = currency::minor_units_for(&**client, &book, &account.currency_code)
            .await
            .map_err(ReconciliationError::Failed)?;
        let (end_date, balance) = crate::reconciliations::opening(
            figures.end_date,
            &figures.statement_balance,
            account_units,
        )
        .map_err(|_| ReconciliationError::InvalidOption)?;
        crate::reconciliations::compute(
            &self.ledger,
            &**client,
            scope,
            company_id,
            &account,
            end_date,
            balance,
            *pins,
        )
        .await
    }

    /// Opens a reconciliation of the bank account as of the end date
    /// against the statement balance, the balance the bank's statement
    /// shows on that date (`finance.reconciliation.reconciliations.manage`).
    /// One reconciliation of an account is open at a time, and each ends
    /// after the last finalised one; otherwise, and for a missing date or a
    /// balance finer than the bank account's currency, `Invalid` says so. The
    /// account must be active. Reads the book through the ledger, so it also
    /// needs `finance.ledger.view`.
    pub(crate) async fn prepare_open_reconciliation_on(
        &self,
        sql: &tokio_postgres::Transaction<'_>,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        new: &NewReconciliation,
        can_read: bool,
    ) -> Result<(BankAccount, Date, Money)> {
        let tenant = scope.tenant();
        let book = if !can_read {
            let max_units = bilibi_finance_ledger::MinorUnits::new(i64::from(
                bilibi_finance_ledger::MinorUnits::MAX,
            ))
            .ok_or(Error::Internal)?;
            let mut errors = Vec::new();
            if new.end_date.is_none() {
                errors.push(FieldError::new("end_date", "can't be blank"));
            }
            if new.statement_balance.trim().is_empty() {
                errors.push(FieldError::new("statement_balance", "can't be blank"));
            } else if let Err(error) = Money::parse(&new.statement_balance, max_units) {
                if !matches!(error, bilibi_finance_ledger::MoneyError::TooFine(_)) {
                    errors.push(FieldError::new("statement_balance", error.to_string()));
                }
            }
            if !errors.is_empty() {
                return Err(ReconciliationError::Invalid(errors));
            }
            Some(self.ledger.get_book_on(sql, scope, company_id).await?)
        } else {
            None
        };
        let account = crate::bank_accounts::find(sql, tenant, company_id, bank_account_id)
            .await?
            .ok_or(ReconciliationError::BankAccountNotFound)?;
        if !account.active {
            return Err(if can_read {
                ReconciliationError::BankAccountInactive
            } else {
                ReconciliationError::BankAccountNotFound
            });
        }
        let book = match book {
            Some(book) => book,
            None => self.ledger.get_book_on(sql, scope, company_id).await?,
        };
        let account_units = currency::minor_units_for(sql, &book, &account.currency_code)
            .await
            .map_err(ReconciliationError::Failed)?;
        let opening =
            crate::reconciliations::opening(new.end_date, &new.statement_balance, account_units);
        let mut errors = opening.as_ref().err().cloned().unwrap_or_default();
        if let Some(end_date) = new.end_date {
            if let Err(more) =
                crate::reconciliations::check_open(sql, tenant, company_id, account.id, end_date)
                    .await?
            {
                errors.extend(more);
            }
        }
        let (end_date, balance) = match opening {
            Ok(opening) if errors.is_empty() => opening,
            _ if !can_read => return Err(ReconciliationError::BankAccountNotFound),
            _ => return Err(ReconciliationError::Invalid(errors)),
        };
        Ok((account, end_date, balance))
    }

    pub(crate) async fn open_reconciliation_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        account: &BankAccount,
        end_date: Date,
        balance: Money,
    ) -> Result<BankReconciliation> {
        let tenant = scope.tenant();
        let id = crate::reconciliations::insert(
            tx,
            tenant,
            company_id,
            people(scope),
            account,
            end_date,
            balance,
        )
        .await?;
        Ok(
            crate::reconciliations::find(tx.sql(), tenant, company_id, id)
                .await?
                .ok_or(Error::Internal)?,
        )
    }

    pub async fn open_reconciliation(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        new: &NewReconciliation,
    ) -> Result<BankReconciliation> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_RECONCILIATIONS],
                "finance.reconciliation.open_reconciliation",
            )
            .await?;
        let (account, end_date, balance) = self
            .prepare_open_reconciliation_on(tx.sql(), scope, company_id, bank_account_id, new, true)
            .await?;
        let opened = self
            .open_reconciliation_on(&mut tx, scope, company_id, &account, end_date, balance)
            .await?;
        tx.commit().await?;
        Ok(opened)
    }

    /// Finalises an open reconciliation once its difference is zero
    /// (`Difference` otherwise), with `finance.reconciliation.reconciliations.finalise`:
    /// records the figures, the numbers they were read at and the items that
    /// explain them, after which the reconciliation is immutable and the
    /// matches it counted are kept. Needs `finance.ledger.view`.
    ///
    /// While statement lines through the end date are not in the books
    /// ([`Figures::lines_not_in_books`]) it needs a `reason` (trimmed, at
    /// most 500 characters), kept with the `finalised` event, and is
    /// `LinesNotInBooks(count)` without one: outstanding items are
    /// legitimate, so they never block, but someone says why they are left.
    ///
    /// The finaliser differs from whoever opened it (`SamePerson`),
    /// impersonation included, unless the company has turned separation of
    /// duties off, when the finalisation is listed in the ledger's approval
    /// exceptions ([`Ledger::check_approval`], asked on this write).
    pub(crate) async fn prepare_finalise_reconciliation_on(
        &self,
        sql: &tokio_postgres::Transaction<'_>,
        scope: &Scope,
        company_id: i64,
        reconciliation_id: i64,
        reason: Option<&str>,
        can_read: bool,
    ) -> Result<(
        BankReconciliation,
        BankAccount,
        Option<String>,
        Figures,
        Approval,
    )> {
        let reason = matching::optional_text("reason", reason)
            .map_err(|error| ReconciliationError::Invalid(vec![error]))?;
        if !can_read {
            self.ledger.get_book_on(sql, scope, company_id).await?;
        }
        let tenant = scope.tenant();
        let open = crate::reconciliations::find(sql, tenant, company_id, reconciliation_id)
            .await?
            .ok_or(ReconciliationError::ReconciliationNotFound)?;
        match crate::reconciliations::still_open(&open) {
            Ok(_) => {}
            Err(
                ReconciliationError::ReconciliationFinalised
                | ReconciliationError::ReconciliationAbandoned,
            ) if !can_read => return Err(ReconciliationError::ReconciliationNotFound),
            Err(error) => return Err(error),
        }
        let account = crate::bank_accounts::find(sql, tenant, company_id, open.bank_account_id)
            .await?
            .ok_or(ReconciliationError::BankAccountNotFound)?;
        let approval = Approval {
            source: MODULE.into(),
            action: "reconciliation_finalisation".into(),
            subject_type: "reconciliation".into(),
            subject_id: open.id,
            subject: format!(
                "Reconciliation {} of {} to {}",
                open.reconciliation_number, account.name, open.end_date
            ),
            prepared_by: vec![Preparer {
                user_id: open.opened_by_user_id,
                impersonator_id: open.opened_by_impersonator_id,
            }],
            override_reason: None,
        };
        match self
            .ledger
            .preview_approval_on(sql, scope, company_id, &approval)
            .await
        {
            Ok(_) => {}
            Err(LedgerError::SamePerson) if !can_read => {
                return Err(ReconciliationError::ReconciliationNotFound);
            }
            Err(error) => return Err(error.into()),
        }
        let read = crate::reconciliations::compute(
            &self.ledger,
            sql,
            scope,
            company_id,
            &account,
            open.end_date,
            open.statement_balance,
            Pins::default(),
        )
        .await?;
        if !read.figures.currency_mismatches.is_empty() {
            if !can_read {
                return Err(ReconciliationError::ReconciliationNotFound);
            }
            return Err(ReconciliationError::UnresolvedCurrencyMismatch {
                bank_currency: read.figures.currency_code.clone(),
                entry_numbers: read
                    .figures
                    .currency_mismatches
                    .iter()
                    .map(|item| item.entry_number)
                    .collect(),
            });
        }
        if !read.figures.difference.is_zero() {
            if !can_read {
                return Err(ReconciliationError::ReconciliationNotFound);
            }
            return Err(ReconciliationError::Difference(read.figures.difference));
        }
        let waiting = read.figures.lines_not_in_books();
        if waiting > 0 && reason.is_none() {
            if !can_read {
                return Err(ReconciliationError::ReconciliationNotFound);
            }
            return Err(ReconciliationError::LinesNotInBooks(waiting));
        }
        Ok((open, account, reason, read.figures, approval))
    }

    pub(crate) async fn finalise_reconciliation_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        open: &BankReconciliation,
        reason: Option<String>,
        figures: Figures,
        approval: &Approval,
    ) -> Result<BankReconciliation> {
        let tenant = scope.tenant();
        self.ledger
            .check_approval(tx, scope, company_id, approval)
            .await?;
        crate::reconciliations::record_finalised(
            tx,
            tenant,
            company_id,
            people(scope),
            open.id,
            reason,
            figures.clone(),
        )
        .await?;
        let mut finalised = crate::reconciliations::find(tx.sql(), tenant, company_id, open.id)
            .await?
            .ok_or(Error::Internal)?;
        finalised.figures = Some(figures);
        Ok(finalised)
    }

    pub async fn finalise_reconciliation(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        reconciliation_id: i64,
        reason: Option<&str>,
    ) -> Result<BankReconciliation> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[FINALISE_RECONCILIATIONS],
                "finance.reconciliation.finalise_reconciliation",
            )
            .await?;
        let (open, _account, reason, figures, approval) = self
            .prepare_finalise_reconciliation_on(
                tx.sql(),
                scope,
                company_id,
                reconciliation_id,
                reason,
                true,
            )
            .await?;
        let finalised = self
            .finalise_reconciliation_on(
                &mut tx, scope, company_id, &open, reason, figures, &approval,
            )
            .await?;
        tx.commit().await?;
        Ok(finalised)
    }

    /// Abandons an open reconciliation with a needed `reason`
    /// (`finance.reconciliation.reconciliations.manage`); a finalised one is
    /// kept (`ReconciliationFinalised`).
    pub(crate) async fn prepare_abandon_reconciliation_on(
        &self,
        sql: &tokio_postgres::Transaction<'_>,
        scope: &Scope,
        company_id: i64,
        reconciliation_id: i64,
        reason: Option<&str>,
        can_read: bool,
    ) -> Result<(BankReconciliation, String)> {
        let reason = crate::reconciliations::abandon_reason(reason)
            .map_err(|error| ReconciliationError::Invalid(vec![error]))?;
        let tenant = scope.tenant();
        let open = crate::reconciliations::find(sql, tenant, company_id, reconciliation_id)
            .await?
            .ok_or(ReconciliationError::ReconciliationNotFound)?;
        match crate::reconciliations::still_open(&open) {
            Ok(_) => {}
            Err(
                ReconciliationError::ReconciliationFinalised
                | ReconciliationError::ReconciliationAbandoned,
            ) if !can_read => return Err(ReconciliationError::ReconciliationNotFound),
            Err(error) => return Err(error),
        }
        Ok((open, reason))
    }

    pub(crate) async fn abandon_reconciliation_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        reconciliation_id: i64,
        reason: String,
    ) -> Result<BankReconciliation> {
        let tenant = scope.tenant();
        crate::reconciliations::record_abandoned(
            tx,
            tenant,
            company_id,
            people(scope),
            reconciliation_id,
            reason,
        )
        .await?;
        Ok(
            crate::reconciliations::find(tx.sql(), tenant, company_id, reconciliation_id)
                .await?
                .ok_or(Error::Internal)?,
        )
    }

    pub async fn abandon_reconciliation(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        reconciliation_id: i64,
        reason: Option<&str>,
    ) -> Result<BankReconciliation> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_RECONCILIATIONS],
                "finance.reconciliation.abandon_reconciliation",
            )
            .await?;
        let (open, reason) = self
            .prepare_abandon_reconciliation_on(
                tx.sql(),
                scope,
                company_id,
                reconciliation_id,
                reason,
                true,
            )
            .await?;
        let abandoned = self
            .abandon_reconciliation_on(&mut tx, scope, company_id, open.id, reason)
            .await?;
        tx.commit().await?;
        Ok(abandoned)
    }

    /// One reconciliation with its status, events and, unless abandoned, its
    /// figures (`finance.reconciliation.view`): an open reconciliation's are
    /// read now, a finalised one's are its stored snapshot, which
    /// [`Reconciliation::preview_reconciliation`] at its pinned numbers
    /// reproduces. Needs `finance.ledger.view`.
    pub async fn get_reconciliation(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        reconciliation_id: i64,
    ) -> Result<BankReconciliation> {
        let client = db.get().await.map_err(Error::from)?;
        self.get_reconciliation_on(&**client, scope, company_id, reconciliation_id)
            .await
    }

    /// Authorized bank bridge, including its frozen finalisation, on the caller's snapshot.
    pub async fn get_reconciliation_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        reconciliation_id: i64,
    ) -> Result<BankReconciliation> {
        authorize(client, scope, company_id, VIEW).await?;
        let tenant = scope.tenant();
        let mut found = crate::reconciliations::find(client, tenant, company_id, reconciliation_id)
            .await?
            .ok_or(ReconciliationError::ReconciliationNotFound)?;
        let account = crate::bank_accounts::find(client, tenant, company_id, found.bank_account_id)
            .await?
            .ok_or(ReconciliationError::BankAccountNotFound)?;
        found.figures = match found.status {
            ReconciliationStatus::Open => Some(
                crate::reconciliations::compute(
                    &self.ledger,
                    client,
                    scope,
                    company_id,
                    &account,
                    found.end_date,
                    found.statement_balance,
                    Pins::default(),
                )
                .await?
                .figures,
            ),
            ReconciliationStatus::Finalised => {
                let event = found
                    .events
                    .iter()
                    .find(|event| event.action == "finalised")
                    .ok_or(Error::Internal)?;
                let book = self.ledger.get_book_on(client, scope, company_id).await?;
                let account_units = currency::minor_units_for(client, &book, &found.currency_code)
                    .await
                    .map_err(ReconciliationError::Failed)?;
                Some(Figures {
                    book_balance: event.book_balance.ok_or(Error::Internal)?,
                    functional_book_balance: event
                        .functional_book_balance
                        .ok_or(Error::Internal)?,
                    difference: event.difference.ok_or(Error::Internal)?,
                    currency_code: found.currency_code.clone(),
                    minor_units: account_units,
                    book_currency_code: found.book_currency_code.clone(),
                    book_minor_units: book.minor_units,
                    through_entry_number: event.through_entry_number.ok_or(Error::Internal)?,
                    through_statement_number: event
                        .through_statement_number
                        .ok_or(Error::Internal)?,
                    through_match_event_number: event
                        .through_match_event_number
                        .ok_or(Error::Internal)?,
                    through_opening_id: event.through_opening_id.ok_or(Error::Internal)?,
                    items: crate::reconciliations::items(client, tenant, company_id, found.id)
                        .await?,
                    currency_mismatches: Vec::new(),
                })
            }
            ReconciliationStatus::Abandoned => None,
        };
        Ok(found)
    }

    pub async fn activity_boundary_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        through: Date,
    ) -> Result<ActivityBoundary> {
        authorize(client, scope, company_id, VIEW).await?;
        let account =
            crate::bank_accounts::find(client, scope.tenant(), company_id, bank_account_id)
                .await?
                .ok_or(ReconciliationError::BankAccountNotFound)?;
        let through_entry_number = self
            .ledger
            .latest_account_entry_number_on(
                client,
                scope,
                company_id,
                account.ledger_account_id,
                through,
            )
            .await?;
        let (through_statement_number, through_match_event_number) = matching::activity_boundary(
            client,
            scope.tenant(),
            company_id,
            bank_account_id,
            through,
        )
        .await?;
        Ok(ActivityBoundary {
            through_entry_number,
            through_statement_number,
            through_match_event_number,
        })
    }

    /// The bank account's reconciliations, oldest first, with their status
    /// and events (`finance.reconciliation.view`).
    pub async fn list_reconciliations(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
    ) -> Result<Vec<BankReconciliation>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        crate::bank_accounts::find(&**client, scope.tenant(), company_id, bank_account_id)
            .await?
            .ok_or(ReconciliationError::BankAccountNotFound)?;
        crate::reconciliations::list(&**client, scope.tenant(), company_id, bank_account_id).await
    }
}
