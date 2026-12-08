use super::*;

impl Reconciliation {
    /// The choices an import mapping is built from (see [`ImportMapping`]).
    pub fn mapping_choices() -> MappingChoices {
        MappingChoices {
            delimiters: &DELIMITERS,
            date_formats: &DATE_FORMATS,
            amount_signs: &AMOUNT_SIGNS,
            decimal_separators: &DECIMAL_SEPARATORS,
        }
    }

    /// A first guess at how a bank's CSV export is read, from the file
    /// alone (separator, rows above the data, which column is which, date
    /// format, decimal mark), as [`Reconciliation::preview_statement`] makes
    /// for an account with no mapping yet. It only proposes; nothing is read
    /// from the database.
    pub fn guess_mapping(content: &[u8]) -> Value {
        guess::mapping(content)
    }

    /// Ledger account identifiers used by bank reconciliation, for cash reports.
    /// Only ledger view is required; no bank names, mappings or statements escape.
    pub async fn cash_account_ids(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<i64>> {
        let client = db.get().await.map_err(Error::from)?;
        self.cash_account_ids_on(&**client, scope, company_id).await
    }

    /// The cash-report account IDs on the caller's connection.
    pub async fn cash_account_ids_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<i64>> {
        authorize(client, scope, company_id, bilibi_finance_ledger::VIEW).await?;
        Ok(
            crate::bank_accounts::list(client, scope.tenant(), company_id)
                .await?
                .into_iter()
                .map(|account| account.ledger_account_id)
                .collect(),
        )
    }

    /// The company's bank accounts by name, active or not
    /// (`finance.reconciliation.view`).
    pub async fn list_bank_accounts(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<BankAccount>> {
        let client = db.get().await.map_err(Error::from)?;
        self.list_bank_accounts_on(&**client, scope, company_id)
            .await
    }

    /// Authorized bank accounts read on the caller's connection.
    pub async fn list_bank_accounts_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<BankAccount>> {
        authorize(client, scope, company_id, VIEW).await?;
        Ok(crate::bank_accounts::list(client, scope.tenant(), company_id).await?)
    }

    /// Unmatched statement lines per bank account, including inactive accounts.
    /// This counts the same standing matches as `unmatched_items` without loading
    /// ledger entries or every line into the caller.
    pub async fn unmatched_statement_counts(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<UnmatchedStatementCount>> {
        let client = db.get().await.map_err(Error::from)?;
        self.unmatched_statement_counts_on(&**client, scope, company_id)
            .await
    }

    /// Authorized unmatched statement counts on the caller's connection.
    pub async fn unmatched_statement_counts_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<UnmatchedStatementCount>> {
        authorize(client, scope, company_id, VIEW).await?;
        let rows = client.query("SELECT a.id, a.name, count(l.id)::bigint FROM finance_reconciliation_bank_accounts a JOIN finance_reconciliation_statement_lines l ON l.tenant_id=a.tenant_id AND l.company_id=a.company_id AND l.bank_account_id=a.id WHERE a.tenant_id=$1 AND a.company_id=$2 AND NOT EXISTS (SELECT 1 FROM finance_reconciliation_match_lines ml JOIN finance_reconciliation_matches m ON m.id=ml.match_id JOIN finance_reconciliation_match_events e ON e.match_id=m.id AND e.action='matched' WHERE ml.statement_line_id=l.id AND m.tenant_id=$1 AND m.company_id=$2 AND NOT EXISTS (SELECT 1 FROM finance_reconciliation_match_events u WHERE u.match_id=m.id AND u.action='unmatched')) GROUP BY a.id,a.name ORDER BY a.name,a.id", &[&scope.tenant(), &company_id]).await.map_err(Error::from)?;
        Ok(rows
            .iter()
            .map(|r| UnmatchedStatementCount {
                bank_account_id: r.get(0),
                name: r.get(1),
                count: r.get(2),
            })
            .collect())
    }

    /// One bank account (`finance.reconciliation.view`).
    pub async fn get_bank_account(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
    ) -> Result<BankAccount> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        crate::bank_accounts::find(&**client, scope.tenant(), company_id, bank_account_id)
            .await?
            .ok_or(ReconciliationError::BankAccountNotFound)
    }

    /// Whether this bank account's currency is locked by existing statements,
    /// matches, reconciliations, opening bridges, or posted ledger entries.
    pub async fn bank_account_currency_locked(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
    ) -> Result<bool> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        let account =
            crate::bank_accounts::find(&**client, scope.tenant(), company_id, bank_account_id)
                .await?
                .ok_or(ReconciliationError::BankAccountNotFound)?;
        self.currency_locked_on(&**client, scope, company_id, &account)
            .await
    }

    pub(crate) async fn currency_locked_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        account: &BankAccount,
    ) -> Result<bool> {
        if crate::bank_accounts::has_reconciliation_activity(
            client,
            scope.tenant(),
            company_id,
            account.id,
        )
        .await?
        {
            return Ok(true);
        }
        let entries = self
            .ledger
            .list_entries_on(
                client,
                scope,
                company_id,
                &EntryQuery {
                    account_id: Some(account.ledger_account_id),
                    limit: Some(1),
                    ..EntryQuery::default()
                },
            )
            .await?;
        Ok(!entries.is_empty())
    }

    /// Adds a bank account (`finance.reconciliation.bank-accounts.manage`).
    /// Reads the book and chart through the ledger, so it also needs
    /// `finance.ledger.view`. Every field set is logged with no old value.
    pub async fn create_bank_account(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewBankAccount,
    ) -> Result<BankAccount> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_BANK_ACCOUNTS],
                "finance.reconciliation.create_bank_account",
            )
            .await?;
        let account = self
            .create_bank_account_on(&mut tx, scope, company_id, new)
            .await?;
        tx.commit().await?;
        Ok(account)
    }

    pub(crate) async fn create_bank_account_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewBankAccount,
    ) -> Result<BankAccount> {
        authorize(tx.sql(), scope, company_id, MANAGE_BANK_ACCOUNTS).await?;
        let book = self.ledger.get_book_on(tx.sql(), scope, company_id).await?;
        let chart = self
            .ledger
            .list_accounts_on(tx.sql(), scope, company_id)
            .await?
            .into_iter()
            .map(|account| (account.id, account))
            .collect();
        let valid = crate::bank_accounts::validate_new(
            tx.sql(),
            scope.tenant(),
            company_id,
            &book,
            &chart,
            new,
        )
        .await?
        .map_err(ReconciliationError::Invalid)?;
        currency::mark_used_on(
            &self.currencies,
            tx,
            scope,
            &book.currency_code,
            &valid.currency_code,
            "currency_code",
        )
        .await?;
        let tenant = scope.tenant();
        let (actor, impersonator) = people(scope);
        Ok(tx
            .mutate(move |sql| {
                Box::pin(async move {
                    crate::bank_accounts::insert(
                        sql,
                        tenant,
                        company_id,
                        actor,
                        impersonator,
                        &valid,
                    )
                    .await
                })
            })
            .await?)
    }

    /// Changes a bank account's name, currency (before activity), counter
    /// accounts, match window, import mapping or active flag, with an optional
    /// reason (`finance.reconciliation.bank-accounts.manage`); its ledger
    /// account never changes. Every field that changes is logged
    /// ([`Reconciliation::list_bank_account_changes`]); a change that changes
    /// nothing records nothing.
    pub async fn update_bank_account(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        change: &BankAccountEdit,
    ) -> Result<BankAccount> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_BANK_ACCOUNTS],
                "finance.reconciliation.update_bank_account",
            )
            .await?;
        let account = self
            .update_bank_account_on(&mut tx, scope, company_id, bank_account_id, change)
            .await?;
        tx.commit().await?;
        Ok(account)
    }

    pub(crate) async fn update_bank_account_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        change: &BankAccountEdit,
    ) -> Result<BankAccount> {
        authorize(tx.sql(), scope, company_id, MANAGE_BANK_ACCOUNTS).await?;
        let tenant = scope.tenant();
        let current = crate::bank_accounts::find(tx.sql(), tenant, company_id, bank_account_id)
            .await?
            .ok_or(ReconciliationError::BankAccountNotFound)?;
        let book = self.ledger.get_book_on(tx.sql(), scope, company_id).await?;
        let chart = self
            .ledger
            .list_accounts_on(tx.sql(), scope, company_id)
            .await?
            .into_iter()
            .map(|account| (account.id, account))
            .collect();
        let has_ledger_entries = if change.currency_code.is_some() {
            !self
                .ledger
                .list_entries_on(
                    tx.sql(),
                    scope,
                    company_id,
                    &EntryQuery {
                        account_id: Some(current.ledger_account_id),
                        limit: Some(1),
                        ..EntryQuery::default()
                    },
                )
                .await?
                .is_empty()
        } else {
            false
        };
        let Some(next) = crate::bank_accounts::validate_change(
            tx.sql(),
            tenant,
            company_id,
            &book,
            &chart,
            &current,
            change,
            has_ledger_entries,
        )
        .await?
        .map_err(ReconciliationError::Invalid)?
        else {
            return Ok(current);
        };
        if next.account.currency_code != current.currency_code {
            currency::mark_used_on(
                &self.currencies,
                tx,
                scope,
                &book.currency_code,
                &next.account.currency_code,
                "currency_code",
            )
            .await?;
        }
        let (actor, impersonator) = people(scope);
        Ok(tx
            .mutate(move |sql| {
                Box::pin(async move {
                    crate::bank_accounts::update(
                        sql,
                        tenant,
                        company_id,
                        actor,
                        impersonator,
                        &current,
                        &next,
                    )
                    .await
                })
            })
            .await?)
    }

    /// The bank account's change log, oldest first
    /// (`finance.reconciliation.view`).
    pub async fn list_bank_account_changes(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        page: &PageOptions,
    ) -> Result<Vec<BankAccountChange>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        crate::bank_accounts::find(&**client, scope.tenant(), company_id, bank_account_id)
            .await?
            .ok_or(ReconciliationError::BankAccountNotFound)?;
        let (limit, after) = page.resolve()?;
        Ok(crate::bank_accounts::log(
            &**client,
            scope.tenant(),
            company_id,
            bank_account_id,
            limit,
            after,
        )
        .await?)
    }

    /// The bank account, which must be active.
    pub(super) async fn active_bank_account(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
    ) -> Result<BankAccount> {
        let client = db.get().await.map_err(Error::from)?;
        let account =
            crate::bank_accounts::find(&**client, scope.tenant(), company_id, bank_account_id)
                .await?
                .ok_or(ReconciliationError::BankAccountNotFound)?;
        if account.active {
            Ok(account)
        } else {
            Err(ReconciliationError::BankAccountInactive)
        }
    }
}
