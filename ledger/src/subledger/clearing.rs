//! The book-currency amount a settlement takes off a foreign document.
use crate::{MinorUnits, Money, MoneyError};
use rust_decimal::Decimal;

/// Why no amount can be cleared; each module says it in its own words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Uncleared {
    /// The whole document is settled, but it carries nothing in the book.
    NothingCarried,
    ConvertsToZero,
    /// A part settlement would leave nothing for the rest of the document.
    LeavesNothing,
    Amount(MoneyError),
}

/// Settling the whole `remaining` amount clears exactly what the document
/// still carries, so it ends at zero in both currencies. A part settlement
/// clears its amount at the document's own `rate`, and leaves at least one
/// book minor unit for the amount still owed.
pub fn cleared(
    settled: Money,
    remaining: Decimal,
    carried: Decimal,
    rate: Decimal,
    book_units: MinorUnits,
) -> Result<Money, Uncleared> {
    if settled.amount() == remaining {
        let cleared = Money::new(carried, book_units).map_err(Uncleared::Amount)?;
        return if cleared.is_positive() {
            Ok(cleared)
        } else {
            Err(Uncleared::NothingCarried)
        };
    }
    let converted =
        Money::convert(settled.amount(), rate, book_units).map_err(Uncleared::Amount)?;
    if !converted.is_positive() {
        return Err(Uncleared::ConvertsToZero);
    }
    if converted.amount() < carried {
        return Ok(converted);
    }
    let most = carried - Decimal::new(1, u32::from(book_units.get()));
    if most <= Decimal::ZERO {
        return Err(Uncleared::LeavesNothing);
    }
    Money::new(most, book_units).map_err(Uncleared::Amount)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cents() -> MinorUnits {
        MinorUnits::new(2).unwrap()
    }
    fn usd(text: &str) -> Money {
        Money::parse(text, cents()).unwrap()
    }
    fn dec(text: &str) -> Decimal {
        text.parse().unwrap()
    }

    #[test]
    fn part_settlements_then_the_rest_clear_the_carrying_amount_exactly() {
        // 100.00 at 4.4455 carries 444.55; thirds round, the last takes the rest.
        let rate = dec("4.4455");
        let first = cleared(usd("33.33"), dec("100"), dec("444.55"), rate, cents()).unwrap();
        let second = cleared(
            usd("33.33"),
            dec("66.67"),
            dec("444.55") - first.amount(),
            rate,
            cents(),
        )
        .unwrap();
        let left = dec("444.55") - first.amount() - second.amount();
        let last = cleared(usd("33.34"), dec("33.34"), left, rate, cents()).unwrap();
        assert_eq!(first, usd("148.17"));
        assert_eq!((first + second + last).amount(), dec("444.55"));
    }

    #[test]
    fn a_part_settlement_leaves_a_minor_unit_for_the_rest() {
        let clear = |carried| {
            cleared(
                usd("0.99"),
                dec("1.00"),
                dec(carried),
                Decimal::ONE,
                cents(),
            )
        };
        assert_eq!(clear("0.50"), Ok(usd("0.49")));
        assert_eq!(clear("0.01"), Err(Uncleared::LeavesNothing));
    }

    #[test]
    fn nothing_is_cleared_for_free() {
        assert_eq!(
            cleared(usd("5"), dec("5"), Decimal::ZERO, dec("4"), cents()),
            Err(Uncleared::NothingCarried)
        );
        assert_eq!(
            cleared(usd("0.01"), dec("5"), dec("1"), dec("0.1"), cents()),
            Err(Uncleared::ConvertsToZero)
        );
    }
}
