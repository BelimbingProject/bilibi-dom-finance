//! Validation of exchange rate types, dated rates and superseding changes.
use super::{
    store, ExchangeRate, ExchangeRateType, ExchangeRateTypeChange, NewExchangeRate,
    NewExchangeRateType, SupersedeExchangeRate, EXCHANGE_RATE_PLACES,
};
use crate::{currency, FieldError, LedgerError, Money, Result};
use bilibi_agent_api::OperationClient;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;

/// Rates stay below 1E+12 so downstream multi-currency products cannot overflow.
const RATE_CEILING: i64 = 1_000_000_000_000;
const TYPE_CODE_MAX: usize = 32;
const TYPE_NAME_MAX: usize = 100;
const SOURCE_MAX: usize = 200;
const NOTE_MAX: usize = 500;

pub(crate) struct ValidRateType {
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub active: bool,
}

pub(crate) struct ValidRateTypeChange {
    pub name: String,
    pub description: Option<String>,
    pub active: bool,
}

pub(crate) struct ValidNewRate {
    pub rate_type: ExchangeRateType,
    pub from_currency: String,
    pub to_currency: String,
    pub effective_date: Date,
    pub rate: Decimal,
    pub source: Option<String>,
    pub note: Option<String>,
}

pub(crate) struct ValidSupersede {
    pub previous: ExchangeRate,
    pub rate: Decimal,
    pub source: Option<String>,
    pub note: Option<String>,
    pub reason: String,
}

/// Parses an exchange rate entered as text, allowing thousands commas.
pub(crate) fn parse_rate_text(text: &str) -> std::result::Result<Decimal, FieldError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(FieldError::new("rate", "can't be blank"));
    }
    let plain = Money::ungrouped(trimmed)
        .ok_or_else(|| FieldError::new("rate", "must be a positive number, like 4.4250"))?;
    Decimal::from_str_exact(&plain)
        .map_err(|_| FieldError::new("rate", "must be a positive number, like 4.4250"))
}

pub(crate) fn validate_rate_value(rate: Decimal) -> std::result::Result<Decimal, FieldError> {
    if rate <= Decimal::ZERO {
        return Err(FieldError::new("rate", "must be greater than 0"));
    }
    if rate.round_dp(EXCHANGE_RATE_PLACES) != rate {
        return Err(FieldError::new(
            "rate",
            format!("has more than {EXCHANGE_RATE_PLACES} decimal places"),
        ));
    }
    if rate >= Decimal::from(RATE_CEILING) {
        return Err(FieldError::new("rate", "must be less than 1E+12"));
    }
    Ok(rate.normalize())
}

fn clean_opt(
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

fn valid_type_code(raw: &str) -> std::result::Result<String, FieldError> {
    let code = raw.trim().to_ascii_lowercase();
    if code.is_empty() {
        return Err(FieldError::new("code", "can't be blank"));
    }
    let bytes = code.as_bytes();
    let ok = code.len() <= TYPE_CODE_MAX
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
    if !ok {
        return Err(FieldError::new(
            "code",
            "must start with a lowercase letter and use only lowercase letters, digits, hyphens and underscores (at most 32 characters)",
        ));
    }
    Ok(code)
}

pub(super) fn valid_currency_shape(
    raw: &str,
    field: &'static str,
) -> std::result::Result<String, FieldError> {
    let code = raw.trim().to_ascii_uppercase();
    if code.is_empty() {
        return Err(FieldError::new(field, "can't be blank"));
    }
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(FieldError::new(field, "has invalid format"));
    }
    Ok(code)
}

pub(crate) async fn validate_new_type(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    new: &NewExchangeRateType,
) -> Result<std::result::Result<ValidRateType, Vec<FieldError>>> {
    let mut errors = Vec::new();
    let code = match valid_type_code(&new.code) {
        Ok(code) => Some(code),
        Err(err) => {
            errors.push(err);
            None
        }
    };
    let name = new.name.trim().to_owned();
    if name.is_empty() {
        errors.push(FieldError::new("name", "can't be blank"));
    } else if name.chars().count() > TYPE_NAME_MAX {
        errors.push(FieldError::new(
            "name",
            format!("should be at most {TYPE_NAME_MAX} character(s)"),
        ));
    }
    let description = clean_opt(
        new.description.as_deref(),
        "description",
        NOTE_MAX,
        &mut errors,
    );
    if let Some(code) = &code {
        if store::find_type_by_code(client, tenant, company_id, code)
            .await?
            .is_some()
        {
            errors.push(FieldError::new("code", "has already been taken"));
        }
    }
    match (errors.is_empty(), code) {
        (true, Some(code)) => Ok(Ok(ValidRateType {
            code,
            name,
            description,
            active: new.active,
        })),
        _ => Ok(Err(errors)),
    }
}

pub(crate) fn validate_type_change(
    current: &ExchangeRateType,
    change: &ExchangeRateTypeChange,
) -> std::result::Result<ValidRateTypeChange, Vec<FieldError>> {
    let mut errors = Vec::new();
    let name = match &change.name {
        Some(raw) => {
            let trimmed = raw.trim().to_owned();
            if trimmed.is_empty() {
                errors.push(FieldError::new("name", "can't be blank"));
            } else if trimmed.chars().count() > TYPE_NAME_MAX {
                errors.push(FieldError::new(
                    "name",
                    format!("should be at most {TYPE_NAME_MAX} character(s)"),
                ));
            }
            trimmed
        }
        None => current.name.clone(),
    };
    let description = match &change.description {
        Some(next) => clean_opt(next.as_deref(), "description", NOTE_MAX, &mut errors),
        None => current.description.clone(),
    };
    let active = change.active.unwrap_or(current.active);
    if errors.is_empty() {
        Ok(ValidRateTypeChange {
            name,
            description,
            active,
        })
    } else {
        Err(errors)
    }
}

pub(crate) async fn validate_new_rate(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    new: &NewExchangeRate,
) -> Result<std::result::Result<ValidNewRate, Vec<FieldError>>> {
    let tenant = scope.tenant();
    let mut errors = Vec::new();
    let rt_code = new.rate_type.trim().to_ascii_lowercase();
    let rate_type = if rt_code.is_empty() {
        errors.push(FieldError::new("rate_type", "can't be blank"));
        None
    } else {
        match store::find_type_by_code(client, tenant, company_id, &rt_code).await? {
            Some(rt) if !rt.active => {
                errors.push(FieldError::new("rate_type", "is inactive"));
                None
            }
            Some(rt) => Some(rt),
            None => {
                errors.push(FieldError::new(
                    "rate_type",
                    "is not a rate type of this company",
                ));
                None
            }
        }
    };
    let from_currency = match valid_currency_shape(&new.from_currency, "from_currency") {
        Ok(code) => match currency::choose_field(client, scope, &code, "from_currency").await? {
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
    let to_currency = match valid_currency_shape(&new.to_currency, "to_currency") {
        Ok(code) => match currency::choose_field(client, scope, &code, "to_currency").await? {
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
    if let (Some(from), Some(to)) = (&from_currency, &to_currency) {
        if from == to {
            errors.push(FieldError::new(
                "to_currency",
                "must differ from the source currency",
            ));
        }
    }
    let rate = match validate_rate_value(new.rate) {
        Ok(rate) => Some(rate),
        Err(err) => {
            errors.push(err);
            None
        }
    };
    let source = clean_opt(new.source.as_deref(), "source", SOURCE_MAX, &mut errors);
    let note = clean_opt(new.note.as_deref(), "note", NOTE_MAX, &mut errors);
    if let (Some(rt), Some(from), Some(to)) = (&rate_type, &from_currency, &to_currency) {
        if from != to
            && store::slot_exists(
                client,
                tenant,
                company_id,
                rt.id,
                from,
                to,
                new.effective_date,
            )
            .await?
        {
            errors.push(FieldError::new(
                "effective_date",
                "already has a rate for this currency pair and rate type; supersede the existing rate instead",
            ));
        }
    }
    match (
        errors.is_empty(),
        rate_type,
        from_currency,
        to_currency,
        rate,
    ) {
        (true, Some(rate_type), Some(from_currency), Some(to_currency), Some(rate)) => {
            Ok(Ok(ValidNewRate {
                rate_type,
                from_currency,
                to_currency,
                effective_date: new.effective_date,
                rate,
                source,
                note,
            }))
        }
        _ => Ok(Err(errors)),
    }
}

pub(crate) async fn validate_supersede(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    rate_id: i64,
    replacement: &SupersedeExchangeRate,
) -> Result<std::result::Result<ValidSupersede, Vec<FieldError>>> {
    let previous = store::find_rate(client, tenant, company_id, rate_id)
        .await?
        .ok_or(LedgerError::ExchangeRateRecordNotFound)?;
    if !previous.is_current() {
        return Err(LedgerError::ExchangeRateSuperseded);
    }
    let mut errors = Vec::new();
    let rate = match validate_rate_value(replacement.rate) {
        Ok(rate) => Some(rate),
        Err(err) => {
            errors.push(err);
            None
        }
    };
    let source = clean_opt(
        replacement.source.as_deref(),
        "source",
        SOURCE_MAX,
        &mut errors,
    );
    let note = clean_opt(replacement.note.as_deref(), "note", NOTE_MAX, &mut errors);
    let reason = replacement.reason.trim().to_owned();
    if reason.is_empty() {
        errors.push(FieldError::new("reason", "can't be blank"));
    } else if reason.chars().count() > NOTE_MAX {
        errors.push(FieldError::new(
            "reason",
            format!("should be at most {NOTE_MAX} character(s)"),
        ));
    }
    if let Some(rate) = rate {
        if rate == previous.rate && source == previous.source && note == previous.note {
            errors.push(FieldError::new(
                "rate",
                "must change the rate, source or note",
            ));
        }
    }
    match (errors.is_empty(), rate) {
        (true, Some(rate)) => Ok(Ok(ValidSupersede {
            previous,
            rate,
            source,
            note,
            reason,
        })),
        _ => Ok(Err(errors)),
    }
}
