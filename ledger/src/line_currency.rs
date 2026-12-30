//! Transaction-currency provenance for journal lines and posted entry lines.
//!
//! Every line stores `transaction_currency_code`, `exchange_rate`,
//! `transaction_debit` and `transaction_credit` alongside its balanced
//! functional-currency `debit` and `credit`. Single-currency lines default to
//! the book's currency with rate `1` and identical transaction/functional
//! amounts; foreign-currency lines check Core Currency, validate transaction
//! amounts against the transaction currency's minor units, enforce positive
//! rates and side matching, and mark foreign currencies used on commit.
use crate::{
    currency, entries::ValidEntry, exchange_rates, Book, FieldError, LedgerError, LineDimensionTag,
    MinorUnits, Money, MoneyError, NewEntry, NewLine, Result,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::BTreeSet;

/// Whether a line currency validation allows ISO-withdrawn currencies
/// (true when reversing a historical entry, approving an already-submitted
/// journal, or posting an already-saved record; false for a newly chosen
/// currency).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CurrencyPolicy {
    CurrentOnly,
    AllowWithdrawn,
}

pub(crate) struct ValidLineCurrency {
    pub transaction_currency_code: String,
    pub exchange_rate: Decimal,
    pub transaction_debit: Money,
    pub transaction_credit: Money,
}

fn rate_error(mut err: FieldError, line: usize) -> FieldError {
    err.field = "exchange_rate";
    err.on_line(line)
}

fn money_error(field: &'static str, err: MoneyError, line: usize) -> FieldError {
    FieldError::new(field, err.to_string()).on_line(line)
}

fn parse_decimal_text(
    text: &str,
    field: &'static str,
    line: usize,
) -> std::result::Result<Decimal, FieldError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Decimal::ZERO);
    }
    let plain = bilibi_locale::ungrouped(trimmed)
        .ok_or_else(|| FieldError::new(field, "must be a number, like 1,250.00").on_line(line))?;
    Decimal::from_str_exact(&plain)
        .map_err(|_| FieldError::new(field, "must be a number, like 1,250.00").on_line(line))
}

/// Validates and normalizes a line's transaction-currency fields against `book`
/// and Core Currency, collecting every field error into `errors`.
pub(crate) async fn validate_line(
    client: &dyn OperationClient,
    scope: &Scope,
    book: &Book,
    line: &NewLine,
    number: usize,
    policy: CurrencyPolicy,
    errors: &mut Vec<FieldError>,
) -> bilibi_database::Result<ValidLineCurrency> {
    let raw_currency = line
        .transaction_currency_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (currency_code, is_foreign, txn_units) = match raw_currency {
        None => (book.currency_code.clone(), false, book.minor_units),
        Some(raw) => match exchange_rates::valid_currency_shape(raw, "transaction_currency_code") {
            Err(err) => {
                errors.push(err.on_line(number));
                (book.currency_code.clone(), false, book.minor_units)
            }
            Ok(code) if code == book.currency_code => (code, false, book.minor_units),
            Ok(code) => {
                let checked = match policy {
                    CurrencyPolicy::CurrentOnly => {
                        currency::choose_field(client, scope, &code, "transaction_currency_code")
                            .await?
                    }
                    CurrencyPolicy::AllowWithdrawn => {
                        currency::known_field(client, scope, &code, "transaction_currency_code")
                            .await?
                    }
                };
                match checked {
                    Ok(chosen) => {
                        let units = chosen
                            .and_then(|c| MinorUnits::new(i64::from(c.minor_units)))
                            .unwrap_or(MinorUnits(MinorUnits::MAX));
                        (code, true, units)
                    }
                    Err(err) => {
                        errors.push(err.on_line(number));
                        (code, true, MinorUnits(MinorUnits::MAX))
                    }
                }
            }
        },
    };

    let exchange_rate = if !is_foreign {
        match line.exchange_rate {
            None => Decimal::ONE,
            Some(rate) => match exchange_rates::validate_rate_value(rate) {
                Err(err) => {
                    errors.push(rate_error(err, number));
                    Decimal::ONE
                }
                Ok(valid) if valid != Decimal::ONE => {
                    errors.push(
                        FieldError::new(
                            "exchange_rate",
                            "must be 1 when the transaction currency matches the book currency",
                        )
                        .on_line(number),
                    );
                    Decimal::ONE
                }
                Ok(valid) => valid,
            },
        }
    } else {
        match line.exchange_rate {
            None => {
                errors.push(
                    FieldError::new(
                        "exchange_rate",
                        "is required when the transaction currency differs from the book currency",
                    )
                    .on_line(number),
                );
                Decimal::ONE
            }
            Some(rate) => match exchange_rates::validate_rate_value(rate) {
                Err(err) => {
                    errors.push(rate_error(err, number));
                    Decimal::ONE
                }
                Ok(valid) => valid,
            },
        }
    };

    let functional_single = line.debit.is_positive() != line.credit.is_positive();
    let (transaction_debit, transaction_credit) = if !is_foreign {
        if line.transaction_debit.is_none() && line.transaction_credit.is_none() {
            (line.debit, line.credit)
        } else {
            let td = line.transaction_debit.unwrap_or(Decimal::ZERO);
            let tc = line.transaction_credit.unwrap_or(Decimal::ZERO);
            let td_money =
                check_txn_amount("transaction_debit", td, book.minor_units, number, errors);
            let tc_money =
                check_txn_amount("transaction_credit", tc, book.minor_units, number, errors);
            let td_pos = td.is_sign_positive() && !td.is_zero();
            let tc_pos = tc.is_sign_positive() && !tc.is_zero();
            if td_pos == tc_pos {
                errors.push(
                    FieldError::new(
                        "transaction_debit",
                        "a line has either a transaction debit or a transaction credit",
                    )
                    .on_line(number),
                );
            } else if functional_single {
                if line.debit.is_positive() != td_pos || line.credit.is_positive() != tc_pos {
                    errors.push(
                        FieldError::new(
                            if line.debit.is_positive() {
                                "transaction_debit"
                            } else {
                                "transaction_credit"
                            },
                            "must be on the same side as the book currency amount",
                        )
                        .on_line(number),
                    );
                } else {
                    if td != line.debit.amount() {
                        errors.push(
                            FieldError::new(
                                "transaction_debit",
                                "must match the book currency amount when the transaction currency matches the book currency",
                            )
                            .on_line(number),
                        );
                    }
                    if tc != line.credit.amount() {
                        errors.push(
                            FieldError::new(
                                "transaction_credit",
                                "must match the book currency amount when the transaction currency matches the book currency",
                            )
                            .on_line(number),
                        );
                    }
                }
            }
            (td_money, tc_money)
        }
    } else if line.transaction_debit.is_none() && line.transaction_credit.is_none() {
        errors.push(
            FieldError::new(
                "transaction_debit",
                "a foreign-currency line requires a transaction debit or credit",
            )
            .on_line(number),
        );
        (Money::ZERO, Money::ZERO)
    } else {
        let td = line.transaction_debit.unwrap_or(Decimal::ZERO);
        let tc = line.transaction_credit.unwrap_or(Decimal::ZERO);
        let td_money = check_txn_amount("transaction_debit", td, txn_units, number, errors);
        let tc_money = check_txn_amount("transaction_credit", tc, txn_units, number, errors);
        let td_pos = td.is_sign_positive() && !td.is_zero();
        let tc_pos = tc.is_sign_positive() && !tc.is_zero();
        if td_pos == tc_pos {
            errors.push(
                FieldError::new(
                    "transaction_debit",
                    "a line has either a transaction debit or a transaction credit",
                )
                .on_line(number),
            );
        } else if functional_single
            && (line.debit.is_positive() != td_pos || line.credit.is_positive() != tc_pos)
        {
            errors.push(
                FieldError::new(
                    if line.debit.is_positive() {
                        "transaction_debit"
                    } else {
                        "transaction_credit"
                    },
                    "must be on the same side as the book currency amount",
                )
                .on_line(number),
            );
        } else if functional_single
            && line
                .exchange_rate
                .is_some_and(|rate| exchange_rates::validate_rate_value(rate).is_ok())
        {
            let (field, txn, functional) = if td_pos {
                ("debit", td, line.debit)
            } else {
                ("credit", tc, line.credit)
            };
            if let Ok(expected) = Money::convert(txn, exchange_rate, book.minor_units) {
                if expected != functional {
                    errors.push(
                        FieldError::new(
                            field,
                            format!(
                                "must equal the transaction amount at the exchange rate ({})",
                                expected.display(book.minor_units)
                            ),
                        )
                        .on_line(number),
                    );
                }
            }
        }
        (td_money, tc_money)
    };

    Ok(ValidLineCurrency {
        transaction_currency_code: currency_code,
        exchange_rate,
        transaction_debit,
        transaction_credit,
    })
}

fn check_txn_amount(
    field: &'static str,
    amount: Decimal,
    units: MinorUnits,
    line: usize,
    errors: &mut Vec<FieldError>,
) -> Money {
    if amount.is_sign_negative() && !amount.is_zero() {
        errors.push(FieldError::new(field, "must be greater than or equal to 0").on_line(line));
        Money::ZERO
    } else {
        match Money::new(amount, units) {
            Ok(money) => money,
            Err(err) => {
                errors.push(money_error(field, err, line));
                Money::ZERO
            }
        }
    }
}

/// Marks every foreign transaction currency used in `valid` as used in Core
/// Currency inside the active write transaction.
pub(crate) async fn mark_used_on(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    book_currency: &str,
    valid: &ValidEntry,
) -> Result<()> {
    let foreign: BTreeSet<&str> = valid
        .lines
        .iter()
        .map(|l| l.transaction_currency_code.as_str())
        .filter(|code| *code != book_currency)
        .collect();
    for code in foreign {
        if let Err(err) =
            currency::mark_used_on_field(tx, scope, code, "transaction_currency_code").await?
        {
            return Err(LedgerError::Invalid(vec![err]));
        }
    }
    Ok(())
}

fn parse_line_dimensions(line: &Value, number: usize) -> Result<Vec<LineDimensionTag>> {
    crate::dimensions::parse_dimension_tags(line.get("dimensions")).map_err(|message| {
        LedgerError::Invalid(vec![FieldError::new("dimensions", message).on_line(number)])
    })
}

/// Parses and resolves an agent contract's `journal.submit` / `journal.replace`
/// input into a [`NewEntry`], supporting optional foreign-currency lines,
/// company exchange-rate lookup via `rate_type`, automatic functional-currency
/// conversion when `debit`/`credit` are omitted, and `balance: true` on
/// book-currency lines.
pub(crate) async fn resolve_contract_entry(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    book: &Book,
    input: &Value,
) -> Result<NewEntry> {
    let entry_date: Date = input["entry_date"]
        .as_str()
        .ok_or(LedgerError::InvalidOption)?
        .parse()
        .map_err(|_| {
            LedgerError::Invalid(vec![FieldError::new("entry_date", "has invalid format")])
        })?;
    let description = input["description"]
        .as_str()
        .ok_or(LedgerError::InvalidOption)?
        .to_owned();
    let reference = input
        .get("reference")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let raw_lines = input["lines"]
        .as_array()
        .ok_or(LedgerError::InvalidOption)?;
    let mut lines = Vec::with_capacity(raw_lines.len());
    let mut balancing = None;

    for (index, line) in raw_lines.iter().enumerate() {
        let number = index + 1;
        let account_id = line["account_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or(LedgerError::InvalidOption)?;

        let txn_currency = match line.get("transaction_currency_code") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let text = v.as_str().ok_or(LedgerError::InvalidOption)?.trim();
                if text.is_empty() {
                    None
                } else {
                    Some(text.to_ascii_uppercase())
                }
            }
        };
        let is_foreign = txn_currency
            .as_deref()
            .is_some_and(|code| code != book.currency_code);

        let raw_rate = line
            .get("exchange_rate")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let raw_rate_type = line
            .get("rate_type")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if line
            .get("exchange_rate")
            .is_some_and(|v| !v.is_null() && !v.is_string())
            || line
                .get("rate_type")
                .is_some_and(|v| !v.is_null() && !v.is_string())
        {
            return Err(LedgerError::InvalidOption);
        }
        if raw_rate.is_some() && raw_rate_type.is_some() {
            return Err(LedgerError::Invalid(vec![FieldError::new(
                "rate_type",
                "cannot be combined with an explicit exchange_rate",
            )
            .on_line(number)]));
        }

        let exchange_rate = if let Some(text) = raw_rate {
            Some(
                exchange_rates::parse_rate_text(text)
                    .map_err(|err| LedgerError::Invalid(vec![rate_error(err, number)]))?,
            )
        } else if let Some(rt) = raw_rate_type {
            if is_foreign {
                let code = txn_currency.as_deref().unwrap_or(&book.currency_code);
                match exchange_rates::lookup_rate(
                    client,
                    scope,
                    company_id,
                    code,
                    &book.currency_code,
                    rt,
                    entry_date,
                    None,
                )
                .await
                {
                    Ok(found) => Some(found.rate),
                    Err(LedgerError::ExchangeRateNotFound) => {
                        return Err(LedgerError::Invalid(vec![FieldError::new(
                            "rate_type",
                            format!(
                                "no {rt} exchange rate from {code} to {} on or before {entry_date}",
                                book.currency_code
                            ),
                        )
                        .on_line(number)]));
                    }
                    Err(LedgerError::Invalid(errs)) => {
                        return Err(LedgerError::Invalid(
                            errs.into_iter().map(|e| e.on_line(number)).collect(),
                        ));
                    }
                    Err(other) => return Err(other),
                }
            } else {
                Some(Decimal::ONE)
            }
        } else {
            None
        };

        let parse_opt_dec = |field: &'static str| -> Result<Option<Decimal>> {
            match line.get(field) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => {
                    let s = v.as_str().ok_or(LedgerError::InvalidOption)?;
                    if s.trim().is_empty() {
                        Ok(None)
                    } else {
                        Ok(Some(
                            parse_decimal_text(s, field, number)
                                .map_err(|e| LedgerError::Invalid(vec![e]))?,
                        ))
                    }
                }
            }
        };
        let txn_debit = parse_opt_dec("transaction_debit")?;
        let txn_credit = parse_opt_dec("transaction_credit")?;

        let has_debit = line
            .get("debit")
            .is_some_and(|v| !v.is_null() && !v.as_str().is_some_and(|s| s.trim().is_empty()));
        let has_credit = line
            .get("credit")
            .is_some_and(|v| !v.is_null() && !v.as_str().is_some_and(|s| s.trim().is_empty()));

        let parse_book = |field: &'static str| -> Result<Money> {
            match line.get(field) {
                None | Some(Value::Null) => Ok(Money::ZERO),
                Some(v) => {
                    let s = v.as_str().ok_or(LedgerError::InvalidOption)?;
                    if s.trim().is_empty() {
                        return Ok(Money::ZERO);
                    }
                    Money::parse(s, book.minor_units)
                        .map_err(|e| LedgerError::Invalid(vec![money_error(field, e, number)]))
                }
            }
        };
        let mut debit = parse_book("debit")?;
        let mut credit = parse_book("credit")?;

        let is_balancing = line.get("balance").and_then(Value::as_bool) == Some(true);
        if is_balancing {
            if is_foreign
                || txn_debit.is_some()
                || txn_credit.is_some()
                || exchange_rate.is_some()
                || raw_rate_type.is_some()
            {
                return Err(balance_refusal(
                    index,
                    "is only supported on book-currency lines",
                ));
            }
            if has_debit || has_credit {
                return Err(balance_refusal(
                    index,
                    "cannot be combined with a debit or credit; the line takes the amount that balances the journal",
                ));
            }
            if balancing.replace(index).is_some() {
                return Err(balance_refusal(index, "can be set on only one line"));
            }
        } else if !has_debit && !has_credit {
            if is_foreign {
                let rate = match exchange_rate {
                    Some(rate) => exchange_rates::validate_rate_value(rate)
                        .map_err(|err| LedgerError::Invalid(vec![rate_error(err, number)]))?,
                    None => {
                        return Err(LedgerError::Invalid(vec![FieldError::new(
                            "exchange_rate",
                            "is required when the transaction currency differs from the book currency",
                        )
                        .on_line(number)]));
                    }
                };
                let td_pos = txn_debit.is_some_and(|v| v > Decimal::ZERO);
                let tc_pos = txn_credit.is_some_and(|v| v > Decimal::ZERO);
                if td_pos && !tc_pos {
                    debit =
                        Money::convert(txn_debit.unwrap_or(Decimal::ZERO), rate, book.minor_units)
                            .map_err(|e| {
                                LedgerError::Invalid(vec![money_error("debit", e, number)])
                            })?;
                } else if tc_pos && !td_pos {
                    credit =
                        Money::convert(txn_credit.unwrap_or(Decimal::ZERO), rate, book.minor_units)
                            .map_err(|e| {
                                LedgerError::Invalid(vec![money_error("credit", e, number)])
                            })?;
                }
            } else {
                if let Some(td) = txn_debit {
                    debit = Money::new(td, book.minor_units).map_err(|e| {
                        LedgerError::Invalid(vec![money_error("transaction_debit", e, number)])
                    })?;
                }
                if let Some(tc) = txn_credit {
                    credit = Money::new(tc, book.minor_units).map_err(|e| {
                        LedgerError::Invalid(vec![money_error("transaction_credit", e, number)])
                    })?;
                }
            }
        }

        lines.push(NewLine {
            account_id,
            debit,
            credit,
            description: line
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_owned),
            transaction_currency_code: txn_currency,
            exchange_rate,
            transaction_debit: txn_debit,
            transaction_credit: txn_credit,
            dimensions: parse_line_dimensions(line, number)?,
        });
    }

    if let Some(index) = balancing {
        let (debits, credits) = lines.iter().fold((Money::ZERO, Money::ZERO), |(d, c), l| {
            (d + l.debit, c + l.credit)
        });
        if debits == credits {
            return Err(balance_refusal(
                index,
                "has nothing to balance; the other lines already match",
            ));
        }
        let difference = Money::new((debits - credits).amount().abs(), book.minor_units)
            .map_err(|e| balance_refusal(index, &e.to_string()))?;
        if debits.amount() > credits.amount() {
            lines[index].credit = difference;
        } else {
            lines[index].debit = difference;
        }
    }

    Ok(NewEntry {
        entry_date,
        description,
        reference,
        lines,
    })
}

fn balance_refusal(index: usize, message: &str) -> LedgerError {
    LedgerError::Invalid(vec![FieldError::new("balance", message).on_line(index + 1)])
}
