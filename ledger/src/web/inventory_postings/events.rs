//! Staged events tab and held-exception banner for `/finance/ledger/inventory`.
use super::{
    format_signed_decimal, load_more_bar, month_label_from_ym, role_pair_label, InventoryPage,
    PostReview, SummaryView,
};
use crate::web::{denied, figure, render};
use crate::{dates, POST_ENTRIES};
use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    ActionLink, Alert, Badge, BadgeKind, Button, Card, Cell, Choice, FilterToolbar, FlexRow,
    FlexTable, Html, StatusKind, TableEmpty, ToolbarControl,
};
use serde::Deserialize;
use serde_json::json;

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct InventoryEventRow {
    pub id: i64,
    pub event_key: String,
    pub movement_kind: String,
    pub cost_source: String,
    pub sku: String,
    pub lot_code: Option<String>,
    pub quantity: String,
    pub native_unit_code: String,
    pub amount: String,
    pub currency_code: String,
    pub effective_date: String,
    pub account_role: String,
    pub counterpart_role: String,
    pub cost_center: Option<String>,
    pub status: String,
    pub hold_message: Option<String>,
    pub batch_id: Option<i64>,
    pub reversal_reason: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct WipReliefEventRow {
    pub id: i64,
    pub event_key: String,
    pub movement_kind: String,
    pub reason: String,
    pub order_code: String,
    pub sales_order_number: Option<String>,
    pub amount: String,
    pub currency_code: String,
    pub effective_date: String,
    pub account_role: String,
    pub counterpart_role: String,
    pub cost_center: Option<String>,
    pub status: String,
    pub hold_message: Option<String>,
    pub batch_id: Option<i64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "source_kind", rename_all = "snake_case")]
pub(crate) enum EventRow {
    Inventory(InventoryEventRow),
    WipRelief(WipReliefEventRow),
}

impl EventRow {
    pub(super) fn id(&self) -> i64 {
        match self {
            Self::Inventory(ev) => ev.id,
            Self::WipRelief(ev) => ev.id,
        }
    }
}

#[derive(askama::Template)]
#[template(
    source = r#"<div><div class="font-medium text-ink">{{ sku }}</div><div class="text-xs text-ink-muted">{{ detail }}</div></div>"#,
    ext = "html"
)]
struct ItemCell<'a> {
    sku: &'a str,
    detail: &'a str,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div><div>{{ badge|safe }}</div>{% if !note.is_empty() %}<div class="mt-1 text-xs text-ink-muted">{{ note }}</div>{% endif %}</div>"#,
    ext = "html"
)]
struct StatusCell<'a> {
    badge: Html,
    note: &'a str,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="space-y-1"><div class="font-medium">{{ title }}</div><div class="text-sm">{{ detail|safe }}</div></div>"#,
    ext = "html"
)]
struct BannerBody {
    title: String,
    detail: Html,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="mb-3 flex flex-wrap items-start gap-x-3">{{ toolbar }}{{ clear }}</div>"#,
    ext = "html"
)]
struct FilterRow {
    toolbar: Html,
    clear: Html,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="mt-1 text-xs text-ink-muted">{{ body|safe }}</div>"#,
    ext = "html"
)]
struct StatusNote {
    body: Html,
}

pub(super) fn held_banner(
    summary: &SummaryView,
    on_mappings_tab: bool,
    mappings_href: &str,
) -> Result<Html> {
    if summary.held_count <= 0 && summary.unmapped_pairs.is_empty() {
        return Ok(Html::EMPTY);
    }
    let title = if summary.held_count > 0 {
        let noun = if summary.held_count == 1 {
            "event is"
        } else {
            "events are"
        };
        format!(
            "{} inventory {noun} held and excluded from GL posting.",
            summary.held_count
        )
    } else {
        let unmapped: i64 = summary.unmapped_pairs.iter().map(|p| p.count).sum();
        let noun = if unmapped == 1 {
            "event is"
        } else {
            "events are"
        };
        format!("{unmapped} pending inventory {noun} missing an account mapping.")
    };
    let mut parts: Vec<String> = Vec::new();
    for pair in &summary.unmapped_pairs {
        parts.push(format!(
            "{} missing mapping ({} {})",
            role_pair_label(&pair.account_role, &pair.counterpart_role),
            pair.count,
            if pair.count == 1 { "event" } else { "events" }
        ));
    }
    for b in &summary.held_by_code {
        if b.hold_code == "unmapped_roles" {
            if summary.unmapped_pairs.is_empty() {
                parts.push(format!(
                    "role mapping saved — run Post inventory journals ({})",
                    b.count
                ));
            }
        } else {
            let reason = match b.hold_code.as_str() {
                "unmapped_cost_center" => "cost center dimension/value missing",
                "currency_mismatch" => "currency differs from book currency",
                "precision_mismatch" => "amount finer than book currency precision",
                "account_inactive" => "mapped account inactive or a group",
                "dimension_rule_refused" => "analytical dimension rule refused",
                "period_closed" => "period closed or outside open year",
                other => other,
            };
            parts.push(format!("{reason} ({})", b.count));
        }
    }
    let mut detail = Html::text(&parts.join(" · "));
    if !on_mappings_tab && !summary.unmapped_pairs.is_empty() {
        detail.push(&Html::text(" "));
        detail.push(&render(ActionLink {
            href: mappings_href,
            body: Html::text("Configure account mappings"),
            ..ActionLink::default()
        })?);
    }
    render(Alert {
        id: "ledger-inventory-held-alert",
        kind: StatusKind::Warning,
        class: "mb-3",
        body: render(BannerBody { title, detail })?,
    })
}

impl InventoryPage {
    pub(super) fn render_events_tab(&mut self) -> Result<(Html, usize)> {
        let mut period_options = vec![Choice::new("All periods", "")];
        for (ym, label) in &self.periods {
            period_options.push(Choice::new(label, ym));
        }
        let mut toolbar = FilterToolbar::new(
            "ledger-inventory-events-toolbar",
            vec![
                ToolbarControl::search(
                    "ledger-inventory-events-search",
                    "search",
                    "Search events",
                    &self.list.search,
                    "SKU, order, event key or movement",
                ),
                ToolbarControl::select(
                    "ledger-inventory-events-status",
                    "status",
                    "Status",
                    self.filter("status"),
                    vec![
                        Choice::new("All statuses", ""),
                        Choice::new("Pending", "pending"),
                        Choice::new("Held", "held"),
                        Choice::new("Posted", "posted"),
                    ],
                ),
                ToolbarControl::select(
                    "ledger-inventory-events-period",
                    "period",
                    "Period",
                    self.filter("period"),
                    period_options,
                ),
            ],
        );
        toolbar.class = "min-w-0 flex-1 mb-0";
        let clear = if self.has_filters() {
            render(Button {
                id: "ledger-inventory-events-clear",
                button_type: "button",
                event: "clear_filters",
                body: Html::text("Clear filters"),
                ..Button::default()
            })?
        } else {
            Html::EMPTY
        };
        let mut content = render(FilterRow {
            toolbar: render(toolbar)?,
            clear,
        })?;

        self.event_columns
            .load(&self.events, |e| e.id().to_string());
        let mut rows = Vec::new();
        for row in &self.events {
            let (
                id,
                primary,
                detail,
                effective_date,
                account_role,
                counterpart_role,
                cost_center,
                amount,
                currency_code,
                status,
                batch_id,
                hold_message,
                pending_note,
            ) = match row {
                EventRow::Inventory(ev) => {
                    let detail = match &ev.lot_code {
                        Some(lot) => {
                            format!("{} · {} · lot {}", ev.movement_kind, ev.cost_source, lot)
                        }
                        None => format!("{} · {}", ev.movement_kind, ev.cost_source),
                    };
                    (
                        ev.id,
                        ev.sku.clone(),
                        detail,
                        ev.effective_date.as_str(),
                        ev.account_role.as_str(),
                        ev.counterpart_role.as_str(),
                        ev.cost_center.as_deref(),
                        ev.amount.as_str(),
                        ev.currency_code.as_str(),
                        ev.status.as_str(),
                        ev.batch_id,
                        ev.hold_message.as_deref(),
                        ev.reversal_reason.as_deref().unwrap_or(""),
                    )
                }
                EventRow::WipRelief(ev) => {
                    let detail = match &ev.sales_order_number {
                        Some(so) => format!("{} · {} · {}", ev.movement_kind, ev.reason, so),
                        None => format!("{} · {}", ev.movement_kind, ev.reason),
                    };
                    (
                        ev.id,
                        format!("Order {}", ev.order_code),
                        detail,
                        ev.effective_date.as_str(),
                        ev.account_role.as_str(),
                        ev.counterpart_role.as_str(),
                        ev.cost_center.as_deref(),
                        ev.amount.as_str(),
                        ev.currency_code.as_str(),
                        ev.status.as_str(),
                        ev.batch_id,
                        ev.hold_message.as_deref(),
                        "",
                    )
                }
            };
            let status_slot = if status == "posted" {
                let mut cell = render(Badge::status(BadgeKind::Success, "Posted"))?;
                if let Some(batch_id) = batch_id {
                    let link = render(ActionLink {
                        href: &format!("/finance/ledger/inventory/batches/{batch_id}"),
                        body: Html::text(&format!("Batch #{batch_id}")),
                        ..ActionLink::default()
                    })?;
                    cell.push(&render(StatusNote { body: link })?);
                }
                cell
            } else {
                let badge = if status == "held" {
                    render(Badge::status(BadgeKind::Warning, "Held"))?
                } else {
                    render(Badge::status(BadgeKind::Neutral, "Pending"))?
                };
                let note = if status == "held" {
                    hold_message.unwrap_or("Held for review")
                } else {
                    pending_note
                };
                render(StatusCell { badge, note })?
            };
            let amount_text = format!("{} {}", format_signed_decimal(amount), currency_code);
            rows.push(
                FlexRow::new(id.to_string())
                    .cell("date", Cell::text(dates::display_text(effective_date)))
                    .slot(
                        "item",
                        render(ItemCell {
                            sku: &primary,
                            detail: &detail,
                        })?,
                    )
                    .cell(
                        "roles",
                        Cell::text(role_pair_label(account_role, counterpart_role)),
                    )
                    .cell("cost_center", Cell::text(cost_center.unwrap_or("—")))
                    .slot("amount", figure(&amount_text)?)
                    .slot("status", status_slot),
            );
        }
        let count = rows.len();
        let mut table = FlexTable::new(
            &self.event_columns.id,
            self.event_columns.flex_columns(),
            rows,
        );
        table.caption = "Factory inventory cost events";
        table.framed = false;
        table.zoom = self.event_columns.zoom;
        table.suggestions = self.event_columns.flex_suggestions();
        table.empty = Some(TableEmpty::Content(Html::text(if self.has_filters() {
            "No inventory events match these filters."
        } else {
            "No inventory cost events have arrived yet."
        })));
        let mut card_body = render(table)?;
        if self.events_next.is_some() {
            card_body.push(&load_more_bar(
                "ledger-inventory-events-more",
                Some("events"),
                true,
            )?);
        }
        content.push(&render(Card {
            id: "ledger-inventory-events-card",
            inner_class: "p-0",
            body: card_body,
            ..Card::default()
        })?);
        Ok((content, count))
    }

    pub(super) async fn open_post(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        if !self.pages.allowed(db, scope, POST_ENTRIES).await? {
            self.flash.error(denied());
            return Ok(());
        }
        let period = {
            let p = self.filter("period").trim();
            (!p.is_empty()).then(|| p.to_owned())
        };
        let input = match &period {
            Some(ym) => json!({"period": ym}),
            None => json!({}),
        };
        match self
            .pages
            .review(
                db,
                scope,
                credential,
                "open_post",
                "finance.ledger.inventory.post",
                input,
            )
            .await?
        {
            Ok(review) => self.post_review = Some(PostReview { period, review }),
            Err(failure) => self.flash.error(failure.text("Inventory posting")),
        }
        Ok(())
    }

    pub(super) async fn confirm_post(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        let Some(post) = self.post_review.take() else {
            return Ok(());
        };
        match self
            .pages
            .commit(
                db,
                scope,
                credential,
                "confirm_post",
                "finance.ledger.inventory.post",
                post.review,
            )
            .await?
        {
            Ok(done) => {
                let r = &done["result"]["record"];
                let posted = r["posted_events"].as_i64().unwrap_or(0);
                let held = r["held_events"].as_i64().unwrap_or(0);
                let batches = r["posted_batches"].as_array().map_or(0, Vec::len);
                if posted == 0 && held == 0 {
                    self.flash
                        .success("No unposted inventory events were waiting to post.");
                } else if held > 0 {
                    self.flash.success(format!(
                        "Posted {posted} inventory {} into {batches} {}; {held} {} still held for review.",
                        if posted == 1 { "event" } else { "events" },
                        if batches == 1 { "batch" } else { "batches" },
                        if held == 1 { "event is" } else { "events are" },
                    ));
                } else {
                    self.flash.success(format!(
                        "Posted {posted} inventory {} into {batches} summarised {}.",
                        if posted == 1 { "event" } else { "events" },
                        if batches == 1 { "batch" } else { "batches" },
                    ));
                }
            }
            Err(failure) => self.flash.error(failure.text("Inventory posting")),
        }
        Ok(())
    }
}

pub(super) fn post_confirm_text(post: &PostReview) -> (String, String) {
    let p = &post.review.facts["preview"];
    let ready = p["to_post_count"].as_i64().unwrap_or(0);
    let held = p["held_count"].as_i64().unwrap_or(0);
    let batches = p["batches"].as_array().map_or(0, Vec::len);
    let scope_note = match &post.period {
        Some(ym) => format!(" for {}", month_label_from_ym(ym)),
        None => String::new(),
    };
    let consequence = if ready == 0 {
        format!("Run inventory posting{scope_note}?")
    } else {
        format!(
            "Post {ready} inventory {} into {batches} summarised {}{}?",
            if ready == 1 { "event" } else { "events" },
            if batches == 1 { "batch" } else { "batches" },
            scope_note,
        )
    };
    let detail = if ready == 0 && held == 0 {
        "There are no unposted inventory events waiting to post right now.".to_owned()
    } else if held > 0 {
        format!(
            "{held} {} cannot post yet (for example, unmapped roles or missing cost center values) and will remain held for review.",
            if held == 1 { "event" } else { "events" }
        )
    } else {
        "Each daily batch posts one summarised journal entry grouped by account and cost center, with source event drill-down.".to_owned()
    };
    (consequence, detail)
}
