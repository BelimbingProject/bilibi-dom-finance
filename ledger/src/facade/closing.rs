//! Fiscal years and closing, reopening and locking.
use crate::{
    accounts, agent_operations, authorize, books, closing_lines, dates, duties, duties_reopen,
    entries, entry_changes, fiscal_year, inventory_accounting, join, line_currency, people,
    periods, ClosingAction, ClosingEvent, FiscalYear, Ledger, LedgerError, NewEntry, NewFiscalYear,
    Period, PeriodStatus, Reopen, Result, YearClose, YearStatus, LOCK_PERIODS, MANAGE_PERIODS,
    POST_ENTRIES, REOPEN_PERIODS, VIEW,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_tenancy::Scope;

impl Ledger {
    /// Opens the company's next fiscal year (`finance.ledger.periods.manage`)
    /// and divides it into calendar-month periods, all open. The first year
    /// may start on any month; each later year starts the day after the
    /// previous one ends. Once a company has a fiscal year, no entry is posted
    /// before the first. `BookNotOpen` before the book is opened.
    pub async fn open_fiscal_year(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewFiscalYear,
    ) -> Result<FiscalYear> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_PERIODS],
                "finance.ledger.open_fiscal_year",
            )
            .await?;
        let year = Self::open_fiscal_year_on(&mut tx, scope, company_id, new).await?;
        tx.commit().await?;
        Ok(year)
    }

    pub(crate) async fn open_fiscal_year_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewFiscalYear,
    ) -> Result<FiscalYear> {
        join(tx, scope, company_id, MANAGE_PERIODS).await?;
        let tenant = scope.tenant();
        books::find(tx.sql(), tenant, company_id)
            .await?
            .ok_or(LedgerError::BookNotOpen)?;
        let state = periods::state(tx.sql(), tenant, company_id).await?;
        let dates =
            periods::validate_year(state.years.last(), new).map_err(LedgerError::Invalid)?;
        let (actor, impersonator) = people(scope);
        let year_id = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    periods::insert_year(sql, tenant, company_id, actor, impersonator, dates).await
                })
            })
            .await?;
        let year = fiscal_year(tx.sql(), tenant, company_id, year_id).await?;
        Ok(year)
    }

    /// The company's fiscal years in date order, each with its status, its
    /// closing entry while closed, and its periods with theirs
    /// (`finance.ledger.view`).
    pub async fn list_fiscal_years(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<FiscalYear>> {
        let client = db.get().await.map_err(Error::from)?;
        self.list_fiscal_years_on(&**client, scope, company_id)
            .await
    }

    /// Authorized period states on the caller's connection, including its writes.
    pub async fn list_fiscal_years_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<FiscalYear>> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        Ok(periods::state(client, scope.tenant(), company_id)
            .await?
            .years)
    }

    /// One fiscal year, as [`Ledger::list_fiscal_years`] shows it
    /// (`finance.ledger.view`), or `FiscalYearNotFound`.
    pub async fn get_fiscal_year(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        fiscal_year_id: i64,
    ) -> Result<FiscalYear> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        fiscal_year(&**client, scope.tenant(), company_id, fiscal_year_id).await
    }

    /// The fiscal year's closing log, oldest first: every close, reopen and
    /// lock of the year and of its periods, with its reason, who recorded it
    /// and when (`finance.ledger.view`). The company's events are numbered
    /// 1, 2, 3, ... without gaps.
    pub async fn list_closing_events(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        fiscal_year_id: i64,
    ) -> Result<Vec<ClosingEvent>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        let tenant = scope.tenant();
        fiscal_year(&**client, tenant, company_id, fiscal_year_id).await?;
        Ok(periods::events(&**client, tenant, company_id, fiscal_year_id).await?)
    }

    /// Closes an open period with an optional `reason`
    /// (`finance.ledger.periods.manage`): no entry is posted into it until it
    /// reopens. Mapped inventory cost events in that period are posted first
    /// (requiring `finance.ledger.entries.post` when batches will post), and
    /// closing refuses with `UnpostedInventoryEvents` while unposted inventory
    /// events remain. Periods close in date order (`EarlierPeriodOpen`), and a
    /// year's last period closes only with the year (`ClosesWithFiscalYear`).
    pub async fn close_period(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        period_id: i64,
        reason: Option<&str>,
    ) -> Result<Period> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_PERIODS],
                "finance.ledger.close_period",
            )
            .await?;
        let period = Self::close_period_on(&mut tx, scope, company_id, period_id, reason).await?;
        tx.commit().await?;
        Ok(period)
    }

    pub(crate) async fn close_period_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        period_id: i64,
        reason: Option<&str>,
    ) -> Result<Period> {
        join(tx, scope, company_id, MANAGE_PERIODS).await?;
        let state = periods::state(tx.sql(), scope.tenant(), company_id).await?;
        let period = state.period(period_id).ok_or(LedgerError::PeriodNotFound)?;
        let (previous, _) = state.neighbours(period_id);
        if period.status != PeriodStatus::Open {
            return Err(LedgerError::PeriodNotOpen);
        }
        if previous.is_some_and(|previous| previous.status == PeriodStatus::Open) {
            return Err(LedgerError::EarlierPeriodOpen);
        }
        if state.year(period.fiscal_year_id).is_some_and(|year| {
            year.end_date == period.end_date && year.status != YearStatus::Closed
        }) {
            return Err(LedgerError::ClosesWithFiscalYear);
        }
        let reason = periods::reason(reason, None).map_err(LedgerError::Invalid)?;
        let period = period.clone();
        let ym = format!(
            "{:04}-{:02}",
            period.start_date.year(),
            period.start_date.month()
        );
        let month_label = dates::month(period.start_date);
        inventory_accounting::post_period_on(tx, scope, company_id, &ym, &month_label).await?;
        Self::change_period(
            scope,
            company_id,
            tx,
            period,
            ClosingAction::Close,
            reason,
            None,
        )
        .await
    }

    /// Reopens a closed period with a `reason` (`finance.ledger.periods.reopen`),
    /// so entries post into it again. Periods reopen in reverse date order
    /// (`LaterPeriodClosed`); a locked period never reopens (`PeriodLocked`),
    /// and a closed fiscal year's periods reopen only after
    /// [`Ledger::reopen_fiscal_year`] (`FiscalYearClosed`). The reopen
    /// overrides a close, so it is also recorded as an approval exception.
    pub async fn reopen_period(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        period_id: i64,
        reason: &str,
    ) -> Result<Period> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[REOPEN_PERIODS],
                "finance.ledger.reopen_period",
            )
            .await?;
        let period = Self::reopen_period_on(&mut tx, scope, company_id, period_id, reason).await?;
        tx.commit().await?;
        Ok(period)
    }

    pub(crate) async fn reopen_period_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        period_id: i64,
        reason: &str,
    ) -> Result<Period> {
        join(tx, scope, company_id, REOPEN_PERIODS).await?;
        let state = periods::state(tx.sql(), scope.tenant(), company_id).await?;
        let period = state.period(period_id).ok_or(LedgerError::PeriodNotFound)?;
        let (_, next) = state.neighbours(period_id);
        match period.status {
            PeriodStatus::Locked => return Err(LedgerError::PeriodLocked),
            PeriodStatus::Open => return Err(LedgerError::PeriodNotClosed),
            PeriodStatus::Closed => {}
        }
        if state
            .year(period.fiscal_year_id)
            .is_some_and(|year| year.status == YearStatus::Closed)
        {
            return Err(LedgerError::FiscalYearClosed);
        }
        if next.is_some_and(|next| next.status != PeriodStatus::Open) {
            return Err(LedgerError::LaterPeriodClosed);
        }
        let reason = periods::reason(Some(reason), Some("is required to reopen"))
            .map_err(LedgerError::Invalid)?;
        let period = period.clone();
        let exception = duties_reopen(
            "period",
            "Period",
            period.id,
            period.start_date,
            period.end_date,
        );
        Self::change_period(
            scope,
            company_id,
            tx,
            period,
            ClosingAction::Reopen,
            reason,
            Some(exception),
        )
        .await
    }

    /// Locks a closed period for good with an optional `reason`
    /// (`finance.ledger.periods.lock`): it never reopens. Periods lock in date
    /// order (`EarlierPeriodUnlocked`).
    pub async fn lock_period(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        period_id: i64,
        reason: Option<&str>,
    ) -> Result<Period> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[LOCK_PERIODS],
                "finance.ledger.lock_period",
            )
            .await?;
        let period = Self::lock_period_on(&mut tx, scope, company_id, period_id, reason).await?;
        tx.commit().await?;
        Ok(period)
    }

    pub(crate) async fn lock_period_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        period_id: i64,
        reason: Option<&str>,
    ) -> Result<Period> {
        join(tx, scope, company_id, LOCK_PERIODS).await?;
        let state = periods::state(tx.sql(), scope.tenant(), company_id).await?;
        let period = state.period(period_id).ok_or(LedgerError::PeriodNotFound)?;
        let (previous, _) = state.neighbours(period_id);
        match period.status {
            PeriodStatus::Locked => return Err(LedgerError::PeriodLocked),
            PeriodStatus::Open => return Err(LedgerError::PeriodNotClosed),
            PeriodStatus::Closed => {}
        }
        if previous.is_some_and(|previous| previous.status != PeriodStatus::Locked) {
            return Err(LedgerError::EarlierPeriodUnlocked);
        }
        let reason = periods::reason(reason, None).map_err(LedgerError::Invalid)?;
        let period = period.clone();
        Self::change_period(
            scope,
            company_id,
            tx,
            period,
            ClosingAction::Lock,
            reason,
            None,
        )
        .await
    }

    /// Closes a fiscal year (`finance.ledger.periods.manage` and
    /// `finance.ledger.entries.post`). Before computing closing balances, it
    /// posts mapped inventory cost events in the year's open periods and
    /// refuses with `UnpostedInventoryEvents` if any unposted inventory events
    /// remain. It posts the closing entry, dated the
    /// year's last day, that brings every income and expense account's
    /// balance for the year to zero against the company's retained-earnings
    /// account (`NoRetainedEarningsAccount` until an active equity account is
    /// designated). Each of those lines keeps the dimension values of the
    /// balance it closes, and the entry is checked like any other posting.
    /// Reopening copies those values onto the reversal. The close then closes
    /// the year and every period of it still open.
    /// A year with no income or expense balance closes with no entry. The
    /// previous year must be closed first (`EarlierPeriodOpen`). Closing a
    /// closed year again returns it unchanged; only
    /// [`Ledger::reopen_fiscal_year`] undoes it.
    pub async fn close_fiscal_year(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        fiscal_year_id: i64,
        close: &YearClose,
    ) -> Result<FiscalYear> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_PERIODS, POST_ENTRIES],
                "finance.ledger.close_fiscal_year",
            )
            .await?;
        let year =
            Self::close_fiscal_year_on(&mut tx, scope, company_id, fiscal_year_id, close).await?;
        tx.commit().await?;
        Ok(year)
    }

    pub(crate) async fn close_fiscal_year_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        fiscal_year_id: i64,
        close: &YearClose,
    ) -> Result<FiscalYear> {
        join(tx, scope, company_id, MANAGE_PERIODS).await?;
        authorize(tx.sql(), scope, company_id, POST_ENTRIES).await?;
        let tenant = scope.tenant();
        let book = books::find(tx.sql(), tenant, company_id)
            .await?
            .ok_or(LedgerError::BookNotOpen)?;
        let state = periods::state(tx.sql(), tenant, company_id).await?;
        let year = state
            .year(fiscal_year_id)
            .ok_or(LedgerError::FiscalYearNotFound)?
            .clone();
        if year.status == YearStatus::Closed {
            return Ok(year);
        }
        let open: Vec<Period> = year
            .periods
            .iter()
            .filter(|period| period.status == PeriodStatus::Open)
            .cloned()
            .collect();
        let first_open = open
            .first()
            .map(|period| period.id)
            .ok_or(Error::Internal)?;
        if state
            .neighbours(first_open)
            .0
            .is_some_and(|previous| previous.status == PeriodStatus::Open)
        {
            return Err(LedgerError::EarlierPeriodOpen);
        }
        let account = accounts::list(tx.sql(), tenant, company_id)
            .await?
            .into_iter()
            .find(|account| account.retained_earnings && account.active)
            .ok_or(LedgerError::NoRetainedEarningsAccount)?;
        inventory_accounting::require_closed_periods_posted(tx.sql(), tenant, company_id, &year)
            .await?;
        for p in &open {
            let ym = format!("{:04}-{:02}", p.start_date.year(), p.start_date.month());
            let month_label = dates::month(p.start_date);
            inventory_accounting::post_period_on(tx, scope, company_id, &ym, &month_label).await?;
        }
        let balances = periods::closing_balances(tx.sql(), tenant, company_id, &year).await?;
        let closing = if balances.is_empty() {
            None
        } else {
            let new = NewEntry {
                entry_date: year.end_date,
                description: close.description.clone().unwrap_or_else(|| {
                    format!("Close fiscal year {} to {}", year.start_date, year.end_date)
                }),
                reference: close.reference.clone(),
                lines: closing_lines(&balances, account.id),
            };
            Some(
                entries::validate(
                    tx.sql(),
                    scope,
                    company_id,
                    &book,
                    &new,
                    None,
                    entries::Inactive::Any,
                    line_currency::CurrencyPolicy::AllowWithdrawn,
                    true,
                )
                .await?
                .map_err(LedgerError::Invalid)?,
            )
        };
        let (actor, impersonator) = people(scope);
        let currency = book.currency_code.clone();
        let account_id = account.id;
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                let mut entry_id = None;
                if let Some(closing) = closing {
                    let posted = entries::insert(
                        sql,
                        tenant,
                        company_id,
                        &currency,
                        actor,
                        impersonator,
                        &closing,
                    )
                    .await?;
                    entry_id = Some(posted.entry.id);
                    changes.extend(entry_changes(posted));
                }
                let mut events = vec![periods::NewEvent {
                    fiscal_year_id,
                    period_id: None,
                    action: ClosingAction::Close,
                    reason: None,
                    entry_id,
                    retained_earnings_account_id: Some(account_id),
                }];
                events.extend(open.iter().map(|period| periods::NewEvent {
                    fiscal_year_id,
                    period_id: Some(period.id),
                    action: ClosingAction::Close,
                    reason: None,
                    entry_id: None,
                    retained_earnings_account_id: None,
                }));
                for event in &events {
                    changes.push(
                        periods::record_event(sql, tenant, company_id, actor, impersonator, event)
                            .await?,
                    );
                }
                Ok(((), changes))
            })
        })
        .await?;
        let year = fiscal_year(tx.sql(), tenant, company_id, fiscal_year_id).await?;
        Ok(year)
    }

    /// Reopens a closed fiscal year with a `reason` (`finance.ledger.periods.reopen`
    /// and `finance.ledger.entries.post`): it reopens the year and its last
    /// period and reverses the closing entry on the year's last day; the
    /// year's other periods stay closed until each is reopened. A year whose
    /// last period is locked never reopens (`PeriodLocked`), and a year
    /// reopens only while the next year's periods are all open
    /// (`LaterPeriodClosed`). The reopen is recorded as an approval exception.
    pub async fn reopen_fiscal_year(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        fiscal_year_id: i64,
        reason: &str,
    ) -> Result<FiscalYear> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[REOPEN_PERIODS, POST_ENTRIES],
                "finance.ledger.reopen_fiscal_year",
            )
            .await?;
        let year =
            Self::reopen_fiscal_year_on(&mut tx, scope, company_id, fiscal_year_id, reason).await?;
        tx.commit().await?;
        Ok(year)
    }

    pub(crate) async fn reopen_fiscal_year_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        fiscal_year_id: i64,
        reason: &str,
    ) -> Result<FiscalYear> {
        join(tx, scope, company_id, REOPEN_PERIODS).await?;
        authorize(tx.sql(), scope, company_id, POST_ENTRIES).await?;
        let tenant = scope.tenant();
        let book = books::find(tx.sql(), tenant, company_id)
            .await?
            .ok_or(LedgerError::BookNotOpen)?;
        let state = periods::state(tx.sql(), tenant, company_id).await?;
        let year = state
            .year(fiscal_year_id)
            .ok_or(LedgerError::FiscalYearNotFound)?
            .clone();
        let last = year.periods.last().cloned().ok_or(Error::Internal)?;
        let (_, next) = state.neighbours(last.id);
        if year.status == YearStatus::Open {
            return Err(LedgerError::FiscalYearNotClosed);
        }
        if last.status == PeriodStatus::Locked {
            return Err(LedgerError::PeriodLocked);
        }
        if next.is_some_and(|next| next.status != PeriodStatus::Open) {
            return Err(LedgerError::LaterPeriodClosed);
        }
        let reason = periods::reason(Some(reason), Some("is required to reopen"))
            .map_err(LedgerError::Invalid)?
            .unwrap_or_default();
        // The closing entry's reversal is decided before anything is written
        // (Bilimbi's one `write` rolls a refused reversal back with the
        // events), as the year's last period will stand once reopened.
        let reversal = match year.closing_entry_id {
            Some(entry_id) => {
                let original = entries::find(tx.sql(), tenant, company_id, entry_id)
                    .await?
                    .ok_or(Error::Internal)?;
                let new = entries::mirror(
                    &original,
                    year.end_date,
                    format!(
                        "Reopen fiscal year {} to {}",
                        year.start_date, year.end_date
                    ),
                );
                let closed = fiscal_year(tx.sql(), tenant, company_id, fiscal_year_id).await?;
                Some(
                    entries::validate_reopening(tx.sql(), scope, company_id, &book, &new, &closed)
                        .await?
                        .map_err(LedgerError::Invalid)?
                        .reversing(&original),
                )
            }
            None => None,
        };
        let (actor, impersonator) = people(scope);
        let events_reason = reason.clone();
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                for period_id in [None, Some(last.id)] {
                    changes.push(
                        periods::record_event(
                            sql,
                            tenant,
                            company_id,
                            actor,
                            impersonator,
                            &periods::NewEvent {
                                fiscal_year_id,
                                period_id,
                                action: ClosingAction::Reopen,
                                reason: Some(events_reason.clone()),
                                entry_id: None,
                                retained_earnings_account_id: None,
                            },
                        )
                        .await?,
                    );
                }
                Ok(((), changes))
            })
        })
        .await?;
        let exception = duties_reopen(
            "fiscal_year",
            "Fiscal year",
            year.id,
            year.start_date,
            year.end_date,
        );
        let currency = book.currency_code.clone();
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                if let Some(reversal) = reversal {
                    let posted = entries::insert(
                        sql,
                        tenant,
                        company_id,
                        &currency,
                        actor,
                        impersonator,
                        &reversal,
                    )
                    .await?;
                    changes.extend(entry_changes(posted));
                }
                changes.push(
                    duties::record_override(
                        sql,
                        tenant,
                        company_id,
                        actor,
                        impersonator,
                        &exception.with_reason(&reason),
                    )
                    .await?,
                );
                Ok(((), changes))
            })
        })
        .await?;
        let year = fiscal_year(tx.sql(), tenant, company_id, fiscal_year_id).await?;
        Ok(year)
    }

    /// Records the period's event (and, for a reopen, its approval
    /// exception) and returns the period with the status it now has.
    pub(crate) async fn change_period(
        scope: &Scope,
        company_id: i64,
        tx: &mut MutationTransaction<'_>,
        period: Period,
        action: ClosingAction,
        reason: Option<String>,
        exception: Option<Reopen>,
    ) -> Result<Period> {
        let tenant = scope.tenant();
        let (actor, impersonator) = people(scope);
        let event = periods::NewEvent {
            fiscal_year_id: period.fiscal_year_id,
            period_id: Some(period.id),
            action,
            reason,
            entry_id: None,
            retained_earnings_account_id: None,
        };
        let changed = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let mut changes = vec![
                        periods::record_event(sql, tenant, company_id, actor, impersonator, &event)
                            .await?,
                    ];
                    if let (Some(exception), Some(reason)) = (exception, event.reason.as_deref()) {
                        changes.push(
                            duties::record_override(
                                sql,
                                tenant,
                                company_id,
                                actor,
                                impersonator,
                                &exception.with_reason(reason),
                            )
                            .await?,
                        );
                    }
                    Ok((
                        Period {
                            status: action.status_after(),
                            ..period
                        },
                        changes,
                    ))
                })
            })
            .await?;
        Ok(changed)
    }
}
