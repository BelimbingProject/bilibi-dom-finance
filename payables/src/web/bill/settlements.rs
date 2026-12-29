//! Payments and contra settlements history card on a posted bill.
use super::{
    super::{format as f, render, PAYABLE_CONTRA_URL_PREFIX, PAYMENTS},
    Bill,
};
use crate::Document;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::MinorUnits;
use bilibi_ui::{BadgeKind, Card, Cell, FlexRow, FlexTable, Html, SectionHeading};

impl Bill {
    pub(super) fn settlements_card(
        &self,
        d: &Document,
        units: Option<MinorUnits>,
        book_units: Option<MinorUnits>,
    ) -> Result<Option<Html>> {
        if d.document_type != "bill" || d.status != "posted" {
            return Ok(None);
        }
        let mut rows = Vec::new();
        for p in &self.payments {
            let pid = p["id"].as_i64().ok_or(Error::Invalid)?;
            let request_id = p["request_id"].as_i64().ok_or(Error::Invalid)?;
            let pnum = p["payment_number"].as_i64().ok_or(Error::Invalid)?;
            let pdate = p["payment_date"].as_str().unwrap_or("");
            let reversed = !p["reversed_by_payment_id"].is_null();
            let allocated = p["allocations"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|a| a["document_id"].as_i64() == Some(d.id))
                .filter_map(|a| {
                    a["amount"]
                        .as_str()
                        .and_then(|s| s.parse::<rust_decimal::Decimal>().ok())
                })
                .sum::<rust_decimal::Decimal>();
            let shown = if d.currency_code != d.book_currency_code {
                format!(
                    "{} {}",
                    bilibi_finance_ledger::Money::display_decimal(allocated, units),
                    d.currency_code
                )
            } else {
                bilibi_finance_ledger::Money::display_decimal(allocated, units)
            };
            let badge = if reversed {
                f::badge("Reversed", BadgeKind::Warning, false)?
            } else {
                f::badge("Posted", BadgeKind::Success, false)?
            };
            let mut row = FlexRow::new(format!("p{pid}"));
            row.dom_id = Some(format!("payables-bill-payment-{pid}"));
            rows.push(
                row.slot(
                    "document",
                    render(bilibi_ui::ActionLink {
                        href: &format!("{PAYMENTS}/{request_id}"),
                        body: Html::text(&format!("PAY #{pnum}")),
                        ..bilibi_ui::ActionLink::default()
                    })?,
                )
                .cell(
                    "date",
                    Cell::text(bilibi_finance_ledger::dates::display_text(pdate)),
                )
                .cell("amount", Cell::text(shown))
                .slot("status", badge),
            );
        }
        for a in &self.applied {
            let shown = super::super::fx::format_amount_pair(
                a.amount,
                units,
                &d.currency_code,
                a.functional_settled_amount,
                book_units,
                &d.book_currency_code,
                true,
            );
            let (label, kind) = if a.reversed {
                ("Reversed", BadgeKind::Warning)
            } else {
                ("Applied", BadgeKind::Success)
            };
            rows.push(
                FlexRow::new(format!("advance-{}", a.id))
                    .slot(
                        "document",
                        render(bilibi_ui::ActionLink {
                            href: &format!("{}/{}", crate::web::ADVANCES, a.prepayment_id),
                            body: Html::text(&format!("Advance #{}", a.prepayment_number)),
                            ..Default::default()
                        })?,
                    )
                    .cell(
                        "date",
                        Cell::text(bilibi_finance_ledger::dates::display_text(
                            &a.allocation_date,
                        )),
                    )
                    .cell("amount", Cell::text(shown))
                    .slot("status", f::badge(label, kind, false)?),
            );
        }
        for cs in &d.contra_settlements {
            let cs_u = MinorUnits::new(i64::from(cs.currency_minor_units)).or(units);
            let shown = super::super::fx::format_amount_pair(
                cs.amount,
                cs_u,
                &cs.currency_code,
                cs.functional_settled_amount,
                book_units,
                &cs.book_currency_code,
                true,
            );
            let badge = if cs.reversed {
                f::badge("Reversed", BadgeKind::Warning, false)?
            } else {
                f::badge("Posted", BadgeKind::Success, false)?
            };
            let mut row = FlexRow::new(format!("cs{}", cs.id));
            row.dom_id = Some(format!("payables-bill-contra-{}", cs.id));
            rows.push(
                row.slot(
                    "document",
                    render(bilibi_ui::ActionLink {
                        href: &format!("{PAYABLE_CONTRA_URL_PREFIX}/{}", cs.contra_id),
                        body: Html::text(&cs.contra_reference),
                        ..bilibi_ui::ActionLink::default()
                    })?,
                )
                .cell(
                    "date",
                    Cell::text(bilibi_finance_ledger::dates::display_text(&cs.contra_date)),
                )
                .cell("amount", Cell::text(shown))
                .slot("status", badge),
            );
        }
        let mut b = render(SectionHeading {
            id: "payables-bill-settlements-heading",
            title: "Payments",
            class: "p-5 pb-0",
            ..SectionHeading::default()
        })?;
        let mut tbl = FlexTable::new(
            &self.settlements_cols.id,
            self.settlements_cols.flex_columns(),
            rows,
        );
        tbl.event = "bill_settlements_grid";
        tbl.caption = "Payments";
        tbl.framed = false;
        tbl.zoom = self.settlements_cols.zoom;
        tbl.suggestions = self.settlements_cols.flex_suggestions();
        tbl.empty = Some(bilibi_ui::TableEmpty::Content(Html::text(
            "No payments yet.",
        )));
        b.push(&render(tbl)?);
        Ok(Some(render(Card {
            id: "payables-bill-settlements",
            role: "region",
            labelledby: "payables-bill-settlements-heading",
            inner_class: "p-0",
            body: b,
            ..Card::default()
        })?))
    }
}
