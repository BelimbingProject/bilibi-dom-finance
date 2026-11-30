//! Statement of changes in equity, reconciling opening equity, profit or loss,
//! year-end closing transfers into retained earnings, other equity movements,
//! and closing equity (matching the Balance Sheet equity total).
use crate::statement::{add, Column as Totals};
use crate::{
    as_text, authorize, balance, flow, periods_checked, Column, Header, Period, Read, Reports,
    ReportsError, Result, VIEW,
};
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::{Account, AccountType, ClosingAction, ClosingEvent, Money};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use tokio_postgres::GenericClient;

/// One equity account's balances and movements across the report columns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EquityAccountMovement {
    pub account_id: i64,
    pub code: String,
    pub name: String,
    pub parent_id: Option<i64>,
    pub active: bool,
    pub retained_earnings: bool,
    pub opening_balances: Vec<Money>,
    pub closing_entry_transfers: Vec<Money>,
    pub other_movements: Vec<Money>,
    pub closing_balances: Vec<Money>,
}

/// A year-end closing entry included in a period's closing transfers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EquityClosingTie {
    pub fiscal_year_id: i64,
    #[serde(serialize_with = "as_text")]
    pub start_date: Date,
    #[serde(serialize_with = "as_text")]
    pub end_date: Date,
    pub closing_entry_id: i64,
    pub closing_entry_number: i64,
    pub retained_earnings_account_id: i64,
    pub amount: Money,
}

/// Statement of changes in equity for one to four periods at one
/// `through_entry_number`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChangesInEquity {
    #[serde(flatten)]
    pub header: Header,
    pub accounts: Vec<EquityAccountMovement>,
    pub opening_unclosed_earnings: Vec<Money>,
    pub profit_or_loss: Vec<Money>,
    pub closing_entry_transfers: Vec<Money>,
    pub closing_unclosed_earnings: Vec<Money>,
    pub opening_total_equity: Vec<Money>,
    pub total_other_movements: Vec<Money>,
    pub closing_total_equity: Vec<Money>,
    pub closing_entries: Vec<Vec<EquityClosingTie>>,
}

fn net_credit(totals: &Totals, account_id: i64) -> Money {
    totals
        .get(&account_id)
        .map_or(Money::ZERO, |(debits, credits)| *credits - *debits)
}

fn unclosed_earnings(accounts: &[Account], totals: &Totals) -> Money {
    accounts
        .iter()
        .filter(|a| {
            !a.is_group && matches!(a.account_type, AccountType::Income | AccountType::Expense)
        })
        .map(|a| net_credit(totals, a.id))
        .sum()
}

fn sum_vec<'a>(items: impl Iterator<Item = &'a [Money]>, width: usize) -> Vec<Money> {
    items.fold(vec![Money::ZERO; width], |acc, v| add(&acc, v))
}

impl Reports {
    /// Statement of changes in equity for one to four periods, tying retained
    /// earnings to year-end closing entries and total equity to the Balance Sheet.
    pub async fn changes_in_equity(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        periods: &[Period],
        through_entry_number: Option<i64>,
    ) -> Result<ChangesInEquity> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        Ok(self
            .changes_in_equity_read(&**client, scope, company_id, periods, through_entry_number)
            .await?
            .0)
    }

    pub(crate) async fn changes_in_equity_read(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        periods: &[Period],
        through: Option<i64>,
    ) -> Result<(ChangesInEquity, Read, Value)> {
        let periods = periods_checked(periods)?;
        let n = periods.len();
        let mut opening_dates = Vec::with_capacity(n);
        for p in periods {
            opening_dates.push(
                p.from
                    .yesterday()
                    .map_err(|_| ReportsError::InvalidOption)?,
            );
        }
        let mut windows = Vec::with_capacity(n * 3);
        windows.extend(opening_dates.iter().map(|d| balance(*d)));
        windows.extend(periods.iter().map(|p| flow(*p)));
        windows.extend(periods.iter().map(|p| balance(p.to)));

        let read = self
            .read(client, scope, company_id, windows, through)
            .await?;
        let (opening_cols, rest) = read.columns.split_at(n);
        let (flow_cols, closing_cols) = rest.split_at(n);

        let opening_unclosed_earnings: Vec<Money> = opening_cols
            .iter()
            .map(|col| unclosed_earnings(&read.accounts, col))
            .collect();
        let profit_or_loss: Vec<Money> = flow_cols
            .iter()
            .map(|col| unclosed_earnings(&read.accounts, col))
            .collect();
        let closing_unclosed_earnings: Vec<Money> = closing_cols
            .iter()
            .map(|col| unclosed_earnings(&read.accounts, col))
            .collect();

        let mut equity_accounts: Vec<&Account> = read
            .accounts
            .iter()
            .filter(|a| !a.is_group && a.account_type == AccountType::Equity)
            .collect();
        equity_accounts.sort_by(|a, b| a.code.cmp(&b.code));
        let equity_ids: HashSet<i64> = equity_accounts.iter().map(|a| a.id).collect();

        let mut accounts = Vec::new();
        for account in &equity_accounts {
            let open: Vec<Money> = (0..n)
                .map(|i| net_credit(&opening_cols[i], account.id))
                .collect();
            let other: Vec<Money> = (0..n)
                .map(|i| net_credit(&flow_cols[i], account.id))
                .collect();
            let close: Vec<Money> = (0..n)
                .map(|i| net_credit(&closing_cols[i], account.id))
                .collect();
            let closing_transfer: Vec<Money> =
                (0..n).map(|i| (close[i] - open[i]) - other[i]).collect();
            let posted = (0..n).any(|i| {
                opening_cols[i].contains_key(&account.id)
                    || flow_cols[i].contains_key(&account.id)
                    || closing_cols[i].contains_key(&account.id)
            });
            if posted {
                accounts.push(EquityAccountMovement {
                    account_id: account.id,
                    code: account.code.clone(),
                    name: account.name.clone(),
                    parent_id: account.parent_id,
                    active: account.active,
                    retained_earnings: account.retained_earnings,
                    opening_balances: open,
                    closing_entry_transfers: closing_transfer,
                    other_movements: other,
                    closing_balances: close,
                });
            }
        }

        let closing_entry_transfers = sum_vec(
            accounts
                .iter()
                .map(|a| a.closing_entry_transfers.as_slice()),
            n,
        );
        let account_opening = sum_vec(accounts.iter().map(|a| a.opening_balances.as_slice()), n);
        let total_other_movements =
            sum_vec(accounts.iter().map(|a| a.other_movements.as_slice()), n);
        let account_closing = sum_vec(accounts.iter().map(|a| a.closing_balances.as_slice()), n);

        let opening_total_equity = add(&account_opening, &opening_unclosed_earnings);
        let closing_total_equity = add(&account_closing, &closing_unclosed_earnings);

        let years = self
            .ledger
            .list_fiscal_years_on(client, scope, company_id)
            .await?;
        let mut events_by_year: HashMap<i64, Vec<ClosingEvent>> = HashMap::new();
        let mut entry_cache: HashMap<i64, bilibi_finance_ledger::Entry> = HashMap::new();
        let mut closing_entries = Vec::with_capacity(n);
        for period in periods {
            let mut ties = Vec::new();
            for year in &years {
                if year.end_date < period.from || year.end_date > period.to {
                    continue;
                }
                let events = match events_by_year.get(&year.id) {
                    Some(events) => events,
                    None => {
                        let loaded = self
                            .ledger
                            .list_closing_events_on(client, scope, company_id, year.id)
                            .await?;
                        events_by_year.entry(year.id).or_insert(loaded)
                    }
                };
                for event in events {
                    if event.period_id.is_some() || event.action != ClosingAction::Close {
                        continue;
                    }
                    let Some(entry_id) = event.entry_id else {
                        continue;
                    };
                    if let std::collections::hash_map::Entry::Vacant(e) =
                        entry_cache.entry(entry_id)
                    {
                        let loaded = self
                            .ledger
                            .get_entry_on(client, scope, company_id, entry_id)
                            .await?;
                        e.insert(loaded);
                    }
                    let entry = entry_cache[&entry_id].clone();
                    if entry.entry_number > read.through_entry_number {
                        continue;
                    }
                    if let Some(rev_id) = entry.reversed_by_entry_id {
                        if let std::collections::hash_map::Entry::Vacant(e) =
                            entry_cache.entry(rev_id)
                        {
                            let loaded = self
                                .ledger
                                .get_entry_on(client, scope, company_id, rev_id)
                                .await?;
                            e.insert(loaded);
                        }
                        if entry_cache[&rev_id].entry_number <= read.through_entry_number {
                            continue;
                        }
                    }
                    for line in &entry.lines {
                        if equity_ids.contains(&line.account_id) {
                            ties.push(EquityClosingTie {
                                fiscal_year_id: year.id,
                                start_date: year.start_date,
                                end_date: year.end_date,
                                closing_entry_id: entry.id,
                                closing_entry_number: entry.entry_number,
                                retained_earnings_account_id: line.account_id,
                                amount: line.credit - line.debit,
                            });
                        }
                    }
                }
            }
            closing_entries.push(ties);
        }

        let header = read.header(
            periods
                .iter()
                .map(|p| Column::Period {
                    from: p.from,
                    to: p.to,
                })
                .collect(),
        );
        let membership = json!({
            "equity_account_ids": accounts.iter().map(|a| a.account_id).collect::<Vec<_>>(),
        });
        let report = ChangesInEquity {
            header,
            accounts,
            opening_unclosed_earnings,
            profit_or_loss,
            closing_entry_transfers,
            closing_unclosed_earnings,
            opening_total_equity,
            total_other_movements,
            closing_total_equity,
            closing_entries,
        };
        Ok((report, read, membership))
    }
}
