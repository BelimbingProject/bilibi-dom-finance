//! Customer detail tables (invoices/credit notes and receipts) with dual
//! transaction + functional currency formatting.
use super::Customer;
use crate::web::{format as f, fx, render, INVOICES, RECEIPTS};
use bilibi_database::Result;
use bilibi_ui::{Card, Cell, FlexRow, Html, SectionHeading};

impl Customer {
    pub(super) fn document_and_receipt_cards(&self) -> Result<[Html; 2]> {
        let mut invoice_rows = Vec::new();
        for d in &self.documents {
            let mut row = FlexRow::new(d.id.to_string());
            row.dom_id = Some(format!("receivables-customer-invoice-{}", d.id));
            let outstanding_cell = match d.outstanding {
                Some(out) => fx::dual_money_cell(
                    out,
                    &d.currency_code,
                    d.currency_minor_units,
                    d.functional_outstanding,
                    &self.figures,
                )?,
                None => f::tabular("—")?,
            };
            invoice_rows.push(
                row.slot(
                    "number",
                    f::link(
                        &format!("{INVOICES}/{}", d.id),
                        &crate::web::documents::reference(d),
                    )?,
                )
                .cell("kind", Cell::text(f::kind_label(&d.kind)))
                .cell(
                    "issue_date",
                    Cell::text(bilibi_finance_ledger::dates::display_text(f::optional(
                        &d.issue_date,
                    ))),
                )
                .cell(
                    "due_date",
                    Cell::text(bilibi_finance_ledger::dates::display_text(f::optional(
                        &d.due_date,
                    ))),
                )
                .slot(
                    "total",
                    fx::dual_money_cell(
                        d.total,
                        &d.currency_code,
                        d.currency_minor_units,
                        d.exchange_rate.map(|_| d.functional_total),
                        &self.figures,
                    )?,
                )
                .slot("outstanding", outstanding_cell)
                .slot("status", f::status_badge(&d.status)?),
            );
        }
        let mut receipt_rows = Vec::new();
        for p in &self.payments {
            let mut row = FlexRow::new(p.id.to_string());
            row.dom_id = Some(format!("receivables-customer-receipt-{}", p.id));
            receipt_rows.push(
                row.slot(
                    "number",
                    f::link(&format!("{RECEIPTS}/{}", p.id), &p.payment_reference)?,
                )
                .cell(
                    "payment_date",
                    Cell::text(bilibi_finance_ledger::dates::display_text(&p.payment_date)),
                )
                .slot(
                    "amount",
                    fx::dual_money_cell(
                        p.amount,
                        &p.currency_code,
                        p.currency_minor_units,
                        Some(p.functional_amount),
                        &self.figures,
                    )?,
                )
                .slot("status", crate::web::payments::status_badge(p)?),
            );
        }
        let inv_card = render(Card {
            id: "receivables-customer-invoices",
            role: "region",
            class: "mt-4",
            inner_class: "p-0",
            body: {
                let mut b = render(SectionHeading {
                    title: "Invoices and credit notes",
                    class: "p-5 pb-0",
                    ..SectionHeading::default()
                })?;
                b.push(&f::table_phone(
                    &self.invoices,
                    "invoices_grid",
                    "Invoices and credit notes",
                    invoice_rows,
                    "Nothing has been invoiced to this customer yet.",
                    &["number", "total", "outstanding", "status"],
                )?);
                b
            },
            ..Card::default()
        })?;
        let rec_card = render(Card {
            id: "receivables-customer-receipts",
            role: "region",
            class: "mt-4",
            inner_class: "p-0",
            body: {
                let mut b = render(SectionHeading {
                    title: "Receipts",
                    class: "p-5 pb-0",
                    ..SectionHeading::default()
                })?;
                b.push(&f::table(
                    &self.receipts,
                    "receipts_grid",
                    "Receipts",
                    receipt_rows,
                    "No receipts have been recorded for this customer.",
                )?);
                b
            },
            ..Card::default()
        })?;
        Ok([inv_card, rec_card])
    }
}
