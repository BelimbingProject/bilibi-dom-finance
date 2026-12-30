//! Multi-currency journal entry builders and realized FX gain/loss calculation
//! for Payables bills, debit notes, supplier payments, and opening credit
//! settlements.
//!
//! Every foreign-currency line satisfies Ledger's strict conversion invariant
//! (`functional == Money::convert(txn_amount, exchange_rate, book.minor_units)`).
//! Any 1-minor-unit rounding residual across multi-line documents or final
//! partial settlements is posted as a pure book-currency line so functional
//! debits always equal functional credits and AP control clears to exact 0.00.
use crate::{currency, invalid, settings::account, Document, PayablesError, Result, Settings};
use bilibi_finance_ledger::{
    Account, AccountType, MinorUnits, Money, NewEntry, NewLine, PostOptions,
};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

/// Builds balanced ledger lines for a bill or debit note (book or foreign
/// currency), keeping exact functional-currency equality with AP control.
pub(crate) fn document_entry_lines(
    d: &Document,
    payable_account_id: i64,
    book_units: MinorUnits,
) -> Result<Vec<NewLine>> {
    let is_bill = d.document_type == "bill";
    let is_foreign = d.currency_code != d.book_currency_code;

    if !is_foreign {
        let side = |id, amount| {
            if is_bill {
                NewLine::debit(id, amount)
            } else {
                NewLine::credit(id, amount)
            }
        };
        let mut lines: Vec<NewLine> = d
            .lines
            .iter()
            .map(|l| {
                side(l.account_id, l.amount)
                    .described(&l.description)
                    .tagged(l.dimensions.iter().copied())
            })
            .collect();
        lines.extend(
            d.tax_lines
                .iter()
                .filter(|t| !t.tax_amount.is_zero())
                .map(|t| side(t.account_id, t.tax_amount).described(&t.tax_code)),
        );
        lines.push(if is_bill {
            NewLine::credit(payable_account_id, d.total)
        } else {
            NewLine::debit(payable_account_id, d.total)
        });
        return Ok(lines);
    }

    let rate = d.exchange_rate;
    let ccy = &d.currency_code;
    let foreign_side = |acct_id: i64, txn: Decimal, func: Money| {
        if is_bill {
            NewLine::foreign_debit(acct_id, ccy, rate, txn, func)
        } else {
            NewLine::foreign_credit(acct_id, ccy, rate, txn, func)
        }
    };

    let mut lines = Vec::with_capacity(d.lines.len() + d.tax_lines.len() + 2);
    let mut sum_side = Money::ZERO;
    let mut largest_expense: Option<(Money, i64, Vec<bilibi_finance_ledger::LineDimensionTag>)> =
        None;

    for l in &d.lines {
        let func = currency::convert_to_functional(l.amount.amount(), rate, book_units, "amount")?;
        if !func.is_positive() {
            return Err(invalid(
                "amount",
                "converts to zero in the book currency at this exchange rate",
            ));
        }
        sum_side = sum_side + func;
        if largest_expense
            .as_ref()
            .is_none_or(|(max, _, _)| func > *max)
        {
            largest_expense = Some((func, l.account_id, l.dimensions.clone()));
        }
        lines.push(
            foreign_side(l.account_id, l.amount.amount(), func)
                .described(&l.description)
                .tagged(l.dimensions.iter().copied()),
        );
    }

    for t in &d.tax_lines {
        if t.tax_amount.is_zero() {
            continue;
        }
        let func =
            currency::convert_to_functional(t.tax_amount.amount(), rate, book_units, "tax_lines")?;
        if func.is_zero() {
            continue;
        }
        sum_side = sum_side + func;
        lines.push(foreign_side(t.account_id, t.tax_amount.amount(), func).described(&t.tax_code));
    }

    let ap_func = currency::convert_to_functional(d.total.amount(), rate, book_units, "total")?;
    if !ap_func.is_positive() {
        return Err(invalid(
            "total",
            "converts to zero in the book currency at this exchange rate",
        ));
    }

    // Absorb any minor-unit rounding residual between sum(line conversions)
    // and the carrying amount with one book-currency line on the largest
    // expense account so every foreign line matches Money::convert exactly.
    let diff = d.functional_total - sum_side;
    if !diff.is_zero() {
        let (adj_account, adj_tags) = largest_expense
            .map(|(_, id, tags)| (id, tags))
            .ok_or(PayablesError::InvalidOption)?;
        let adj_amount = diff.abs();
        let add_to_expense_side = diff.is_positive();
        let adj_line = if is_bill == add_to_expense_side {
            NewLine::debit(adj_account, adj_amount)
        } else {
            NewLine::credit(adj_account, adj_amount)
        };
        lines.push(
            adj_line
                .described("Currency conversion rounding")
                .tagged(adj_tags),
        );
    }

    lines.push(if is_bill {
        NewLine::foreign_credit(payable_account_id, ccy, rate, d.total.amount(), ap_func)
    } else {
        NewLine::foreign_debit(payable_account_id, ccy, rate, d.total.amount(), ap_func)
    });

    // Keep the foreign line at the bill rate and clear the exact book
    // balance with a book-only line, as for the expense side above.
    let adjustment = d.functional_total - ap_func;
    if !is_bill && !adjustment.is_zero() {
        let line = if adjustment.is_positive() {
            NewLine::debit(payable_account_id, adjustment)
        } else {
            NewLine::credit(payable_account_id, adjustment.abs())
        };
        lines.push(line.described("Currency conversion rounding"));
    }

    Ok(lines)
}

/// Computed per-allocation booking, settlement, and realized FX figures for a
/// supplier payment.
#[derive(Clone, Debug)]
pub(crate) struct PlannedAllocation {
    pub document_id: i64,
    pub document_number: Option<i64>,
    pub payable_account_id: i64,
    pub bill_exchange_rate: Decimal,
    pub txn_amount: Money,
    /// Converted booking amount (`Money::convert(txn_amount, bill_rate)`).
    pub converted_booking: Money,
    /// Exact functional carrying value relieved from AP control (equals
    /// `converted_booking + ap_rounding_adjustment`).
    pub functional_booking_amount: Money,
    /// Residual AP rounding adjustment on settlement (usually 0).
    pub ap_rounding_adjustment: Money,
    /// Share of the payment's functional cash outflow.
    pub functional_settlement_amount: Money,
    /// `functional_booking_amount - functional_settlement_amount`.
    /// Positive = realized FX gain; negative = realized FX loss.
    pub realized_fx_gain_loss: Money,
}

/// Complete multi-currency settlement plan for a payment request or payment.
#[derive(Clone, Debug)]
pub(crate) struct PaymentPlan {
    pub currency_code: String,
    pub book_currency_code: String,
    pub exchange_rate: Decimal,
    pub total_txn: Money,
    pub total_functional: Money,
    pub total_realized_fx: Money,
    pub total_fx_gain: Money,
    pub total_fx_loss: Money,
    pub fx_gain_account_id: Option<i64>,
    pub fx_loss_account_id: Option<i64>,
    pub allocations: Vec<PlannedAllocation>,
}

/// Computes booking relief, settlement share, realized FX gain/loss, and
/// verifies required FX posting accounts when gain or loss is non-zero.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_payment(
    currency_code: &str,
    book_currency_code: &str,
    book_units: MinorUnits,
    payment_rate: Decimal,
    total_txn: Money,
    items: &[(Document, Money, Money, Money)], // (bill, alloc_txn, txn_remaining, func_remaining)
    settings: Option<&Settings>,
    accounts: &[Account],
) -> Result<PaymentPlan> {
    let is_foreign = currency_code != book_currency_code;
    let total_functional = if is_foreign {
        let converted = currency::convert_to_functional(
            total_txn.amount(),
            payment_rate,
            book_units,
            "amount",
        )?;
        if !converted.is_positive() {
            return Err(invalid(
                "amount",
                "converts to zero in the book currency at this exchange rate",
            ));
        }
        converted
    } else {
        total_txn
    };

    let mut allocations = Vec::with_capacity(items.len());
    let mut settled_so_far = Money::ZERO;
    let last_idx = items.len().saturating_sub(1);

    for (idx, (bill, alloc_txn, txn_remaining, func_remaining)) in items.iter().enumerate() {
        let payable_account_id = bill
            .payable_account_id
            .ok_or(PayablesError::NotPostedBill)?;
        if !is_foreign {
            allocations.push(PlannedAllocation {
                document_id: bill.id,
                document_number: bill.document_number,
                payable_account_id,
                bill_exchange_rate: Decimal::ONE,
                txn_amount: *alloc_txn,
                converted_booking: *alloc_txn,
                functional_booking_amount: *alloc_txn,
                ap_rounding_adjustment: Money::ZERO,
                functional_settlement_amount: *alloc_txn,
                realized_fx_gain_loss: Money::ZERO,
            });
            continue;
        }

        let converted_booking = currency::convert_to_functional(
            alloc_txn.amount(),
            bill.exchange_rate,
            book_units,
            "amount",
        )?;
        if !converted_booking.is_positive() {
            return Err(invalid(
                "amount",
                "converts to zero in the book currency at the bill's exchange rate",
            ));
        }

        let functional_booking_amount = currency::cleared_functional(
            *alloc_txn,
            *txn_remaining,
            *func_remaining,
            bill.exchange_rate,
            book_units,
            "amount",
        )?;
        let ap_rounding_adjustment = functional_booking_amount - converted_booking;

        let functional_settlement_amount = if idx == last_idx {
            let rem = total_functional - settled_so_far;
            if !rem.is_positive() {
                return Err(invalid(
                    "amount",
                    "settlement functional amount must be positive",
                ));
            }
            rem
        } else {
            let share = currency::convert_to_functional(
                alloc_txn.amount(),
                payment_rate,
                book_units,
                "amount",
            )?;
            if !share.is_positive() {
                return Err(invalid(
                    "amount",
                    "converts to zero in the book currency at this exchange rate",
                ));
            }
            settled_so_far = settled_so_far + share;
            share
        };

        let realized_fx_gain_loss = functional_booking_amount - functional_settlement_amount;
        allocations.push(PlannedAllocation {
            document_id: bill.id,
            document_number: bill.document_number,
            payable_account_id,
            bill_exchange_rate: bill.exchange_rate,
            txn_amount: *alloc_txn,
            converted_booking,
            functional_booking_amount,
            ap_rounding_adjustment,
            functional_settlement_amount,
            realized_fx_gain_loss,
        });
    }

    let mut total_fx_gain = Money::ZERO;
    let mut total_fx_loss = Money::ZERO;
    let mut total_realized_fx = Money::ZERO;
    for a in &allocations {
        total_realized_fx = total_realized_fx + a.realized_fx_gain_loss;
        if a.realized_fx_gain_loss.is_positive() {
            total_fx_gain = total_fx_gain + a.realized_fx_gain_loss;
        } else if a.realized_fx_gain_loss < Money::ZERO {
            total_fx_loss = total_fx_loss + a.realized_fx_gain_loss.abs();
        }
    }

    let fx_gain_account_id = if total_fx_gain.is_positive() {
        let id = settings
            .and_then(|s| s.realized_fx_gain_account_id)
            .ok_or_else(|| {
                invalid(
                    "realized_fx_gain_account_id",
                    "Set the realized FX gain account in Payables settings before settling foreign-currency bills with a gain.",
                )
            })?;
        account(
            accounts,
            id,
            "realized_fx_gain_account_id",
            &[AccountType::Income, AccountType::Expense],
        )?;
        Some(id)
    } else {
        None
    };

    let fx_loss_account_id = if total_fx_loss.is_positive() {
        let id = settings
            .and_then(|s| s.realized_fx_loss_account_id)
            .ok_or_else(|| {
                invalid(
                    "realized_fx_loss_account_id",
                    "Set the realized FX loss account in Payables settings before settling foreign-currency bills with a loss.",
                )
            })?;
        account(
            accounts,
            id,
            "realized_fx_loss_account_id",
            &[AccountType::Income, AccountType::Expense],
        )?;
        Some(id)
    } else {
        None
    };

    Ok(PaymentPlan {
        currency_code: currency_code.to_owned(),
        book_currency_code: book_currency_code.to_owned(),
        exchange_rate: payment_rate,
        total_txn,
        total_functional,
        total_realized_fx,
        total_fx_gain,
        total_fx_loss,
        fx_gain_account_id,
        fx_loss_account_id,
        allocations,
    })
}

/// Builds the balanced [`NewEntry`] and [`PostOptions`] for a supplier payment.
pub(crate) fn payment_entry(
    payment_date: jiff::civil::Date,
    paid_from_account_id: i64,
    party_name: &str,
    reference: Option<String>,
    description: Option<String>,
    plan: &PaymentPlan,
) -> (NewEntry, PostOptions) {
    let is_foreign = plan.currency_code != plan.book_currency_code;
    let mut settlement_accounts = Vec::new();
    let mut lines = Vec::new();

    if !is_foreign {
        let mut groups: BTreeMap<i64, Money> = BTreeMap::new();
        for a in &plan.allocations {
            let entry = groups.entry(a.payable_account_id).or_insert(Money::ZERO);
            *entry = *entry + a.txn_amount;
        }
        for (acct, amt) in &groups {
            settlement_accounts.push(*acct);
            lines.push(NewLine::debit(*acct, *amt).described(party_name));
        }
        lines.push(NewLine::credit(paid_from_account_id, plan.total_txn).described(party_name));
    } else {
        let ccy = &plan.currency_code;
        for a in &plan.allocations {
            if !settlement_accounts.contains(&a.payable_account_id) {
                settlement_accounts.push(a.payable_account_id);
            }
            let desc = match a.document_number {
                Some(num) => format!("{party_name} · Bill #{num}"),
                None => party_name.to_owned(),
            };
            lines.push(
                NewLine::foreign_debit(
                    a.payable_account_id,
                    ccy,
                    a.bill_exchange_rate,
                    a.txn_amount.amount(),
                    a.converted_booking,
                )
                .described(desc),
            );
            if !a.ap_rounding_adjustment.is_zero() {
                let adj = a.ap_rounding_adjustment.abs();
                let adj_line = if a.ap_rounding_adjustment.is_positive() {
                    NewLine::debit(a.payable_account_id, adj)
                } else {
                    NewLine::credit(a.payable_account_id, adj)
                };
                lines.push(adj_line.described("Currency conversion rounding"));
            }
        }
        lines.push(
            NewLine::foreign_credit(
                paid_from_account_id,
                ccy,
                plan.exchange_rate,
                plan.total_txn.amount(),
                plan.total_functional,
            )
            .described(party_name),
        );

        let same_fx_account =
            plan.fx_gain_account_id.is_some() && plan.fx_gain_account_id == plan.fx_loss_account_id;
        if same_fx_account && plan.total_fx_gain.is_positive() && plan.total_fx_loss.is_positive() {
            let acct = plan.fx_gain_account_id.expect("checked Some");
            if plan.total_realized_fx.is_positive() {
                lines.push(
                    NewLine::credit(acct, plan.total_realized_fx)
                        .described("Realized foreign exchange gain"),
                );
            } else if plan.total_realized_fx < Money::ZERO {
                lines.push(
                    NewLine::debit(acct, plan.total_realized_fx.abs())
                        .described("Realized foreign exchange loss"),
                );
            }
        } else {
            if let Some(gain_acct) = plan.fx_gain_account_id {
                lines.push(
                    NewLine::credit(gain_acct, plan.total_fx_gain)
                        .described("Realized foreign exchange gain"),
                );
            }
            if let Some(loss_acct) = plan.fx_loss_account_id {
                lines.push(
                    NewLine::debit(loss_acct, plan.total_fx_loss)
                        .described("Realized foreign exchange loss"),
                );
            }
        }
    }

    (
        NewEntry {
            entry_date: payment_date,
            description: description.unwrap_or_else(|| {
                format!("Payment to {party_name}")
                    .chars()
                    .take(500)
                    .collect()
            }),
            reference,
            lines,
        },
        PostOptions {
            owner: None,
            settlement_account_ids: settlement_accounts,
            allow_withdrawn_currencies: true,
            copied: false,
        },
    )
}

/// Builds balanced foreign-currency settlement lines for an opening credit
/// application or supplier refund, adding rounding adjustments and realized FX
/// gain/loss lines when needed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn credit_settlement_lines(
    debit_account: i64,
    debit_rate: Decimal,
    debit_functional: Money,
    credit_account: i64,
    credit_rate: Decimal,
    credit_functional: Money,
    currency_code: &str,
    txn_amount: Money,
    book_units: MinorUnits,
    realized_fx: Money,
    settings: Option<&Settings>,
    accounts: &[Account],
) -> Result<Vec<NewLine>> {
    let debit_conv =
        currency::convert_to_functional(txn_amount.amount(), debit_rate, book_units, "amount")?;
    let credit_conv =
        currency::convert_to_functional(txn_amount.amount(), credit_rate, book_units, "amount")?;
    let mut lines = vec![NewLine::foreign_debit(
        debit_account,
        currency_code,
        debit_rate,
        txn_amount.amount(),
        debit_conv,
    )];
    let debit_adj = debit_functional - debit_conv;
    if debit_adj.is_positive() {
        lines.push(
            NewLine::debit(debit_account, debit_adj).described("Currency conversion rounding"),
        );
    } else if debit_adj < Money::ZERO {
        lines.push(
            NewLine::credit(debit_account, debit_adj.abs())
                .described("Currency conversion rounding"),
        );
    }
    lines.push(NewLine::foreign_credit(
        credit_account,
        currency_code,
        credit_rate,
        txn_amount.amount(),
        credit_conv,
    ));
    let credit_adj = credit_functional - credit_conv;
    if credit_adj.is_positive() {
        lines.push(
            NewLine::credit(credit_account, credit_adj).described("Currency conversion rounding"),
        );
    } else if credit_adj < Money::ZERO {
        lines.push(
            NewLine::debit(credit_account, credit_adj.abs())
                .described("Currency conversion rounding"),
        );
    }
    if realized_fx.is_positive() {
        let gain_acct = settings
            .and_then(|s| s.realized_fx_gain_account_id)
            .ok_or_else(|| {
                invalid(
                    "realized_fx_gain_account_id",
                    "Set the realized FX gain account in Payables settings before settling foreign-currency credits with a gain.",
                )
            })?;
        account(
            accounts,
            gain_acct,
            "realized_fx_gain_account_id",
            &[AccountType::Income, AccountType::Expense],
        )?;
        lines.push(
            NewLine::credit(gain_acct, realized_fx).described("Realized foreign exchange gain"),
        );
    } else if realized_fx < Money::ZERO {
        let loss_acct = settings
            .and_then(|s| s.realized_fx_loss_account_id)
            .ok_or_else(|| {
                invalid(
                    "realized_fx_loss_account_id",
                    "Set the realized FX loss account in Payables settings before settling foreign-currency credits with a loss.",
                )
            })?;
        account(
            accounts,
            loss_acct,
            "realized_fx_loss_account_id",
            &[AccountType::Income, AccountType::Expense],
        )?;
        lines.push(
            NewLine::debit(loss_acct, realized_fx.abs())
                .described("Realized foreign exchange loss"),
        );
    }
    Ok(lines)
}
