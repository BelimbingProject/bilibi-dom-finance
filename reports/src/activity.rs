//! Account activity drill-down: the entries behind one account's figure,
//! optionally narrowed to lines matching an analytical dimension slice.
use crate::{
    authorize, Account, Error, Ledger, MinorUnits, Money, Reports, ReportsError, Result, VIEW,
};
use bilibi_finance_ledger::{Entry, EntryQuery, TotalsQuery};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde::Serialize;

/// Entries an account's activity lists at a time when no limit is given.
const DEFAULT_ENTRY_LIMIT: u32 = 100;

/// Bounds of [`Reports::account_activity`].
#[derive(Clone, Debug, Default)]
pub struct ActivityQuery {
    /// Entry dates, both inclusive.
    pub from: Option<Date>,
    pub to: Option<Date>,
    /// The report's entry number, so the activity lists exactly the entries
    /// its figure counted.
    pub through_entry_number: Option<i64>,
    /// Leaves out year-end closing entries and their reversals, as a profit
    /// and loss figure does.
    pub exclude_closing: bool,
    /// 1 to 500, 100 when absent.
    pub limit: Option<u32>,
    /// The `(entry_date, id)` of the last entry already read.
    pub after: Option<(Date, i64)>,
    /// Counts only lines that satisfy every slice, as the dimension column
    /// the figure came from did; the entries are those with such a line and
    /// the totals and each entry's own amounts add up the matching lines.
    pub dimensions: Vec<bilibi_finance_ledger::DimensionSlice>,
}

/// An entry behind an account's figure, with all its lines and the account's
/// own debit and credit in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ActivityEntry {
    #[serde(flatten)]
    pub entry: Entry,
    pub debit: Money,
    pub credit: Money,
}

/// One account's debits and credits over a window and the entries behind
/// them, in date order. `more` is true when the page came back full; the next
/// page (which may be empty) is read by passing the last entry's date and id
/// as `after`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AccountActivity {
    pub company_id: i64,
    pub account: Account,
    #[serde(serialize_with = "as_optional_text")]
    pub from: Option<Date>,
    #[serde(serialize_with = "as_optional_text")]
    pub to: Option<Date>,
    pub through_entry_number: i64,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub debits: Money,
    pub credits: Money,
    pub entries: Vec<ActivityEntry>,
    pub more: bool,
    /// What the figure was narrowed to, with names; absent when it was not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<bilibi_finance_ledger::ViewSummary>,
}

impl Reports {
    /// The entries behind one account's figure: the account, its debits and
    /// credits over the window, and those entries in date order with all
    /// their lines and the account's own debit and credit in each. Given a
    /// report's window and `through_entry_number` it lists exactly the
    /// entries the figure counted, and its debits and credits equal the
    /// figure. `AccountNotFound` for an account of another company.
    pub async fn account_activity(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        company_id: i64,
        account_id: i64,
        query: &ActivityQuery,
    ) -> Result<AccountActivity> {
        self.authorize(db, scope, company_id, VIEW).await?;
        let limit = query.limit.unwrap_or(DEFAULT_ENTRY_LIMIT);
        let account = self
            .ledger
            .list_accounts(db, scope, company_id)
            .await?
            .into_iter()
            .find(|account| account.id == account_id && !account.is_group)
            .ok_or(ReportsError::AccountNotFound)?;
        let window = TotalsQuery {
            from: query.from,
            to: query.to,
            through_entry_number: query.through_entry_number,
            exclude_closing: query.exclude_closing,
        };
        let mut narrowed = None;
        let (totals, entries) = if query.dimensions.is_empty() {
            let totals = self
                .ledger
                .account_totals(db, scope, company_id, &window)
                .await?;
            let entries = self
                .ledger
                .list_entries(
                    db,
                    scope,
                    company_id,
                    &EntryQuery {
                        from: query.from,
                        to: query.to,
                        limit: Some(limit),
                        after: query.after,
                        account_id: Some(account.id),
                        through_entry_number: Some(totals.through_entry_number),
                        exclude_closing: query.exclude_closing,
                    },
                )
                .await?;
            let rows = totals
                .rows
                .iter()
                .map(|row| (row.account.id, row.debits, row.credits))
                .collect::<Vec<_>>();
            (
                (
                    totals.from,
                    totals.to,
                    totals.through_entry_number,
                    totals.currency_code,
                    totals.minor_units,
                    rows,
                ),
                entries,
            )
        } else {
            let client = db.get().await.map_err(Error::from)?;
            let view = bilibi_finance_ledger::DimensionView {
                filters: query.dimensions.clone(),
                breakdown: None,
            };
            let totals = self
                .ledger
                .account_totals_by_dimension_on(&**client, scope, company_id, &window, &view)
                .await?;
            narrowed = Some(totals.view.clone());
            let entries = self
                .ledger
                .list_entries_by_dimension_on(
                    &**client,
                    scope,
                    company_id,
                    &EntryQuery {
                        from: query.from,
                        to: query.to,
                        limit: Some(limit),
                        after: query.after,
                        account_id: Some(account.id),
                        through_entry_number: Some(totals.through_entry_number),
                        exclude_closing: query.exclude_closing,
                    },
                    &query.dimensions,
                )
                .await?;
            let rows = totals
                .rows
                .iter()
                .map(|row| (row.account.id, row.debits, row.credits))
                .collect::<Vec<_>>();
            (
                (
                    totals.from,
                    totals.to,
                    totals.through_entry_number,
                    totals.currency_code,
                    totals.minor_units,
                    rows,
                ),
                entries,
            )
        };
        let (from, to, through_entry_number, currency_code, minor_units, rows) = totals;
        let (debits, credits) = rows
            .iter()
            .filter(|(id, _, _)| *id == account.id)
            .fold((Money::ZERO, Money::ZERO), |(d, c), (_, debit, credit)| {
                (d + *debit, c + *credit)
            });
        let more = entries.len() == limit as usize;
        Ok(AccountActivity {
            dimensions: narrowed,
            company_id,
            from,
            to,
            through_entry_number,
            currency_code,
            minor_units,
            debits,
            credits,
            entries: entries
                .into_iter()
                .map(|entry| {
                    let own = entry.lines.iter().filter(|line| {
                        line.account_id == account.id
                            && Ledger::line_matches(line, &query.dimensions)
                    });
                    let (debit, credit) = own.fold((Money::ZERO, Money::ZERO), |(d, c), line| {
                        (d + line.debit, c + line.credit)
                    });
                    ActivityEntry {
                        entry,
                        debit,
                        credit,
                    }
                })
                .collect(),
            account,
            more,
        })
    }
}

fn as_optional_text<T: std::fmt::Display, S: serde::Serializer>(
    value: &Option<T>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    match value {
        Some(value) => serializer.collect_str(value),
        None => serializer.serialize_none(),
    }
}
