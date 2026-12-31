//! The book and its chart of accounts, starter charts included.
use crate::{
    account_change, accounts, agent_operations, authorize, bank_links, bookkeeping, books,
    chart_defaults, chart_template_preview, currency, duties, join, saved_templates, Account,
    AccountChange, AccountGroupChange, AccountType, Book, BookFigures, ChartTemplate,
    ChartTemplateApplied, ChartTemplatePreview, FieldError, Ledger, LedgerError, MinorUnits,
    NewAccount, NewAccountGroup, NewBook, Result, MANAGE_ACCOUNTS, VIEW,
};
use bilibi_database::{Change, Db, Error, MutationTransaction};
use bilibi_tenancy::Scope;

impl Ledger {
    /// The account types a chart of accounts classifies by.
    pub fn account_types() -> &'static [AccountType] {
        &AccountType::ALL
    }

    /// The company's book (`finance.ledger.view`), or `BookNotOpen` before
    /// [`Ledger::open_book`].
    pub async fn get_book(&self, db: &Db, scope: &Scope, company_id: i64) -> Result<Book> {
        let client = db.get().await.map_err(Error::from)?;
        self.get_book_on(&**client, scope, company_id).await
    }

    /// The same authorized book read on the caller's connection, so an owner
    /// holding the company lock never needs a second pool connection.
    pub async fn get_book_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Book> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        books::find(client, scope.tenant(), company_id)
            .await?
            .ok_or(LedgerError::BookNotOpen)
    }

    /// The book's currency and minor units for a record owner that holds its
    /// own Finance capability for the company but not `finance.ledger.view`
    /// (a sales-workflow person preparing a draft). `authority` is the
    /// caller's own capability and is decided here for that company; only the
    /// currency facts are returned, never an entry, figure or account.
    pub async fn book_figures_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        authority: &str,
    ) -> Result<BookFigures> {
        if !authority.starts_with("finance.") || authority == VIEW {
            return Err(LedgerError::InvalidOption);
        }
        agent_operations::authorize_on(client, scope, company_id, authority).await?;
        let book = books::find(client, scope.tenant(), company_id)
            .await?
            .ok_or(LedgerError::BookNotOpen)?;
        Ok(BookFigures {
            company_id: book.company_id,
            currency_code: book.currency_code,
            minor_units: book.minor_units,
        })
    }

    /// The chart on the caller's connection for a validation that needs only
    /// which accounts exist and may be posted to, decided under the caller's
    /// own Finance capability (see [`Ledger::book_figures_on`]). A person
    /// without `finance.ledger.view` is never shown the chart by this.
    pub async fn list_accounts_for_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        authority: &str,
    ) -> Result<Vec<Account>> {
        if !authority.starts_with("finance.") || authority == VIEW {
            return Err(LedgerError::InvalidOption);
        }
        agent_operations::authorize_on(client, scope, company_id, authority).await?;
        Ok(accounts::list(client, scope.tenant(), company_id).await?)
    }

    /// Opens the company's book once (`finance.ledger.accounts.manage`); a
    /// second call is `BookAlreadyOpen`. The new book is controlled from the
    /// start, and needs a second person to approve unless the company has
    /// saved otherwise.
    pub async fn open_book(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewBook,
    ) -> Result<Book> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_ACCOUNTS],
                "finance.ledger.open_book",
            )
            .await?;
        let book = Self::open_book_on(&mut tx, scope, company_id, new, None).await?;
        tx.commit().await?;
        Ok(book)
    }

    pub(crate) async fn open_book_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewBook,
        separation_required: Option<bool>,
    ) -> Result<Book> {
        join(tx, scope, company_id, MANAGE_ACCOUNTS).await?;
        let tenant = scope.tenant();
        if books::find(tx.sql(), tenant, company_id).await?.is_some() {
            return Err(LedgerError::BookAlreadyOpen);
        }
        let valid = books::validate(new).map_err(LedgerError::Invalid)?;
        if let Err(refused) = currency::choose_on(tx, scope, &valid.currency_code).await? {
            return Err(LedgerError::Invalid(vec![refused]));
        }
        let controlled = bookkeeping::controlled(tx.sql(), tenant, company_id).await?;
        // A saved separation setting stands. Only a company with none records
        // the one the person chose while opening the book.
        let saved = duties::latest_change(tx.sql(), tenant, company_id).await?;
        let record_self_approval = saved.is_none()
            && !duties::opening_required(
                tx.sql(),
                scope,
                company_id,
                saved.as_ref(),
                separation_required,
            )
            .await?;
        let actor = scope.user();
        let impersonator = scope.impersonator().map(|operator| operator.user());
        let book = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let (id, book) = books::insert(sql, tenant, company_id, &valid).await?;
                    let mut changes = vec![Change {
                        kind: "finance.ledger.book".into(),
                        id,
                        old: serde_json::Value::Null,
                        new: books::to_json(&book),
                    }];
                    if !controlled {
                        let (id, recorded) = bookkeeping::record(
                            sql,
                            tenant,
                            company_id,
                            actor,
                            impersonator,
                            true,
                            None,
                        )
                        .await?;
                        changes.push(Change {
                            kind: "finance.ledger.bookkeeping_change".into(),
                            id,
                            old: serde_json::Value::Null,
                            new: recorded,
                        });
                    }
                    if record_self_approval {
                        changes.push(
                            duties::record_change(
                                sql,
                                tenant,
                                company_id,
                                actor,
                                impersonator,
                                false,
                                2,
                                Some(duties::SELF_APPROVAL_REASON),
                            )
                            .await?,
                        );
                    }
                    Ok((book, changes))
                })
            })
            .await?;
        Ok(book)
    }

    /// The company's accounts, ordered by code (`finance.ledger.view`).
    pub async fn list_accounts(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<Account>> {
        let client = db.get().await.map_err(Error::from)?;
        self.list_accounts_on(&**client, scope, company_id).await
    }

    /// The same authorized chart read on the caller's connection. A record
    /// owner validates account choices while holding its company write lock.
    pub async fn list_accounts_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<Account>> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        Ok(accounts::list(client, scope.tenant(), company_id).await?)
    }

    /// The accounts linked to one of the company's active bank accounts
    /// (`finance.ledger.view`), as the modules that keep bank accounts report
    /// them (`BANK_LINKS`); empty when none is mounted. For the order of a
    /// list of choices ([`money_first`]), never a posting rule.
    pub async fn bank_linked_account_ids(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<i64>> {
        let client = db.get().await.map_err(Error::from)?;
        self.bank_linked_account_ids_on(&**client, scope, company_id)
            .await
    }

    /// Bank-linked choices on the caller's operation connection.
    pub async fn bank_linked_account_ids_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<i64>> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        Ok(bank_links::account_ids(client, scope.tenant(), company_id).await?)
    }

    /// Adds an account (`finance.ledger.accounts.manage`). `retained_earnings`
    /// designates an equity account as the one the year-end close moves
    /// profit into; designating another account later moves the designation.
    pub async fn create_account(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewAccount,
    ) -> Result<Account> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_ACCOUNTS],
                "finance.ledger.create_account",
            )
            .await?;
        let account = Self::create_account_on(&mut tx, scope, company_id, new).await?;
        tx.commit().await?;
        Ok(account)
    }

    pub(crate) async fn create_account_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewAccount,
    ) -> Result<Account> {
        join(tx, scope, company_id, MANAGE_ACCOUNTS).await?;
        let tenant = scope.tenant();
        let valid = accounts::validate_new(tx.sql(), tenant, company_id, new)
            .await?
            .map_err(LedgerError::Invalid)?;
        let account = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let mut changes = Vec::new();
                    if valid.retained_earnings {
                        if let Some((id, old, new)) =
                            accounts::release_designation(sql, tenant, company_id, None).await?
                        {
                            changes.push(account_change(id, old, new));
                        }
                    }
                    let account = accounts::insert(sql, tenant, company_id, &valid).await?;
                    changes.push(account_change(
                        account.id,
                        serde_json::Value::Null,
                        accounts::to_json(&account),
                    ));
                    Ok((account, changes))
                })
            })
            .await?;
        Ok(account)
    }

    /// Changes an account's name, parent, active flag or retained-earnings
    /// designation (`finance.ledger.accounts.manage`). A deactivated account
    /// takes no new postings and is deactivated only once its balance is
    /// zero; its history stays.
    pub async fn update_account(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        account_id: i64,
        change: &AccountChange,
    ) -> Result<Account> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_ACCOUNTS],
                "finance.ledger.update_account",
            )
            .await?;
        let account =
            Self::update_account_on(&mut tx, scope, company_id, account_id, change).await?;
        tx.commit().await?;
        Ok(account)
    }

    pub(crate) async fn update_account_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        account_id: i64,
        change: &AccountChange,
    ) -> Result<Account> {
        join(tx, scope, company_id, MANAGE_ACCOUNTS).await?;
        let tenant = scope.tenant();
        let current = accounts::find(tx.sql(), tenant, company_id, account_id)
            .await?
            .ok_or(LedgerError::AccountNotFound)?;
        let units = books::find(tx.sql(), tenant, company_id)
            .await?
            .map(|book| book.minor_units)
            .unwrap_or(MinorUnits(0));
        let next = accounts::validate_change(tx.sql(), tenant, company_id, &current, change, units)
            .await?
            .map_err(LedgerError::Invalid)?;
        let account = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let mut changes = Vec::new();
                    if next.retained_earnings && !current.retained_earnings {
                        if let Some((id, old, new)) =
                            accounts::release_designation(sql, tenant, company_id, Some(current.id))
                                .await?
                        {
                            changes.push(account_change(id, old, new));
                        }
                    }
                    let saved = accounts::update(sql, tenant, company_id, &next).await?;
                    changes.push(account_change(
                        saved.id,
                        accounts::to_json(&current),
                        accounts::to_json(&saved),
                    ));
                    Ok((saved, changes))
                })
            })
            .await?;
        Ok(account)
    }

    /// Adds an account group (`finance.ledger.accounts.manage`): a row of the
    /// chart that takes no postings and stands for the total of the accounts
    /// and groups under it. Its code is unique among the company's accounts
    /// and groups; its type and any enclosing group must match.
    pub async fn create_account_group(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewAccountGroup,
    ) -> Result<Account> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_ACCOUNTS],
                "finance.ledger.create_account_group",
            )
            .await?;
        let group = Self::create_account_group_on(&mut tx, scope, company_id, new).await?;
        tx.commit().await?;
        Ok(group)
    }

    pub(crate) async fn create_account_group_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewAccountGroup,
    ) -> Result<Account> {
        join(tx, scope, company_id, MANAGE_ACCOUNTS).await?;
        let tenant = scope.tenant();
        let valid = accounts::validate_new_group(tx.sql(), tenant, company_id, new)
            .await?
            .map_err(LedgerError::Invalid)?;
        let group = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let group = accounts::insert(sql, tenant, company_id, &valid).await?;
                    let change = account_change(
                        group.id,
                        serde_json::Value::Null,
                        accounts::to_json(&group),
                    );
                    Ok((group, vec![change]))
                })
            })
            .await?;
        Ok(group)
    }

    /// Changes an account group's name or the group it sits in
    /// (`finance.ledger.accounts.manage`). A group never sits under itself or
    /// anything under it.
    pub async fn update_account_group(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        group_id: i64,
        change: &AccountGroupChange,
    ) -> Result<Account> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_ACCOUNTS],
                "finance.ledger.update_account_group",
            )
            .await?;
        let group =
            Self::update_account_group_on(&mut tx, scope, company_id, group_id, change).await?;
        tx.commit().await?;
        Ok(group)
    }

    pub(crate) async fn update_account_group_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        group_id: i64,
        change: &AccountGroupChange,
    ) -> Result<Account> {
        join(tx, scope, company_id, MANAGE_ACCOUNTS).await?;
        let tenant = scope.tenant();
        let current = accounts::find(tx.sql(), tenant, company_id, group_id)
            .await?
            .ok_or(LedgerError::AccountNotFound)?;
        let next = accounts::validate_group_change(tx.sql(), tenant, company_id, &current, change)
            .await?
            .map_err(LedgerError::Invalid)?;
        let group = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let saved = accounts::update(sql, tenant, company_id, &next).await?;
                    let change = account_change(
                        saved.id,
                        accounts::to_json(&current),
                        accounts::to_json(&saved),
                    );
                    Ok((saved, vec![change]))
                })
            })
            .await?;
        Ok(group)
    }

    /// The starter charts a company may choose from, each with its rows.
    pub async fn chart_templates(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<ChartTemplate>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        saved_templates::all(&**client, scope.tenant()).await
    }

    /// What applying the starter chart `key` with the optional `sections`
    /// chosen to the company would do now (`finance.ledger.view`); `Invalid`
    /// for a key or section that names none.
    pub async fn preview_chart_template(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        key: &str,
        sections: &[String],
    ) -> Result<ChartTemplatePreview> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        chart_template_preview(&**client, scope.tenant(), company_id, key, sections).await
    }

    /// Creates the starter chart `key`'s core groups and accounts, and those
    /// of the optional `sections` chosen, in one transaction (`finance.ledger.accounts.manage`), for a company whose
    /// chart is empty. A chart with any account or group is never changed: it
    /// is refused, and so is a second application. The rows are the
    /// company's own afterwards; the template is not linked to them.
    pub async fn apply_chart_template(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        key: &str,
        sections: &[String],
    ) -> Result<ChartTemplateApplied> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_ACCOUNTS],
                "finance.ledger.apply_chart_template",
            )
            .await?;
        let applied =
            Self::apply_chart_template_on(&mut tx, scope, company_id, key, sections).await?;
        tx.commit().await?;
        Ok(applied)
    }

    pub(crate) async fn apply_chart_template_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        key: &str,
        sections: &[String],
    ) -> Result<ChartTemplateApplied> {
        join(tx, scope, company_id, MANAGE_ACCOUNTS).await?;
        let tenant = scope.tenant();
        let preview = chart_template_preview(tx.sql(), tenant, company_id, key, sections).await?;
        if !preview.applicable {
            return Err(LedgerError::Invalid(vec![FieldError::new(
                "base",
                format!(
                    "The chart already has {} account(s) or group(s). A starter chart applies only to an empty chart.",
                    preview.existing_rows
                ),
            )]));
        }
        let template = preview.template;
        let rows = template.rows.clone();
        let chosen = preview.chosen_sections;
        let key = template.key.clone();
        let defaults = template.defaults.clone();
        let (mut applied, accounts_made, ids) = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let mut ids: std::collections::BTreeMap<String, i64> = Default::default();
                    let mut accounts_made = Vec::new();
                    let mut changes = Vec::new();
                    let (mut groups, mut accounts_count) = (0, 0);
                    for row in &rows {
                        let valid = accounts::ValidAccount {
                            code: row.code.clone(),
                            name: row.name.clone(),
                            account_type: row.account_type,
                            parent_id: row.parent_code.as_deref().and_then(|c| ids.get(c).copied()),
                            is_group: row.is_group,
                            active: true,
                            retained_earnings: row.retained_earnings,
                        };
                        let account = accounts::insert(sql, tenant, company_id, &valid).await?;
                        ids.insert(row.code.clone(), account.id);
                        if row.is_group {
                            groups += 1;
                        } else {
                            accounts_count += 1;
                        }
                        changes.push(account_change(
                            account.id,
                            serde_json::Value::Null,
                            accounts::to_json(&account),
                        ));
                        accounts_made.push(account);
                    }
                    Ok((
                        (
                            ChartTemplateApplied {
                                key: template.key.clone(),
                                sections: chosen,
                                groups,
                                accounts: accounts_count,
                                defaults: Vec::new(),
                            },
                            accounts_made,
                            ids,
                        ),
                        changes,
                    ))
                })
            })
            .await?;
        let mut roles = std::collections::BTreeMap::new();
        for (role, code) in &defaults {
            if let Some(id) = ids.get(code) {
                roles.insert(role.clone(), *id);
            }
        }
        applied.defaults =
            chart_defaults::wire(tx, scope, company_id, &key, &roles, &accounts_made).await?;
        Ok(applied)
    }
}
