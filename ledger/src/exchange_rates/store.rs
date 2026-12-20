//! PostgreSQL queries and row mapping for `finance_ledger_exchange_rate_types`
//! and `finance_ledger_exchange_rates`.
use super::{
    EffectiveExchangeRate, ExchangeRate, ExchangeRateQuery, ExchangeRateType, ValidRateType,
    ValidRateTypeChange,
};
use crate::{currency, FieldError, LedgerError, Result};
use bilibi_agent_api::OperationClient;
use bilibi_database::Error;
use bilibi_tenancy::Scope;
use jiff::{civil::Date, Timestamp};
use rust_decimal::Decimal;
use tokio_postgres::{GenericClient, Row};

const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 500;
const ISO_TS: &str = "YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"";

fn parse_ts(text: String) -> Result<Timestamp> {
    text.parse()
        .map_err(|_| LedgerError::Failed(Error::Internal))
}

fn parse_date(text: String) -> Result<Date> {
    text.parse()
        .map_err(|_| LedgerError::Failed(Error::Internal))
}

fn type_select() -> String {
    format!(
        "id,code,name,description,active,created_by_user_id,created_by_impersonator_id,\
         to_char(created_at AT TIME ZONE 'UTC','{ISO_TS}') AS created_at,\
         to_char(updated_at AT TIME ZONE 'UTC','{ISO_TS}') AS updated_at"
    )
}

fn rate_type_from_row(row: &Row) -> Result<ExchangeRateType> {
    Ok(ExchangeRateType {
        id: row.get("id"),
        code: row.get("code"),
        name: row.get("name"),
        description: row.get("description"),
        active: row.get("active"),
        created_by_user_id: row.get("created_by_user_id"),
        created_by_impersonator_id: row.get("created_by_impersonator_id"),
        created_at: parse_ts(row.get("created_at"))?,
        updated_at: parse_ts(row.get("updated_at"))?,
    })
}

fn rate_select() -> String {
    format!(
        "r.id,r.rate_type_id,t.code AS rate_type_code,t.name AS rate_type_name,\
         r.from_currency,r.to_currency,to_char(r.effective_date,'YYYY-MM-DD') AS effective_date,\
         r.rate,r.source,r.note,r.supersedes_rate_id,r.supersede_reason,\
         next_r.id AS superseded_by_rate_id,r.recorded_by_user_id,r.recorded_by_impersonator_id,\
         to_char(r.recorded_at AT TIME ZONE 'UTC','{ISO_TS}') AS recorded_at"
    )
}

fn rate_from_row(row: &Row) -> Result<ExchangeRate> {
    Ok(ExchangeRate {
        id: row.get("id"),
        rate_type_id: row.get("rate_type_id"),
        rate_type_code: row.get("rate_type_code"),
        rate_type_name: row.get("rate_type_name"),
        from_currency: row.get("from_currency"),
        to_currency: row.get("to_currency"),
        effective_date: parse_date(row.get("effective_date"))?,
        rate: row.get::<_, Decimal>("rate").normalize(),
        source: row.get("source"),
        note: row.get("note"),
        supersedes_rate_id: row.get("supersedes_rate_id"),
        supersede_reason: row.get("supersede_reason"),
        superseded_by_rate_id: row.get("superseded_by_rate_id"),
        recorded_by_user_id: row.get("recorded_by_user_id"),
        recorded_by_impersonator_id: row.get("recorded_by_impersonator_id"),
        recorded_at: parse_ts(row.get("recorded_at"))?,
    })
}

pub(crate) async fn list_types(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    active_only: bool,
) -> Result<Vec<ExchangeRateType>> {
    let rows = client
        .query(
            &format!(
                "SELECT {} FROM finance_ledger_exchange_rate_types \
                 WHERE tenant_id=$1 AND company_id=$2 AND (NOT $3 OR active) \
                 ORDER BY code ASC",
                type_select()
            ),
            &[&tenant, &company_id, &active_only],
        )
        .await?;
    rows.iter().map(rate_type_from_row).collect()
}

pub(crate) async fn find_type_by_id(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    id: i64,
) -> Result<Option<ExchangeRateType>> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {} FROM finance_ledger_exchange_rate_types \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                type_select()
            ),
            &[&tenant, &company_id, &id],
        )
        .await?;
    row.as_ref().map(rate_type_from_row).transpose()
}

pub(crate) async fn find_type_by_code(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    code: &str,
) -> Result<Option<ExchangeRateType>> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {} FROM finance_ledger_exchange_rate_types \
                 WHERE tenant_id=$1 AND company_id=$2 AND code=$3",
                type_select()
            ),
            &[&tenant, &company_id, &code],
        )
        .await?;
    row.as_ref().map(rate_type_from_row).transpose()
}

pub(crate) async fn slot_exists(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    rate_type_id: i64,
    from_currency: &str,
    to_currency: &str,
    effective_date: Date,
) -> Result<bool> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM finance_ledger_exchange_rates \
             WHERE tenant_id=$1 AND company_id=$2 AND rate_type_id=$3 \
               AND from_currency=$4 AND to_currency=$5 AND effective_date=$6::text::date \
               AND supersedes_rate_id IS NULL",
            &[
                &tenant,
                &company_id,
                &rate_type_id,
                &from_currency,
                &to_currency,
                &effective_date.to_string(),
            ],
        )
        .await?
        .is_some())
}

/// The latest non-superseded rate for a currency pair and rate type in the
/// company, regardless of date, used by the exchange-rate feed deviation guard.
pub(crate) async fn latest_rate_for_pair(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    rate_type_id: i64,
    from_currency: &str,
    to_currency: &str,
) -> Result<Option<Decimal>> {
    let row = client
        .query_opt(
            "SELECT r.rate FROM finance_ledger_exchange_rates r \
             LEFT JOIN finance_ledger_exchange_rates next_r \
               ON next_r.company_id=r.company_id AND next_r.supersedes_rate_id=r.id \
             WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.rate_type_id=$3 \
               AND r.from_currency=$4 AND r.to_currency=$5 \
               AND next_r.id IS NULL \
             ORDER BY r.effective_date DESC, r.id DESC \
             LIMIT 1",
            &[
                &tenant,
                &company_id,
                &rate_type_id,
                &from_currency,
                &to_currency,
            ],
        )
        .await?;
    Ok(row.map(|r| r.get::<_, Decimal>(0).normalize()))
}

pub(crate) async fn find_rate(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    rate_id: i64,
) -> Result<Option<ExchangeRate>> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {} FROM finance_ledger_exchange_rates r \
                 JOIN finance_ledger_exchange_rate_types t \
                   ON t.id=r.rate_type_id AND t.company_id=r.company_id \
                 LEFT JOIN finance_ledger_exchange_rates next_r \
                   ON next_r.company_id=r.company_id AND next_r.supersedes_rate_id=r.id \
                 WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=$3",
                rate_select()
            ),
            &[&tenant, &company_id, &rate_id],
        )
        .await?;
    row.as_ref().map(rate_from_row).transpose()
}

/// Every revision in the same `(rate_type, from_currency, to_currency, effective_date)`
/// slot as `rate`, oldest first.
pub(crate) async fn history_for_slot(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    rate: &ExchangeRate,
) -> Result<Vec<ExchangeRate>> {
    let rows = client
        .query(
            &format!(
                "SELECT {} FROM finance_ledger_exchange_rates r \
                 JOIN finance_ledger_exchange_rate_types t \
                   ON t.id=r.rate_type_id AND t.company_id=r.company_id \
                 LEFT JOIN finance_ledger_exchange_rates next_r \
                   ON next_r.company_id=r.company_id AND next_r.supersedes_rate_id=r.id \
                 WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.rate_type_id=$3 \
                   AND r.from_currency=$4 AND r.to_currency=$5 \
                   AND r.effective_date=$6::text::date \
                 ORDER BY r.id ASC",
                rate_select()
            ),
            &[
                &tenant,
                &company_id,
                &rate.rate_type_id,
                &rate.from_currency,
                &rate.to_currency,
                &rate.effective_date.to_string(),
            ],
        )
        .await?;
    rows.iter().map(rate_from_row).collect()
}

pub(crate) async fn list_rates(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    query: &ExchangeRateQuery,
) -> Result<Vec<ExchangeRate>> {
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(LedgerError::InvalidOption);
    }
    if matches!((query.from_date, query.to_date), (Some(a), Some(b)) if a > b) {
        return Err(LedgerError::InvalidOption);
    }
    if query.after.is_some_and(|(_, id)| id < 1) {
        return Err(LedgerError::InvalidOption);
    }
    let rate_type = query
        .rate_type
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let from_currency = query
        .from_currency
        .as_deref()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty());
    let to_currency = query
        .to_currency
        .as_deref()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty());
    let from_date = query.from_date.map(|d| d.to_string());
    let to_date = query.to_date.map(|d| d.to_string());
    let after_date = query.after.map(|(d, _)| d.to_string());
    let after_id = query.after.map(|(_, id)| id);
    let rows = client
        .query(
            &format!(
                "SELECT {} FROM finance_ledger_exchange_rates r \
                 JOIN finance_ledger_exchange_rate_types t \
                   ON t.id=r.rate_type_id AND t.company_id=r.company_id \
                 LEFT JOIN finance_ledger_exchange_rates next_r \
                   ON next_r.company_id=r.company_id AND next_r.supersedes_rate_id=r.id \
                 WHERE r.tenant_id=$1 AND r.company_id=$2 \
                   AND ($3::text IS NULL OR t.code=$3) \
                   AND ($4::text IS NULL OR r.from_currency=$4) \
                   AND ($5::text IS NULL OR r.to_currency=$5) \
                   AND ($6::text IS NULL OR r.effective_date >= $6::text::date) \
                   AND ($7::text IS NULL OR r.effective_date <= $7::text::date) \
                   AND ($8 OR next_r.id IS NULL) \
                   AND ($9::text IS NULL OR (r.effective_date, r.id) < ($9::text::date, $10)) \
                 ORDER BY r.effective_date DESC, r.id DESC \
                 LIMIT $11",
                rate_select()
            ),
            &[
                &tenant,
                &company_id,
                &rate_type,
                &from_currency,
                &to_currency,
                &from_date,
                &to_date,
                &query.include_superseded,
                &after_date,
                &after_id,
                &i64::from(limit),
            ],
        )
        .await?;
    rows.iter().map(rate_from_row).collect()
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn lookup_rate(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    from_currency: &str,
    to_currency: &str,
    rate_type: &str,
    as_of_date: Date,
    through_rate_id: Option<i64>,
) -> Result<EffectiveExchangeRate> {
    if through_rate_id.is_some_and(|id| id < 1) {
        return Err(LedgerError::InvalidOption);
    }
    let mut errors = Vec::new();
    let from = match super::valid_currency_shape(from_currency, "from_currency") {
        Ok(code) => match currency::known_field(client, scope, &code, "from_currency").await? {
            Ok(_) => Some(code),
            Err(err) => {
                errors.push(err);
                None
            }
        },
        Err(err) => {
            errors.push(err);
            None
        }
    };
    let to = match super::valid_currency_shape(to_currency, "to_currency") {
        Ok(code) => match currency::known_field(client, scope, &code, "to_currency").await? {
            Ok(_) => Some(code),
            Err(err) => {
                errors.push(err);
                None
            }
        },
        Err(err) => {
            errors.push(err);
            None
        }
    };
    let rt_code = rate_type.trim().to_ascii_lowercase();
    if rt_code.is_empty() {
        errors.push(FieldError::new("rate_type", "can't be blank"));
    }
    if !errors.is_empty() {
        return Err(LedgerError::Invalid(errors));
    }
    let (from, to) = (from.unwrap_or_default(), to.unwrap_or_default());
    let tenant = scope.tenant();
    let found_type = find_type_by_code(client, tenant, company_id, &rt_code).await?;
    if from == to {
        return Ok(EffectiveExchangeRate {
            company_id,
            from_currency: from,
            to_currency: to,
            rate_type: rt_code,
            rate_type_id: found_type.as_ref().map(|rt| rt.id),
            rate_type_name: found_type.map(|rt| rt.name),
            as_of_date,
            effective_date: as_of_date,
            rate: Decimal::ONE,
            rate_id: None,
            source: None,
            note: None,
            identity: true,
            through_rate_id,
        });
    }
    let rt = found_type.ok_or(LedgerError::ExchangeRateTypeNotFound)?;
    // Each (company, rate_type, pair, effective_date) slot is a strict linear
    // chain of append-only rows where every superseding row carries a higher id,
    // so ordering by effective_date DESC, id DESC with optional id <= pin
    // deterministically resolves the effective rate at that point in history.
    let row = client
        .query_opt(
            &format!(
                "SELECT {} FROM finance_ledger_exchange_rates r \
                 JOIN finance_ledger_exchange_rate_types t \
                   ON t.id=r.rate_type_id AND t.company_id=r.company_id \
                 LEFT JOIN finance_ledger_exchange_rates next_r \
                   ON next_r.company_id=r.company_id AND next_r.supersedes_rate_id=r.id \
                 WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.rate_type_id=$3 \
                   AND r.from_currency=$4 AND r.to_currency=$5 \
                   AND r.effective_date <= $6::text::date \
                   AND ($7::bigint IS NULL OR r.id <= $7) \
                 ORDER BY r.effective_date DESC, r.id DESC \
                 LIMIT 1",
                rate_select()
            ),
            &[
                &tenant,
                &company_id,
                &rt.id,
                &from,
                &to,
                &as_of_date.to_string(),
                &through_rate_id,
            ],
        )
        .await?
        .ok_or(LedgerError::ExchangeRateNotFound)?;
    let matched = rate_from_row(&row)?;
    Ok(EffectiveExchangeRate {
        company_id,
        from_currency: matched.from_currency,
        to_currency: matched.to_currency,
        rate_type: matched.rate_type_code,
        rate_type_id: Some(matched.rate_type_id),
        rate_type_name: Some(matched.rate_type_name),
        as_of_date,
        effective_date: matched.effective_date,
        rate: matched.rate,
        rate_id: Some(matched.id),
        source: matched.source,
        note: matched.note,
        identity: false,
        through_rate_id: through_rate_id.or(Some(matched.id)),
    })
}

pub(super) async fn insert_type(
    sql: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    actor: i64,
    impersonator: Option<i64>,
    valid: &ValidRateType,
) -> bilibi_database::Result<ExchangeRateType> {
    let row = sql
        .query_one(
            &format!(
                "INSERT INTO finance_ledger_exchange_rate_types(\
                   tenant_id,company_id,code,name,description,active,\
                   created_by_user_id,created_by_impersonator_id\
                 ) VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING {}",
                type_select()
            ),
            &[
                &tenant,
                &company_id,
                &valid.code,
                &valid.name,
                &valid.description,
                &valid.active,
                &actor,
                &impersonator,
            ],
        )
        .await?;
    rate_type_from_row(&row).map_err(|_| Error::Internal)
}

pub(super) async fn update_type(
    sql: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    id: i64,
    valid: &ValidRateTypeChange,
) -> bilibi_database::Result<ExchangeRateType> {
    let row = sql
        .query_one(
            &format!(
                "UPDATE finance_ledger_exchange_rate_types \
                 SET name=$4,description=$5,active=$6 \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {}",
                type_select()
            ),
            &[
                &tenant,
                &company_id,
                &id,
                &valid.name,
                &valid.description,
                &valid.active,
            ],
        )
        .await?;
    rate_type_from_row(&row).map_err(|_| Error::Internal)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn insert_rate(
    sql: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    rate_type_id: i64,
    from_currency: &str,
    to_currency: &str,
    effective_date: Date,
    rate: Decimal,
    source: Option<&str>,
    note: Option<&str>,
    supersedes_rate_id: Option<i64>,
    supersede_reason: Option<&str>,
    actor: i64,
    impersonator: Option<i64>,
) -> bilibi_database::Result<ExchangeRate> {
    let row = sql
        .query_one(
            &format!(
                "WITH inserted AS (\
                   INSERT INTO finance_ledger_exchange_rates(\
                     tenant_id,company_id,rate_type_id,from_currency,to_currency,\
                     effective_date,rate,source,note,supersedes_rate_id,supersede_reason,\
                     recorded_by_user_id,recorded_by_impersonator_id\
                   ) VALUES($1,$2,$3,$4,$5,$6::text::date,$7,$8,$9,$10,$11,$12,$13) \
                   RETURNING *\
                 ) SELECT {} FROM inserted r \
                 JOIN finance_ledger_exchange_rate_types t \
                   ON t.id=r.rate_type_id AND t.company_id=r.company_id \
                 LEFT JOIN finance_ledger_exchange_rates next_r \
                   ON next_r.company_id=r.company_id AND next_r.supersedes_rate_id=r.id",
                rate_select()
            ),
            &[
                &tenant,
                &company_id,
                &rate_type_id,
                &from_currency,
                &to_currency,
                &effective_date.to_string(),
                &rate,
                &source,
                &note,
                &supersedes_rate_id,
                &supersede_reason,
                &actor,
                &impersonator,
            ],
        )
        .await?;
    rate_from_row(&row).map_err(|_| Error::Internal)
}
