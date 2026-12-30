//! Money in a book's currency (Bilimbi `Decimal` amounts under
//! `Line.changeset/3`'s scale rule): a `rust_decimal` amount held to the
//! book's minor units. The ledger's columns are `numeric(20,4)`, so an amount
//! has at most sixteen digits before the point, and one finer than the book's
//! minor units is refused, never rounded, because PostgreSQL would otherwise
//! round it silently.
use bilibi_currency::Places;
use bilibi_locale::round_money;
use rust_decimal::Decimal;
use serde::{de::Error as _, Deserialize, Deserializer, Serialize};
use std::{
    fmt,
    iter::Sum,
    ops::{Add, Neg, Sub},
};

/// A currency's number of decimal places, 0 to 4 (a book's `minor_units`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct MinorUnits(pub(crate) u8);
impl<'de> Deserialize<'de> for MinorUnits {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let units = i64::deserialize(deserializer)?;
        Self::new(units).ok_or_else(|| D::Error::custom("minor units must be from 0 to 4"))
    }
}
impl MinorUnits {
    pub const MAX: u8 = 4;
    /// `None` outside 0 to 4.
    pub fn new(units: i64) -> Option<Self> {
        (0..=i64::from(Self::MAX))
            .contains(&units)
            .then_some(Self(units as u8))
    }
    pub fn get(self) -> u8 {
        self.0
    }
    /// The Platform's one rounding (ADR 48) at these units: lines, taxes,
    /// splits, parts of a whole and conversions are worked out through it.
    pub const fn places(self) -> Places {
        Places::new(self.0 as u32)
    }
}
impl fmt::Display for MinorUnits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// An amount in the book's currency, within the column's range and no finer
/// than the book's minor units. Sums and differences of amounts are amounts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct Money(Decimal);
impl<'de> Deserialize<'de> for Money {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let amount = <Decimal as Deserialize>::deserialize(deserializer)?;
        Self::new(amount, MinorUnits(MinorUnits::MAX))
            .map_err(|error| D::Error::custom(error.to_string()))
    }
}

/// Why a submitted amount is not money of this book, in the words a form
/// shows beside the field.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MoneyError {
    #[error("must be a number, like 1,250.00")]
    Unparsable,
    #[error("has more than {0} decimal places")]
    TooFine(MinorUnits),
    #[error("must be less than 1E+16")]
    TooLarge,
}

impl Money {
    pub const ZERO: Money = Money(Decimal::ZERO);
    /// Sixteen digits before the point: the column is `numeric(20,4)`.
    const LIMIT: Decimal = Decimal::from_parts(0x6FC1_0000, 0x0023_86F2, 0, false, 0);

    /// An amount of this book: refused when its magnitude reaches 1E+16 or
    /// it carries more decimal places than the book's minor units.
    pub fn new(amount: Decimal, units: MinorUnits) -> Result<Self, MoneyError> {
        if amount.abs() >= Self::LIMIT {
            return Err(MoneyError::TooLarge);
        }
        if amount.round_dp(u32::from(units.get())) != amount {
            return Err(MoneyError::TooFine(units));
        }
        Ok(Self(amount.normalize()))
    }
    /// An amount read back from a `numeric(20,4)` column, which only stores
    /// what [`Money::new`] accepted or a sum of such amounts.
    pub(crate) fn stored(amount: Decimal) -> Self {
        Self(amount.normalize())
    }
    /// Converts a transaction-currency amount into the book's currency at
    /// `exchange_rate` (`1 transaction = exchange_rate book`), rounding
    /// half-away-from-zero to `units`.
    pub fn convert(
        transaction_amount: Decimal,
        exchange_rate: Decimal,
        units: MinorUnits,
    ) -> Result<Self, MoneyError> {
        let product = transaction_amount
            .checked_mul(exchange_rate)
            .ok_or(MoneyError::TooLarge)?;
        Self::new(round_money(product, u32::from(units.get())), units)
    }
    /// An amount as a person types or pastes it: decimal notation (`"12.50"`,
    /// `"-3"`), with or without thousands commas (`"1,250.00"`, the way
    /// [`Money::display`] writes it).
    pub fn parse(text: &str, units: MinorUnits) -> Result<Self, MoneyError> {
        let plain = Self::ungrouped(text).ok_or(MoneyError::Unparsable)?;
        let amount = Decimal::from_str_exact(&plain).map_err(|_| MoneyError::Unparsable)?;
        Self::new(amount, units)
    }
    /// A typed figure without its thousands commas (`"1,250.00"` is
    /// `"1250.00"`), for a parser of a module's own (a quantity, a unit price).
    /// `None` when a comma is anything but a thousands separator (`"1,25"`,
    /// `"12,3456"`, `"1.5,000"`): a decimal comma is refused, never read as a
    /// larger number.
    pub fn ungrouped(text: &str) -> Option<String> {
        let text = text.trim();
        if !text.contains(',') {
            return Some(text.to_owned());
        }
        let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
        let sign = &text[..text.len() - digits.len()];
        let (whole, rest) = match digits.find('.') {
            Some(at) => digits.split_at(at),
            None => (digits, ""),
        };
        let mut groups = whole.split(',');
        let first = groups.next()?;
        let numeric = |group: &str| group.bytes().all(|b| b.is_ascii_digit());
        if first.is_empty() || first.len() > 3 || !numeric(first) || rest.contains(',') {
            return None;
        }
        let mut plain = format!("{sign}{first}");
        for group in groups {
            if group.len() != 3 || !numeric(group) {
                return None;
            }
            plain.push_str(group);
        }
        plain.push_str(rest);
        Some(plain)
    }
    /// A page amount with thousands separators and the book's decimal places.
    /// `shown` remains plain decimal notation for editable values and contracts.
    /// Without book access, retain the stored precision with at least two places.
    pub fn display(self, units: impl Into<Option<MinorUnits>>) -> String {
        Self::display_decimal(self.0, units)
    }
    /// [`Money::display`] for a figure that is not an amount of the book, a
    /// unit price or a report total read back as a bare decimal.
    pub fn display_decimal(value: Decimal, units: impl Into<Option<MinorUnits>>) -> String {
        let places = match units.into() {
            Some(units) => u32::from(units.get()),
            None => value.normalize().scale().max(2),
        };
        bilibi_locale::money(value, places)
    }
    pub fn amount(self) -> Decimal {
        self.0
    }
    pub fn is_zero(self) -> bool {
        self.0.is_zero()
    }
    pub fn is_positive(self) -> bool {
        self.0.is_sign_positive() && !self.0.is_zero()
    }
    pub fn abs(self) -> Self {
        Self(self.0.abs())
    }
    /// The amount written with exactly the book's minor units (`12.50` in a
    /// two-place currency), as a page or a refusal shows it.
    pub fn shown(self, units: MinorUnits) -> String {
        let mut amount = self.0;
        amount.rescale(u32::from(units.get()));
        amount.to_string()
    }
}
impl Add for Money {
    type Output = Money;
    fn add(self, other: Money) -> Money {
        Money(self.0 + other.0)
    }
}
impl Sub for Money {
    type Output = Money;
    fn sub(self, other: Money) -> Money {
        Money(self.0 - other.0)
    }
}
impl Neg for Money {
    type Output = Money;
    fn neg(self) -> Money {
        Money(-self.0)
    }
}
impl Sum for Money {
    fn sum<I: Iterator<Item = Money>>(iter: I) -> Money {
        iter.fold(Money::ZERO, Add::add)
    }
}
impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const YEN: MinorUnits = MinorUnits(0);
    const CENTS: MinorUnits = MinorUnits(2);

    fn amount(text: &str) -> Decimal {
        text.parse().unwrap()
    }

    #[test]
    fn an_amount_finer_than_the_book_is_refused_not_rounded() {
        assert!(Money::new(amount("1.500"), CENTS).is_ok());
        assert_eq!(
            Money::new(amount("1.505"), CENTS),
            Err(MoneyError::TooFine(CENTS))
        );
        assert_eq!(Money::parse("1.5", YEN), Err(MoneyError::TooFine(YEN)));
        assert!(Money::new(amount("9999999999999999.99"), CENTS).is_ok());
        assert_eq!(
            Money::new(amount("-10000000000000000"), CENTS),
            Err(MoneyError::TooLarge)
        );
    }

    #[test]
    fn a_decimal_comma_is_refused_never_read_as_a_larger_amount() {
        assert_eq!(
            Money::parse("-1,250.00", CENTS),
            Money::new(amount("-1250"), CENTS)
        );
        for typed in ["1,25", "12,3456", "1.250,00", ",500", "1,,000"] {
            assert_eq!(Money::parse(typed, CENTS), Err(MoneyError::Unparsable));
        }
    }

    #[test]
    fn a_conversion_rounds_half_away_from_zero_to_the_book() {
        for (foreign, rate, units, book) in [
            ("1.00", "4.725", CENTS, "4.73"),
            ("-1.00", "4.725", CENTS, "-4.73"),
            ("1.00", "4.7249", CENTS, "4.72"),
            ("3.00", "150.5", YEN, "452"),
        ] {
            let converted = Money::convert(amount(foreign), amount(rate), units).unwrap();
            assert_eq!(converted.amount(), amount(book));
        }
    }
}
