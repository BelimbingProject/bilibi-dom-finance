//! Multi-currency conversion and the currency and rate refusals Bank
//! Reconciliation shows. Which currency an account takes, its decimal places
//! and its rate are Finance Ledger's answers (`Book::currency_for`,
//! `Book::units_of`, `Ledger::transaction_rate`); decimal places come from
//! Core Currency.
use crate::{FieldError, ReconciliationError, Result};
use bilibi_agent_api::OperationClient;
use bilibi_database::MutationTransaction;
use bilibi_finance_ledger::{Book, Ledger, MinorUnits, Money, TransactionCurrency};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;

fn invalid(field: &'static str, message: impl Into<String>) -> ReconciliationError {
    ReconciliationError::Invalid(vec![FieldError::new(field, message)])
}

/// [`bilibi_finance_ledger::parse_rate`], refused on `field`.
pub(crate) fn parse_rate_text(text: &str, field: &'static str) -> Result<Decimal> {
    bilibi_finance_ledger::parse_rate(text).map_err(|e| invalid(field, e.to_string()))
}

/// [`Book::currency_for`], refused on `field`.
pub(crate) async fn resolve_currency(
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
