//! Ledger setup proposals and exchange-rate feed settings, edited through Base
//! Settings or the ledger's reviewed operations. A proposal never creates
//! accounts, and feed URLs are fixed in code (never free-text settings).
use crate::{exchange_rates, MANAGE_EXCHANGE_RATES, MANAGE_TEMPLATES, MODULE};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_settings::{
    Definition, Editor, ScopeKind, Setting, TenantAdmin, Validator, ValueType, DEFINITIONS,
    TENANT_ADMIN,
};
use serde_json::{json, Value};

pub(crate) const DEFAULT_TEMPLATE: &str = "finance.ledger.default_chart_template";
pub(crate) const FEED_SOURCE: &str = "finance.ledger.exchange_rate_feed.source";
pub(crate) const FEED_RATE_TYPE: &str = "finance.ledger.exchange_rate_feed.rate_type";
pub(crate) const FEED_CURRENCIES: &str = "finance.ledger.exchange_rate_feed.currencies";

const FEED_SCOPES: &[ScopeKind] = &[ScopeKind::Tenant, ScopeKind::Company];

macro_rules! define {
    ($key:expr, $label:expr, $help:expr) => {
        inventory::submit! { Contribution::new(DEFINITIONS, $key,
            Provenance { module: MODULE, source: file!(), line: line!() },
            &Setting::Definition(Definition {
                value_type: ValueType::String, scopes: &[ScopeKind::Global, ScopeKind::Tenant],
                default: || Value::Null, nullable: true, encrypted: false,
                minimum: None, maximum: None,
                validator: Some(Validator {
                    accepts: |value| value.is_null() || value.as_str().is_some_and(|key| !key.is_empty() && key.len() <= 100),
                    message: "Choose a starter template key, or clear the proposal",
                }),
                editor: Some(Editor { group: "Ledger", label: $label, help: $help,
                    capability: Some(MANAGE_TEMPLATES), reveal_duration_ms: 5_000 }),
            })) }
    };
}
define!(
    DEFAULT_TEMPLATE,
    "Proposed starter chart",
    "A starter template key proposed for new books. Set a bundled key globally, or a bundled or saved key for this tenant. Application requires a separate preview and confirmation. Clear to propose none."
);

macro_rules! define_feed {
    ($key:expr, $default:expr, $nullable:expr, $label:expr, $help:expr, $validator:expr) => {
        inventory::submit! { Contribution::new(DEFINITIONS, $key,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Setting::Definition(Definition {
            value_type: ValueType::String,
            scopes: FEED_SCOPES,
            default: $default,
            nullable: $nullable,
            encrypted: false,
            minimum: None,
            maximum: None,
            validator: Some($validator),
            editor: Some(Editor {
                group: "Ledger",
                label: $label,
                help: $help,
                capability: Some(MANAGE_EXCHANGE_RATES),
                reveal_duration_ms: 5_000,
            }),
        })) }
        inventory::submit! { Contribution::new(TENANT_ADMIN, $key,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &TenantAdmin) }
    };
}

define_feed!(
    FEED_SOURCE,
    || json!("auto"),
    false,
    "Exchange-rate feed source",
    "Public rate feed used for automatic exchange-rate sync: auto (Bank Negara Malaysia for MYR books, European Central Bank via Frankfurter for other book currencies), bnm, ecb, or off to stop importing public rates.",
    Validator {
        accepts: |value| value.as_str().is_some_and(exchange_rates::valid_feed_source),
        message: "Choose auto, bnm, ecb, off, or a registered feed",
    }
);

define_feed!(
    FEED_RATE_TYPE,
    || json!("spot"),
    false,
    "Exchange-rate feed rate type",
    "Active company exchange rate type code populated by the exchange-rate feed (for example spot).",
    Validator {
        accepts: |value| value.as_str().is_some_and(exchange_rates::valid_feed_rate_type),
        message: "Must be a valid lowercase rate type code (for example spot)",
    }
);

define_feed!(
    FEED_CURRENCIES,
    || json!(""),
    true,
    "Exchange-rate feed currencies",
    "Optional comma-separated ISO 4217 currency codes to import (for example USD, SGD, EUR). Leave blank to import every active currency the feed quotes.",
    Validator {
        accepts: |value| {
            value.is_null()
                || value
                    .as_str()
                    .is_some_and(exchange_rates::valid_feed_currencies)
        },
        message: "Enter comma-separated 3-letter ISO currency codes (for example USD, SGD, EUR), or leave blank for all",
    }
);
