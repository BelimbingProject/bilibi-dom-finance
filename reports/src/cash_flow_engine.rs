//! Posting-evidence Statement of cash flows (IAS 7 / MFRS 107 indirect
//! method). Separates gross investing and financing cash receipts from
//! payments, excludes non-cash investing/financing postings and disposal
//! write-offs/gains from operating cash, honors explicit P&L overrides, and
//! reconciles every cent to opening and closing `CashPosition` balances.
use crate::cash_flow::{
    sum_rows, CashFlow, CashFlowClassification, CashFlowDifference, CashFlowDirection, CashFlowRow,
};
use crate::statement::{self, add, Column as Totals};
use crate::{Header, Period, Result};
use bilibi_finance_ledger::{Account, AccountType, Entry, EntryQuery, Ledger, MinorUnits, Money};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::{Decimal, RoundingStrategy};
use std::collections::{BTreeMap, HashMap, HashSet};
use tokio_postgres::GenericClient;

const FIXED_ASSETS_MODULE: &str = "finance/fixed_assets";
const PAGE_LIMIT: u32 = 500;

/// Paginated non-closing entries read through [`Ledger::list_entries_on`] at a
/// single `through_entry_number`.
pub(crate) async fn list_non_closing_entries(
    ledger: &Ledger,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    from: Option<Date>,
    to: Option<Date>,
    through_entry_number: i64,
) -> Result<Vec<Entry>> {
    let mut all = Vec::new();
    let mut after: Option<(Date, i64)> = None;
    loop {
        let page = ledger
            .list_entries_on(
                client,
                scope,
                company_id,
                &EntryQuery {
                    from,
                    to,
                    limit: Some(PAGE_LIMIT),
                    after,
                    account_id: None,
                    through_entry_number: Some(through_entry_number),
                    exclude_closing: true,
                },
            )
            .await?;
        let full = page.len() == PAGE_LIMIT as usize;
        after = page.last().map(|entry| (entry.entry_date, entry.id));
        all.extend(page);
        if !full {
            break;
        }
    }
    Ok(all)
}

/// Asset accounts credited by `finance/fixed_assets` depreciation runs
/// (`owner.record` starting with `"run:"`). Disposal entries (`"event:..."`) credit
/// asset cost accounts when derecognising equipment and must never turn a
/// fixed-asset cost account into a non-cash adjustment.
pub(crate) fn fixed_asset_depreciation_accounts(
    entries: &[Entry],
    accounts: &[Account],
) -> HashSet<i64> {
    let asset_ids: HashSet<i64> = accounts
        .iter()
        .filter(|a| !a.is_group && a.account_type == AccountType::Asset)
        .map(|a| a.id)
        .collect();
    let mut credited = HashSet::new();
    for entry in entries {
        let is_dep_run = entry
            .owner
            .as_ref()
            .is_some_and(|o| o.module == FIXED_ASSETS_MODULE && o.record.starts_with("run:"));
        if !is_dep_run {
            continue;
        }
        let mut by_account: HashMap<i64, Money> = HashMap::new();
        for line in &entry.lines {
            let slot = by_account.entry(line.account_id).or_insert(Money::ZERO);
            *slot = *slot + (line.credit - line.debit);
        }
        for (account_id, net_credit) in by_account {
            if asset_ids.contains(&account_id) && net_credit.is_positive() {
                credited.insert(account_id);
            }
        }
    }
    credited
}

#[derive(Default)]
struct PeriodAccumulators {
    non_cash: HashMap<i64, Vec<Money>>,
    wc: HashMap<i64, Vec<Money>>,
    investing: HashMap<(i64, CashFlowDirection), Vec<Money>>,
    financing: HashMap<(i64, CashFlowDirection), Vec<Money>>,
    diff: HashMap<i64, (Option<&'static str>, Vec<Money>)>,
}

impl PeriodAccumulators {
    fn add_net(map: &mut HashMap<i64, Vec<Money>>, width: usize, col: usize, id: i64, amt: Money) {
        if amt.is_zero() {
            return;
        }
        let row = map.entry(id).or_insert_with(|| vec![Money::ZERO; width]);
        row[col] = row[col] + amt;
    }

    fn add_gross(
        map: &mut HashMap<(i64, CashFlowDirection), Vec<Money>>,
        width: usize,
        col: usize,
        id: i64,
        amt: Money,
    ) {
        if amt.is_zero() {
            return;
        }
        let dir = if amt.is_positive() {
            CashFlowDirection::Receipt
        } else {
            CashFlowDirection::Payment
        };
        let row = map
            .entry((id, dir))
            .or_insert_with(|| vec![Money::ZERO; width]);
        row[col] = row[col] + amt;
    }

    fn add_diff(&mut self, width: usize, col: usize, id: i64, amt: Money, reason: &'static str) {
        if amt.is_zero() {
            return;
        }
        let entry = self
            .diff
            .entry(id)
            .or_insert_with(|| (None, vec![Money::ZERO; width]));
        if entry.0.is_none() {
            entry.0 = Some(reason);
        }
        entry.1[col] = entry.1[col] + amt;
    }
}

fn net_credit(totals: &Totals, account_id: i64) -> Money {
    totals
        .get(&account_id)
        .map_or(Money::ZERO, |(debits, credits)| *credits - *debits)
}

fn active_entries_for_period(entries: &[Entry], period: Period, through: i64) -> Vec<&Entry> {
    let in_window: Vec<&Entry> = entries
        .iter()
        .filter(|e| {
            e.entry_number <= through && e.entry_date >= period.from && e.entry_date <= period.to
        })
        .collect();
    let in_window_ids: HashSet<i64> = in_window.iter().map(|e| e.id).collect();
    let mut cancelled_ids = HashSet::new();
    for entry in &in_window {
        if let Some(orig_id) = entry.reverses_entry_id {
            if in_window_ids.contains(&orig_id) {
                cancelled_ids.insert(orig_id);
                cancelled_ids.insert(entry.id);
            }
        }
    }
    in_window
        .into_iter()
        .filter(|e| !cancelled_ids.contains(&e.id))
        .collect()
}

fn allocate_cash(lines: &[(i64, Money)], target: Money, units: MinorUnits) -> Vec<(i64, Money)> {
    if lines.is_empty() {
        return Vec::new();
    }
    if lines.len() == 1 {
        return vec![(lines[0].0, target)];
    }
    let natural_sum: Money = lines.iter().map(|(_, amt)| *amt).sum();
    if natural_sum == target {
        return lines.to_vec();
    }
    let total_weight: Decimal = lines.iter().map(|(_, amt)| amt.amount().abs()).sum();
    if total_weight.is_zero() {
        let mut out: Vec<(i64, Money)> = lines.iter().map(|(id, _)| (*id, Money::ZERO)).collect();
        out[0].1 = target;
        return out;
    }
    let scale = u32::from(units.get());
    let mut out = Vec::with_capacity(lines.len());
    let mut allocated = Money::ZERO;
    let mut max_idx = 0usize;
    for (idx, (id, amt)) in lines.iter().enumerate() {
        if amt.amount().abs() > lines[max_idx].1.amount().abs() {
            max_idx = idx;
        }
        let share = (target.amount() * (amt.amount().abs() / total_weight))
            .round_dp_with_strategy(scale, RoundingStrategy::MidpointNearestEven);
        let money = Money::new(share, units).unwrap_or(Money::ZERO);
        allocated = allocated + money;
        out.push((*id, money));
    }
    let remainder = target - allocated;
    if !remainder.is_zero() {
        out[max_idx].1 = out[max_idx].1 + remainder;
    }
    out
}

fn build_rows(
    posting: &[&Account],
    map: HashMap<i64, Vec<Money>>,
    classifications: &HashMap<i64, CashFlowClassification>,
) -> Vec<CashFlowRow> {
    let mut rows = Vec::new();
    for account in posting {
        if let Some(amounts) = map.get(&account.id) {
            if amounts.iter().any(|m| !m.is_zero()) {
                rows.push(CashFlowRow {
                    account_id: account.id,
                    code: account.code.clone(),
                    name: account.name.clone(),
                    account_type: account.account_type,
                    parent_id: account.parent_id,
                    active: account.active,
                    classification: classifications
                        .get(&account.id)
                        .copied()
                        .unwrap_or(CashFlowClassification::Excluded),
                    direction: CashFlowDirection::Net,
                    amounts: amounts.clone(),
                });
            }
        }
    }
    rows
}

fn build_gross_rows(
    posting: &[&Account],
    map: HashMap<(i64, CashFlowDirection), Vec<Money>>,
    classifications: &HashMap<i64, CashFlowClassification>,
) -> Vec<CashFlowRow> {
    let mut rows = Vec::new();
    for account in posting {
        for direction in [CashFlowDirection::Receipt, CashFlowDirection::Payment] {
            if let Some(amounts) = map.get(&(account.id, direction)) {
                if amounts.iter().any(|m| !m.is_zero()) {
                    rows.push(CashFlowRow {
                        account_id: account.id,
                        code: account.code.clone(),
                        name: account.name.clone(),
                        account_type: account.account_type,
                        parent_id: account.parent_id,
                        active: account.active,
                        classification: classifications
                            .get(&account.id)
                            .copied()
                            .unwrap_or(CashFlowClassification::Excluded),
                        direction,
                        amounts: amounts.clone(),
                    });
                }
            }
        }
    }
    rows
}

struct SplitEntry {
    cash_delta: Money,
    cash_misclassified: Vec<(i64, Money, &'static str)>,
    inv_lines: Vec<(i64, Money, bool)>,
    fin_lines: Vec<(i64, Money, bool)>,
    bs_nc: Vec<(i64, Money)>,
    bs_wc: Vec<(i64, Money)>,
    bs_excl: Vec<(i64, Money, &'static str)>,
    ie_default: Vec<(i64, Money)>,
    ie_nc: Vec<(i64, Money)>,
    ie_wc: Vec<(i64, Money)>,
    ie_cash: Vec<(i64, Money)>,
}

fn split_entry(
    entry: &Entry,
    by_id: &HashMap<i64, &Account>,
    cash_membership: &BTreeMap<i64, usize>,
    classifications: &HashMap<i64, CashFlowClassification>,
) -> SplitEntry {
    let mut net_by_account: BTreeMap<i64, Money> = BTreeMap::new();
    for line in &entry.lines {
        let slot = net_by_account.entry(line.account_id).or_insert(Money::ZERO);
        *slot = *slot + (line.credit - line.debit);
    }

    let mut split = SplitEntry {
        cash_delta: Money::ZERO,
        cash_misclassified: Vec::new(),
        inv_lines: Vec::new(),
        fin_lines: Vec::new(),
        bs_nc: Vec::new(),
        bs_wc: Vec::new(),
        bs_excl: Vec::new(),
        ie_default: Vec::new(),
        ie_nc: Vec::new(),
        ie_wc: Vec::new(),
        ie_cash: Vec::new(),
    };

    for (account_id, amt) in net_by_account {
        if amt.is_zero() {
            continue;
        }
        let Some(account) = by_id.get(&account_id).copied() else {
            continue;
        };
        let is_ie = matches!(
            account.account_type,
            AccountType::Income | AccountType::Expense
        );
        let in_cash_pos = cash_membership.contains_key(&account_id);
        let cls = classifications
            .get(&account_id)
            .copied()
            .unwrap_or(CashFlowClassification::Excluded);

        if in_cash_pos {
            split.cash_delta = split.cash_delta - amt;
            if is_ie {
                split.cash_misclassified.push((
                    account_id,
                    -amt,
                    "Income or expense account is listed in Cash position",
                ));
            } else if !matches!(
                cls,
                CashFlowClassification::CashAndCashEquivalents | CashFlowClassification::Excluded
            ) {
                split.cash_misclassified.push((
                    account_id,
                    -amt,
                    "In Cash position, but classified under cash flow activities",
                ));
            }
            continue;
        }

        if is_ie {
            match cls {
                CashFlowClassification::Excluded => split.ie_default.push((account_id, amt)),
                CashFlowClassification::NonCashAdjustment => split.ie_nc.push((account_id, amt)),
                CashFlowClassification::OperatingWorkingCapital => {
                    split.ie_wc.push((account_id, amt))
                }
                CashFlowClassification::Investing => split.inv_lines.push((account_id, amt, true)),
                CashFlowClassification::Financing => split.fin_lines.push((account_id, amt, true)),
                CashFlowClassification::CashAndCashEquivalents => {
                    split.ie_cash.push((account_id, amt))
                }
            }
        } else {
            match cls {
                CashFlowClassification::NonCashAdjustment => split.bs_nc.push((account_id, amt)),
                CashFlowClassification::OperatingWorkingCapital => {
                    split.bs_wc.push((account_id, amt))
                }
                CashFlowClassification::Investing => split.inv_lines.push((account_id, amt, false)),
                CashFlowClassification::Financing => split.fin_lines.push((account_id, amt, false)),
                CashFlowClassification::Excluded => {
                    split
                        .bs_excl
                        .push((account_id, amt, "Excluded from cash flow activities"))
                }
                CashFlowClassification::CashAndCashEquivalents => split.bs_excl.push((
                    account_id,
                    amt,
                    "Classified as cash and cash equivalents, but not in Cash position",
                )),
            }
        }
    }
    split
}

fn process_entry(
    entry: &Entry,
    split: &SplitEntry,
    width: usize,
    col: usize,
    units: MinorUnits,
    acc: &mut PeriodAccumulators,
) {
    let reverse_ie_list = |acc: &mut PeriodAccumulators, list: &[(i64, Money)]| {
        for (id, amt) in list {
            PeriodAccumulators::add_net(&mut acc.non_cash, width, col, *id, -*amt);
        }
    };
    let reverse_if_ie = |acc: &mut PeriodAccumulators, list: &[(i64, Money, bool)]| {
        for (id, amt, is_ie) in list {
            if *is_ie {
                PeriodAccumulators::add_net(&mut acc.non_cash, width, col, *id, -*amt);
            }
        }
    };
    let record_cash_misclassified = |acc: &mut PeriodAccumulators| {
        for (id, amt, reason) in &split.cash_misclassified {
            acc.add_diff(width, col, *id, *amt, reason);
        }
        for (id, amt, reason) in &split.bs_excl {
            acc.add_diff(width, col, *id, *amt, reason);
        }
        for (id, amt) in &split.ie_cash {
            PeriodAccumulators::add_net(&mut acc.non_cash, width, col, *id, -*amt);
            acc.add_diff(
                width,
                col,
                *id,
                *amt,
                "Classified as cash and cash equivalents, but not in Cash position",
            );
        }
    };

    let has_inv = !split.inv_lines.is_empty();
    let has_fin = !split.fin_lines.is_empty();

    // Case 1: Non-cash investing and/or financing transaction (IAS 7 para 43).
    if (has_inv || has_fin) && split.cash_delta.is_zero() && split.bs_excl.is_empty() {
        reverse_ie_list(acc, &split.ie_default);
        reverse_ie_list(acc, &split.ie_wc);
        reverse_ie_list(acc, &split.ie_nc);
        reverse_ie_list(acc, &split.ie_cash);
        reverse_if_ie(acc, &split.inv_lines);
        reverse_if_ie(acc, &split.fin_lines);
        record_cash_misclassified(acc);
        return;
    }

    // Case 2: Investing cash transaction (purchases, partial payments, and disposals).
    if has_inv && !split.cash_delta.is_zero() && !has_fin && split.bs_excl.is_empty() {
        let inv_raw: Vec<(i64, Money)> = split
            .inv_lines
            .iter()
            .map(|(id, amt, _)| (*id, *amt))
            .collect();
        let inv_sum: Money = inv_raw.iter().map(|(_, amt)| *amt).sum();
        let is_disposal_or_partial = !split.bs_nc.is_empty()
            || entry
                .owner
                .as_ref()
                .is_some_and(|o| o.module == FIXED_ASSETS_MODULE)
            || !split.bs_wc.is_empty()
            || (!split.ie_default.is_empty() && inv_sum != split.cash_delta)
            || !split.ie_nc.is_empty()
            || !split.ie_wc.is_empty();
        if is_disposal_or_partial {
            reverse_ie_list(acc, &split.ie_default);
            reverse_ie_list(acc, &split.ie_wc);
            reverse_ie_list(acc, &split.ie_nc);
            reverse_if_ie(acc, &split.inv_lines);
            for (id, alloc) in allocate_cash(&inv_raw, split.cash_delta, units) {
                PeriodAccumulators::add_gross(&mut acc.investing, width, col, id, alloc);
            }
            record_cash_misclassified(acc);
            return;
        }
    }

    // Case 3: Financing cash transaction (partial settlement or cash draw/repayment).
    if has_fin
        && !split.cash_delta.is_zero()
        && !has_inv
        && split.bs_excl.is_empty()
        && !split.bs_wc.is_empty()
        && split.ie_default.is_empty()
        && split.bs_nc.is_empty()
    {
        reverse_ie_list(acc, &split.ie_wc);
        reverse_ie_list(acc, &split.ie_nc);
        reverse_if_ie(acc, &split.fin_lines);
        let fin_raw: Vec<(i64, Money)> = split
            .fin_lines
            .iter()
            .map(|(id, amt, _)| (*id, *amt))
            .collect();
        for (id, alloc) in allocate_cash(&fin_raw, split.cash_delta, units) {
            PeriodAccumulators::add_gross(&mut acc.financing, width, col, id, alloc);
        }
        record_cash_misclassified(acc);
        return;
    }

    // Case 4: Operating, standard cash investing/financing, compound, or excluded lines.
    reverse_if_ie(acc, &split.inv_lines);
    reverse_if_ie(acc, &split.fin_lines);
    reverse_ie_list(acc, &split.ie_wc);
    for (id, amt) in &split.ie_wc {
        PeriodAccumulators::add_net(&mut acc.wc, width, col, *id, *amt);
    }
    for (id, amt) in &split.bs_nc {
        PeriodAccumulators::add_net(&mut acc.non_cash, width, col, *id, *amt);
    }
    for (id, amt) in &split.bs_wc {
        PeriodAccumulators::add_net(&mut acc.wc, width, col, *id, *amt);
    }
    for (id, amt, _) in &split.inv_lines {
        PeriodAccumulators::add_gross(&mut acc.investing, width, col, *id, *amt);
    }
    for (id, amt, _) in &split.fin_lines {
        PeriodAccumulators::add_gross(&mut acc.financing, width, col, *id, *amt);
    }
    if !split.ie_nc.is_empty() && (!split.cash_delta.is_zero() || !split.ie_cash.is_empty()) {
        for (id, amt) in &split.ie_nc {
            PeriodAccumulators::add_net(&mut acc.non_cash, width, col, *id, -*amt);
            acc.add_diff(
                width,
                col,
                *id,
                *amt,
                "Income or expense account classified as non-cash adjustment on a cash entry",
            );
        }
    }
    record_cash_misclassified(acc);
}

pub(crate) fn build_cash_flow(
    accounts: &[Account],
    periods: &[Period],
    entries: &[Entry],
    flow_non_closing: &[Totals],
    opening_balances: &[Totals],
    closing_balances: &[Totals],
    period_all_entries: &[Totals],
    cash_sections: &[crate::layout::Section],
    cash_membership: &BTreeMap<i64, usize>,
    classifications: &HashMap<i64, CashFlowClassification>,
    unmatched_codes: Vec<String>,
    header: Header,
) -> CashFlow {
    let width = periods.len();
    let mut posting: Vec<&Account> = accounts.iter().filter(|a| !a.is_group).collect();
    posting.sort_by(|a, b| a.code.cmp(&b.code));
    let by_id: HashMap<i64, &Account> = posting.iter().map(|a| (a.id, *a)).collect();

    let profit_or_loss: Vec<Money> = (0..width)
        .map(|i| {
            posting
                .iter()
                .filter(|a| matches!(a.account_type, AccountType::Income | AccountType::Expense))
                .map(|a| net_credit(&flow_non_closing[i], a.id))
                .sum()
        })
        .collect();

    let mut acc = PeriodAccumulators::default();
    for (col, period) in periods.iter().enumerate() {
        for entry in active_entries_for_period(entries, *period, header.through_entry_number) {
            let split = split_entry(entry, &by_id, cash_membership, classifications);
            process_entry(entry, &split, width, col, header.minor_units, &mut acc);
        }
        // Account for any year-end closing entry lines hitting Cash position accounts.
        for account in &posting {
            if cash_membership.contains_key(&account.id) {
                let m_nc = net_credit(&flow_non_closing[col], account.id);
                let m_all = net_credit(&period_all_entries[col], account.id);
                let closing_delta = m_nc - m_all;
                if !closing_delta.is_zero() {
                    acc.add_diff(
                        width,
                        col,
                        account.id,
                        closing_delta,
                        "Year-end closing entry posted to a Cash position account",
                    );
                }
            }
        }
    }

    let non_cash_adjustments = build_rows(&posting, acc.non_cash, classifications);
    let working_capital_changes = build_rows(&posting, acc.wc, classifications);
    let investing_activities = build_gross_rows(&posting, acc.investing, classifications);
    let financing_activities = build_gross_rows(&posting, acc.financing, classifications);

    let mut unexplained_accounts = Vec::new();
    for account in &posting {
        if let Some((reason, amounts)) = acc.diff.remove(&account.id) {
            if amounts.iter().any(|m| !m.is_zero()) {
                unexplained_accounts.push(CashFlowDifference {
                    account_id: account.id,
                    code: account.code.clone(),
                    name: account.name.clone(),
                    account_type: account.account_type,
                    classification: classifications
                        .get(&account.id)
                        .copied()
                        .unwrap_or(CashFlowClassification::Excluded),
                    reason: reason
                        .unwrap_or(
                            "Does not reconcile between Cash position and cash flow activities",
                        )
                        .to_owned(),
                    amounts,
                });
            }
        }
    }

    let non_cash_adjustments_totals = sum_rows(&non_cash_adjustments, width);
    let working_capital_totals = sum_rows(&working_capital_changes, width);
    let operating_totals = add(
        &add(&profit_or_loss, &non_cash_adjustments_totals),
        &working_capital_totals,
    );
    let investing_totals = sum_rows(&investing_activities, width);
    let financing_totals = sum_rows(&financing_activities, width);
    let net_change_in_cash = add(
        &add(&operating_totals, &investing_totals),
        &financing_totals,
    );

    let (_, opening_cash) =
        statement::cash_position(accounts, cash_sections, cash_membership, opening_balances);
    let (_, closing_cash) =
        statement::cash_position(accounts, cash_sections, cash_membership, closing_balances);
    let actual_change_in_cash: Vec<Money> = closing_cash
        .iter()
        .zip(&opening_cash)
        .map(|(close, open)| *close - *open)
        .collect();
    let unexplained_difference: Vec<Money> = actual_change_in_cash
        .iter()
        .zip(&net_change_in_cash)
        .map(|(actual, net)| *actual - *net)
        .collect();

    CashFlow {
        header,
        unmatched_codes,
        profit_or_loss,
        non_cash_adjustments,
        non_cash_adjustments_totals,
        working_capital_changes,
        working_capital_totals,
        operating_totals,
        investing_activities,
        investing_totals,
        financing_activities,
        financing_totals,
        net_change_in_cash,
        opening_cash,
        closing_cash,
        actual_change_in_cash,
        unexplained_difference,
        unexplained_accounts,
    }
}
