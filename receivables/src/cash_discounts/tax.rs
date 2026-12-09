//! The SST share of an allocation's early-payment cash discount: the tax an
//! invoice charged is split over its tax lines (one per tax code and tariff
//! code) in proportion to the discount, so the payment posting can reverse it and the SST return
//! can route it to the box of the original invoice.
use crate::{invalid, Document, Result, TaxLine};
use bilibi_finance_ledger::{MinorUnits, Money};
use rust_decimal::{Decimal, RoundingStrategy};

/// The SST share of one allocation's cash discount, per tax line of the
/// discounted invoice: the tax the invoice charged comes back off its tax
/// account, so the SST return can route it to the box of the original
/// invoice. Amounts are positive magnitudes at each currency's minor units.
pub(crate) struct DiscountTax {
    pub tax_code_id: i64,
    pub tax_code: String,
    pub rate: Decimal,
    pub account_id: i64,
    pub tariff_code: String,
    pub taxable_txn: Money,
    pub tax_txn: Money,
    pub taxable_func: Money,
    pub tax_func: Money,
}

fn at_units(value: Decimal, units: MinorUnits) -> Decimal {
    value.round_dp_with_strategy(
        u32::from(units.get()),
        RoundingStrategy::MidpointAwayFromZero,
    )
}

fn down_at_units(value: Decimal, units: MinorUnits) -> Decimal {
    value.round_dp_with_strategy(u32::from(units.get()), RoundingStrategy::ToZero)
}

/// Splits an allocation's cash discount over the invoice's tax lines in
/// proportion to each, keeping the taxable value and tax in each currency at
/// its minor units. Together they never exceed the discount, so the discount
/// account keeps the rest; a line whose share rounds to nothing is left out.
/// A line with tax in the book's currency has at least one minor unit of it in
/// the receipt's, so the posting never drops its tax account; where the
/// discount cannot spare one, the line reverses no tax.
pub(crate) fn discount_taxes(
    invoice: &Document,
    discount_txn: Money,
    discount_func: Money,
    txn_units: MinorUnits,
    book_units: MinorUnits,
) -> Result<Vec<DiscountTax>> {
    if invoice.tax_lines.is_empty() || !discount_txn.is_positive() {
        return Ok(Vec::new());
    }
    let total_txn = invoice.total.amount();
    let total_func = invoice.functional_total.amount();
    if !total_txn.is_sign_positive() || !total_func.is_sign_positive() {
        return Err(invalid(
            "discount_amount",
            "the invoice has no total to discount",
        ));
    }
    let share_txn = discount_txn.amount() / total_txn;
    let share_func = discount_func.amount() / total_func;
    let split = |values: Vec<Decimal>, share: Decimal, target: Decimal, units: MinorUnits| {
        let exact: Vec<Decimal> = values.iter().map(|v| v * share).collect();
        let mut parts: Vec<Decimal> = exact.iter().map(|v| at_units(*v, units)).collect();
        crate::fx::distribute_rounding_residual(
            &mut parts,
            &exact,
            target,
            Decimal::ZERO,
            units,
            "discount_amount",
            "the tax share of the discount converts below zero",
        )?;
        Result::Ok(parts)
    };
    let column = |value: fn(&TaxLine) -> Money| -> Vec<Decimal> {
        invoice
            .tax_lines
            .iter()
            .map(|t| value(t).amount())
            .collect()
    };
    // The tax and the taxed value (taxable plus tax) are each rounded down
    // from the discount's share; the taxable value is what is left between.
    let shares = |taxable: Vec<Decimal>,
                  tax: Vec<Decimal>,
                  discount: Decimal,
                  total: Decimal,
                  share: Decimal,
                  units: MinorUnits|
     -> Result<(Vec<Decimal>, Vec<Decimal>)> {
        let tax_sum: Decimal = tax.iter().copied().sum();
        let taxed_sum: Decimal = tax_sum + taxable.iter().copied().sum::<Decimal>();
        let tax_target = down_at_units(discount * tax_sum / total, units);
        let taxed_target = down_at_units(discount * taxed_sum / total, units);
        Ok((
            split(taxable, share, taxed_target - tax_target, units)?,
            split(tax, share, tax_target, units)?,
        ))
    };
    let (mut taxable_txn, mut tax_txn) = shares(
        column(|t| t.taxable_amount),
        column(|t| t.tax_amount),
        discount_txn.amount(),
        total_txn,
        share_txn,
        txn_units,
    )?;
    let (taxable_func, mut tax_func) = shares(
        column(|t| t.functional_taxable_amount),
        column(|t| t.functional_tax_amount),
        discount_func.amount(),
        total_func,
        share_func,
        book_units,
    )?;
    let step = Decimal::new(1, u32::from(txn_units.get()));
    for i in 0..tax_func.len() {
        if tax_func[i].is_zero() || !tax_txn[i].is_zero() {
            continue;
        }
        let tax_sum: Decimal = tax_txn.iter().copied().sum();
        if discount_txn.amount() - tax_sum <= step {
            tax_func[i] = Decimal::ZERO;
            continue;
        }
        tax_txn[i] = step;
        let taxed = tax_sum + step + taxable_txn.iter().copied().sum::<Decimal>();
        if taxed > discount_txn.amount() {
            if let Some(largest) = taxable_txn.iter_mut().max() {
                *largest -= step;
            }
        }
    }
    let money = |value: Decimal, units: MinorUnits| {
        Money::new(value, units).map_err(|e| invalid("discount_amount", e.to_string()))
    };
    invoice
        .tax_lines
        .iter()
        .enumerate()
        .filter(|(i, _)| !taxable_func[*i].is_zero() || !tax_func[*i].is_zero())
        .map(|(i, t)| {
            Ok(DiscountTax {
                tax_code_id: t.tax_code_id,
                tax_code: t.tax_code.clone(),
                rate: t.tax_rate,
                account_id: t.account_id,
                tariff_code: t.tariff_code.clone(),
                taxable_txn: money(taxable_txn[i], txn_units)?,
                tax_txn: money(tax_txn[i], txn_units)?,
                taxable_func: money(taxable_func[i], book_units)?,
                tax_func: money(tax_func[i], book_units)?,
            })
        })
        .collect()
}
