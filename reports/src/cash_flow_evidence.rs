//! Owner-facade source evidence and period/row accumulators for the Statement
//! of cash flows. Reads settlement allocations from `Payables` and asset
//! disposal details from `FixedAssets` solely for active entries inside the
//! requested period windows.
use crate::cash_flow::{
    CashFlowAmbiguousEntry, CashFlowClassification, CashFlowDirection, CashFlowRow,
};
use crate::cash_flow_engine::{is_unambiguous_wc_entry, split_entry};
use crate::statement::Column as Totals;
use crate::{auditor_pack::Sources, Period, ReportsError, Result, VIEW};
use bilibi_finance_fixed_assets::{DisposalEvidence, FixedAssetsError};
use bilibi_finance_ledger::{
    Account, Entry, EntryOwner, EntryQuery, Ledger, LedgerError, MinorUnits, Money,
};
use bilibi_finance_payables::{PayablesError, PaymentSettlementEvidence};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::{Decimal, RoundingStrategy};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tokio_postgres::GenericClient;

const PAGE_LIMIT: u32 = 500;
const AMBIGUOUS_REASON: &str = "Compound entry mixes or nets investing/financing movements with \
    non-cash offsets; separate the cash movements or post through the source module so gross \
    cash flows can be established.";

pub(crate) const PAYABLES_MODULE: &str = "finance/payables";
pub(crate) const RECEIVABLES_MODULE: &str = "finance/receivables";
pub(crate) const FIXED_ASSETS_MODULE: &str = "finance/fixed_assets";

#[derive(Clone, Debug)]
pub(crate) struct DisposalCollectionAllocation {
    pub settled_account_id: i64,
    pub cost_account_id: i64,
    pub signed_amount: Money,
}

#[derive(Default)]
pub(crate) struct SourceEvidence {
    pub payables_payments: HashMap<i64, PaymentSettlementEvidence>,
    pub fixed_asset_disposals: HashMap<i64, DisposalEvidence>,
    pub disposal_collections: HashMap<i64, Vec<DisposalCollectionAllocation>>,
}

/// Paginated non-closing entries read through [`Ledger::list_entries_on`] at a
/// single `through_entry_number`, bounded by `[from, to]` and optional account.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn list_non_closing_entries(
    ledger: &Ledger,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    from: Option<Date>,
    to: Option<Date>,
    account_id: Option<i64>,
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
                    account_id,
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

#[derive(Default)]
pub(crate) struct PeriodAccumulators {
    pub non_cash: HashMap<i64, Vec<Money>>,
    pub wc: HashMap<i64, Vec<Money>>,
    pub investing: HashMap<(i64, CashFlowDirection), Vec<Money>>,
    pub financing: HashMap<(i64, CashFlowDirection), Vec<Money>>,
    pub diff: HashMap<i64, (Option<&'static str>, Vec<Money>)>,
    pub ambiguous: BTreeMap<i64, CashFlowAmbiguousEntry>,
}

impl PeriodAccumulators {
    pub(crate) fn add_net(
        map: &mut HashMap<i64, Vec<Money>>,
        width: usize,
        col: usize,
        id: i64,
        amt: Money,
    ) {
        if amt.is_zero() {
            return;
        }
        let row = map.entry(id).or_insert_with(|| vec![Money::ZERO; width]);
        row[col] = row[col] + amt;
    }

    pub(crate) fn add_gross(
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

    pub(crate) fn add_diff(
        &mut self,
        width: usize,
        col: usize,
        id: i64,
        amt: Money,
        reason: &'static str,
    ) {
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

    pub(crate) fn add_ambiguous(
        &mut self,
        width: usize,
        col: usize,
        entry: &Entry,
        cash_delta: Money,
    ) {
        let slot =
            self.ambiguous
                .entry(entry.entry_number)
                .or_insert_with(|| CashFlowAmbiguousEntry {
                    entry_id: entry.id,
                    entry_number: entry.entry_number,
                    entry_date: entry.entry_date,
                    description: entry.description.clone(),
                    reason: AMBIGUOUS_REASON.to_owned(),
                    amounts: vec![Money::ZERO; width],
                });
        slot.amounts[col] = slot.amounts[col] + cash_delta;
    }
}

pub(crate) fn net_credit(totals: &Totals, account_id: i64) -> Money {
    totals
        .get(&account_id)
        .map_or(Money::ZERO, |(debits, credits)| *credits - *debits)
}

pub(crate) fn same_sign(a: Money, b: Money) -> bool {
    (a.is_positive() && b.is_positive()) || (a < Money::ZERO && b < Money::ZERO)
}

pub(crate) fn opposite_sign(a: Money, b: Money) -> bool {
    (a.is_positive() && b < Money::ZERO) || (a < Money::ZERO && b.is_positive())
}

pub(crate) fn active_entries_for_period(
    entries: &[Entry],
    period: Period,
    through: i64,
) -> Vec<&Entry> {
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

pub(crate) fn allocate_cash(
    lines: &[(i64, Money)],
    target: Money,
    units: MinorUnits,
) -> Vec<(i64, Money)> {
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

pub(crate) fn build_rows(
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

pub(crate) fn build_gross_rows(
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

pub(crate) fn parse_owner_id(
    owner: Option<&EntryOwner>,
    module: &str,
    prefix: &str,
) -> Option<i64> {
    let owner = owner?;
    if owner.module != module {
        return None;
    }
    owner.record.strip_prefix(prefix)?.parse::<i64>().ok()
}

fn map_payables_error(error: PayablesError) -> ReportsError {
    match error {
        PayablesError::Unauthorized | PayablesError::Ledger(LedgerError::Unauthorized) => {
            ReportsError::Unauthorized
        }
        PayablesError::CompanyNotFound | PayablesError::Ledger(LedgerError::CompanyNotFound) => {
            ReportsError::CompanyNotFound
        }
        PayablesError::Failed(e) | PayablesError::Ledger(LedgerError::Failed(e)) => {
            ReportsError::Failed(e)
        }
        _ => ReportsError::SourceIntegrityFailure,
    }
}

fn map_assets_error(error: FixedAssetsError) -> ReportsError {
    match error {
        FixedAssetsError::Unauthorized | FixedAssetsError::Ledger(LedgerError::Unauthorized) => {
            ReportsError::Unauthorized
        }
        FixedAssetsError::CompanyNotFound
        | FixedAssetsError::Ledger(LedgerError::CompanyNotFound) => ReportsError::CompanyNotFound,
        FixedAssetsError::Failed(e) | FixedAssetsError::Ledger(LedgerError::Failed(e)) => {
            ReportsError::Failed(e)
        }
        _ => ReportsError::SourceIntegrityFailure,
    }
}

struct OpenDisposal {
    event_id: i64,
    entry_id: i64,
    cost_account_id: i64,
    remaining: Money,
}

fn trace_disposal_collections_for_account(
    s_acct: i64,
    disposals: &[&DisposalEvidence],
    entries: &[Entry],
    by_id: &HashMap<i64, &Account>,
    cash_membership: &BTreeMap<i64, usize>,
    classifications: &HashMap<i64, CashFlowClassification>,
    disposal_collections: &mut HashMap<i64, Vec<DisposalCollectionAllocation>>,
) {
    let by_disp_entry: HashMap<i64, &DisposalEvidence> =
        disposals.iter().map(|d| (d.entry_id, *d)).collect();
    let mut open: Vec<OpenDisposal> = Vec::new();
    let mut settled_by_entry: HashMap<i64, Vec<(i64, i64, Money)>> = HashMap::new();

    for entry in entries {
        if let Some(disp) = by_disp_entry.get(&entry.id) {
            open.push(OpenDisposal {
                event_id: disp.event_id,
                entry_id: disp.entry_id,
                cost_account_id: disp.cost_account_id,
                remaining: disp.proceeds,
            });
            continue;
        }
        if let Some(orig_id) = entry.reverses_entry_id {
            if let Some(disp) = open.iter_mut().find(|o| o.entry_id == orig_id) {
                disp.remaining = Money::ZERO;
                continue;
            }
            if let Some(prev) = settled_by_entry.get(&orig_id) {
                let mut allocs = Vec::with_capacity(prev.len());
                for &(event_id, cost_account_id, amt) in prev {
                    if let Some(slot) = open.iter_mut().find(|o| o.event_id == event_id) {
                        slot.remaining = slot.remaining + amt;
                    }
                    allocs.push(DisposalCollectionAllocation {
                        settled_account_id: s_acct,
                        cost_account_id,
                        signed_amount: -amt,
                    });
                }
                disposal_collections
                    .entry(entry.id)
                    .or_default()
                    .extend(allocs);
                continue;
            }
        }
        if entry.owner.as_ref().is_some_and(|o| {
            matches!(
                o.module.as_str(),
                FIXED_ASSETS_MODULE | PAYABLES_MODULE | RECEIVABLES_MODULE
            )
        }) {
            continue;
        }
        if !open.iter().any(|o| o.remaining.is_positive()) {
            continue;
        }
        let split = split_entry(entry, by_id, cash_membership, classifications);
        if !(split.cash_delta.is_positive()
            && split.cash_in.is_positive()
            && is_unambiguous_wc_entry(&split))
        {
            continue;
        }
        let credit_on_s: Money = split
            .bs_wc
            .iter()
            .filter(|(id, amt)| *id == s_acct && amt.is_positive())
            .map(|(_, amt)| *amt)
            .sum();
        if !credit_on_s.is_positive() {
            continue;
        }
        let mut left = credit_on_s;
        let mut settled = Vec::new();
        if let Some(exact) = open.iter_mut().find(|o| o.remaining == left) {
            exact.remaining = Money::ZERO;
            settled.push((exact.event_id, exact.cost_account_id, left));
        } else {
            for o in &mut open {
                if !left.is_positive() {
                    break;
                }
                if !o.remaining.is_positive() {
                    continue;
                }
                let take = if o.remaining <= left {
                    o.remaining
                } else {
                    left
                };
                o.remaining = o.remaining - take;
                left = left - take;
                settled.push((o.event_id, o.cost_account_id, take));
            }
        }
        if !settled.is_empty() {
            let allocs: Vec<DisposalCollectionAllocation> = settled
                .iter()
                .map(|&(_, cost_account_id, take)| DisposalCollectionAllocation {
                    settled_account_id: s_acct,
                    cost_account_id,
                    signed_amount: take,
                })
                .collect();
            disposal_collections
                .entry(entry.id)
                .or_default()
                .extend(allocs);
            settled_by_entry.insert(entry.id, settled);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn load_source_evidence(
    sources: &Sources,
    ledger: &Ledger,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    periods: &[Period],
    period_entries: &[&[Entry]],
    accounts: &[Account],
    cash_membership: &BTreeMap<i64, usize>,
    classifications: &HashMap<i64, CashFlowClassification>,
    through_entry_number: i64,
) -> Result<SourceEvidence> {
    let mut payment_ids = BTreeSet::new();
    for (period, entries) in periods.iter().zip(period_entries) {
        for entry in active_entries_for_period(entries, *period, through_entry_number) {
            if let Some(pid) = parse_owner_id(entry.owner.as_ref(), PAYABLES_MODULE, "payment:") {
                payment_ids.insert(pid);
            }
        }
    }
    let mut out = SourceEvidence::default();
    for pid in payment_ids {
        let evidence = sources
            .payables
            .payment_settlement_evidence_on(client, scope, company_id, pid, VIEW)
            .await
            .map_err(map_payables_error)?;
        out.payables_payments.insert(pid, evidence);
    }
    let disposals = sources
        .fixed_assets
        .list_disposal_evidence_on(client, scope, company_id, through_entry_number, VIEW)
        .await
        .map_err(map_assets_error)?;
    let mut credit_disposals: BTreeMap<i64, Vec<DisposalEvidence>> = BTreeMap::new();
    for disp in disposals {
        if disp.proceeds.is_positive() {
            if let Some(s_acct) = disp.settlement_account_id {
                let cls = classifications
                    .get(&s_acct)
                    .copied()
                    .unwrap_or(CashFlowClassification::Excluded);
                if !cash_membership.contains_key(&s_acct)
                    && cls == CashFlowClassification::OperatingWorkingCapital
                {
                    credit_disposals
                        .entry(s_acct)
                        .or_default()
                        .push(disp.clone());
                }
            }
        }
        out.fixed_asset_disposals.insert(disp.event_id, disp);
    }
    if let Some(max_to) = periods.iter().map(|p| p.to).max() {
        let by_id: HashMap<i64, &Account> = accounts
            .iter()
            .filter(|a| !a.is_group)
            .map(|a| (a.id, a))
            .collect();
        for (s_acct, mut disps) in credit_disposals {
            disps.sort_by_key(|d| (d.effective_date, d.entry_number));
            let min_from = disps[0].effective_date;
            if min_from > max_to {
                continue;
            }
            let mut entries = list_non_closing_entries(
                ledger,
                client,
                scope,
                company_id,
                Some(min_from),
                Some(max_to),
                Some(s_acct),
                through_entry_number,
            )
            .await?;
            entries.sort_by_key(|e| (e.entry_date, e.entry_number));
            let disp_refs: Vec<&DisposalEvidence> = disps.iter().collect();
            trace_disposal_collections_for_account(
                s_acct,
                &disp_refs,
                &entries,
                &by_id,
                cash_membership,
                classifications,
                &mut out.disposal_collections,
            );
        }
    }
    Ok(out)
}
