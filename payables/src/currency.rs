//! Multi-currency validation, Core Currency lookups, and Ledger spot-rate
//! resolution for Payables documents, payments, batches, and opening imports.
//!
//! Currency metadata and decimal places always come from Core Currency
//! (`core/currency`). Default spot rates come from Finance Ledger's company
//! exchange rates (`Ledger::lookup_exchange_rate_on`).
use crate::{invalid, PayablesError, Result};
use bilibi_agent_api::OperationClient;
use bilibi_currency::{Currencies, Unusable};
use bilibi_database::MutationTransaction;
use bilibi_finance_ledger::{Book, Ledger, LedgerError, MinorUnits, Money, EXCHANGE_RATE_PLACES};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;

/// Default rate type code used when resolving a foreign-currency document or
/// payment without an explicit `exchange_rate`.
pub(crate) const SPOT_RATE_TYPE: &str = "spot";

/// Resolved transaction currency and its decimal precision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CurrencySpec {
    pub code: String,
    pub minor_units: MinorUnits,
    pub is_foreign: bool,
}

/// Validates and normalizes a 3-letter ISO currency code shape.
pub(crate) fn valid_currency_shape(raw: &str, field: &'static str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.len() != 3 || !trimmed.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(invalid(field, "must be a 3-letter currency code"));
    }
    Ok(trimmed.to_ascii_uppercase())
}

/// Validates a positive exchange rate fitting `numeric(30, 12)`.
pub(crate) fn validate_rate_value(rate: Decimal, field: &'static str) -> Result<Decimal> {
    if rate <= Decimal::ZERO {
        return Err(invalid(field, "must be greater than 0"));
    }
    let normalized = rate.normalize();
    if normalized.scale() > EXCHANGE_RATE_PLACES {
        return Err(invalid(
            field,
            format!("has more than {EXCHANGE_RATE_PLACES} decimal places"),
        ));
    }
    let limit = Decimal::from(10_i64.pow(18));
    if normalized >= limit {
        return Err(invalid(field, "must be less than 1E+18"));
    }
    Ok(normalized)
}

/// Parses a decimal string exchange rate (accepting thousands commas).
pub(crate) fn parse_rate_text(text: &str, field: &'static str) -> Result<Decimal> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(invalid(field, "can't be blank"));
    }
    let plain = Money::ungrouped(trimmed)
        .ok_or_else(|| invalid(field, "must be a positive number, like 4.50"))?;
    let value = Decimal::from_str_exact(&plain)
        .map_err(|_| invalid(field, "must be a positive number, like 4.50"))?;
    validate_rate_value(value, field)
}

/// Checks whether Core Currency's ISO 4217 catalog is installed.
async fn catalog_installed(c: &dyn OperationClient) -> bilibi_database::Result<bool> {
    Ok(c.query_opt("SELECT 1 FROM currencies LIMIT 1", &[])
        .await?
        .is_some())
}

/// Resolves a currency code against the book and Core Currency (active codes
/// only for new records). When `raw_code` is omitted or blank, defaults to the
/// company's book currency.
pub(crate) async fn resolve_currency_on(
    c: &dyn OperationClient,
    book: &Book,
    raw_code: Option<&str>,
    field: &'static str,
) -> Result<CurrencySpec> {
    let Some(raw) = raw_code.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(CurrencySpec {
            code: book.currency_code.clone(),
            minor_units: book.minor_units,
            is_foreign: false,
        });
    };
    let code = valid_currency_shape(raw, field)?;
    if code == book.currency_code {
        return Ok(CurrencySpec {
            code,
            minor_units: book.minor_units,
            is_foreign: false,
        });
    }
    if !catalog_installed(c).await? {
        return Ok(CurrencySpec {
            code,
            minor_units: MinorUnits::new(i64::from(MinorUnits::MAX)).unwrap(),
            is_foreign: true,
        });
    }
    let row = c
        .query_opt(
            "SELECT minor_units, withdrawn FROM currencies WHERE code = $1",
            &[&code],
        )
        .await?;
    let Some(row) = row else {
        return Err(invalid(field, Unusable::Unknown.message()));
    };
    let withdrawn: bool = row.get(1);
    if withdrawn {
        return Err(invalid(field, Unusable::Withdrawn.message()));
    }
    let units_i16: i16 = row.get(0);
    let minor_units = MinorUnits::new(i64::from(units_i16))
        .unwrap_or_else(|| MinorUnits::new(i64::from(MinorUnits::MAX)).unwrap());
    Ok(CurrencySpec {
        code,
        minor_units,
        is_foreign: true,
    })
}

/// Returns the decimal places for a stored currency code (including withdrawn
/// codes), using the book's precision when the code matches the book currency.
pub(crate) async fn minor_units_for(
    c: &dyn OperationClient,
    book: &Book,
    code: &str,
) -> bilibi_database::Result<MinorUnits> {
    if code == book.currency_code {
        return Ok(book.minor_units);
    }
    if let Some(row) = c
        .query_opt(
            "SELECT minor_units FROM currencies WHERE code = $1",
            &[&code],
        )
        .await?
    {
        let units_i16: i16 = row.get(0);
        if let Some(units) = MinorUnits::new(i64::from(units_i16)) {
            return Ok(units);
        }
    }
    Ok(MinorUnits::new(i64::from(MinorUnits::MAX)).unwrap())
}

/// Same as [`minor_units_for`] for callers holding a `tokio_postgres::GenericClient`.
pub(crate) async fn minor_units_for_client(
    c: &(impl tokio_postgres::GenericClient + Sync),
    book: &Book,
    code: &str,
) -> bilibi_database::Result<MinorUnits> {
    if code == book.currency_code {
        return Ok(book.minor_units);
    }
    if let Some(row) = c
        .query_opt(
            "SELECT minor_units FROM currencies WHERE code = $1",
            &[&code],
        )
        .await?
    {
        let units_i16: i16 = row.get(0);
        if let Some(units) = MinorUnits::new(i64::from(units_i16)) {
            return Ok(units);
        }
    }
    Ok(MinorUnits::new(i64::from(MinorUnits::MAX)).unwrap())
}

/// Marks a foreign currency as used in Core Currency inside the active write
/// transaction. Book currency is already marked when the book opened.
pub(crate) async fn mark_used_on(
    currencies: &Currencies,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    book_currency: &str,
    code: &str,
    field: &'static str,
) -> Result<()> {
    if code == book_currency {
        return Ok(());
    }
    if !catalog_installed(tx.sql()).await? {
        return Ok(());
    }
    if let Err(unusable) = currencies.check(tx, scope, code).await? {
        return Err(invalid(field, unusable.message()));
    }
    Ok(())
}

/// Resolves the exchange rate for a document or payment (`1 currency = rate
/// book_currency`). Book currency strictly requires rate `1`; foreign currency
/// accepts an explicit positive rate or falls back to Ledger's effective
/// `spot` exchange rate on or before `as_of`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_exchange_rate_on(
    ledger: &Ledger,
    c: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    book: &Book,
    currency: &CurrencySpec,
    explicit_rate: Option<Decimal>,
    as_of: Date,
) -> Result<Decimal> {
    if !currency.is_foreign {
        return match explicit_rate {
            None => Ok(Decimal::ONE),
            Some(rate) => {
                let valid = validate_rate_value(rate, "exchange_rate")?;
                if valid != Decimal::ONE {
                    return Err(invalid(
                        "exchange_rate",
                        "must be 1 when the currency matches the book currency",
                    ));
                }
                Ok(Decimal::ONE)
            }
        };
    }
    if let Some(rate) = explicit_rate {
        return validate_rate_value(rate, "exchange_rate");
    }
    match ledger
        .lookup_exchange_rate_on(
            c,
            scope,
            company_id,
            &currency.code,
            &book.currency_code,
            SPOT_RATE_TYPE,
            as_of,
            None,
        )
        .await
    {
        Ok(found) => validate_rate_value(found.rate, "exchange_rate"),
        Err(LedgerError::ExchangeRateNotFound | LedgerError::ExchangeRateTypeNotFound) => {
            Err(invalid(
                "exchange_rate",
                format!(
                    "no {SPOT_RATE_TYPE} exchange rate from {} to {} on or before {as_of}; enter an exchange rate or record a spot rate in Exchange rates",
                    currency.code, book.currency_code
                ),
            ))
        }
        Err(other) => Err(PayablesError::Ledger(other)),
    }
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

/// Formats a decimal exchange rate cleanly without trailing zeroes.
pub(crate) fn as_decimal_text<S: serde::Serializer>(
    value: &Decimal,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_str(&value.normalize())
}
