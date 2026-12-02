//! Early-payment cash-discount helpers for the Record receipt dialog: live
//! eligibility checks, automatic calculation on term/date/amount changes,
//! invoice row rendering, and allocation payload construction.
use crate::{
    cash_discounts::{compute_discount, cutoff_date},
    web::{
        documents::reference,
        format::{self as f, Errors},
        render,
    },
    CashDiscountTerm, Customer, Document,
};
use bilibi_database::Result;
use bilibi_finance_ledger::Money;
use bilibi_ui::{Choice, Combobox, Field, Html};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;

/// Read every `receipt[...]` key from a live event without hitting the 64-field
/// `params::form_values` cap when a customer has many open invoices.
pub(super) fn read_receipt_form(v: &Value) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Some(map) = v.as_object() {
        for (k, val) in map {
            if let Some(name) = k.strip_prefix("receipt[").and_then(|s| s.strip_suffix(']')) {
                if let Some(text) = val.as_str() {
                    out.insert(name.to_owned(), text.chars().take(1024).collect());
                }
            }
        }
    }
    out
}

/// Eligible active agreed term for `invoice`: ordinary invoices use only their
/// own issued term, opening invoices may fall back to the customer's default,
/// and taxable invoices are not eligible for receipt cash discounts.
pub(super) fn default_term<'a>(
    invoice: &Document,
    customer: Option<&Customer>,
    terms: &'a [CashDiscountTerm],
) -> Option<&'a CashDiscountTerm> {
    if !invoice.tax_lines.is_empty() || invoice.tax_total.is_positive() {
        return None;
    }
    let id = if invoice.opening.is_some() {
        invoice
            .cash_discount_term_id
            .or_else(|| customer.and_then(|c| c.cash_discount_term_id))?
    } else {
        invoice.cash_discount_term_id?
    };
    terms.iter().find(|t| t.id == id && t.active)
}

/// Cutoff date for `invoice` under `term`, and whether `payment_date` is within it.
pub(super) fn window_for(
    invoice: &Document,
    term: &CashDiscountTerm,
    payment_date: Option<Date>,
) -> Option<(Date, bool)> {
    let issue: Date = invoice.issue_date.as_deref()?.parse().ok()?;
    let cutoff = cutoff_date(issue, term.discount_days)?;
    let eligible = payment_date.is_some_and(|d| d <= cutoff && d >= issue);
    Some((cutoff, eligible))
}

/// Computes the rounded cash discount for a typed settled amount under `term`.
pub(super) fn term_discount(
    settled_text: &str,
    term: &CashDiscountTerm,
    figures: &f::Figures,
) -> Option<Money> {
    let units = figures.units()?;
    let settled = Money::parse(settled_text.trim(), units).ok()?;
    if !settled.is_positive() {
        return None;
    }
    compute_discount(settled, term.rate, units)
        .ok()
        .filter(|m| m.is_positive() && *m < settled)
}

/// Prefills an invoice's discount term & amount when eligible and a discount
/// account is configured. Returns the net cash to prefill for that invoice.
pub(super) fn prefill_for_invoice(
    values: &mut HashMap<String, String>,
    invoice: &Document,
    customer: Option<&Customer>,
    terms: &[CashDiscountTerm],
    default_discount_account: Option<i64>,
    figures: &f::Figures,
) -> Option<Money> {
    let outstanding = invoice.outstanding.filter(|m| m.is_positive())?;
    let payment_date = values
        .get("payment_date")
        .and_then(|s| s.trim().parse::<Date>().ok());
    let settled_text = figures.shown(outstanding);
    values.insert(format!("alloc_{}", invoice.id), settled_text.clone());
    if let Some(term) = default_term(invoice, customer, terms) {
        let has_account = term.account_id.or(default_discount_account).is_some();
        if has_account && window_for(invoice, term, payment_date).is_some_and(|(_, ok)| ok) {
            if let Some(disc) = term_discount(&settled_text, term, figures) {
                values.insert(format!("term_{}", invoice.id), term.id.to_string());
                values.insert(format!("disc_{}", invoice.id), figures.shown(disc));
                return Some(outstanding - disc);
            }
        }
    }
    Some(outstanding)
}

/// Synchronizes automatic discount amounts when `payment_date`, an invoice's
/// `alloc_<id>`, or its `term_<id>` changes on a live `receipt_change` event.
pub(super) fn sync_on_change(
    prev: &HashMap<String, String>,
    next: &mut HashMap<String, String>,
    open: &[Document],
    customer: Option<&Customer>,
    terms: &[CashDiscountTerm],
    default_discount_account: Option<i64>,
    figures: &f::Figures,
) {
    let prev_date = prev.get("payment_date").cloned().unwrap_or_default();
    let next_date_str = next.get("payment_date").cloned().unwrap_or_default();
    let date_changed = prev_date != next_date_str;
    let payment_date = next_date_str.trim().parse::<Date>().ok();

    for d in open {
        let ak = format!("alloc_{}", d.id);
        let tk = format!("term_{}", d.id);
        let dk = format!("disc_{}", d.id);
        let prev_alloc = prev.get(&ak).cloned().unwrap_or_default();
        let next_alloc = next.get(&ak).cloned().unwrap_or_default();
        let prev_term = prev.get(&tk).cloned().unwrap_or_default();
        let next_term = next.get(&tk).cloned().unwrap_or_default();
        let alloc_changed = prev_alloc != next_alloc;
        let term_changed = prev_term != next_term;

        if next_alloc.trim().is_empty() {
            if alloc_changed {
                next.insert(tk, String::new());
                next.insert(dk, String::new());
            }
            continue;
        }
        // When an allocation is first entered (or the payment date changed),
        // auto-pick an eligible default term if none was chosen yet.
        if ((alloc_changed && prev_alloc.trim().is_empty() && next_term.is_empty())
            || (date_changed && next_term.is_empty()))
            && next.get(&dk).is_none_or(|s| s.trim().is_empty())
        {
            if let Some(term) = default_term(d, customer, terms) {
                let has_account = term.account_id.or(default_discount_account).is_some();
                if has_account && window_for(d, term, payment_date).is_some_and(|(_, ok)| ok) {
                    if let Some(disc) = term_discount(&next_alloc, term, figures) {
                        next.insert(tk, term.id.to_string());
                        next.insert(dk, figures.shown(disc));
                        continue;
                    }
                }
            }
        }
        if let Ok(tid) = next_term.parse::<i64>() {
            if let Some(term) = terms.iter().find(|t| t.id == tid && t.active) {
                let eligible = window_for(d, term, payment_date).is_some_and(|(_, ok)| ok);
                if date_changed && !eligible {
                    // Window expired on the new date: clear auto-selected discount.
                    next.insert(tk, String::new());
                    next.insert(dk, String::new());
                } else if term_changed || alloc_changed {
                    let disc = term_discount(&next_alloc, term, figures)
                        .map(|m| figures.shown(m))
                        .unwrap_or_default();
                    next.insert(dk, disc);
                }
            }
        } else if term_changed && next_term.is_empty() {
            next.insert(dk, String::new());
        }
    }
}

/// Renders one open-invoice row in the Record receipt dialog (settled amount +
/// optional cash-discount term & amount when terms or a discount account exist).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_invoice_row(
    d: &Document,
    index: usize,
    customer: Option<&Customer>,
    values: &HashMap<String, String>,
    errors: &Errors,
    terms: &[CashDiscountTerm],
    default_discount_account: Option<i64>,
    figures: &f::Figures,
) -> Result<Html> {
    let val = |k: &str| values.get(k).cloned().unwrap_or_default();
    let payment_date = values
        .get("payment_date")
        .and_then(|s| s.trim().parse::<Date>().ok());
    let agreed = default_term(d, customer, terms);
    let show_discounts =
        agreed.is_some_and(|t| t.account_id.or(default_discount_account).is_some());
    let alloc_field = Field::in_form("receipt", &format!("alloc_{}", d.id))
        .id(format!("receivables-receipt-alloc-{}", d.id))
        .label(format!(
            "{} · due {} · {} unpaid",
            reference(d),
            bilibi_finance_ledger::dates::display_text(d.due_date.as_deref().unwrap_or("—")),
            figures.optional(d.outstanding)
        ))
        .attr("inputmode", "decimal")
        .value(val(&format!("alloc_{}", d.id)))
        .errors(errors.under(&format!("allocations.{index}.amount"), "Settled amount"));
    if !show_discounts {
        return render(alloc_field);
    }

    let mut row = render(alloc_field)?;
    let mut term_options = vec![Choice::new("No cash discount", "")];
    if let Some(t) = agreed {
        term_options.push(Choice::new(&t.name, t.id.to_string()).detail(format!(
            "{} · {}% / {}d",
            t.code,
            f::decimal(t.rate),
            t.discount_days
        )));
    }
    let hint = match agreed {
        Some(t) => match window_for(d, t, payment_date) {
            Some((cutoff, true)) => format!(
                "{} ({}%) available until {}.",
                t.code,
                f::decimal(t.rate),
                bilibi_finance_ledger::dates::display(cutoff)
            ),
            Some((cutoff, false)) => format!(
                "{} window ended {}.",
                t.code,
                bilibi_finance_ledger::dates::display(cutoff)
            ),
            None => String::new(),
        },
        None => String::new(),
    };
    let mut disc_row = Html::EMPTY;
    if agreed.is_some() {
        let mut combo = Combobox::new(
            format!("receivables-receipt-term-{}", d.id),
            format!("receipt[term_{}]", d.id),
        )
        .label("Cash discount term")
        .aria_label("Cash discount term")
        .placeholder("No cash discount")
        .options(term_options)
        .value(val(&format!("term_{}", d.id)))
        .errors(errors.under(
            &format!("allocations.{index}.cash_discount_term_id"),
            "Cash discount term",
        ));
        if !hint.is_empty() {
            combo = combo.hint(hint);
        }
        disc_row.push(&render(combo)?);
    }
    disc_row.push(&render(
        Field::in_form("receipt", &format!("disc_{}", d.id))
            .id(format!("receivables-receipt-disc-{}", d.id))
            .label("Cash discount")
            .attr("inputmode", "decimal")
            .value(val(&format!("disc_{}", d.id)))
            .errors(errors.under(
                &format!("allocations.{index}.discount_amount"),
                "Cash discount",
            )),
    )?);
    row.push(&f::two(disc_row)?);
    Ok(row)
}

/// Returns `(total_settled, total_discount, total_cash_applied, cash_received_input)`.
pub(super) fn totals(
    values: &HashMap<String, String>,
    open: &[Document],
) -> (Decimal, Decimal, Decimal, Decimal) {
    let parse = |key: &str| {
        values
            .get(key)
            .and_then(|t| Money::ungrouped(t.trim()))
            .and_then(|s| s.parse::<Decimal>().ok())
            .unwrap_or(Decimal::ZERO)
    };
    let mut settled = Decimal::ZERO;
    let mut discount = Decimal::ZERO;
    for d in open {
        let s = parse(&format!("alloc_{}", d.id));
        if s > Decimal::ZERO {
            settled += s;
            let disc = parse(&format!("disc_{}", d.id));
            if disc > Decimal::ZERO {
                discount += disc;
            }
        }
    }
    let cash_applied = (settled - discount).max(Decimal::ZERO);
    let received = parse("amount");
    (settled, discount, cash_applied, received)
}

/// Applies the entered cash amount to the oldest open invoices first, honoring
/// eligible early-payment cash discounts when full net cash is available.
pub(super) fn apply_oldest(
    values: &mut HashMap<String, String>,
    open: &[Document],
    customer: Option<&Customer>,
    terms: &[CashDiscountTerm],
    default_discount_account: Option<i64>,
    figures: &f::Figures,
) {
    let mut left = values
        .get("amount")
        .and_then(|t| Money::ungrouped(t.trim()))
        .and_then(|s| s.parse::<Decimal>().ok())
        .unwrap_or(Decimal::ZERO);
    let payment_date = values
        .get("payment_date")
        .and_then(|s| s.trim().parse::<Date>().ok());
    for d in open {
        values.insert(format!("term_{}", d.id), String::new());
        values.insert(format!("disc_{}", d.id), String::new());
        let owes = d.outstanding.map_or(Decimal::ZERO, |m| m.amount());
        if left <= Decimal::ZERO || owes <= Decimal::ZERO {
            values.insert(format!("alloc_{}", d.id), String::new());
            continue;
        }
        if let Some(term) = default_term(d, customer, terms) {
            let has_account = term.account_id.or(default_discount_account).is_some();
            if has_account && window_for(d, term, payment_date).is_some_and(|(_, ok)| ok) {
                if let Some(disc) = term_discount(&f::decimal(owes), term, figures) {
                    let net_needed = owes - disc.amount();
                    if left >= net_needed {
                        values.insert(format!("alloc_{}", d.id), f::decimal(owes));
                        values.insert(format!("term_{}", d.id), term.id.to_string());
                        values.insert(format!("disc_{}", d.id), figures.shown(disc));
                        left -= net_needed;
                        continue;
                    }
                }
            }
        }
        let take = left.min(owes);
        values.insert(format!("alloc_{}", d.id), f::decimal(take));
        left -= take;
    }
}

/// Builds the `allocations` array for `finance.receivables.payment.record`.
pub(super) fn build_allocations(values: &HashMap<String, String>, open: &[Document]) -> Vec<Value> {
    open.iter()
        .filter_map(|d| {
            let text = f::posted(values, &format!("alloc_{}", d.id));
            if text.is_empty() {
                return None;
            }
            let mut row = json!({"document_id": d.id, "amount": text});
            let term = f::posted(values, &format!("term_{}", d.id));
            if let Ok(tid) = term.parse::<i64>() {
                if tid > 0 {
                    row["cash_discount_term_id"] = json!(tid);
                }
            }
            let disc = f::posted(values, &format!("disc_{}", d.id));
            if !disc.is_empty() {
                row["discount_amount"] = json!(disc);
            }
            Some(row)
        })
        .collect()
}
