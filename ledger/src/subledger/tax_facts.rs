//! Validation of the source system's tax evidence on an open item. The facts
//! are retained as evidence only: never tax lines, and never a tax calculation
//! on a residual.
use crate::{MinorUnits, Money};
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{json, Value};

/// The facts of one item, or why they do not agree with its `gross` total.
/// `book_precision` words a refusal of an amount finer than `units`: the
/// book's precision, else the document currency's.
pub fn source_tax_facts(
    text: &str,
    gross: Money,
    units: MinorUnits,
    book_precision: bool,
) -> std::result::Result<Value, String> {
    let facts: Value = if ["unknown", "not_applicable"].contains(&text) {
        json!({"status": text})
    } else {
        serde_json::from_str(text)
            .map_err(|_| "source_tax_facts must be a JSON object".to_owned())?
    };
    let object = facts
        .as_object()
        .ok_or("source_tax_facts must be a JSON object")?;
    let status = facts["status"].as_str().unwrap_or("");
    if ["unknown", "not_applicable"].contains(&status) {
        if object.len() != 1 {
            return Err(
                "unknown or not_applicable tax facts cannot contain supplied amounts".into(),
            );
        }
        return Ok(facts);
    }
    if status != "supplied" {
        return Err("source_tax_facts status must be unknown, not_applicable or supplied".into());
    }
    let precision_msg = if book_precision {
        "source tax amounts must use book precision"
    } else {
        "source tax amounts must use the document currency's precision"
    };
    let amount = |value: &Value| -> std::result::Result<Money, String> {
        let value = value
            .as_str()
            .ok_or("source tax amounts must be decimal strings")?;
        let money = Money::parse(value, units).map_err(|_| precision_msg)?;
        if money < Money::ZERO {
            return Err("source tax amounts cannot be negative".into());
        }
        Ok(money)
    };
    let tax = facts
        .get("tax_total")
        .filter(|v| !v.is_null())
        .map(amount)
        .transpose()?;
    let net = facts
        .get("net")
        .filter(|v| !v.is_null())
        .map(amount)
        .transpose()?;
    if tax.zip(net).is_some_and(|(tax, net)| tax + net != gross) {
        return Err("source net plus tax_total must equal original_total".into());
    }
    let mut line_net = Money::ZERO;
    let mut line_tax = Money::ZERO;
    let mut line_total = Money::ZERO;
    let mut complete_net = true;
    let mut complete_tax = true;
    if let Some(lines) = facts.get("lines") {
        let lines = lines
            .as_array()
            .filter(|l| !l.is_empty() && l.len() <= 500)
            .ok_or("source tax lines must contain 1 to 500 lines")?;
        for (index, line) in lines.iter().enumerate() {
            let number = index + 1;
            if !line.is_object() {
                return Err(format!("source tax line {number} must be an object"));
            }
            let line_amount = |key: &str| -> std::result::Result<Option<Money>, String> {
                line.get(key)
                    .filter(|value| !value.is_null())
                    .map(|value| {
                        amount(value)
                            .map_err(|message| format!("source tax line {number} {key}: {message}"))
                    })
                    .transpose()
            };
            let taxable = line_amount("taxable_amount")?;
            let net = line_amount("net")?;
            let tax_amount = line_amount("tax_amount")?;
            let gross = line_amount("gross")?;
            let add = |total: Money, value: Money| {
                Money::new((total + value).amount(), units)
                    .map_err(|error| format!("source tax line {number}: {error}"))
            };
            if let Some(value) = net {
                line_net = add(line_net, value)?;
            } else {
                complete_net = false;
            }
            if let Some(value) = tax_amount {
                line_tax = add(line_tax, value)?;
            } else {
                complete_tax = false;
            }
            if let (Some(net), Some(tax_amount), Some(gross)) = (net, tax_amount, gross) {
                if net + tax_amount != gross {
                    return Err(format!(
                        "source tax line {number}: net plus tax_amount must equal gross"
                    ));
                }
            }
            let total = match (gross, net, tax_amount) {
                (Some(gross), _, _) => gross,
                (None, Some(net), Some(tax_amount)) => add(net, tax_amount)?,
                _ => {
                    return Err(format!(
                        "source tax line {number}: gross or both net and tax_amount are required to reconcile with original_total"
                    ));
                }
            };
            line_total = add(line_total, total)?;
            let rate = line
                .get("rate")
                .filter(|value| !value.is_null())
                .map(|rate| {
                    let rate = rate
                        .as_str()
                        .ok_or_else(|| {
                            format!("source tax line {number} rate must be a decimal string")
                        })?
                        .parse::<Decimal>()
                        .map_err(|_| {
                            format!("source tax line {number} rate must be a decimal string")
                        })?;
                    if rate < Decimal::ZERO {
                        return Err(format!("source tax line {number} rate cannot be negative"));
                    }
                    Ok(rate)
                })
                .transpose()?;
            if let (Some(taxable), Some(rate), Some(tax_amount)) = (taxable, rate, tax_amount) {
                let calculated = taxable
                    .amount()
                    .checked_mul(rate)
                    .and_then(|value| value.checked_div(Decimal::from(100)))
                    .ok_or_else(|| {
                        format!("source tax line {number} rate calculation is too large")
                    })?
                    .round_dp_with_strategy(
                        u32::from(units.get()),
                        RoundingStrategy::MidpointAwayFromZero,
                    );
                if calculated != tax_amount.amount() {
                    return Err(format!(
                        "source tax line {number}: taxable_amount multiplied by rate must round to tax_amount"
                    ));
                }
            }
        }
        let line_subject = if lines.len() == 1 {
            "source tax line 1".to_owned()
        } else {
            format!("source tax lines 1 to {}", lines.len())
        };
        if net.is_some() && !complete_net {
            return Err(format!(
                "{line_subject}: every net amount is required to agree with net"
            ));
        }
        if net.is_some_and(|total| total != line_net) {
            return Err(format!("{line_subject}: net amounts must equal net"));
        }
        if tax.is_some() && !complete_tax {
            return Err(format!(
                "{line_subject}: every tax_amount is required to agree with tax_total"
            ));
        }
        if tax.is_some_and(|total| total != line_tax) {
            return Err(format!("{line_subject}: tax amounts must equal tax_total"));
        }
        if line_total != gross {
            return Err(format!(
                "{line_subject}: line totals must equal original_total"
            ));
        }
    } else if tax.is_none() && net.is_none() {
        return Err("supplied tax facts require a net, tax_total or source lines".into());
    }
    Ok(facts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cents(text: &str) -> Money {
        Money::parse(text, MinorUnits::new(2).unwrap()).unwrap()
    }
    fn read(facts: Value, gross: &str) -> std::result::Result<Value, String> {
        source_tax_facts(
            &facts.to_string(),
            cents(gross),
            MinorUnits::new(2).unwrap(),
            true,
        )
    }

    #[test]
    fn unknown_facts_carry_no_amounts() {
        let units = MinorUnits::new(2).unwrap();
        assert_eq!(
            source_tax_facts("unknown", cents("10"), units, true),
            Ok(json!({"status":"unknown"}))
        );
        assert!(read(json!({"status":"unknown","net":"1.00"}), "10").is_err());
    }

    #[test]
    fn net_and_tax_add_up_to_the_original_total() {
        let facts = json!({"status":"supplied","net":"100.00","tax_total":"6.00"});
        assert!(read(facts.clone(), "106.00").is_ok());
        assert!(read(facts, "106.01").is_err());
    }

    #[test]
    fn a_line_tax_is_its_rate_rounded_half_away_from_zero() {
        // 10.75 at 6% is 0.645, which rounds up to 0.65.
        let line = |tax: &str, gross: &str| {
            json!({"status":"supplied","lines":[
                {"rate":"6","taxable_amount":"10.75","net":"10.75","tax_amount":tax,"gross":gross}]})
        };
        assert!(read(line("0.65", "11.40"), "11.40").is_ok());
        assert!(read(line("0.64", "11.39"), "11.39")
            .unwrap_err()
            .contains("must round to tax_amount"));
    }

    #[test]
    fn every_line_supports_a_total_the_source_supplies() {
        let facts = json!({"status":"supplied","tax_total":"6.00","lines":[
            {"net":"100.00","tax_amount":"6.00"},{"gross":"50.00"}]});
        assert!(read(facts, "156.00")
            .unwrap_err()
            .contains("every tax_amount is required"));
    }

    #[test]
    fn an_amount_finer_than_the_currency_names_which_currency() {
        let units = MinorUnits::new(0).unwrap();
        let facts = json!({"status":"supplied","net":"100.50"}).to_string();
        let yen = Money::parse("100", units).unwrap();
        assert!(source_tax_facts(&facts, yen, units, true)
            .unwrap_err()
            .contains("book precision"));
        assert!(source_tax_facts(&facts, yen, units, false)
            .unwrap_err()
            .contains("document currency's precision"));
    }
}
