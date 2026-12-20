//! Company-scoped exchange rate types and append-only dated exchange rates.
//!
//! Rate types are company configuration (such as `spot` or `closing`); codes
//! are permanent and types are deactivated rather than deleted. Exchange rates
//! are strictly append-only: each `(company, rate_type, from_currency,
//! to_currency, effective_date)` slot has at most one initial row, and any
//! correction appends a superseding row carrying a mandatory reason. Both
//! tables are exported in [`crate::Ledger::evidence_page`] and currency codes
//! are checked against Core Currency (`core/currency`).
mod feed;
mod store;
mod validation;

pub(crate) use feed::{
    bind as feed_bind, schedule_service, sync_service, valid_currencies as valid_feed_currencies,
    valid_rate_type as valid_feed_rate_type, valid_source as valid_feed_source, SCHEDULE_SERVICE,
    SYNC_SERVICE,
};
pub use feed::{
    parse_bnm_payload, parse_ecb_payload, BnmFeed, EcbFeed, FeedError, FeedFuture, RateFeed,
    RateFeedEntry, RateQuote, FEED_PRINCIPAL, RATE_FEEDS, SCHEDULE_KEY as FEED_SCHEDULE_KEY,
};
pub(crate) use store::{
    find_rate, find_type_by_id, history_for_slot, list_rates, list_types, lookup_rate,
};
pub(crate) use validation::{
    parse_rate_text, valid_currency_shape, validate_new_rate, validate_new_type,
    validate_rate_value, validate_supersede, validate_type_change,
};
use validation::{ValidRateType, ValidRateTypeChange};

use crate::{
    agent_operations, as_text, currency, join, people, Ledger, LedgerError, Result,
    MANAGE_EXCHANGE_RATES, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Db, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use jiff::{civil::Date, Timestamp};
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::{json, Value};

/// Maximum fractional places stored in `numeric(30, 12)`.
pub const EXCHANGE_RATE_PLACES: u32 = 12;

fn as_decimal_text<S: serde::Serializer>(
    value: &Decimal,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_str(&value.normalize())
}

/// One company-configured exchange rate type (for example `spot` or `closing`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExchangeRateType {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub active: bool,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub created_at: Timestamp,
    #[serde(serialize_with = "as_text")]
    pub updated_at: Timestamp,
}

/// Input for [`Ledger::create_exchange_rate_type`].
#[derive(Clone, Debug)]
pub struct NewExchangeRateType {
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub active: bool,
}
impl NewExchangeRateType {
    pub fn new(code: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            name: name.into(),
            description: None,
            active: true,
        }
    }
    pub fn described(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// Input for [`Ledger::update_exchange_rate_type`]. Code never changes.
#[derive(Clone, Debug, Default)]
pub struct ExchangeRateTypeChange {
    pub name: Option<String>,
    pub description: Option<Option<String>>,
    pub active: Option<bool>,
}

/// One immutable dated exchange rate row (`1 from_currency = rate to_currency`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExchangeRate {
    pub id: i64,
    pub rate_type_id: i64,
    pub rate_type_code: String,
    pub rate_type_name: String,
    pub from_currency: String,
    pub to_currency: String,
    #[serde(serialize_with = "as_text")]
    pub effective_date: Date,
    #[serde(serialize_with = "as_decimal_text")]
    pub rate: Decimal,
    pub source: Option<String>,
    pub note: Option<String>,
    pub supersedes_rate_id: Option<i64>,
    pub supersede_reason: Option<String>,
    pub superseded_by_rate_id: Option<i64>,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "as_text")]
    pub recorded_at: Timestamp,
}
impl ExchangeRate {
    /// Whether no later revision has superseded this row.
    pub fn is_current(&self) -> bool {
        self.superseded_by_rate_id.is_none()
    }
}

/// Input for [`Ledger::record_exchange_rate`].
#[derive(Clone, Debug)]
pub struct NewExchangeRate {
    pub rate_type: String,
    pub from_currency: String,
    pub to_currency: String,
    pub effective_date: Date,
    pub rate: Decimal,
    pub source: Option<String>,
    pub note: Option<String>,
}

/// Input for [`Ledger::supersede_exchange_rate`].
#[derive(Clone, Debug)]
pub struct SupersedeExchangeRate {
    pub rate: Decimal,
    pub source: Option<String>,
    pub note: Option<String>,
    pub reason: String,
}

/// Filters for [`Ledger::list_exchange_rates`].
#[derive(Clone, Debug, Default)]
pub struct ExchangeRateQuery {
    pub rate_type: Option<String>,
    pub from_currency: Option<String>,
    pub to_currency: Option<String>,
    pub from_date: Option<Date>,
    pub to_date: Option<Date>,
    pub include_superseded: bool,
    pub limit: Option<u32>,
    /// Descending cursor `(effective_date, id)` of the last row already read.
    pub after: Option<(Date, i64)>,
}

/// The resolved exchange rate for a currency pair and rate type on a date.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EffectiveExchangeRate {
    pub company_id: i64,
    pub from_currency: String,
    pub to_currency: String,
    pub rate_type: String,
    pub rate_type_id: Option<i64>,
    pub rate_type_name: Option<String>,
    #[serde(serialize_with = "as_text")]
    pub as_of_date: Date,
    #[serde(serialize_with = "as_text")]
    pub effective_date: Date,
    #[serde(serialize_with = "as_decimal_text")]
    pub rate: Decimal,
    pub rate_id: Option<i64>,
    pub source: Option<String>,
    pub note: Option<String>,
    pub identity: bool,
    pub through_rate_id: Option<i64>,
}

fn rate_type_change(id: i64, old: Value, new: Value) -> Change {
    Change {
        kind: "finance.ledger.exchange_rate_type".into(),
        id,
        old,
        new,
    }
}

fn rate_change(id: i64, new: Value) -> Change {
    Change {
        kind: "finance.ledger.exchange_rate".into(),
        id,
        old: Value::Null,
        new,
    }
}

impl Ledger {
    /// Lists the company's exchange rate types in code order (`finance.ledger.view`).
    pub async fn list_exchange_rate_types(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<ExchangeRateType>> {
        let client = db.get().await.map_err(Error::from)?;
        agent_operations::authorize_on(&**client, scope, company_id, VIEW).await?;
        list_types(&**client, scope.tenant(), company_id, false).await
    }

    /// The company's exchange rate types on the caller's connection
    /// (`finance.ledger.view`), including inside a sibling write.
    pub async fn list_exchange_rate_types_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<ExchangeRateType>> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        list_types(client, scope.tenant(), company_id, false).await
    }

    /// Creates a company exchange rate type (`finance.ledger.exchange-rates.manage`).
    pub async fn create_exchange_rate_type(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewExchangeRateType,
    ) -> Result<ExchangeRateType> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_EXCHANGE_RATES],
                "finance.ledger.create_exchange_rate_type",
            )
            .await?;
        let created = Self::create_exchange_rate_type_on(&mut tx, scope, company_id, new).await?;
        tx.commit().await?;
        Ok(created)
    }

    pub(crate) async fn create_exchange_rate_type_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewExchangeRateType,
    ) -> Result<ExchangeRateType> {
        join(tx, scope, company_id, MANAGE_EXCHANGE_RATES).await?;
        let tenant = scope.tenant();
        let valid = validate_new_type(tx.sql(), tenant, company_id, new)
            .await?
            .map_err(LedgerError::Invalid)?;
        let (actor, impersonator) = people(scope);
        let created = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let row =
                        store::insert_type(sql, tenant, company_id, actor, impersonator, &valid)
                            .await?;
                    let change = rate_type_change(row.id, Value::Null, json!(&row));
                    Ok((row, vec![change]))
                })
            })
            .await?;
        Ok(created)
    }

    /// Updates a company exchange rate type's label, description or active state
    /// (`finance.ledger.exchange-rates.manage`). Code never changes.
    pub async fn update_exchange_rate_type(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        rate_type_id: i64,
        change: &ExchangeRateTypeChange,
    ) -> Result<ExchangeRateType> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_EXCHANGE_RATES],
                "finance.ledger.update_exchange_rate_type",
            )
            .await?;
        let updated =
            Self::update_exchange_rate_type_on(&mut tx, scope, company_id, rate_type_id, change)
                .await?;
        tx.commit().await?;
        Ok(updated)
    }

    pub(crate) async fn update_exchange_rate_type_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        rate_type_id: i64,
        change: &ExchangeRateTypeChange,
    ) -> Result<ExchangeRateType> {
        join(tx, scope, company_id, MANAGE_EXCHANGE_RATES).await?;
        let tenant = scope.tenant();
        let current = find_type_by_id(tx.sql(), tenant, company_id, rate_type_id)
            .await?
            .ok_or(LedgerError::ExchangeRateTypeNotFound)?;
        let valid = validate_type_change(&current, change).map_err(LedgerError::Invalid)?;
        let before = json!(&current);
        let updated = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let row =
                        store::update_type(sql, tenant, company_id, rate_type_id, &valid).await?;
                    let change = rate_type_change(row.id, before, json!(&row));
                    Ok((row, vec![change]))
                })
            })
            .await?;
        Ok(updated)
    }

    /// Records a new dated exchange rate (`finance.ledger.exchange-rates.manage`).
    /// Validates both currency codes against Core Currency (marking them used)
    /// and refuses duplicates for the same slot.
    pub async fn record_exchange_rate(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewExchangeRate,
    ) -> Result<ExchangeRate> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_EXCHANGE_RATES],
                "finance.ledger.record_exchange_rate",
            )
            .await?;
        let recorded = Self::record_exchange_rate_on(&mut tx, scope, company_id, new).await?;
        tx.commit().await?;
        Ok(recorded)
    }

    pub(crate) async fn record_exchange_rate_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        new: &NewExchangeRate,
    ) -> Result<ExchangeRate> {
        join(tx, scope, company_id, MANAGE_EXCHANGE_RATES).await?;
        let tenant = scope.tenant();
        let valid = validate_new_rate(tx.sql(), scope, company_id, new)
            .await?
            .map_err(LedgerError::Invalid)?;
        if let Err(err) =
            currency::choose_on_field(tx, scope, &valid.from_currency, "from_currency").await?
        {
            return Err(LedgerError::Invalid(vec![err]));
        }
        if let Err(err) =
            currency::choose_on_field(tx, scope, &valid.to_currency, "to_currency").await?
        {
            return Err(LedgerError::Invalid(vec![err]));
        }
        let (actor, impersonator) = people(scope);
        let recorded = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let row = store::insert_rate(
                        sql,
                        tenant,
                        company_id,
                        valid.rate_type.id,
                        &valid.from_currency,
                        &valid.to_currency,
                        valid.effective_date,
                        valid.rate,
                        valid.source.as_deref(),
                        valid.note.as_deref(),
                        None,
                        None,
                        actor,
                        impersonator,
                    )
                    .await?;
                    let change = rate_change(row.id, json!(&row));
                    Ok((row, vec![change]))
                })
            })
            .await?;
        Ok(recorded)
    }

    /// Appends a superseding exchange rate for the same `(company, rate_type,
    /// from_currency, to_currency, effective_date)` slot with a mandatory reason
    /// (`finance.ledger.exchange-rates.manage`). The superseded row stays forever.
    pub async fn supersede_exchange_rate(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        rate_id: i64,
        replacement: &SupersedeExchangeRate,
    ) -> Result<ExchangeRate> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_EXCHANGE_RATES],
                "finance.ledger.supersede_exchange_rate",
            )
            .await?;
        let recorded =
            Self::supersede_exchange_rate_on(&mut tx, scope, company_id, rate_id, replacement)
                .await?;
        tx.commit().await?;
        Ok(recorded)
    }

    pub(crate) async fn supersede_exchange_rate_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        rate_id: i64,
        replacement: &SupersedeExchangeRate,
    ) -> Result<ExchangeRate> {
        join(tx, scope, company_id, MANAGE_EXCHANGE_RATES).await?;
        let tenant = scope.tenant();
        let valid = validate_supersede(tx.sql(), tenant, company_id, rate_id, replacement)
            .await?
            .map_err(LedgerError::Invalid)?;
        let (actor, impersonator) = people(scope);
        let recorded = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let row = store::insert_rate(
                        sql,
                        tenant,
                        company_id,
                        valid.previous.rate_type_id,
                        &valid.previous.from_currency,
                        &valid.previous.to_currency,
                        valid.previous.effective_date,
                        valid.rate,
                        valid.source.as_deref(),
                        valid.note.as_deref(),
                        Some(valid.previous.id),
                        Some(&valid.reason),
                        actor,
                        impersonator,
                    )
                    .await?;
                    let change = rate_change(row.id, json!(&row));
                    Ok((row, vec![change]))
                })
            })
            .await?;
        Ok(recorded)
    }

    /// Reads one exchange rate by id (`finance.ledger.view`).
    pub async fn get_exchange_rate(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        rate_id: i64,
    ) -> Result<ExchangeRate> {
        let client = db.get().await.map_err(Error::from)?;
        agent_operations::authorize_on(&**client, scope, company_id, VIEW).await?;
        find_rate(&**client, scope.tenant(), company_id, rate_id)
            .await?
            .ok_or(LedgerError::ExchangeRateRecordNotFound)
    }

    /// Lists company exchange rates, newest effective date first (`finance.ledger.view`).
    pub async fn list_exchange_rates(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: &ExchangeRateQuery,
    ) -> Result<Vec<ExchangeRate>> {
        let client = db.get().await.map_err(Error::from)?;
        agent_operations::authorize_on(&**client, scope, company_id, VIEW).await?;
        list_rates(&**client, scope.tenant(), company_id, query).await
    }

    /// Resolves the effective exchange rate for `(company_id, from_currency,
    /// to_currency, rate_type, as_of_date)` (`finance.ledger.view`), returning
    /// exact `1` when both currencies match and refusing cleanly when no rate
    /// exists on or before `as_of_date`. Pass `through_rate_id` to reproduce an
    /// earlier lookup before later corrections were recorded.
    #[allow(clippy::too_many_arguments)]
    pub async fn lookup_exchange_rate(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        from_currency: &str,
        to_currency: &str,
        rate_type: &str,
        as_of_date: Date,
        through_rate_id: Option<i64>,
    ) -> Result<EffectiveExchangeRate> {
        let client = db.get().await.map_err(Error::from)?;
        self.lookup_exchange_rate_on(
            &**client,
            scope,
            company_id,
            from_currency,
            to_currency,
            rate_type,
            as_of_date,
            through_rate_id,
        )
        .await
    }

    /// Same effective-rate lookup on the caller's connection, for consumers
    /// already holding a transaction or company lock.
    #[allow(clippy::too_many_arguments)]
    pub async fn lookup_exchange_rate_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        from_currency: &str,
        to_currency: &str,
        rate_type: &str,
        as_of_date: Date,
        through_rate_id: Option<i64>,
    ) -> Result<EffectiveExchangeRate> {
        agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        lookup_rate(
            client,
            scope,
            company_id,
            from_currency,
            to_currency,
            rate_type,
            as_of_date,
            through_rate_id,
        )
        .await
    }
}
