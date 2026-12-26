//! Line amounts and taxes (rounded once each through `Places`, as a share of
//! the invoice or order they take part of), tax aggregation, and
//! functional-currency tax conversion for Receivables drafts.
use super::parts::{Part, Whole};
use crate::{invalid, store, validation as v, ReceivableError as R, Result};
use bilibi_database::Error;
use bilibi_finance_ledger::{Account, AccountType, MinorUnits, Money};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) fn apply_functional_taxes(
    taxes: &mut [Value],
    currency_code: &str,
    book_currency: &str,
    rate: Option<Decimal>,
    txn_units: MinorUnits,
    book_units: MinorUnits,
) -> Result<Money> {
    let mut func_tax_sum = Decimal::ZERO;
    for row in taxes {
        let taxable = stored_money(&row["taxable_amount"], txn_units)?;
        let tax = stored_money(&row["tax_amount"], txn_units)?;
        let (func_taxable, func_tax) = if currency_code == book_currency {
            (taxable, tax)
        } else if let Some(rate) = rate {
            (
                Money::convert(taxable.amount(), rate, book_units)
                    .map_err(|e| invalid("exchange_rate", e.to_string()))?,
                Money::convert(tax.amount(), rate, book_units)
                    .map_err(|e| invalid("exchange_rate", e.to_string()))?,
            )
        } else {
            (Money::ZERO, Money::ZERO)
        };
        func_tax_sum = func_tax_sum
            .checked_add(func_tax.amount())
            .ok_or_else(|| invalid("exchange_rate", "must be less than 1E+16"))?;
        row["functional_taxable_amount"] = json!(func_taxable);
        row["functional_tax_amount"] = json!(func_tax);
    }
    Money::new(func_tax_sum, book_units).map_err(|e| invalid("exchange_rate", e.to_string()))
}

pub(super) type Calculation = (Vec<Value>, Vec<Value>, Money, Money, Money);

pub(super) fn calculate(
    input: &Value,
    setup: &Value,
    chart: &[Account],
    codes: &[Value],
    units: MinorUnits,
    whole: Option<&Whole>,
    positions: Option<&[usize]>,
) -> Result<Calculation> {
    let inputs = match input {
        Value::Null => Vec::new(),
        Value::Array(rows) => rows.clone(),
        other => vec![other.clone()],
    };
    let mut lines = Vec::new();
    for (index, input) in inputs.iter().enumerate() {
        lines.push(
            calculate_line(input, setup, chart, codes, units, index + 1).map_err(|e| match e {
                R::Invalid(mut errors) => {
                    for error in &mut errors {
                        error.line = Some(index + 1);
                    }
                    R::Invalid(errors)
                }
                other => other,
            })?,
        );
    }
    if let Some(whole) = whole {
        share(&mut lines, units, whole, positions)?;
    }
    let mut taxes: BTreeMap<(String, String), Value> = BTreeMap::new();
    let mut subtotal = Money::ZERO;
    let mut tax_total = Money::ZERO;
    for line in &lines {
        let amount = stored_money(&line["amount"], units)?;
        let tax = stored_money(&line["tax_amount"], units)?;
        subtotal = add(subtotal, amount, units)?;
        tax_total = add(tax_total, tax, units)?;
        if let Some(id) = line["tax_code_id"].as_i64() {
            let code = codes
                .iter()
                .find(|c| c["id"] == id)
                .expect("validated tax code");
            let tariff = line["tariff_code"].as_str().unwrap_or_default().to_owned();
            let group = taxes
                .entry((
                    code["code"].as_str().expect("stored code").into(),
                    tariff.clone(),
                ))
                .or_insert_with(|| {
                    json!({
                        "tax_code_id": id,
                        "tax_code": code["code"],
                        "tax_rate": code["rate"],
                        "account_id": code["account_id"],
                        "tariff_code": tariff,
                        "taxable_amount": "0",
                        "tax_amount": "0",
                    })
                });
            group["taxable_amount"] = json!(add(
                stored_money(&group["taxable_amount"], units)?,
                amount,
                units
            )?);
            group["tax_amount"] =
                json!(add(stored_money(&group["tax_amount"], units)?, tax, units)?);
        }
    }
    let total = add(subtotal, tax_total, units)?;
    Ok((
        lines,
        taxes.into_values().collect(),
        subtotal,
        tax_total,
        total,
    ))
}

/// Turns each line's own amount and tax into its share of the whole.
fn share(
    lines: &mut [Value],
    units: MinorUnits,
    whole: &Whole,
    positions: Option<&[usize]>,
) -> Result<()> {
    let mut parts = lines
        .iter()
        .map(|line| {
            Ok(Part {
                description: line["description"].as_str().unwrap_or_default().to_owned(),
                unit_price: store::decode(line["unit_price"].clone())?,
                price_includes_tax: line["price_includes_tax"].as_bool().unwrap_or(false),
                tax_code_id: line["tax_code_id"].as_i64(),
                quantity: store::decode(line["quantity"].clone())?,
                amount: stored_money(&line["amount"], units)?.amount(),
                tax: stored_money(&line["tax_amount"], units)?.amount(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    whole.share_lines(units.places(), &mut parts, positions);
    for (line, part) in lines.iter_mut().zip(parts) {
        line["amount"] = json!(money(part.amount, units, "amount")?);
        line["tax_amount"] = json!(money(part.tax, units, "total")?);
    }
    Ok(())
}

fn calculate_line(
    input: &Value,
    setup: &Value,
    chart: &[Account],
    codes: &[Value],
    units: MinorUnits,
    number: usize,
) -> Result<Value> {
    let empty = json!({});
    let mut line = v::merge(
        None,
        if input.is_object() { input } else { &empty },
        &[
            "description",
            "quantity",
            "unit_price",
            "price_includes_tax",
            "account_id",
            "tax_code_id",
            "tariff_code",
        ],
    )?;
    v::text(&mut line, "description", true, 500)?;
    v::text(&mut line, "tariff_code", false, 32)?;
    line["tariff_code"] =
        json!(bilibi_ui::params::blank_to_none(line["tariff_code"].as_str()).unwrap_or_default());
    let price_includes_tax = match &line["price_includes_tax"] {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::String(s) if s == "true" || s == "1" => true,
        Value::String(s) if s == "false" || s == "0" || s.trim().is_empty() => false,
        _ => return Err(invalid("price_includes_tax", "is invalid")),
    };
    let limit = Decimal::from(10_000_000_000_000_000_i64);
    let quantity = v::decimal(&mut line, "quantity", true, limit, 4)?;
    let price = v::decimal(&mut line, "unit_price", false, limit, 4)?;
    v::integer(&mut line, "account_id", false)?;
    if line["account_id"].is_null() {
        line["account_id"] = setup["income_account_id"].clone();
    }
    v::account(&mut line, "account_id", chart, AccountType::Income)?;
    let tax_id = v::integer(&mut line, "tax_code_id", false)?;
    let rate = if let Some(id) = tax_id {
        let code = codes
            .iter()
            .find(|c| c["id"] == id)
            .ok_or_else(|| invalid("tax_code_id", "is not a tax code of this company"))?;
        if code["active"] != true {
            return Err(invalid("tax_code_id", "is an inactive tax code"));
        }
        Some(store::decode::<Decimal>(code["rate"].clone())?)
    } else {
        None
    };
    let places = units.places();
    let (amount, tax) = if price_includes_tax {
        let gross = places
            .line(quantity, price)
            .ok_or_else(|| invalid("amount", "must be less than 1E+16"))?;
        let (net, tax_dec) = places
            .tax_inclusive(gross, rate.unwrap_or(Decimal::ZERO))
            .ok_or_else(|| invalid("total", "must be less than 1E+16"))?;
        let amount = money(net, units, "amount")?;
        let tax = if rate.is_some() {
            money(tax_dec, units, "total")?
        } else {
            Money::ZERO
        };
        (amount, tax)
    } else {
        let amount = places
            .line(quantity, price)
            .ok_or_else(|| invalid("amount", "must be less than 1E+16"))?;
        let amount = money(amount, units, "amount")?;
        let tax = if let Some(rate) = rate {
            let tax = places
                .tax(amount.amount(), rate)
                .ok_or_else(|| invalid("total", "must be less than 1E+16"))?;
            money(tax, units, "total")?
        } else {
            Money::ZERO
        };
        (amount, tax)
    };
    let dimensions = bilibi_finance_ledger::parse_dimension_tags(input.get("dimensions"))
        .map_err(|message| invalid("dimensions", message))?;
    line["line_number"] = json!(number);
    line["price_includes_tax"] = json!(price_includes_tax);
    line["amount"] = json!(amount);
    line["tax_rate"] = json!(rate);
    line["tax_amount"] = json!(tax);
    line["dimensions"] = json!(dimensions);
    Ok(line)
}

fn money(value: Decimal, units: MinorUnits, field: &str) -> Result<Money> {
    Money::new(value, units).map_err(|e| invalid(field, e.to_string()))
}

pub(super) fn stored_money(value: &Value, units: MinorUnits) -> Result<Money> {
    Money::new(store::decode(value.clone())?, units).map_err(|_| R::Failed(Error::Internal))
}

pub(super) fn rebuilt_inputs(lines: &[crate::DocumentLine]) -> Vec<Value> {
    lines
        .iter()
        .map(|l| {
            json!({
                "description": l.description,
                "quantity": l.quantity.to_string(),
                "unit_price": l.unit_price.to_string(),
                "price_includes_tax": l.price_includes_tax,
                "account_id": l.account_id,
                "tax_code_id": l.tax_code_id,
                "tariff_code": l.tariff_code,
                "dimensions": l.dimensions,
            })
        })
        .collect()
}

fn add(left: Money, right: Money, units: MinorUnits) -> Result<Money> {
    Money::new(
        left.amount()
            .checked_add(right.amount())
            .ok_or_else(|| invalid("total", "must be less than 1E+16"))?,
        units,
    )
    .map_err(|e| invalid("total", e.to_string()))
}
