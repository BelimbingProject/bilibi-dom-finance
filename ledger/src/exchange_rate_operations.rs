//! Reviewed agent and HTTP operations for company exchange rate types and
//! dated exchange rates (`finance.ledger.exchange_rate.*`).
use crate::{
    agent_operations::{authorize_on, fence, invalid},
    currency, exchange_rates as er, join, ExchangeRateQuery, ExchangeRateTypeChange, FieldError,
    Ledger, LedgerError, NewExchangeRate, NewExchangeRateType, Result, SupersedeExchangeRate,
    MANAGE_EXCHANGE_RATES, MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, CreatedRecord, Definitions, Guide, Handler, Operation, OperationClient,
    OperationFuture, ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_database::MutationTransaction;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};

fn id(input: &Value, field: &str) -> Result<i64> {
    input[field]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or(LedgerError::InvalidOption)
}
fn text<'a>(input: &'a Value, field: &str) -> Result<&'a str> {
    input[field].as_str().ok_or(LedgerError::InvalidOption)
}
fn opt_text(input: &Value, field: &str) -> Option<String> {
    input[field].as_str().map(str::to_owned)
}
fn date(input: &Value, field: &'static str) -> Result<Date> {
    text(input, field)?
        .parse()
        .map_err(|_| LedgerError::Invalid(vec![FieldError::new(field, "has invalid format")]))
}
fn optional_date(input: &Value, field: &'static str) -> Result<Option<Date>> {
    match input.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => date(input, field).map(Some),
    }
}

fn new_rate_type(input: &Value) -> Result<NewExchangeRateType> {
    Ok(NewExchangeRateType {
        code: text(input, "code")?.into(),
        name: text(input, "name")?.into(),
        description: opt_text(input, "description"),
        active: input["active"].as_bool().unwrap_or(true),
    })
}

fn rate_type_change(input: &Value) -> Result<ExchangeRateTypeChange> {
    let description = if input["clear_description"].as_bool() == Some(true) {
        if input.get("description").is_some_and(|v| !v.is_null()) {
            return Err(LedgerError::Invalid(vec![FieldError::new(
                "description",
                "cannot be set with clear_description",
            )]));
        }
        Some(None)
    } else {
        input
            .get("description")
            .and_then(Value::as_str)
            .map(|s| Some(s.to_owned()))
    };
    Ok(ExchangeRateTypeChange {
        name: opt_text(input, "name"),
        description,
        active: input["active"].as_bool(),
    })
}

fn new_rate(input: &Value) -> Result<NewExchangeRate> {
    let rate =
        er::parse_rate_text(text(input, "rate")?).map_err(|e| LedgerError::Invalid(vec![e]))?;
    Ok(NewExchangeRate {
        rate_type: text(input, "rate_type")?.into(),
        from_currency: text(input, "from_currency")?.into(),
        to_currency: text(input, "to_currency")?.into(),
        effective_date: date(input, "effective_date")?,
        rate,
        source: opt_text(input, "source"),
        note: opt_text(input, "note"),
    })
}

fn supersede_input(input: &Value, previous: &er::ExchangeRate) -> Result<SupersedeExchangeRate> {
    let rate =
        er::parse_rate_text(text(input, "rate")?).map_err(|e| LedgerError::Invalid(vec![e]))?;
    let source = if input["clear_source"].as_bool() == Some(true) {
        if input.get("source").is_some_and(|v| !v.is_null()) {
            return Err(LedgerError::Invalid(vec![FieldError::new(
                "source",
                "cannot be set with clear_source",
            )]));
        }
        None
    } else if let Some(s) = input.get("source").and_then(Value::as_str) {
        Some(s.to_owned())
    } else {
        previous.source.clone()
    };
    let note = if input["clear_note"].as_bool() == Some(true) {
        if input.get("note").is_some_and(|v| !v.is_null()) {
            return Err(LedgerError::Invalid(vec![FieldError::new(
                "note",
                "cannot be set with clear_note",
            )]));
        }
        None
    } else if let Some(n) = input.get("note").and_then(Value::as_str) {
        Some(n.to_owned())
    } else {
        previous.note.clone()
    };
    Ok(SupersedeExchangeRate {
        rate,
        source,
        note,
        reason: text(input, "reason")?.into(),
    })
}

#[derive(Clone, Copy)]
enum Write {
    CreateType,
    UpdateType,
    RecordRate,
    SupersedeRate,
}

impl Write {
    fn consequence(self) -> &'static str {
        match self {
            Self::CreateType => {
                "Create a company exchange rate type; its code is permanent and it is never deleted."
            }
            Self::UpdateType => {
                "Change the exchange rate type's label, description or active state; its code stays permanent and historical rates stay intact."
            }
            Self::RecordRate => {
                "Record an immutable dated exchange rate for this currency pair and rate type. Currencies are marked used in Core Currency."
            }
            Self::SupersedeRate => {
                "Append a new exchange rate superseding the current one with the stated reason; the previous rate remains in the audit history."
            }
        }
    }

    async fn review(
        self,
        client: &dyn OperationClient,
        scope: &Scope,
        input: &Value,
    ) -> Result<Value> {
        let company = crate::company_input::ledger_target(scope, input)?;
        authorize_on(client, scope, company, MANAGE_EXCHANGE_RATES).await?;
        let row = client
            .query_opt(
                "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE NOWAIT",
                &[&scope.tenant(), &company],
            )
            .await?
            .ok_or(LedgerError::CompanyNotFound)?;
        if row.get::<_, String>(0) == "archived" {
            return Err(LedgerError::CompanyArchived);
        }
        let tenant = scope.tenant();
        let changes = match self {
            Self::CreateType => {
                let valid = er::validate_new_type(client, tenant, company, &new_rate_type(input)?)
                    .await?
                    .map_err(LedgerError::Invalid)?;
                let existing = er::list_types(client, tenant, company, false).await?;
                json!({
                    "before": Value::Null,
                    "after": {
                        "company_id": company,
                        "code": valid.code,
                        "name": valid.name,
                        "description": valid.description,
                        "active": valid.active,
                    },
                    "rate_types": existing,
                })
            }
            Self::UpdateType => {
                let type_id = id(input, "rate_type_id")?;
                let current = er::find_type_by_id(client, tenant, company, type_id)
                    .await?
                    .ok_or(LedgerError::ExchangeRateTypeNotFound)?;
                let valid = er::validate_type_change(&current, &rate_type_change(input)?)
                    .map_err(LedgerError::Invalid)?;
                json!({
                    "before": current,
                    "after": {
                        "id": current.id,
                        "code": current.code,
                        "name": valid.name,
                        "description": valid.description,
                        "active": valid.active,
                    }
                })
            }
            Self::RecordRate => {
                let valid = er::validate_new_rate(client, scope, company, &new_rate(input)?)
                    .await?
                    .map_err(LedgerError::Invalid)?;
                let from_info =
                    currency::choose_field(client, scope, &valid.from_currency, "from_currency")
                        .await?
                        .map_err(|e| LedgerError::Invalid(vec![e]))?;
                let to_info =
                    currency::choose_field(client, scope, &valid.to_currency, "to_currency")
                        .await?
                        .map_err(|e| LedgerError::Invalid(vec![e]))?;
                json!({
                    "before": Value::Null,
                    "after": {
                        "company_id": company,
                        "rate_type_id": valid.rate_type.id,
                        "rate_type_code": valid.rate_type.code,
                        "rate_type_name": valid.rate_type.name,
                        "from_currency": valid.from_currency,
                        "from_currency_name": from_info.map(|c| c.name),
                        "to_currency": valid.to_currency,
                        "to_currency_name": to_info.map(|c| c.name),
                        "effective_date": valid.effective_date.to_string(),
                        "rate": valid.rate.to_string(),
                        "source": valid.source,
                        "note": valid.note,
                    }
                })
            }
            Self::SupersedeRate => {
                let rate_id = id(input, "rate_id")?;
                let previous = er::find_rate(client, tenant, company, rate_id)
                    .await?
                    .ok_or(LedgerError::ExchangeRateRecordNotFound)?;
                let replacement = supersede_input(input, &previous)?;
                let valid = er::validate_supersede(client, tenant, company, rate_id, &replacement)
                    .await?
                    .map_err(LedgerError::Invalid)?;
                json!({
                    "before": valid.previous,
                    "after": {
                        "company_id": company,
                        "rate_type_id": valid.previous.rate_type_id,
                        "rate_type_code": valid.previous.rate_type_code,
                        "rate_type_name": valid.previous.rate_type_name,
                        "from_currency": valid.previous.from_currency,
                        "to_currency": valid.previous.to_currency,
                        "effective_date": valid.previous.effective_date.to_string(),
                        "rate": valid.rate.to_string(),
                        "source": valid.source,
                        "note": valid.note,
                        "supersedes_rate_id": valid.previous.id,
                        "supersede_reason": valid.reason,
                    }
                })
            }
        };
        Ok(json!({
            "action": self.consequence(),
            "company_id": company,
            "changes": changes,
        }))
    }
}

impl WriteHandler for Write {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        let kind = match self {
            Self::CreateType => "finance.ledger.exchange_rate_type",
            Self::RecordRate => "finance.ledger.exchange_rate",
            _ => return None,
        };
        Some(CreatedRecord {
            kind,
            id_pointer: "/record/id",
        })
    }
    fn in_import_picker(&self) -> bool {
        false
    }

    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let review = self.review(client, scope, input).await.map_err(invalid)?;
            fence(
                client,
                &json!({"action": self.consequence(), "input": input, "review": review}),
                false,
            )
            .await?;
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
            let company = crate::company_input::ledger_target(scope, input).map_err(invalid)?;
            join(tx, scope, company, MANAGE_EXCHANGE_RATES)
                .await
                .map_err(invalid)?;
            let review = self.review(tx.sql(), scope, input).await.map_err(invalid)?;
            fence(
                tx.sql(),
                &json!({"action": self.consequence(), "input": input, "review": review}),
                true,
            )
            .await?;
            let record = match self {
                Self::CreateType => json!(Ledger::create_exchange_rate_type_on(
                    tx,
                    scope,
                    company,
                    &new_rate_type(input).map_err(invalid)?,
                )
                .await
                .map_err(invalid)?),
                Self::UpdateType => json!(Ledger::update_exchange_rate_type_on(
                    tx,
                    scope,
                    company,
                    id(input, "rate_type_id").map_err(invalid)?,
                    &rate_type_change(input).map_err(invalid)?,
                )
                .await
                .map_err(invalid)?),
                Self::RecordRate => json!(Ledger::record_exchange_rate_on(
                    tx,
                    scope,
                    company,
                    &new_rate(input).map_err(invalid)?,
                )
                .await
                .map_err(invalid)?),
                Self::SupersedeRate => {
                    let rate_id = id(input, "rate_id").map_err(invalid)?;
                    let previous = er::find_rate(tx.sql(), scope.tenant(), company, rate_id)
                        .await
                        .map_err(invalid)?
                        .ok_or_else(|| invalid(LedgerError::ExchangeRateRecordNotFound))?;
                    let replacement = supersede_input(input, &previous).map_err(invalid)?;
                    json!(Ledger::supersede_exchange_rate_on(
                        tx,
                        scope,
                        company,
                        rate_id,
                        &replacement,
                    )
                    .await
                    .map_err(invalid)?)
                }
            };
            Ok(json!({"record": record, "path": null}).into())
        })
    }
}

enum Read {
    Types,
    List,
    Get,
    Lookup,
}

impl ReadHandler for Read {
    fn owner(&self) -> &'static str {
        MODULE
    }

    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = crate::company_input::ledger_target(scope, input).map_err(invalid)?;
            authorize_on(client, scope, company, VIEW)
                .await
                .map_err(invalid)?;
            let tenant = scope.tenant();
            let limit = input["page_size"].as_u64().unwrap_or(100).min(100) as usize;
            let result = match self {
                Self::Types => {
                    let active_only = input["active_only"].as_bool().unwrap_or(false);
                    let records = er::list_types(client, tenant, company, active_only)
                        .await
                        .map_err(invalid)?;
                    json!({"records": records})
                }
                Self::List => {
                    let after =
                        if input.get("after_date").is_some() || input.get("after_id").is_some() {
                            Some((
                                date(input, "after_date").map_err(invalid)?,
                                id(input, "after_id").map_err(invalid)?,
                            ))
                        } else {
                            None
                        };
                    let mut rows = er::list_rates(
                        client,
                        tenant,
                        company,
                        &ExchangeRateQuery {
                            rate_type: opt_text(input, "rate_type"),
                            from_currency: opt_text(input, "from_currency"),
                            to_currency: opt_text(input, "to_currency"),
                            from_date: optional_date(input, "from_date").map_err(invalid)?,
                            to_date: optional_date(input, "to_date").map_err(invalid)?,
                            include_superseded: input["include_superseded"]
                                .as_bool()
                                .unwrap_or(false),
                            limit: Some((limit + 1) as u32),
                            after,
                        },
                    )
                    .await
                    .map_err(invalid)?;
                    let has_more = rows.len() > limit;
                    rows.truncate(limit);
                    let next = has_more
                        .then(|| {
                            rows.last().map(|r| {
                                json!({
                                    "after_date": r.effective_date.to_string(),
                                    "after_id": r.id,
                                })
                            })
                        })
                        .flatten();
                    json!({"records": rows, "next_after": next})
                }
                Self::Get => {
                    let rate_id = id(input, "rate_id").map_err(invalid)?;
                    let rate = er::find_rate(client, tenant, company, rate_id)
                        .await
                        .map_err(invalid)?
                        .ok_or(bilibi_agent_api::Error::NotFound)?;
                    let history = er::history_for_slot(client, tenant, company, &rate)
                        .await
                        .map_err(invalid)?;
                    json!({"rate": rate, "history": history})
                }
                Self::Lookup => {
                    let through = match input.get("through_rate_id") {
                        None | Some(Value::Null) => None,
                        Some(_) => Some(id(input, "through_rate_id").map_err(invalid)?),
                    };
                    let resolved = er::lookup_rate(
                        client,
                        scope,
                        company,
                        text(input, "from_currency").map_err(invalid)?,
                        text(input, "to_currency").map_err(invalid)?,
                        text(input, "rate_type").map_err(invalid)?,
                        date(input, "as_of_date").map_err(invalid)?,
                        through,
                    )
                    .await
                    .map_err(invalid)?;
                    json!(resolved)
                }
            };
            Ok(result.into())
        })
    }
}

fn identifier() -> Value {
    json!({"type": "integer", "minimum": 1})
}
fn string(max: usize) -> Value {
    json!({"type": "string", "maxLength": max})
}
fn day() -> Value {
    json!({"type": "string", "format": "date"})
}
fn boolean() -> Value {
    json!({"type": "boolean"})
}
fn schema(required: &[&str], properties: Value) -> Value {
    let mut properties = properties.as_object().cloned().unwrap_or_default();
    properties.insert("company_id".into(), identifier());
    let required = required.to_vec();
    json!({"type": "object", "required": required, "properties": properties})
}
fn output() -> Value {
    json!({"type": "object", "description": "Company exchange rate records or deterministic review facts. Exact rates are decimal strings. A write commits no page path; it answers null."})
}

fn type_list_schema() -> Value {
    schema(&[], json!({"active_only": boolean()}))
}
fn type_create_schema() -> Value {
    schema(
        &["code", "name"],
        json!({
            "code": {"type": "string", "maxLength": 32, "description": "Permanent lowercase code such as spot or closing."},
            "name": string(100),
            "description": string(500),
            "active": boolean()
        }),
    )
}
fn type_update_schema() -> Value {
    schema(
        &["rate_type_id"],
        json!({
            "rate_type_id": identifier(),
            "name": string(100),
            "description": string(500),
            "clear_description": boolean(),
            "active": boolean()
        }),
    )
}
fn rate_list_schema() -> Value {
    schema(
        &[],
        json!({
            "rate_type": string(32),
            "from_currency": string(3),
            "to_currency": string(3),
            "from_date": day(),
            "to_date": day(),
            "include_superseded": boolean(),
            "after_date": day(),
            "after_id": identifier(),
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100}
        }),
    )
}
fn rate_get_schema() -> Value {
    schema(&["rate_id"], json!({"rate_id": identifier()}))
}
fn rate_lookup_schema() -> Value {
    schema(
        &["from_currency", "to_currency", "rate_type", "as_of_date"],
        json!({
            "from_currency": string(3),
            "to_currency": string(3),
            "rate_type": string(32),
            "as_of_date": day(),
            "through_rate_id": identifier()
        }),
    )
}
fn rate_record_schema() -> Value {
    schema(
        &[
            "rate_type",
            "from_currency",
            "to_currency",
            "effective_date",
            "rate",
        ],
        json!({
            "rate_type": {"type": "string", "maxLength": 32, "description": "Active company rate type code, such as spot or closing."},
            "from_currency": {"type": "string", "maxLength": 3, "description": "Source ISO 4217 currency code."},
            "to_currency": {"type": "string", "maxLength": 3, "description": "Target ISO 4217 currency code, distinct from from_currency."},
            "effective_date": day(),
            "rate": {"type": "string", "maxLength": 32, "description": "Positive exact decimal string (up to 12 decimal places): 1 from_currency = rate to_currency."},
            "source": string(200),
            "note": string(500)
        }),
    )
}
fn rate_supersede_schema() -> Value {
    schema(
        &["rate_id", "rate", "reason"],
        json!({
            "rate_id": identifier(),
            "rate": {"type": "string", "maxLength": 32, "description": "Positive exact decimal string (up to 12 decimal places)."},
            "reason": {"type": "string", "maxLength": 500, "description": "Required audit reason for superseding the existing rate."},
            "source": string(200),
            "clear_source": boolean(),
            "note": string(500),
            "clear_note": boolean()
        }),
    )
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/ledger.exchange_rate_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation {
            key: "finance.ledger.exchange_rate.type.list",
            title: "List exchange rate types",
            summary: "Read the company's configured exchange rate types (such as spot or closing) in code order.",
            keywords: &["currency", "fx", "rate type"],
            capability: VIEW,
            input: type_list_schema,
            output,
            handler: Handler::Read(&Read::Types),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.exchange_rate.list",
            title: "List exchange rates",
            summary: "Read company exchange rates newest effective date first, optionally filtered by rate type, currencies, date bounds, or including superseded history.",
            keywords: &["currency", "fx", "exchange rate"],
            capability: VIEW,
            input: rate_list_schema,
            output,
            handler: Handler::Read(&Read::List),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.exchange_rate.get",
            title: "Read an exchange rate and its history",
            summary: "Read one recorded exchange rate and the full append-only revision chain for its currency pair, rate type and effective date.",
            keywords: &["currency", "fx", "history"],
            capability: VIEW,
            input: rate_get_schema,
            output,
            handler: Handler::Read(&Read::Get),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.exchange_rate.lookup",
            title: "Look up effective exchange rate",
            summary: "Resolve the effective company exchange rate for a currency pair and rate type on or before as_of_date; returns exact 1 when both currencies match and refuses when no rate exists.",
            keywords: &["currency", "fx", "effective rate", "conversion"],
            capability: VIEW,
            input: rate_lookup_schema,
            output,
            handler: Handler::Read(&Read::Lookup),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.exchange_rate.type.create",
            title: "Create an exchange rate type",
            summary: "Add a configurable company exchange rate type such as spot or closing. Codes are permanent and never deleted.",
            keywords: &["currency", "fx", "rate type"],
            capability: MANAGE_EXCHANGE_RATES,
            input: type_create_schema,
            output,
            handler: Handler::SafeWrite(&Write::CreateType),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.exchange_rate.type.update",
            title: "Change an exchange rate type",
            summary: "Rename, describe or activate/deactivate a company exchange rate type while preserving its code and historical rates.",
            keywords: &["currency", "fx", "rate type"],
            capability: MANAGE_EXCHANGE_RATES,
            input: type_update_schema,
            output,
            handler: Handler::SafeWrite(&Write::UpdateType),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.exchange_rate.record",
            title: "Record an exchange rate",
            summary: "Record a new immutable dated exchange rate for a company currency pair and active rate type. Marks both currencies used in Core Currency.",
            keywords: &["currency", "fx", "exchange rate"],
            capability: MANAGE_EXCHANGE_RATES,
            input: rate_record_schema,
            output,
            handler: Handler::SafeWrite(&Write::RecordRate),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.exchange_rate.supersede",
            title: "Supersede an exchange rate",
            summary: "Correct a current exchange rate by appending a superseding immutable row with a mandatory reason; the previous rate remains in the audit trail.",
            keywords: &["currency", "fx", "exchange rate", "correction"],
            capability: MANAGE_EXCHANGE_RATES,
            input: rate_supersede_schema,
            output,
            handler: Handler::SafeWrite(&Write::SupersedeRate),
            channels: Channels::Every,
            step_up: &[],
        },
    ],
    guides: &[Guide {
        key: "finance.ledger.exchange_rates",
        title: "Company exchange rates",
        summary: "Configurable rate types, immutable dated rates, Core Currency checks and append-only superseding.",
        keywords: &["currency", "fx", "exchange rate"],
        capability: VIEW,
        body: "company_id is optional: omit it to act in your active work company, or pass one you can work in. Read finance.ledger.exchange_rate.type.list and finance.ledger.book.currencies first. Configure company rate types (such as spot or closing) with exchange_rate.type.create and update label, description or active state with exchange_rate.type.update; codes are permanent and never deleted. Record dated rates as positive exact decimal strings (up to 12 decimal places) with exchange_rate.record; both currencies are checked against Core Currency and marked used. Never overwrite a rate: correct a current rate with exchange_rate.supersede and a required audit reason so the prior row stays in history. Read exchange_rate.list (optionally include_superseded=true), exchange_rate.get for one slot's full revision chain, and exchange_rate.lookup for the effective rate on or before as_of_date (same currency returns exact 1; pass through_rate_id to reproduce an earlier lookup).",
    }],
}) }
