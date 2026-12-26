//! Bilimbi.Finance.Payables.Matching: the three-way match. Each bill line
//! naming an order line is compared with what Payables' copy of the order
//! source says was ordered and received, less what was already billed
//! against that line, within the company's tolerances. The result is the
//! figures compared and the exceptions found, which the facade records as a
//! match event. Callers authorize first.
use crate::order_lines::Billing;
use crate::*;
use bilibi_finance_ledger::MinorUnits;
use rust_decimal::RoundingStrategy;
use std::collections::BTreeMap;

/// One per rule; the migration's check lists the same codes.
pub const MATCH_EXCEPTION_CODES: [&str; 8] = [
    "order_source_unavailable",
    "order_line_not_found",
    "order_line_superseded",
    "order_not_open",
    "currency_mismatch",
    "quantity_exceeds_ordered",
    "quantity_exceeds_received",
    "price_differs",
];
/// `pending` until first posted, `held` with unapproved exceptions,
/// `exception_approved` once approved, `matched` when it posted within
/// tolerance, `posted_with_exceptions` when it posted over approved ones, and
/// `review_needed` when total billed exceeds net received quantity after
/// posting.
pub const MATCH_STATUSES: [&str; 6] = [
    "pending",
    "held",
    "exception_approved",
    "matched",
    "posted_with_exceptions",
    "review_needed",
];
/// The order statuses a bill is matched against; any other order is not open
/// to billing.
pub(crate) const OPEN_ORDER_STATUSES: [&str; 4] =
    ["approved", "sent", "partially_received", "closed"];

/// Matches the bill's order lines: one result per bill line naming an order
/// line, each with the figures compared and its exceptions, empty when the
/// line matched. A bill naming one order line on several lines is matched
/// cumulatively: each counts the bill's earlier lines as already billed.
/// `units` are the bill currency's decimals.
pub(crate) async fn evaluate(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    document: &Document,
    settings: &Settings,
    units: MinorUnits,
    source: bool,
) -> Result<Vec<MatchLine>> {
    orders::check_bill(c, tenant, company, document).await?;
    let lines: Vec<_> = document
        .lines
        .iter()
        .filter(|l| l.order_line_id.is_some())
        .collect();
    let ids: Vec<i64> = lines.iter().filter_map(|l| l.order_line_id).collect();
    let mut billed = billed_quantities(c, tenant, company, &ids, Some(document.id)).await?;
    let mut credits = credited_balances(c, tenant, company, &ids).await?;
    let mut results = Vec::new();
    for line in lines {
        let (Some(id), Some(quantity)) = (line.order_line_id, line.quantity) else {
            continue;
        };
        let previously = billed.get(&id).copied().unwrap_or_default();
        let mut result = MatchLine {
            line_number: line.line_number,
            order_line_id: id,
            order_number: None,
            billed_quantity: quantity,
            billed_unit_price: (line.amount.amount() / quantity)
                .round_dp_with_strategy(4, RoundingStrategy::MidpointAwayFromZero),
            previously_billed_quantity: previously,
            ordered_quantity: None,
            ordered_unit_price: None,
            received_quantity: None,
            quantity_tolerance: settings.quantity_tolerance.clone(),
            price_tolerance: settings.price_tolerance.clone(),
            exceptions: Vec::new(),
        };
        if !source {
            exception(
                &mut result,
                "order_source_unavailable",
                "no order source is installed to match against".into(),
            );
        } else if let Some(order) = orders::order_line(c, tenant, company, id).await? {
            result.order_number = order.order_number;
            result.ordered_quantity = Some(order.quantity);
            result.ordered_unit_price = Some(order.unit_price);
            result.received_quantity = Some(order.received_quantity);
            check_order(&mut result, &order);
            let same_currency = order.currency_code == document.currency_code;
            if !same_currency {
                exception(
                    &mut result,
                    "currency_mismatch",
                    format!(
                        "the order is in {}, the bill in {}",
                        order.currency_code, document.currency_code
                    ),
                );
            }
            check_quantities(&mut result, &order);
            // A currency mismatch already says the prices cannot be compared.
            if same_currency {
                check_price(
                    &mut result,
                    &order,
                    line.amount.amount(),
                    units,
                    credits.remove(&id),
                );
            }
        } else {
            exception(
                &mut result,
                "order_line_not_found",
                "the order source has no such order line".into(),
            );
        }
        *billed.entry(id).or_default() += quantity;
        results.push(result);
    }
    Ok(results)
}

fn exception(line: &mut MatchLine, code: &str, detail: String) {
    line.exceptions.push(MatchException {
        code: code.into(),
        detail,
    });
}
fn number(order: &orders::OrderLine) -> String {
    order
        .order_number
        .map(|n| n.to_string())
        .unwrap_or_default()
}
pub(crate) fn closed_to_billing(superseded: bool, status: &str) -> Option<Billing> {
    if superseded {
        Some(Billing::Superseded)
    } else {
        (!OPEN_ORDER_STATUSES.contains(&status)).then_some(Billing::OrderNotOpen)
    }
}
fn check_order(line: &mut MatchLine, order: &orders::OrderLine) {
    let superseded = order.superseded_by_amendment_id.is_some();
    match closed_to_billing(superseded, &order.order_status) {
        Some(Billing::Superseded) => exception(
            line,
            "order_line_superseded",
            format!(
                "the order line was replaced by an amendment of order {}",
                number(order)
            ),
        ),
        Some(_) => exception(
            line,
            "order_not_open",
            format!(
                "order {} is {}, not open to billing",
                number(order),
                order.order_status
            ),
        ),
        None => {}
    }
}
fn check_quantities(line: &mut MatchLine, order: &orders::OrderLine) {
    let ordered = order.quantity;
    let allowance = allowance(&line.quantity_tolerance, ordered);
    let total = line.previously_billed_quantity + line.billed_quantity;
    let billable = order.received_quantity - line.previously_billed_quantity;
    if total > ordered + allowance {
        let detail = format!(
            "{} billed in all against {} ordered{}",
            text(total),
            text(ordered),
            within(allowance)
        );
        exception(line, "quantity_exceeds_ordered", detail);
    }
    if line.billed_quantity > billable + allowance {
        let detail = format!(
            "{} billed against {} received and not yet billed{}",
            text(line.billed_quantity),
            text(billable),
            within(allowance)
        );
        exception(line, "quantity_exceeds_received", detail);
    }
}
/// Apply the tolerance only to this bill's quantity. Earlier quantities
/// contribute their rounding remainder at the agreed price.
fn check_price(
    line: &mut MatchLine,
    order: &orders::OrderLine,
    billed: Decimal,
    units: MinorUnits,
    credit: Option<CreditedBalance>,
) {
    let ordered = order.unit_price;
    let allowance = allowance(&line.price_tolerance, ordered);
    let at = amounts(
        line.previously_billed_quantity,
        ordered,
        line.billed_quantity,
        units,
        credit,
    );
    if billed < at(ordered - allowance) || billed > at(ordered + allowance) {
        let detail = format!(
            "{} billed for {} against {} at the ordered price of {}{}",
            text(billed),
            text(line.billed_quantity),
            text(at(ordered)),
            text(ordered),
            within(allowance)
        );
        exception(line, "price_differs", detail);
    }
}
/// Price each part as the rounded amount due so far less the rounded
/// amount due before it (ADR 48). The order price, never a prior supplier
/// price variance, determines the fraction carried to the next bill.
pub(crate) fn amounts(
    previously: Decimal,
    ordered: Decimal,
    quantity: Decimal,
    units: MinorUnits,
    credit: Option<CreditedBalance>,
) -> impl Fn(Decimal) -> Decimal {
    let round = move |amount| bilibi_locale::round_money(amount, u32::from(units.get()));
    let prior = previously.saturating_mul(ordered);
    let unit = Decimal::new(1, u32::from(units.get()));
    // A credit may undo the first part instead of the last. Recover only
    // sub-unit rounding, never a price adjustment on a debit note.
    let taken = credit
        .filter(|b| {
            b.quantity == previously && b.max_difference < unit && (prior - b.amount).abs() < unit
        })
        .map_or_else(|| round(prior), |b| b.amount);
    move |price| round(prior.saturating_add(quantity.saturating_mul(price))).saturating_sub(taken)
}

/// Only exact matches in the order currency can prove what rounding is
/// left after a credit. Never absorb a negotiated or approved difference.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct CreditedBalance {
    quantity: Decimal,
    amount: Decimal,
    max_difference: Decimal,
}

pub(crate) async fn credited_balances(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    ids: &[i64],
) -> bilibi_database::Result<BTreeMap<i64, CreditedBalance>> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows = c.query(
        "SELECT l.order_line_id,
                sum(CASE WHEN d.document_type='bill' THEN l.quantity ELSE -l.quantity END),
                sum(CASE WHEN d.document_type='bill' THEN l.amount ELSE -l.amount END),
                max(abs(l.amount - l.quantity * o.unit_price))
         FROM finance_payables_document_lines l
         JOIN finance_payables_documents d ON d.tenant_id=l.tenant_id AND d.id=l.document_id
         JOIN finance_payables_order_lines o ON o.tenant_id=l.tenant_id AND o.company_id=l.company_id
           AND o.order_line_id=l.order_line_id
         WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.order_line_id=ANY($3)
           AND d.status='posted' AND o.already_billed_quantity=0
         GROUP BY l.order_line_id
         HAVING bool_or(d.document_type='debit_note')
            AND max(abs(l.amount - l.quantity * o.unit_price)) < 1
            AND bool_and(d.currency_code=o.currency_code AND (d.document_type='debit_note' OR EXISTS (
                SELECT 1 FROM finance_payables_match_events e
                JOIN finance_payables_match_lines m ON m.event_id=e.id AND m.line_number=l.line_number
                WHERE e.tenant_id=l.tenant_id AND e.company_id=l.company_id AND e.document_id=d.id
                  AND e.event='posted' AND m.ordered_unit_price=o.unit_price
                  AND coalesce(m.price_tolerance,0)=0 AND NOT EXISTS (
                    SELECT 1 FROM finance_payables_match_exceptions x
                    WHERE x.match_line_id=m.id AND x.code='price_differs'))))",
        &[&tenant, &company, &ids],
    ).await?;
    Ok(rows
        .iter()
        .map(|r| {
            (
                r.get(0),
                CreditedBalance {
                    quantity: r.get(1),
                    amount: r.get(2),
                    max_difference: r.get(3),
                },
            )
        })
        .collect())
}

/// A tolerance is a percentage of the ordered figure or an amount in its
/// unit; none means an exact match.
pub(crate) fn allowance(tolerance: &Option<Tolerance>, base: Decimal) -> Decimal {
    match tolerance {
        None => Decimal::ZERO,
        Some(Tolerance {
            kind: ToleranceKind::Amount,
            value,
        }) => *value,
        Some(Tolerance {
            kind: ToleranceKind::Percent,
            value,
        }) => base * value / Decimal::ONE_HUNDRED,
    }
}
fn within(allowance: Decimal) -> String {
    if allowance.is_zero() {
        String::new()
    } else {
        format!(", within {}", text(allowance))
    }
}
fn text(value: Decimal) -> String {
    value.normalize().to_string()
}

/// Whether an approval covers a fresh match: `approved` is the match lines of
/// the hold that was approved, `lines` the fresh results. Each exception must
/// be one the approved line had, with figures no worse than the approver saw.
pub(crate) fn covered(approved: &[MatchLine], lines: &[MatchLine]) -> bool {
    lines.iter().all(|line| {
        match approved.iter().find(|seen| {
            seen.line_number == line.line_number && seen.order_line_id == line.order_line_id
        }) {
            None => line.exceptions.is_empty(),
            Some(seen) => line.exceptions.iter().all(|x| {
                seen.exceptions.iter().any(|s| s.code == x.code)
                    && match x.code.as_str() {
                        "quantity_exceeds_ordered" => overrun(line) <= overrun(seen),
                        "quantity_exceeds_received" => shortfall(line) <= shortfall(seen),
                        "price_differs" => price_gap(line) <= price_gap(seen),
                        _ => true,
                    }
            }),
        }
    })
}
fn overrun(line: &MatchLine) -> Decimal {
    line.previously_billed_quantity + line.billed_quantity
        - line.ordered_quantity.unwrap_or_default()
}
fn shortfall(line: &MatchLine) -> Decimal {
    line.previously_billed_quantity + line.billed_quantity
        - line.received_quantity.unwrap_or_default()
}
fn price_gap(line: &MatchLine) -> Decimal {
    (line.billed_unit_price - line.ordered_unit_price.unwrap_or_default()).abs()
}

/// The quantity billed against each order line, by ID. Count the order's pre-entry
/// quantity once, even with no local bills or several posted lines.
/// Posted bills add to it and posted debit notes take away from it. `except` leaves out the document being matched.
pub(crate) async fn billed_quantities(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    ids: &[i64],
    except: Option<i64>,
) -> bilibi_database::Result<BTreeMap<i64, Decimal>> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    Ok(c.query(
        "SELECT order_line_id, sum(billed) FROM (
            SELECT order_line_id, already_billed_quantity AS billed
            FROM finance_payables_order_lines
            WHERE tenant_id=$1 AND company_id=$2 AND order_line_id=ANY($3) AND already_billed_quantity>0
            UNION ALL
            SELECT l.order_line_id, CASE WHEN d.document_type='bill' THEN l.quantity ELSE -l.quantity END
            FROM finance_payables_document_lines l
            JOIN finance_payables_documents d ON d.id=l.document_id AND d.tenant_id=l.tenant_id
            WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.order_line_id=ANY($3)
              AND d.status='posted' AND ($4::bigint IS NULL OR l.document_id<>$4)
         ) quantities GROUP BY order_line_id",
        &[&tenant, &company, &ids, &except],
    )
    .await?
    .iter()
    .map(|r| (r.get(0), r.get::<_, Decimal>(1).normalize()))
    .collect())
}

/// The quantities a debit note's order lines take back, checked against the
/// corrected bill: each order line is one the bill names, and the quantity
/// with what earlier posted debit notes took back fits what the bill billed.
/// The refusal names the first line that does not.
pub(crate) async fn within_billed(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    bill: &Document,
    lines: &[(usize, Option<i64>, Option<Decimal>)],
    except: Option<i64>,
) -> Result<BTreeMap<i64, Decimal>> {
    let mut billed: BTreeMap<i64, Decimal> = BTreeMap::new();
    for l in &bill.lines {
        if let (Some(id), Some(q)) = (l.order_line_id, l.quantity) {
            *billed.entry(id).or_default() += q;
        }
    }
    let mut taking: Vec<(i64, usize, Decimal)> = Vec::new();
    for (number, id, quantity) in lines {
        if let (Some(id), Some(q)) = (id, quantity) {
            match taking.iter_mut().find(|(t, _, _)| t == id) {
                Some((_, _, sum)) => *sum += *q,
                None => taking.push((*id, *number, *q)),
            }
        }
    }
    if taking.is_empty() {
        return Ok(BTreeMap::new());
    }
    let ids: Vec<i64> = billed.keys().copied().collect();
    let taken: BTreeMap<i64, Decimal> = c
        .query(
            "SELECT l.order_line_id,sum(l.quantity) FROM finance_payables_document_lines l JOIN finance_payables_documents d ON d.id=l.document_id AND d.tenant_id=l.tenant_id WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.order_line_id=ANY($3) AND d.status='posted' AND d.corrects_document_id=$4 AND ($5::bigint IS NULL OR l.document_id<>$5) GROUP BY l.order_line_id",
            &[&tenant, &company, &ids, &bill.id, &except],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let mut capacity = BTreeMap::new();
    for (id, first, quantity) in taking {
        let refusal = |field, message: &str| {
            PayablesError::Invalid(vec![FieldError {
                line: Some(first),
                ..FieldError::new(field, message)
            }])
        };
        let Some(on_bill) = billed.get(&id) else {
            return Err(refusal(
                "order_line_id",
                "is not an order line of the corrected bill",
            ));
        };
        if quantity + taken.get(&id).copied().unwrap_or_default() > *on_bill {
            return Err(refusal(
                "quantity",
                "exceeds the quantity billed on the corrected bill",
            ));
        }
        capacity.insert(
            id,
            (*on_bill - taken.get(&id).copied().unwrap_or_default()).normalize(),
        );
    }
    Ok(capacity)
}

/// Nil unless a bill names an order line; else `review_needed` when an open
/// match review exists, or what its latest match event says (pending before any).
pub(crate) fn status(document: &Document) -> Option<String> {
    if document.document_type != "bill"
        || document.status == "voided"
        || document.lines.iter().all(|l| l.order_line_id.is_none())
    {
        return None;
    }
    if document.match_reviews.iter().any(|r| r.status == "open") {
        return Some("review_needed".into());
    }
    Some(
        match document.match_events.last() {
            None => "pending",
            Some(e) if e.event == "posted" => {
                if e.lines.iter().any(|l| !l.exceptions.is_empty()) {
                    "posted_with_exceptions"
                } else {
                    "matched"
                }
            }
            Some(e) if e.event == "held" => "held",
            Some(_) => "exception_approved",
        }
        .into(),
    )
}
