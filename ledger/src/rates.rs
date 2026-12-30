//! An exchange rate, typed or stored, checked the same way everywhere in
//! Finance.
use crate::EXCHANGE_RATE_PLACES;
use rust_decimal::Decimal;

/// The rate type a foreign-currency record takes its rate from when none is
/// given.
pub const SPOT_RATE_TYPE: &str = "spot";

/// Rates stay below 1E+12 so downstream multi-currency products cannot
/// overflow.
const CEILING: i64 = 1_000_000_000_000;

/// Why a figure is not an exchange rate, in the words a form shows beside the
/// field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RateError {
    #[error("can't be blank")]
    Blank,
    #[error("must be a positive number, like 4.4250")]
    Unparsable,
    #[error("must be greater than 0")]
    NotPositive,
    #[error("has more than {EXCHANGE_RATE_PLACES} decimal places")]
    TooFine,
    #[error("must be less than 1E+12")]
    TooLarge,
}

/// A positive rate below 1E+12 with at most twelve decimals, as
/// `numeric(30, 12)` holds it, without trailing zeros.
pub fn check_rate(rate: Decimal) -> Result<Decimal, RateError> {
    if rate <= Decimal::ZERO {
        return Err(RateError::NotPositive);
    }
    if rate.round_dp(EXCHANGE_RATE_PLACES) != rate {
        return Err(RateError::TooFine);
    }
    if rate >= Decimal::from(CEILING) {
        return Err(RateError::TooLarge);
    }
    Ok(rate.normalize())
}

/// The figure in a typed rate, thousands commas allowed, not yet checked.
pub(crate) fn read_rate(text: &str) -> Result<Decimal, RateError> {
    if text.trim().is_empty() {
        return Err(RateError::Blank);
    }
    let plain = bilibi_locale::ungrouped(text).ok_or(RateError::Unparsable)?;
    Decimal::from_str_exact(&plain).map_err(|_| RateError::Unparsable)
}

/// A rate as a person types it: read, then held to [`check_rate`].
pub fn parse_rate(text: &str) -> Result<Decimal, RateError> {
    check_rate(read_rate(text)?)
}

/// Writes a rate without trailing zeros.
pub fn as_decimal_text<S: serde::Serializer>(
    value: &Decimal,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&value.normalize())
}
