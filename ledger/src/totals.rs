//! Account totals (Bilimbi `trial_balance/4`, `account_totals/3` and
//! `account_totals_by_owner/3`): PostgreSQL sums the lines per account (and
//! owner), so a report over any number of entries reads one row per account.
//! The lines' `(company_id, account_id)` and `(entry_id, line_number)`
//! indexes serve it. Every read counts the entries numbered up to one pinned
//! entry: the one asked for, or the company's last when none is, read in the
//! same statement as the sums, so a pin names exactly what was counted.
use crate::{
    accounts, books, groups, periods, Account, AccountTotal, ChartBalances, LedgerError, Money,
    OwnerTotal, TotalsQuery, TrialBalance, TrialBalanceRow,
};
use bilibi_agent_api::OperationClient;
use jiff::civil::Date;
use rust_decimal::Decimal;
use tokio_postgres::Row;

/// A validated window: dates both inclusive, the pinned entry number, and
/// whether year-end closing entries and their reversals are left out.
pub(crate) struct Window {
    pub from: Option<Date>,
    pub to: Option<Date>,
    pub through: Option<i64>,
    pub exclude_closing: bool,
    /// Lines must satisfy every filter (`dimensions::slice`).
    pub filters: Vec<crate::dimensions::ResolvedSlice>,
    /// Splits each account's sums by this dimension's value.
    pub breakdown: Option<i64>,
}

impl Window {
    /// `InvalidOption` for a negative pin or a `from` after `to`.
    pub(crate) fn new(query: &TotalsQuery) -> Result<Self, LedgerError> {
        if query.through_entry_number.is_some_and(|number| number < 0)
            || matches!((query.from, query.to), (Some(from), Some(to)) if from > to)
        {
            return Err(LedgerError::InvalidOption);
        }
        Ok(Self {
            from: query.from,
            to: query.to,
            through: query.through_entry_number,
            exclude_closing: query.exclude_closing,
            filters: Vec::new(),
            breakdown: None,
        })
    }
}

/// Every account with a posting in the window, by code, with its debit and
/// credit totals; and the entry number counted through.
pub(crate) async fn by_account(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    window: &Window,
) -> Result<(i64, Vec<AccountTotal>), LedgerError> {
    let (through, rows) = sums(client, tenant, company_id, window, false).await?;
    let totals = rows
        .iter()
        .map(|(row, account)| AccountTotal {
            account: account.clone(),
            debits: amount(row, "debits"),
            credits: amount(row, "credits"),
        })
        .collect();
    Ok((through, totals))
}

/// The same sums split by the entries' owner module: one row per account and
/// owner, by code and then owner, a manual entry's (`None`) first.
pub(crate) async fn by_owner(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    window: &Window,
) -> Result<(i64, Vec<OwnerTotal>), LedgerError> {
    let (through, rows) = sums(client, tenant, company_id, window, true).await?;
    let totals = rows
        .iter()
        .map(|(row, account)| OwnerTotal {
            account: account.clone(),
            owner_module: row.get("owner_module"),
            debits: amount(row, "debits"),
            credits: amount(row, "credits"),
        })
        .collect();
    Ok((through, totals))
}

/// Every account (and value of the window's breakdown dimension) with a
/// posting in the window, by code: the account, the value id (`None` for the
/// lines with no value, and for every row with no breakdown), debits, credits.
pub(crate) async fn by_dimension(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    window: &Window,
) -> Result<(i64, Vec<(Account, Option<i64>, Money, Money)>), LedgerError> {
    let (through, rows) = sums(client, tenant, company_id, window, false).await?;
    let totals = rows
        .iter()
        .map(|(row, account)| {
            (
                account.clone(),
                row.get::<_, Option<i64>>("value_id"),
                amount(row, "debits"),
                amount(row, "credits"),
            )
        })
        .collect();
    Ok((through, totals))
}

/// One statement: the pin, then the sums joined to their accounts. The pin's
/// row always comes back, with no account when nothing was posted in the
/// window.
async fn sums(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    window: &Window,
    by_owner: bool,
) -> Result<(i64, Vec<(Row, Account)>), LedgerError> {
    let (owner, order) = if by_owner {
        ("e.owner_module", "t.owner_module NULLS FIRST")
    } else {
        ("NULL::varchar", "t.owner_module")
    };
    let (value, join, group) = match window.breakdown {
        Some(dimension) => (
            "bd.dimension_value_id",
            format!(
                " LEFT JOIN finance_ledger_entry_line_dimensions bd ON bd.entry_line_id = l.id \
                 AND bd.dimension_id = {dimension}"
            ),
            "1, 2, 3",
        ),
        None => ("NULL::bigint", String::new(), "1, 2"),
    };
    let slices = crate::dimensions::ResolvedSlice::sql(&window.filters);
    let rows = client
        .query(
            &format!(
                "WITH pin AS (SELECT COALESCE($3::bigint, (SELECT max(entry_number) \
                   FROM finance_ledger_entries WHERE tenant_id=$1 AND company_id=$2), 0) AS through, COALESCE((SELECT max(entry_number) FROM finance_ledger_entries WHERE tenant_id=$1 AND company_id=$2),0) AS maximum), \
                 totals AS (SELECT l.account_id, {owner} AS owner_module, {value} AS value_id, \
                   sum(l.debit) AS debits, sum(l.credit) AS credits \
                   FROM finance_ledger_entry_lines l JOIN finance_ledger_entries e ON e.id = l.entry_id{join} \
                   WHERE l.tenant_id=$1 AND l.company_id=$2 AND e.entry_number <= (SELECT through FROM pin) \
                   AND ($4::text IS NULL OR e.entry_date >= $4::text::date) \
                   AND ($5::text IS NULL OR e.entry_date <= $5::text::date) \
                   AND (NOT $6 OR ({not_closing})){slices} \
                   GROUP BY {group}) \
                 SELECT pin.through, pin.maximum, a.id, a.code, a.name, a.account_type, a.parent_id, a.is_group, a.active, \
                   a.retained_earnings, t.owner_module, t.value_id, t.debits, t.credits \
                 FROM pin LEFT JOIN (totals t JOIN finance_ledger_accounts a ON a.id = t.account_id) ON true \
                 ORDER BY a.code, {order}, t.value_id NULLS FIRST",
                not_closing = periods::NOT_CLOSING,
            ),
            &[
                &tenant,
                &company_id,
                &window.through,
                &window.from.map(|date| date.to_string()),
                &window.to.map(|date| date.to_string()),
                &window.exclude_closing,
            ],
        )
        .await?;
    let through = rows.first().map_or(0, |row| row.get("through"));
    if rows
        .first()
        .is_some_and(|row| through > row.get::<_, i64>("maximum"))
    {
        return Err(LedgerError::InvalidOption);
    }
    let rows = rows
        .into_iter()
        .filter(|row| row.get::<_, Option<i64>>("id").is_some())
        .map(|row| {
            let account = accounts::from_row(&row);
            (row, account)
        })
        .collect();
    Ok((through, rows))
}

fn amount(row: &Row, column: &str) -> Money {
    Money::stored(row.get::<_, Decimal>(column))
}

/// One account's functional and transaction-currency net (debit minus credit)
/// in a single currency, through one entry number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignAccountPosition {
    pub account_id: i64,
    pub currency_code: String,
    /// Transaction-currency debit minus credit of lines in `currency_code`.
    /// A line in any other currency does not move this figure.
    pub foreign_net: Decimal,
    /// Book-currency debit minus credit of lines in `currency_code`.
    /// A line in any other currency does not move this figure.
    pub foreign_functional: Money,
}

/// The pin and one row per asked account and currency. An empty ask still
/// returns the pin, so a later read can use the same entry number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignAccountPositions {
    pub through_entry_number: i64,
    pub rows: Vec<ForeignAccountPosition>,
}

impl crate::Ledger {
    /// Functional and foreign nets for the asked `(account, currency)` pairs
    /// (`finance.ledger.view`). `as_of` is inclusive. `through_entry_number`
    /// reproduces an earlier read; `None` pins the company's latest entry.
    /// Year-end closing entries are included. Both nets count lines in the
    /// asked currency only. A line in any other currency is left out.
    pub async fn foreign_account_positions_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &crate::Scope,
        company_id: i64,
        account_ids: &[i64],
        currency_codes: &[String],
        as_of: Date,
        through_entry_number: Option<i64>,
    ) -> Result<ForeignAccountPositions, LedgerError> {
        crate::authorize(client, scope, company_id, crate::VIEW).await?;
        if through_entry_number.is_some_and(|number| number < 0)
            || account_ids.len() != currency_codes.len()
            || currency_codes.iter().any(|code| code.len() != 3)
        {
            return Err(LedgerError::InvalidOption);
        }
        let tenant = scope.tenant();
        let pin = client
            .query_one(
                "SELECT COALESCE($3::bigint, (SELECT max(entry_number) FROM finance_ledger_entries WHERE tenant_id=$1 AND company_id=$2), 0), \
                 COALESCE((SELECT max(entry_number) FROM finance_ledger_entries WHERE tenant_id=$1 AND company_id=$2), 0)",
                &[&tenant, &company_id, &through_entry_number],
            )
            .await
            .map_err(bilibi_database::Error::from)?;
        let through: i64 = pin.get(0);
        let maximum: i64 = pin.get(1);
        if through > maximum {
            return Err(LedgerError::InvalidOption);
        }
        if account_ids.is_empty() {
            return Ok(ForeignAccountPositions {
                through_entry_number: through,
                rows: Vec::new(),
            });
        }
        let as_of = as_of.to_string();
        let rows = client
            .query(
                "SELECT a.account_id, a.currency_code, \
                   COALESCE(sum(CASE WHEN l.transaction_currency_code = a.currency_code \
                     THEN l.transaction_debit - l.transaction_credit ELSE 0 END), 0) AS foreign_net, \
                   COALESCE(sum(CASE WHEN l.transaction_currency_code = a.currency_code \
                     THEN l.debit - l.credit ELSE 0 END), 0) AS foreign_functional \
                 FROM unnest($4::bigint[], $5::text[]) AS a(account_id, currency_code) \
                 LEFT JOIN ( \
                   SELECT l.account_id, l.debit, l.credit, l.transaction_currency_code, \
                     l.transaction_debit, l.transaction_credit \
                   FROM finance_ledger_entry_lines l \
                   JOIN finance_ledger_entries e ON e.id = l.entry_id AND e.company_id = l.company_id \
                   WHERE l.tenant_id=$1 AND l.company_id=$2 AND e.entry_number <= $3 AND e.entry_date <= $6::text::date \
                 ) l ON l.account_id = a.account_id \
                 GROUP BY a.account_id, a.currency_code \
                 ORDER BY a.account_id, a.currency_code",
                &[&tenant, &company_id, &through, &account_ids, &currency_codes, &as_of],
            )
            .await
            .map_err(bilibi_database::Error::from)?;
        let rows = rows
            .into_iter()
            .map(|row| ForeignAccountPosition {
                account_id: row.get(0),
                currency_code: row.get(1),
                foreign_net: row.get(2),
                foreign_functional: Money::stored(row.get(3)),
            })
            .collect();
        Ok(ForeignAccountPositions {
            through_entry_number: through,
            rows,
        })
    }
}

impl crate::Ledger {
    /// Distinct postable asset account IDs credited in net on original
    /// non-closing entries owned by `owner_module` whose `owner_record` starts
    /// with `record_prefix`, up to `through_entry_number`.
    pub async fn owner_record_credited_accounts_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &bilibi_tenancy::Scope,
        company_id: i64,
        owner_module: &str,
        record_prefix: &str,
        through_entry_number: Option<i64>,
    ) -> Result<Vec<i64>, LedgerError> {
        crate::authorize(client, scope, company_id, crate::VIEW).await?;
        if through_entry_number.is_some_and(|number| number < 0) {
            return Err(LedgerError::InvalidOption);
        }
        let rows = client
            .query(
                &format!(
                    "SELECT DISTINCT l.account_id \
                     FROM finance_ledger_entry_lines l \
                     JOIN finance_ledger_entries e ON e.id = l.entry_id \
                     JOIN finance_ledger_accounts a ON a.id = l.account_id \
                     WHERE e.tenant_id=$1 AND e.company_id=$2 \
                       AND e.reverses_entry_id IS NULL \
                       AND ({not_closing}) \
                       AND e.owner_module=$3 \
                       AND starts_with(COALESCE(e.owner_record, ''), $4) \
                       AND ($5::bigint IS NULL OR e.entry_number <= $5) \
                       AND NOT a.is_group AND a.account_type='asset' \
                     GROUP BY e.id, l.account_id \
                     HAVING sum(l.credit - l.debit) > 0 \
                     ORDER BY l.account_id",
                    not_closing = periods::NOT_CLOSING,
                ),
                &[
                    &scope.tenant(),
                    &company_id,
                    &owner_module,
                    &record_prefix,
                    &through_entry_number,
                ],
            )
            .await
            .map_err(bilibi_database::Error::from)?;
        Ok(rows.into_iter().map(|row| row.get(0)).collect())
    }
}

/// The trial balance on one snapshot, for a caller that has already
/// authorized the company ([`Ledger::trial_balance_on`](crate::Ledger::trial_balance_on) and the
/// `finance.ledger.trial_balance.get` operation).
pub(crate) async fn trial_balance_of(
    client: &dyn bilibi_agent_api::OperationClient,
    tenant: i64,
    company_id: i64,
    as_of: Date,
    through_entry_number: Option<i64>,
) -> crate::Result<TrialBalance> {
    let window = Window::new(&TotalsQuery {
        to: Some(as_of),
        through_entry_number,
        ..TotalsQuery::default()
    })?;
    let book = books::find(client, tenant, company_id)
        .await?
        .ok_or(LedgerError::BookNotOpen)?;
    let (through, totals) = by_account(client, tenant, company_id, &window).await?;
    let rows: Vec<TrialBalanceRow> = totals
        .into_iter()
        .map(|total| {
            let net = total.debits - total.credits;
            TrialBalanceRow {
                debit_balance: if net.is_positive() { net } else { Money::ZERO },
                credit_balance: if (-net).is_positive() {
                    -net
                } else {
                    Money::ZERO
                },
                account: total.account,
                debits: total.debits,
                credits: total.credits,
            }
        })
        .collect();
    Ok(TrialBalance {
        company_id,
        as_of,
        through_entry_number: through,
        currency_code: book.currency_code,
        minor_units: book.minor_units,
        total_debit: rows.iter().map(|row| row.debit_balance).sum(),
        total_credit: rows.iter().map(|row| row.credit_balance).sum(),
        rows,
    })
}

/// The chart's balances and group totals on one snapshot, for a caller that
/// has already authorized the company.
pub(crate) async fn chart_balances_of(
    client: &dyn bilibi_agent_api::OperationClient,
    tenant: i64,
    company_id: i64,
    as_of: Date,
    through_entry_number: Option<i64>,
) -> crate::Result<ChartBalances> {
    let trial = trial_balance_of(client, tenant, company_id, as_of, through_entry_number).await?;
    let chart = accounts::list(client, tenant, company_id).await?;
    Ok(ChartBalances {
        company_id,
        as_of,
        through_entry_number: trial.through_entry_number,
        currency_code: trial.currency_code,
        minor_units: trial.minor_units,
        rows: groups::roll_up(chart, &trial.rows),
    })
}
