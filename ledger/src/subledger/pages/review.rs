//! The review of an opening import: what the source holds, how it ties out to
//! the opening entry, and what approving it records.
use super::{alert, dialog_actions, opening::Review, render, OpeningDialog, OpeningRows};
use crate::{dates, MinorUnits, Money};
use bilibi_database::{Error, Result};
use bilibi_ui::{
    Button, ButtonVariant, Cell, Fact, Facts, FlexRow, Html, Modal, ModalWidth, StatusKind,
};
use serde_json::Value;

/// The book an opening register is reconciled in.
pub struct ReviewBook<'a> {
    pub currency: &'a str,
    pub units: MinorUnits,
}

impl<'a> ReviewBook<'a> {
    /// The book of a review, or of the opening context while there is none.
    pub(super) fn read(facts: &'a Value, context: &'a Value) -> Result<Self> {
        let book = &context["book"];
        Ok(Self {
            currency: facts["currency_code"]
                .as_str()
                .or_else(|| book["currency_code"].as_str())
                .unwrap_or(""),
            units: facts["minor_units"]
                .as_i64()
                .or_else(|| book["minor_units"].as_i64())
                .and_then(MinorUnits::new)
                .ok_or(Error::Internal)?,
        })
    }
}

/// The cells every open item shows, whether it is an invoice, a bill or a
/// credit. The module adds the amounts and the currency.
pub fn open_item(item: &Value, kind: &str, party: &str) -> FlexRow {
    let text = |key: &str| item[key].as_str().unwrap_or("");
    FlexRow::new(text("source_id"))
        .cell("source", Cell::text(text("source_id")))
        .cell(
            "type",
            Cell::text(format!("{kind} · {}", text("source_kind"))),
        )
        .cell("system", Cell::text(text("source_system")))
        .cell("tax", Cell::text(item["source_tax_facts"].to_string()))
        .cell(
            "record",
            Cell::text(format!("{party} · {}", text("document_reference"))),
        )
        .cell(
            "date",
            Cell::text(dates::display_text(text("document_date"))),
        )
        .cell("due", Cell::text(dates::display_text(text("due_date"))))
        .cell("account", Cell::text(text("account_code")))
}

impl<R: OpeningRows> OpeningDialog<R> {
    pub(super) fn review_modal(&mut self, context: &Value, review: &Review) -> Result<Html> {
        let facts = &review.facts;
        let staging = review.contract == R::PAGE.stage;
        let book = ReviewBook::read(facts, context)?;
        let money = |value: &Value| {
            value
                .as_str()
                .and_then(|text| Money::parse(text, book.units).ok())
                .map(|amount| R::amount(&book, amount))
                .unwrap_or_default()
        };
        let mut body = alert(
            "conversion-review-context",
            StatusKind::Info,
            &format!(
                "Conversion date {}. Source {}. {} records. Review every source identifier, {} before approval.",
                dates::display_text(
                    facts["conversion_date"]
                        .as_str()
                        .or_else(|| context["opening"]["entry"]["entry_date"].as_str())
                        .unwrap_or("")
                ),
                facts["source_reference"].as_str().unwrap_or(""),
                facts["rows"].as_array().map_or_else(
                    || facts["rows"].as_u64().unwrap_or(0) as usize,
                    Vec::len
                ),
                R::PAGE.check,
            ),
        )?;
        if !facts["replaces_batch_id"].is_null() {
            body.push(&alert(
                "conversion-correction-review",
                StatusKind::Warning,
                &format!(
                    "Replace register {} as of the conversion date {}. Reason: {}. Prior records and approvals remain available at their original report boundaries.",
                    facts["replaces_batch_id"],
                    dates::display_text(facts["conversion_date"].as_str().unwrap_or("")),
                    facts["reason"].as_str().unwrap_or("")
                ),
            )?);
        }
        body.push(&match &self.controls {
            Some(controls) => controls.review(facts, money)?,
            None => self.rows.totals(&book, facts)?,
        });
        if !facts["reconciliation"].is_array() && !facts["total"].is_null() {
            body.push(&render(Facts {
                id: "conversion-totals",
                items: [
                    ("Register outstanding", "total"),
                    ("Opening control balance", "opening_balance"),
                    ("Difference", "difference"),
                ]
                .map(|(title, key)| Fact {
                    title,
                    value: Html::text(&money(&facts[key])),
                    ..Fact::default()
                })
                .into(),
            })?);
        }
        if !staging {
            let rows = facts["rows"].as_array().map_or(&[][..], Vec::as_slice);
            body.push(&self.rows.rows(&book, rows)?);
        }
        body.push(&self.rows.evidence(&book, facts)?);
        body.push(&if staging {
            alert(
                "conversion-stage-review",
                StatusKind::Info,
                &format!(
                    "Previewed source batch {} of {}, containing {} rows. Committing this batch retains source evidence. It does not create opening records or approve reconciliation.",
                    facts["part"], facts["part_count"], facts["rows"]
                ),
            )?
        } else {
            alert(
                "conversion-review-reconciliation",
                StatusKind::Info,
                R::PAGE.agrees,
            )?
        });
        for (id, key) in [
            ("conversion-month-convention", "month_convention"),
            ("conversion-depreciation", "depreciation"),
        ] {
            if let Some(policy) = facts[key].as_str() {
                body.push(&alert(id, StatusKind::Info, policy)?);
            }
        }
        body.push(&alert(
            "conversion-final",
            StatusKind::Warning,
            R::PAGE.permanent,
        )?);
        let (title, description, verb) = if staging {
            (
                "Review source batch",
                "Commit this source batch for later reconciliation.",
                "Commit source batch",
            )
        } else {
            (
                "Review opening import",
                "Approve the reconciled opening register for the current company.",
                "Approve reconciliation",
            )
        };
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
            body: Html::text(verb),
            variant: ButtonVariant::Primary,
            working: "Importing…",
            ..Button::default()
        })?);
        body.push(&dialog_actions(buttons)?);
        render(Modal {
            id: "conversion-review-modal",
            title,
            description,
            cancel_event: "cancel_opening",
            width: ModalWidth::Wide,
            body,
            ..Modal::default()
        })
    }
}
