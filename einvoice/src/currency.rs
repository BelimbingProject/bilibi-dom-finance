//! Tax-currency (functional-currency) conversion and display helpers for
//! foreign-currency fiscal documents.
//!
//! Every conversion uses the shared rounding, to the tax currency's decimals,
//! so UBL JSON tax amounts, ledger postings, PDFs and web pages agree to the
//! exact minor unit.

use crate::authority::Authority;
use crate::document::{Document, DocumentLine};
use crate::myinvois::TAX_PLACES;
use crate::Einvoice;
use bilibi_finance_ledger::EXCHANGE_RATE_PLACES;
use bilibi_locale::round_money;
use rust_decimal::Decimal;

/// Functional-currency posting amounts with exact balance equality
/// (`payable == net + tax`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PostingAmounts {
    pub payable: Decimal,
    pub net: Decimal,
    pub tax: Decimal,
    pub converted: bool,
}

/// An amount of a recorded document as a page shows it, with the decimals it
/// was recorded in.
pub(crate) fn shown(amount: Decimal) -> String {
    bilibi_locale::money(amount, amount.scale())
}

/// The exchange rate a document carries for a record posted at `rate`: all of
/// it, or as many decimals as the authority's length limit leaves room for.
pub(crate) fn document_rate(rate: Decimal) -> Decimal {
    let limit = Einvoice::authority().exchange_rate_characters();
    let text = rate.to_string();
    let whole = text.split('.').next().unwrap_or_default().len();
    let places = u32::try_from(limit.saturating_sub(whole + 1)).unwrap_or_default();
    round_money(rate, places.min(EXCHANGE_RATE_PLACES)).normalize()
}

/// Converts a document-currency amount into the tax/functional currency at
/// `rate`, rounded to `places` decimal places.
pub(crate) fn convert(amount: Decimal, rate: Decimal, places: u32) -> Option<Decimal> {
    amount
        .checked_mul(rate)
        .map(|product| round_money(product, places))
}

/// Returns the positive exchange rate when `currency_code` differs from the
/// authority's tax currency, or `None` for tax-currency documents.
pub(crate) fn foreign_rate(currency_code: &str, exchange_rate: Option<Decimal>) -> Option<Decimal> {
    let tax_currency = Einvoice::authority().tax_currency();
    (currency_code != tax_currency)
        .then_some(exchange_rate)
        .flatten()
        .filter(|rate| *rate > Decimal::ZERO)
}

/// One line's tax amount in the authority's tax currency.
/// Unchanged when the document is already in the tax currency.
pub(crate) fn line_tax_in_tax_currency(
    line: &DocumentLine,
    rate: Option<Decimal>,
) -> Option<Decimal> {
    match rate {
        Some(rate) => convert(line.tax_amount, rate, TAX_PLACES),
        None => Some(line.tax_amount),
    }
}

/// A document's total tax in the authority's tax currency (the sum of its
/// lines' converted tax amounts), matching UBL JSON `TaxTotal.TaxAmount`.
pub(crate) fn document_tax_in_tax_currency(
    document: &Document,
    rate: Option<Decimal>,
) -> Option<Decimal> {
    let mut total = Decimal::new(0, TAX_PLACES);
    for line in &document.lines {
        total = total.checked_add(line_tax_in_tax_currency(line, rate)?)?;
    }
    Some(total)
}

/// Functional-currency posting amounts `(payable, net, tax)` for a validated
/// document. When converting into the authority's tax currency, `payable` and
/// `tax` are rounded deterministically and `net = payable - tax` absorbs any
/// 1-minor-unit rounding residual so debits always equal credits exactly.
pub(crate) fn posting_amounts(
    document: &Document,
    book_currency: &str,
    minor_units: u8,
) -> Result<PostingAmounts, String> {
    let places = u32::from(minor_units);
    if book_currency == document.currency_code {
        return Ok(PostingAmounts {
            payable: document.payable_amount,
            net: document.tax_exclusive_amount,
            tax: document.tax_amount,
            converted: false,
        });
    }
    let tax_currency = Einvoice::authority().tax_currency();
    if book_currency != tax_currency {
        return Err(format!(
            "the book is kept in {book_currency}, the document in {}",
            document.currency_code
        ));
    }
    let rate = document
        .exchange_rate
        .filter(|r| *r > Decimal::ZERO)
        .ok_or_else(|| {
            format!(
                "the document in {} has no exchange rate to {book_currency}",
                document.currency_code
            )
        })?;
    let payable = convert(document.payable_amount, rate, places)
        .ok_or_else(|| "the converted document amount is too large".to_owned())?;
    let raw_tax = if document.tax_amount.is_zero() {
        Decimal::new(0, places)
    } else if places == TAX_PLACES {
        document_tax_in_tax_currency(document, Some(rate))
            .ok_or_else(|| "the converted tax amount is too large".to_owned())?
    } else {
        convert(document.tax_amount, rate, places)
            .ok_or_else(|| "the converted tax amount is too large".to_owned())?
    };
    let tax = raw_tax.min(payable);
    let net = payable - tax;
    Ok(PostingAmounts {
        payable,
        net,
        tax,
        converted: true,
    })
}

/// Formats a foreign exchange rate for people (`1 USD = 4.72 MYR`), or `None`
/// for tax-currency documents.
pub(crate) fn format_rate(currency_code: &str, exchange_rate: Option<Decimal>) -> Option<String> {
    let rate = foreign_rate(currency_code, exchange_rate)?;
    let target = Einvoice::authority().tax_currency();
    Some(format!("1 {currency_code} = {} {target}", rate.normalize()))
}

/// Formats a document's payable total, appending the tax-currency equivalent
/// in parentheses for foreign-currency documents
/// (e.g. `1,060.00 USD (5,003.20 MYR)`).
pub(crate) fn display_payable(
    payable_amount: Decimal,
    currency_code: &str,
    exchange_rate: Option<Decimal>,
) -> String {
    let base = format!("{} {currency_code}", shown(payable_amount));
    match foreign_rate(currency_code, exchange_rate)
        .and_then(|rate| convert(payable_amount, rate, TAX_PLACES))
    {
        Some(equivalent) => format!(
            "{base} ({} {})",
            shown(equivalent),
            Einvoice::authority().tax_currency()
        ),
        None => base,
    }
}
