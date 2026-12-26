//! Input validation, token matching, and JSON schemas for custom-job Work in
//! Progress relief reconciliation.
use super::{FactoryWipReliefInput, WipReliefReconciliationOptions};
use crate::{
    inventory_accounting::{
        valid_period_str,
        wip_relief::{
            negate_decimal_text, parse_signed_decimal, valid_wip_reason, NormalizedWipRelief,
        },
    },
    FieldError, LedgerError, Result,
};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::{json, Value};

pub(super) fn contains_token(haystack: &str, token: &str) -> bool {
    let hb = haystack.as_bytes();
    let tb = token.as_bytes();
    if tb.is_empty() || tb.len() > hb.len() {
        return false;
    }
    let is_word = |b: u8| b.is_ascii_alphanumeric();
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(token) {
        let pos = start + rel;
        let end = pos + tb.len();
        let before_ok = pos == 0 || !is_word(hb[pos - 1]);
        let after_ok = end == hb.len() || !is_word(hb[end]);
        if before_ok && after_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

pub(super) fn clone_norm(n: &NormalizedWipRelief) -> NormalizedWipRelief {
    NormalizedWipRelief {
        company_id: n.company_id,
        event_key: n.event_key.clone(),
        movement_id: n.movement_id.clone(),
        wip_relief_id: n.wip_relief_id,
        order_id: n.order_id,
        order_code: n.order_code.clone(),
        sales_order_id: n.sales_order_id,
        sales_order_number: n.sales_order_number.clone(),
        sales_order_line_number: n.sales_order_line_number,
        delivery_id: n.delivery_id,
        return_id: n.return_id,
        reason: n.reason.clone(),
        amount_dec: n.amount_dec,
        amount_text: n.amount_text.clone(),
        relieved_text: n.relieved_text.clone(),
        currency_code: n.currency_code.clone(),
        effective_date_str: n.effective_date_str.clone(),
        period: n.period.clone(),
        cost_center: n.cost_center.clone(),
        source_reference: n.source_reference.clone(),
        analytical_dimensions: n.analytical_dimensions.clone(),
    }
}

pub(super) fn validate_input_row(
    company_id: i64,
    line: usize,
    item: &FactoryWipReliefInput,
) -> std::result::Result<(Decimal, NormalizedWipRelief), Vec<FieldError>> {
    let mut errs = Vec::new();
    if item.wip_relief_id <= 0 {
        errs.push(FieldError::new("wip_relief_id", "must be greater than 0").on_line(line));
    }
    let expected_movement = format!("wip_relief:{}", item.wip_relief_id);
    let movement_id = match item.movement_id.as_deref().map(str::trim) {
        None | Some("") => expected_movement.clone(),
        Some(m) if m == expected_movement => m.to_owned(),
        Some(_) => {
            errs.push(
                FieldError::new("movement_id", format!("must equal {expected_movement}"))
                    .on_line(line),
            );
            String::new()
        }
    };
    if item.order_id <= 0 {
        errs.push(FieldError::new("order_id", "must be greater than 0").on_line(line));
    }
    let order_code = item.order_code.trim();
    if order_code.is_empty() {
        errs.push(FieldError::new("order_code", "can't be blank").on_line(line));
    } else if order_code.chars().count() > 255 {
        errs.push(
            FieldError::new("order_code", "should be at most 255 character(s)").on_line(line),
        );
    }
    if item.sales_order_id.is_some_and(|id| id <= 0) {
        errs.push(FieldError::new("sales_order_id", "must be greater than 0").on_line(line));
    }
    if item.sales_order_line_number.is_some_and(|n| n <= 0) {
        errs.push(
            FieldError::new("sales_order_line_number", "must be greater than 0").on_line(line),
        );
    }
    if item.delivery_id.is_some_and(|id| id <= 0) {
        errs.push(FieldError::new("delivery_id", "must be greater than 0").on_line(line));
    }
    if item.return_id.is_some_and(|id| id <= 0) {
        errs.push(FieldError::new("return_id", "must be greater than 0").on_line(line));
    }
    let sales_order_number = match item.sales_order_number.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(s) if s.chars().count() <= 128 => Some(s.to_owned()),
        Some(_) => {
            errs.push(
                FieldError::new("sales_order_number", "should be at most 128 character(s)")
                    .on_line(line),
            );
            None
        }
    };
    let cost_center = match item.cost_center.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(s) if s.chars().count() <= 64 => Some(s.to_owned()),
        Some(_) => {
            errs.push(
                FieldError::new("cost_center", "should be at most 64 character(s)").on_line(line),
            );
            None
        }
    };
    let reason = item.reason.trim();
    if !valid_wip_reason(reason) {
        errs.push(
            FieldError::new(
                "reason",
                "must be delivery, return, order_ended or cost_adjustment",
            )
            .on_line(line),
        );
    }
    let curr_trim = item.currency_code.trim();
    let currency_code =
        if curr_trim.len() == 3 && curr_trim.bytes().all(|b| b.is_ascii_alphabetic()) {
            curr_trim.to_ascii_uppercase()
        } else {
            errs.push(FieldError::new("currency_code", "must be 3 letters").on_line(line));
            String::new()
        };
    let effective_date_str = match item.effective_date.trim().parse::<Date>() {
        Ok(d) => d.to_string(),
        Err(_) => {
            errs.push(FieldError::new("effective_date", "must be YYYY-MM-DD").on_line(line));
            String::new()
        }
    };
    let period = match valid_period_str(&item.period) {
        Some(p) => p,
        None => {
            errs.push(FieldError::new("period", "must be YYYY-MM").on_line(line));
            String::new()
        }
    };
    let mut relieved_dec = Decimal::ZERO;
    let mut relieved_text = String::new();
    let mut amount_dec = Decimal::ZERO;
    let mut amount_text = String::new();
    match parse_signed_decimal(&item.relieved_amount) {
        Ok((r_dec, r_txt)) => {
            relieved_dec = r_dec;
            relieved_text = r_txt;
            amount_dec = -r_dec;
            amount_text = negate_decimal_text(&relieved_text);
            if let Some(raw_amt) = item.amount.as_deref() {
                match parse_signed_decimal(raw_amt) {
                    Ok((a_dec, a_txt)) if a_dec == amount_dec => {
                        amount_text = a_txt;
                    }
                    Ok(_) => errs.push(
                        FieldError::new("amount", "must equal -relieved_amount").on_line(line),
                    ),
                    Err(_) => errs.push(
                        FieldError::new("amount", "must be a non-zero decimal").on_line(line),
                    ),
                }
            }
        }
        Err(_) => {
            errs.push(
                FieldError::new("relieved_amount", "must be a non-zero decimal").on_line(line),
            );
        }
    }

    if !errs.is_empty() {
        return Err(errs);
    }

    let source_reference = json!({
        "request_id": movement_id,
        "reason": reason,
        "reconciled": true,
        "posting_authority": "factory/production_execution",
        "order_or_batch_ref": order_code,
        "sales_order_id": item.sales_order_id,
        "sales_order_number": sales_order_number,
        "sales_order_line_number": item.sales_order_line_number,
        "delivery_id": item.delivery_id,
        "return_id": item.return_id,
    });
    let analytical_dimensions = json!({
        "order_or_batch_ref": order_code,
        "sales_order_id": item.sales_order_id,
        "sales_order_line_number": item.sales_order_line_number,
        "cost_center": cost_center,
    });

    Ok((
        relieved_dec,
        NormalizedWipRelief {
            company_id,
            event_key: movement_id.clone(),
            movement_id,
            wip_relief_id: item.wip_relief_id,
            order_id: item.order_id,
            order_code: order_code.to_owned(),
            sales_order_id: item.sales_order_id,
            sales_order_number,
            sales_order_line_number: item.sales_order_line_number,
            delivery_id: item.delivery_id,
            return_id: item.return_id,
            reason: reason.to_owned(),
            amount_dec,
            amount_text,
            relieved_text,
            currency_code,
            effective_date_str,
            period,
            cost_center,
            source_reference,
            analytical_dimensions,
        },
    ))
}

pub(crate) fn parse_operation_input(
    input: &Value,
) -> Result<(Vec<FactoryWipReliefInput>, WipReliefReconciliationOptions)> {
    let entries_val = input.get("entries").ok_or(LedgerError::InvalidOption)?;
    let entries: Vec<FactoryWipReliefInput> =
        serde_json::from_value(entries_val.clone()).map_err(|_| LedgerError::InvalidOption)?;
    let post_ready = match input.get("post_ready") {
        None | Some(Value::Null) => true,
        Some(v) => v.as_bool().ok_or(LedgerError::InvalidOption)?,
    };
    let allow_manual_overlap = match input.get("allow_manual_overlap") {
        None | Some(Value::Null) => false,
        Some(v) => v.as_bool().ok_or(LedgerError::InvalidOption)?,
    };
    Ok((
        entries,
        WipReliefReconciliationOptions {
            post_ready,
            allow_manual_overlap,
        },
    ))
}

pub(crate) fn wip_list_schema() -> Value {
    json!({
        "type": "object",
        "required": [],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1, "nullable": true},
            "order_id": {"type": "integer", "minimum": 1, "nullable": true},
            "order_code": {"type": "string", "maxLength": 255, "nullable": true},
            "reason": {"type": "string", "enum": ["delivery", "return", "order_ended", "cost_adjustment"], "nullable": true},
            "period": {"type": "string", "maxLength": 7, "nullable": true},
            "status": {"type": "string", "enum": ["pending", "held", "posted"], "nullable": true},
            "hold_code": {"type": "string", "maxLength": 64, "nullable": true},
            "batch_id": {"type": "integer", "minimum": 1, "nullable": true},
            "batch_line_id": {"type": "integer", "minimum": 1, "nullable": true},
            "entry_id": {"type": "integer", "minimum": 1, "nullable": true},
            "entry_line_id": {"type": "integer", "minimum": 1, "nullable": true},
            "search": {"type": "string", "maxLength": 100, "nullable": true},
            "after_id": {"type": "integer", "minimum": 1, "nullable": true},
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100, "nullable": true}
        }
    })
}

pub(crate) fn reconcile_schema() -> Value {
    json!({
        "type": "object",
        "required": ["entries"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1, "nullable": true},
            "post_ready": {"type": "boolean", "nullable": true},
            "allow_manual_overlap": {"type": "boolean", "nullable": true},
            "entries": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["wip_relief_id", "order_id", "order_code", "reason", "currency_code", "relieved_amount", "effective_date", "period"],
                    "properties": {
                        "wip_relief_id": {"type": "integer", "minimum": 1},
                        "movement_id": {"type": "string", "maxLength": 128, "nullable": true},
                        "order_id": {"type": "integer", "minimum": 1},
                        "order_code": {"type": "string", "maxLength": 255},
                        "sales_order_id": {"type": "integer", "minimum": 1, "nullable": true},
                        "sales_order_number": {"type": "string", "maxLength": 128, "nullable": true},
                        "sales_order_line_number": {"type": "integer", "minimum": 1, "nullable": true},
                        "delivery_id": {"type": "integer", "minimum": 1, "nullable": true},
                        "return_id": {"type": "integer", "minimum": 1, "nullable": true},
                        "reason": {"type": "string", "enum": ["delivery", "return", "order_ended", "cost_adjustment"]},
                        "currency_code": {"type": "string", "maxLength": 3},
                        "relieved_amount": {"type": "string", "maxLength": 48},
                        "amount": {"type": "string", "maxLength": 48, "nullable": true},
                        "effective_date": {"type": "string", "maxLength": 10},
                        "period": {"type": "string", "maxLength": 7},
                        "cost_center": {"type": "string", "maxLength": 64, "nullable": true}
                    }
                }
            }
        }
    })
}
