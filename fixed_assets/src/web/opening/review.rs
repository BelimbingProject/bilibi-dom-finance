//! Review modal for the opening asset register dialog: renders class totals,
//! account-and-dimension reconciliation, row preview (with dimensions) and source evidence.
use super::*;

pub(super) struct Review {
    pub contract: &'static str,
    pub input: Value,
    pub facts: Value,
}

fn format_dimensions(dims: &Value, untagged_label: &str) -> String {
    let Some(items) = dims.as_array() else {
        return "—".into();
    };
    if items.is_empty() {
        return untagged_label.into();
    }
    items
        .iter()
        .map(|d| {
            let dim = d["dimension_name"]
                .as_str()
                .or_else(|| d["dimension_code"].as_str())
                .unwrap_or("");
            let val = d["value_name"]
                .as_str()
                .or_else(|| d["value_code"].as_str())
                .unwrap_or("");
            let code = d["value_code"].as_str().unwrap_or("");
            if code.is_empty() || code == val {
                format!("{dim}: {val}")
            } else {
                format!("{dim}: {val} ({code})")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

impl Opening {
    pub(super) async fn render_review(
        &mut self,
        db: &mut Db,
        context: &Value,
        review: &Review,
    ) -> Result<Html> {
        let facts = &review.facts;
        let units = facts["minor_units"]
            .as_i64()
            .or_else(|| context["book"]["minor_units"].as_i64())
            .and_then(bilibi_finance_ledger::MinorUnits::new)
            .ok_or(Error::Internal)?;
        let money = |v: &Value| {
            v.as_str()
                .and_then(|s| bilibi_finance_ledger::Money::parse(s, units).ok())
                .map(|m| m.display(units))
                .unwrap_or_default()
        };
        let row_array = facts["rows"].as_array();
        let rows_split = row_array.is_some_and(|list| {
            list.iter()
                .any(|r| r["dimensions"].as_array().is_some_and(|d| !d.is_empty()))
        });
        let mut rows = vec![];
        for r in row_array.into_iter().flatten() {
            let text = |key: &str| r[key].as_str().unwrap_or("");
            let mut row = FlexRow::new(text("source_id"))
                .cell("source", Cell::text(text("source_id")))
                .cell("record", Cell::text(text("description")))
                .cell(
                    "date",
                    Cell::text(bilibi_finance_ledger::dates::display_text(text(
                        "acquisition_date",
                    ))),
                )
                .cell("original", Cell::text(money(&r["cost"])))
                .cell("balance", Cell::text(money(&r["carrying_value"])))
                .cell(
                    "accumulated",
                    Cell::text(money(&r["accumulated_depreciation"])),
                )
                .cell(
                    "remaining",
                    Cell::text(r["remaining_life_months"].to_string()),
                )
                .cell("residual", Cell::text(money(&r["residual_value"])))
                .cell(
                    "service",
                    Cell::text(bilibi_finance_ledger::dates::display_text(text(
                        "in_service_date",
                    ))),
                )
                .cell("cost_account", Cell::text(text("cost_account_id_code")))
                .cell(
                    "accumulated_account",
                    Cell::text(text("accumulated_account_id_code")),
                );
            if rows_split {
                row = row.cell(
                    "dimensions",
                    Cell::text(format_dimensions(&r["dimensions"], "—")),
                );
            }
            rows.push(row);
        }
        let row_columns = if rows_split {
            &self.split_columns
        } else {
            &self.columns
        };
        let mut table = FlexTable::new(
            if rows_split {
                "conversion-rows-split"
            } else {
                "conversion-rows"
            },
            row_columns.flex_columns(),
            rows,
        );
        table.event = "opening_grid";
        table.zoom = row_columns.zoom;
        table.suggestions = row_columns.flex_suggestions();
        table.add_query = &row_columns.add_query;

        let mut body = self
            .pages
            .plans
            .instance(db)
            .await?
            .banner("conversion-instance", "")
            .map_err(|_| Error::Internal)?;
        body.push(&render(Alert{id:"conversion-review-context",body:Html::text(&format!("Conversion date {}. Source {}. {} records. Review every source identifier, date, amount and account mapping before approval.",bilibi_finance_ledger::dates::display_text(facts["conversion_date"].as_str().or_else(||context["opening"]["entry"]["entry_date"].as_str()).unwrap_or("")),facts["source_reference"].as_str().unwrap_or(""),facts["rows"].as_array().map_or_else(||facts["rows"].as_u64().unwrap_or(0) as usize,Vec::len))),..Alert::default()})?);
        if !facts["replaces_batch_id"].is_null() {
            body.push(&render(Alert{id:"conversion-correction-review",kind:StatusKind::Warning,body:Html::text(&format!("Replace register {} as of the conversion date {}. Reason: {}. Prior records and approvals remain available at their original report boundaries.",facts["replaces_batch_id"],bilibi_finance_ledger::dates::display_text(facts["conversion_date"].as_str().unwrap_or("")),facts["reason"].as_str().unwrap_or(""))),..Alert::default()})?);
        }
        if let Some(classes) = facts["class_totals"].as_array() {
            let rows = classes
                .iter()
                .map(|row| {
                    FlexRow::new(format!(
                        "{}-{}-{}",
                        row["category_id"], row["cost_account_id"], row["accumulated_account_id"]
                    ))
                    .cell(
                        "class",
                        Cell::text(row["category_name"].as_str().unwrap_or("")),
                    )
                    .cell(
                        "cost_account",
                        Cell::text(row["cost_account"].as_str().unwrap_or("")),
                    )
                    .cell(
                        "accumulated_account",
                        Cell::text(row["accumulated_account"].as_str().unwrap_or("")),
                    )
                    .cell("cost", Cell::text(money(&row["cost"])))
                    .cell(
                        "accumulated",
                        Cell::text(money(&row["accumulated_depreciation"])),
                    )
                    .cell("carrying", Cell::text(money(&row["carrying_value"])))
                })
                .collect();
            let mut table = FlexTable::new(
                "conversion-classes",
                self.class_columns.flex_columns(),
                rows,
            );
            table.caption = "Source totals by class and account pair";
            table.event = "class_grid";
            table.zoom = self.class_columns.zoom;
            table.suggestions = self.class_columns.flex_suggestions();
            table.add_query = &self.class_columns.add_query;
            body.push(&render(table)?);
        }
        if let Some(reconciliation) = facts["reconciliation"].as_array() {
            let split = reconciliation
                .iter()
                .any(|row| !row["dimensions"].is_null());
            let rows = reconciliation
                .iter()
                .enumerate()
                .map(|(idx, row)| {
                    let mut r = FlexRow::new(format!("{}-{idx}", row["account_id"]))
                        .cell(
                            "account",
                            Cell::text(row["account_code"].as_str().unwrap_or("")),
                        )
                        .cell("register", Cell::text(money(&row["register_balance"])))
                        .cell("opening", Cell::text(money(&row["opening_balance"])))
                        .cell("difference", Cell::text(money(&row["difference"])));
                    if split {
                        r = r.cell(
                            "dimensions",
                            Cell::text(format_dimensions(&row["dimensions"], "No dimension value")),
                        );
                    }
                    r
                })
                .collect();
            let balance_cols = if split {
                &self.balance_split_columns
            } else {
                &self.balance_columns
            };
            let mut balances = FlexTable::new(
                if split {
                    "conversion-balances-split"
                } else {
                    "conversion-balances"
                },
                balance_cols.flex_columns(),
                rows,
            );
            balances.event = "balance_grid";
            balances.caption = "Opening reconciliation; balances are debit-positive";
            balances.zoom = balance_cols.zoom;
            balances.suggestions = balance_cols.flex_suggestions();
            balances.add_query = &balance_cols.add_query;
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
        }
        if let Some(evidence) = facts["source_evidence"].as_object() {
            for (source, facts) in evidence {
                body.push(&self.evidence.render(source, facts, units)?);
            }
        }
        if review.contract != STAGE {
            body.push(&render(Alert{id:"conversion-review-reconciliation",kind:StatusKind::Info,body:Html::text("The complete register reconciles exactly to the approved opening account balances. This import records opening state and retains source evidence; it creates no new ledger entry."),..Alert::default()})?);
        } else {
            body.push(&render(Alert{id:"conversion-stage-review",body:Html::text(&format!("Previewed source batch {} of {}, containing {} rows. Committing this batch retains source evidence. It does not create opening records or approve reconciliation.",facts["part"],facts["part_count"],facts["rows"])),..Alert::default()})?);
        }
        if let Some(convention) = facts["month_convention"].as_str() {
            body.push(&render(Alert {
                id: "conversion-month-convention",
                body: Html::text(convention),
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
        body.push(&render(Alert{id:"conversion-final",kind:StatusKind::Warning,body:Html::text("Source batches and reconciled registers are permanent evidence. A correction retains the prior register and requires dependent activity to be reversed first. The opening journal remains protected against reversal."),..Alert::default()})?);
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
        body.push(&render(Actions { buttons })?);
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
