//! Shared browser and AI Connect write operations for SST registration,
//! tax-code mapping, returns, and adjustments.
use crate::{
    authorize, Adjustment, AdjustmentInput, Mapping, MappingInput, Registration, RegistrationInput,
    Sst, SstError, TaxReturn, TaxType, AMEND_RETURNS, FINALISE_RETURNS, MANAGE_SETTINGS, MODULE,
    PREPARE_RETURNS, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_company::{require_writable, WriteError};
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::FieldError;
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

static OWNER: OnceLock<Arc<Sst>> = OnceLock::new();

pub(super) fn bind(owner: Arc<Sst>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate sst operation binding".into()))
}

fn owner() -> bilibi_agent_api::Result<&'static Sst> {
    OWNER.get().map(Arc::as_ref).ok_or(Error::Internal.into())
}

fn sql<'a>(
    c: &'a dyn OperationClient,
) -> bilibi_agent_api::Result<&'a tokio_postgres::Transaction<'a>> {
    c.transaction()
        .ok_or_else(|| bilibi_agent_api::Error::from(Error::Internal))
}

fn failure(error: SstError) -> bilibi_agent_api::Error {
    use bilibi_agent_api::Error as E;
    match error {
        SstError::Unauthorized => E::Forbidden,
        SstError::CompanyNotFound
        | SstError::TaxCodeNotFound
        | SstError::ReturnNotFound
        | SstError::AdjustmentNotFound => E::NotFound,
        SstError::Invalid(errors) => {
            let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for e in errors {
                fields.entry(e.field.into()).or_default().push(e.message);
            }
            E::InvalidInput(fields)
        }
        SstError::Failed(e) => e.into(),
        other => E::InvalidInput(BTreeMap::from([("base".into(), vec![other.to_string()])])),
    }
}

fn write_refusal(error: WriteError) -> SstError {
    match error {
        WriteError::Archived => SstError::CompanyArchived,
        WriteError::NotFound => SstError::CompanyNotFound,
        WriteError::Access(Error::Forbidden | Error::Unauthorized) => SstError::Unauthorized,
        WriteError::Access(other) => SstError::Failed(other),
        WriteError::Invalid(errors) => SstError::Invalid(
            errors
                .into_iter()
                .map(|e| FieldError::new("base", format!("{} {}", e.field, e.message)))
                .collect(),
        ),
        WriteError::InUse | WriteError::Stale => SstError::Failed(Error::Conflict),
    }
}

fn id(input: &Value, key: &'static str) -> crate::Result<i64> {
    input[key]
        .as_i64()
        .filter(|v| *v > 0)
        .ok_or(SstError::InvalidOption)
}

async fn can_read_view(
    tx_sql: &tokio_postgres::Transaction<'_>,
    scope: &Scope,
    company: i64,
) -> bilibi_agent_api::Result<bool> {
    match authorize(tx_sql, scope, company, VIEW).await {
        Ok(()) => Ok(true),
        Err(SstError::Unauthorized) => Ok(false),
        Err(error) => Err(failure(error)),
    }
}

async fn fence(
    client: &dyn OperationClient,
    operation: &str,
    input: &Value,
    review: &Value,
    consume: bool,
) -> bilibi_agent_api::Result<()> {
    let facts = json!({"operation": operation, "input": input, "review": review}).to_string();
    let row = client
        .query_opt(
            "SELECT encode(sha256(convert_to($1,'UTF8')),'hex'), COALESCE(NULLIF(current_setting('finance.sst_reviews',true),''),'[]')::jsonb",
            &[&facts],
        )
        .await?
        .ok_or(Error::Internal)?;
    let digest: String = row.get(0);
    let mut pending: Vec<String> =
        serde_json::from_value(row.get(1)).map_err(|_| Error::Internal)?;
    if consume {
        if pending.first() != Some(&digest) {
            return Err(bilibi_agent_api::Error::Backend(Error::Conflict));
        }
        pending.remove(0);
    } else {
        pending.push(digest);
    }
    client
        .query_opt(
            "SELECT set_config('finance.sst_reviews',$1,true)",
            &[&json!(pending).to_string()],
        )
        .await?;
    Ok(())
}

fn registration_view(r: &Registration) -> Value {
    json!({
        "id": r.id,
        "version": r.version,
        "sales_tax_number": r.sales_tax_number,
        "service_tax_number": r.service_tax_number,
        "period_months": r.period_months,
        "period_start": r.period_start.to_string(),
        "service_tax_basis": r.service_tax_basis,
        "reason": r.reason,
        "recorded_at": r.recorded_at,
    })
}

fn mapping_view(m: &Mapping) -> Value {
    json!({
        "id": m.id,
        "mapping_number": m.mapping_number,
        "source": m.source,
        "tax_code_id": m.tax_code_id,
        "tax_code": m.tax_code,
        "box": m.box_key,
        "reason": m.reason,
        "recorded_at": m.recorded_at,
    })
}

fn return_view(r: &TaxReturn) -> Value {
    json!({
        "id": r.id,
        "return_number": r.return_number,
        "tax_type": r.tax_type,
        "registration_id": r.registration_id,
        "period_start": r.period_start.to_string(),
        "period_end": r.period_end.to_string(),
        "due_date": r.due_date.to_string(),
        "amends_return_id": r.amends_return_id,
        "reason": r.reason,
        "opened_at": r.opened_at,
        "status": r.status,
        "version": r.version,
        "tax_payable": r.tax_payable,
        "currency_code": r.currency_code,
        "minor_units": r.minor_units,
        "superseded_by_return_id": r.superseded_by_return_id,
    })
}

fn adjustment_view(a: &Adjustment) -> Value {
    json!({
        "id": a.id,
        "adjustment_number": a.adjustment_number,
        "return_id": a.return_id,
        "action": a.action,
        "withdraws_adjustment_id": a.withdraws_adjustment_id,
        "copied_from_adjustment_id": a.copied_from_adjustment_id,
        "box": a.box_key,
        "taxable_amount": a.taxable_amount,
        "tax_amount": a.tax_amount,
        "description": a.description,
        "reference": a.reference,
        "recorded_at": a.recorded_at,
    })
}

fn opt_str(input: &Value, key: &'static str) -> crate::Result<Option<String>> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(SstError::Invalid(vec![FieldError::new(key, "is invalid")])),
    }
}

fn parse_registration_input(input: &Value) -> crate::Result<RegistrationInput> {
    let period_months = match input.get("period_months") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => Some(n.as_i64().ok_or_else(|| {
            SstError::Invalid(vec![FieldError::new("period_months", "is invalid")])
        })?),
        _ => {
            return Err(SstError::Invalid(vec![FieldError::new(
                "period_months",
                "is invalid",
            )]));
        }
    };
    let period_start =
        match input.get("period_start") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.trim().is_empty() => None,
            Some(Value::String(s)) => Some(s.trim().parse::<Date>().map_err(|_| {
                SstError::Invalid(vec![FieldError::new("period_start", "is invalid")])
            })?),
            _ => {
                return Err(SstError::Invalid(vec![FieldError::new(
                    "period_start",
                    "is invalid",
                )]));
            }
        };
    Ok(RegistrationInput {
        sales_tax_number: opt_str(input, "sales_tax_number")?,
        service_tax_number: opt_str(input, "service_tax_number")?,
        period_months,
        period_start,
        service_tax_basis: opt_str(input, "service_tax_basis")?,
        reason: opt_str(input, "reason")?,
    })
}

fn parse_mapping_input(input: &Value) -> crate::Result<MappingInput> {
    let source = input["source"]
        .as_str()
        .ok_or(SstError::InvalidSource)?
        .to_owned();
    let tax_code_id = input["tax_code_id"]
        .as_i64()
        .filter(|v| *v > 0)
        .ok_or(SstError::TaxCodeNotFound)?;
    let box_key = opt_str(input, "box")?;
    let reason = opt_str(input, "reason")?;
    Ok(MappingInput {
        source,
        tax_code_id,
        box_key,
        reason,
    })
}

fn parse_prepare(input: &Value) -> crate::Result<(TaxType, Date)> {
    let tax_type: TaxType = input["tax_type"]
        .as_str()
        .ok_or(SstError::InvalidTaxType)?
        .parse()?;
    let period_start: Date = input["period_start"]
        .as_str()
        .map(str::trim)
        .ok_or(SstError::NotATaxablePeriod)?
        .parse()
        .map_err(|_| SstError::NotATaxablePeriod)?;
    Ok((tax_type, period_start))
}

fn parse_adjustment_input(input: &Value) -> crate::Result<AdjustmentInput> {
    let box_key = input["box"].as_str().unwrap_or_default().to_owned();
    Ok(AdjustmentInput {
        box_key,
        taxable_amount: opt_str(input, "taxable_amount")?,
        tax_amount: opt_str(input, "tax_amount")?,
        description: opt_str(input, "description")?,
        reference: opt_str(input, "reference")?,
    })
}

struct SetRegistration;
impl WriteHandler for SetRegistration {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, MANAGE_SETTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let reg_input = parse_registration_input(input).map_err(failure)?;
            let (unchanged, fields) = service
                .prepare_register_on(tx_sql, scope, company, &reg_input, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "changed": unchanged.is_none(),
                "registration": fields,
            });
            fence(
                client,
                "finance.sst.registration.set",
                input,
                &review,
                false,
            )
            .await?;
            let review = if can_read {
                review
            } else {
                json!({ "company_id": company })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            authorize(tx.sql(), scope, company, MANAGE_SETTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let reg_input = parse_registration_input(input).map_err(failure)?;
            let (unchanged, fields) = service
                .prepare_register_on(tx.sql(), scope, company, &reg_input, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "changed": unchanged.is_none(),
                "registration": fields,
            });
            fence(
                tx.sql(),
                "finance.sst.registration.set",
                input,
                &review,
                true,
            )
            .await?;
            let registration = service
                .register_prepared_on(tx, scope, company, unchanged, fields)
                .await
                .map_err(failure)?;
            let record = if can_read {
                registration_view(&registration)
            } else {
                json!({ "id": registration.id })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then_some("/finance/sst/setup"),
            })
            .into())
        })
    }
}

struct SetMapping;
impl WriteHandler for SetMapping {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, MANAGE_SETTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let map_input = parse_mapping_input(input).map_err(failure)?;
            let (unchanged, fields) = service
                .prepare_map_tax_code_on(tx_sql, scope, company, &map_input)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "changed": unchanged.is_none(),
                "mapping": fields,
            });
            fence(client, "finance.sst.mapping.set", input, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({ "company_id": company })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            authorize(tx.sql(), scope, company, MANAGE_SETTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let map_input = parse_mapping_input(input).map_err(failure)?;
            let (unchanged, fields) = service
                .prepare_map_tax_code_on(tx.sql(), scope, company, &map_input)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "changed": unchanged.is_none(),
                "mapping": fields,
            });
            fence(tx.sql(), "finance.sst.mapping.set", input, &review, true).await?;
            let mapping = service
                .map_tax_code_prepared_on(tx, scope, company, unchanged, fields)
                .await
                .map_err(failure)?;
            let record = if can_read {
                mapping_view(&mapping)
            } else {
                json!({ "id": mapping.id })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then_some("/finance/sst/setup"),
            })
            .into())
        })
    }
}

struct PrepareReturn;
impl WriteHandler for PrepareReturn {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let (tax_type, period_start) = parse_prepare(input).map_err(failure)?;
            let (_reg, period) = service
                .prepare_open_return_on(tx_sql, scope, company, tax_type, period_start, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "tax_type": period.tax_type,
                "period_start": period.period_start.to_string(),
                "period_end": period.period_end.to_string(),
            });
            fence(client, "finance.sst.return.prepare", input, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company,
                    "tax_type": tax_type,
                    "period_start": period_start.to_string(),
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            authorize(tx.sql(), scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let (tax_type, period_start) = parse_prepare(input).map_err(failure)?;
            let (reg, period) = service
                .prepare_open_return_on(tx.sql(), scope, company, tax_type, period_start, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "tax_type": period.tax_type,
                "period_start": period.period_start.to_string(),
                "period_end": period.period_end.to_string(),
            });
            fence(tx.sql(), "finance.sst.return.prepare", input, &review, true).await?;
            let opened = service
                .open_return_on(tx, scope, company, &reg, &period)
                .await
                .map_err(failure)?;
            let record = if can_read {
                return_view(&opened)
            } else {
                json!({ "id": opened.id, "status": opened.status })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/sst/returns/{}", opened.id)),
            })
            .into())
        })
    }
}

struct FinaliseReturn;
impl WriteHandler for FinaliseReturn {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, FINALISE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let (loaded, figures) = service
                .prepare_finalise_return_on(tx_sql, scope, company, return_id, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "return_id": loaded.tax_return.id,
                "return_number": loaded.tax_return.return_number,
                "tax_type": loaded.tax_return.tax_type,
                "period_start": loaded.tax_return.period_start.to_string(),
                "period_end": loaded.tax_return.period_end.to_string(),
                "tax_payable": figures.tax_payable,
                "currency_code": figures.currency_code,
            });
            fence(client, "finance.sst.return.finalise", input, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company,
                    "return_id": return_id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            authorize(tx.sql(), scope, company, FINALISE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let (loaded, figures) = service
                .prepare_finalise_return_on(tx.sql(), scope, company, return_id, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "return_id": loaded.tax_return.id,
                "return_number": loaded.tax_return.return_number,
                "tax_type": loaded.tax_return.tax_type,
                "period_start": loaded.tax_return.period_start.to_string(),
                "period_end": loaded.tax_return.period_end.to_string(),
                "tax_payable": figures.tax_payable,
                "currency_code": figures.currency_code,
            });
            fence(
                tx.sql(),
                "finance.sst.return.finalise",
                input,
                &review,
                true,
            )
            .await?;
            let finalised = service
                .finalise_return_on(tx, scope, company, return_id, &figures)
                .await
                .map_err(failure)?;
            let record = if can_read {
                return_view(&finalised)
            } else {
                json!({ "id": finalised.id, "status": finalised.status })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/sst/returns/{}", finalised.id)),
            })
            .into())
        })
    }
}

struct DiscardReturn;
impl WriteHandler for DiscardReturn {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let valid_reason = service
                .prepare_discard_return_on(tx_sql, scope, company, return_id, reason, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "return_id": return_id,
                "reason": valid_reason,
            });
            fence(client, "finance.sst.return.discard", input, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company,
                    "return_id": return_id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            authorize(tx.sql(), scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let valid_reason = service
                .prepare_discard_return_on(tx.sql(), scope, company, return_id, reason, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "return_id": return_id,
                "reason": valid_reason,
            });
            fence(tx.sql(), "finance.sst.return.discard", input, &review, true).await?;
            let discarded = service
                .discard_return_on(tx, scope, company, return_id, valid_reason)
                .await
                .map_err(failure)?;
            let record = if can_read {
                return_view(&discarded)
            } else {
                json!({ "id": discarded.id, "status": discarded.status })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/sst/returns/{}", discarded.id)),
            })
            .into())
        })
    }
}

struct AmendReturn;
impl WriteHandler for AmendReturn {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, AMEND_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let (amended, _reg, period, valid_reason, copies) = service
                .prepare_amend_return_on(tx_sql, scope, company, return_id, reason, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "amends_return_id": amended.id,
                "tax_type": period.tax_type,
                "period_start": period.period_start.to_string(),
                "period_end": period.period_end.to_string(),
                "reason": valid_reason,
                "copied_adjustments": copies.len(),
            });
            fence(client, "finance.sst.return.amend", input, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company,
                    "amends_return_id": return_id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            authorize(tx.sql(), scope, company, AMEND_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let (amended, reg, period, valid_reason, copies) = service
                .prepare_amend_return_on(tx.sql(), scope, company, return_id, reason, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "amends_return_id": amended.id,
                "tax_type": period.tax_type,
                "period_start": period.period_start.to_string(),
                "period_end": period.period_end.to_string(),
                "reason": valid_reason,
                "copied_adjustments": copies.len(),
            });
            fence(tx.sql(), "finance.sst.return.amend", input, &review, true).await?;
            let opened = service
                .amend_return_on(
                    tx,
                    scope,
                    company,
                    amended.id,
                    &reg,
                    &period,
                    valid_reason,
                    copies,
                )
                .await
                .map_err(failure)?;
            let record = if can_read {
                return_view(&opened)
            } else {
                json!({ "id": opened.id, "status": opened.status })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/sst/returns/{}", opened.id)),
            })
            .into())
        })
    }
}

struct AddAdjustment;
impl WriteHandler for AddAdjustment {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let adj_input = parse_adjustment_input(input).map_err(failure)?;
            let fields = service
                .prepare_add_adjustment_on(tx_sql, scope, company, return_id, &adj_input, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "adjustment": fields,
            });
            fence(client, "finance.sst.adjustment.add", input, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company,
                    "return_id": return_id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            authorize(tx.sql(), scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let adj_input = parse_adjustment_input(input).map_err(failure)?;
            let fields = service
                .prepare_add_adjustment_on(
                    tx.sql(),
                    scope,
                    company,
                    return_id,
                    &adj_input,
                    can_read,
                )
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "adjustment": fields,
            });
            fence(tx.sql(), "finance.sst.adjustment.add", input, &review, true).await?;
            let adjustment = service
                .add_adjustment_on(tx, scope, company, fields)
                .await
                .map_err(failure)?;
            let record = if can_read {
                adjustment_view(&adjustment)
            } else {
                json!({ "id": adjustment.id, "action": adjustment.action })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/sst/returns/{}", adjustment.return_id)),
            })
            .into())
        })
    }
}

struct WithdrawAdjustment;
fn map_withdraw_reason_error(error: SstError) -> bilibi_agent_api::Error {
    match error {
        SstError::Invalid(errors) => failure(SstError::Invalid(
            errors
                .into_iter()
                .map(|e| FieldError {
                    field: if e.field == "description" {
                        "reason"
                    } else {
                        e.field
                    },
                    ..e
                })
                .collect(),
        )),
        other => failure(other),
    }
}

impl WriteHandler for WithdrawAdjustment {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let adjustment_id = id(input, "adjustment_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let (adjustment, description) = service
                .prepare_withdraw_adjustment_on(
                    tx_sql,
                    scope,
                    company,
                    adjustment_id,
                    reason,
                    can_read,
                )
                .await
                .map_err(map_withdraw_reason_error)?;
            let review = json!({
                "company_id": company,
                "adjustment_id": adjustment.id,
                "return_id": adjustment.return_id,
                "reason": description,
            });
            fence(
                client,
                "finance.sst.adjustment.withdraw",
                input,
                &review,
                false,
            )
            .await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company,
                    "adjustment_id": adjustment_id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let adjustment_id = id(input, "adjustment_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            authorize(tx.sql(), scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let (adjustment, description) = service
                .prepare_withdraw_adjustment_on(
                    tx.sql(),
                    scope,
                    company,
                    adjustment_id,
                    reason,
                    can_read,
                )
                .await
                .map_err(map_withdraw_reason_error)?;
            let review = json!({
                "company_id": company,
                "adjustment_id": adjustment.id,
                "return_id": adjustment.return_id,
                "reason": description,
            });
            fence(
                tx.sql(),
                "finance.sst.adjustment.withdraw",
                input,
                &review,
                true,
            )
            .await?;
            let withdrawal = service
                .withdraw_adjustment_on(tx, scope, company, &adjustment, description)
                .await
                .map_err(map_withdraw_reason_error)?;
            let record = if can_read {
                adjustment_view(&withdrawal)
            } else {
                json!({ "id": withdrawal.id, "action": withdrawal.action })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/sst/returns/{}", withdrawal.return_id)),
            })
            .into())
        })
    }
}

fn object(required: &[&str], properties: Value) -> Value {
    json!({"type": "object", "required": required, "additionalProperties": false, "properties": properties})
}
fn identifier() -> Value {
    json!({"type": "integer", "minimum": 1})
}
fn registration_schema() -> Value {
    object(
        &["company_id"],
        json!({
            "company_id": identifier(),
            "sales_tax_number": {"type": "string", "maxLength": 40, "nullable": true},
            "service_tax_number": {"type": "string", "maxLength": 40, "nullable": true},
            "period_months": {"type": "integer", "minimum": 1, "maximum": 12},
            "period_start": {"type": "string", "format": "date"},
            "service_tax_basis": {"type": "string", "enum": ["payment", "invoice"]},
            "reason": {"type": "string", "maxLength": 500, "nullable": true},
        }),
    )
}
fn mapping_schema() -> Value {
    object(
        &["company_id", "source", "tax_code_id"],
        json!({
            "company_id": identifier(),
            "source": {"type": "string", "enum": ["receivables", "payables"]},
            "tax_code_id": identifier(),
            "box": {"type": "string", "maxLength": 40, "nullable": true},
            "reason": {"type": "string", "maxLength": 500, "nullable": true},
        }),
    )
}
fn prepare_schema() -> Value {
    object(
        &["company_id", "tax_type", "period_start"],
        json!({
            "company_id": identifier(),
            "tax_type": {"type": "string", "enum": ["sales_tax", "service_tax"]},
            "period_start": {"type": "string", "format": "date"},
        }),
    )
}
fn finalise_schema() -> Value {
    object(
        &["company_id", "return_id"],
        json!({
            "company_id": identifier(),
            "return_id": identifier(),
        }),
    )
}
fn reason_return_schema() -> Value {
    object(
        &["company_id", "return_id", "reason"],
        json!({
            "company_id": identifier(),
            "return_id": identifier(),
            "reason": {"type": "string", "maxLength": 500},
        }),
    )
}
fn add_adjustment_schema() -> Value {
    object(
        &["company_id", "return_id", "box", "description"],
        json!({
            "company_id": identifier(),
            "return_id": identifier(),
            "box": {"type": "string", "maxLength": 40},
            "taxable_amount": {"type": "string", "nullable": true},
            "tax_amount": {"type": "string", "nullable": true},
            "description": {"type": "string", "maxLength": 500},
            "reference": {"type": "string", "maxLength": 100, "nullable": true},
        }),
    )
}
fn withdraw_adjustment_schema() -> Value {
    object(
        &["company_id", "adjustment_id", "reason"],
        json!({
            "company_id": identifier(),
            "adjustment_id": identifier(),
            "reason": {"type": "string", "maxLength": 500},
        }),
    )
}
fn output() -> Value {
    json!({"type": "object", "description": "Redacted SST registration, tax-code mapping, return summary, or adjustment record without raw actor identifiers."})
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/sst.operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation {
            key: "finance.sst.registration.set",
            title: "Save SST registration settings",
            summary: "Record the company's sales and service tax registration numbers, cycle, and service tax basis.",
            keywords: &["sst", "registration", "tax"],
            capability: MANAGE_SETTINGS,
            input: registration_schema,
            output,
            handler: Handler::SafeWrite(&SetRegistration),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.sst.mapping.set",
            title: "Map a tax code to an SST-02 item",
            summary: "Map a Receivables or Payables tax code to an SST-02 form box or mark it not reported. Requires source view.",
            keywords: &["sst", "mapping", "tax code"],
            capability: MANAGE_SETTINGS,
            input: mapping_schema,
            output,
            handler: Handler::SafeWrite(&SetMapping),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.sst.return.prepare",
            title: "Open an SST return",
            summary: "Open an SST-02 return for a registered tax type and taxable period start date.",
            keywords: &["sst", "return", "prepare", "open"],
            capability: PREPARE_RETURNS,
            input: prepare_schema,
            output,
            handler: Handler::SafeWrite(&PrepareReturn),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.sst.return.finalise",
            title: "Finalise an open SST return",
            summary: "Snapshot figures for an ended SST return period and mark the return finalised. Requires ledger, receivables, and payables view.",
            keywords: &["sst", "return", "finalise"],
            capability: FINALISE_RETURNS,
            input: finalise_schema,
            output,
            handler: Handler::SafeWrite(&FinaliseReturn),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.sst.return.discard",
            title: "Discard an open SST return",
            summary: "Discard an open SST return with a reason so the taxable period may be prepared again.",
            keywords: &["sst", "return", "discard"],
            capability: PREPARE_RETURNS,
            input: reason_return_schema,
            output,
            handler: Handler::SafeWrite(&DiscardReturn),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.sst.return.amend",
            title: "Amend a finalised SST return",
            summary: "Open an amendment return linked to the latest finalised SST return for a taxable period.",
            keywords: &["sst", "return", "amend"],
            capability: AMEND_RETURNS,
            input: reason_return_schema,
            output,
            handler: Handler::SafeWrite(&AmendReturn),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.sst.adjustment.add",
            title: "Add an SST return adjustment",
            summary: "Add an adjustment row to an adjustable SST-02 box of an open return.",
            keywords: &["sst", "adjustment", "return"],
            capability: PREPARE_RETURNS,
            input: add_adjustment_schema,
            output,
            handler: Handler::SafeWrite(&AddAdjustment),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.sst.adjustment.withdraw",
            title: "Withdraw an SST return adjustment",
            summary: "Withdraw a standing adjustment from an open SST return with a reason.",
            keywords: &["sst", "adjustment", "withdraw"],
            capability: PREPARE_RETURNS,
            input: withdraw_adjustment_schema,
            output,
            handler: Handler::SafeWrite(&WithdrawAdjustment),
            channels: Channels::Every,
            step_up: &[],
        },
    ],
    guides: &[],
}) }
