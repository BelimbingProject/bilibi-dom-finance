//! The currency of a document, payment or bank account against the company's
//! book, its decimal places and its exchange rate: one answer for Payables,
//! Receivables and Reconciliation.
use crate::{check_rate, currency, Book, Ledger, LedgerError, MinorUnits, Result, SPOT_RATE_TYPE};
use bilibi_agent_api::OperationClient;
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;

/// A record's currency and the decimal places its amounts take.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransactionCurrency {
    pub code: String,
    pub minor_units: MinorUnits,
    pub is_foreign: bool,
}

fn most_places() -> MinorUnits {
    MinorUnits(MinorUnits::MAX)
}

impl Book {
    /// The currency a new record takes. Blank is the book's. Another code must
    /// be a current currency of Core's list, or any well-formed code at four
    /// places when the list was never imported. The refusal is in the words a
    /// form shows beside the field.
    pub async fn currency_for(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        raw: Option<&str>,
    ) -> bilibi_database::Result<std::result::Result<TransactionCurrency, String>> {
        let code = match raw.map(str::trim).filter(|raw| !raw.is_empty()) {
            None => self.currency_code.clone(),
            Some(raw) => match bilibi_currency::normalize(raw) {
                Some(code) => code,
                None => return Ok(Err("must be a 3-letter currency code".to_owned())),
            },
        };
        if code == self.currency_code {
            return Ok(Ok(TransactionCurrency {
                code,
                minor_units: self.minor_units,
                is_foreign: false,
            }));
        }
        Ok(match currency::choose(client, scope, &code).await? {
            Ok(chosen) => Ok(TransactionCurrency {
                code,
                minor_units: chosen
                    .and_then(|c| MinorUnits::new(i64::from(c.minor_units)))
                    .unwrap_or_else(most_places),
                is_foreign: true,
            }),
            Err(refusal) => Err(refusal.message),
        })
    }

    /// The decimal places of a code a record already holds, withdrawn ones
    /// included: the book's own for its currency, four for a code Core's list
    /// cannot say.
    pub async fn units_of(
        &self,
        client: &dyn OperationClient,
        code: &str,
    ) -> bilibi_database::Result<MinorUnits> {
        if code == self.currency_code {
            return Ok(self.minor_units);
        }
        Ok(currency::minor_units(client, code)
            .await?
            .and_then(|units| MinorUnits::new(i64::from(units)))
            .unwrap_or_else(most_places))
    }
}

impl Ledger {
    /// Marks a record's foreign currency used in Core Currency, inside its
    /// write. The book's own was marked when the book opened.
    pub async fn mark_transaction_currency(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        book_currency: &str,
        code: &str,
    ) -> bilibi_database::Result<std::result::Result<(), String>> {
        if code == book_currency {
            return Ok(Ok(()));
        }
        Ok(currency::choose_on(tx, scope, code)
            .await?
            .map(|_| ())
            .map_err(|refusal| refusal.message))
    }

    /// The rate of a record in `code` against `book` (`1 code = rate book`).
    /// The book's currency takes only `1`; another takes `explicit`, else the
    /// company's `spot` rate on or before `as_of`.
    pub async fn transaction_rate(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        book: &Book,
        code: &str,
        explicit: Option<Decimal>,
        as_of: Date,
    ) -> Result<std::result::Result<Decimal, String>> {
        let checked = |rate| check_rate(rate).map_err(|error| error.to_string());
        if code == book.currency_code {
            return Ok(match explicit.map(checked) {
                None => Ok(Decimal::ONE),
                Some(Ok(rate)) if rate != Decimal::ONE => {
                    Err("must be 1 when the currency matches the book currency".to_owned())
                }
                Some(rate) => rate,
            });
        }
        if let Some(rate) = explicit {
            return Ok(checked(rate));
        }
        match self
            .lookup_exchange_rate_on(
                client,
                scope,
                company_id,
                code,
                &book.currency_code,
                SPOT_RATE_TYPE,
                as_of,
                None,
            )
            .await
        {
            Ok(found) => Ok(checked(found.rate)),
            Err(LedgerError::ExchangeRateNotFound | LedgerError::ExchangeRateTypeNotFound) => {
                Ok(Err(format!(
                    "no {SPOT_RATE_TYPE} exchange rate from {code} to {} on or before {as_of}; enter an exchange rate or record a spot rate in Exchange rates",
                    book.currency_code
                )))
            }
            Err(other) => Err(other),
        }
    }
}
