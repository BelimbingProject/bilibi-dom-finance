//! Summarised inventory posting batches tab and `/finance/ledger/inventory/batches/{id}` detail page.
use super::{
    events::EventRow, format_signed_decimal, load_cursor_pages, load_more_bar, month_label_from_ym,
    role_pair_label, InventoryPage, PATH,
};
use crate::dates;
use crate::web::{
    figure, instant, no_company, render, shell, unavailable, view, EntryLink, Flash, Pages, Read,
};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, ActionLink, Alert, BackLink, Badge, BadgeKind, BuiltinColumn, Card, Cell, Choice,
    ColumnsOutcome, EmptyState, Fact, Facts, FilterToolbar, FlexRow, FlexTable, Header, Html,
    ListColumns, PageVariant, RecordLink, SectionHeading, StatusKind, TableEmpty, ToolbarControl,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;

#[derive(askama::Template)]
#[template(
    source = r#"<div class="space-y-4">{{ body|safe }}</div>"#,
    ext = "html"
)]
struct DetailStack {
    body: Html,
}

#[derive(Clone, Debug, Deserialize)]
struct BatchHeader {
    pub period: String,
    pub entry_date: String,
    pub currency_code: String,
    pub entry_id: Option<i64>,
    pub entry_number: Option<i64>,
    pub event_count: i32,
    pub total_debit: String,
    pub total_credit: String,
    pub posted_by_user_id: i64,
    pub posted_by_impersonator_id: Option<i64>,
    pub posted_at: String,
}

#[derive(Clone, Debug, Deserialize)]
struct BatchLineView {
    pub id: i64,
    pub line_number: Option<i32>,
    pub account_id: i64,
    pub account_code: String,
    pub account_name: String,
    pub cost_center: Option<String>,
    pub debit: String,
    pub credit: String,
    pub event_count: i32,
}

#[derive(Clone, Debug, Deserialize)]
struct BatchDetailPayload {
    pub batch: BatchHeader,
    pub lines: Vec<BatchLineView>,
}

impl InventoryPage {
    pub(super) async fn render_batches_tab(
        &mut self,
        db: &Db,
        scope: &Scope,
    ) -> Result<(Html, usize)> {
        let display = self.pages.display(db, scope).await?;
        let mut period_options = vec![Choice::new("All periods", "")];
        for (ym, label) in &self.periods {
            period_options.push(Choice::new(label, ym));
        }
        let mut content = render(FilterToolbar::new(
            "ledger-inventory-batches-toolbar",
            vec![ToolbarControl::select(
                "ledger-inventory-batches-period",
                "period",
                "Period",
                self.filter("period"),
                period_options,
            )],
        ))?;

        self.batch_columns.load(&self.batches, |b| b.id.to_string());
        let mut rows = Vec::new();
        for b in &self.batches {
            let batch_href = format!("{PATH}/batches/{}", b.id);
            let journal_slot = match (b.entry_id, b.entry_number) {
                (Some(eid), Some(num)) => render(EntryLink {
                    id: eid,
                    label: &format!("Entry {num}"),
                })?,
                (Some(eid), None) => render(EntryLink {
                    id: eid,
                    label: "View entry",
                })?,
                _ => render(Badge::status(BadgeKind::Neutral, "Net zero"))?,
            };
            rows.push(
                FlexRow::new(b.id.to_string())
                    .slot(
                        "date",
                        render(RecordLink {
                            workspace: false,
                            kind: crate::MODULE,
                            record_id: &b.id.to_string(),
                            href: &batch_href,
                            class: "font-medium whitespace-nowrap text-ink-strong hover:underline",
                            body: Html::text(&dates::display_text(&b.entry_date)),
                        })?,
                    )
                    .cell("period", Cell::text(month_label_from_ym(&b.period)))
                    .slot("journal", journal_slot)
                    .slot("events", figure(&b.event_count.to_string())?)
                    .slot(
                        "debit",
                        figure(&view::amount(&b.total_debit, self.minor_units))?,
                    )
                    .slot(
                        "credit",
                        figure(&view::amount(&b.total_credit, self.minor_units))?,
                    )
                    .slot(
                        "posted_at",
                        instant(&display, &b.posted_at, &format!("batch-at-{}", b.id))?,
                    ),
            );
        }
        let count = rows.len();
        let mut table = FlexTable::new(
            &self.batch_columns.id,
            self.batch_columns.flex_columns(),
            rows,
        )
        .phone_columns(&["date", "journal", "debit", "credit"]);
        table.caption = "Summarised inventory posting batches";
        table.framed = false;
        table.zoom = self.batch_columns.zoom;
        table.suggestions = self.batch_columns.flex_suggestions();
        table.empty = Some(TableEmpty::Content(Html::text(
            "No summarised inventory batches have posted yet.",
        )));
        let mut card_body = render(table)?;
        if self.batches_next.is_some() {
            card_body.push(&load_more_bar(
                "ledger-inventory-batches-more",
                Some("batches"),
                true,
            )?);
        }
        content.push(&render(Card {
            id: "ledger-inventory-batches-card",
            inner_class: "p-0",
            body: card_body,
            ..Card::default()
        })?);
        Ok((content, count))
    }
}

pub(crate) struct BatchDetail {
    pages: Pages,
    id: i64,
    line_filter: Option<i64>,
    line_columns: ListColumns,
    event_columns: ListColumns,
    events_pages: usize,
    events_next: Option<i64>,
}

impl BatchDetail {
    pub(crate) fn new(pages: Pages, id: i64, query: &HashMap<String, String>) -> Result<Self> {
        let line_filter = query
            .get("line")
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|id| *id > 0);
        let line_columns = ListColumns::mount(
            "ledger-inventory-batch-lines",
            vec![
                BuiltinColumn::new("line", "Line"),
                BuiltinColumn::new("account", "Account"),
                BuiltinColumn::new("cost_center", "Cost center"),
                BuiltinColumn::new("events", "Source events").right(),
                BuiltinColumn::new("debit", "Debit").right(),
                BuiltinColumn::new("credit", "Credit").right(),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let event_columns = ListColumns::mount(
            "ledger-inventory-batch-events",
            vec![
                BuiltinColumn::new("key", "Event & movement"),
                BuiltinColumn::new("item", "Source"),
                BuiltinColumn::new("roles", "Roles"),
                BuiltinColumn::new("cost_center", "Cost center"),
                BuiltinColumn::new("quantity", "Quantity").right(),
                BuiltinColumn::new("amount", "Amount").right(),
            ],
        )
        .map_err(|_| Error::Internal)?;
        Ok(Self {
            pages,
            id,
            line_filter,
            line_columns,
            event_columns,
            events_pages: 1,
            events_next: None,
        })
    }

    async fn view(&mut self, db: &mut Db, scope: &Scope) -> Result<LiveBody> {
        if Pages::company(scope).is_none() {
            return self.simple("Inventory batch", no_company("ledger-batch-no-company")?);
        }
        let detail: BatchDetailPayload = match self
            .pages
            .read(
                db,
                scope,
                "finance.ledger.inventory.batch.get",
                json!({"batch_id": self.id}),
            )
            .await?
        {
            Read::Found(v) => match view::parse(v) {
                Some(d) => d,
                None => {
                    return self.simple(
                        "Inventory batch",
                        unavailable(
                            "ledger-batch-refused",
                            "this inventory batch",
                            &Read::Failed,
                        )?,
                    );
                }
            },
            Read::Failed | Read::Refused(_) => {
                return self.simple(
                    "Inventory batch",
                    render(
                        EmptyState::missing(
                            "This inventory batch does not exist",
                            "It may belong to another company. Go back to Inventory postings.",
                        )
                        .id("ledger-batch-missing"),
                    )?,
                );
            }
            other => {
                return self.simple(
                    "Inventory batch",
                    unavailable("ledger-batch-refused", "this inventory batch", &other)?,
                );
            }
        };

        let units = self
            .pages
            .book(db, scope)
            .await?
            .ok()
            .and_then(|b| b.book)
            .map_or(2, |b| b.minor_units);
        let display = self.pages.display(db, scope).await?;
        let people = self
            .pages
            .people(
                db,
                scope,
                [
                    Some(detail.batch.posted_by_user_id),
                    detail.batch.posted_by_impersonator_id,
                ],
            )
            .await?;

        let mut ev_in = json!({"batch_id": self.id});
        if let Some(lid) = self.line_filter {
            ev_in["batch_line_id"] = json!(lid);
        }
        let (events, events_next): (Vec<EventRow>, Option<i64>) = load_cursor_pages(
            &self.pages,
            db,
            scope,
            "finance.ledger.inventory.cost_event.list",
            ev_in,
            "after_id",
            "next_after_id",
            self.events_pages,
        )
        .await?
        .unwrap_or_default();
        self.events_next = events_next;

        let mut actions = Html::EMPTY;
        actions.push(&render(BackLink {
            href: &format!("{PATH}?tab=batches"),
            id: "ledger-batch-back",
            title: "Back to Inventory postings",
            ..BackLink::default()
        })?);

        let b = &detail.batch;
        let journal_val = match (b.entry_id, b.entry_number) {
            (Some(eid), Some(num)) => render(EntryLink {
                id: eid,
                label: &format!("Entry {num}"),
            })?,
            (Some(eid), None) => render(EntryLink {
                id: eid,
                label: "View entry",
            })?,
            _ => Html::text("Net zero (no GL entry posted)"),
        };
        let mut head = render(SectionHeading {
            id: "ledger-batch-summary-heading",
            title: "Batch summary",
            ..SectionHeading::default()
        })?;
        head.push(&render(Facts {
            id: "ledger-batch-facts",
            items: vec![
                Fact {
                    title: "Entry date",
                    id: "ledger-batch-date",
                    value: Html::text(&dates::display_text(&b.entry_date)),
                },
                Fact {
                    title: "Period",
                    id: "ledger-batch-period",
                    value: Html::text(&month_label_from_ym(&b.period)),
                },
                Fact {
                    title: "Journal entry",
                    id: "ledger-batch-entry",
                    value: journal_val,
                },
                Fact {
                    title: "Events",
                    id: "ledger-batch-events",
                    value: Html::text(&b.event_count.to_string()),
                },
                Fact {
                    title: "Debit total",
                    id: "ledger-batch-debit",
                    value: Html::text(&format!(
                        "{} {}",
                        view::amount(&b.total_debit, units),
                        b.currency_code
                    )),
                },
                Fact {
                    title: "Credit total",
                    id: "ledger-batch-credit",
                    value: Html::text(&format!(
                        "{} {}",
                        view::amount(&b.total_credit, units),
                        b.currency_code
                    )),
                },
                Fact {
                    title: "Posted by",
                    id: "ledger-batch-by",
                    value: Html::text(
                        &people.who(Some(b.posted_by_user_id), b.posted_by_impersonator_id),
                    ),
                },
                Fact {
                    title: "Posted at",
                    id: "ledger-batch-at",
                    value: instant(&display, &b.posted_at, "ledger-batch-time")?,
                },
            ],
        })?);

        let mut stack = render(Card {
            id: "ledger-batch-summary-card",
            inner_class: "p-5 sm:p-6",
            body: head,
            ..Card::default()
        })?;

        self.line_columns.load(&detail.lines, |l| l.id.to_string());
        let mut line_rows = Vec::new();
        for l in &detail.lines {
            let line_href = format!("{PATH}/batches/{}?line={}", self.id, l.id);
            let account_html =
                crate::AccountName::label(&format!("{} · {}", l.account_name, l.account_code))?;
            line_rows.push(
                FlexRow::new(l.id.to_string())
                    .cell(
                        "line",
                        Cell::text(l.line_number.map_or_else(|| "—".into(), |n| n.to_string())),
                    )
                    .slot(
                        "account",
                        render(ActionLink {
                            href: &format!("/finance/ledger/accounts/{}", l.account_id),
                            body: account_html,
                            ..ActionLink::default()
                        })?,
                    )
                    .cell(
                        "cost_center",
                        Cell::text(l.cost_center.as_deref().unwrap_or("—")),
                    )
                    .slot(
                        "events",
                        render(ActionLink {
                            href: &line_href,
                            body: Html::text(&format!(
                                "{} {}",
                                l.event_count,
                                if l.event_count == 1 {
                                    "event"
                                } else {
                                    "events"
                                }
                            )),
                            ..ActionLink::default()
                        })?,
                    )
                    .slot("debit", figure(&view::amount(&l.debit, units))?)
                    .slot("credit", figure(&view::amount(&l.credit, units))?),
            );
        }
        let mut line_table = FlexTable::new(
            &self.line_columns.id,
            self.line_columns.flex_columns(),
            line_rows,
        )
        .phone_columns(&["account", "debit", "credit", "events"]);
        line_table.caption = "Summarised journal lines";
        line_table.framed = false;
        line_table.zoom = self.line_columns.zoom;
        line_table.suggestions = self.line_columns.flex_suggestions();
        line_table.empty = Some(TableEmpty::Content(Html::text(
            "This batch settled to zero across all role pairs.",
        )));
        let mut lines_card_body = render(SectionHeading {
            id: "ledger-batch-lines-heading",
            title: "Summarised journal lines",
            description:
                "Select a line's source events link to inspect only events rolled into that line.",
            ..SectionHeading::default()
        })?;
        lines_card_body.push(&render(line_table)?);
        stack.push(&render(Card {
            id: "ledger-batch-lines-card",
            inner_class: "p-5 sm:p-6",
            body: lines_card_body,
            ..Card::default()
        })?);

        let mut events_head = render(SectionHeading {
            id: "ledger-batch-events-heading",
            title: "Source events",
            ..SectionHeading::default()
        })?;
        if let Some(lid) = self.line_filter {
            let mut body = Html::text(&format!(
                "Showing source events linked to batch line #{lid}. "
            ));
            body.push(&render(ActionLink {
                href: &format!("{PATH}/batches/{}", self.id),
                body: Html::text("Show all batch events"),
                ..ActionLink::default()
            })?);
            events_head.push(&render(Alert {
                id: "ledger-batch-line-filter-alert",
                kind: StatusKind::Info,
                class: "mb-3",
                body,
            })?);
        }
        self.event_columns.load(&events, |e| e.id().to_string());
        let mut ev_rows = Vec::new();
        for row in &events {
            let (
                id,
                key_label,
                source_label,
                account_role,
                counterpart_role,
                cost_center,
                quantity_slot,
                amount,
                currency_code,
            ) = match row {
                EventRow::Inventory(ev) => (
                    ev.id,
                    format!("{} ({})", ev.event_key, ev.movement_kind),
                    ev.sku.clone(),
                    ev.account_role.as_str(),
                    ev.counterpart_role.as_str(),
                    ev.cost_center.as_deref(),
                    if ev.quantity.is_empty() {
                        figure("—")?
                    } else {
                        figure(&format!(
                            "{} {}",
                            format_signed_decimal(&ev.quantity),
                            ev.native_unit_code
                        ))?
                    },
                    ev.amount.as_str(),
                    ev.currency_code.as_str(),
                ),
                EventRow::WipRelief(ev) => (
                    ev.id,
                    format!("{} ({} · {})", ev.event_key, ev.movement_kind, ev.reason),
                    format!("Order {}", ev.order_code),
                    ev.account_role.as_str(),
                    ev.counterpart_role.as_str(),
                    ev.cost_center.as_deref(),
                    figure("—")?,
                    ev.amount.as_str(),
                    ev.currency_code.as_str(),
                ),
            };
            ev_rows.push(
                FlexRow::new(id.to_string())
                    .cell("key", Cell::text(key_label))
                    .cell("item", Cell::text(source_label))
                    .cell(
                        "roles",
                        Cell::text(role_pair_label(account_role, counterpart_role)),
                    )
                    .cell("cost_center", Cell::text(cost_center.unwrap_or("—")))
                    .slot("quantity", quantity_slot)
                    .slot(
                        "amount",
                        figure(&format!(
                            "{} {}",
                            format_signed_decimal(amount),
                            currency_code
                        ))?,
                    ),
            );
        }
        let row_count = ev_rows.len();
        let mut ev_table = FlexTable::new(
            &self.event_columns.id,
            self.event_columns.flex_columns(),
            ev_rows,
        )
        .phone_columns(&["item", "quantity", "amount", "key"]);
        ev_table.caption = "Source inventory events";
        ev_table.event = "event_grid";
        ev_table.framed = false;
        ev_table.zoom = self.event_columns.zoom;
        ev_table.suggestions = self.event_columns.flex_suggestions();
        ev_table.empty = Some(TableEmpty::Content(Html::text("No source events matched.")));
        events_head.push(&render(ev_table)?);
        if self.events_next.is_some() {
            events_head.push(&load_more_bar("ledger-batch-events-more", None, false)?);
        }
        stack.push(&render(Card {
            id: "ledger-batch-events-card",
            inner_class: "p-5 sm:p-6",
            body: events_head,
            ..Card::default()
        })?);

        let mut page = render(Header {
            title: Html::text(&format!("Inventory batch #{}", self.id)),
            subtitle: &format!(
                "{} · {}",
                dates::display_text(&b.entry_date),
                month_label_from_ym(&b.period)
            ),
            actions,
            ..Header::default()
        })?;
        page.push(&render(DetailStack { body: stack })?);
        Ok(LiveBody {
            html: shell(
                "ledger-inventory-batch",
                PageVariant::Detail,
                &Flash::default(),
                page,
            )?,
            rows: row_count,
            ..LiveBody::default()
        })
    }

    fn simple(&self, title: &str, body: Html) -> Result<LiveBody> {
        let mut page = render(Header {
            title: Html::text(title),
            ..Header::default()
        })?;
        page.push(&body);
        Ok(LiveBody {
            html: shell(
                "ledger-inventory-batch",
                PageVariant::Detail,
                &Flash::default(),
                page,
            )?,
            ..LiveBody::default()
        })
    }
}

impl LiveState<Scope, Error> for BatchDetail {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            if let LiveInput::Params(query) = r.input {
                let next_filter = query
                    .get("line")
                    .and_then(|v| v.parse::<i64>().ok())
                    .filter(|id| *id > 0);
                if next_filter != self.line_filter {
                    self.events_pages = 1;
                }
                self.line_filter = next_filter;
            }
            if let LiveInput::Event(value) = r.input {
                match value["type"].as_str() {
                    Some("grid") => {
                        let values = params::string_values_checked(value, params::FIELD_LIMIT)
                            .map_err(Error::refused)?;
                        if let ColumnsOutcome::Sort(_) = self.line_columns.handle(&values) {}
                    }
                    Some("event_grid") => {
                        let values = params::string_values_checked(value, params::FIELD_LIMIT)
                            .map_err(Error::refused)?;
                        if let ColumnsOutcome::Sort(_) = self.event_columns.handle(&values) {}
                    }
                    Some("load_more") => {
                        if self.events_next.is_some() {
                            self.events_pages += 1;
                        }
                    }
                    _ => return Err(Error::Invalid),
                }
            }
            self.view(r.db, r.scope).await
        })
    }
}
