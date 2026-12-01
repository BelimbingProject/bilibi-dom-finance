//! Posting-evidence Statement of cash flows (IAS 7 / MFRS 107 indirect
//! method). Separates gross investing and financing cash receipts from
//! payments per posting line, resolves Payables/FixedAssets settlements
//! through owner-facade evidence, excludes non-cash investing/financing
//! postings and disposal write-offs/gains from operating cash, surfaces
//! ambiguous compound entries before issuance, and reconciles every cent to
//! CashPosition.
use crate::cash_flow::{sum_rows, CashFlow, CashFlowClassification, CashFlowDifference};
use crate::cash_flow_evidence::{
    active_entries_for_period, allocate_cash, build_gross_rows, build_rows, net_credit,
    opposite_sign, parse_owner_id, same_sign, PeriodAccumulators, SourceEvidence,
    FIXED_ASSETS_MODULE, PAYABLES_MODULE,
};
use crate::statement::{self, add, Column as Totals};
use crate::{Header, Period};
use bilibi_finance_ledger::{Account, AccountType, Entry, MinorUnits, Money};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap};

pub(crate) struct SplitEntry {
    pub(crate) cash_in: Money,
    pub(crate) cash_out: Money,
    pub(crate) cash_delta: Money,
    pub(crate) non_cash_credits: Money,
    pub(crate) non_cash_debits: Money,
    cash_accounts: Vec<i64>,
    cash_misclassified: Vec<(i64, Money, &'static str)>,
    pub(crate) inv_lines: Vec<(i64, Money, bool)>,
    pub(crate) fin_lines: Vec<(i64, Money, bool)>,
    bs_nc: Vec<(i64, Money)>,
    pub(crate) bs_wc: Vec<(i64, Money)>,
    bs_excl: Vec<(i64, Money, &'static str)>,
    ie_default: Vec<(i64, Money)>,
    ie_nc: Vec<(i64, Money)>,
    ie_wc: Vec<(i64, Money)>,
    ie_cash: Vec<(i64, Money)>,
}

pub(crate) fn is_unambiguous_wc_entry(split: &SplitEntry) -> bool {
    (split.inv_lines.is_empty() && split.fin_lines.is_empty())
        || (split.cash_in == split.non_cash_credits && split.cash_out == split.non_cash_debits)
        || (split.cash_in >= split.non_cash_credits
            && split.cash_out >= split.non_cash_debits
            && (split.non_cash_credits.is_zero() || split.non_cash_debits.is_zero()))
}

pub(crate) fn split_entry(
    entry: &Entry,
    by_id: &HashMap<i64, &Account>,
    cash_membership: &BTreeMap<i64, usize>,
    classifications: &HashMap<i64, CashFlowClassification>,
) -> SplitEntry {
    let mut split = SplitEntry {
        cash_in: Money::ZERO,
        cash_out: Money::ZERO,
        cash_delta: Money::ZERO,
        non_cash_credits: Money::ZERO,
        non_cash_debits: Money::ZERO,
        cash_accounts: Vec::new(),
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

    for line in &entry.lines {
        let amt = line.credit - line.debit;
        if amt.is_zero() {
            continue;
        }
        let Some(account) = by_id.get(&line.account_id).copied() else {
            continue;
        };
        let is_ie = matches!(
            account.account_type,
            AccountType::Income | AccountType::Expense
        );
        let in_cash_pos = cash_membership.contains_key(&line.account_id);
        let cls = classifications
            .get(&line.account_id)
            .copied()
            .unwrap_or(CashFlowClassification::Excluded);

        if in_cash_pos {
            if !split.cash_accounts.contains(&line.account_id) {
                split.cash_accounts.push(line.account_id);
            }
            if amt < Money::ZERO {
                split.cash_in = split.cash_in + (-amt);
            } else {
                split.cash_out = split.cash_out + amt;
            }
            split.cash_delta = split.cash_delta - amt;
            if is_ie {
                split.cash_misclassified.push((
                    line.account_id,
                    -amt,
                    "Income or expense account is listed in Cash position",
                ));
            } else if !matches!(
                cls,
                CashFlowClassification::CashAndCashEquivalents | CashFlowClassification::Excluded
            ) {
                split.cash_misclassified.push((
                    line.account_id,
                    -amt,
                    "In Cash position, but classified under cash flow activities",
                ));
            }
            continue;
        }

        if amt.is_positive() {
            split.non_cash_credits = split.non_cash_credits + amt;
        } else {
            split.non_cash_debits = split.non_cash_debits + (-amt);
        }

        if is_ie {
            match cls {
                CashFlowClassification::Excluded => split.ie_default.push((line.account_id, amt)),
                CashFlowClassification::NonCashAdjustment => {
                    split.ie_nc.push((line.account_id, amt))
                }
                CashFlowClassification::OperatingWorkingCapital => {
                    split.ie_wc.push((line.account_id, amt))
                }
                CashFlowClassification::Investing => {
                    split.inv_lines.push((line.account_id, amt, true))
                }
                CashFlowClassification::Financing => {
                    split.fin_lines.push((line.account_id, amt, true))
                }
                CashFlowClassification::CashAndCashEquivalents => {
                    split.ie_cash.push((line.account_id, amt))
                }
            }
        } else {
            match cls {
                CashFlowClassification::NonCashAdjustment => {
                    split.bs_nc.push((line.account_id, amt))
                }
                CashFlowClassification::OperatingWorkingCapital => {
                    split.bs_wc.push((line.account_id, amt))
                }
                CashFlowClassification::Investing => {
                    split.inv_lines.push((line.account_id, amt, false))
                }
                CashFlowClassification::Financing => {
                    split.fin_lines.push((line.account_id, amt, false))
                }
                CashFlowClassification::Excluded => {
                    split
                        .bs_excl
                        .push((line.account_id, amt, "Excluded from cash flow activities"))
                }
                CashFlowClassification::CashAndCashEquivalents => split.bs_excl.push((
                    line.account_id,
                    amt,
                    "Classified as cash and cash equivalents, but not in Cash position",
                )),
            }
        }
    }
    split
}

#[allow(clippy::too_many_arguments)]
fn process_entry(
    entry: &Entry,
    split: &SplitEntry,
    evidence: &SourceEvidence,
    classifications: &HashMap<i64, CashFlowClassification>,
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
    let reverse_all_ie = |acc: &mut PeriodAccumulators| {
        reverse_ie_list(acc, &split.ie_default);
        reverse_ie_list(acc, &split.ie_wc);
        reverse_ie_list(acc, &split.ie_nc);
        reverse_ie_list(acc, &split.ie_cash);
        reverse_if_ie(acc, &split.inv_lines);
        reverse_if_ie(acc, &split.fin_lines);
    };
    let record_cash_misclassified = |acc: &mut PeriodAccumulators, include_bs_excl: bool| {
        for (id, amt, reason) in &split.cash_misclassified {
            acc.add_diff(width, col, *id, *amt, reason);
        }
        if include_bs_excl {
            for (id, amt, reason) in &split.bs_excl {
                acc.add_diff(width, col, *id, *amt, reason);
            }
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

    let apply_disposal_collections = |acc: &mut PeriodAccumulators| {
        if let Some(allocs) = evidence.disposal_collections.get(&entry.id) {
            for alloc in allocs {
                PeriodAccumulators::add_net(
                    &mut acc.wc,
                    width,
                    col,
                    alloc.settled_account_id,
                    -alloc.signed_amount,
                );
                PeriodAccumulators::add_gross(
                    &mut acc.investing,
                    width,
                    col,
                    alloc.cost_account_id,
                    alloc.signed_amount,
                );
            }
        }
    };

    // Priority 1: Confirmed FixedAssets disposal (original or cross-period reversal).
    if let Some(disp) = parse_owner_id(entry.owner.as_ref(), FIXED_ASSETS_MODULE, "event:")
        .and_then(|eid| evidence.fixed_asset_disposals.get(&eid))
    {
        reverse_all_ie(acc);
        if !split.cash_delta.is_zero() {
            PeriodAccumulators::add_gross(
                &mut acc.investing,
                width,
                col,
                disp.cost_account_id,
                split.cash_delta,
            );
        }
        record_cash_misclassified(acc, false);
        return;
    }

    // Priority 2: Confirmed Payables payment resolved through bill allocation evidence.
    if let Some(pay) = parse_owner_id(entry.owner.as_ref(), PAYABLES_MODULE, "payment:")
        .and_then(|pid| evidence.payables_payments.get(&pid))
    {
        if split.cash_delta.is_zero() {
            let paid_from_cls = classifications
                .get(&pay.paid_from_account_id)
                .copied()
                .unwrap_or(CashFlowClassification::Excluded);
            let touches_if = matches!(
                paid_from_cls,
                CashFlowClassification::Investing | CashFlowClassification::Financing
            ) || pay.allocations.iter().any(|b| {
                b.account_amounts.iter().any(|a| {
                    matches!(
                        classifications
                            .get(&a.account_id)
                            .copied()
                            .unwrap_or(CashFlowClassification::Excluded),
                        CashFlowClassification::Investing | CashFlowClassification::Financing
                    )
                })
            });
            if !touches_if {
                for (id, amt) in &split.bs_wc {
                    PeriodAccumulators::add_net(&mut acc.wc, width, col, *id, *amt);
                }
                record_cash_misclassified(acc, true);
            } else {
                record_cash_misclassified(acc, false);
            }
            return;
        }
        let is_reversal = split.cash_delta.is_positive();
        for basis in &pay.allocations {
            if basis.account_amounts.is_empty() {
                let signed = if is_reversal {
                    basis.allocated_amount
                } else {
                    -basis.allocated_amount
                };
                PeriodAccumulators::add_net(
                    &mut acc.wc,
                    width,
                    col,
                    basis.payable_account_id,
                    signed,
                );
                continue;
            }
            let raw: Vec<(i64, Money)> = basis
                .account_amounts
                .iter()
                .map(|a| (a.account_id, a.amount))
                .collect();
            for (bill_account_id, part) in allocate_cash(&raw, basis.allocated_amount, units) {
                let signed = if is_reversal { part } else { -part };
                let cls = classifications
                    .get(&bill_account_id)
                    .copied()
                    .unwrap_or(CashFlowClassification::Excluded);
                match cls {
                    CashFlowClassification::Investing => {
                        PeriodAccumulators::add_gross(
                            &mut acc.investing,
                            width,
                            col,
                            bill_account_id,
                            signed,
                        );
                    }
                    CashFlowClassification::Financing => {
                        PeriodAccumulators::add_gross(
                            &mut acc.financing,
                            width,
                            col,
                            bill_account_id,
                            signed,
                        );
                    }
                    CashFlowClassification::Excluded
                    | CashFlowClassification::OperatingWorkingCapital
                    | CashFlowClassification::NonCashAdjustment => {
                        PeriodAccumulators::add_net(
                            &mut acc.wc,
                            width,
                            col,
                            basis.payable_account_id,
                            signed,
                        );
                    }
                    CashFlowClassification::CashAndCashEquivalents => {
                        acc.add_diff(
                            width,
                            col,
                            bill_account_id,
                            signed,
                            "Settled bill line is classified as cash and cash equivalents",
                        );
                    }
                }
            }
        }
        record_cash_misclassified(acc, false);
        return;
    }

    let has_inv = !split.inv_lines.is_empty();
    let has_fin = !split.fin_lines.is_empty();

    // Priority 3: Pure operating or excluded entry (no investing/financing lines).
    if !has_inv && !has_fin {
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
        apply_disposal_collections(acc);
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
        record_cash_misclassified(acc, true);
        return;
    }

    // Priority 4: Pure non-cash investing/financing transaction (IAS 7 para 43).
    if split.cash_in.is_zero() && split.cash_out.is_zero() && split.bs_excl.is_empty() {
        let inv_fin_net: Money = split
            .inv_lines
            .iter()
            .chain(&split.fin_lines)
            .map(|(_, amt, _)| *amt)
            .sum();
        let opp_wc: Vec<(usize, i64, Money)> = split
            .bs_wc
            .iter()
            .enumerate()
            .filter(|(_, (_, amt))| opposite_sign(inv_fin_net, *amt))
            .map(|(idx, (id, amt))| (idx, *id, *amt))
            .collect();
        let opp_total: Decimal = opp_wc.iter().map(|(_, _, amt)| amt.amount().abs()).sum();
        if !inv_fin_net.is_zero()
            && split.bs_nc.is_empty()
            && split.ie_nc.is_empty()
            && split.ie_wc.is_empty()
            && split.ie_cash.is_empty()
            && opp_total >= inv_fin_net.amount().abs()
        {
            let raw: Vec<(i64, Money)> = opp_wc.iter().map(|(_, id, amt)| (*id, *amt)).collect();
            let allocated = allocate_cash(&raw, -inv_fin_net, units);
            let mut remaining = split.bs_wc.clone();
            for ((idx, _, _), (_, cancel)) in opp_wc.iter().zip(allocated) {
                remaining[*idx].1 = remaining[*idx].1 - cancel;
            }
            for (id, rem) in remaining {
                PeriodAccumulators::add_net(&mut acc.wc, width, col, id, rem);
            }
            reverse_if_ie(acc, &split.inv_lines);
            reverse_if_ie(acc, &split.fin_lines);
            record_cash_misclassified(acc, true);
            return;
        }
        reverse_all_ie(acc);
        record_cash_misclassified(acc, true);
        return;
    }

    // Priority 5: Unambiguous gross cash entry with investing/financing lines.
    let direct_gross =
        split.cash_in == split.non_cash_credits && split.cash_out == split.non_cash_debits;
    let one_sided_with_cash_transfer = split.cash_in >= split.non_cash_credits
        && split.cash_out >= split.non_cash_debits
        && (split.non_cash_credits.is_zero() || split.non_cash_debits.is_zero());
    if direct_gross || one_sided_with_cash_transfer {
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
        apply_disposal_collections(acc);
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
        record_cash_misclassified(acc, true);
        return;
    }

    // Priority 6: Unambiguous one-sided partial-cash investing OR financing with opposite-signed WC only.
    let if_lines = if has_inv {
        &split.inv_lines
    } else {
        &split.fin_lines
    };
    if split.bs_excl.is_empty()
        && split.bs_nc.is_empty()
        && split.ie_default.is_empty()
        && split.ie_nc.is_empty()
        && split.ie_wc.is_empty()
        && split.ie_cash.is_empty()
        && (has_inv ^ has_fin)
        && (split.cash_in.is_zero() ^ split.cash_out.is_zero())
        && !split.cash_delta.is_zero()
        && if_lines
            .iter()
            .all(|(_, amt, _)| same_sign(*amt, split.cash_delta))
        && split
            .bs_wc
            .iter()
            .all(|(_, amt)| opposite_sign(*amt, split.cash_delta))
    {
        reverse_if_ie(acc, if_lines);
        let raw: Vec<(i64, Money)> = if_lines.iter().map(|(id, amt, _)| (*id, *amt)).collect();
        let target = if has_inv {
            &mut acc.investing
        } else {
            &mut acc.financing
        };
        for (id, alloc) in allocate_cash(&raw, split.cash_delta, units) {
            PeriodAccumulators::add_gross(target, width, col, id, alloc);
        }
        record_cash_misclassified(acc, false);
        return;
    }

    // Priority 7: Ambiguous compound entry — surface explicitly before issuance instead of guessing.
    reverse_all_ie(acc);
    acc.add_ambiguous(width, col, entry, split.cash_delta);
    if !split.cash_delta.is_zero() {
        let diff_account = split
            .inv_lines
            .first()
            .or_else(|| split.fin_lines.first())
            .map(|(id, _, _)| *id)
            .or_else(|| split.cash_accounts.first().copied());
        if let Some(account_id) = diff_account {
            acc.add_diff(
                width,
                col,
                account_id,
                split.cash_delta,
                "Compound entry does not establish gross cash allocation",
            );
        }
    }
    record_cash_misclassified(acc, true);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_cash_flow(
    accounts: &[Account],
    periods: &[Period],
    period_entries: &[&[Entry]],
    evidence: &SourceEvidence,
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
    for (col, (period, entries)) in periods.iter().zip(period_entries).enumerate() {
        for entry in active_entries_for_period(entries, *period, header.through_entry_number) {
            let split = split_entry(entry, &by_id, cash_membership, classifications);
            process_entry(
                entry,
                &split,
                evidence,
                classifications,
                width,
                col,
                header.minor_units,
                &mut acc,
            );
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
        ambiguous_entries: acc.ambiguous.into_values().collect(),
    }
}
