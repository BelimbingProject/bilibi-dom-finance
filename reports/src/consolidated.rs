//! Consolidated profit and loss and balance sheet for a consolidation group:
//! the ordinary statement sections over the group sum, with one column per
//! full member, the adjustment company's column and the group total, or the
//! fiscal comparative columns of a layout over the group total.
//!
//! Every member keeps its own company and book, so this module reads each
//! member's figures through the ledger facade and adds them by account code
//! (the chart SBG's companies share). It is not a second statement engine:
//! the same `layout::sections` arrange the accounts and the same
//! `statement::profit_and_loss` / `statement::balance_sheet` add the columns.
//! A full member is consolidated at its share, which the database keeps at
//! exactly 100, so the group total is the straight sum of the member columns;
//! an equity-accounted associate is named in the note and never summed line
//! by line.

use crate::comparatives::{
    self, ColumnSpec, ComparativeKind, ComparativeNote, ComparativeRequest, Resolved,
};
use crate::{Column, Group, Reports, ReportsError, Result};
use bilibi_agent_api::OperationClient;
use bilibi_finance_consolidation::{ConsolidationError, Member, MemberMethod};
use bilibi_finance_ledger::{
    Account, AccountTotal, AccountType, FieldError, FiscalYear, LedgerError, MinorUnits, Money,
    TotalsQuery,
};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// What a consolidated report asks for.
#[derive(Clone, Debug)]
pub struct ConsolidatedRequest {
    /// The consolidation group to report.
    pub group_id: i64,
    /// The company whose chart, report sections, currency and fiscal years
    /// arrange the report: the page's current company.
    pub company_id: i64,
    /// The profit and loss or the balance sheet.
    pub report: ComparativeKind,
    /// The reporting period's end date: its fiscal year is BASE and its month
    /// is the elapsed month.
    pub anchor: Date,
    /// A column layout over the group total. Empty shows the member columns.
    pub columns: Vec<ColumnSpec>,
    /// The layout's name, for the report's heading.
    pub layout: Option<String>,
    /// Break the members down at this window instead of the anchor's year to
    /// date (the page's drill from a group column). A period for the profit
    /// and loss, an as-of date for the balance sheet.
    pub member_window: Option<Column>,
}

/// One member company as a consolidated report lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConsolidatedMember {
    pub member_id: i64,
    pub company_id: i64,
    pub company_name: String,
    pub method: MemberMethod,
    pub share: String,
    pub adjustment: bool,
    /// Its column in a member view; absent for an associate, which is never
    /// summed line by line.
    pub column: Option<usize>,
    /// Whether its book is open: a full member without one adds 0.
    pub has_book: bool,
    /// The last entry counted in its book, in a member view.
    pub through_entry_number: Option<i64>,
}

/// The group behind a consolidated report's columns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConsolidationNote {
    pub group_id: i64,
    pub group_name: String,
    pub parent_label: String,
    /// The full members summed, in column order, the adjustment company last.
    pub members: Vec<ConsolidatedMember>,
    /// Equity-accounted associates: named, never summed line by line.
    pub associates: Vec<ConsolidatedMember>,
    /// The window the member columns cover, in a member view.
    pub member_window: Option<Column>,
    /// The group total's column in a member view.
    pub group_total: Option<usize>,
    /// The report kind, so a cell can address the member view of one column.
    pub report: ComparativeKind,
    /// The layout's name, when the columns came from one.
    pub layout: Option<String>,
}

/// The chart of every company of the group, one row per account code, with
/// each company's account id mapped to its row.
#[derive(Default)]
struct Merged {
    accounts: Vec<Account>,
    by_code: BTreeMap<String, usize>,
    /// Per company: its account id -> the row's account id.
    rows: BTreeMap<i64, BTreeMap<i64, i64>>,
    /// Per company: account code -> its own account id.
    codes: BTreeMap<i64, BTreeMap<String, i64>>,
}

impl Merged {
    /// Adds one company's chart. The first chart read names a shared code and
    /// its account type; a later company's same code is the same row.
    fn add_chart(&mut self, company: i64, accounts: Vec<Account>) {
        let mut rows = BTreeMap::new();
        let mut codes = BTreeMap::new();
        for account in accounts {
            codes.insert(account.code.clone(), account.id);
            let index = match self.by_code.get(&account.code) {
                Some(index) => *index,
                None => {
                    self.by_code
                        .insert(account.code.clone(), self.accounts.len());
                    self.accounts.push(account.clone());
                    self.accounts.len() - 1
                }
            };
            rows.insert(account.id, self.accounts[index].id);
        }
        self.rows.insert(company, rows);
        self.codes.insert(company, codes);
    }

    /// Adds one company's account totals into a summed column.
    fn add(
        &self,
        company: i64,
        totals: &[AccountTotal],
        column: &mut HashMap<i64, (Money, Money)>,
    ) {
        let Some(rows) = self.rows.get(&company) else {
            return;
        };
        for total in totals {
            let Some(row) = rows.get(&total.account.id) else {
                continue;
            };
            let sum = column.entry(*row).or_insert((Money::ZERO, Money::ZERO));
            sum.0 = sum.0 + total.debits;
            sum.1 = sum.1 + total.credits;
        }
    }
}

/// A refusal about the group, in a person's words on a field.
fn refused(field: &'static str, message: impl Into<String>) -> ReportsError {
    ReportsError::Ledger(LedgerError::Invalid(vec![FieldError::new(field, message)]))
}

fn consolidation_refusal(error: ConsolidationError) -> ReportsError {
    match error {
        ConsolidationError::Unauthorized => ReportsError::Unauthorized,
        ConsolidationError::NotFound => {
            refused("group_id", "Choose a consolidation group of this tenant.")
        }
        ConsolidationError::Invalid(fields) => ReportsError::Ledger(LedgerError::Invalid(fields)),
        ConsolidationError::Failed(error) => ReportsError::Failed(error),
    }
}

/// One column added onto another.
fn add_into(total: &mut HashMap<i64, (Money, Money)>, column: &HashMap<i64, (Money, Money)>) {
    for (id, (debits, credits)) in column {
        let sum = total.entry(*id).or_insert((Money::ZERO, Money::ZERO));
        sum.0 = sum.0 + *debits;
        sum.1 = sum.1 + *credits;
    }
}

/// The ledger window a display column reads, or none for a calculated column.
fn window_query(column: Column, exclude_closing: bool) -> Option<TotalsQuery> {
    match column {
        Column::Period { from, to } => Some(TotalsQuery {
            from: Some(from),
            to: Some(to),
            through_entry_number: None,
            exclude_closing,
        }),
        Column::AsOf { as_of } => Some(TotalsQuery {
            to: Some(as_of),
            ..TotalsQuery::default()
        }),
        _ => None,
    }
}

/// The member columns of a member view, and the group total after them (its
/// window, named by `ConsolidationNote::group_total`).
fn member_display(members: &[ConsolidatedMember], window: Column) -> Vec<Column> {
    members
        .iter()
        .map(|member| Column::Member {
            company_id: member.company_id,
            adjustment: member.adjustment,
        })
        .chain(std::iter::once(window))
        .collect()
}

/// Gives every row the account id of each member column's own chart, so a
/// cell drills into the right company.
fn attach_member_accounts(groups: &mut [Group], merged: &Merged, note: &ConsolidationNote) {
    for group in groups {
        for section in &mut group.sections {
            for row in &mut section.rows {
                let mut ids = vec![None; note.members.len() + 1];
                for (index, member) in note.members.iter().enumerate() {
                    if let Some(id) = merged
                        .codes
                        .get(&member.company_id)
                        .and_then(|codes| codes.get(&row.code))
                    {
                        ids[index] = Some(*id);
                    }
                }
                row.member_accounts = Some(ids);
            }
        }
    }
}

impl Reports {
    /// A consolidated profit and loss or balance sheet of one group. Every
    /// member is read through the ledger facade at its own entry cutoff, so
    /// the caller needs `finance.consolidation.view` for the group and
    /// `finance.ledger.view` for the arranging company and every member.
    pub async fn consolidated(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        request: &ConsolidatedRequest,
    ) -> Result<crate::ComparativeStatement> {
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        self.consolidated_on(&**client, scope, request).await
    }

    pub(crate) async fn consolidated_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        request: &ConsolidatedRequest,
    ) -> Result<crate::ComparativeStatement> {
        let group = self
            .consolidation
            .get_group_on(client.sql_client().await?, scope, request.group_id)
            .await
            .map_err(consolidation_refusal)?;
        let book = self
            .ledger
            .get_book_on(client, scope, request.company_id)
            .await?;
        let currency = book.currency_code.clone();
        let units = book.minor_units;
        let (mut members, associates) = self
            .group_members(client, scope, &group, &currency, units)
            .await?;

        let years = self
            .ledger
            .list_fiscal_years_on(client, scope, request.company_id)
            .await?;
        let layout = self
            .layout(client.sql_client().await?, scope, request.company_id)
            .await?;
        let mut merged = Merged::default();
        merged.add_chart(
            request.company_id,
            self.ledger
                .list_accounts_on(client, scope, request.company_id)
                .await?,
        );
        for member in &members {
            let chart = self
                .ledger
                .list_accounts_on(client, scope, member.company_id)
                .await?;
            merged.add_chart(member.company_id, chart);
        }

        let member_mode = request.columns.is_empty() || request.member_window.is_some();
        if request.member_window.is_some()
            && (!request.columns.is_empty() || request.layout.is_some())
        {
            let field = match request.report {
                ComparativeKind::ProfitAndLoss => "member_from",
                ComparativeKind::BalanceSheet => "member_to",
            };
            return Err(refused(
                field,
                "Give either a column layout or a member window, not both.",
            ));
        }
        let resolved: Option<Resolved> = if member_mode {
            None
        } else {
            Some(comparatives::resolve(
                &years,
                &ComparativeRequest {
                    report: request.report,
                    anchor: request.anchor,
                    columns: request.columns.clone(),
                    layout: request.layout.clone(),
                },
            )?)
        };
        let member_window = if member_mode {
            Some(
                request
                    .member_window
                    .unwrap_or_else(|| self.default_member_window(&years, request)),
            )
        } else {
            None
        };

        let mut pins = HashMap::new();
        let read = if let Some(window) = member_window {
            self.member_read(
                client,
                scope,
                request,
                &merged,
                &mut members,
                &layout,
                window,
                currency,
                units,
            )
            .await?
        } else {
            self.layout_read(
                client,
                scope,
                request,
                &merged,
                &members,
                &layout,
                resolved.as_ref().ok_or(ReportsError::InvalidOption)?,
                &mut pins,
                currency,
                units,
            )
            .await?
        };

        let arranged = read.arrange(request.report.as_str());
        let (display, labels) = match (&resolved, member_mode) {
            (Some(resolved), false) => comparatives::display_columns(&request.columns, resolved),
            _ => (
                member_display(
                    &members,
                    member_window.unwrap_or(Column::AsOf {
                        as_of: request.anchor,
                    }),
                ),
                Vec::new(),
            ),
        };
        let mut header = read.header(display);
        if !member_mode {
            header.comparative = Some(ComparativeNote {
                layout: request
                    .layout
                    .clone()
                    .unwrap_or_else(|| "Custom columns".into()),
                labels,
            });
        }
        header.consolidation = Some(ConsolidationNote {
            group_id: group.id,
            group_name: group.name.clone(),
            parent_label: group.parent_label.clone(),
            group_total: member_mode.then_some(members.len()),
            members: members.clone(),
            associates,
            member_window,
            report: request.report,
            layout: if member_mode {
                None
            } else {
                request.layout.clone()
            },
        });
        let note = header
            .consolidation
            .clone()
            .ok_or(ReportsError::InvalidOption)?;

        let statement = match request.report {
            ComparativeKind::ProfitAndLoss => {
                let (mut groups, mut net_income) = crate::statement::profit_and_loss(
                    &read.accounts,
                    &arranged.sections,
                    &arranged.membership,
                    &read.columns,
                );
                if let (Some(resolved), false) = (&resolved, member_mode) {
                    comparatives::extend_groups(&mut groups, resolved, units);
                    net_income = resolved.extend(&net_income, units);
                }
                if member_mode {
                    attach_member_accounts(&mut groups, &merged, &note);
                }
                crate::ComparativeStatement::Profit(crate::ProfitAndLoss {
                    header,
                    unmatched_codes: arranged.unmatched,
                    groups,
                    net_income,
                    ratios: Vec::new(),
                })
            }
            ComparativeKind::BalanceSheet => {
                let mut sheet = crate::statement::balance_sheet(
                    &read.accounts,
                    &arranged.sections,
                    &arranged.membership,
                    &read.columns,
                );
                let (current, earlier) = if member_mode {
                    let current = self
                        .current_earnings(
                            client,
                            scope,
                            member_window.unwrap_or(Column::AsOf {
                                as_of: request.anchor,
                            }),
                            &members,
                            &years,
                        )
                        .await?;
                    let earlier = sheet
                        .earnings
                        .iter()
                        .zip(&current)
                        .map(|(total, current)| current.map(|current| *total - current))
                        .collect();
                    (current, earlier)
                } else if let Some(resolved) = &resolved {
                    let mut current: Vec<Money> = Vec::new();
                    for window in &resolved.earnings {
                        let mut total = Money::ZERO;
                        for member in &members {
                            if !member.has_book {
                                continue;
                            }
                            let mut query = (*window).clone();
                            if let Some(through) = pins.get(&member.company_id) {
                                query.through_entry_number = Some(*through);
                            }
                            let totals = self
                                .ledger
                                .account_totals_on(client, scope, member.company_id, &query)
                                .await?;
                            for row in &totals.rows {
                                if matches!(
                                    row.account.account_type,
                                    AccountType::Income | AccountType::Expense
                                ) {
                                    total = total + (row.credits - row.debits);
                                }
                            }
                        }
                        current.push(total);
                    }
                    let earlier: Vec<Money> = sheet
                        .earnings
                        .iter()
                        .zip(&current)
                        .map(|(total, current)| *total - *current)
                        .collect();
                    comparatives::extend_groups(&mut sheet.groups, resolved, units);
                    sheet.earnings = resolved.extend(&sheet.earnings, units);
                    let current = resolved
                        .extend(&current, units)
                        .into_iter()
                        .map(Some)
                        .collect();
                    let earlier = resolved
                        .extend(&earlier, units)
                        .into_iter()
                        .map(Some)
                        .collect();
                    sheet.total_assets = resolved.extend(&sheet.total_assets, units);
                    sheet.total_liabilities_and_equity =
                        resolved.extend(&sheet.total_liabilities_and_equity, units);
                    (current, earlier)
                } else {
                    (Vec::new(), Vec::new())
                };
                if member_mode {
                    attach_member_accounts(&mut sheet.groups, &merged, &note);
                }
                crate::ComparativeStatement::Balance(crate::BalanceSheet {
                    header,
                    unmatched_codes: arranged.unmatched,
                    groups: sheet.groups,
                    earnings: sheet.earnings,
                    current_year_earnings: current,
                    earlier_years_earnings: earlier,
                    total_assets: sheet.total_assets,
                    total_liabilities_and_equity: sheet.total_liabilities_and_equity,
                    ratios: Vec::new(),
                })
            }
        };
        Ok(statement)
    }

    /// The group's full members (adjustment last) and its associates, each
    /// member's book checked against the arranging company's.
    async fn group_members(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        group: &bilibi_finance_consolidation::Group,
        currency: &str,
        units: MinorUnits,
    ) -> Result<(Vec<ConsolidatedMember>, Vec<ConsolidatedMember>)> {
        let mut members: Vec<&Member> = Vec::new();
        let mut associates = Vec::new();
        for member in &group.members {
            if member.method == MemberMethod::Equity {
                associates.push(ConsolidatedMember {
                    member_id: member.id,
                    company_id: member.company_id,
                    company_name: member.company_name.clone(),
                    method: member.method,
                    share: member.share.clone(),
                    adjustment: false,
                    column: None,
                    has_book: false,
                    through_entry_number: None,
                });
            } else {
                members.push(member);
            }
        }
        members.sort_by_key(|member| member.adjustment);
        let mut full = Vec::with_capacity(members.len());
        for member in members {
            let open = match self
                .ledger
                .get_book_on(client, scope, member.company_id)
                .await
            {
                Ok(member_book) => {
                    if member_book.currency_code != currency || member_book.minor_units != units {
                        return Err(refused(
                            "group_id",
                            format!(
                                "{} keeps its book in {}, so it cannot be added to a report in {}. A group report adds companies that keep the same currency and decimal places.",
                                member.company_name, member_book.currency_code, currency
                            ),
                        ));
                    }
                    true
                }
                Err(LedgerError::BookNotOpen) => false,
                Err(error) => return Err(error.into()),
            };
            full.push(ConsolidatedMember {
                member_id: member.id,
                company_id: member.company_id,
                company_name: member.company_name.clone(),
                method: member.method,
                share: member.share.clone(),
                adjustment: member.adjustment,
                column: Some(full.len()),
                has_book: open,
                through_entry_number: None,
            });
        }
        Ok((full, associates))
    }

    /// The member view's default window: the anchor's fiscal year to date for
    /// the profit and loss (the anchor's month when no fiscal year contains
    /// it), and the anchor for the balance sheet.
    fn default_member_window(&self, years: &[FiscalYear], request: &ConsolidatedRequest) -> Column {
        match request.report {
            ComparativeKind::BalanceSheet => Column::AsOf {
                as_of: request.anchor,
            },
            ComparativeKind::ProfitAndLoss => {
                let year = years.iter().find(|year| {
                    year.start_date <= request.anchor && request.anchor <= year.end_date
                });
                Column::Period {
                    from: year.map_or(request.anchor.first_of_month(), |year| year.start_date),
                    to: request.anchor.last_of_month(),
                }
            }
        }
    }

    /// One window for every full member as its own column, and their sum as
    /// the group total column.
    #[allow(clippy::too_many_arguments)]
    async fn member_read(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        request: &ConsolidatedRequest,
        merged: &Merged,
        members: &mut [ConsolidatedMember],
        layout: &Value,
        window: Column,
        currency: String,
        units: MinorUnits,
    ) -> Result<crate::Read> {
        let query = window_query(window, request.report == ComparativeKind::ProfitAndLoss)
            .ok_or(ReportsError::InvalidOption)?;
        let mut columns = Vec::with_capacity(members.len() + 1);
        let mut through = None;
        for member in members.iter_mut() {
            let mut column = HashMap::new();
            if member.has_book {
                let totals = self
                    .ledger
                    .account_totals_on(client, scope, member.company_id, &query)
                    .await?;
                merged.add(member.company_id, &totals.rows, &mut column);
                member.through_entry_number = Some(totals.through_entry_number);
                if member.company_id == request.company_id {
                    through = Some(totals.through_entry_number);
                }
            }
            columns.push(column);
        }
        let mut total = HashMap::new();
        for column in &columns {
            add_into(&mut total, column);
        }
        columns.push(total);
        let through = match through {
            Some(through) => through,
            None => {
                self.ledger
                    .account_totals_on(client, scope, request.company_id, &query)
                    .await?
                    .through_entry_number
            }
        };
        Ok(crate::Read {
            company_id: request.company_id,
            currency_code: currency,
            minor_units: units,
            through_entry_number: through,
            accounts: merged.accounts.clone(),
            columns,
            layout: layout.clone(),
            cash_defaults: None,
            dimensions: None,
        })
    }

    /// The layout's ledger columns over the group total.
    #[allow(clippy::too_many_arguments)]
    async fn layout_read(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        request: &ConsolidatedRequest,
        merged: &Merged,
        members: &[ConsolidatedMember],
        layout: &Value,
        resolved: &Resolved,
        pins: &mut HashMap<i64, i64>,
        currency: String,
        units: MinorUnits,
    ) -> Result<crate::Read> {
        let windows = resolved.windows();
        let mut columns = Vec::with_capacity(windows.len());
        for window in &windows {
            let mut total = HashMap::new();
            for member in members {
                if !member.has_book {
                    continue;
                }
                let mut query = (*window).clone();
                if let Some(through) = pins.get(&member.company_id) {
                    query.through_entry_number = Some(*through);
                }
                let totals = self
                    .ledger
                    .account_totals_on(client, scope, member.company_id, &query)
                    .await?;
                pins.entry(member.company_id)
                    .or_insert(totals.through_entry_number);
                merged.add(member.company_id, &totals.rows, &mut total);
            }
            columns.push(total);
        }
        let through = match pins.get(&request.company_id) {
            Some(through) => *through,
            None => match windows.first() {
                Some(window) => {
                    self.ledger
                        .account_totals_on(client, scope, request.company_id, window)
                        .await?
                        .through_entry_number
                }
                None => return Err(ReportsError::InvalidOption),
            },
        };
        Ok(crate::Read {
            company_id: request.company_id,
            currency_code: currency,
            minor_units: units,
            through_entry_number: through,
            accounts: merged.accounts.clone(),
            columns,
            layout: layout.clone(),
            cash_defaults: None,
            dimensions: None,
        })
    }

    /// The current financial year's earnings in each member view column (and
    /// the group total), absent where no fiscal year covers the anchor.
    async fn current_earnings(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        window: Column,
        members: &[ConsolidatedMember],
        years: &[FiscalYear],
    ) -> Result<Vec<Option<Money>>> {
        let as_of = match window {
            Column::Period { to, .. } => to,
            Column::AsOf { as_of } => as_of,
            _ => return Ok(vec![None; members.len() + 1]),
        };
        let Some(start) = years
            .iter()
            .find(|year| year.start_date <= as_of && as_of <= year.end_date)
            .map(|year| year.start_date)
        else {
            return Ok(vec![None; members.len() + 1]);
        };
        let query = TotalsQuery {
            from: Some(start),
            to: Some(as_of),
            ..TotalsQuery::default()
        };
        let mut values = Vec::with_capacity(members.len() + 1);
        let mut total = Money::ZERO;
        for member in members {
            let mut current = Money::ZERO;
            if member.has_book {
                let mut query = query.clone();
                query.through_entry_number = member.through_entry_number;
                let totals = self
                    .ledger
                    .account_totals_on(client, scope, member.company_id, &query)
                    .await?;
                for row in &totals.rows {
                    if matches!(
                        row.account.account_type,
                        AccountType::Income | AccountType::Expense
                    ) {
                        current = current + (row.credits - row.debits);
                    }
                }
            }
            total = total + current;
            values.push(Some(current));
        }
        values.push(Some(total));
        Ok(values)
    }
}
