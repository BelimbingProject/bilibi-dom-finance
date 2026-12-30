//! Multi-currency conversion and the currency and rate refusals Payables shows.
//! Which currency a record takes, its decimal places and its rate are Finance
//! Ledger's answers (`Book::currency_for`, `Book::units_of`,
//! `Ledger::transaction_rate`); decimal places come from Core Currency.
use crate::{invalid, Result};
use bilibi_agent_api::OperationClient;
use bilibi_database::MutationTransaction;
use bilibi_finance_ledger::{Book, Ledger, MinorUnits, Money, TransactionCurrency};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;

/// [`bilibi_finance_ledger::check_rate`], refused on `field`.
pub(crate) fn validate_rate_value(rate: Decimal, field: &'static str) -> Result<Decimal> {
    bilibi_finance_ledger::check_rate(rate).map_err(|e| invalid(field, e.to_string()))
}

/// [`bilibi_finance_ledger::parse_rate`], refused on `field`.
pub(crate) fn parse_rate_text(text: &str, field: &'static str) -> Result<Decimal> {
    bilibi_finance_ledger::parse_rate(text).map_err(|e| invalid(field, e.to_string()))
}

/// [`Book::currency_for`], refused on `field`.
pub(crate) async fn resolve_currency_on(
    c: &dyn OperationClient,
    scope: &Scope,
    book: &Book,
    raw_code: Option<&str>,
    field: &'static str,
) -> Result<TransactionCurrency> {
    book.currency_for(c, scope, raw_code)
        .await?
        .map_err(|message| invalid(field, message))
}

/// [`Ledger::mark_transaction_currency`], refused on `field`.
pub(crate) async fn mark_used_on(
    ledger: &Ledger,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    book_currency: &str,
    code: &str,
    field: &'static str,
) -> Result<()> {
    ledger
        .mark_transaction_currency(tx, scope, book_currency, code)
        .await?
        .map_err(|message| invalid(field, message))
}

/// [`Ledger::transaction_rate`], refused on `exchange_rate`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_exchange_rate_on(
    ledger: &Ledger,
    c: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    book: &Book,
    code: &str,
    explicit_rate: Option<Decimal>,
    as_of: Date,
) -> Result<Decimal> {
    ledger
        .transaction_rate(c, scope, company_id, book, code, explicit_rate, as_of)
        .await?
        .map_err(|message| invalid("exchange_rate", message))
}

/// Converts a transaction-currency amount to functional (book) currency at
/// `exchange_rate`, rounding half-away-from-zero to `book_units`.
pub(crate) fn convert_to_functional(
    txn_amount: Decimal,
    exchange_rate: Decimal,
    book_units: MinorUnits,
    field: &'static str,
) -> Result<Money> {
    Money::convert(txn_amount, exchange_rate, book_units).map_err(|e| invalid(field, e.to_string()))
}

/// Clear the exact carrying amount on payoff. A partial settlement must
/// leave at least one book minor unit for the remaining foreign amount.
pub(crate) fn cleared_functional(
    alloc_txn: Money,
    rem_txn: Money,
    rem_func: Money,
    rate: Decimal,
    book_units: MinorUnits,
    field: &'static str,
) -> Result<Money> {
    if alloc_txn == rem_txn {
        if !rem_func.is_positive() {
            return Err(invalid(
                field,
                "Check the remaining balance in the book currency before settling this amount.",
            ));
        }
        return Ok(rem_func);
    }
    let converted = convert_to_functional(alloc_txn.amount(), rate, book_units, field)?;
    if !converted.is_positive() {
        return Err(invalid(
            field,
            "converts to zero in the book currency at this exchange rate",
        ));
    }
    let step = Decimal::new(1, u32::from(book_units.get()));
    if converted.amount() >= rem_func.amount() {
        let clamped = rem_func.amount() - step;
        if clamped <= Decimal::ZERO {
            return Err(invalid(
                field,
                "Settle the full balance because the remaining amount would round to zero.",
            ));
        }
        return Money::new(clamped, book_units).map_err(|e| invalid(field, e.to_string()));
    }
    Ok(converted)
}
