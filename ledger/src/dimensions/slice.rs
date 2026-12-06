//! Reading figures by analytical dimension: narrow a read to some values of a
//! dimension (a slice), and split it into one column per value of a
//! dimension (a breakdown).
//!
//! A line with no value of the dimension is the explicit "no value" choice, so
//! a sliced or broken-down read always adds up to the unsliced figure: every
//! line falls in exactly one column. The facade takes dimension and value
//! codes, which are permanent, and resolves them to ids inside the read.
use super::{store, Dimension, DimensionValue};
use crate::{
    agent_operations, books, totals, Account, EntryQuery, FieldError, Ledger, LedgerError,
    MinorUnits, Money, Result, TotalsQuery, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// The most values one slice may name.
pub const MAX_SLICE_VALUES: usize = 200;

/// Lines whose value of one dimension is among `values` (codes), or that have
/// no value of it when `include_untagged`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DimensionSlice {
    pub dimension: String,
    pub values: Vec<String>,
    pub include_untagged: bool,
}

/// What a read is narrowed to and split by. Each filter names a different
/// dimension and a line must satisfy every one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DimensionView {
    pub filters: Vec<DimensionSlice>,
    /// A dimension code: one column per value, and one for no value.
    pub breakdown: Option<String>,
}

impl DimensionView {
    pub fn is_empty(&self) -> bool {
        self.filters.is_empty() && self.breakdown.is_none()
    }

    /// The view an operation's input asks for: `dimension` with `values` (value
    /// codes) and `include_untagged` to narrow, `breakdown` to split. No
    /// dimension input is the empty view.
    pub fn from_input(input: &Value) -> std::result::Result<Self, Vec<FieldError>> {
        let mut errors = Vec::new();
        let text = |name: &str| input.get(name).and_then(Value::as_str).map(str::trim);
        let mut filters = Vec::new();
        if let Some(dimension) = text("dimension").filter(|d| !d.is_empty()) {
            let mut values = Vec::new();
            match input.get("values") {
                None | Some(Value::Null) => {}
                Some(Value::Array(items)) => {
                    for item in items {
                        match item.as_str() {
                            Some(code) if !code.trim().is_empty() => {
                                values.push(code.trim().to_owned());
                            }
                            _ => errors.push(FieldError::new(
                                "values",
                                "Each value is a code such as CC-100.",
                            )),
                        }
                    }
                }
                Some(_) => errors.push(FieldError::new(
                    "values",
                    "Give the values as a list of codes.",
                )),
            }
            filters.push(DimensionSlice {
                dimension: dimension.to_owned(),
                values,
                include_untagged: input
                    .get("include_untagged")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            });
        } else if input.get("values").is_some_and(|v| !v.is_null())
            || input.get("include_untagged").and_then(Value::as_bool) == Some(true)
        {
            errors.push(FieldError::new(
                "dimension",
                "Choose the dimension these values belong to.",
            ));
        }
        let breakdown = text("breakdown")
            .filter(|b| !b.is_empty())
            .map(str::to_owned);
        if errors.is_empty() {
            Ok(Self { filters, breakdown })
        } else {
            Err(errors)
        }
    }
}

/// A dimension as a report names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DimensionRef {
    pub code: String,
    pub name: String,
}

/// A value a slice keeps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ValueRef {
    pub code: String,
    pub name: String,
}

/// One filter as the read applied it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SliceSummary {
    pub dimension: DimensionRef,
    pub values: Vec<ValueRef>,
    pub include_untagged: bool,
}

/// What a read was narrowed to and split by, with names.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ViewSummary {
    pub filters: Vec<SliceSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub breakdown: Option<DimensionRef>,
}

/// One column of a breakdown: a value, or `None` for the lines with no value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DimensionColumn {
    pub value_id: Option<i64>,
    pub value_code: Option<String>,
    pub name: String,
}

/// The label of the column for lines with no value of the dimension.
pub const NO_VALUE: &str = "No value";

#[derive(Clone, Debug)]
pub(crate) struct ResolvedSlice {
    pub dimension_id: i64,
    pub value_ids: Vec<i64>,
    pub include_untagged: bool,
}

impl ResolvedSlice {
    /// `AND (...)` for a statement that reads entry lines as `l`.
    pub(crate) fn sql(filters: &[ResolvedSlice]) -> String {
        filters
            .iter()
            .map(|slice| {
                let ids = slice
                    .value_ids
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                let tagged = format!(
                    "SELECT 1 FROM finance_ledger_entry_line_dimensions d WHERE d.entry_line_id = l.id AND d.dimension_id = {}",
                    slice.dimension_id
                );
                let untagged = if slice.include_untagged {
                    format!(" OR NOT EXISTS ({tagged})")
                } else {
                    String::new()
                };
                format!(
                    " AND (EXISTS ({tagged} AND d.dimension_value_id = ANY(ARRAY[{ids}]::bigint[])){untagged})"
                )
            })
            .collect()
    }
}

pub(crate) struct Resolved {
    pub filters: Vec<ResolvedSlice>,
    pub breakdown: Option<Dimension>,
    pub breakdown_values: Vec<DimensionValue>,
    pub summary: ViewSummary,
}

fn refusal(field: &'static str, message: impl Into<String>) -> LedgerError {
    LedgerError::Invalid(vec![FieldError::new(field, message)])
}

/// Turns the codes into ids, refusing an unknown dimension or value, a
/// dimension filtered twice, and a filter that keeps nothing.
pub(crate) async fn resolve(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    view: &DimensionView,
) -> Result<Resolved> {
    let mut filters = Vec::new();
    let mut summary = ViewSummary::default();
    for slice in &view.filters {
        let dimension = store::find_dimension_by_code(client, tenant, company_id, &slice.dimension)
            .await?
            .ok_or_else(|| refusal("dimension", "Choose one of this company's dimensions."))?;
        if filters
            .iter()
            .any(|f: &ResolvedSlice| f.dimension_id == dimension.id)
        {
            return Err(refusal(
                "dimension",
                format!("{} can be narrowed only once.", dimension.name),
            ));
        }
        if slice.values.is_empty() && !slice.include_untagged {
            return Err(refusal(
                "values",
                format!("Choose at least one {} value, or No value.", dimension.name),
            ));
        }
        if slice.values.len() > MAX_SLICE_VALUES {
            return Err(refusal(
                "values",
                format!("Choose at most {MAX_SLICE_VALUES} values."),
            ));
        }
        let mut value_ids = Vec::new();
        let mut kept = Vec::new();
        for code in &slice.values {
            let value =
                store::find_value_by_code_ci(client, tenant, company_id, dimension.id, code)
                    .await?
                    .ok_or_else(|| {
                        refusal(
                            "values",
                            format!("{code} is not a value of {}.", dimension.name),
                        )
                    })?;
            if !value_ids.contains(&value.id) {
                value_ids.push(value.id);
                kept.push(ValueRef {
                    code: value.code,
                    name: value.name,
                });
            }
        }
        summary.filters.push(SliceSummary {
            dimension: DimensionRef {
                code: dimension.code.clone(),
                name: dimension.name.clone(),
            },
            values: kept,
            include_untagged: slice.include_untagged,
        });
        filters.push(ResolvedSlice {
            dimension_id: dimension.id,
            value_ids,
            include_untagged: slice.include_untagged,
        });
    }
    let (breakdown, breakdown_values) = match &view.breakdown {
        Some(code) => {
            let dimension = store::find_dimension_by_code(client, tenant, company_id, code)
                .await?
                .ok_or_else(|| refusal("breakdown", "Choose one of this company's dimensions."))?;
            let values =
                store::list_values(client, tenant, company_id, dimension.id, false).await?;
            summary.breakdown = Some(DimensionRef {
                code: dimension.code.clone(),
                name: dimension.name.clone(),
            });
            (Some(dimension), values)
        }
        None => (None, Vec::new()),
    };
    Ok(Resolved {
        filters,
        breakdown,
        breakdown_values,
        summary,
    })
}

impl Resolved {
    /// The breakdown's columns: each value with a posting in `used`, by code,
    /// then no value when `untagged`.
    fn columns(&self, used: &[Option<i64>]) -> Vec<DimensionColumn> {
        if self.breakdown.is_none() {
            return Vec::new();
        }
        let mut columns: Vec<DimensionColumn> = self
            .breakdown_values
            .iter()
            .filter(|value| used.contains(&Some(value.id)))
            .map(|value| DimensionColumn {
                value_id: Some(value.id),
                value_code: Some(value.code.clone()),
                name: value.name.clone(),
            })
            .collect();
        if used.contains(&None) {
            columns.push(DimensionColumn {
                value_id: None,
                value_code: None,
                name: NO_VALUE.into(),
            });
        }
        columns
    }
}

/// One account's totals in one column of a breakdown (`value_id` is `None`
/// for the lines with no value, and for every row when there is no breakdown).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DimensionAccountTotal {
    #[serde(flatten)]
    pub account: Account,
    pub value_id: Option<i64>,
    pub debits: Money,
    pub credits: Money,
}

/// [`Ledger::account_totals_by_dimension_on`]: account totals over a window,
/// narrowed and split as asked. Summing `rows` over `value_id` gives the
/// narrowed figure; with no narrowing it is the plain account total.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DimensionTotals {
    pub company_id: i64,
    #[serde(serialize_with = "crate::as_optional_text")]
    pub from: Option<Date>,
    #[serde(serialize_with = "crate::as_optional_text")]
    pub to: Option<Date>,
    pub through_entry_number: i64,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub view: ViewSummary,
    pub columns: Vec<DimensionColumn>,
    pub rows: Vec<DimensionAccountTotal>,
}

/// One account's cells: `(value id, debits, credits)` per column it has postings in.
type AccountCells = (Account, Vec<(Option<i64>, Money, Money)>);

/// An account's or column's debits, credits and balance on one side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct TrialFigures {
    pub debits: Money,
    pub credits: Money,
    pub debit_balance: Money,
    pub credit_balance: Money,
}

impl TrialFigures {
    const ZERO: Self = Self {
        debits: Money::ZERO,
        credits: Money::ZERO,
        debit_balance: Money::ZERO,
        credit_balance: Money::ZERO,
    };

    fn of(debits: Money, credits: Money) -> Self {
        let net = debits - credits;
        Self {
            debits,
            credits,
            debit_balance: if net.is_positive() { net } else { Money::ZERO },
            credit_balance: if (-net).is_positive() {
                -net
            } else {
                Money::ZERO
            },
        }
    }
}

/// One account of a dimensional trial balance: its figures over every column,
/// and one set per breakdown column in `cells`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DimensionTrialRow {
    #[serde(flatten)]
    pub account: Account,
    #[serde(flatten)]
    pub total: TrialFigures,
    pub cells: Vec<TrialFigures>,
}

/// The trial balance narrowed and split as asked. `total_debit` and
/// `total_credit` are the balances of the kept lines: they are equal only when
/// nothing was narrowed, because an entry may be tagged on only some of its
/// lines. Each column's own totals are `column_totals`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DimensionTrialBalance {
    pub company_id: i64,
    #[serde(serialize_with = "crate::as_text")]
    pub as_of: Date,
    pub through_entry_number: i64,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub view: ViewSummary,
    pub columns: Vec<DimensionColumn>,
    pub rows: Vec<DimensionTrialRow>,
    pub total_debit: Money,
    pub total_credit: Money,
    pub column_totals: Vec<TrialFigures>,
}

/// [`Ledger::account_totals_by_dimension_on`] for a caller that has already
/// authorized the company.
pub(crate) async fn totals_of(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    query: &TotalsQuery,
    view: &DimensionView,
) -> Result<DimensionTotals> {
    let mut window = totals::Window::new(query)?;
    let book = books::find(client, tenant, company_id)
        .await?
        .ok_or(LedgerError::BookNotOpen)?;
    let resolved = resolve(client, tenant, company_id, view).await?;
    window.filters = resolved.filters.clone();
    window.breakdown = resolved.breakdown.as_ref().map(|d| d.id);
    let (through, rows) = totals::by_dimension(client, tenant, company_id, &window).await?;
    let used: Vec<Option<i64>> = rows.iter().map(|(_, value, _, _)| *value).collect();
    Ok(DimensionTotals {
        company_id,
        from: window.from,
        to: window.to,
        through_entry_number: through,
        currency_code: book.currency_code,
        minor_units: book.minor_units,
        columns: resolved.columns(&used),
        view: resolved.summary,
        rows: rows
            .into_iter()
            .map(
                |(account, value_id, debits, credits)| DimensionAccountTotal {
                    account,
                    value_id,
                    debits,
                    credits,
                },
            )
            .collect(),
    })
}

/// [`Ledger::trial_balance_by_dimension_on`] for a caller that has already
/// authorized the company.
pub(crate) async fn trial_balance_of(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    as_of: Date,
    through_entry_number: Option<i64>,
    view: &DimensionView,
) -> Result<DimensionTrialBalance> {
    let totals = totals_of(
        client,
        tenant,
        company_id,
        &TotalsQuery {
            to: Some(as_of),
            through_entry_number,
            ..TotalsQuery::default()
        },
        view,
    )
    .await?;
    let mut by_account: BTreeMap<(String, i64), AccountCells> = BTreeMap::new();
    for row in totals.rows {
        by_account
            .entry((row.account.code.clone(), row.account.id))
            .or_insert_with(|| (row.account.clone(), Vec::new()))
            .1
            .push((row.value_id, row.debits, row.credits));
    }
    let mut column_totals = vec![TrialFigures::ZERO; totals.columns.len()];
    let mut rows = Vec::new();
    for (account, cells) in by_account.into_values() {
        let mut shown = Vec::with_capacity(totals.columns.len());
        for column in &totals.columns {
            let (debits, credits) = cells
                .iter()
                .filter(|(value, _, _)| *value == column.value_id)
                .fold((Money::ZERO, Money::ZERO), |(d, c), (_, debit, credit)| {
                    (d + *debit, c + *credit)
                });
            shown.push(TrialFigures::of(debits, credits));
        }
        let total = cells
            .iter()
            .fold((Money::ZERO, Money::ZERO), |(d, c), (_, debit, credit)| {
                (d + *debit, c + *credit)
            });
        for (sum, cell) in column_totals.iter_mut().zip(&shown) {
            sum.debits = sum.debits + cell.debits;
            sum.credits = sum.credits + cell.credits;
            sum.debit_balance = sum.debit_balance + cell.debit_balance;
            sum.credit_balance = sum.credit_balance + cell.credit_balance;
        }
        rows.push(DimensionTrialRow {
            account,
            total: TrialFigures::of(total.0, total.1),
            cells: shown,
        });
    }
    Ok(DimensionTrialBalance {
        company_id,
        as_of,
        through_entry_number: totals.through_entry_number,
        currency_code: totals.currency_code,
        minor_units: totals.minor_units,
        total_debit: rows.iter().map(|r| r.total.debit_balance).sum(),
        total_credit: rows.iter().map(|r| r.total.credit_balance).sum(),
        column_totals,
        view: totals.view,
        columns: totals.columns,
        rows,
    })
}

/// [`Ledger::list_entries_by_dimension_on`] for a caller that has already
/// authorized the company.
pub(crate) async fn entries_of(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    query: &EntryQuery,
    filters: &[DimensionSlice],
) -> Result<Vec<crate::Entry>> {
    let resolved = resolve(
        client,
        tenant,
        company_id,
        &DimensionView {
            filters: filters.to_vec(),
            breakdown: None,
        },
    )
    .await?;
    crate::entries::list_filtered(client, tenant, company_id, query, &resolved.filters).await
}

impl Ledger {
    /// Account totals over a window like [`Ledger::account_totals_on`],
    /// narrowed to `view.filters` and, with `view.breakdown`, one row per
    /// account and value of that dimension (`finance.ledger.view`). The same
    /// pin and window reproduce the same figures.
    pub async fn account_totals_by_dimension_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        query: &TotalsQuery,
        view: &DimensionView,
    ) -> Result<DimensionTotals> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        totals_of(client, scope.tenant(), company_id, query, view).await
    }

    /// The trial balance as of a date like [`Ledger::trial_balance_on`],
    /// narrowed and split as asked (`finance.ledger.view`).
    pub async fn trial_balance_by_dimension_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        as_of: Date,
        through_entry_number: Option<i64>,
        view: &DimensionView,
    ) -> Result<DimensionTrialBalance> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        trial_balance_of(
            client,
            scope.tenant(),
            company_id,
            as_of,
            through_entry_number,
            view,
        )
        .await
    }

    /// Entries like [`Ledger::list_entries_on`], keeping only those with a line
    /// (on `query.account_id` when given) that satisfies every filter
    /// (`finance.ledger.view`). The lines of a returned entry are all of its
    /// lines, each with its own dimension values, so a reader adds up the ones
    /// that match.
    pub async fn list_entries_by_dimension_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        query: &EntryQuery,
        filters: &[DimensionSlice],
    ) -> Result<Vec<crate::Entry>> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        entries_of(client, scope.tenant(), company_id, query, filters).await
    }

    /// Whether a line's stored values satisfy every filter, for a reader
    /// adding up the matching lines of [`Ledger::list_entries_by_dimension_on`].
    pub fn line_matches(line: &crate::EntryLine, filters: &[DimensionSlice]) -> bool {
        filters.iter().all(|slice| {
            let tagged = line
                .dimensions
                .iter()
                .find(|d| d.dimension_code == slice.dimension);
            match tagged {
                Some(tag) => slice
                    .values
                    .iter()
                    .any(|code| code.eq_ignore_ascii_case(&tag.value_code)),
                None => slice.include_untagged,
            }
        })
    }
}
