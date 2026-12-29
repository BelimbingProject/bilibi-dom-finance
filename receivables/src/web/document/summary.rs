//! Right-hand Summary card and applied receipts/credits card on Document detail.
use super::Document;
use crate::web::{account_html, documents::reference, format as f, fx, render, INVOICES, RECEIPTS};
use bilibi_database::Result;
use bilibi_datetime::DisplayContext;
use bilibi_finance_ledger::{EntryLink, Owed, People};
use bilibi_ui::{Button, Card, Cell, Facts, FlexRow, Html, SectionHeading};
use serde_json::Value;

impl Document {
    /// Where the document stands: status, what is still owed, its journal and
    /// who issued it.
    pub(super) fn summary_card(
        &self,
        d: &crate::Document,
        status: Html,
        owed: Option<Owed>,
        display: &DisplayContext,
        people: &People,
    ) -> Result<Html> {
        let mut items = vec![f::fact_html("Status", status)];
        if let Some(pins) = self.balance_pins.as_object() {
            items.push(f::fact(
                "Balance as of",
                &bilibi_finance_ledger::dates::display_text(
                    pins.get("as_of").and_then(Value::as_str).unwrap_or(""),
                ),
            ));
        }
        let issued = d.status == "issued";
        if issued && matches!(d.kind.as_str(), "invoice" | "opening_credit") {
            let mut due = match d.outstanding {
                Some(out) => fx::dual_fact_text(
                    out,
                    &d.currency_code,
                    d.currency_minor_units,
                    d.functional_outstanding,
                    &self.figures,
                ),
                None => "—".into(),
            };
            if let Some(late) = owed.and_then(|o| o.overdue_by()) {
                due = format!("{due} · {late}");
            }
            items.push(f::fact(
                if d.kind == "opening_credit" {
                    "Available credit"
                } else {
                    "Amount due"
                },
                &due,
            ));
        }
        items.push(f::fact(
            "Total",
            &fx::dual_fact_text(
                d.total,
                &d.currency_code,
                d.currency_minor_units,
                d.exchange_rate.map(|_| d.functional_total),
                &self.figures,
            ),
        ));
        if fx::is_foreign_code(&d.currency_code, &self.figures.currency) {
            if let Some(rate) = d.exchange_rate {
                items.push(f::fact(
                    "Exchange rate",
                    &fx::format_rate(
                        &d.currency_code,
                        &self.figures.currency,
                        rate,
                        d.rate_type.as_deref(),
                    ),
                ));
            }
        }
        if issued && d.kind == "credit_note" {
            if let Some((lbl, val)) =
                fx::fx_gain_loss_label_value(d.realized_fx_gain_loss, &self.figures)
            {
                items.push(f::fact(lbl, &val));
            }
        }
        match d.status.as_str() {
            "issued" => {
                items.push(f::fact_html(
                    "Journal",
                    EntryLink::html(d.ledger_entry_id, d.ledger_entry_number)?,
                ));
                if let Some(id) = d.receivable_account_id {
                    items.push(f::fact_html(
                        "Receivable account",
                        account_html(&self.accounts, id)?,
                    ));
                }
                if let Some(einvoice) = self.einvoice(d)? {
                    items.push(f::fact_html("E-invoice", einvoice));
                }
                items.push(f::fact_html(
                    "Issued",
                    actor_at(
                        display,
                        people,
                        d.issued_by_user_id,
                        d.issued_by_impersonator_id,
                        d.issued_at.as_deref(),
                        "receivables-invoice-issued-at",
                    )?,
                ));
            }
            "discarded" => items.push(f::fact_html(
                "Discarded",
                actor_at(
                    display,
                    people,
                    d.discarded_by_user_id,
                    None,
                    d.discarded_at.as_deref(),
                    "receivables-invoice-discarded-at",
                )?,
            )),
            _ => items.push(f::fact(
                "Posting",
                "Draft: no ref no and no posting until issued.",
            )),
        }
        let mut b = render(SectionHeading {
            id: "receivables-invoice-summary-heading",
            title: "Summary",
            ..SectionHeading::default()
        })?;
        b.push(&render(Facts {
            id: "receivables-invoice-summary",
            items,
        })?);
        render(Card {
            id: "receivables-invoice-summary-card",
            role: "region",
            labelledby: "receivables-invoice-summary-heading",
            body: b,
            ..Card::default()
        })
    }

    /// Where the e-invoice stands, as a link to it, or the button that
    /// submits one while there is none; nothing when this person can do
    /// neither.
    fn einvoice(&self, d: &crate::Document) -> Result<Option<Html>> {
        let start = d
            .fiscal
            .start
            .as_ref()
            .filter(|_| !self.balance_pins.is_object());
        let mut html = match &d.fiscal.document {
            Some(document) => document.badge(),
            None if start.is_some() => Html::text("No e-invoice"),
            None => return Ok(None),
        };
        if let Some(start) = start {
            html.push(&Html::text(" "));
            html.push(&render(Button {
                id: "receivables-invoice-einvoice",
                href: start,
                body: Html::text("Submit e-invoice"),
                ..Button::default()
            })?);
        }
        Ok(Some(html))
    }

    /// What has been received or credited against an issued invoice.
    pub(super) fn applied_card(&mut self, d: &crate::Document) -> Result<Option<Html>> {
        if d.status != "issued" || d.kind != "invoice" {
            return Ok(None);
        }
        let doc_figures = f::Figures::for_currency(&d.currency_code, d.currency_minor_units);
        let is_foreign = fx::is_foreign_code(&d.currency_code, &self.figures.currency);
        let mut applied = Vec::new();
        for p in &self.receipts {
            let allocated = p
                .allocations
                .iter()
                .filter(|a| a.document_id == d.id)
                .map(|a| a.settled_amount.amount())
                .sum::<rust_decimal::Decimal>();
            let discount = p
                .allocations
                .iter()
                .filter(|a| a.document_id == d.id)
                .map(|a| a.discount_amount.amount())
                .sum::<rust_decimal::Decimal>();
            let currency_suffix = if is_foreign {
                format!(" {}", d.currency_code)
            } else {
                String::new()
            };
            let shown_amount = if discount > rust_decimal::Decimal::ZERO {
                format!(
                    "{}{currency_suffix} ({}{currency_suffix} discount)",
                    doc_figures.decimal(allocated),
                    doc_figures.decimal(discount)
                )
            } else {
                format!("{}{currency_suffix}", doc_figures.decimal(allocated))
            };
            let mut row = FlexRow::new(format!("p{}", p.id));
            row.dom_id = Some(format!("receivables-invoice-receipt-{}", p.id));
            applied.push(
                row.slot(
                    "document",
                    f::link(&format!("{RECEIPTS}/{}", p.id), &p.payment_reference)?,
                )
                .cell(
                    "date",
                    Cell::text(bilibi_finance_ledger::dates::display_text(&p.payment_date)),
                )
                .slot("amount", f::tabular(&shown_amount)?)
                .slot("status", crate::web::payments::status_badge(p)?),
            );
        }
        for c in &self.credits {
            let mut row = FlexRow::new(format!("c{}", c.id));
            row.dom_id = Some(format!("receivables-invoice-credit-{}", c.id));
            applied.push(
                row.slot(
                    "document",
                    f::link(&format!("{INVOICES}/{}", c.id), &reference(c))?,
                )
                .cell(
                    "date",
                    Cell::text(bilibi_finance_ledger::dates::display_text(f::optional(
                        &c.issue_date,
                    ))),
                )
                .slot(
                    "amount",
                    fx::dual_money_cell(
                        c.total,
                        &c.currency_code,
                        c.currency_minor_units,
                        Some(c.functional_settled_amount.unwrap_or(c.functional_total)),
                        &self.figures,
                    )?,
                )
                .slot("status", f::status_badge(&c.status)?),
            );
        }
        for a in &self.applied {
            let (label, kind) = if a.reversed {
                ("Reversed", bilibi_ui::BadgeKind::Warning)
            } else {
                ("Applied", bilibi_ui::BadgeKind::Success)
            };
            applied.push(
                FlexRow::new(format!("deposit-{}", a.id))
                    .slot(
                        "document",
                        f::link(
                            &format!("{}/{}", crate::web::DEPOSITS, a.prepayment_id),
                            &format!("Deposit {}", a.prepayment_reference),
                        )?,
                    )
                    .cell(
                        "date",
                        Cell::text(bilibi_finance_ledger::dates::display_text(
                            &a.allocation_date,
                        )),
                    )
                    .slot(
                        "amount",
                        fx::dual_money_cell(
                            a.amount,
                            &d.currency_code,
                            d.currency_minor_units,
                            Some(a.functional_settled_amount),
                            &self.figures,
                        )?,
                    )
                    .slot("status", bilibi_ui::status_badge(kind, label)),
            );
        }
        for cs in &d.contra_settlements {
            let mut row = FlexRow::new(format!("cs{}", cs.id));
            row.dom_id = Some(format!("receivables-invoice-contra-{}", cs.id));
            let badge = if cs.reversed {
                render(bilibi_ui::Badge::status(
                    bilibi_ui::BadgeKind::Warning,
                    "Reversed",
                ))?
            } else {
                render(bilibi_ui::Badge::status(
                    bilibi_ui::BadgeKind::Success,
                    "Posted",
                ))?
            };
            applied.push(
                row.slot(
                    "document",
                    f::link(
                        &format!("/finance/ledger/contras/{}", cs.contra_id),
                        &cs.contra_reference,
                    )?,
                )
                .cell(
                    "date",
                    Cell::text(bilibi_finance_ledger::dates::display_text(&cs.contra_date)),
                )
                .slot(
                    "amount",
                    fx::dual_money_cell(
                        cs.amount,
                        &cs.currency_code,
                        cs.currency_minor_units,
                        Some(cs.functional_settled_amount),
                        &self.figures,
                    )?,
                )
                .slot("status", badge),
            );
        }
        let mut b = render(SectionHeading {
            id: "receivables-invoice-applied-heading",
            title: "Receipts and credits",
            class: "p-5 pb-0",
            ..SectionHeading::default()
        })?;
        b.push(&f::table(
            &self.applied_cols,
            "applied_grid",
            "Receipts and credits",
            applied,
            "Nothing received or credited yet.",
        )?);
        Ok(Some(render(Card {
            id: "receivables-invoice-applied",
            role: "region",
            labelledby: "receivables-invoice-applied-heading",
            inner_class: "p-0",
            body: b,
            ..Card::default()
        })?))
    }
}

/// Who did it and when: "Ana Lim · 6 Nov 2026, 09:13".
pub(super) fn actor_at(
    display: &DisplayContext,
    people: &People,
    user: Option<i64>,
    impersonator: Option<i64>,
    at: Option<&str>,
    element: &str,
) -> Result<Html> {
    let mut value = Html::text(&people.who(user, impersonator));
    if let Some(at) = at {
        value.push(&Html::text(" · "));
        value.push(&f::time(display, element, at)?);
    }
    Ok(value)
}
