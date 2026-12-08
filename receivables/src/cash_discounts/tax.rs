//! The SST share of an allocation's early-payment cash discount: the tax an
//! invoice charged is split over the tax codes of its tax lines in proportion
//! to the discount, so the payment posting can reverse it and the SST return
//! can route it to the box of the original invoice.
use crate::{invalid, Document, Result};
use bilibi_finance_ledger::{MinorUnits, Money};
use rust_decimal::{Decimal, RoundingStrategy};

/// The SST share of one allocation's cash discount, per tax code of the
/// discounted invoice: the tax the invoice charged comes back off its tax
/// account, so the SST return can route it to the box of the original
/// invoice. Amounts are positive magnitudes at each currency's minor units.
pub(crate) struct DiscountTax {
    pub tax_code_id: i64,
    pub tax_code: String,
    pub rate: Decimal,
    pub account_id: i64,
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

/// Splits an allocation's cash discount over the invoice's tax codes in
/// proportion to each tax line, keeping the discount and tax in each
/// currency at its minor units. The returned tax never exceeds the
/// discount, so the discount account keeps the rest.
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
    let mut tax_txn: Vec<Decimal> = invoice
        .tax_lines
        .iter()
        .map(|t| at_units(t.tax_amount.amount() * share_txn, txn_units))
        .collect();
    let mut tax_func: Vec<Decimal> = invoice
        .tax_lines
        .iter()
        .map(|t| at_units(t.functional_tax_amount.amount() * share_func, book_units))
        .collect();
    let exact_tax_txn: Vec<Decimal> = invoice
        .tax_lines
        .iter()
        .map(|t| t.tax_amount.amount() * share_txn)
        .collect();
    let exact_tax_func: Vec<Decimal> = invoice
        .tax_lines
        .iter()
        .map(|t| t.functional_tax_amount.amount() * share_func)
        .collect();
    let target_txn = down_at_units(
        discount_txn.amount() * invoice.tax_total.amount() / total_txn,
        txn_units,
    );
    let target_func = down_at_units(
        discount_func.amount() * invoice.functional_tax_total.amount() / total_func,
        book_units,
    );
    crate::fx::distribute_rounding_residual(
        &mut tax_txn,
        &exact_tax_txn,
        target_txn,
        Decimal::ZERO,
        txn_units,
        "discount_amount",
        "the tax share of the discount converts below zero",
    )?;
    crate::fx::distribute_rounding_residual(
        &mut tax_func,
        &exact_tax_func,
        target_func,
        Decimal::ZERO,
        book_units,
        "discount_amount",
        "the tax share of the discount converts below zero",
    )?;
    let tax_func_total: Decimal = tax_func.iter().copied().sum();
    let taxable_func_target = discount_func.amount() - tax_func_total;
    let mut taxable_func: Vec<Decimal> = invoice
        .tax_lines
        .iter()
        .map(|t| {
            at_units(
                t.functional_taxable_amount.amount() * share_func,
                book_units,
            )
        })
        .collect();
    let exact_taxable_func: Vec<Decimal> = invoice
        .tax_lines
        .iter()
        .map(|t| t.functional_taxable_amount.amount() * share_func)
        .collect();
    crate::fx::distribute_rounding_residual(
        &mut taxable_func,
        &exact_taxable_func,
        taxable_func_target,
        Decimal::ZERO,
        book_units,
        "discount_amount",
        "the taxable share of the discount converts below zero",
    )?;
    invoice
        .tax_lines
        .iter()
        .enumerate()
        .map(|(i, t)| {
            Ok(DiscountTax {
                tax_code_id: t.tax_code_id,
                tax_code: t.tax_code.clone(),
                rate: t.tax_rate,
                account_id: t.account_id,
                tax_txn: Money::new(tax_txn[i], txn_units)
                    .map_err(|e| invalid("discount_amount", e.to_string()))?,
                taxable_func: Money::new(taxable_func[i], book_units)
                    .map_err(|e| invalid("discount_amount", e.to_string()))?,
                tax_func: Money::new(tax_func[i], book_units)
                    .map_err(|e| invalid("discount_amount", e.to_string()))?,
            })
        })
        .collect()
}
