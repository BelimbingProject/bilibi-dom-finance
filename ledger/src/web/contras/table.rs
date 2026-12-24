//! Table rows, card, and links for the Contra settlements list page.
use super::{
    super::{figure, render, EntryLink},
    Contras, INDEX, SIZES,
};
use crate::{dates, Contra, MinorUnits};
use askama::Template;
use bilibi_database::Result;
use bilibi_ui::{
    Badge, BadgeKind, Card, Cell, EmptyState, FlexRow, FlexTable, Html, PageCounts, Pagination,
    TableEmpty,
};

impl Contras {
    pub(super) fn list_card(&mut self, page_items: &[&Contra], total: u64) -> Result<Html> {
        self.columns.load(page_items, |c| c.id.to_string());
        let mut rows = Vec::with_capacity(page_items.len());
        for c in page_items {
            let u = MinorUnits::new(i64::from(c.currency_minor_units));
            let status = if c.reversal.is_some() {
                Badge::status(BadgeKind::Warning, "Reversed")
            } else {
                Badge::status(BadgeKind::Success, "Posted")
            };
            let amount_label = if c.currency_code != c.functional_currency_code {
                format!("{} {}", c.amount.display(u), c.currency_code)
            } else {
                c.amount.display(u)
            };
            let mut row = FlexRow::new(c.id.to_string())
                .slot(
                    "contra",
                    render(ContraLink {
                        href: &format!("{INDEX}/{}", c.id),
                        label: &c.contra_reference,
                    })?,
                )
                .cell("date", Cell::text(dates::display_text(&c.contra_date)))
                .cell(
                    "party",
                    Cell::text(format!("{} ({})", c.party_name, c.party_code)),
                )
                .slot(
                    "invoice",
                    render(ContraLink {
                        href: &format!(
                            "/finance/receivables/invoices/{}",
                            c.receivable_document_id
                        ),
                        label: &c.receivable_document_reference,
                    })?,
                )
                .slot(
                    "bill",
                    render(ContraLink {
                        href: &format!("/finance/payables/bills/{}", c.payable_document_id),
                        label: &c.payable_document_reference,
                    })?,
                )
                .slot("amount", figure(&amount_label)?)
                .slot("status", render(status)?)
                .slot(
                    "entry",
                    render(EntryLink {
                        id: c.ledger_entry_id,
                        label: &format!("#{}", c.ledger_entry_number),
                    })?,
                );
            row.dom_id = Some(format!("ledger-contra-{}", c.id));
            rows.push(row);
        }

        let mut table = FlexTable::new("ledger-contras-table", self.columns.flex_columns(), rows)
            .phone_columns(&["contra", "party", "amount", "status"])
            .pagination(Pagination::new(
                "ledger-contras-pagination",
                PageCounts::new(self.list.page, self.list.page_size, total),
                &SIZES,
            ));
        table.caption = "Contra settlements";
        table.framed = false;
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        let filtered = !self.list.search.is_empty()
            || self.list.filters.get("status").is_some_and(|s| s != "all");
        table.empty = Some(TableEmpty::Content(render(if filtered {
            EmptyState::missing(
                "No contra settlements match",
                "Change the filters to see more contra settlements.",
            )
        } else {
            EmptyState::missing(
                "No contra settlements yet",
                "Offset an open customer invoice against an open supplier bill for a party traded on both sides.",
            )
        })?));

        render(Card {
            id: "ledger-contras-card",
            inner_class: "p-0",
            body: render(table)?,
            ..Card::default()
        })
    }
}

#[derive(Template)]
#[template(
    source = r#"<a href="{{ href }}" data-record-link class="text-link hover:underline">{{ label }}</a>"#,
    ext = "html"
)]
struct ContraLink<'a> {
    href: &'a str,
    label: &'a str,
}
