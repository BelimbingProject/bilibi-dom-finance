use super::*;

impl Reconciliation {
    /// Imports a bank statement (`finance.reconciliation.statements.import`):
    /// `file`, the CSV file's name and bytes (and its content type,
    /// `text/csv` unless given), is read through the bank account's import
    /// mapping into a numbered, immutable statement with its lines, which
    /// keeps that mapping as its `import_mapping`. The file itself is kept
    /// whole as a source document of the statement through
    /// `finance/attachments` ([`STATEMENT_SOURCE`]), retained as the company's
    /// retention says from the statement's end date, so the lines reproduce
    /// from it. The import also needs `finance.reconciliation.view` (the
    /// statement is read back when the file is linked to it),
    /// `finance.attachments.create` for the file and `finance.ledger.view` for
    /// the book's currency precision, all checked before anything is stored.
    ///
    /// The file is stored only once the statement passes every check below,
    /// before the transaction that records both (Base Artifacts stores a file
    /// outside any transaction), and a storage refusal imports nothing.
    /// Refused as `Invalid` on `file_name` unless the name ends in `.csv` or
    /// `.txt`, or the given content type is `text/csv` or `text/plain`.
    /// Refused whole with `DuplicateFile` for a file already imported,
    /// `DuplicateLines` naming each line already imported (by this file's row
    /// and the statement and line that hold it), `InvalidLines` for rows the
    /// mapping cannot read, `MissingHeaders`, `NoLines`, `TooManyLines`,
    /// `RunningBalanceMismatch` when the balance column does not follow from
    /// the amounts in either direction, and the reader's `FileTooLarge`,
    /// `NotUtf8`, `StrayQuote` and `UnterminatedQuote`, and `MappingNotSet`
    /// while the account's columns are not mapped yet. A row whose amount is
    /// zero is skipped and counted in `skipped_count`.
    pub async fn import_statement(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        file: &NewFile,
    ) -> Result<ImportedStatement> {
        self.import(db, scope, company_id, bank_account_id, file, None)
            .await
    }

    /// Imports a statement as [`Reconciliation::import_statement`] does, read
    /// through `mapping` (see [`ImportMapping::parse`]) rather than the bank
    /// account's, and keeps that mapping with the account in the same
    /// transaction, so the next import reads the same way: the first import
    /// of an account added without one maps its columns. Setting the first
    /// mapping needs only `finance.reconciliation.statements.import`;
    /// replacing a different one is a change to the bank account and also
    /// needs `finance.reconciliation.bank-accounts.manage`. The account's
    /// change log records it with the file's name as the reason. A refused
    /// import keeps the account's mapping as it was.
    pub async fn import_statement_mapped(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        file: &NewFile,
        mapping: &Value,
    ) -> Result<ImportedStatement> {
        let mapping = ImportMapping::parse(mapping).map_err(|message| {
            ReconciliationError::Invalid(vec![FieldError::new("import_mapping", message)])
        })?;
        self.import(db, scope, company_id, bank_account_id, file, Some(mapping))
            .await
    }

    /// How a statement file would import, before anything is stored
    /// (`finance.reconciliation.statements.import` and
    /// `finance.reconciliation.view`, and `finance.ledger.view` for the
    /// book's precision): its columns and first rows, and the first lines the
    /// import would read through `mapping`, the bank account's own mapping
    /// when `mapping` is `None`, or, for an account whose columns are not
    /// mapped yet, a mapping guessed from the file's header row and values
    /// (`guessed`). Why that mapping does not read the file is in `refusal`;
    /// a file already imported is refused only by the import itself.
    pub async fn preview_statement(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        content: &[u8],
        mapping: Option<&Value>,
    ) -> Result<StatementPreview> {
        {
            let client = db.get().await.map_err(Error::from)?;
            authorize(&**client, scope, company_id, IMPORT_STATEMENTS).await?;
            authorize(&**client, scope, company_id, VIEW).await?;
        }
        let account = self
            .active_bank_account(db, scope, company_id, bank_account_id)
            .await?;
        let book = self.ledger.get_book(db, scope, company_id).await?;
        let account_units = {
            let client = db.get().await.map_err(Error::from)?;
            currency::minor_units_for(&**client, &book, &account.currency_code)
                .await
                .map_err(ReconciliationError::Failed)?
        };
        let (mapping, guessed) = match (mapping, &account.import_mapping) {
            (Some(mapping), _) => (mapping.clone(), false),
            (None, Some(mapping)) => (mapping.to_json(), false),
            (None, None) => (guess::mapping(content), true),
        };
        Ok(import::preview(content, mapping, guessed, account_units))
    }

    /// [`Reconciliation::import_statement`], through `mapping` when given
    /// (kept with the account) or the account's own.
    async fn import(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        file: &NewFile,
        mapping: Option<ImportMapping>,
    ) -> Result<ImportedStatement> {
        let tenant = scope.tenant();
        {
            let client = db.get().await.map_err(Error::from)?;
            authorize(&**client, scope, company_id, IMPORT_STATEMENTS).await?;
            authorize(&**client, scope, company_id, VIEW).await?;
        }
        let account = self
            .active_bank_account(db, scope, company_id, bank_account_id)
            .await?;
        let replaces = |current: &Option<ImportMapping>, given: &ImportMapping| {
            current.as_ref().is_some_and(|current| current != given)
        };
        let keep = mapping.is_some();
        let mapping = match mapping.or_else(|| account.import_mapping.clone()) {
            Some(mapping) => mapping,
            None => return Err(ReconciliationError::MappingNotSet),
        };
        let mut capabilities = vec![IMPORT_STATEMENTS];
        if keep && replaces(&account.import_mapping, &mapping) {
            capabilities.push(MANAGE_BANK_ACCOUNTS);
            let client = db.get().await.map_err(Error::from)?;
            authorize(&**client, scope, company_id, MANAGE_BANK_ACCOUNTS).await?;
        }
        let book = self.ledger.get_book(db, scope, company_id).await?;
        let prepared = {
            let client = db.get().await.map_err(Error::from)?;
            let account_units = currency::minor_units_for(&**client, &book, &account.currency_code)
                .await
                .map_err(ReconciliationError::Failed)?;
            import::prepare(
                &**client,
                tenant,
                company_id,
                account.id,
                &mapping,
                account_units,
                file,
            )
            .await?
        };
        let capture = self
            .attachments
            .capture_file(
                db,
                scope,
                company_id,
                STATEMENT_SOURCE,
                &prepared.file,
                prepared.end_date,
            )
            .await?;
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &capabilities,
                "finance.reconciliation.import_statement",
            )
            .await?;
        // The bank account may have been deactivated, and another import may
        // have landed, since the checks above: ask again under the lock.
        let locked = crate::bank_accounts::find(tx.sql(), tenant, company_id, account.id)
            .await?
            .filter(|account| account.active)
            .ok_or(ReconciliationError::BankAccountInactive)?;
        if locked.currency_code != account.currency_code {
            return Err(ReconciliationError::Invalid(vec![FieldError::new(
                "bank_account_id",
                bilibi_ui::stale_record(),
            )]));
        }
        // Someone may have mapped the columns meanwhile: replacing theirs is
        // a bank account change.
        if keep
            && replaces(&locked.import_mapping, &mapping)
            && !capabilities.contains(&MANAGE_BANK_ACCOUNTS)
        {
            authorize(tx.sql(), scope, company_id, MANAGE_BANK_ACCOUNTS).await?;
        }
        import::check_fresh(tx.sql(), tenant, company_id, account.id, &prepared).await?;
        let (actor, impersonator) = people(scope);
        let statement_id = import::insert(
            &mut tx,
            tenant,
            company_id,
            actor,
            impersonator,
            &locked,
            &prepared,
        )
        .await?;
        if keep {
            let reason = format!("Mapped when importing {}", prepared.file.file_name);
            if let Some(next) = crate::bank_accounts::remap(&locked, &mapping, &reason) {
                tx.mutate(move |sql| {
                    Box::pin(async move {
                        crate::bank_accounts::update(
                            sql,
                            tenant,
                            company_id,
                            actor,
                            impersonator,
                            &locked,
                            &next,
                        )
                        .await
                    })
                })
                .await?;
            }
        }
        self.attachments
            .attach_capture(
                &mut tx,
                scope,
                company_id,
                STATEMENT_SOURCE,
                statement_id,
                &capture,
            )
            .await?;
        let statement = crate::statements::find(tx.sql(), tenant, company_id, statement_id, true)
            .await?
            .ok_or(Error::Internal)?;
        tx.commit().await?;
        Ok(ImportedStatement {
            statement,
            skipped_count: prepared.skipped,
        })
    }

    /// The bank account's statements, oldest first, without their lines
    /// (`finance.reconciliation.view`).
    pub async fn list_statements(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        page: &PageOptions,
    ) -> Result<Vec<Statement>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        crate::bank_accounts::find(&**client, scope.tenant(), company_id, bank_account_id)
            .await?
            .ok_or(ReconciliationError::BankAccountNotFound)?;
        let (limit, after) = page.resolve()?;
        Ok(crate::statements::list(
            &**client,
            scope.tenant(),
            company_id,
            bank_account_id,
            limit,
            after,
        )
        .await?)
    }

    /// One statement with its lines in line order
    /// (`finance.reconciliation.view`).
    pub async fn get_statement(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        statement_id: i64,
    ) -> Result<Statement> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        crate::statements::find(&**client, scope.tenant(), company_id, statement_id, true)
            .await?
            .ok_or(ReconciliationError::StatementNotFound)
    }

    // Matching

    /// What stands unmatched on the bank account (`finance.reconciliation.view`):
    /// its statement lines with no standing match, the entries on its ledger
    /// account with none, and the suggested matches between them (see
    /// [`Unmatched`]). `to` keeps both sides through a date. Reads the ledger,
    /// so it also needs `finance.ledger.view`.
    pub async fn unmatched_items(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        to: Option<Date>,
    ) -> Result<Unmatched> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        let account =
            crate::bank_accounts::find(&**client, scope.tenant(), company_id, bank_account_id)
                .await?
                .ok_or(ReconciliationError::BankAccountNotFound)?;
        let sides = matching::unmatched(
            &self.ledger,
            &**client,
            scope,
            company_id,
            &account,
            matching::Bounds {
                to,
                ..Default::default()
            },
        )
        .await?;
        let suggested =
            crate::suggestions::suggest(&sides.lines, &sides.entries, account.match_window_days);
        Ok(Unmatched {
            lines: sides.lines,
            entries: sides.entries,
            opening_items: sides.opening_items,
            currency_mismatches: sides.currency_mismatches,
            suggestions: suggested.pairs,
            group_suggestions: suggested.groups,
        })
    }

    /// Matches statement lines of the bank account with entries on its
    /// ledger account, one or many on each side, with an optional note
    /// (`finance.reconciliation.matches.manage`). Both sides must be
    /// unmatched and sum to the same amount (`Unbalanced`); other refusals
    /// are `InvalidSelection`, `StatementLineNotFound`,
    /// `StatementLineMatched`, `EntryNotFound`, `EntryNotOnAccount` and
    /// `EntryMatched`, and PostgreSQL refuses a line or an entry already in a
    /// standing match on its own. Reads the entries through the ledger, so it
    /// also needs `finance.ledger.view`.
    pub(crate) async fn prepare_match_on(
        &self,
        sql: &tokio_postgres::Transaction<'_>,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        new: &NewMatch,
        can_read: bool,
    ) -> Result<(
        BankAccount,
        Vec<StatementLine>,
        Vec<LedgerItem>,
        Option<String>,
    )> {
        let tenant = scope.tenant();
        let prechecked_note = if !can_read {
            let note = matching::note(new.note.as_deref())
                .map_err(|error| ReconciliationError::Invalid(vec![error]))?;
            matching::validate_selection(&new.statement_line_ids, &new.entry_ids)?;
            authorize(sql, scope, company_id, bilibi_finance_ledger::VIEW).await?;
            Some(note)
        } else {
            None
        };
        let account = crate::bank_accounts::find(sql, tenant, company_id, bank_account_id)
            .await?
            .ok_or(ReconciliationError::BankAccountNotFound)?;
        let note = match prechecked_note {
            Some(note) => note,
            None => matching::note(new.note.as_deref())
                .map_err(|error| ReconciliationError::Invalid(vec![error]))?,
        };
        let (lines, items) = match matching::prepare(
            &self.ledger,
            sql,
            scope,
            company_id,
            &account,
            &new.statement_line_ids,
            &new.entry_ids,
        )
        .await
        {
            Ok(found) => found,
            Err(
                error @ (ReconciliationError::Unauthorized
                | ReconciliationError::CompanyNotFound
                | ReconciliationError::Failed(_)),
            ) => return Err(error),
            Err(error) if can_read => return Err(error),
            Err(_) => return Err(ReconciliationError::BankAccountNotFound),
        };
        Ok((account, lines, items, note))
    }

    pub(crate) async fn record_match_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        account_id: i64,
        lines: &[StatementLine],
        items: &[LedgerItem],
        note: Option<String>,
    ) -> Result<Match> {
        let tenant = scope.tenant();
        let match_id = matching::insert(
            tx,
            tenant,
            company_id,
            people(scope),
            account_id,
            lines,
            items,
            note,
        )
        .await?;
        Ok(matching::find(tx.sql(), tenant, company_id, match_id)
            .await?
            .ok_or(Error::Internal)?)
    }

    pub async fn record_match(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        new: &NewMatch,
    ) -> Result<Match> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_MATCHES],
                "finance.reconciliation.match",
            )
            .await?;
        let (account, lines, items, note) = self
            .prepare_match_on(tx.sql(), scope, company_id, bank_account_id, new, true)
            .await?;
        let recorded = self
            .record_match_on(&mut tx, scope, company_id, account.id, &lines, &items, note)
            .await?;
        tx.commit().await?;
        Ok(recorded)
    }

    /// Unmatches a standing ordinary match with a required `reason`. The
    /// appended event makes its lines and entries available to match again
    /// (`finance.reconciliation.matches.manage`). A match that is not
    /// standing is `MatchNotStanding`, and one a finalised reconciliation
    /// counted is kept (`MatchFinalised`).
    pub async fn unmatch(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        match_id: i64,
        reason: Option<&str>,
    ) -> Result<Match> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_MATCHES],
                "finance.reconciliation.unmatch",
            )
            .await?;
        let unmatched = self
            .unmatch_on(&mut tx, scope, company_id, match_id, reason)
            .await?;
        tx.commit().await?;
        Ok(unmatched)
    }

    /// The unmatch on a transaction the caller commits. Rechecks the capability
    /// and the company lock inside that transaction.
    pub(crate) async fn unmatch_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        match_id: i64,
        reason: Option<&str>,
    ) -> Result<Match> {
        authorize(tx.sql(), scope, company_id, MANAGE_MATCHES).await?;
        bilibi_company::require_writable(tx.sql(), scope, company_id, true)
            .await
            .map_err(|error| match error {
                bilibi_company::WriteError::NotFound => ReconciliationError::CompanyNotFound,
                bilibi_company::WriteError::Archived => ReconciliationError::CompanyArchived,
                bilibi_company::WriteError::Access(error) => refusal(error),
                bilibi_company::WriteError::InUse
                | bilibi_company::WriteError::Stale
                | bilibi_company::WriteError::Invalid(_) => {
                    ReconciliationError::Failed(Error::Internal)
                }
            })?;
        let tenant = scope.tenant();
        let found = matching::find(tx.sql(), tenant, company_id, match_id)
            .await?
            .ok_or(ReconciliationError::MatchNotFound)?;
        matching::check_unmatch(tx.sql(), tenant, company_id, &found).await?;
        let reason = matching::unmatch_reason(reason)
            .map_err(|error| ReconciliationError::Invalid(vec![error]))?;
        matching::record_unmatch(
            &mut *tx,
            tenant,
            company_id,
            people(scope),
            found.id,
            reason,
        )
        .await?;
        matching::find(tx.sql(), tenant, company_id, found.id)
            .await?
            .ok_or(ReconciliationError::Failed(Error::Internal))
    }

    /// One match with its status, statement lines, entries and events
    /// (`finance.reconciliation.view`).
    pub async fn get_match(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        match_id: i64,
    ) -> Result<Match> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        matching::find(&**client, scope.tenant(), company_id, match_id)
            .await?
            .ok_or(ReconciliationError::MatchNotFound)
    }

    /// The bank account's matches, standing or not, oldest first
    /// (`finance.reconciliation.view` and `finance.ledger.view`).
    pub async fn list_matches(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        page: &PageOptions,
    ) -> Result<Vec<Match>> {
        let client = db.get().await.map_err(Error::from)?;
        self.list_matches_on(&**client, scope, company_id, bank_account_id, page)
            .await
    }

    pub(crate) async fn list_matches_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        page: &PageOptions,
    ) -> Result<Vec<Match>> {
        authorize_match_details(client, scope, company_id).await?;
        crate::bank_accounts::find(client, scope.tenant(), company_id, bank_account_id)
            .await?
            .ok_or(ReconciliationError::BankAccountNotFound)?;
        let (limit, after) = page.resolve()?;
        matching::list(
            client,
            scope.tenant(),
            company_id,
            bank_account_id,
            limit,
            after,
        )
        .await
    }

    /// The bank account's statement lines by date, statement and line, each
    /// with its statement number; `to` bounds the date
    /// (`finance.reconciliation.view`).
    pub async fn list_statement_lines(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        bank_account_id: i64,
        to: Option<Date>,
    ) -> Result<Vec<StatementLineItem>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        crate::bank_accounts::find(&**client, scope.tenant(), company_id, bank_account_id)
            .await?
            .ok_or(ReconciliationError::BankAccountNotFound)?;
        matching::statement_lines(
            &**client,
            scope.tenant(),
            company_id,
            bank_account_id,
            matching::Bounds {
                to,
                ..Default::default()
            },
        )
        .await
    }
}
