//! Configurable scheduled and on-demand public exchange-rate feeds for
//! `finance/ledger` (`finance_ledger_exchange_rates`).
//!
//! Feeds implement the vendor-neutral [`RateFeed`] trait and are registered in
//! [`RATE_FEEDS`]. Built-in providers use fixed public HTTPS endpoints through
//! `base/integration` (`Outgoing::public_https()`) — never a free-text URL
//! setting — and every recorded rate goes through [`crate::Ledger::record_exchange_rate_on`]
//! with `MutationBoundary` audit, Core Currency checks, existing-slot skipping
//! and >50% deviation guarding.
mod operations;
mod providers;
mod sync;

pub use providers::{parse_bnm_payload, parse_ecb_payload, BnmFeed, EcbFeed};
pub(crate) use sync::{schedule_service, sync_service, SCHEDULE_SERVICE, SYNC_SERVICE};

use crate::{configuration, LedgerError, Result, MODULE};
use bilibi_agent_api::OperationClient;
use bilibi_database::Error;
use bilibi_integration::{Integration, Origin};
use bilibi_module_registry::{Catalog, Consumer, Entry, RegistryError, Services};
use bilibi_party_ids::OrganisationId;
use bilibi_queue::Queue;
use bilibi_schedule::Schedule;
use bilibi_settings::{Settings, Target};
use bilibi_tenancy::Scope;
use jiff::{civil::Date, tz::TimeZone, Timestamp};
use rust_decimal::Decimal;
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    pin::Pin,
    sync::{Arc, OnceLock},
};

/// System principal used by the daily each-tenant exchange-rate feed schedule.
pub const FEED_PRINCIPAL: &str = "ledger-exchange-rate-feed";
/// Queue worker and Schedule key for the daily each-tenant exchange-rate feed.
pub const SCHEDULE_KEY: &str = "finance/ledger/exchange-rate-feed";
pub(crate) const SCHEDULE_WORKER_ID: &str = SCHEDULE_KEY;
/// Queue worker for on-demand single-company sync (`Queue::enqueue_for`).
pub(crate) const SYNC_WORKER_ID: &str = "finance/ledger/exchange-rate-feed-sync";
/// Catalog key where [`RateFeedEntry`] providers register themselves.
pub const RATE_FEEDS: &str = "finance/ledger.rate_feeds";

const DEFAULT_SOURCE: &str = "auto";
/// Source value that switches the public feed off for a tenant or company.
const SOURCE_OFF: &str = "off";
const DEFAULT_RATE_TYPE: &str = "spot";
const CURRENCIES_SETTING_MAX: usize = 200;

/// One parsed, vendor-neutral exchange-rate quote (`1 from_currency = rate to_currency`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RateQuote {
    pub from_currency: String,
    pub to_currency: String,
    pub effective_date: Date,
    pub rate: Decimal,
    pub source: String,
}

/// Failure class from fetching or parsing an external exchange-rate feed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FeedError {
    #[error("The selected exchange-rate feed does not support this book currency")]
    UnsupportedBookCurrency,
    #[error("Exchange-rate feed is temporarily unavailable ({0})")]
    Transient(&'static str),
    #[error("Exchange-rate feed returned an unexpected response ({0})")]
    Malformed(&'static str),
}

pub type FeedFuture<'a> =
    Pin<Box<dyn Future<Output = std::result::Result<Vec<RateQuote>, FeedError>> + Send + 'a>>;

/// Vendor-neutral public exchange-rate feed adapter.
pub trait RateFeed: Send + Sync {
    /// Stable lowercase identifier used in `finance.ledger.exchange_rate_feed.source`.
    fn code(&self) -> &'static str;
    /// Short human label shown in status summaries and toast messages.
    fn label(&self) -> &'static str;
    /// Whether this feed can quote foreign currencies into `book_currency`.
    fn supports_book_currency(&self, book_currency: &str) -> bool;
    /// Fetches and parses the latest quotes for `book_currency` using `Integration::send`.
    fn fetch<'a>(
        &'a self,
        integration: &'a Integration,
        origin: Origin<'a>,
        company_id: i64,
        book_currency: &'a str,
        today_utc: Date,
    ) -> FeedFuture<'a>;
}

/// Contribution payload submitted to [`RATE_FEEDS`].
pub struct RateFeedEntry {
    pub feed: &'static dyn RateFeed,
}

fn valid_code(code: &str) -> bool {
    let bytes = code.as_bytes();
    !code.is_empty()
        && code.len() <= 32
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

fn validate_feeds(entries: &[Entry]) -> bilibi_module_registry::Result<()> {
    let mut seen = BTreeSet::new();
    for entry in entries {
        let def = entry.get::<RateFeedEntry>()?;
        let code = def.feed.code();
        if code == DEFAULT_SOURCE
            || code == SOURCE_OFF
            || !valid_code(code)
            || def.feed.label().trim().is_empty()
        {
            return Err(RegistryError::Contribution(format!(
                "invalid exchange-rate feed {} at {}:{}",
                entry.id, entry.provenance.source, entry.provenance.line
            )));
        }
        if !seen.insert(code) {
            return Err(RegistryError::Contribution(format!(
                "duplicate exchange-rate feed code {code}"
            )));
        }
    }
    Ok(())
}
inventory::submit! { Consumer::new::<RateFeedEntry>(RATE_FEEDS, MODULE, validate_feeds) }

pub(crate) struct Bound {
    pub queue: Arc<Queue>,
    pub settings: Arc<Settings>,
    pub schedule: Arc<Schedule>,
    pub feeds: BTreeMap<&'static str, &'static dyn RateFeed>,
}

static BOUND: OnceLock<Bound> = OnceLock::new();

pub(crate) fn bind(services: &Services) -> bilibi_module_registry::Result<()> {
    let catalog = Catalog::discover(&bilibi_module_registry::discover()?)?;
    let mut feeds = BTreeMap::new();
    for entry in catalog.entries::<RateFeedEntry>(RATE_FEEDS)? {
        let feed = entry.get::<RateFeedEntry>()?.feed;
        feeds.insert(feed.code(), feed);
    }
    BOUND
        .set(Bound {
            queue: services.get(bilibi_queue::SERVICE)?,
            settings: services.get("base/settings.store")?,
            schedule: services.get("base/schedule.store")?,
            feeds,
        })
        .map_err(|_| RegistryError::Service("duplicate ledger exchange-rate feed binding".into()))
}

pub(crate) fn bound() -> Result<&'static Bound> {
    BOUND
        .get()
        .ok_or_else(|| LedgerError::Failed(Error::Internal))
}

pub(crate) fn today_utc() -> Date {
    // company-day: the feed's own bound, with a day added for every zone ahead of UTC.
    Timestamp::now().to_zoned(TimeZone::UTC).date()
}

/// Whether the configured source switches the public feed off.
fn switched_off(raw: &str) -> bool {
    raw.trim().eq_ignore_ascii_case(SOURCE_OFF)
}

/// Validates `finance.ledger.exchange_rate_feed.source`.
pub(crate) fn valid_source(raw: &str) -> bool {
    let code = raw.trim().to_ascii_lowercase();
    if matches!(code.as_str(), "auto" | "bnm" | "ecb") || code == SOURCE_OFF {
        return true;
    }
    BOUND
        .get()
        .is_some_and(|b| b.feeds.contains_key(code.as_str()))
}

/// Validates `finance.ledger.exchange_rate_feed.rate_type`.
pub(crate) fn valid_rate_type(raw: &str) -> bool {
    valid_code(&raw.trim().to_ascii_lowercase())
}

/// Validates `finance.ledger.exchange_rate_feed.currencies`.
pub(crate) fn valid_currencies(raw: &str) -> bool {
    parse_currencies_setting(raw).is_some()
}

/// Parses an optional comma-separated list of 3-letter ISO 4217 codes.
/// Returns `Some(empty)` when blank (meaning all currencies from the feed).
pub(crate) fn parse_currencies_setting(raw: &str) -> Option<BTreeSet<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(BTreeSet::new());
    }
    if trimmed.chars().count() > CURRENCIES_SETTING_MAX {
        return None;
    }
    let mut out = BTreeSet::new();
    for part in trimmed.split(',') {
        let code = part.trim().to_ascii_uppercase();
        if code.is_empty() {
            continue;
        }
        if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
            return None;
        }
        out.insert(code);
    }
    Some(out)
}

/// Effective exchange-rate feed settings for one company.
#[derive(Clone, Debug)]
pub(crate) struct FeedSettings {
    pub source: String,
    pub rate_type: String,
    pub currencies: BTreeSet<String>,
}

pub(crate) async fn load_settings(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
) -> Result<FeedSettings> {
    let settings = &bound()?.settings;
    let org = OrganisationId::new(company_id).map_err(|_| LedgerError::InvalidOption)?;
    let target = Target::Company(org);

    let source = settings
        .get(client, scope, target, configuration::FEED_SOURCE)
        .await?
        .value
        .as_str()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_SOURCE.into());

    let rate_type = settings
        .get(client, scope, target, configuration::FEED_RATE_TYPE)
        .await?
        .value
        .as_str()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_RATE_TYPE.into());

    let raw_currencies = settings
        .get(client, scope, target, configuration::FEED_CURRENCIES)
        .await?
        .value
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let currencies = parse_currencies_setting(&raw_currencies).unwrap_or_default();

    Ok(FeedSettings {
        source,
        rate_type,
        currencies,
    })
}

/// Resolves the concrete [`RateFeed`] for a company's configured source and book currency.
pub(crate) fn resolve_feed(
    source_setting: &str,
    book_currency: &str,
) -> Option<&'static dyn RateFeed> {
    if switched_off(source_setting) {
        return None;
    }
    let feeds = &BOUND.get()?.feeds;
    let code = if source_setting.eq_ignore_ascii_case(DEFAULT_SOURCE) {
        if book_currency.eq_ignore_ascii_case("MYR") {
            "bnm"
        } else {
            "ecb"
        }
    } else {
        source_setting
    };
    feeds.get(code).copied()
}

/// Summary of one company's feed application.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CompanySyncSummary {
    pub recorded: usize,
    pub skipped_existing: usize,
    pub skipped_filtered: usize,
    pub skipped_invalid: usize,
    pub skipped_deviation: usize,
    pub warnings: Vec<String>,
}
