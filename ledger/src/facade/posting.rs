//! Posting, reading, previewing and reversing entries.
use crate::{
    accounts, agent_operations, authorize, bookkeeping, books, conversion, entries, entry_changes,
    join, line_currency, people, periods, postings, preview_lock, Book, Entry, EntryOwner,
    EntryQuery, FieldError, Ledger, LedgerError, NewEntry, PostOptions, PostingSubscription,
    Result, Reversal, POST_ENTRIES, VIEW,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use tokio_postgres::GenericClient;

impl Ledger {
    /// Posts a journal entry (`finance.ledger.entries.post`). It is refused
    /// with [`LedgerError::Invalid`] unless it has at least two lines, its
    /// debits equal its credits, and every line names an active account of the
    /// company with exactly one positive amount no finer than the book's minor
    /// units; `BookNotOpen` before the book is opened. The database numbers
    /// the entry (1, 2, 3, ... per company, never skipping) and stamps it.
    /// `options.owner` marks the entry as the one a module's record
    /// recognises, `settlement_account_ids` is the settlement exception to the
    /// active-account rule, and `allow_withdrawn_currencies` permits historical
    /// currencies retained by an already-saved record; an `owner` or id of
    /// another shape is `InvalidOption`. `options.copied` is set only by the
    /// import that copied the entry in: the late-recording control leaves that
    /// entry out, and a hand-entered entry leaves it false. The entry's date must fall in an open
    /// period: never in a closed or locked one (`entry_date falls in a closed period`),
    /// never before the first fiscal year (`is before the first fiscal
    /// year`), and, for a controlled company, never where no period exists.
    pub async fn post_entry(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewEntry,
        options: &PostOptions,
    ) -> Result<Entry> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[POST_ENTRIES],
                "finance.ledger.post_entry",
            )
            .await?;
        let entry = self
            .post_entry_in(&mut tx, scope, company_id, new, options)
            .await?;
        tx.commit().await?;
        Ok(entry)
    }

    /// Validate a proposed owned posting on the caller's review connection,
    /// without allocating an identity or number. Requires posting authority,
    /// not view. The deterministic JSON contains the normalized entry, book,
    /// referenced accounts and posting controls; compare it again at execution.
    /// For a record not yet allocated, pass no owner and describe its future
    /// ownership in the caller's review. The real post still checks that owner.
    pub async fn preview_post_entry_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        new: &NewEntry,
        options: &PostOptions,
    ) -> Result<serde_json::Value> {
        preview_lock(client, scope, company_id, POST_ENTRIES).await?;
        let tenant = scope.tenant();
        let (book, valid) = prepare_post(client, scope, company_id, new, options).await?;
        let calendar = periods::state(client, tenant, company_id).await?;
        let period = calendar
            .periods()
            .find(|p| p.start_date <= valid.entry_date && valid.entry_date <= p.end_date);
        Ok(serde_json::json!({
            "book":book,"entry":valid,
            "accounts":accounts::list(client,tenant,company_id).await?.into_iter().filter(|a|new.lines.iter().any(|l|l.account_id==a.id)).collect::<Vec<_>>(),
            "period":period,
            "bookkeeping":bookkeeping::latest(client,tenant,company_id).await?,
            "settlement_account_ids":options.settlement_account_ids,
            "allow_withdrawn_currencies":options.allow_withdrawn_currencies,
        }))
    }

    /// Preview the owner's correction on the handed review connection. Uses
    /// the same owner, date, period and double-reversal checks as execution;
    /// returns the original and normalized mirror with its posting controls.
    /// Like the correction itself, this does not require ledger view.
    pub async fn preview_reverse_owned_entry_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        entry_id: i64,
        owner: &EntryOwner,
        reversal: &Reversal,
    ) -> Result<serde_json::Value> {
        preview_lock(client, scope, company_id, POST_ENTRIES).await?;
        if !entries::owner_valid(owner) {
            return Err(LedgerError::InvalidOption);
        }
        let tenant = scope.tenant();
        let (book, original, valid) =
            prepare_reverse(client, scope, company_id, entry_id, Some(owner), reversal).await?;
        let calendar = periods::state(client, tenant, company_id).await?;
        let period = calendar
            .periods()
            .find(|p| p.start_date <= valid.entry_date && valid.entry_date <= p.end_date);
        Ok(serde_json::json!({
            "book":book,"original":original,"entry":valid,
            "accounts":accounts::list(client,tenant,company_id).await?.into_iter().filter(|a|original.lines.iter().any(|l|l.account_id==a.id)).collect::<Vec<_>>(),
            "period":period,
            "bookkeeping":bookkeeping::latest(client,tenant,company_id).await?,
        }))
    }

    /// Posts inside the record owner's audited transaction, leaving commit
    /// to that owner so its record and the entry stand or fall together.
    /// Applies the same authorization, company lock and validation as
    /// [`Ledger::post_entry`]; never call the standalone method while holding
    /// the company lock on another connection.
    pub async fn post_entry_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewEntry,
        options: &PostOptions,
    ) -> Result<Entry> {
        join(tx, scope, company_id, POST_ENTRIES).await?;
        let tenant = scope.tenant();
        let (book, valid) = prepare_post(tx.sql(), scope, company_id, new, options).await?;
        line_currency::mark_used_on(tx, scope, &book.currency_code, &valid).await?;
        let actor = scope.user();
        let impersonator = scope.impersonator().map(|operator| operator.user());
        let entry = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let posted = entries::insert(
                        sql,
                        tenant,
                        company_id,
                        &book.currency_code,
                        actor,
                        impersonator,
                        &valid,
                    )
                    .await?;
                    let entry = posted.entry.clone();
                    Ok((entry, entry_changes(posted)))
                })
            })
            .await?;
        Ok(entry)
    }

    /// One posted entry with its lines (`finance.ledger.view`), or
    /// `EntryNotFound` for a missing id or another company's.
    pub async fn get_entry(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        entry_id: i64,
    ) -> Result<Entry> {
        let client = db.get().await.map_err(Error::from)?;
        self.get_entry_on(&**client, scope, company_id, entry_id)
            .await
    }

    /// Authorized entry read on the caller's connection, including inside a
    /// sibling write holding the company lock. Never acquire a second pool slot.
    pub async fn get_entry_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        entry_id: i64,
    ) -> Result<Entry> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        entries::find(client, scope.tenant(), company_id, entry_id)
            .await?
            .ok_or(LedgerError::EntryNotFound)
    }

    /// Posted entries with their lines, ordered by entry date and then id
    /// (`finance.ledger.view`). A caller pages by passing the last returned
    /// entry's date and id as `after` until fewer than `limit` come back;
    /// `exclude_closing` leaves out year-end closing entries and their
    /// reversals. An out-of-range option is `InvalidOption`.
    pub async fn list_entries(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: &EntryQuery,
    ) -> Result<Vec<Entry>> {
        let client = db.get().await.map_err(Error::from)?;
        self.list_entries_on(&**client, scope, company_id, query)
            .await
    }

    /// Authorized [`Ledger::list_entries`] on the caller's connection,
    /// including inside a sibling write holding the company lock. Never
    /// acquire a second pool slot.
    pub async fn list_entries_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        query: &EntryQuery,
    ) -> Result<Vec<Entry>> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        entries::list(client, scope.tenant(), company_id, query).await
    }

    pub async fn latest_account_entry_number_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        account_id: i64,
        through: Date,
    ) -> Result<i64> {
        authorize(client, scope, company_id, VIEW).await?;
        Ok(entries::latest_account_entry_number(
            client,
            scope.tenant(),
            company_id,
            account_id,
            through,
        )
        .await?)
    }

    /// Subscribes to the company's postings (`finance.ledger.view`). After
    /// the transaction that posts an entry commits, the subscription hears
    /// [`PostingEvent::Posted`] for it, from any process; a rolled-back post
    /// announces nothing, and a post inside a caller's own transaction is
    /// announced when that transaction commits. A notice carries no figures:
    /// read them through this facade, which authorizes the read afresh. The
    /// subscription listens before this returns, so it hears every posting
    /// committed after.
    pub async fn subscribe_postings(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<PostingSubscription> {
        {
            let client = db.get().await.map_err(Error::from)?;
            authorize(&**client, scope, company_id, VIEW).await?;
        }
        db.release();
        let receiver = self
            .postings
            .subscribe(postings::CHANNEL)
            .await
            .map_err(|_| LedgerError::NoticesUnavailable)?;
        Ok(PostingSubscription {
            tenant: scope.tenant(),
            company_id,
            receiver,
        })
    }

    /// Posts the reversal of a manual entry (`finance.ledger.entries.post`):
    /// the same accounts and amounts with debits and credits swapped, dated
    /// `reversal.entry_date`, not before the original's (`entry_date cannot be
    /// before the reversed entry's date`). An entry is reversed at most once
    /// (`AlreadyReversed`), and a reversal is not itself reversed
    /// (`ReversalNotReversible`): post a new entry instead. Accounts
    /// deactivated since the original still take its reversal, but its date
    /// must fall in an open period, as a new entry's does. A year-end closing
    /// entry is reversed only by [`Ledger::reopen_fiscal_year`]
    /// (`ClosingEntry`). An entry another module owns is
    /// [`LedgerError::OwnedBy`]: correct it through that module, which records
    /// its own reversal and calls [`Ledger::reverse_owned_entry`].
    pub async fn reverse_entry(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        entry_id: i64,
        reversal: &Reversal,
    ) -> Result<Entry> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[POST_ENTRIES],
                "finance.ledger.reverse_entry",
            )
            .await?;
        let entry = reverse(&mut tx, scope, company_id, entry_id, None, reversal).await?;
        tx.commit().await?;
        Ok(entry)
    }

    /// The owner's correction path (`finance.ledger.entries.post`): posts the
    /// reversal of an entry the calling module posted with `owner` (the same
    /// module and record as [`PostOptions::owner`]), as
    /// [`Ledger::reverse_entry`] does for a manual entry and with the same
    /// refusals. The owner calls it inside the transaction that records its own
    /// reversal (a payment reversal, a cancellation), so both stand or
    /// neither; it authorizes and takes the company lock on that transaction,
    /// and leaves the commit to the owner. The reversal carries the same owner.
    /// An entry owned by another module or record is `NotTheOwner`, a manual
    /// entry `NotOwned`, and an `owner` of another shape `InvalidOption`.
    ///
    /// Only the owning module calls this, from its own correction path; use
    /// [`Ledger::reverse_entry`] for a manual entry.
    pub async fn reverse_owned_entry(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        entry_id: i64,
        owner: &EntryOwner,
        reversal: &Reversal,
    ) -> Result<Entry> {
        // Authorized first, as Bilimbi's `write/4` is: a caller out of reach
        // learns nothing about the owner it passed.
        join(tx, scope, company_id, POST_ENTRIES).await?;
        if !entries::owner_valid(owner) {
            return Err(LedgerError::InvalidOption);
        }
        reverse(tx, scope, company_id, entry_id, Some(owner), reversal).await
    }
}

/// Posts the reversal of `entry_id` inside a write that already authorized
/// and locked: `owner` is `None` for a manual entry's reversal and the
/// owner's own record for [`Ledger::reverse_owned_entry`].
pub(crate) async fn reverse(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    entry_id: i64,
    owner: Option<&EntryOwner>,
    reversal: &Reversal,
) -> Result<Entry> {
    let tenant = scope.tenant();
    let (book, _, valid) =
        prepare_reverse(tx.sql(), scope, company_id, entry_id, owner, reversal).await?;
    let (actor, impersonator) = people(scope);
    let entry = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let posted = entries::insert(
                    sql,
                    tenant,
                    company_id,
                    &book.currency_code,
                    actor,
                    impersonator,
                    &valid,
                )
                .await?;
                let entry = posted.entry.clone();
                Ok((entry, entry_changes(posted)))
            })
        })
        .await?;
    Ok(entry)
}

/// Shared posting preparation for execution and owner previews; never inserts.
pub(crate) async fn prepare_post(
    client: &dyn bilibi_agent_api::OperationClient,
    scope: &Scope,
    company_id: i64,
    new: &NewEntry,
    options: &PostOptions,
) -> Result<(Book, entries::ValidEntry)> {
    let tenant = scope.tenant();
    if options
        .owner
        .as_ref()
        .is_some_and(|owner| !entries::owner_valid(owner))
        || options.settlement_account_ids.iter().any(|id| *id < 1)
    {
        return Err(LedgerError::InvalidOption);
    }
    let book = books::find(client, tenant, company_id)
        .await?
        .ok_or(LedgerError::BookNotOpen)?;
    let currency_policy = if options.allow_withdrawn_currencies {
        line_currency::CurrencyPolicy::AllowWithdrawn
    } else {
        line_currency::CurrencyPolicy::CurrentOnly
    };
    let mut valid = entries::validate(
        client,
        scope,
        company_id,
        &book,
        new,
        options.owner.as_ref(),
        entries::Inactive::Listed(&options.settlement_account_ids),
        currency_policy,
        true,
    )
    .await?
    .map_err(LedgerError::Invalid)?;
    // Only the caller that is the import sets this. Validation never does.
    valid.copied = options.copied;
    Ok((book, valid))
}

pub(crate) async fn prepare_reverse(
    client: &dyn bilibi_agent_api::OperationClient,
    scope: &Scope,
    company_id: i64,
    entry_id: i64,
    owner: Option<&EntryOwner>,
    reversal: &Reversal,
) -> Result<(Book, Entry, entries::ValidEntry)> {
    let tenant = scope.tenant();
    let book = books::find(client, tenant, company_id)
        .await?
        .ok_or(LedgerError::BookNotOpen)?;
    let original = entries::find(client, tenant, company_id, entry_id)
        .await?
        .ok_or(LedgerError::EntryNotFound)?;
    if original.reverses_entry_id.is_some() {
        return Err(LedgerError::ReversalNotReversible);
    }
    if original.reversed_by_entry_id.is_some() {
        return Err(LedgerError::AlreadyReversed);
    }
    conversion::refuse_recognized_reversal(client, tenant, company_id, original.id).await?;
    if periods::closing_entry(client, company_id, original.id).await? {
        return Err(LedgerError::ClosingEntry);
    }
    match (&original.owner, owner) {
        (Some(owned), None) => return Err(LedgerError::OwnedBy(owned.clone())),
        (None, Some(_)) => return Err(LedgerError::NotOwned),
        (Some(owned), Some(owner)) if owned != owner => return Err(LedgerError::NotTheOwner),
        _ => {}
    }
    let new = NewEntry {
        reference: reversal.reference.clone(),
        ..entries::mirror(&original, reversal.entry_date, reversal.description.clone())
    };
    let validated = entries::validate(
        client,
        scope,
        company_id,
        &book,
        &new,
        None,
        entries::Inactive::Any,
        line_currency::CurrencyPolicy::AllowWithdrawn,
        false,
    )
    .await?;
    let valid = if reversal.entry_date < original.entry_date {
        let early = FieldError::new("entry_date", "cannot be before the reversed entry's date");
        let mut errors = validated.err().unwrap_or_default();
        errors.insert(0, early);
        return Err(LedgerError::Invalid(errors));
    } else {
        validated
            .map_err(LedgerError::Invalid)?
            .reversing(&original)
    };
    Ok((book, original, valid))
}
