//! Rendering helper for the Payment batches tab of `/finance/payables/payments`.
use super::{super::format as f, super::render, Payments, Tabular, SIZES};
use bilibi_database::Result;
use bilibi_finance_ledger::{dates, AccountName, RecordAction, RecordActions};
use bilibi_ui::{
    Cell, Choice, CreateButton, EmptyState, FilterToolbar, FlexRow, FlexTable, Html, PageCounts,
    Pagination, RecordLink, TableEmpty, ToolbarControl,
};

impl Payments {
    pub(super) fn render_batches(&self, content: &mut Html) -> Result<()> {
        let mut toolbar = FilterToolbar::new(
            "payables-payment-batches-filters",
            vec![
                ToolbarControl::search(
                    "payables-payment-batches-search",
                    "search",
                    "Search payment batches",
                    &self.list.search,
                    "Search by reference, format or batch number…",
                ),
                ToolbarControl::select(
                    "payables-payment-batches-status",
                    "status",
                    "Filter by status",
                    &self.list.filters["status"],
                    [
                        ("All statuses", ""),
                        ("Draft", "draft"),
                        ("Exported", "exported"),
                        ("Confirmed", "confirmed"),
                        ("Cancelled", "cancelled"),
                    ]
                    .map(|(l, v)| Choice::new(l, v))
                    .to_vec(),
                ),
            ],
        );
        toolbar.event = "filter";
        content.push(&render(toolbar)?);

        if self.unavailable {
            let mut empty = EmptyState::missing(
                "Payment batches unavailable",
                "This company's payment batches cannot be read with your current access.",
            );
            empty.id = "payables-payment-batches-unavailable".into();
            content.push(&render(empty)?);
            return Ok(());
        }

        let mut rows = Vec::with_capacity(self.batches.len());
        for b in &self.batches {
            let account = self.account_label(b.paid_from_account_id);
            let batch_units =
                super::super::fx::minor_units_for(&self.units_map, self.units, &b.currency_code);
            let total = super::super::fx::format_amount_pair(
                b.total_amount,
                batch_units,
                &b.currency_code,
                b.functional_total_amount,
                self.units,
                &self.book_currency,
                true,
            );
            let mut row_actions = Vec::new();
            if b.affected_export {
                row_actions.push(RecordAction::local(
                    "arrow-down-tray",
                    "Review payment file",
                    format!("/finance/payables/payment-batches/{}", b.id),
                ));
            } else if b.has_export {
                row_actions.push(RecordAction::local(
                    "arrow-down-tray",
                    "Download payment file",
                    format!("/finance/payables/payment-batches/{}/export", b.id),
                ));
            }
            let mut row = FlexRow::new(b.id.to_string());
            row.dom_id = Some(format!("payables-payment-batch-{}", b.id));
            row.actions = RecordActions::row(
                &format!("payables-batch-row-actions-{}", b.id),
                &format!("Payment batch #{}", b.batch_number),
                row_actions,
            )?;
            row = row
                .slot(
                    "number",
                    render(RecordLink {
                        workspace: self.framed,
                        kind: "finance/payables_payment_batches",
                        record_id: &b.id.to_string(),
                        href: &format!("/finance/payables/payment-batches/{}", b.id),
                        class: "font-medium whitespace-nowrap text-ink-strong hover:underline",
                        body: Html::text(&format!("#{}", b.batch_number)),
                    })?,
                )
                .cell("payment_date", Cell::text(dates::display(b.payment_date)))
                .slot("paid_from", AccountName::label(&account)?)
                .cell("format", Cell::text(&b.format_display_name))
                .cell("items", Cell::text(b.item_count.to_string()))
                .slot("amount", render(Tabular { text: total })?)
                .slot(
                    "status",
                    f::batch_status(&b.status, b.accepted_count, b.rejected_count)?,
                );
            rows.push(row);
        }

        let mut table = FlexTable::new(
            "payables-payment-batches-table",
            self.batch_columns.flex_columns(),
            rows,
        )
        .phone_columns(&["number", "amount", "status"]);
        table.event = "batches_grid";
        table.caption = "Payment batches";
        table.framed = false;
        table.actions = true;
        table.zoom = self.batch_columns.zoom;
        table.suggestions = self.batch_columns.flex_suggestions();
        let filtered = !self.list.search.is_empty() || !self.list.filters["status"].is_empty();
        let mut empty = if filtered {
            EmptyState::missing(
                "No payment batches match",
                "Change the filters to see more payment batches.",
            )
        } else {
            EmptyState::missing(
                "No payment batches yet",
                "Group approved supplier payments into one bank payment file run.",
            )
        };
        if !filtered && self.can_batch {
            empty.action = render(CreateButton {
                noun: "Payment batch",
                event: "open_batch_form",
                button_type: "button",
                id: "payables-payment-batches-empty-new",
                ..CreateButton::default()
            })?;
        }
        table.empty = Some(TableEmpty::Content(render(empty)?));
        let mut pager = Pagination::new(
            "payables-payment-batches-pagination",
            PageCounts::new(self.list.page, self.list.page_size, self.total),
            &SIZES,
        );
        pager.filters_event = "filter";
        content.push(&render(table.pagination(pager))?);
        Ok(())
    }
}
