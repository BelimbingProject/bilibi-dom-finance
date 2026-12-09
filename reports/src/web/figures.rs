//! Presentation of Bilimbi Reports.Web.Figures. Never calculates ledger totals.
use super::activity::activity;
use super::statements::{render_cash_flow, render_changes_in_equity};
use super::{render as page_render, PATH};
use crate::{
    AccountActivity, BalanceSheet, CashFlow, CashPosition, ChangesInEquity, Column, Group, Header,
    Overview, ProfitAndLoss, Section,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_finance_ledger::{AccountType, MinorUnits, Money, People, NO_VALUE_CHOICE};
use bilibi_ui::{
    params, Alert, BuiltinColumn, Card, EmptyState, FlexRow, FlexTable, Html, ListColumns,
    ListState, RecordLink, SectionHeading, StatItem, StatStrip, StatusKind, TableEmpty,
};
use std::collections::HashMap;

pub(super) enum Report {
    Overview(Overview),
    Profit(ProfitAndLoss),
    Balance(BalanceSheet),
    Cash(CashPosition),
    CashFlow(Box<CashFlow>),
    Equity(ChangesInEquity),
    Activity(AccountActivity),
}
impl From<crate::issued::LiveStatement> for Report {
    fn from(stmt: crate::issued::LiveStatement) -> Self {
        match stmt {
            crate::issued::LiveStatement::Profit(r) => Self::Profit(r),
            crate::issued::LiveStatement::Balance(r) => Self::Balance(r),
            crate::issued::LiveStatement::Cash(r) => Self::Cash(r),
            crate::issued::LiveStatement::CashFlow(r) => Self::CashFlow(r),
            crate::issued::LiveStatement::Equity(r) => Self::Equity(r),
        }
    }
}
impl Report {
    pub(super) fn header(&self) -> Option<&Header> {
        match self {
            Self::Overview(r) => Some(&r.header),
            Self::Profit(r) => Some(&r.header),
            Self::Balance(r) => Some(&r.header),
            Self::Cash(r) => Some(&r.header),
            Self::CashFlow(r) => Some(&r.header),
            Self::Equity(r) => Some(&r.header),
            Self::Activity(_) => None,
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render(
        &self,
        columns: &mut HashMap<String, ListColumns>,
        list: &ListState,
        query: &HashMap<String, String>,
        display: &DisplayContext,
        names: &People,
        framed: bool,
        cross_company: Option<&str>,
    ) -> Result<Vec<Html>> {
        let mut parts = Vec::new();
        let unmatched = match self {
            Self::Profit(r) => &r.unmatched_codes[..],
            Self::Balance(r) => &r.unmatched_codes,
            Self::Cash(r) => &r.unmatched_codes,
            Self::CashFlow(r) => &r.unmatched_codes,
            _ => &[],
        };
        if !unmatched.is_empty() {
            parts.push(render(Alert {
                kind: StatusKind::Warning,
                class: "mb-3",
                body: Html::text(&format!(
                    "The report sections name account codes the chart does not have: {}.",
                    unmatched.join(", ")
                )),
                ..Alert::default()
            })?);
        }
        match self {
            Self::Overview(r) => parts.extend(overview(r, columns, list, query, display)?),
            Self::Activity(r) => parts.extend(activity(
                r,
                columns,
                list,
                query,
                display,
                names,
                cross_company,
            )?),
            Self::CashFlow(r) => parts.extend(render_cash_flow(r, columns, list, display, framed)?),
            Self::Equity(r) => {
                parts.extend(render_changes_in_equity(r, columns, list, display, framed)?)
            }
            Self::Profit(r) => {
                let mut rows = Vec::new();
                for g in &r.groups {
                    group(&mut rows, "profit-and-loss", g, &r.header, framed, query)?;
                }
                rows.push(total(
                    "profit-and-loss-net-income",
                    "Net income",
                    &r.net_income,
                    &r.header,
                )?);
                ratio_rows(&mut rows, "profit-and-loss", &r.ratios, &r.header)?;
                let empty = r.groups.iter().all(|g| g.sections.is_empty()) && r.ratios.is_empty();
                parts.push(statement(
                    "profit-and-loss",
                    &r.header,
                    rows,
                    empty.then_some((
                        "No income or expenses",
                        "No entry in these periods posts to an income or expense account.",
                    )),
                    columns,
                    list,
                    display,
                )?);
            }
            Self::Balance(r) => {
                let mut rows = Vec::new();
                for g in &r.groups {
                    // Earnings are already included in the facade's equity total.
                    let mut grouped = Vec::new();
                    group(&mut grouped, "balance-sheet", g, &r.header, framed, query)?;
                    if g.account_type == AccountType::Equity {
                        let last = grouped.pop().expect("group total");
                        grouped.push(extra_optional(
                            "balance-sheet-current-earnings",
                            "Current year earnings",
                            &r.current_year_earnings,
                            &r.header,
                        )?);
                        grouped.push(extra_optional(
                            "balance-sheet-earlier-earnings",
                            "Earlier years’ earnings, not yet closed",
                            &r.earlier_years_earnings,
                            &r.header,
                        )?);
                        if r.current_year_earnings.iter().any(Option::is_none) {
                            let unassigned: Vec<_> = r
                                .earnings
                                .iter()
                                .zip(&r.current_year_earnings)
                                .map(|(total, current)| current.is_none().then_some(*total))
                                .collect();
                            grouped.push(extra_optional(
                                "balance-sheet-earnings",
                                "Unclosed earnings (financial year not defined)",
                                &unassigned,
                                &r.header,
                            )?);
                        }
                        grouped.push(last);
                    }
                    rows.extend(grouped);
                }
                rows.push(total(
                    "balance-sheet-total-liabilities-and-equity",
                    "Total liabilities and equity",
                    &r.total_liabilities_and_equity,
                    &r.header,
                )?);
                ratio_rows(&mut rows, "balance-sheet", &r.ratios, &r.header)?;
                parts.push(statement(
                    "balance-sheet",
                    &r.header,
                    rows,
                    None,
                    columns,
                    list,
                    display,
                )?);
            }
            Self::Cash(r) => {
                let mut rows = Vec::new();
                sections(
                    &mut rows,
                    "cash-position",
                    "cash",
                    &r.sections,
                    &r.header,
                    framed,
                    query,
                )?;
                rows.push(total(
                    "cash-position-cash-total",
                    "Total cash",
                    &r.totals,
                    &r.header,
                )?);
                parts.push(statement("cash-position",&r.header,rows,r.sections.is_empty().then_some(("No cash accounts configured","Add a bank account in Bank reconciliation, or choose accounts in Report sections.")),columns,list,display)?);
            }
        }
        Ok(parts)
    }
}

fn overview(
    r: &Overview,
    columns: &mut HashMap<String, ListColumns>,
    list: &ListState,
    query: &HashMap<String, String>,
    display: &DisplayContext,
) -> Result<Vec<Html>> {
    let mut rows = Vec::new();
    let figures = [
        ("income", "Income", &r.income),
        ("expense", "Expenses", &r.expense),
        ("net-income", "Net income", &r.net_income),
        ("assets", "Assets", &r.assets),
        ("liabilities", "Liabilities", &r.liabilities),
        ("equity", "Equity", &r.equity),
        ("cash", "Cash", &r.cash),
    ];
    for (id, label, values) in figures {
        let mut row = row(&format!("overview-figure-{id}"));
        row = row.slot("account", Html::text(label));
        for (i, value) in values.iter().enumerate() {
            row = row.slot(
                &format!("v{i}"),
                text("", &amount(*value, r.header.minor_units), false)?,
            );
        }
        row = row.slot(
            "change",
            text(
                "",
                &amount(values[0] - values[1], r.header.minor_units),
                false,
            )?,
        );
        rows.push(row);
    }
    let mut strips = Vec::new();
    for (id, title, view, range) in [
        (
            "overview-profit-and-loss",
            "Profit and loss",
            "profit-and-loss",
            0..3,
        ),
        (
            "overview-position",
            "Financial position",
            "balance-sheet",
            3..6,
        ),
        ("overview-cash", "Cash position", "cash-position", 6..7),
    ] {
        let mut q = query.clone();
        q.insert("view".into(), view.into());
        strips.push(render(StatStrip {
            id,
            title,
            href: &params::address(PATH, &q),
            items: range
                .map(|i| {
                    StatItem::number(figures[i].1, amount(figures[i].2[0], r.header.minor_units))
                })
                .collect(),
        })?);
    }
    let mut labels = vec![("account".into(), "Figure".into())];
    labels.extend(
        r.header
            .columns
            .iter()
            .enumerate()
            .map(|(i, c)| (format!("v{i}"), column_label(c, &r.header, display, i))),
    );
    labels.push(("change".into(), "Change".into()));
    let table = table(
        "overview-figures",
        &labels,
        rows,
        "Headline figures against the comparison period",
        None,
        columns,
        list,
    )?;
    Ok(vec![
        render(OverviewView { strips })?,
        render(Card {
            id: "overview-comparison",
            class: "mt-4",
            inner_class: "p-0",
            body: table,
            ..Card::default()
        })?,
    ])
}

fn group(
    rows: &mut Vec<FlexRow>,
    id: &str,
    g: &Group,
    h: &Header,
    framed: bool,
    query: &HashMap<String, String>,
) -> Result<()> {
    let key = g.account_type.as_str();
    rows.push(heading(
        &format!("{id}-{key}"),
        type_label(g.account_type),
        h.columns.len(),
    )?);
    sections(rows, id, key, &g.sections, h, framed, query)?;
    rows.push(total(
        &format!("{id}-{key}-total"),
        &format!("Total {}", type_label(g.account_type).to_lowercase()),
        &g.totals,
        h,
    )?);
    Ok(())
}
fn sections(
    rows: &mut Vec<FlexRow>,
    id: &str,
    group: &str,
    sections: &[Section],
    h: &Header,
    framed: bool,
    query: &HashMap<String, String>,
) -> Result<()> {
    for (index, section) in sections.iter().enumerate() {
        if let Some(name) = &section.name {
            rows.push(heading(
                &format!("{id}-{group}-section-{index}"),
                name,
                h.columns.len(),
            )?);
        }
        for a in &section.rows {
            let dom_id = format!("{id}-account-{}", a.account_id);
            let mut row = row(&dom_id).slot(
                "account",
                render(AccountName {
                    name: &a.name,
                    code: &a.code,
                })?,
            );
            for (i, value) in a.amounts.iter().enumerate() {
                if matches!(h.columns[i], Column::Calculated(_) | Column::Budget { .. }) {
                    row = row.slot(
                        &format!("v{i}"),
                        text(&format!("{dom_id}-{i}"), &figure(h, i, *value), false)?,
                    );
                    continue;
                }
                if h.consolidation.as_ref().and_then(|note| note.group_total) == Some(i) {
                    row = row.slot(
                        &format!("v{i}"),
                        text(&format!("{dom_id}-{i}"), &figure(h, i, *value), false)?,
                    );
                    continue;
                }
                if let Some((href, group)) = member_breakdown(h, &h.columns[i], i, query) {
                    row = row.slot(
                        &format!("v{i}"),
                        render(RecordLink {
                            workspace: framed,
                            kind: "finance/consolidation",
                            record_id: &group.to_string(),
                            href: &href,
                            class: "tabular-nums text-link hover:underline",
                            body: text(
                                &format!("{dom_id}-{i}"),
                                &amount(*value, h.minor_units),
                                false,
                            )?,
                        })?,
                    );
                    continue;
                }
                let mut q = HashMap::from([("through".into(), h.through_entry_number.to_string())]);
                let mut account = Some(a.account_id);
                match h.columns[i] {
                    Column::Calculated(_) | Column::Budget { .. } => {}
                    Column::Member { company_id, .. } => {
                        account = a
                            .member_accounts
                            .as_ref()
                            .and_then(|ids| ids.get(i))
                            .copied()
                            .flatten();
                        q.insert("company".into(), company_id.to_string());
                        // Entry numbers count per company: the member's own pin,
                        // never the arranging company's.
                        match h
                            .consolidation
                            .as_ref()
                            .and_then(|note| {
                                note.members.iter().find(|m| m.company_id == company_id)
                            })
                            .and_then(|member| member.through_entry_number)
                        {
                            Some(through) => {
                                q.insert("through".into(), through.to_string());
                            }
                            None => {
                                q.remove("through");
                            }
                        }
                        match h.consolidation.as_ref().and_then(|note| note.member_window) {
                            Some(Column::Period { from, to }) => {
                                q.insert("from".into(), from.to_string());
                                q.insert("to".into(), to.to_string());
                                q.insert("closing".into(), "excluded".into());
                            }
                            Some(Column::AsOf { as_of }) => {
                                q.insert("to".into(), as_of.to_string());
                            }
                            _ => {}
                        }
                    }
                    Column::Period { from, to } => {
                        q.insert("from".into(), from.to_string());
                        q.insert("to".into(), to.to_string());
                        q.insert("closing".into(), "excluded".into());
                    }
                    Column::AsOf { as_of } => {
                        q.insert("to".into(), as_of.to_string());
                    }
                    Column::Slice { from, to, slot } => {
                        q.insert("from".into(), from.to_string());
                        q.insert("to".into(), to.to_string());
                        q.insert("closing".into(), "excluded".into());
                        if let Some(note) = &h.dimensions {
                            if let (Some(by), Some(column)) =
                                (&note.view.breakdown, note.columns.get(slot))
                            {
                                q.insert("by".into(), by.code.clone());
                                q.insert(
                                    "by_value".into(),
                                    column
                                        .value_code
                                        .clone()
                                        .unwrap_or_else(|| NO_VALUE_CHOICE.into()),
                                );
                            }
                        }
                    }
                }
                if let Some(note) = &h.dimensions {
                    // The figure counts only what the narrowing kept.
                    if let Some(slice) = note.view.filters.first() {
                        q.insert("dimension".into(), slice.dimension.code.clone());
                        if !slice.values.is_empty() {
                            q.insert(
                                "values".into(),
                                slice
                                    .values
                                    .iter()
                                    .map(|v| v.code.as_str())
                                    .collect::<Vec<_>>()
                                    .join(","),
                            );
                        }
                        if slice.include_untagged {
                            q.insert("untagged".into(), "1".into());
                        }
                    }
                }
                let body = text(
                    &format!("{dom_id}-{i}"),
                    &amount(*value, h.minor_units),
                    false,
                )?;
                let cell = match account {
                    Some(account) => render(RecordLink {
                        workspace: framed,
                        kind: "finance/ledger",
                        record_id: &account.to_string(),
                        href: &params::address(&format!("{PATH}/accounts/{account}"), &q),
                        class: "tabular-nums text-link hover:underline",
                        body,
                    })?,
                    None => body,
                };
                row = row.slot(&format!("v{i}"), cell);
            }
            rows.push(row);
        }
        if let Some(name) = &section.name {
            rows.push(total(
                &format!("{id}-{group}-section-{index}-total"),
                &format!("Total {name}"),
                &section.totals,
                h,
            )?);
        }
    }
    Ok(())
}
pub(super) fn row(id: &str) -> FlexRow {
    let mut row = FlexRow::new(id);
    row.dom_id = Some(id.into());
    row
}
pub(super) fn heading(id: &str, label: &str, n: usize) -> Result<FlexRow> {
    let mut row = row(id).slot("account", text("", label, true)?);
    for i in 0..n {
        row = row.slot(&format!("v{i}"), Html::EMPTY);
    }
    Ok(row)
}
pub(super) fn total(id: &str, label: &str, values: &[Money], h: &Header) -> Result<FlexRow> {
    let mut row = row(id).slot("account", text("", label, true)?);
    for (i, value) in values.iter().enumerate() {
        row = row.slot(&format!("v{i}"), text("", &figure(h, i, *value), true)?);
    }
    Ok(row)
}

/// A group's extra line (Bilimbi `group.extras`): an italic label and plain
/// amounts, not a bold total.
fn extra_optional(id: &str, label: &str, values: &[Option<Money>], h: &Header) -> Result<FlexRow> {
    let mut row = row(id).slot("account", render(Italic { text: label })?);
    for (i, value) in values.iter().enumerate() {
        row = row.slot(
            &format!("v{i}"),
            text(
                "",
                &value.map_or_else(|| "—".into(), |v| figure(h, i, v)),
                false,
            )?,
        );
    }
    Ok(row)
}
#[derive(Template)]
#[template(source = r#"<em>{{ text }}</em>"#, ext = "html")]
pub(super) struct Italic<'a> {
    pub(super) text: &'a str,
}

/// A statement's ratio rows, under its totals: one line per ratio, each
/// column's figure or the blank marker.
fn ratio_rows(
    rows: &mut Vec<FlexRow>,
    id: &str,
    lines: &[crate::RatioLine],
    h: &Header,
) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    rows.push(heading(
        &format!("{id}-ratios-heading"),
        "Ratios",
        h.columns.len(),
    )?);
    for (index, line) in lines.iter().enumerate() {
        let dom_id = format!("{id}-ratio-{index}");
        let mut row = row(&dom_id).slot("account", text("", &line.name, false)?);
        for column in 0..h.columns.len() {
            row = row.slot(
                &format!("v{column}"),
                text(
                    &format!("{dom_id}-{column}"),
                    &line.shown(column, h.minor_units),
                    false,
                )?,
            );
        }
        rows.push(row);
    }
    Ok(())
}

pub(super) fn statement(
    id: &'static str,
    h: &Header,
    rows: Vec<FlexRow>,
    empty: Option<(&str, &str)>,
    columns: &mut HashMap<String, ListColumns>,
    list: &ListState,
    display: &DisplayContext,
) -> Result<Html> {
    let title = match id {
        "profit-and-loss" => "Profit and loss",
        "balance-sheet" => "Balance sheet",
        "cash-position" => "Cash position",
        "cash-flow" => "Statement of cash flows",
        "changes-in-equity" => "Statement of changes in equity",
        _ => id,
    };
    let mut body = Html::EMPTY;
    if let Some((title, reason)) = empty {
        body.push(&render(EmptyState::missing(title, reason))?);
    } else {
        let mut labels = vec![("account".into(), "Account".into())];
        labels.extend(
            h.columns
                .iter()
                .enumerate()
                .map(|(i, c)| (format!("v{i}"), column_label(c, h, display, i))),
        );
        // A breakdown has a column per value and a comparative layout its own
        // column set, so each arrangement is its own.
        let own = h.comparative.is_some()
            || h.consolidation.is_some()
            || h.dimensions
                .as_ref()
                .is_some_and(|note| !note.columns.is_empty());
        let key = own.then(|| {
            let cols = labels
                .iter()
                .map(|(key, label)| format!("{key}={label}"))
                .collect::<Vec<_>>()
                .join("|");
            format!("{id}:{cols}")
        });
        body.push(&table_keyed(
            id,
            key,
            &labels,
            rows,
            title,
            None,
            columns,
            list,
            h.consolidation.as_ref().and_then(|note| note.group_total),
        )?);
    }
    // The unframed FlexTable notch rises above its card. Keep the label
    // outside that card so the shared component can reserve the notch's gap.
    let mut statement = render(SectionHeading {
        id: &format!("{id}-label"),
        title,
        ..SectionHeading::default()
    })?;
    statement.push(&render(Card {
        id: &format!("{id}-card"),
        inner_class: "p-0",
        body,
        ..Card::default()
    })?);
    Ok(statement)
}

pub(super) fn table(
    id: &'static str,
    labels: &[(String, String)],
    rows: Vec<FlexRow>,
    caption: &str,
    empty: Option<EmptyState>,
    columns: &mut HashMap<String, ListColumns>,
    list: &ListState,
) -> Result<Html> {
    table_keyed(id, None, labels, rows, caption, empty, columns, list, None)
}

#[allow(clippy::too_many_arguments)]
fn table_keyed(
    id: &'static str,
    key_override: Option<String>,
    labels: &[(String, String)],
    rows: Vec<FlexRow>,
    caption: &str,
    empty: Option<EmptyState>,
    columns: &mut HashMap<String, ListColumns>,
    list: &ListState,
    phone_group: Option<usize>,
) -> Result<Html> {
    // Different comparison widths have different columns; each keeps its own arrangement.
    let key = key_override.unwrap_or_else(|| {
        match (id, labels.len()) {
            ("profit-and-loss", 2) => "profit-and-loss-single",
            ("balance-sheet", 2) => "balance-sheet-single",
            ("cash-position", 2) => "cash-position-single",
            ("cash-flow", 2) => "cash-flow-single",
            ("changes-in-equity", 2) => "changes-in-equity-single",
            _ => id,
        }
        .to_owned()
    });
    if !columns.contains_key(&key) {
        let builtins = labels
            .iter()
            .map(|(key, label)| {
                let c = BuiltinColumn::new(key, label);
                if key == "account"
                    || ["date", "description", "reference", "posted"].contains(&key.as_str())
                {
                    c
                } else {
                    c.right()
                }
            })
            .collect();
        columns.insert(
            key.clone(),
            ListColumns::mount(id, builtins).map_err(|_| Error::Internal)?,
        );
    }
    let host = &columns[&key];
    let mut flex = host.flex_columns();
    for c in &mut flex {
        if let Some((_, label)) = labels.iter().find(|(key, _)| *key == c.id) {
            c.label = label.clone();
            c.short_label = label.clone();
        }
    }
    // A phone card keeps the account and the group total: the members behind it
    // are a table's job, not a card's.
    let phone: Vec<String> = match phone_group {
        Some(index) => vec![labels[0].0.clone(), labels[index + 1].0.clone()],
        None => Vec::new(),
    };
    let phone: Vec<&str> = phone.iter().map(String::as_str).collect();
    let mut t = FlexTable::new(id, flex, rows).sorted(list.sort_by.as_deref(), list.sort_dir);
    if !phone.is_empty() {
        t = t.phone_columns(&phone);
    }
    let event = format!("grid:{key}");
    t.event = &event;
    t.caption = caption;
    t.framed = false;
    t.zoom = host.zoom;
    t.add_query = &host.add_query;
    t.suggestions = host.flex_suggestions();
    t.empty = empty.map(TableEmpty::State);
    render(t)
}

pub(super) fn type_label(t: AccountType) -> &'static str {
    match t {
        AccountType::Asset => "Assets",
        AccountType::Liability => "Liabilities",
        AccountType::Equity => "Equity",
        AccountType::Income => "Income",
        AccountType::Expense => "Expenses",
    }
}
/// What a dimension view kept and split by, in words: "Cost center: Plant A,
/// No value; by Department".
pub(crate) fn narrowing_text(note: &crate::DimensionNote) -> String {
    view_words(&note.view)
}

pub(super) fn view_words(view: &bilibi_finance_ledger::ViewSummary) -> String {
    let mut parts: Vec<String> = view
        .filters
        .iter()
        .map(|slice| {
            let mut kept: Vec<String> = slice.values.iter().map(|v| v.name.clone()).collect();
            if slice.include_untagged {
                kept.push(bilibi_finance_ledger::NO_VALUE.to_owned());
            }
            format!("{}: {}", slice.dimension.name, kept.join(", "))
        })
        .collect();
    if let Some(by) = &view.breakdown {
        parts.push(format!("by {}", by.name));
    }
    parts.join("; ")
}

fn member_breakdown(
    h: &Header,
    column: &Column,
    index: usize,
    query: &HashMap<String, String>,
) -> Option<(String, i64)> {
    let note = h.consolidation.as_ref()?;
    if note.member_window.is_some() {
        return None;
    }
    let window = match column {
        Column::Period { from, to } => format!(
            "{} to {}",
            bilibi_finance_ledger::dates::display(*from),
            bilibi_finance_ledger::dates::display(*to)
        ),
        Column::AsOf { as_of } => {
            format!("As of {}", bilibi_finance_ledger::dates::display(*as_of))
        }
        _ => return None,
    };
    let label = h
        .comparative
        .as_ref()
        .and_then(|note| note.labels.get(index))
        .cloned()
        .unwrap_or(window);
    let mut q = query.clone();
    q.remove("focus");
    q.insert("view".into(), "consolidated".into());
    q.insert("group".into(), note.group_id.to_string());
    q.insert("report".into(), note.report.as_str().to_owned());
    q.insert("members".into(), "1".into());
    q.insert("focus".into(), label);
    Some((params::address(PATH, &q), note.group_id))
}
fn column_label(c: &Column, h: &Header, display: &DisplayContext, index: usize) -> String {
    if h.consolidation.as_ref().and_then(|note| note.group_total) == Some(index) {
        return "Group total".into();
    }
    if let Some(label) = h
        .comparative
        .as_ref()
        .and_then(|note| note.labels.get(index))
    {
        return label.clone();
    }
    if let Column::Period { .. } = c {
        // The first column of a breakdown is what the others add up to.
        if h.dimensions.as_ref().is_some_and(|d| !d.columns.is_empty()) {
            return "Total".into();
        }
    }
    match c {
        Column::Slice { slot, .. } => h
            .dimensions
            .as_ref()
            .and_then(|d| d.columns.get(*slot))
            .map_or_else(|| "Value".into(), |column| column.name.clone()),
        Column::Period { from, to }
            if *from == from.first_of_month() && *to == from.last_of_month() =>
        {
            display.month_label(*from)
        }
        Column::Period { from, to } => format!(
            "{} – {}",
            bilibi_finance_ledger::dates::display(*from),
            bilibi_finance_ledger::dates::display(*to)
        ),
        Column::AsOf { as_of } => {
            format!("As of {}", bilibi_finance_ledger::dates::display(*as_of))
        }
        Column::Member {
            company_id,
            adjustment,
        } => {
            let name = h
                .consolidation
                .as_ref()
                .and_then(|note| note.members.iter().find(|m| m.company_id == *company_id))
                .map_or_else(
                    || format!("Company {company_id}"),
                    |m| m.company_name.clone(),
                );
            if *adjustment {
                format!("{name} (adjustment)")
            } else {
                name
            }
        }
        Column::Calculated(calculated) => calculated.label(),
        Column::Budget { from, to } => format!(
            "Budget {} – {}",
            bilibi_finance_ledger::dates::display(*from),
            bilibi_finance_ledger::dates::display(*to)
        ),
    }
}
pub(super) fn amount(m: Money, u: MinorUnits) -> String {
    m.display(u)
}

/// One statement cell as its column shows it: a percentage or an amount.
fn figure(h: &Header, index: usize, value: Money) -> String {
    match h.columns.get(index) {
        Some(Column::Calculated(calculated)) if calculated.percent() => format!(
            "{}%",
            Money::display_decimal(value.amount(), MinorUnits::new(2))
        ),
        _ => amount(value, h.minor_units),
    }
}

pub(super) fn render(template: impl Template) -> Result<Html> {
    page_render(template)
}

pub(super) fn text(id: &str, text: &str, emphasis: bool) -> Result<Html> {
    render(Text { id, text, emphasis })
}
#[derive(Template)]
#[template(path = "text.html")]
struct Text<'a> {
    id: &'a str,
    text: &'a str,
    emphasis: bool,
}
/// An account as a person reads it: the name, then the code muted.
#[derive(Template)]
#[template(
    source = r#"{{ name }} <span class="italic text-ink-muted">{{ code }}</span>"#,
    ext = "html"
)]
pub(super) struct AccountName<'a> {
    pub(super) name: &'a str,
    pub(super) code: &'a str,
}
/// An entry's number, opening the entry in the ledger.
#[derive(Template)]
#[template(
    source = r#"<a href="/finance/ledger/journals/entry-{{ id }}" class="tabular-nums text-link hover:underline">{{ number }}</a>"#,
    ext = "html"
)]
pub(super) struct EntryLink {
    pub(super) id: i64,
    pub(super) number: i64,
}
#[derive(Template)]
#[template(path = "overview.html")]
struct OverviewView {
    strips: Vec<Html>,
}
