//! Obvious matches between unmatched statement lines and ledger entries.
//! Nothing here is recorded. The matching page and an agent both pass a
//! suggestion to `finance.reconciliation.match.create`.
use crate::{LedgerItem, StatementLine, StatementLineItem};
use bilibi_finance_ledger::Money;
use jiff::civil::Date;
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Open entries a several-entry suggestion looks through.
const GROUP_LIMIT: usize = 12;
/// Without one shared reference, a suggestion is at most this many entries.
const GROUP_PARTS: usize = 4;

pub(crate) struct Suggested {
    /// One entry for a line, inside the match window: the same reference and
    /// amount, when that entry is the only one, or else the same amount.
    pub pairs: BTreeMap<i64, LedgerItem>,
    /// Several entries that sum to one line. A line is in at most one map.
    pub groups: BTreeMap<i64, Vec<LedgerItem>>,
}

pub(crate) fn suggest(
    lines: &[StatementLineItem],
    entries: &[LedgerItem],
    window_days: i32,
) -> Suggested {
    let mut used = HashSet::new();
    // More than one entry inside the window shares the reference and the
    // amount. Neither entry is the obvious one, so the line stays unmatched.
    let mut ambiguous = HashSet::new();
    let mut pairs = BTreeMap::new();
    for item in lines {
        match reference_candidates(&item.line, entries, &used, window_days).as_slice() {
            [entry] => {
                used.insert(entry.entry_id);
                pairs.insert(item.line.id, (*entry).clone());
            }
            [] => {}
            _ => {
                ambiguous.insert(item.line.id);
            }
        }
    }
    let mut by_amount: HashMap<Decimal, Vec<&LedgerItem>> = HashMap::new();
    for entry in entries {
        by_amount.entry(key(entry.amount)).or_default().push(entry);
    }
    for item in lines {
        if pairs.contains_key(&item.line.id) || ambiguous.contains(&item.line.id) {
            continue;
        }
        let Some(entry) = window_pair(&item.line, &by_amount, &used, window_days) else {
            continue;
        };
        used.insert(entry.entry_id);
        pairs.insert(item.line.id, entry.clone());
    }
    // Shared references first, for every line, before any other sum. An
    // earlier line must not take the entries a later line names.
    let mut groups = BTreeMap::new();
    for item in lines {
        if pairs.contains_key(&item.line.id) || ambiguous.contains(&item.line.id) {
            continue;
        }
        let Some(group) = shared_reference(&item.line, entries, &used, window_days) else {
            continue;
        };
        for entry in &group {
            used.insert(entry.entry_id);
        }
        groups.insert(item.line.id, group);
    }
    for item in lines {
        if pairs.contains_key(&item.line.id)
            || groups.contains_key(&item.line.id)
            || ambiguous.contains(&item.line.id)
        {
            continue;
        }
        let Some(group) = subset_group(&item.line, entries, &used, window_days) else {
            continue;
        };
        for entry in &group {
            used.insert(entry.entry_id);
        }
        groups.insert(item.line.id, group);
    }
    Suggested { pairs, groups }
}

/// Entries inside the match window with the line's reference and amount.
fn reference_candidates<'a>(
    line: &StatementLine,
    entries: &'a [LedgerItem],
    used: &HashSet<i64>,
    window_days: i32,
) -> Vec<&'a LedgerItem> {
    let amount = key(line.amount);
    entries
        .iter()
        .filter(|entry| !used.contains(&entry.entry_id))
        .filter(|entry| key(entry.amount) == amount && same_reference(line, entry))
        .filter(|entry| in_window(entry, line, window_days))
        .collect()
}

/// The same amount inside the match window, preferring a shared reference,
/// then the nearest date, then the lowest entry number.
fn window_pair<'a>(
    line: &StatementLine,
    by_amount: &HashMap<Decimal, Vec<&'a LedgerItem>>,
    used: &HashSet<i64>,
    window_days: i32,
) -> Option<&'a LedgerItem> {
    by_amount
        .get(&key(line.amount))
        .into_iter()
        .flatten()
        .filter(|entry| !used.contains(&entry.entry_id))
        .filter_map(|entry| {
            let days = days_apart(entry.entry_date, line.line_date)?;
            (days <= i64::from(window_days)).then_some((
                !reference_hit(line, entry),
                days,
                entry.entry_number,
                *entry,
            ))
        })
        .min_by_key(|(miss, days, number, _)| (*miss, *days, *number))
        .map(|(_, _, _, entry)| entry)
}

/// Every unused entry with the line's reference inside the match window,
/// when there are 2 to [`GROUP_LIMIT`] of them and they sum to the line.
fn shared_reference(
    line: &StatementLine,
    entries: &[LedgerItem],
    used: &HashSet<i64>,
    window_days: i32,
) -> Option<Vec<LedgerItem>> {
    let target = key(line.amount);
    let needle = normalize(line.reference.as_deref());
    if needle.is_empty() || target.is_zero() {
        return None;
    }
    let same: Vec<&LedgerItem> = entries
        .iter()
        .filter(|entry| !used.contains(&entry.entry_id) && in_window(entry, line, window_days))
        .filter(|entry| {
            let amount = key(entry.amount);
            normalize(entry.reference.as_deref()) == needle
                && same_way(target, amount)
                && amount.abs() < target.abs()
        })
        .collect();
    if !(2..=GROUP_LIMIT).contains(&same.len()) {
        return None;
    }
    let sum: Decimal = same.iter().map(|entry| key(entry.amount)).sum();
    (sum.normalize() == target).then(|| owned(&same))
}

/// The only set of 2, 3 or 4 entries inside the match window that sums to
/// the line. More than [`GROUP_LIMIT`] entries in the window is no
/// suggestion: dropping the rest would hide another sum.
fn subset_group(
    line: &StatementLine,
    entries: &[LedgerItem],
    used: &HashSet<i64>,
    window_days: i32,
) -> Option<Vec<LedgerItem>> {
    let target = key(line.amount);
    if target.is_zero() {
        return None;
    }
    let open: Vec<&LedgerItem> = entries
        .iter()
        .filter(|entry| !used.contains(&entry.entry_id))
        .collect();
    // A single open entry already equals the line, so a sum is not the
    // obvious match.
    if open.iter().any(|entry| key(entry.amount) == target) {
        return None;
    }
    let pool: Vec<&LedgerItem> = open
        .into_iter()
        .filter(|entry| in_window(entry, line, window_days))
        .filter(|entry| {
            let amount = key(entry.amount);
            same_way(target, amount) && amount.abs() < target.abs()
        })
        .collect();
    if pool.len() > GROUP_LIMIT {
        return None;
    }
    one_subset(&pool, target)
}

/// The only set of 2, 3 or 4 entries that sums to `target`. Two sets of the
/// smallest size is not a suggestion.
fn one_subset(pool: &[&LedgerItem], target: Decimal) -> Option<Vec<LedgerItem>> {
    let mut order: Vec<(Decimal, usize)> = pool
        .iter()
        .enumerate()
        .map(|(index, entry)| (key(entry.amount).abs(), index))
        .collect();
    order.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
    let amounts: Vec<Decimal> = order.iter().map(|(amount, _)| *amount).collect();
    let goal = target.abs();
    for size in 2..=GROUP_PARTS.min(amounts.len()) {
        let mut hits = Vec::new();
        let mut chosen = Vec::with_capacity(size);
        search(
            &amounts,
            goal,
            size,
            0,
            Decimal::ZERO,
            &mut chosen,
            &mut hits,
        );
        match hits.len() {
            0 => continue,
            1 => {
                let group = hits[0]
                    .iter()
                    .map(|&index| pool[order[index].1])
                    .collect::<Vec<_>>();
                return Some(owned(&group));
            }
            _ => return None,
        }
    }
    None
}

fn search(
    amounts: &[Decimal],
    goal: Decimal,
    size: usize,
    start: usize,
    sum: Decimal,
    chosen: &mut Vec<usize>,
    hits: &mut Vec<Vec<usize>>,
) {
    if hits.len() > 1 {
        return;
    }
    if chosen.len() == size {
        if sum.normalize() == goal {
            hits.push(chosen.clone());
        }
        return;
    }
    let need = size - chosen.len();
    for index in start..amounts.len() {
        if amounts.len() - index < need {
            break;
        }
        let next = sum + amounts[index];
        if next > goal {
            break;
        }
        chosen.push(index);
        search(amounts, goal, size, index + 1, next, chosen, hits);
        chosen.pop();
        if hits.len() > 1 {
            return;
        }
    }
}

fn owned(entries: &[&LedgerItem]) -> Vec<LedgerItem> {
    let mut group: Vec<LedgerItem> = entries.iter().map(|entry| (*entry).clone()).collect();
    group.sort_by_key(|entry| (entry.entry_date, entry.entry_number));
    group
}

fn key(money: Money) -> Decimal {
    money.amount().normalize()
}

fn same_way(target: Decimal, amount: Decimal) -> bool {
    !amount.is_zero() && target.is_sign_positive() == amount.is_sign_positive()
}

fn in_window(entry: &LedgerItem, line: &StatementLine, window_days: i32) -> bool {
    days_apart(entry.entry_date, line.line_date).is_some_and(|days| days <= i64::from(window_days))
}

fn same_reference(line: &StatementLine, entry: &LedgerItem) -> bool {
    let needle = normalize(line.reference.as_deref());
    !needle.is_empty() && normalize(entry.reference.as_deref()) == needle
}

fn days_apart(a: Date, b: Date) -> Option<i64> {
    let span = a.until(b).ok()?;
    Some(i64::from(span.get_days()).abs())
}

fn reference_hit(line: &StatementLine, entry: &LedgerItem) -> bool {
    let needle = normalize(line.reference.as_deref());
    let entry_needle = normalize(entry.reference.as_deref());
    (!needle.is_empty()
        && [entry.reference.as_deref(), Some(entry.description.as_str())]
            .into_iter()
            .any(|haystack| normalize(haystack).contains(&needle)))
        || (!entry_needle.is_empty() && normalize(Some(&line.description)).contains(&entry_needle))
}

/// Lower case, letters and digits only.
fn normalize(text: Option<&str>) -> String {
    text.unwrap_or_default()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}
