//! Shared multi-currency helpers for Bank Reconciliation web pages: currency
//! options (through `finance.ledger.book.currencies`), spot-rate lookups,
//! currency badges, and transaction/functional amount formatting.
use super::{render, Pages};
use crate::CurrencyMismatchItem;
use bilibi_database::{Db, Result};
use bilibi_finance_ledger::{dates, MinorUnits, Money};
use bilibi_tenancy::Scope;
use bilibi_ui::{Alert, Badge, BadgeKind, Choice, Html, StatusKind};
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
    pub common_names: Vec<String>,
    pub minor_units: MinorUnits,
}

#[derive(Clone, Debug, Default)]
pub(super) struct CurrencyOptions {
    reference: String,
    currencies: Vec<CurrencyOption>,
}

impl CurrencyOptions {
    pub(super) fn unavailable(&self) -> bool {
        self.reference == "unavailable"
    }

    pub(super) fn choices(&self) -> Vec<Choice> {
        self.currencies.iter().map(CurrencyOption::choice).collect()
    }
}

impl CurrencyOption {
    /// Mirrors Core Currency's `Currency::choice`: ISO code and name with the
    /// primary common name in the label and extra common names in the muted
    /// detail, so typing "RMB", "RM", or "Yen" finds CNY, MYR, and JPY.
    pub(super) fn choice(&self) -> Choice {
        fn words(text: &str) -> Vec<String> {
            text.to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(str::to_owned)
                .collect()
        }
        let iso_words = words(&self.name);
        let extras: Vec<&String> = self
            .common_names
            .iter()
            .filter(|common| {
                let cw = words(common);
                cw.is_empty() || !iso_words.windows(cw.len()).any(|run| run == cw)
            })
            .collect();
        let display_name = match extras.first() {
            Some(common) => format!("{} ({common})", self.name),
            None => self.name.clone(),
        };
        let label = format!("{} — {display_name}", self.code);
        let detail = extras
            .into_iter()
            .skip(1)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let choice = Choice::new(label, self.code.clone());
        if detail.is_empty() {
            choice
        } else {
            choice.detail(detail)
        }
    }
}

/// Minor-unit lookup map keyed by ISO 4217 currency code.
pub(super) type UnitsMap = BTreeMap<String, MinorUnits>;

impl Pages {
    /// Reads the company's book currency and decimal places from Ledger.
    pub(super) async fn book_currency(&self, db: &Db, scope: &Scope) -> Option<BookCurrency> {
        let company = scope.current_company()?.get();
        let book = self.ledger.get_book(db, scope, company).await.ok()?;
        Some(BookCurrency {
            code: book.currency_code,
            minor_units: book.minor_units,
        })
    }

    /// Reads all active Core Currencies (tenant-used first) from
    /// `finance.ledger.book.currencies`.
    pub(super) async fn currency_options(
        &self,
        db: &mut Db,
        scope: &Scope,
        book: Option<&BookCurrency>,
    ) -> CurrencyOptions {
        let Some(company) = scope.current_company().map(|c| c.get()) else {
            return CurrencyOptions::default();
        };
        let mut options = CurrencyOptions::default();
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
            options.reference = value["result"]["reference"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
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
                    let common_names = item["common_names"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect();
                    options.currencies.push(CurrencyOption {
                        code: code.to_owned(),
                        name: name.to_owned(),
                        common_names,
                        minor_units: units,
                    });
                }
            }
        }
        if !options.unavailable() && options.currencies.is_empty() {
            if let Some(b) = book {
                options.currencies.push(CurrencyOption {
                    code: b.code.clone(),
                    name: b.code.clone(),
                    common_names: vec![],
                    minor_units: b.minor_units,
                });
            }
        }
        options
    }

    /// Builds a currency-code -> minor-units map for formatting amounts.
    pub(super) async fn units_map(
        &self,
        db: &mut Db,
        scope: &Scope,
        book: Option<&BookCurrency>,
    ) -> UnitsMap {
        let mut map = UnitsMap::new();
        for opt in self.currency_options(db, scope, book).await.currencies {
            map.insert(opt.code, opt.minor_units);
        }
        if let Some(b) = book {
            map.entry(b.code.clone()).or_insert(b.minor_units);
        }
        map
    }

    /// Resolves the minor units for a bank account's currency code.
    pub(super) async fn account_minor_units(
        &self,
        db: &mut Db,
        scope: &Scope,
        book: Option<&BookCurrency>,
        code: &str,
    ) -> MinorUnits {
        let map = self.units_map(db, scope, book).await;
        minor_units_for(&map, book, code)
    }

    /// Looks up the Ledger spot exchange rate for `from_currency -> to_currency`
    /// on or before `as_of_date`.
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

/// Resolves minor units for a currency code from a loaded map.
pub(super) fn minor_units_for(
    units_map: &UnitsMap,
    book: Option<&BookCurrency>,
    code: &str,
) -> MinorUnits {
    units_map
        .get(code)
        .copied()
        .or_else(|| {
            book.filter(|book| book.code == code)
                .map(|book| book.minor_units)
        })
        .unwrap_or_else(|| MinorUnits::new(i64::from(MinorUnits::MAX)).unwrap())
}

/// Formats a `Money` value with its currency's decimal places and currency code.
pub(super) fn format_amount(
    amount: Money,
    units: Option<MinorUnits>,
    currency_code: &str,
) -> String {
    let text = units.map_or_else(|| amount.to_string(), |u| amount.display(u));
    if currency_code.is_empty() {
        text
    } else {
        format!("{text} {currency_code}")
    }
}

/// Formats a decimal amount with its currency's decimal places and currency code.
pub(super) fn format_decimal(
    value: Decimal,
    units: Option<MinorUnits>,
    currency_code: &str,
) -> String {
    let text = Money::display_decimal(value, units);
    if currency_code.is_empty() {
        text
    } else {
        format!("{text} {currency_code}")
    }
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
    let txn = txn_units.map_or_else(|| txn_amount.to_string(), |u| txn_amount.display(u));
    if txn_currency == book_currency || book_currency.is_empty() {
        if include_book_code && !txn_currency.is_empty() {
            format!("{txn} {txn_currency}")
        } else {
            txn
        }
    } else {
        let func = book_units.map_or_else(|| func_amount.to_string(), |u| func_amount.display(u));
        format!("{txn} {txn_currency} ({func} {book_currency})")
    }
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

/// Renders a currency badge for headers and list cells.
pub(super) fn currency_badge(code: &str, foreign: bool) -> Result<Html> {
    render(Badge {
        kind: if foreign {
            BadgeKind::Neutral
        } else {
            BadgeKind::Plain
        },
        dot: false,
        class: "",
        body: Html::text(code),
    })
}

/// Renders an error alert naming unresolved ledger entries posted in another
/// currency on this bank account's ledger account, or empty HTML when none.
pub(super) fn currency_mismatch_alert(
    id: &str,
    bank_currency: &str,
    mismatches: &[CurrencyMismatchItem],
) -> Result<Html> {
    if mismatches.is_empty() {
        return Ok(Html::EMPTY);
    }
    let shown: String = mismatches
        .iter()
        .take(5)
        .map(|item| {
            format!(
                "Entry {} ({})",
                item.entry_number,
                item.currencies.join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let more = if mismatches.len() > 5 {
        format!(" and {} more", mismatches.len() - 5)
    } else {
        String::new()
    };
    let text = format!(
        "{} on this bank account's ledger account {} posted in a currency other than {bank_currency}: {shown}{more}. Reverse or correct {} before finalising.",
        if mismatches.len() == 1 {
            "1 ledger entry"
        } else {
            "Ledger entries"
        },
        if mismatches.len() == 1 { "is" } else { "are" },
        if mismatches.len() == 1 { "it" } else { "them" },
    );
    render(Alert {
        kind: StatusKind::Error,
        id,
        body: Html::text(&text),
        ..Alert::default()
    })
}
