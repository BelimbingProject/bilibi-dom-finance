//! Shared multi-currency helpers for Payables web pages: currency options,
//! spot-rate lookups, currency-aware amount formatting, and realized FX labels.
use super::Pages;
use bilibi_database::Db;
use bilibi_finance_ledger::{dates, MinorUnits, Money};
use bilibi_tenancy::Scope;
use bilibi_ui::Choice;
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::BTreeMap;

/// The company's functional (book) currency and minor units.
#[derive(Clone, Debug)]
pub(super) struct BookCurrency {
    pub code: String,
    pub minor_units: MinorUnits,
}

/// One selectable currency returned by `finance.ledger.book.currencies`.
#[derive(Clone, Debug)]
pub(super) struct CurrencyOption {
    pub code: String,
    pub name: String,
    pub minor_units: MinorUnits,
}

/// Minor-unit lookup map keyed by ISO 4217 currency code.
pub(super) type UnitsMap = BTreeMap<String, MinorUnits>;

impl Pages {
    /// Reads the company's book currency and decimal places from `finance.ledger.book.get`.
    pub(super) async fn book_currency(&self, db: &mut Db, scope: &Scope) -> Option<BookCurrency> {
        let company = scope.current_company()?.get();
        let book = self
            .contracts
            .read(
                db,
                scope,
                "finance.ledger.book.get",
                &json!({ "company_id": company }),
            )
            .await
            .ok()?;
        let code = book["result"]["book"]["currency_code"].as_str()?.to_owned();
        let minor_units = book["result"]["book"]["minor_units"]
            .as_i64()
            .and_then(MinorUnits::new)?;
        Some(BookCurrency { code, minor_units })
    }

    /// Reads all active Core Currencies (tenant-used first) from `finance.ledger.book.currencies`.
    pub(super) async fn currency_options(
        &self,
        db: &mut Db,
        scope: &Scope,
        book: Option<&BookCurrency>,
    ) -> Vec<CurrencyOption> {
        let Some(company) = scope.current_company().map(|c| c.get()) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Ok(value) = self
            .contracts
            .read(
                db,
                scope,
                "finance.ledger.book.currencies",
                &json!({ "company_id": company }),
            )
            .await
        {
            for item in value["result"]["currencies"]
                .as_array()
                .into_iter()
                .flatten()
            {
                if let (Some(code), Some(name), Some(units)) = (
                    item["code"].as_str(),
                    item["name"].as_str(),
                    item["minor_units"].as_i64().and_then(MinorUnits::new),
                ) {
                    out.push(CurrencyOption {
                        code: code.to_owned(),
                        name: name.to_owned(),
                        minor_units: units,
                    });
                }
            }
        }
        if out.is_empty() {
            if let Some(b) = book {
                out.push(CurrencyOption {
                    code: b.code.clone(),
                    name: b.code.clone(),
                    minor_units: b.minor_units,
                });
            }
        }
        out
    }

    /// Builds a currency-code -> minor-units map for formatting lists with mixed currencies.
    pub(super) async fn units_map(
        &self,
        db: &mut Db,
        scope: &Scope,
        book: Option<&BookCurrency>,
    ) -> UnitsMap {
        let mut map = UnitsMap::new();
        for opt in self.currency_options(db, scope, book).await {
            map.insert(opt.code, opt.minor_units);
        }
        if let Some(b) = book {
            map.entry(b.code.clone()).or_insert(b.minor_units);
        }
        map
    }

    /// Looks up the Ledger spot exchange rate for `from_currency -> to_currency` on or before `as_of_date`.
    pub(super) async fn lookup_spot_rate(
        &self,
        db: &mut Db,
        scope: &Scope,
        from_currency: &str,
        to_currency: &str,
        as_of_date: &str,
    ) -> Option<(String, String)> {
        let company = scope.current_company()?.get();
        let value = self
            .contracts
            .read(
                db,
                scope,
                "finance.ledger.exchange_rate.lookup",
                &json!({
                    "company_id": company,
                    "from_currency": from_currency,
                    "to_currency": to_currency,
                    "rate_type": "spot",
                    "as_of_date": as_of_date,
                }),
            )
            .await
            .ok()?;
        let rate = value["result"]["rate"].as_str()?.to_owned();
        let effective = value["result"]["effective_date"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        Some((rate, effective))
    }
}

/// Searchable Combobox choices for currencies: code primary with full currency name muted.
pub(super) fn currency_choices(options: &[CurrencyOption]) -> Vec<Choice> {
    options
        .iter()
        .map(|c| Choice::new(c.code.clone(), c.code.clone()).detail(c.name.clone()))
        .collect()
}

/// Resolves minor units for a currency code from a loaded map, falling back to book units.
pub(super) fn minor_units_for(
    units_map: &UnitsMap,
    book_units: Option<MinorUnits>,
    code: &str,
) -> Option<MinorUnits> {
    units_map.get(code).copied().or(book_units)
}

/// Formats a `Money` value with its currency's decimal places (or raw stored text if unknown).
pub(super) fn display_amount(amount: Money, units: Option<MinorUnits>) -> String {
    units.map_or_else(|| amount.to_string(), |u| amount.display(u))
}

/// Formats a transaction amount alongside its functional-currency equivalent when foreign.
/// Book currency: `1,000.00 MYR` (or `1,000.00` when `include_book_code` is false).
/// Foreign currency: `1,000.00 USD (4,500.00 MYR)`.
pub(super) fn format_amount_pair(
    txn_amount: Money,
    txn_units: Option<MinorUnits>,
    txn_currency: &str,
    func_amount: Money,
    book_units: Option<MinorUnits>,
    book_currency: &str,
    include_book_code: bool,
) -> String {
    let txn = display_amount(txn_amount, txn_units);
    if txn_currency == book_currency || book_currency.is_empty() {
        if include_book_code && !txn_currency.is_empty() {
            format!("{txn} {txn_currency}")
        } else {
            txn
        }
    } else {
        let func = display_amount(func_amount, book_units);
        format!("{txn} {txn_currency} ({func} {book_currency})")
    }
}

/// Formats an exchange rate sentence: `1 USD = 4.50 MYR` (or normalized rate string).
pub(super) fn format_rate_pair(rate: Decimal, txn_currency: &str, book_currency: &str) -> String {
    format!("1 {txn_currency} = {} {book_currency}", rate.normalize())
}

/// Formats a spot rate lookup helper hint.
pub(super) fn spot_rate_hint(
    rate: &str,
    effective: &str,
    txn_currency: &str,
    book_currency: &str,
) -> String {
    if effective.is_empty() {
        format!("Spot rate (1 {txn_currency} = {rate} {book_currency})")
    } else {
        format!(
            "Spot rate from {} (1 {txn_currency} = {rate} {book_currency})",
            dates::display_text(effective)
        )
    }
}

/// Formats a realized FX gain/loss figure in functional currency with clear Gain/Loss wording.
pub(super) fn format_fx_gain_loss(
    fx: Money,
    book_units: Option<MinorUnits>,
    book_currency: &str,
) -> String {
    if fx.is_zero() {
        format!(
            "{} {book_currency} (no FX difference)",
            display_amount(fx, book_units)
        )
    } else if fx.is_positive() {
        format!("{} {book_currency} gain", display_amount(fx, book_units))
    } else {
        format!("{} {book_currency} loss", display_amount(-fx, book_units))
    }
}
