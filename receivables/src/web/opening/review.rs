//! Opening AR import preview/review modal and classification helpers.
use super::{render, Opening, Review, STAGE};
use crate::web::{format as f, fx};
use bilibi_database::{Db, Error, Result};
use bilibi_finance_ledger::{MinorUnits, Money};
use bilibi_ui::{
    Alert, Button, ButtonVariant, Cell, FlexRow, FlexTable, Html, Modal, ModalWidth, StatusKind,
};
use serde_json::{json, Value};

pub(super) fn posted_classifications(payload: &Value) -> Value {
    let prefix = "conversion[opening_account_classifications][";
    let mut values = serde_json::Map::new();
    if let Some(object) = payload.as_object() {
        for (key, value) in object {
            if let Some(id) = key
                .strip_prefix(prefix)
                .and_then(|key| key.strip_suffix(']'))
            {
                if let Some(classification) = value.as_str() {
                    values.insert(id.to_owned(), json!(classification));
                }
            }
        }
    }
    Value::Object(values)
}

pub(super) fn operation_classifications(value: &Value) -> Value {
    Value::Array(
        value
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

pub(super) fn classification_label(value: &str) -> &str {
    match value {
        "receivables_control" => "Receivables control",
        "payables_control" => "Payables control",
        "not_a_control" => "Not a control",
        _ => "",
    }
}

pub(super) fn retained_classifications(
    context: &Value,
    source_reference: &str,
) -> Option<serde_json::Map<String, Value>> {
    let source_reference = source_reference.trim();
    if source_reference.is_empty() {
        return None;
    }
    context["stage_sources"]
        .as_array()?
        .iter()
        .find(|source| source["source_reference"].as_str() == Some(source_reference))?
        ["opening_account_classifications"]
        .as_object()
        .cloned()
}

impl Opening {
    pub(super) async fn review_modal(
        &self,
        db: &mut Db,
        context: &Value,
        review: &Review,
    ) -> Result<Html> {
        let facts = &review.facts;
        let book_currency = facts["currency_code"]
            .as_str()
            .or_else(|| context["book"]["currency_code"].as_str())
            .unwrap_or("");
        let units = facts["minor_units"]
            .as_i64()
            .or_else(|| context["book"]["minor_units"].as_i64())
            .and_then(MinorUnits::new)
            .ok_or(Error::Internal)?;
        let money = |v: &Value| {
            v.as_str()
                .and_then(|s| Money::parse(s, units).ok())
                .map(|m| m.display(units))
                .unwrap_or_default()
        };
        let mut rows = vec![];
        for r in facts["rows"].as_array().into_iter().flatten() {
            let text = |key: &str| r[key].as_str().unwrap_or("");
            let row_cur = text("currency_code");
            let row_units = r["currency_minor_units"]
                .as_i64()
                .and_then(MinorUnits::new)
                .ok_or(Error::Internal)?;
            let row_money = |v: &Value| {
                v.as_str()
                    .and_then(|s| Money::parse(s, row_units).ok())
                    .map(|m| {
                        if fx::is_foreign_code(row_cur, book_currency) {
                            format!("{} {row_cur}", m.display(row_units))
                        } else {
                            m.display(row_units)
                        }
                    })
                    .unwrap_or_default()
            };
            let rate_text = if fx::is_foreign_code(row_cur, book_currency) {
                text("exchange_rate").to_owned()
            } else {
                "1".to_owned()
            };
            let func_text = if !r["functional_outstanding"].is_null() {
                money(&r["functional_outstanding"])
            } else {
                money(&r["outstanding"])
            };
            rows.push(
                FlexRow::new(text("source_id"))
                    .cell("source", Cell::text(text("source_id")))
                    .cell(
                        "type",
                        Cell::text(format!(
                            "{} · {}",
                            f::opening_item_kind_label(text("item_kind")),
                            text("source_kind")
                        )),
                    )
                    .cell("system", Cell::text(text("source_system")))
                    .cell("currency", Cell::text(row_cur))
                    .cell("tax", Cell::text(r["source_tax_facts"].to_string()))
                    .cell(
                        "record",
                        Cell::text(format!(
                            "{} · {}",
                            text("customer_name"),
                            text("document_reference")
                        )),
                    )
                    .cell(
                        "date",
                        Cell::text(bilibi_finance_ledger::dates::display_text(text(
                            "document_date",
                        ))),
                    )
                    .cell("original", Cell::text(row_money(&r["original_total"])))
                    .cell("balance", Cell::text(row_money(&r["outstanding"])))
                    .cell("rate", Cell::text(rate_text))
                    .cell("functional", Cell::text(func_text))
                    .cell(
                        "due",
                        Cell::text(bilibi_finance_ledger::dates::display_text(text("due_date"))),
                    )
                    .cell("account", Cell::text(text("account_code"))),
            );
        }
        let mut table = FlexTable::new("conversion-rows", self.columns.flex_columns(), rows);
        table.event = "opening_grid";
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.add_query = &self.columns.add_query;
        let mut body = self
            .pages
            .plans
            .instance(db)
            .await?
            .banner("conversion-instance", "")
            .map_err(|_| Error::Internal)?;
        body.push(&render(Alert {
            id: "conversion-review-context",
            body: Html::text(&format!(
                "Conversion date {}. Source {}. {} records. Review every source identifier, date, currency, exchange rate, amount and account mapping before approval.",
                bilibi_finance_ledger::dates::display_text(
                    facts["conversion_date"]
                        .as_str()
                        .or_else(|| context["opening"]["entry"]["entry_date"].as_str())
                        .unwrap_or("")
                ),
                facts["source_reference"].as_str().unwrap_or(""),
                facts["rows"]
                    .as_array()
                    .map_or_else(|| facts["rows"].as_u64().unwrap_or(0) as usize, Vec::len)
            )),
            ..Alert::default()
        })?);
        if !facts["replaces_batch_id"].is_null() {
            body.push(&render(Alert {
                id: "conversion-correction-review",
                kind: StatusKind::Warning,
                body: Html::text(&format!(
                    "Replace register {} as of the conversion date {}. Reason: {}. Prior records and approvals remain available at their original report boundaries.",
                    facts["replaces_batch_id"],
                    bilibi_finance_ledger::dates::display_text(
                        facts["conversion_date"].as_str().unwrap_or("")
                    ),
                    facts["reason"].as_str().unwrap_or("")
                )),
                ..Alert::default()
            })?);
        }
        if let Some(classifications) = facts["classified_opening_accounts"].as_array() {
            let rows = classifications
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
                            Cell::text(classification_label(
                                account["classification"].as_str().unwrap_or(""),
                            )),
                        )
                })
                .collect();
            let mut classifications = FlexTable::new(
                "conversion-classifications",
                self.classification_columns.flex_columns(),
                rows,
            );
            classifications.event = "classification_grid";
            classifications.caption = "Opening account classifications";
            classifications.zoom = self.classification_columns.zoom;
            classifications.suggestions = self.classification_columns.flex_suggestions();
            classifications.add_query = &self.classification_columns.add_query;
            body.push(&render(classifications)?);
        }
        if let Some(reconciliation) = facts["reconciliation"].as_array() {
            let rows = reconciliation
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
            let mut balances = FlexTable::new(
                "conversion-balances",
                self.balance_columns.flex_columns(),
                rows,
            );
            balances.event = "balance_grid";
            balances.caption = "Opening reconciliation; balances are debit-positive";
            balances.zoom = self.balance_columns.zoom;
            balances.suggestions = self.balance_columns.flex_suggestions();
            balances.add_query = &self.balance_columns.add_query;
            body.push(&render(balances)?);
        } else if !facts["total"].is_null() {
            body.push(&render(bilibi_ui::Facts {
                id: "conversion-totals",
                items: vec![
                    bilibi_ui::Fact {
                        title: "Register outstanding",
                        value: Html::text(&money(&facts["total"])),
                        ..Default::default()
                    },
                    bilibi_ui::Fact {
                        title: "Opening control balance",
                        value: Html::text(&money(&facts["opening_balance"])),
                        ..Default::default()
                    },
                    bilibi_ui::Fact {
                        title: "Difference",
                        value: Html::text(&money(&facts["difference"])),
                        ..Default::default()
                    },
                ],
            })?);
        }
        if review.contract != STAGE {
            body.push(&render(table)?);
            body.push(&render(Alert {
                id: "conversion-review-reconciliation",
                kind: StatusKind::Info,
                body: Html::text(
                    "The complete register reconciles in book currency to the approved opening account balances. This import records opening state and retains source evidence; it creates no new ledger entry.",
                ),
                ..Alert::default()
            })?);
        } else {
            body.push(&render(Alert {
                id: "conversion-stage-review",
                body: Html::text(&format!(
                    "Previewed source batch {} of {}, containing {} rows. Committing this batch retains source evidence. It does not create opening records or approve reconciliation.",
                    facts["part"], facts["part_count"], facts["rows"]
                )),
                ..Alert::default()
            })?);
        }
        if let Some(policy) = facts["depreciation"].as_str() {
            body.push(&render(Alert {
                id: "conversion-depreciation",
                body: Html::text(policy),
                ..Alert::default()
            })?);
        }
        body.push(&render(Alert {
            id: "conversion-final",
            kind: StatusKind::Warning,
            body: Html::text(
                "Source batches and reconciled registers are permanent evidence. A correction retains the prior register and requires dependent activity to be reversed first. The opening journal remains protected against reversal.",
            ),
            ..Alert::default()
        })?);
        let mut buttons = render(Button {
            button_type: "button",
            event: "cancel_opening",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        buttons.push(&render(Button {
            id: "conversion-import",
            button_type: "button",
            event: "import_opening",
            body: Html::text(if review.contract == STAGE {
                "Commit source batch"
            } else {
                "Approve reconciliation"
            }),
            variant: ButtonVariant::Primary,
            working: "Importing…",
            ..Button::default()
        })?);
        body.push(&f::actions(buttons)?);
        render(Modal {
            id: "conversion-review-modal",
            title: if review.contract == STAGE {
                "Review source batch"
            } else {
                "Review opening import"
            },
            description: if review.contract == STAGE {
                "Commit this source batch for later reconciliation."
            } else {
                "Approve the reconciled opening register for the current company."
            },
            cancel_event: "cancel_opening",
            width: ModalWidth::Wide,
            body,
            ..Modal::default()
        })
    }
}
