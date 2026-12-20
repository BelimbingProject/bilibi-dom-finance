//! Built-in public exchange-rate feed adapters (Bank Negara Malaysia and
//! European Central Bank via Frankfurter).
//!
//! URLs are fixed constants — never free-text settings — and every request runs
//! through `bilibi_integration::Integration::send` with `Outgoing::public_https()`,
//! a 15-second timeout and a 512 KiB response cap. JSON numeric literals are
//! extracted as exact text before parsing into `rust_decimal::Decimal` so `f64`
//! rounding never touches an exchange rate.
use super::{FeedError, FeedFuture, RateFeed, RateFeedEntry, RateQuote, RATE_FEEDS};
use crate::exchange_rates::{valid_currency_shape, validate_rate_value, EXCHANGE_RATE_PLACES};
use crate::MODULE;
use bilibi_integration::{Call, Failure, Integration, Origin, Outgoing};
use bilibi_module_registry::{Contribution, Provenance};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::Value;
use std::time::Duration;

const BNM_URL: &str = "https://api.bnm.gov.my/public/exchange-rate";
const BNM_ACCEPT: &str = "application/vnd.BNM.API.v1+json";
const FRANKFURTER_URL: &str = "https://api.frankfurter.dev/v1/latest";
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_BODY_BYTES: u64 = 512 * 1024;
const MAX_UNIT: u32 = 1_000_000;

/// Bank Negara Malaysia public exchange-rate feed (`MYR` book currency,
/// `middle_rate`, handling `unit: 1` and `unit: 100` via exact `Decimal` division).
pub struct BnmFeed;

/// European Central Bank reference rates via Frankfurter (`https://api.frankfurter.dev/v1/latest`),
/// supporting non-MYR (and MYR) book currencies.
pub struct EcbFeed;

static BNM: BnmFeed = BnmFeed;
static ECB: EcbFeed = EcbFeed;

inventory::submit! {
    Contribution::new(
        RATE_FEEDS,
        "finance/ledger/bnm",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &RateFeedEntry { feed: &BNM },
    )
}
inventory::submit! {
    Contribution::new(
        RATE_FEEDS,
        "finance/ledger/ecb",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &RateFeedEntry { feed: &ECB },
    )
}

impl RateFeed for BnmFeed {
    fn code(&self) -> &'static str {
        "bnm"
    }

    fn label(&self) -> &'static str {
        "BNM"
    }

    fn supports_book_currency(&self, book_currency: &str) -> bool {
        book_currency.eq_ignore_ascii_case("MYR")
    }

    fn fetch<'a>(
        &'a self,
        integration: &'a Integration,
        origin: Origin<'a>,
        company_id: i64,
        book_currency: &'a str,
        today_utc: Date,
    ) -> FeedFuture<'a> {
        Box::pin(async move {
            if !self.supports_book_currency(book_currency) {
                return Err(FeedError::UnsupportedBookCurrency);
            }
            let call = Call {
                system: "bnm".into(),
                operation: "exchange_rates.fetch".into(),
                owner_type: Some(MODULE.into()),
                owner_id: Some(company_id),
                ..Call::default()
            };
            let request = Outgoing::get(BNM_URL)
                .header("Accept", BNM_ACCEPT)
                .public_https()
                .timeout(FETCH_TIMEOUT)
                .max_body_bytes(MAX_BODY_BYTES);
            let body = send_and_read(integration, origin, &call, request).await?;
            parse_bnm_payload(&body, today_utc)
        })
    }
}

impl RateFeed for EcbFeed {
    fn code(&self) -> &'static str {
        "ecb"
    }

    fn label(&self) -> &'static str {
        "ECB"
    }

    fn supports_book_currency(&self, book_currency: &str) -> bool {
        valid_currency_shape(book_currency, "to_currency").is_ok()
    }

    fn fetch<'a>(
        &'a self,
        integration: &'a Integration,
        origin: Origin<'a>,
        company_id: i64,
        book_currency: &'a str,
        today_utc: Date,
    ) -> FeedFuture<'a> {
        Box::pin(async move {
            let book = valid_currency_shape(book_currency, "to_currency")
                .map_err(|_| FeedError::UnsupportedBookCurrency)?;
            let url = format!("{FRANKFURTER_URL}?base={book}");
            let call = Call {
                system: "frankfurter".into(),
                operation: "exchange_rates.fetch".into(),
                owner_type: Some(MODULE.into()),
                owner_id: Some(company_id),
                ..Call::default()
            };
            let request = Outgoing::get(url)
                .header("Accept", "application/json")
                .public_https()
                .timeout(FETCH_TIMEOUT)
                .max_body_bytes(MAX_BODY_BYTES);
            let body = send_and_read(integration, origin, &call, request).await?;
            parse_ecb_payload(&body, &book, today_utc)
        })
    }
}

async fn send_and_read(
    integration: &Integration,
    origin: Origin<'_>,
    call: &Call,
    request: Outgoing,
) -> std::result::Result<Vec<u8>, FeedError> {
    match integration.send(origin, call, request).await {
        Ok(reply) if (200..300).contains(&reply.status) => Ok(reply.body),
        Ok(reply) if reply.status == 429 || reply.status >= 500 => {
            Err(FeedError::Transient("http_unavailable"))
        }
        Ok(_) => Err(FeedError::Malformed("http_rejected")),
        Err(Failure::Transport { class, .. }) => Err(FeedError::Transient(class)),
        Err(Failure::Invalid) => Err(FeedError::Malformed("invalid_request")),
        Err(Failure::Unrecorded) => Err(FeedError::Transient("unrecorded")),
    }
}

/// Validates RFC 8259 JSON and quotes every bare JSON number token outside
/// string literals so `serde_json` never converts a decimal literal through `f64`.
fn parse_exact_json(bytes: &[u8]) -> std::result::Result<Value, FeedError> {
    serde_json::from_slice::<serde::de::IgnoredAny>(bytes)
        .map_err(|_| FeedError::Malformed("invalid_json"))?;
    let mut rewritten = Vec::with_capacity(bytes.len() + 64);
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            rewritten.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            rewritten.push(b);
            i += 1;
            continue;
        }
        if b == b'-' || b.is_ascii_digit() {
            rewritten.push(b'"');
            while i < bytes.len()
                && matches!(bytes[i], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
            {
                rewritten.push(bytes[i]);
                i += 1;
            }
            rewritten.push(b'"');
            continue;
        }
        rewritten.push(b);
        i += 1;
    }
    serde_json::from_slice(&rewritten).map_err(|_| FeedError::Malformed("invalid_json"))
}

fn parse_exact_decimal(value: &Value) -> Option<Decimal> {
    let raw = value.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.contains(['e', 'E']) {
        Decimal::from_scientific(raw).ok()
    } else {
        Decimal::from_str_exact(raw).ok()
    }
}

fn parse_positive_unit(value: &Value) -> Option<u32> {
    let raw = value.as_str()?.trim();
    let unit: u32 = raw.parse().ok()?;
    (1..=MAX_UNIT).contains(&unit).then_some(unit)
}

fn date_not_future(effective_date: Date, today_utc: Date) -> bool {
    let max_date = today_utc.tomorrow().unwrap_or(today_utc);
    effective_date <= max_date
}

/// Parses a Bank Negara Malaysia `/public/exchange-rate` JSON payload into
/// exact `Decimal` quotes denominated in `MYR` (`1 foreign = rate MYR`).
///
/// Quotes with missing `middle_rate`, malformed currency codes, non-positive
/// rates, invalid units or future dates (`> today_utc + 1 day`) are skipped.
pub fn parse_bnm_payload(
    bytes: &[u8],
    today_utc: Date,
) -> std::result::Result<Vec<RateQuote>, FeedError> {
    let doc = parse_exact_json(bytes)?;
    let rows = doc
        .get("data")
        .and_then(Value::as_array)
        .ok_or(FeedError::Malformed("missing_data_array"))?;
    let mut quotes = Vec::with_capacity(rows.len());
    for entry in rows {
        let Some(code_raw) = entry.get("currency_code").and_then(Value::as_str) else {
            continue;
        };
        let Ok(from_currency) = valid_currency_shape(code_raw, "from_currency") else {
            continue;
        };
        if from_currency == "MYR" {
            continue;
        }
        let Some(unit) = entry.get("unit").and_then(parse_positive_unit) else {
            continue;
        };
        let Some(rate_obj) = entry.get("rate").and_then(Value::as_object) else {
            continue;
        };
        let Some(date_raw) = rate_obj.get("date").and_then(Value::as_str) else {
            continue;
        };
        let Ok(effective_date) = date_raw.trim().parse::<Date>() else {
            continue;
        };
        if !date_not_future(effective_date, today_utc) {
            continue;
        }
        let Some(middle_raw) = rate_obj.get("middle_rate").and_then(parse_exact_decimal) else {
            continue;
        };
        if middle_raw <= Decimal::ZERO {
            continue;
        }
        let Some(per_one) = middle_raw.checked_div(Decimal::from(unit)) else {
            continue;
        };
        let rounded = per_one.round_dp(EXCHANGE_RATE_PLACES).normalize();
        let Ok(rate) = validate_rate_value(rounded) else {
            continue;
        };
        quotes.push(RateQuote {
            from_currency,
            to_currency: "MYR".into(),
            effective_date,
            rate,
            source: format!("feed:bnm ({effective_date})"),
        });
    }
    Ok(quotes)
}

/// Parses a Frankfurter / ECB `/v1/latest?base=<BOOK>` JSON payload into exact
/// `Decimal` quotes (`1 foreign = rate book_currency`).
///
/// Frankfurter quotes `1 base = r foreign`, so each entry is inverted using
/// exact `Decimal` division rounded to 12 decimal places.
pub fn parse_ecb_payload(
    bytes: &[u8],
    book_currency: &str,
    today_utc: Date,
) -> std::result::Result<Vec<RateQuote>, FeedError> {
    let book = valid_currency_shape(book_currency, "to_currency")
        .map_err(|_| FeedError::UnsupportedBookCurrency)?;
    let doc = parse_exact_json(bytes)?;
    let base = doc
        .get("base")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_uppercase())
        .ok_or(FeedError::Malformed("missing_base"))?;
    if base != book {
        return Err(FeedError::Malformed("base_mismatch"));
    }
    let effective_date = doc
        .get("date")
        .and_then(Value::as_str)
        .and_then(|s| s.trim().parse::<Date>().ok())
        .ok_or(FeedError::Malformed("missing_date"))?;
    if !date_not_future(effective_date, today_utc) {
        return Ok(Vec::new());
    }
    let rates = doc
        .get("rates")
        .and_then(Value::as_object)
        .ok_or(FeedError::Malformed("missing_rates"))?;
    let mut quotes = Vec::with_capacity(rates.len());
    for (code_raw, val) in rates {
        let Ok(from_currency) = valid_currency_shape(code_raw, "from_currency") else {
            continue;
        };
        if from_currency == book {
            continue;
        }
        let Some(per_book) = parse_exact_decimal(val) else {
            continue;
        };
        if per_book <= Decimal::ZERO {
            continue;
        }
        let Some(inverted) = Decimal::ONE.checked_div(per_book) else {
            continue;
        };
        let rounded = inverted.round_dp(EXCHANGE_RATE_PLACES).normalize();
        let Ok(rate) = validate_rate_value(rounded) else {
            continue;
        };
        quotes.push(RateQuote {
            from_currency,
            to_currency: book.clone(),
            effective_date,
            rate,
            source: format!("feed:ecb ({effective_date})"),
        });
    }
    Ok(quotes)
}
