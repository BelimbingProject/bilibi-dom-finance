//! The control accounts of an opening register: the form's classification of
//! each opening account, and what the review shows of them.
use super::{arrange, render, Grid, ReviewBook};
use crate::{subledger::Control, Money};
use bilibi_database::{Error, Result};
use bilibi_ui::{BuiltinColumn, Cell, Choice, Combobox, FlexRow, Html};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// The input that holds the classifications, as account id to classification.
pub(super) const FIELD: &str = "opening_account_classifications";
const NOT_A_CONTROL: &str = "not_a_control";

fn label(classification: &str) -> &str {
    match classification {
        "receivables_control" => "Receivables control",
        "payables_control" => "Payables control",
        NOT_A_CONTROL => "Not a control",
        _ => "",
    }
}

/// Takes the classifications out of a posted form.
pub(super) fn posted(form: &mut Value) -> Value {
    let prefix = format!("conversion[{FIELD}][");
    let mut values = Map::new();
    if let Some(object) = form.as_object_mut() {
        object.retain(|key, value| {
            let Some(rest) = key.strip_prefix(&prefix) else {
                return true;
            };
            if let (Some(id), Some(classification)) = (rest.strip_suffix(']'), value.as_str()) {
                values.insert(id.to_owned(), json!(classification));
            }
            false
        });
    }
    Value::Object(values)
}

/// The classifications as the operation takes them.
pub(super) fn operation(values: &Value) -> Value {
    Value::Array(
        values
            .as_object()
            .into_iter()
            .flatten()
            .map(|(account_id, classification)| {
                json!({
                    "account_id": account_id.parse::<i64>().ok(),
                    "classification": classification,
                })
            })
            .collect(),
    )
}

/// What the batches already staged under a source reference classified: every
/// batch of one source, and its reconciliation, must agree.
pub(super) fn retained(context: &Value, source_reference: &Value) -> Option<Map<String, Value>> {
    let source_reference = source_reference.as_str().unwrap_or("").trim();
    if source_reference.is_empty() {
        return None;
    }
    context["stage_sources"]
        .as_array()?
        .iter()
        .find(|source| source["source_reference"].as_str() == Some(source_reference))?[FIELD]
        .as_object()
        .cloned()
}

/// The tables a register with a control account adds to the review.
pub(super) struct Controls {
    classifications: Grid,
    balances: Grid,
}

impl Controls {
    pub(super) fn new(control: Control) -> Result<Self> {
        Ok(Self {
            classifications: Grid::new(
                "conversion-classifications",
                "classification_grid",
                "Opening account classifications",
                vec![
                    BuiltinColumn::new("account", "Account"),
                    BuiltinColumn::new("opening", "Opening balance").right(),
                    BuiltinColumn::new("classification", "Classification"),
                ],
            )?,
            balances: Grid::new(
                "conversion-balances",
                "balance_grid",
                match control {
                    Control::Receivables => "Opening reconciliation; balances are debit-positive",
                    Control::Payables => "Opening reconciliation; balances are credit-positive",
                },
                vec![
                    BuiltinColumn::new("account", "Account"),
                    BuiltinColumn::new("debits", "Gross debits").right(),
                    BuiltinColumn::new("credits", "Gross credits").right(),
                    BuiltinColumn::new("register", "Net register balance").right(),
                    BuiltinColumn::new("opening", "Opening balance").right(),
                    BuiltinColumn::new("difference", "Difference").right(),
                ],
            )?,
        })
    }

    pub(super) fn arrange(&mut self, event: &str, posted: &HashMap<String, String>) -> bool {
        arrange(
            [&mut self.classifications, &mut self.balances],
            event,
            posted,
        )
    }

    /// One choice for each opening account. The answer already given wins,
    /// then the staged source's, then the last reconciled register's.
    pub(super) fn fields(
        context: &Value,
        entered: &Value,
        mut errors: Vec<String>,
        amount: impl Fn(Money) -> String,
        book: &ReviewBook<'_>,
    ) -> Result<Html> {
        let staged = matches!(entered["mode"].as_str(), Some("stage" | "reconcile"));
        let selected = staged
            .then(|| retained(context, &entered["source_reference"]))
            .flatten()
            .or_else(|| entered[FIELD].as_object().cloned())
            .or_else(|| {
                context["decisions"].as_array()?.last()?["review"][FIELD]
                    .as_object()
                    .cloned()
            })
            .unwrap_or_default();
        let mut fields = Html::EMPTY;
        for (index, account) in context["opening_accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let id = account["id"].as_i64().ok_or(Error::Internal)?.to_string();
            let name = account["name"].as_str().unwrap_or("");
            let code = account["code"].as_str().unwrap_or("");
            let balance = account["opening_balance"]
                .as_str()
                .and_then(|text| Money::parse(text, book.units).ok())
                .ok_or(Error::Internal)?;
            let control = match account["account_type"].as_str() {
                Some("asset") => Control::Receivables,
                Some("liability") => Control::Payables,
                _ => return Err(Error::Internal),
            }
            .code();
            fields.push(&render(
                Combobox::new(
                    // The error summary links to the first of them.
                    if index == 0 {
                        format!("conversion-{FIELD}")
                    } else {
                        format!("conversion-opening-account-{id}")
                    },
                    format!("conversion[{FIELD}][{id}]"),
                )
                .label(format!("{name} · {code}"))
                .aria_label(format!("Classify {code}"))
                .options(
                    [control, NOT_A_CONTROL]
                        .map(|value| Choice::new(label(value), value))
                        .to_vec(),
                )
                .value(selected.get(&id).and_then(Value::as_str).unwrap_or(
                    if balance == Money::ZERO {
                        NOT_A_CONTROL
                    } else {
                        ""
                    },
                ))
                .errors(std::mem::take(&mut errors))
                .hint(format!(
                    "{} opening balance {}.",
                    account["account_type"].as_str().unwrap_or("Account"),
                    amount(balance)
                )),
            )?);
        }
        Ok(fields)
    }

    pub(super) fn review(&self, facts: &Value, money: impl Fn(&Value) -> String) -> Result<Html> {
        let mut body = Html::EMPTY;
        if let Some(accounts) = facts["classified_opening_accounts"].as_array() {
            let rows = accounts
                .iter()
                .map(|account| {
                    FlexRow::new(account["account_id"].to_string())
                        .cell(
                            "account",
                            Cell::text(format!(
                                "{} · {}",
                                account["account_name"].as_str().unwrap_or(""),
                                account["account_code"].as_str().unwrap_or("")
                            )),
                        )
                        .cell("opening", Cell::text(money(&account["opening_balance"])))
                        .cell(
                            "classification",
                            Cell::text(label(account["classification"].as_str().unwrap_or(""))),
                        )
                })
                .collect();
            body.push(&self.classifications.render(rows)?);
        }
        if let Some(accounts) = facts["reconciliation"].as_array() {
            let rows = accounts
                .iter()
                .map(|row| {
                    FlexRow::new(row["account_id"].to_string())
                        .cell(
                            "account",
                            Cell::text(row["account_code"].as_str().unwrap_or("")),
                        )
                        .cell("debits", Cell::text(money(&row["gross_debits"])))
                        .cell("credits", Cell::text(money(&row["gross_credits"])))
                        .cell("register", Cell::text(money(&row["register_balance"])))
                        .cell("opening", Cell::text(money(&row["opening_balance"])))
                        .cell("difference", Cell::text(money(&row["difference"])))
                })
                .collect();
            body.push(&self.balances.render(rows)?);
        }
        Ok(body)
    }
}
