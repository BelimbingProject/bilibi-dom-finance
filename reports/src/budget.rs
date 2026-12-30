//! Budget books for `finance/reports`: one company's plan for one fiscal
//! year, a line per ledger account with an annual amount and its monthly
//! phasing. A comparative report column reads the same lines, so a person and
//! an agent see one budget, kept in one place.
//!
//! Amounts are `Money` in the book's own minor units, like every figure in
//! this module. The fiscal months are the company's fiscal periods, in date
//! order, so a July-June company phases July first and a short year has as
//! many months as it really has.

use crate::{authorize, lock_company, Reports, ReportsError, Result, VIEW};
use bilibi_database::{Change, Db, Error, MutationTransaction};
use bilibi_finance_ledger::{
    dates, Account, AccountType, FieldError, FiscalYear, LedgerError, MinorUnits, Money,
    MANAGE_ACCOUNTS,
};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::{Decimal, RoundingStrategy};
use serde::Serialize;
use serde_json::{json, Value};
use tokio_postgres::GenericClient;

/// The most lines one budget book may hold.
pub const LINES_MAX: usize = 5_000;
/// The most rows one CSV import may hold.
pub const IMPORT_ROWS_MAX: usize = 1_000;

const CHANGE_KIND: &str = "finance.reports.budget_line";

/// The input path of each month a fiscal year can have.
const MONTH_FIELDS: [&str; 24] = [
    "months.1",
    "months.2",
    "months.3",
    "months.4",
    "months.5",
    "months.6",
    "months.7",
    "months.8",
    "months.9",
    "months.10",
    "months.11",
    "months.12",
    "months.13",
    "months.14",
    "months.15",
    "months.16",
    "months.17",
    "months.18",
    "months.19",
    "months.20",
    "months.21",
    "months.22",
    "months.23",
    "months.24",
];

fn invalid(field: &'static str, message: impl Into<String>) -> ReportsError {
    ReportsError::Ledger(LedgerError::Invalid(vec![FieldError::new(field, message)]))
}

/// One month of a budget book: the fiscal period and the name a person reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BudgetMonth {
    pub number: u8,
    #[serde(serialize_with = "crate::as_text")]
    pub from: Date,
    #[serde(serialize_with = "crate::as_text")]
    pub to: Date,
    pub label: String,
}

/// One account's budget line: its annual amount and one amount per month.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BudgetLine {
    pub account_id: i64,
    pub code: String,
    pub name: String,
    pub annual: Money,
    pub phases: Vec<Money>,
}

/// A company's budget book for one fiscal year.
#[derive(Clone, Debug, Serialize)]
pub struct BudgetBook {
    pub company_id: i64,
    pub fiscal_year_id: i64,
    #[serde(serialize_with = "crate::as_text")]
    pub fiscal_year_start: Date,
    #[serde(serialize_with = "crate::as_text")]
    pub fiscal_year_end: Date,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub months: Vec<BudgetMonth>,
    pub lines: Vec<BudgetLine>,
    /// The annual amounts of the income lines.
    pub income_annual: Money,
    /// The annual amounts of the expense lines.
    pub expense_annual: Money,
    /// Income less expense. Balance-sheet lines are in no total.
    pub net_annual: Money,
}

/// A budget line to keep: explicit months that become its annual total, or the
/// annual amount alone, which scales the line's months in proportion (a new
/// line is phased evenly).
#[derive(Clone, Debug, Default)]
pub struct BudgetLineInput {
    pub fiscal_year_id: i64,
    pub account_id: i64,
    pub annual: Option<Decimal>,
    pub phases: Option<Vec<Decimal>>,
}

/// One row of a budget import: an account by code or name, and its months.
#[derive(Clone, Debug)]
pub struct BudgetImportRow {
    pub account: String,
    pub phases: Vec<Decimal>,
}

/// A saved budget line, as the write answers it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SavedBudgetLine {
    pub account_id: i64,
    pub code: String,
    pub name: String,
    pub annual: Money,
    pub phases: Vec<Money>,
}

struct StoredLine {
    id: i64,
    account_id: i64,
    annual: Decimal,
    phases: Vec<Decimal>,
}

impl StoredLine {
    fn snapshot(&self, company_id: i64, fiscal_year_id: i64) -> Value {
        audited(
            company_id,
            fiscal_year_id,
            self.account_id,
            self.annual,
            &self.phases,
        )
    }
}

/// A budget line as the audit keeps it. It names the company and the year,
/// because a removed line leaves no row to look them up in.
fn audited(
    company_id: i64,
    fiscal_year_id: i64,
    account_id: i64,
    annual: Decimal,
    phases: &[Decimal],
) -> Value {
    json!({
        "company_id": company_id,
        "fiscal_year_id": fiscal_year_id,
        "account_id": account_id,
        "annual": annual.to_string(),
        "phases": phases.iter().map(Decimal::to_string).collect::<Vec<_>>(),
    })
}

fn months_of(year: &FiscalYear) -> Vec<BudgetMonth> {
    year.periods
        .iter()
        .enumerate()
        .map(|(index, period)| BudgetMonth {
            number: u8::try_from(index + 1).unwrap_or(u8::MAX),
            from: period.start_date,
            to: period.end_date,
            label: dates::month(period.start_date),
        })
        .collect()
}

/// The even split of an annual amount over `months`, in the book's minor
/// units: every month the same and the last takes the rounding remainder, so
/// the parts add up to the annual amount exactly.
pub fn split_evenly(annual: Money, months: usize, units: MinorUnits) -> Vec<Money> {
    if months == 0 {
        return Vec::new();
    }
    let places = u32::from(units.get());
    let each = (annual.amount() / Decimal::from(months))
        .round_dp_with_strategy(places, RoundingStrategy::ToZero);
    let base = Money::new(each, units).unwrap_or(Money::ZERO);
    let mut parts = vec![base; months];
    let assigned: Money = parts.iter().copied().sum();
    let remainder = annual - assigned;
    if let Some(last) = parts.last_mut() {
        *last = *last + remainder;
    }
    parts
}

fn sum(parts: &[Money]) -> Money {
    parts.iter().copied().sum()
}

/// A line's months scaled to a new annual amount, the last month taking the
/// rounding remainder. Months that add up to zero have no proportion to keep,
/// so the amount is split evenly.
fn scaled(annual: Money, old: &StoredLine, units: MinorUnits) -> Result<Vec<Money>> {
    if old.annual.is_zero() {
        return Ok(split_evenly(annual, old.phases.len(), units));
    }
    let places = u32::from(units.get());
    let mut parts = Vec::with_capacity(old.phases.len());
    for phase in &old.phases {
        let part = phase
            .checked_mul(annual.amount())
            .and_then(|product| product.checked_div(old.annual))
            .map(|part| part.round_dp_with_strategy(places, RoundingStrategy::ToZero))
            .and_then(|part| Money::new(part, units).ok())
            .ok_or_else(|| invalid("annual", "That amount is too large."))?;
        parts.push(part);
    }
    let remainder = annual - sum(&parts);
    if let Some(last) = parts.last_mut() {
        *last = *last + remainder;
    }
    Ok(parts)
}

impl Reports {
    /// A company's budget book for one fiscal year (`finance.ledger.view`).
    pub async fn budget_book(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        fiscal_year_id: i64,
    ) -> Result<BudgetBook> {
        let client = db.get().await.map_err(Error::from)?;
        self.budget_book_on(&**client, scope, company_id, fiscal_year_id)
            .await
    }

    pub(crate) async fn budget_book_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        fiscal_year_id: i64,
    ) -> Result<BudgetBook> {
        authorize(client, scope, company_id, VIEW).await?;
        let year = fiscal_year(self, client, scope, company_id, fiscal_year_id).await?;
        let book = self.ledger.get_book_on(client, scope, company_id).await?;
        let accounts = self
            .ledger
            .list_accounts_on(client, scope, company_id)
            .await?;
        let months = months_of(&year);
        let stored = lines(client, scope.tenant(), company_id, fiscal_year_id).await?;
        let (mut income_annual, mut expense_annual) = (Money::ZERO, Money::ZERO);
        let mut lines: Vec<BudgetLine> = stored
            .iter()
            .filter_map(|line| {
                let account = accounts.iter().find(|a| a.id == line.account_id)?;
                let annual = money(line.annual, book.minor_units);
                match account.account_type {
                    AccountType::Income => income_annual = income_annual + annual,
                    AccountType::Expense => expense_annual = expense_annual + annual,
                    AccountType::Asset | AccountType::Liability | AccountType::Equity => {}
                }
                Some(BudgetLine {
                    account_id: account.id,
                    code: account.code.clone(),
                    name: account.name.clone(),
                    annual,
                    phases: phased(&line.phases, book.minor_units),
                })
            })
            .collect();
        lines.sort_by(|a, b| a.code.cmp(&b.code).then(a.account_id.cmp(&b.account_id)));
        Ok(BudgetBook {
            company_id,
            fiscal_year_id,
            fiscal_year_start: year.start_date,
            fiscal_year_end: year.end_date,
            currency_code: book.currency_code,
            minor_units: book.minor_units,
            months,
            lines,
            income_annual,
            expense_annual,
            net_annual: income_annual - expense_annual,
        })
    }

    /// The budget amounts of one fiscal year by account, for a range of
    /// months: what a comparative budget column reads.
    pub(crate) async fn budget_by_account_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        fiscal_year_id: i64,
        from: u8,
        to: u8,
        ytd: bool,
        units: MinorUnits,
    ) -> Result<std::collections::HashMap<i64, Money>> {
        let stored = lines(client, scope.tenant(), company_id, fiscal_year_id).await?;
        let mut amounts = std::collections::HashMap::new();
        for line in &stored {
            let phases = phased(&line.phases, units);
            let first = if ytd { 0 } else { usize::from(from) - 1 };
            if let Some(range) = phases.get(first..usize::from(to)) {
                amounts.insert(line.account_id, sum(range));
            }
        }
        Ok(amounts)
    }

    /// Keep one budget line: explicit months, or an annual amount over the
    /// line's existing phasing (`finance.ledger.accounts.manage`).
    pub async fn save_budget_line(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &BudgetLineInput,
    ) -> Result<SavedBudgetLine> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                MANAGE_ACCOUNTS,
                "finance.reports.budget_line.save",
            )
            .await?;
        let saved = self
            .save_budget_line_on(&mut tx, scope, company_id, input)
            .await?;
        tx.commit().await?;
        Ok(saved)
    }

    pub(crate) async fn save_budget_line_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        input: &BudgetLineInput,
    ) -> Result<SavedBudgetLine> {
        authorize(tx.sql(), scope, company_id, MANAGE_ACCOUNTS).await?;
        lock_company(tx, scope, company_id).await?;
        let year = fiscal_year(self, tx.sql(), scope, company_id, input.fiscal_year_id).await?;
        let account = postable(self, tx.sql(), scope, company_id, input.account_id).await?;
        let book = self.ledger.get_book_on(tx.sql(), scope, company_id).await?;
        let months = year.periods.len();
        let old = lock_line(
            tx.sql(),
            scope.tenant(),
            company_id,
            input.fiscal_year_id,
            input.account_id,
        )
        .await?;
        let (annual, phases) = phasing(input, old.as_ref(), months, book.minor_units)?;
        let before = old
            .as_ref()
            .map(|line| line.snapshot(company_id, year.id))
            .unwrap_or(Value::Null);
        let after = audited(company_id, year.id, input.account_id, annual, &phases);
        let (user, impersonator) = (scope.user(), scope.impersonator().map(|p| p.user()));
        let id = upsert(
            tx.sql(),
            scope.tenant(),
            company_id,
            year.id,
            input.account_id,
            annual,
            &phases,
            user,
            impersonator,
        )
        .await?;
        tx.mutate(|_sql| {
            Box::pin(async move {
                Ok((
                    (),
                    vec![Change {
                        kind: CHANGE_KIND.into(),
                        id,
                        old: before,
                        new: after,
                    }],
                ))
            })
        })
        .await?;
        Ok(SavedBudgetLine {
            account_id: account.id,
            code: account.code,
            name: account.name,
            annual: money(annual, book.minor_units),
            phases: phased(&phases, book.minor_units),
        })
    }

    /// Remove one account's budget line (`finance.ledger.accounts.manage`).
    pub async fn remove_budget_line(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        fiscal_year_id: i64,
        account_id: i64,
    ) -> Result<()> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                MANAGE_ACCOUNTS,
                "finance.reports.budget_line.remove",
            )
            .await?;
        self.remove_budget_line_on(&mut tx, scope, company_id, fiscal_year_id, account_id)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn remove_budget_line_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        fiscal_year_id: i64,
        account_id: i64,
    ) -> Result<()> {
        authorize(tx.sql(), scope, company_id, MANAGE_ACCOUNTS).await?;
        lock_company(tx, scope, company_id).await?;
        let old = lock_line(
            tx.sql(),
            scope.tenant(),
            company_id,
            fiscal_year_id,
            account_id,
        )
        .await?
        .ok_or_else(|| invalid("account_id", "That account has no budget line."))?;
        let before = old.snapshot(company_id, fiscal_year_id);
        tx.mutate(|sql| {
            Box::pin(async move {
                sql.execute(
                    "DELETE FROM finance_reports_budget_lines WHERE id = $1",
                    &[&old.id],
                )
                .await?;
                Ok((
                    (),
                    vec![Change {
                        kind: CHANGE_KIND.into(),
                        id: old.id,
                        old: before,
                        new: Value::Null,
                    }],
                ))
            })
        })
        .await?;
        Ok(())
    }

    /// Keep many budget lines in one write, all or nothing
    /// (`finance.ledger.accounts.manage`).
    pub async fn import_budget(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        fiscal_year_id: i64,
        rows: &[BudgetImportRow],
    ) -> Result<usize> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                MANAGE_ACCOUNTS,
                "finance.reports.budget.import",
            )
            .await?;
        let count = self
            .import_budget_on(&mut tx, scope, company_id, fiscal_year_id, rows)
            .await?;
        tx.commit().await?;
        Ok(count)
    }

    pub(crate) async fn import_budget_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        fiscal_year_id: i64,
        rows: &[BudgetImportRow],
    ) -> Result<usize> {
        authorize(tx.sql(), scope, company_id, MANAGE_ACCOUNTS).await?;
        lock_company(tx, scope, company_id).await?;
        if rows.is_empty() {
            return Err(invalid("rows", "Paste at least one budget line."));
        }
        if rows.len() > IMPORT_ROWS_MAX {
            return Err(invalid(
                "rows",
                format!("Import at most {IMPORT_ROWS_MAX} rows at a time."),
            ));
        }
        let year = fiscal_year(self, tx.sql(), scope, company_id, fiscal_year_id).await?;
        let accounts = self
            .ledger
            .list_accounts_on(tx.sql(), scope, company_id)
            .await?;
        let book = self.ledger.get_book_on(tx.sql(), scope, company_id).await?;
        let months = year.periods.len();
        let mut planned: Vec<(Account, Decimal, Vec<Decimal>)> = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let account = pick_account(&accounts, &row.account, |a| &a.code, |a| &a.name)
                .map_err(|message| invalid("rows", format!("Row {}: {message}", index + 1)))?;
            if !account.postable() {
                return Err(invalid(
                    "rows",
                    format!(
                        "Row {}: {} is an account group or inactive; choose an account that takes postings.",
                        index + 1,
                        account.code
                    ),
                ));
            }
            if planned.iter().any(|(kept, ..)| kept.id == account.id) {
                return Err(invalid(
                    "rows",
                    format!("Row {}: {} appears twice.", index + 1, account.code),
                ));
            }
            let input = BudgetLineInput {
                fiscal_year_id,
                account_id: account.id,
                annual: None,
                phases: Some(row.phases.clone()),
            };
            let (annual, phases) = phasing(&input, None, months, book.minor_units)
                .map_err(|error| row_error(index, error))?;
            planned.push((account.clone(), annual, phases));
        }
        let existing = count_lines(tx.sql(), scope.tenant(), company_id, fiscal_year_id).await?;
        if existing as usize + planned.len() > LINES_MAX {
            return Err(invalid(
                "rows",
                format!("A budget book holds at most {LINES_MAX} lines."),
            ));
        }
        let (user, impersonator) = (scope.user(), scope.impersonator().map(|p| p.user()));
        let tenant = scope.tenant();
        let mut changes = Vec::with_capacity(planned.len());
        for (account, annual, phases) in &planned {
            let old = lock_line(tx.sql(), tenant, company_id, fiscal_year_id, account.id).await?;
            let before = old
                .as_ref()
                .map(|line| line.snapshot(company_id, year.id))
                .unwrap_or(Value::Null);
            let after = audited(company_id, year.id, account.id, *annual, phases);
            let id = upsert(
                tx.sql(),
                tenant,
                company_id,
                year.id,
                account.id,
                *annual,
                phases,
                user,
                impersonator,
            )
            .await?;
            changes.push(Change {
                kind: CHANGE_KIND.into(),
                id,
                old: before,
                new: after,
            });
        }
        tx.mutate(|_sql| Box::pin(async move { Ok(((), changes)) }))
            .await?;
        Ok(planned.len())
    }
}

fn row_error(index: usize, error: ReportsError) -> ReportsError {
    match error {
        ReportsError::Ledger(LedgerError::Invalid(fields)) => invalid(
            "rows",
            format!(
                "Row {}: {}",
                index + 1,
                fields
                    .into_iter()
                    .map(|field| field.message)
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
        ),
        other => other,
    }
}

async fn fiscal_year(
    reports: &Reports,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    fiscal_year_id: i64,
) -> Result<FiscalYear> {
    reports
        .ledger
        .list_fiscal_years_on(client, scope, company_id)
        .await?
        .into_iter()
        .find(|year| year.id == fiscal_year_id)
        .ok_or_else(|| {
            invalid(
                "fiscal_year_id",
                "Choose one of the company's fiscal years.",
            )
        })
}

async fn postable(
    reports: &Reports,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    account_id: i64,
) -> Result<Account> {
    let account = reports
        .ledger
        .list_accounts_on(client, scope, company_id)
        .await?
        .into_iter()
        .find(|account| account.id == account_id)
        .ok_or(ReportsError::AccountNotFound)?;
    if !account.postable() {
        return Err(invalid(
            "account_id",
            "Choose an active account that takes postings, not an account group.",
        ));
    }
    Ok(account)
}

/// The account a CSV row names: by code first, then by a unique name.
pub(crate) fn pick_account<'a, T>(
    accounts: &'a [T],
    cell: &str,
    code: impl Fn(&T) -> &str,
    name: impl Fn(&T) -> &str,
) -> std::result::Result<&'a T, String> {
    let cell = cell.trim();
    if cell.is_empty() {
        return Err("the account is blank.".into());
    }
    if let Some(account) = accounts.iter().find(|account| code(account) == cell) {
        return Ok(account);
    }
    let mut named = accounts
        .iter()
        .filter(|account| name(account).eq_ignore_ascii_case(cell));
    match (named.next(), named.next()) {
        (Some(account), None) => Ok(account),
        (Some(_), Some(_)) => Err(format!(
            "more than one account is named “{cell}”; use its code."
        )),
        _ => Err(format!("no account has the code or name “{cell}”.")),
    }
}

fn phasing(
    input: &BudgetLineInput,
    old: Option<&StoredLine>,
    months: usize,
    units: MinorUnits,
) -> Result<(Decimal, Vec<Decimal>)> {
    let places = |field| {
        invalid(
            field,
            format!("An amount has at most {} decimal places.", units.get()),
        )
    };
    match (&input.phases, input.annual) {
        (Some(phases), annual) => {
            if phases.is_empty() || phases.len() != months {
                return Err(invalid(
                    "months",
                    format!("Give one amount for each of the {months} months."),
                ));
            }
            let mut parts = Vec::with_capacity(phases.len());
            for (amount, field) in phases.iter().zip(MONTH_FIELDS) {
                parts.push(Money::new(*amount, units).map_err(|_| places(field))?);
            }
            let total = sum(&parts);
            if let Some(annual) = annual {
                if Money::new(annual, units).ok() != Some(total) {
                    return Err(invalid(
                        "annual",
                        format!(
                            "The months add up to {}, not the annual amount.",
                            total.shown(units)
                        ),
                    ));
                }
            }
            Ok((total.amount(), phases.clone()))
        }
        (None, Some(annual)) => {
            let annual = Money::new(annual, units).map_err(|_| places("annual"))?;
            let parts = match old {
                Some(old) => scaled(annual, old, units)?,
                None => split_evenly(annual, months, units),
            };
            Ok((
                annual.amount(),
                parts.iter().map(|part| part.amount()).collect(),
            ))
        }
        (None, None) => Err(invalid(
            "annual",
            "Enter an annual amount, or every month's amount.",
        )),
    }
}

fn money(amount: Decimal, units: MinorUnits) -> Money {
    Money::new(amount, units).unwrap_or(Money::ZERO)
}

fn phased(stored: &[Decimal], units: MinorUnits) -> Vec<Money> {
    stored.iter().map(|amount| money(*amount, units)).collect()
}

async fn lines(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    fiscal_year_id: i64,
) -> Result<Vec<StoredLine>> {
    let rows = client
        .query(
            "SELECT id, account_id, annual_amount, phases FROM finance_reports_budget_lines \
             WHERE tenant_id = $1 AND company_id = $2 AND fiscal_year_id = $3 ORDER BY account_id",
            &[&tenant, &company_id, &fiscal_year_id],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| StoredLine {
            id: row.get(0),
            account_id: row.get(1),
            annual: row.get(2),
            phases: phases_of(row.get(3)),
        })
        .collect())
}

fn phases_of(value: Value) -> Vec<Decimal> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|text| Decimal::from_str_exact(text).ok())
                .collect()
        })
        .unwrap_or_default()
}

async fn lock_line(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    fiscal_year_id: i64,
    account_id: i64,
) -> Result<Option<StoredLine>> {
    Ok(client
        .query_opt(
            "SELECT id, account_id, annual_amount, phases FROM finance_reports_budget_lines \
             WHERE tenant_id = $1 AND company_id = $2 AND fiscal_year_id = $3 AND account_id = $4 \
             FOR UPDATE",
            &[&tenant, &company_id, &fiscal_year_id, &account_id],
        )
        .await?
        .map(|row| StoredLine {
            id: row.get(0),
            account_id: row.get(1),
            annual: row.get(2),
            phases: phases_of(row.get(3)),
        }))
}

async fn count_lines(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    fiscal_year_id: i64,
) -> Result<i64> {
    Ok(client
        .query_one(
            "SELECT count(*) FROM finance_reports_budget_lines \
             WHERE tenant_id = $1 AND company_id = $2 AND fiscal_year_id = $3",
            &[&tenant, &company_id, &fiscal_year_id],
        )
        .await?
        .get(0))
}

#[allow(clippy::too_many_arguments)]
async fn upsert(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    fiscal_year_id: i64,
    account_id: i64,
    annual: Decimal,
    phases: &[Decimal],
    user: i64,
    impersonator: Option<i64>,
) -> Result<i64> {
    let phases = Value::Array(
        phases
            .iter()
            .map(|amount| Value::String(amount.to_string()))
            .collect(),
    );
    Ok(client
        .query_one(
            "INSERT INTO finance_reports_budget_lines(tenant_id, company_id, fiscal_year_id, \
             account_id, annual_amount, phases, updated_by_user_id, updated_by_impersonator_id) \
             VALUES($1,$2,$3,$4,$5,$6,$7,$8) \
             ON CONFLICT (tenant_id, company_id, fiscal_year_id, account_id) DO UPDATE \
             SET annual_amount = EXCLUDED.annual_amount, phases = EXCLUDED.phases, \
                 updated_by_user_id = EXCLUDED.updated_by_user_id, \
                 updated_by_impersonator_id = EXCLUDED.updated_by_impersonator_id, \
                 updated_at = clock_timestamp() AT TIME ZONE 'UTC' \
             RETURNING id",
            &[
                &tenant,
                &company_id,
                &fiscal_year_id,
                &account_id,
                &annual,
                &phases,
                &user,
                &impersonator,
            ],
        )
        .await?
        .get(0))
}
