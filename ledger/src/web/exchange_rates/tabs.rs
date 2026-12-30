//! Tab rendering for `/finance/ledger/exchange-rates`: Rates list + live
//! effective-rate check card, and Rate types list with inline editing and toggles.
use super::dialogs::{currency_control, LookupResult};
use super::{ExchangeRates, PATH};
use crate::dates;
use crate::web::{figure, filter_combobox, instant, render, view, Read};
use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Badge, BadgeKind, Button, Card, Cell, Choice, CreateButton, EmptyState, Field,
    FilterToolbar, FlexRow, FlexTable, Form, Html, IconButton, InlineEdit, InlineField, InputKind,
    RowMode, SectionHeading, TableEmpty, Toggle, ToolbarControl,
};
use serde_json::json;
use std::collections::HashMap;

#[derive(askama::Template)]
#[template(
    source = r#"<div id="ledger-rates-filter-region" class="flex flex-wrap items-start gap-x-3">{{ toolbar }}{{ from_currency }}{{ to_currency }}</div>"#,
    ext = "html"
)]
struct FilterRegion {
    toolbar: Html,
    from_currency: Html,
    to_currency: Html,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="p-3 text-sm"><a id="ledger-exchange-rates-older" href="{{ href }}" data-patch>Older rates</a></div>"#,
    ext = "html"
)]
struct OlderRates {
    href: String,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="grid grid-cols-1 items-start gap-2 sm:grid-cols-2 lg:grid-cols-4">{{ fields|safe }}</div>"#,
    ext = "html"
)]
struct LookupGrid {
    fields: Html,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="mt-3 flex flex-wrap items-center gap-2 text-sm text-ink">{{ body|safe }}</div>"#,
    ext = "html"
)]
struct LookupLine {
    body: Html,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div><span class="text-ink">{{ main }}</span>{% if !sub.is_empty() %}<div class="text-xs text-ink-muted">{{ sub }}</div>{% endif %}</div>"#,
    ext = "html"
)]
struct TwoLine<'a> {
    main: &'a str,
    sub: &'a str,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="flex flex-wrap items-center gap-2"><span class="whitespace-nowrap font-medium tabular-nums">{{ pair }}</span>{{ badge|safe }}</div>"#,
    ext = "html"
)]
struct PairCell<'a> {
    pair: &'a str,
    badge: Html,
}

struct RowKey(String);

impl ExchangeRates {
    pub(super) async fn render_rates_tab(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        can_manage: bool,
    ) -> Result<(Html, usize)> {
        let mut body = Html::EMPTY;
        let has_types = !self.types.is_empty();
        let has_active_type = self.types.iter().any(|t| t.active);
        let filters_set = !self.filter("rate_type").is_empty()
            || !self.filter("from_currency").is_empty()
            || !self.filter("to_currency").is_empty()
            || self.filter("history") == "all";

        if !has_types {
            let action = if can_manage {
                render(CreateButton {
                    id: "exchange-rates-empty-add-type",
                    noun: "Rate type",
                    event: "open_new_type",
                    ..CreateButton::default()
                })?
            } else {
                Html::EMPTY
            };
            body.push(&render(
                EmptyState::missing(
                    "No rate types yet",
                    "Create a rate type such as Spot or Closing before recording rates.",
                )
                .id("exchange-rates-empty-types")
                .action(action),
            )?);
            return Ok((body, 0));
        }

        let mut type_choices = vec![Choice::new("All rate types", "")];
        for rt in &self.types {
            type_choices.push(Choice::new(&rt.name, &rt.code));
        }
        let mut toolbar = FilterToolbar::new(
            "ledger-rates-toolbar",
            vec![
                ToolbarControl::select(
                    "ledger-rates-type-filter",
                    "rate_type",
                    "Rate type",
                    self.filter("rate_type"),
                    type_choices,
                ),
                ToolbarControl::select(
                    "ledger-rates-history-filter",
                    "history",
                    "History",
                    self.filter("history"),
                    vec![
                        Choice::new("Current rates", "current"),
                        Choice::new("Include superseded", "all"),
                    ],
                ),
            ],
        );
        toolbar.class = "min-w-0 flex-1";
        let filters = render(FilterRegion {
            toolbar: render(toolbar)?,
            from_currency: filter_combobox(
                "ledger-rates-from-filter",
                "from_currency",
                "From currency",
                self.filter("from_currency"),
                "All from currencies",
                self.currencies.choices(),
            )?,
            to_currency: filter_combobox(
                "ledger-rates-to-filter",
                "to_currency",
                "To currency",
                self.filter("to_currency"),
                "All to currencies",
                self.currencies.choices(),
            )?,
        })?;
        body.push(&filters);

        if self.rates.is_empty() {
            let empty = if filters_set {
                EmptyState::missing(
                    "No matching exchange rates",
                    "Clear a filter or record a rate for this selection.",
                )
                .id("exchange-rates-empty-filtered")
                .action(render(Button {
                    id: "exchange-rates-clear-filters",
                    button_type: "button",
                    event: "clear_filters",
                    body: Html::text("Clear filters"),
                    ..Button::default()
                })?)
            } else if !has_active_type {
                let mut actions = render(Button {
                    id: "exchange-rates-go-types",
                    href: &params::address(PATH, &HashMap::from([("tab".into(), "types".into())])),
                    body: Html::text("Go to rate types"),
                    ..Button::default()
                })?;
                if can_manage {
                    actions.push(&render(CreateButton {
                        id: "exchange-rates-empty-add-type-2",
                        noun: "Rate type",
                        event: "open_new_type",
                        ..CreateButton::default()
                    })?);
                }
                EmptyState::missing(
                    "No active rate types",
                    "Activate a rate type or add a new one before recording rates.",
                )
                .id("exchange-rates-empty-inactive-types")
                .action(actions)
            } else {
                let can_sync =
                    self.feed_status.provider_label.is_some() && self.feed_status.rate_type_active;
                let mut action = Html::EMPTY;
                if can_manage {
                    if can_sync {
                        action.push(&render(Button {
                            id: "exchange-rates-empty-sync-now",
                            button_type: "button",
                            event: "sync_rates",
                            working: "Queueing…",
                            body: Html::text("Sync rates now"),
                            ..Button::default()
                        })?);
                    }
                    action.push(&render(CreateButton {
                        id: "exchange-rates-empty-add-rate",
                        noun: "Rate",
                        event: "open_new_rate",
                        ..CreateButton::default()
                    })?);
                }
                EmptyState::missing(
                    "No exchange rates yet",
                    if can_sync {
                        "Record dated rates manually or sync from the configured public feed."
                    } else {
                        "Record dated rates manually."
                    },
                )
                .id("exchange-rates-empty")
                .action(action)
            };
            body.push(&render(empty)?);
            return Ok((body, 0));
        }

        let display = self.pages.display(db, scope).await?;
        let people = self
            .pages
            .people(
                db,
                scope,
                self.rates
                    .iter()
                    .flat_map(|r| [Some(r.recorded_by_user_id), r.recorded_by_impersonator_id]),
            )
            .await?;
        let compact = self.rate_columns.mode() == RowMode::Compact;
        let mut rows = Vec::with_capacity(self.rates.len());
        let mut keys = Vec::with_capacity(self.rates.len());
        for rate in &self.rates {
            keys.push(RowKey(rate.id.to_string()));
            let pair_text = format!("{} → {}", rate.from_currency, rate.to_currency);
            let pair_html = render(PairCell {
                pair: &pair_text,
                badge: if rate.is_current() {
                    Html::EMPTY
                } else {
                    render(Badge::status(BadgeKind::Neutral, "Superseded"))?
                },
            })?;
            let source_main = rate.source.as_deref().unwrap_or("—");
            let source_sub = if compact {
                ""
            } else {
                rate.supersede_reason
                    .as_deref()
                    .or(rate.note.as_deref())
                    .unwrap_or("")
            };
            let source_html = if source_sub.is_empty() {
                Html::text(source_main)
            } else {
                render(TwoLine {
                    main: source_main,
                    sub: source_sub,
                })?
            };
            let who = if rate.recorded_by_user_id == 0 && rate.recorded_by_impersonator_id.is_none()
            {
                "System".to_owned()
            } else {
                people.who(
                    Some(rate.recorded_by_user_id),
                    rate.recorded_by_impersonator_id,
                )
            };
            let when = instant(&display, &rate.recorded_at, &format!("rate-at-{}", rate.id))?;
            let recorded_html = if compact {
                when
            } else {
                let mut cell = when;
                cell.push(&Html::text(&format!(" · {who}")));
                cell
            };
            let mut actions = Html::EMPTY;
            if can_manage && rate.is_current() {
                actions.push(&render(IconButton {
                    id: &format!("rate-supersede-{}", rate.id),
                    event: "open_supersede",
                    name: "id",
                    value: &rate.id.to_string(),
                    ..IconButton::new("pencil", "Supersede rate")
                })?);
            }
            actions.push(&render(IconButton {
                id: &format!("rate-history-{}", rate.id),
                event: "open_history",
                name: "id",
                value: &rate.id.to_string(),
                ..IconButton::new("clock", "View history")
            })?);
            let mut row = FlexRow::new(rate.id.to_string())
                .slot("pair", pair_html)
                .cell("rate_type", Cell::text(&rate.rate_type_name))
                .cell(
                    "effective_date",
                    Cell::date(
                        &rate.effective_date,
                        &dates::display_text(&rate.effective_date),
                    ),
                )
                .slot("rate", figure(&rate.rate)?)
                .slot("source", source_html)
                .slot("recorded", recorded_html);
            row.actions = actions;
            rows.push(row);
        }
        let shown = rows.len();
        self.rate_columns.load(&keys, |k| k.0.clone());
        let mut table = FlexTable::new(
            "ledger-exchange-rates-table",
            self.rate_columns.flex_columns(),
            rows,
        );
        table.actions = true;
        table.caption = "Company exchange rates";
        table.framed = false;
        table.zoom = self.rate_columns.zoom;
        table.suggestions = self.rate_columns.flex_suggestions();
        table.empty = Some(TableEmpty::Content(Html::text(
            "No exchange rates to show.",
        )));
        body.push(&render(Card {
            id: "ledger-exchange-rates-card",
            inner_class: "p-0",
            body: render(table)?,
            ..Card::default()
        })?);
        if let Some((date, id)) = &self.rates_more {
            let mut query = self.query();
            query.insert("after_date".into(), date.clone());
            query.insert("after_id".into(), id.to_string());
            body.push(&render(OlderRates {
                href: params::address(PATH, &query),
            })?);
        }

        body.push(&self.render_lookup_card(db, scope, can_manage).await?);
        Ok((body, shown))
    }

    async fn render_lookup_card(
        &self,
        db: &mut Db,
        scope: &Scope,
        can_manage: bool,
    ) -> Result<Html> {
        let mut fields = currency_control(
            "lookup-from-currency",
            "lookup[from_currency]",
            "From currency",
            false,
            &self.lookup.from_currency,
            &self.currencies,
            Vec::new(),
        )?;
        fields.push(&currency_control(
            "lookup-to-currency",
            "lookup[to_currency]",
            "To currency",
            false,
            &self.lookup.to_currency,
            &self.currencies,
            Vec::new(),
        )?);
        let type_options: Vec<Choice> = self
            .types
            .iter()
            .map(|t| Choice::new(&t.name, &t.code))
            .collect();
        fields.push(&render(
            Field::in_form("lookup", "rate_type")
                .id("lookup-rate-type")
                .label("Rate type")
                .kind(InputKind::Select)
                .value(&self.lookup.rate_type)
                .options(type_options),
        )?);
        fields.push(&render(
            Field::in_form("lookup", "as_of_date")
                .id("lookup-as-of-date")
                .label("As of date")
                .kind(InputKind::Date)
                .value(&self.lookup.as_of_date),
        )?);
        let form = render(Form {
            id: "ledger-rate-lookup-form",
            event: "lookup_change",
            change: true,
            class: "mt-4",
            body: render(LookupGrid { fields })?,
            actions: Html::EMPTY,
        })?;
        let mut card_body = render(SectionHeading {
            id: "ledger-rate-lookup-heading",
            title: "Effective rate check",
            description: "Check which rate applies on a given date.",
            ..SectionHeading::default()
        })?;
        card_body.push(&form);

        let from = self.lookup.from_currency.trim().to_uppercase();
        let to = self.lookup.to_currency.trim().to_uppercase();
        let rt = self.lookup.rate_type.trim().to_ascii_lowercase();
        let as_of = self.lookup.as_of_date.trim();
        if from.len() == 3 && to.len() == 3 && !rt.is_empty() && !as_of.is_empty() {
            let line = match self
                .pages
                .read(
                    db,
                    scope,
                    "finance.ledger.exchange_rate.lookup",
                    json!({
                        "from_currency": from,
                        "to_currency": to,
                        "rate_type": rt,
                        "as_of_date": as_of,
                    }),
                )
                .await?
            {
                Read::Found(v) => {
                    if let Some(found) = view::parse::<LookupResult>(v) {
                        let text = if found.identity {
                            format!(
                                "1 {} = 1 {} (same currency)",
                                found.from_currency, found.to_currency
                            )
                        } else {
                            let label = found.rate_type_name.as_deref().unwrap_or(&found.rate_type);
                            let mut text = format!(
                                "1 {} = {} {} · {label} rate from {}",
                                found.from_currency,
                                found.rate,
                                found.to_currency,
                                dates::display_text(&found.effective_date)
                            );
                            if let Some(source) = &found.source {
                                text.push_str(&format!(" ({source})"));
                            }
                            text
                        };
                        Html::text(&text)
                    } else {
                        Html::EMPTY
                    }
                }
                Read::Refused(msg) => {
                    let mut html = Html::text(&msg);
                    let active_rt = self.types.iter().any(|t| t.code == rt && t.active);
                    if can_manage && from != to && active_rt {
                        html.push(&render(Button {
                            id: "lookup-record-missing",
                            button_type: "button",
                            event: "open_new_rate_from_lookup",
                            body: Html::text("Record this rate"),
                            ..Button::default()
                        })?);
                    }
                    html
                }
                _ => Html::EMPTY,
            };
            if !line.is_empty() {
                card_body.push(&render(LookupLine { body: line })?);
            }
        }
        render(Card {
            id: "ledger-rate-lookup-card",
            class: "mt-4",
            role: "region",
            labelledby: "ledger-rate-lookup-heading",
            body: card_body,
            ..Card::default()
        })
    }

    pub(super) async fn render_types_tab(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        can_manage: bool,
    ) -> Result<(Html, usize)> {
        if self.types.is_empty() {
            let action = if can_manage {
                render(CreateButton {
                    id: "rate-types-empty-add",
                    noun: "Rate type",
                    event: "open_new_type",
                    ..CreateButton::default()
                })?
            } else {
                Html::EMPTY
            };
            return Ok((
                render(
                    EmptyState::missing(
                        "No rate types yet",
                        "Define rate types such as Spot or Closing for this company.",
                    )
                    .id("rate-types-empty")
                    .action(action),
                )?,
                0,
            ));
        }

        let display = self.pages.display(db, scope).await?;
        let people = self
            .pages
            .people(
                db,
                scope,
                self.types
                    .iter()
                    .flat_map(|t| [Some(t.created_by_user_id), t.created_by_impersonator_id]),
            )
            .await?;
        let compact = self.type_columns.mode() == RowMode::Compact;
        let mut rows = Vec::with_capacity(self.types.len());
        let mut keys = Vec::with_capacity(self.types.len());
        for rt in &self.types {
            keys.push(RowKey(rt.id.to_string()));
            let name_key = format!("type-{}-name", rt.id);
            let mut name_field =
                InlineField::new(format!("ledger-{name_key}"), "name", "Edit label", &rt.name)
                    .version(0)
                    .status(self.statuses.get(&name_key));
            name_field.id_value = rt.id.to_string();
            name_field.save_event = "save_type_field".into();
            if !can_manage {
                name_field = name_field.readonly();
            }
            let desc_key = format!("type-{}-description", rt.id);
            let mut desc_field = InlineField::new(
                format!("ledger-{desc_key}"),
                "description",
                "Edit description",
                rt.description.as_deref().unwrap_or(""),
            )
            .version(0)
            .allow_empty()
            .status(self.statuses.get(&desc_key));
            desc_field.id_value = rt.id.to_string();
            desc_field.save_event = "save_type_field".into();
            if !can_manage {
                desc_field = desc_field.readonly();
            }
            let active_html = if can_manage {
                render(Toggle {
                    on: rt.active,
                    label: &format!("{} active", rt.name),
                    id: &format!("ledger-rate-type-{}-active", rt.id),
                    event: "toggle_type",
                    name: "record",
                    value: &format!("{}:{}", rt.id, !rt.active),
                    disabled: false,
                })?
            } else {
                render(Badge::status(
                    if rt.active {
                        BadgeKind::Success
                    } else {
                        BadgeKind::Neutral
                    },
                    if rt.active { "Active" } else { "Inactive" },
                ))?
            };
            let who = people.who(Some(rt.created_by_user_id), rt.created_by_impersonator_id);
            let when = instant(&display, &rt.created_at, &format!("rate-type-at-{}", rt.id))?;
            let created_html = if compact {
                when
            } else {
                let mut cell = when;
                cell.push(&Html::text(&format!(" · {who}")));
                cell
            };
            let row = FlexRow::new(rt.id.to_string())
                .cell("code", Cell::text(&rt.code))
                .slot("name", render(InlineEdit { field: name_field })?)
                .slot("description", render(InlineEdit { field: desc_field })?)
                .slot("active", active_html)
                .slot("created", created_html);
            rows.push(row);
        }
        let shown = rows.len();
        self.type_columns.load(&keys, |k| k.0.clone());
        let mut table = FlexTable::new(
            "ledger-exchange-rate-types-table",
            self.type_columns.flex_columns(),
            rows,
        );
        table.caption = "Exchange rate types";
        table.framed = false;
        table.zoom = self.type_columns.zoom;
        table.suggestions = self.type_columns.flex_suggestions();
        table.empty = Some(TableEmpty::Content(Html::text("No rate types to show.")));
        let card = render(Card {
            id: "ledger-exchange-rate-types-card",
            inner_class: "p-0",
            body: render(table)?,
            ..Card::default()
        })?;
        Ok((card, shown))
    }
}
