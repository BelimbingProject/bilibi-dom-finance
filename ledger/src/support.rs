//! Crate-internal authorization, audit change, control view and validation
//! helpers for `Ledger`.
use crate::{
    bookkeeping, duties, entries, periods, ControlledBookkeeping, DutySeparation, FieldError,
    FiscalYear, LedgerError, Result,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Error};
use bilibi_tenancy::Scope;
use jiff::{civil::Date, Timestamp};
use tokio_postgres::GenericClient;

pub(crate) async fn separation_view(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
) -> Result<DutySeparation> {
    let change = duties::latest_change(client, tenant, company_id).await?;
    Ok(DutySeparation {
        required: duties::required(change.as_ref()),
        people: duties::payment_people(change.as_ref()),
        change,
    })
}

/// The actor's current grant and company reach decide every call.
pub(crate) async fn authorize(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    capability: &str,
) -> Result<()> {
    bilibi_company::authorize_work_target(client, scope, company_id, capability)
        .await
        .map(|_| ())
        .map_err(refusal)
}

pub(crate) fn invalid(field: &'static str, message: impl Into<String>) -> LedgerError {
    LedgerError::Invalid(vec![FieldError::new(field, message)])
}

/// A stored timestamp read back from a contract or database text column.
pub(crate) fn parse_ts(raw: String) -> Result<Timestamp> {
    raw.parse()
        .map_err(|_| LedgerError::Failed(Error::Internal))
}

/// A stored date read back from a contract or database text column.
pub(crate) fn parse_date(raw: String) -> Result<Date> {
    raw.parse()
        .map_err(|_| LedgerError::Failed(Error::Internal))
}

/// A trimmed optional text value, refusing one over `max` characters.
pub(crate) fn clean_opt(
    value: Option<&str>,
    field: &'static str,
    max: usize,
    errors: &mut Vec<FieldError>,
) -> Option<String> {
    let trimmed = value.map(str::trim).filter(|s| !s.is_empty())?;
    if trimmed.chars().count() > max {
        errors.push(FieldError::new(
            field,
            format!("should be at most {max} character(s)"),
        ));
    }
    Some(trimmed.to_owned())
}

pub(crate) fn refusal(error: Error) -> LedgerError {
    match error {
        Error::Forbidden | Error::Unauthorized => LedgerError::Unauthorized,
        Error::NotFound => LedgerError::CompanyNotFound,
        other => LedgerError::Failed(other),
    }
}

pub(crate) fn account_change(id: i64, old: serde_json::Value, new: serde_json::Value) -> Change {
    Change {
        kind: "finance.ledger.account".into(),
        id,
        old,
        new,
    }
}

/// The entry and its lines as the audit records them.
pub(crate) fn entry_changes(posted: entries::Inserted) -> Vec<Change> {
    let mut changes = vec![Change {
        kind: "finance.ledger.entry".into(),
        id: posted.entry.id,
        old: serde_json::Value::Null,
        new: posted.entry_json,
    }];
    changes.extend(posted.lines.into_iter().map(|(id, json)| Change {
        kind: "finance.ledger.entry_line".into(),
        id,
        old: serde_json::Value::Null,
        new: json,
    }));
    changes.extend(posted.dimension_changes);
    changes
}

/// The scope's actor and any impersonator, as every record names them.
pub(crate) fn people(scope: &Scope) -> (i64, Option<i64>) {
    (
        scope.user(),
        scope.impersonator().map(|operator| operator.user()),
    )
}

/// Whether two `(user, impersonator)` people overlap: either one's user or
/// impersonator is the other's user or impersonator.
pub(crate) fn same_person(one: (i64, Option<i64>), other: (i64, Option<i64>)) -> bool {
    let mine = [Some(one.0), one.1];
    let theirs = [Some(other.0), other.1];
    mine.iter()
        .flatten()
        .any(|person| theirs.iter().flatten().any(|other| other == person))
}

pub(crate) async fn fiscal_year(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    fiscal_year_id: i64,
) -> Result<FiscalYear> {
    periods::state(client, tenant, company_id)
        .await?
        .years
        .into_iter()
        .find(|year| year.id == fiscal_year_id)
        .ok_or(LedgerError::FiscalYearNotFound)
}

pub(crate) async fn controlled_view(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
) -> Result<ControlledBookkeeping> {
    let change = bookkeeping::latest(client, tenant, company_id).await?;
    Ok(ControlledBookkeeping {
        controlled: change.as_ref().is_some_and(|change| change.controlled),
        change,
        fiscal_years: periods::state(client, tenant, company_id)
            .await?
            .years
            .len(),
    })
}

/// Whether a database failure may pass on its own, so a whole attempt is worth
/// making again: a lost pool or connection, lock contention, a deadlock, a
/// serialization failure or a cancelled query. A lost connection can hide a
/// commit that succeeded, so look for the record before writing it again.
pub fn may_pass(error: &Error) -> bool {
    match error {
        Error::Pool(_) => true,
        Error::Database(_) => {
            error.commit_outcome_unknown()
                || error.is_retryable_lock_contention()
                || error.is_serialization_failure()
                || error.sqlstate() == Some(&tokio_postgres::error::SqlState::QUERY_CANCELED)
        }
        _ => false,
    }
}
