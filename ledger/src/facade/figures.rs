//! Summed figures and the auditor's evidence.
use crate::{
    agent_operations, authorize, books, chart_balances_of, evidence, totals, trial_balance_of,
    AccountTotals, ChartBalances, EvidencePage, Ledger, LedgerError, OwnerTotals, Result, Totals,
    TotalsQuery, TrialBalance, VIEW,
};
use bilibi_database::{Db, Error};
use bilibi_tenancy::Scope;
use jiff::civil::Date;

impl Ledger {
    /// The trial balance as of a date (`finance.ledger.view`): every account
    /// with a posting dated on or before `as_of`, by code, with its debit and
    /// credit totals and its balance on one side. An account reports its own
    /// postings only; `parent_id` lets a reader group rows without counting a
    /// parent twice. The result names `through_entry_number`, the last entry
    /// it counts: passing it back with the same `as_of` reproduces the
    /// figures exactly, even after an entry is posted later with an earlier
    /// date. A negative number is `InvalidOption`; `BookNotOpen` before the
    /// book is opened.
    pub async fn trial_balance(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        as_of: Date,
        through_entry_number: Option<i64>,
    ) -> Result<TrialBalance> {
        let client = db.get().await.map_err(Error::from)?;
        self.trial_balance_on(&**client, scope, company_id, as_of, through_entry_number)
            .await
    }

    /// Authorized figures on the caller's database snapshot.
    pub async fn trial_balance_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        as_of: Date,
        through_entry_number: Option<i64>,
    ) -> Result<TrialBalance> {
        authorize(client, scope, company_id, VIEW).await?;
        trial_balance_of(
            client,
            scope.tenant(),
            company_id,
            as_of,
            through_entry_number,
        )
        .await
    }

    /// Each account's balance and each group's total as of a date
    /// (`finance.ledger.view`), every row of the chart by code, counted
    /// through one pinned entry number like [`Ledger::trial_balance`]. A
    /// group's total sums the accounts under it; it is never an account's own
    /// balance, and no posting is counted twice.
    pub async fn chart_balances(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        as_of: Date,
        through_entry_number: Option<i64>,
    ) -> Result<ChartBalances> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        chart_balances_of(
            &**client,
            scope.tenant(),
            company_id,
            as_of,
            through_entry_number,
        )
        .await
    }

    /// Each account's debit and credit totals over the entries dated `from`
    /// through `to` (`finance.ledger.view`): every account with a posting in
    /// that window, by code, summed by PostgreSQL. The result names
    /// `through_entry_number`, the last entry it counts; several windows read
    /// with the same number describe one state of the ledger, which is how a
    /// report keeps its columns consistent. `exclude_closing` leaves out
    /// year-end closing entries and their reversals (a profit and loss reads
    /// this way, a balance sheet counts them). A negative number or a `from`
    /// after `to` is `InvalidOption`; `BookNotOpen` before the book is opened.
    pub async fn account_totals(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: &TotalsQuery,
    ) -> Result<AccountTotals> {
        let client = db.get().await.map_err(Error::from)?;
        self.account_totals_on(&**client, scope, company_id, query)
            .await
    }

    /// Authorized aggregate read on the caller's snapshot or write transaction.
    pub async fn account_totals_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        query: &TotalsQuery,
    ) -> Result<AccountTotals> {
        let window = totals::Window::new(query)?;
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        let tenant = scope.tenant();
        let book = books::find(client, tenant, company_id)
            .await?
            .ok_or(LedgerError::BookNotOpen)?;
        let (through, rows) = totals::by_account(client, tenant, company_id, &window).await?;
        Ok(Totals {
            company_id,
            from: window.from,
            to: window.to,
            through_entry_number: through,
            currency_code: book.currency_code,
            minor_units: book.minor_units,
            rows,
        })
    }

    /// [`Ledger::account_totals`] split by owner (`finance.ledger.view`): one
    /// row per account and owner module that posted to it in the window, by
    /// code and then owner, entries with no owner first. The same query and
    /// the same `through_entry_number` reproduce the same figures. A control
    /// account ties out when its owner module's rows are the whole account:
    /// any other row is a posting the owner's own records do not know, shown
    /// as a difference, never netted away.
    pub async fn account_totals_by_owner(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: &TotalsQuery,
    ) -> Result<OwnerTotals> {
        let client = db.get().await.map_err(Error::from)?;
        self.account_totals_by_owner_on(&**client, scope, company_id, query)
            .await
    }

    /// Owner totals on the caller's snapshot, with the same authorization and pins.
    pub async fn account_totals_by_owner_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        query: &TotalsQuery,
    ) -> Result<OwnerTotals> {
        let window = totals::Window::new(query)?;
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        let tenant = scope.tenant();
        let book = books::find(client, tenant, company_id)
            .await?
            .ok_or(LedgerError::BookNotOpen)?;
        let (through, rows) = totals::by_owner(client, tenant, company_id, &window).await?;
        Ok(Totals {
            company_id,
            from: window.from,
            to: window.to,
            through_entry_number: through,
            currency_code: book.currency_code,
            minor_units: book.minor_units,
            rows,
        })
    }

    /// The datasets [`Ledger::evidence_page`] exports, one per table this
    /// module owns, sorted.
    pub fn evidence_datasets() -> Vec<&'static str> {
        evidence::datasets()
    }

    /// One ID-ordered evidence page of `dataset` with explicit fields, rows
    /// and next cursor (`finance.ledger.view`), for the auditor's pack.
    /// `limit` is 1 to 500 (500 when absent) and `after` the last id of the
    /// previous page; an unknown dataset or an option out of range is
    /// `InvalidOption`. Each page is a live read on its own connection, so
    /// pages read across a posting are not one snapshot of the ledger.
    pub async fn evidence_page(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        dataset: &str,
        limit: Option<i64>,
        after: Option<i64>,
    ) -> Result<EvidencePage> {
        let client = db.get().await.map_err(Error::from)?;
        self.evidence_page_on(&**client, scope, company_id, dataset, limit, after)
            .await
    }

    /// Authorized evidence on the caller's snapshot; never opens another connection.
    pub async fn evidence_page_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        dataset: &str,
        limit: Option<i64>,
        after: Option<i64>,
    ) -> Result<EvidencePage> {
        authorize(client, scope, company_id, VIEW).await?;
        evidence::page(client, scope.tenant(), company_id, dataset, limit, after).await
    }
}
