//! Presentation of Statement of cash flows and Statement of changes in equity,
//! plus the Issue snapshot confirmation dialog. Uses only shared `bilibi_ui` components.
use super::figures::{
    amount, heading, render, row, statement, text, total, AccountName, EntryLink, Italic,
};
use super::PATH;
use crate::{CashFlow, CashFlowDirection, CashFlowRow, ChangesInEquity, Column, Header};
use bilibi_database::{Db, Result};
use bilibi_datetime::DisplayContext;
use bilibi_finance_ledger::Money;
use bilibi_ui::{
    params, Alert, ConfirmDialog, FlexRow, Html, ListColumns, ListState, RecordLink, StatusKind,
};
use std::collections::HashMap;

fn activity_link(
    dom_id: &str,
    account_id: i64,
    col_index: usize,
    value: Money,
    h: &Header,
    from: Option<jiff::civil::Date>,
    to: jiff::civil::Date,
    exclude_closing: bool,
    framed: bool,
) -> Result<Html> {
    let mut q = HashMap::from([
        ("through".into(), h.through_entry_number.to_string()),
        ("to".into(), to.to_string()),
    ]);
    if let Some(from) = from {
        q.insert("from".into(), from.to_string());
    }
    if exclude_closing {
        q.insert("closing".into(), "excluded".into());
    }
    render(RecordLink {
        workspace: framed,
        kind: "finance/ledger",
        record_id: &account_id.to_string(),
        href: &params::address(&format!("{PATH}/accounts/{account_id}"), &q),
        class: "tabular-nums text-link hover:underline",
        body: text(
            &format!("{dom_id}-{col_index}"),
            &amount(value, h.minor_units),
            false,
        )?,
    })
}

fn cash_flow_rows(
    out: &mut Vec<FlexRow>,
    prefix: &str,
    items: &[CashFlowRow],
    h: &Header,
    framed: bool,
) -> Result<()> {
    for item in items {
        let (dom_id, label_name) = match item.direction {
            CashFlowDirection::Receipt => (
                format!("{prefix}-account-{}-receipt", item.account_id),
                format!("{} — receipts", item.name),
            ),
            CashFlowDirection::Payment => (
                format!("{prefix}-account-{}-payment", item.account_id),
                format!("{} — payments", item.name),
            ),
            CashFlowDirection::Net => (
                format!("{prefix}-account-{}", item.account_id),
                item.name.clone(),
            ),
        };
        let mut r = row(&dom_id).slot(
            "account",
            render(AccountName {
                name: &label_name,
                code: &item.code,
            })?,
        );
        for (i, value) in item.amounts.iter().enumerate() {
            let Column::Period { from, to } = h.columns[i] else {
                continue;
            };
            r = r.slot(
                &format!("v{i}"),
                activity_link(
                    &dom_id,
                    item.account_id,
                    i,
                    *value,
                    h,
                    Some(from),
                    to,
                    true,
                    framed,
                )?,
            );
        }
        out.push(r);
    }
    Ok(())
}

fn plain_line(id: &str, label: &str, values: &[Money], h: &Header) -> Result<FlexRow> {
    let mut r = row(id).slot("account", Html::text(label));
    for (i, value) in values.iter().enumerate() {
        r = r.slot(
            &format!("v{i}"),
            text(&format!("{id}-{i}"), &amount(*value, h.minor_units), false)?,
        );
    }
    Ok(r)
}

fn italic_line(id: &str, label: &str, values: &[Money], h: &Header) -> Result<FlexRow> {
    let mut r = row(id).slot("account", render(Italic { text: label })?);
    for (i, value) in values.iter().enumerate() {
        r = r.slot(
            &format!("v{i}"),
            text(&format!("{id}-{i}"), &amount(*value, h.minor_units), false)?,
        );
    }
    Ok(r)
}

pub(super) fn render_cash_flow(
    r: &CashFlow,
    columns: &mut HashMap<String, ListColumns>,
    list: &ListState,
    display: &DisplayContext,
    framed: bool,
) -> Result<Vec<Html>> {
    let mut parts = Vec::new();
    if !r.ambiguous_entries.is_empty() {
        let entries: Vec<String> = r
            .ambiguous_entries
            .iter()
            .map(|e| {
                format!(
                    "Entry #{} ({}): {}",
                    e.entry_number, e.description, e.reason
                )
            })
            .collect();
        parts.push(render(Alert {
            id: "cash-flow-ambiguous-alert",
            kind: StatusKind::Warning,
            class: "mb-3",
            body: Html::text(&format!(
                "Statement of cash flows contains compound entries with ambiguous cash allocation: {}",
                entries.join("; ")
            )),
        })?);
    }
    let has_diff = r.unexplained_difference.iter().any(|m| !m.is_zero());
    if has_diff {
        let names: Vec<String> = r
            .unexplained_accounts
            .iter()
            .map(|a| format!("{} · {} ({})", a.name, a.code, a.reason))
            .collect();
        let message = if names.is_empty() {
            "Net change in cash does not match the change in Cash position.".to_owned()
        } else {
            format!(
                "Cash flow has an unexplained difference from Cash position for: {}.",
                names.join("; ")
            )
        };
        parts.push(render(Alert {
            id: "cash-flow-unexplained-alert",
            kind: StatusKind::Warning,
            class: "mb-3",
            body: Html::text(&message),
        })?);
    }
    let h = &r.header;
    let width = h.columns.len();
    let mut rows = Vec::new();
    rows.push(heading(
        "cash-flow-operating",
        "Operating activities",
        width,
    )?);
    rows.push(plain_line(
        "cash-flow-profit-or-loss",
        "Profit or loss",
        &r.profit_or_loss,
        h,
    )?);
    if !r.non_cash_adjustments.is_empty() {
        rows.push(heading(
            "cash-flow-non-cash",
            "Non-cash adjustments",
            width,
        )?);
        cash_flow_rows(
            &mut rows,
            "cash-flow-non-cash",
            &r.non_cash_adjustments,
            h,
            framed,
        )?;
        rows.push(total(
            "cash-flow-non-cash-total",
            "Total non-cash adjustments",
            &r.non_cash_adjustments_totals,
            h.minor_units,
        )?);
    }
    if !r.working_capital_changes.is_empty() {
        rows.push(heading(
            "cash-flow-working-capital",
            "Changes in working capital",
            width,
        )?);
        cash_flow_rows(
            &mut rows,
            "cash-flow-wc",
            &r.working_capital_changes,
            h,
            framed,
        )?;
        rows.push(total(
            "cash-flow-working-capital-total",
            "Total working capital changes",
            &r.working_capital_totals,
            h.minor_units,
        )?);
    }
    rows.push(total(
        "cash-flow-operating-total",
        "Net cash from operating activities",
        &r.operating_totals,
        h.minor_units,
    )?);

    rows.push(heading(
        "cash-flow-investing",
        "Investing activities",
        width,
    )?);
    cash_flow_rows(
        &mut rows,
        "cash-flow-investing",
        &r.investing_activities,
        h,
        framed,
    )?;
    rows.push(total(
        "cash-flow-investing-total",
        "Net cash from investing activities",
        &r.investing_totals,
        h.minor_units,
    )?);

    rows.push(heading(
        "cash-flow-financing",
        "Financing activities",
        width,
    )?);
    cash_flow_rows(
        &mut rows,
        "cash-flow-financing",
        &r.financing_activities,
        h,
        framed,
    )?;
    rows.push(total(
        "cash-flow-financing-total",
        "Net cash from financing activities",
        &r.financing_totals,
        h.minor_units,
    )?);

    rows.push(heading(
        "cash-flow-reconciliation",
        "Cash reconciliation",
        width,
    )?);
    rows.push(total(
        "cash-flow-net-change",
        "Net change in cash and cash equivalents",
        &r.net_change_in_cash,
        h.minor_units,
    )?);
    rows.push(plain_line(
        "cash-flow-opening-cash",
        "Opening cash and cash equivalents",
        &r.opening_cash,
        h,
    )?);
    rows.push(total(
        "cash-flow-closing-cash",
        "Closing cash and cash equivalents",
        &r.closing_cash,
        h.minor_units,
    )?);
    if has_diff {
        rows.push(total(
            "cash-flow-unexplained-difference",
            "Unexplained difference",
            &r.unexplained_difference,
            h.minor_units,
        )?);
        for diff in &r.unexplained_accounts {
            let mut label = render(AccountName {
                name: &diff.name,
                code: &diff.code,
            })?;
            label.push(&Html::text(&format!(" — {}", diff.reason)));
            let mut drow = row(&format!(
                "cash-flow-unexplained-account-{}",
                diff.account_id
            ))
            .slot("account", label);
            for (i, val) in diff.amounts.iter().enumerate() {
                drow = drow.slot(
                    &format!("v{i}"),
                    text("", &amount(*val, h.minor_units), false)?,
                );
            }
            rows.push(drow);
        }
    }

    let empty = r.non_cash_adjustments.is_empty()
        && r.working_capital_changes.is_empty()
        && r.investing_activities.is_empty()
        && r.financing_activities.is_empty()
        && r.profit_or_loss.iter().all(|m| m.is_zero())
        && r.opening_cash.iter().all(|m| m.is_zero())
        && r.closing_cash.iter().all(|m| m.is_zero());

    parts.push(statement(
        "cash-flow",
        h,
        rows,
        empty.then_some((
            "No cash flow activity",
            "No entry in these periods moves cash or profit.",
        )),
        columns,
        list,
        display,
    )?);
    Ok(parts)
}

pub(super) fn render_changes_in_equity(
    r: &ChangesInEquity,
    columns: &mut HashMap<String, ListColumns>,
    list: &ListState,
    display: &DisplayContext,
    framed: bool,
) -> Result<Vec<Html>> {
    let h = &r.header;
    let width = h.columns.len();
    let mut rows = Vec::new();

    rows.push(heading(
        "changes-in-equity-opening",
        "Opening equity",
        width,
    )?);
    for acct in &r.accounts {
        let dom_id = format!("changes-in-equity-opening-account-{}", acct.account_id);
        let mut r_row = row(&dom_id).slot(
            "account",
            render(AccountName {
                name: &acct.name,
                code: &acct.code,
            })?,
        );
        for (i, value) in acct.opening_balances.iter().enumerate() {
            let Column::Period { from, .. } = h.columns[i] else {
                continue;
            };
            let to = from.yesterday().unwrap_or(from);
            r_row = r_row.slot(
                &format!("v{i}"),
                activity_link(
                    &dom_id,
                    acct.account_id,
                    i,
                    *value,
                    h,
                    None,
                    to,
                    false,
                    framed,
                )?,
            );
        }
        rows.push(r_row);
    }
    rows.push(italic_line(
        "changes-in-equity-opening-unclosed",
        "Unclosed earnings (opening)",
        &r.opening_unclosed_earnings,
        h,
    )?);
    rows.push(total(
        "changes-in-equity-opening-total",
        "Total opening equity",
        &r.opening_total_equity,
        h.minor_units,
    )?);

    rows.push(total(
        "changes-in-equity-profit-or-loss",
        "Profit or loss for the period",
        &r.profit_or_loss,
        h.minor_units,
    )?);

    if r.closing_entry_transfers.iter().any(|m| !m.is_zero())
        || r.closing_entries.iter().any(|ties| !ties.is_empty())
    {
        rows.push(heading(
            "changes-in-equity-closing-transfers",
            "Year-end closing transfers",
            width,
        )?);
        for acct in &r.accounts {
            if acct.closing_entry_transfers.iter().all(|m| m.is_zero()) {
                continue;
            }
            let dom_id = format!(
                "changes-in-equity-closing-transfer-account-{}",
                acct.account_id
            );
            let mut label = render(AccountName {
                name: &acct.name,
                code: &acct.code,
            })?;
            let mut first = true;
            for ties in &r.closing_entries {
                for tie in ties
                    .iter()
                    .filter(|t| t.retained_earnings_account_id == acct.account_id)
                {
                    if first {
                        label.push(&Html::text(" · entry #"));
                        first = false;
                    } else {
                        label.push(&Html::text(", #"));
                    }
                    label.push(&render(EntryLink {
                        id: tie.closing_entry_id,
                        number: tie.closing_entry_number,
                    })?);
                }
            }
            let mut r_row = row(&dom_id).slot("account", label);
            for (i, value) in acct.closing_entry_transfers.iter().enumerate() {
                r_row = r_row.slot(
                    &format!("v{i}"),
                    text(
                        &format!("{dom_id}-{i}"),
                        &amount(*value, h.minor_units),
                        false,
                    )?,
                );
            }
            rows.push(r_row);
        }
        let unclosed_transfer: Vec<Money> = r
            .closing_entry_transfers
            .iter()
            .map(|m| Money::ZERO - *m)
            .collect();
        rows.push(italic_line(
            "changes-in-equity-closing-transfer-unclosed",
            "Transfer from unclosed earnings",
            &unclosed_transfer,
            h,
        )?);
    }

    rows.push(heading(
        "changes-in-equity-other",
        "Other movements in equity",
        width,
    )?);
    for acct in &r.accounts {
        if acct.other_movements.iter().all(|m| m.is_zero()) {
            continue;
        }
        let dom_id = format!("changes-in-equity-other-account-{}", acct.account_id);
        let mut r_row = row(&dom_id).slot(
            "account",
            render(AccountName {
                name: &acct.name,
                code: &acct.code,
            })?,
        );
        for (i, value) in acct.other_movements.iter().enumerate() {
            let Column::Period { from, to } = h.columns[i] else {
                continue;
            };
            r_row = r_row.slot(
                &format!("v{i}"),
                activity_link(
                    &dom_id,
                    acct.account_id,
                    i,
                    *value,
                    h,
                    Some(from),
                    to,
                    true,
                    framed,
                )?,
            );
        }
        rows.push(r_row);
    }
    rows.push(total(
        "changes-in-equity-other-total",
        "Total other movements",
        &r.total_other_movements,
        h.minor_units,
    )?);

    rows.push(heading(
        "changes-in-equity-closing",
        "Closing equity",
        width,
    )?);
    for acct in &r.accounts {
        let dom_id = format!("changes-in-equity-closing-account-{}", acct.account_id);
        let mut r_row = row(&dom_id).slot(
            "account",
            render(AccountName {
                name: &acct.name,
                code: &acct.code,
            })?,
        );
        for (i, value) in acct.closing_balances.iter().enumerate() {
            let Column::Period { to, .. } = h.columns[i] else {
                continue;
            };
            r_row = r_row.slot(
                &format!("v{i}"),
                activity_link(
                    &dom_id,
                    acct.account_id,
                    i,
                    *value,
                    h,
                    None,
                    to,
                    false,
                    framed,
                )?,
            );
        }
        rows.push(r_row);
    }
    rows.push(italic_line(
        "changes-in-equity-closing-unclosed",
        "Unclosed earnings (closing)",
        &r.closing_unclosed_earnings,
        h,
    )?);
    rows.push(total(
        "changes-in-equity-closing-total",
        "Total closing equity",
        &r.closing_total_equity,
        h.minor_units,
    )?);

    let empty = r.accounts.is_empty()
        && r.opening_total_equity.iter().all(|m| m.is_zero())
        && r.profit_or_loss.iter().all(|m| m.is_zero())
        && r.closing_total_equity.iter().all(|m| m.is_zero());

    Ok(vec![statement(
        "changes-in-equity",
        h,
        rows,
        empty.then_some((
            "No equity activity",
            "No entry in these periods posts to equity or profit.",
        )),
        columns,
        list,
        display,
    )?])
}

pub(super) fn view_label(view: &str) -> &'static str {
    match view {
        "profit-and-loss" => "Profit and loss",
        "balance-sheet" => "Balance sheet",
        "cash-position" => "Cash position",
        "cash-flow" => "Statement of cash flows",
        "changes-in-equity" => "Statement of changes in equity",
        _ => "this report",
    }
}

/// The periods a statement view shows: the one asked for, and its comparison
/// unless the address turns it off.
pub(super) fn periods_for(
    query: &HashMap<String, String>,
    current: crate::Period,
) -> Option<Vec<crate::Period>> {
    let compare = query.get("compare").map(String::as_str);
    Some(if compare == Some("none") {
        vec![current]
    } else {
        let prev = if compare == Some("previous") {
            crate::previous_period(current).ok()?
        } else {
            crate::previous_year(current).ok()?
        };
        vec![current, prev]
    })
}

pub(super) fn issue_target(
    view: &str,
    query: &HashMap<String, String>,
    current: crate::Period,
) -> Option<crate::Issue> {
    let periods = periods_for(query, current)?;
    Some(match view {
        "profit-and-loss" => crate::Issue::ProfitAndLoss(periods),
        "balance-sheet" => crate::Issue::BalanceSheet(periods.iter().map(|p| p.to).collect()),
        "cash-position" => crate::Issue::CashPosition(periods.iter().map(|p| p.to).collect()),
        "cash-flow" => crate::Issue::CashFlow(periods),
        "changes-in-equity" => crate::Issue::ChangesInEquity(periods),
        _ => return None,
    })
}

pub(super) fn issue_input(
    view: &str,
    query: &HashMap<String, String>,
    current: crate::Period,
    through: Option<i64>,
    expected_fingerprint: &str,
    company_id: i64,
) -> Option<serde_json::Value> {
    let issue = issue_target(view, query, current)?;
    let mut input = match issue {
        crate::Issue::BalanceSheet(dates) => {
            serde_json::json!({ "company_id": company_id, "kind": "balance_sheet", "dates": dates.iter().map(ToString::to_string).collect::<Vec<_>>() })
        }
        crate::Issue::CashPosition(dates) => {
            serde_json::json!({ "company_id": company_id, "kind": "cash_position", "dates": dates.iter().map(ToString::to_string).collect::<Vec<_>>() })
        }
        crate::Issue::ProfitAndLoss(periods) => {
            let ps: Vec<serde_json::Value> = periods
                .iter()
                .map(|p| serde_json::json!({ "from": p.from.to_string(), "to": p.to.to_string() }))
                .collect();
            serde_json::json!({ "company_id": company_id, "kind": "profit_and_loss", "periods": ps })
        }
        crate::Issue::CashFlow(periods) => {
            let ps: Vec<serde_json::Value> = periods
                .iter()
                .map(|p| serde_json::json!({ "from": p.from.to_string(), "to": p.to.to_string() }))
                .collect();
            serde_json::json!({ "company_id": company_id, "kind": "cash_flow", "periods": ps })
        }
        crate::Issue::ChangesInEquity(periods) => {
            let ps: Vec<serde_json::Value> = periods
                .iter()
                .map(|p| serde_json::json!({ "from": p.from.to_string(), "to": p.to.to_string() }))
                .collect();
            serde_json::json!({ "company_id": company_id, "kind": "changes_in_equity", "periods": ps })
        }
        crate::Issue::TrialBalance(_) => return None,
    };
    if let Some(pin) = through {
        input["through_entry_number"] = serde_json::json!(pin);
    }
    input["expected_fingerprint"] = serde_json::json!(expected_fingerprint);
    Some(input)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn submit_issue_snapshot(
    pages: &super::Pages,
    db: &mut Db,
    scope: &bilibi_tenancy::Scope,
    credential: &str,
    view: &str,
    query: &HashMap<String, String>,
    current: crate::Period,
    through: Option<i64>,
    expected_fingerprint: &str,
    company_id: i64,
) -> (Option<(bilibi_ui::StatusKind, String)>, bool) {
    let Some(input) = issue_input(
        view,
        query,
        current,
        through,
        expected_fingerprint,
        company_id,
    ) else {
        return (None, false);
    };
    let call = bilibi_agent_api::page::Call {
        scope,
        credential,
        service: "finance/reports.pages",
        event: "confirm_issue_snapshot",
        contract: "finance.reports.issue",
    };
    match pages.contracts.submit(db, &call, input).await {
        Ok(res) => {
            let id = res["result"]["id"].as_i64().unwrap_or_default();
            let pin = res["result"]["through_entry_number"]
                .as_i64()
                .unwrap_or_default();
            (
                Some((
                    bilibi_ui::StatusKind::Success,
                    format!("Issued snapshot #{id} through entry {pin}."),
                )),
                false,
            )
        }
        Err(bilibi_agent_api::Error::Backend(bilibi_database::Error::Conflict)) => (
            Some((
                bilibi_ui::StatusKind::Error,
                "The report or its configuration changed while the dialog was open. The page has been reloaded so you can review the updated figures before issuing.".into(),
            )),
            true,
        ),
        Err(bilibi_agent_api::Error::Forbidden) => (
            Some((
                bilibi_ui::StatusKind::Error,
                "You do not have permission to do that.".into(),
            )),
            false,
        ),
        Err(_) => (
            Some((
                bilibi_ui::StatusKind::Error,
                "The snapshot could not be issued. Reload the page and try again.".into(),
            )),
            false,
        ),
    }
}

pub(super) fn issue_snapshot_dialog(
    view_label: &str,
    through: Option<i64>,
    warning: Option<&str>,
) -> Result<Html> {
    let mut detail = match through {
        Some(pin) => format!(
            "Freeze {view_label} through entry #{pin}, including the chart, report sections and cash flow classifications. Issued snapshots cannot be edited or deleted."
        ),
        None => format!(
            "Freeze {view_label}, including the chart, report sections and cash flow classifications. Issued snapshots cannot be edited or deleted."
        ),
    };
    if let Some(warning) = warning {
        detail = format!("{warning} {detail}");
    }
    render(ConfirmDialog {
        id: "issue-snapshot-modal",
        consequence: "Issue an immutable report snapshot?",
        detail: &detail,
        confirm: "Issue snapshot",
        working: "Issuing…",
        confirm_event: "confirm_issue_snapshot",
        cancel_event: "cancel_issue_snapshot",
        destructive: true,
    })
}
