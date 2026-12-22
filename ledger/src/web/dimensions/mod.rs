//! Analytical dimensions catalog page (`/finance/ledger/dimensions`): list
//! company dimensions with search and active/inactive filter, inline on/off
//! toggles, create-dimension modal, and a live account-requirements checker.
pub(super) mod detail;
mod detail_actions;
mod dialogs;

use self::dialogs::{
    account_type_label, dimension_modal, requirement_badge, DimensionDraft, DimensionSummaryRow,
    EvaluationResult,
};
use super::{
    event_type, instant, no_company, render, shell, unavailable, view, Failure, Flash, Pages, Read,
};
use crate::MANAGE_DIMENSIONS;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::FILTERS_FORM,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Alert, Badge, BadgeKind, BuiltinColumn, Card, Cell, Choice, ColumnsOutcome, Combobox,
    CreateButton, EmptyState, Filter, FilterToolbar, FlexRow, FlexTable, Form, Header, Html,
    ListColumns, ListSpec, ListState, PageVariant, RowMode, SectionHeading, StatusKind, TableEmpty,
    Toggle, ToolbarControl,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

pub(super) const INDEX: &str = "/finance/ledger/dimensions";

static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        filters: BTreeMap::from([(
            "status".into(),
            Filter::one_of(&["", "active", "inactive"], ""),
        )]),
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("dimensions list spec")
});

#[derive(askama::Template)]
#[template(
    source = r#"<div class="flex flex-wrap items-center gap-2"><a href="{{ href }}" data-record-link class="font-medium text-link hover:underline">{{ name }}</a></div>"#,
    ext = "html"
)]
struct DimensionLink<'a> {
    href: &'a str,
    name: &'a str,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="mt-3 space-y-2">{{ items|safe }}</div>"#,
    ext = "html"
)]
struct EvalList {
    items: Html,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="flex flex-wrap items-center gap-2 text-sm text-ink"><span class="font-medium">{{ name }}</span><span class="text-xs italic text-ink-muted">{{ code }}</span>{{ badge|safe }}<span class="text-xs text-ink-muted">{{ source }}</span></div>"#,
    ext = "html"
)]
struct EvalRow<'a> {
    name: &'a str,
    code: &'a str,
    badge: Html,
    source: &'a str,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="mt-3 max-w-md">{{ body|safe }}</div>"#,
    ext = "html"
)]
struct EvalPickerWrap {
    body: Html,
}

struct RowKey(String);

pub(super) struct Dimensions {
    pages: Pages,
    list: ListState,
    columns: ListColumns,
    dimensions: Vec<DimensionSummaryRow>,
    accounts: Vec<view::Account>,
    check_account_id: String,
    draft: Option<DimensionDraft>,
    flash: Flash,
}

impl Dimensions {
    pub(super) fn new(pages: Pages, query: &HashMap<String, String>) -> Result<Self> {
        Ok(Self {
            pages,
            list: ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?,
            columns: ListColumns::mount(
                "ledger-dimensions",
                vec![
                    BuiltinColumn::new("code", "Code"),
                    BuiltinColumn::new("name", "Label"),
                    BuiltinColumn::new("description", "Description"),
                    BuiltinColumn::new("values", "Values"),
                    BuiltinColumn::new("rules", "Account rules"),
                    BuiltinColumn::new("active", "Active"),
                    BuiltinColumn::new("created", "Created"),
                ],
            )
            .map_err(|_| Error::Internal)?,
            dimensions: Vec::new(),
            accounts: Vec::new(),
            check_account_id: String::new(),
            draft: None,
            flash: Flash::default(),
        })
    }

    fn filter(&self, key: &str) -> &str {
        self.list.filters.get(key).map_or("", String::as_str)
    }

    async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<Option<Read>> {
        match self
            .pages
            .read(db, scope, "finance.ledger.dimension.list", json!({}))
            .await?
        {
            Read::Found(v) => {
                self.dimensions = view::parse(v["records"].clone()).unwrap_or_default();
            }
            other => return Ok(Some(other)),
        }
        if let Ok(chart) = self.pages.chart(db, scope).await? {
            self.accounts = chart
                .into_iter()
                .filter(|a| a.active && !a.is_group)
                .collect();
        }
        Ok(None)
    }

    fn filtered(&self) -> Vec<&DimensionSummaryRow> {
        let search = self.list.search.trim().to_ascii_lowercase();
        let status = self.filter("status");
        self.dimensions
            .iter()
            .filter(|d| match status {
                "active" => d.is_active,
                "inactive" => !d.is_active,
                _ => true,
            })
            .filter(|d| {
                search.is_empty()
                    || d.code.to_ascii_lowercase().contains(&search)
                    || d.name.to_ascii_lowercase().contains(&search)
                    || d.description
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&search)
            })
            .collect()
    }

    async fn render_checker(&mut self, db: &mut Db, scope: &Scope) -> Result<Html> {
        let has_active_dims = self.dimensions.iter().any(|d| d.is_active);
        if !has_active_dims || self.accounts.is_empty() {
            return Ok(Html::EMPTY);
        }
        let mut options = vec![Choice::new("Choose an account", "")];
        options.extend(self.accounts.iter().map(view::account_choice));
        let mut card_body = render(SectionHeading {
            id: "ledger-dimensions-check-heading",
            title: "Preview account rules",
            description: "Pick an account to preview the requirement each active dimension will check when a line posts.",
            ..SectionHeading::default()
        })?;
        card_body.push(&render(EvalPickerWrap {
            body: render(Form {
                id: "ledger-dimensions-check-form",
                event: "check_account",
                change: true,
                class: "ui-compact-controls",
                body: render(
                    Combobox::new("ledger-dimensions-check-account", "check[account_id]")
                        .label("Account")
                        .placeholder("Choose an account")
                        .wrapper_class("mb-0")
                        .value(&self.check_account_id)
                        .options(options),
                )?,
                actions: Html::EMPTY,
            })?,
        })?);

        if let Ok(account_id) = self.check_account_id.parse::<i64>() {
            if account_id > 0 {
                if let Read::Found(v) = self
                    .pages
                    .read(
                        db,
                        scope,
                        "finance.ledger.dimension.evaluate",
                        json!({"account_id": account_id}),
                    )
                    .await?
                {
                    if let Some(eval) = view::parse::<EvaluationResult>(v) {
                        let mut items = Html::EMPTY;
                        items.push(&Html::text(&format!(
                            "Account {} ({}):",
                            eval.account_code,
                            account_type_label(&eval.account_type)
                        )));
                        for req in &eval.requirements {
                            let source = match req.matched_by.as_deref() {
                                Some("account_code_range") => "Matched by account code range",
                                Some("account_kind") => "Matched by account type",
                                _ => "Default (no matching rule)",
                            };
                            items.push(&render(EvalRow {
                                name: &req.dimension_name,
                                code: &req.dimension_code,
                                badge: requirement_badge(&req.requirement)?,
                                source,
                            })?);
                        }
                        card_body.push(&render(EvalList { items })?);
                    }
                }
            }
        }

        render(Card {
            id: "ledger-dimensions-check-card",
            class: "mt-4",
            role: "region",
            labelledby: "ledger-dimensions-check-heading",
            body: card_body,
            ..Card::default()
        })
    }

    async fn view(&mut self, db: &mut Db, scope: &Scope) -> Result<LiveBody> {
        let Some(_) = Pages::company(scope) else {
            let mut page = render(Header {
                title: Html::text("Analytical dimensions"),
                ..Header::default()
            })?;
            page.push(&no_company("ledger-dimensions-no-company")?);
            return Ok(LiveBody {
                html: shell("ledger-dimensions", PageVariant::List, &self.flash, page)?,
                ..LiveBody::default()
            });
        };

        let company_name = self.pages.company_name(db, scope).await?;
        let can_manage = self.pages.allowed(db, scope, MANAGE_DIMENSIONS).await?;
        if let Some(refused) = self.load(db, scope).await? {
            let mut page = render(Header {
                title: Html::text("Analytical dimensions"),
                subtitle: &company_name,
                ..Header::default()
            })?;
            page.push(&unavailable(
                "ledger-dimensions-refused",
                "analytical dimensions",
                &refused,
            )?);
            return Ok(LiveBody {
                html: shell("ledger-dimensions", PageVariant::List, &self.flash, page)?,
                ..LiveBody::default()
            });
        }

        let header_actions = if can_manage {
            render(CreateButton {
                id: "ledger-dimensions-create",
                noun: "Dimension",
                event: "open_new_dimension",
                ..CreateButton::default()
            })?
        } else {
            Html::EMPTY
        };

        let mut page = render(Header {
            title: Html::text("Analytical dimensions"),
            subtitle: &company_name,
            actions: header_actions,
            ..Header::default()
        })?;

        page.push(&render(Alert {
            id: "ledger-dimensions-catalog-notice",
            kind: StatusKind::Info,
            class: "mb-3",
            body: Html::text(
                "Posting lines can carry one active value of each dimension. Requirement rules are checked when the line posts. A reversal keeps the original values.",
            ),
        })?);

        if self.dimensions.is_empty() {
            let action = if can_manage {
                render(CreateButton {
                    id: "ledger-dimensions-empty-create",
                    noun: "Dimension",
                    event: "open_new_dimension",
                    ..CreateButton::default()
                })?
            } else {
                Html::EMPTY
            };
            page.push(&render(
                EmptyState::missing(
                    "No analytical dimensions yet",
                    "Create a dimension such as Cost center, Department or Project to build the company catalog.",
                )
                .id("ledger-dimensions-empty")
                .action(action),
            )?);
        } else {
            let toolbar = FilterToolbar::new(
                "ledger-dimensions-toolbar",
                vec![
                    ToolbarControl::search(
                        "ledger-dimensions-search",
                        "search",
                        "Search dimensions",
                        &self.list.search,
                        "Search code or label",
                    ),
                    ToolbarControl::select(
                        "ledger-dimensions-status-filter",
                        "status",
                        "Status",
                        self.filter("status"),
                        vec![
                            Choice::new("All statuses", ""),
                            Choice::new("Active", "active"),
                            Choice::new("Inactive", "inactive"),
                        ],
                    ),
                ],
            );
            page.push(&render(toolbar)?);

            let display = self.pages.display(db, scope).await?;
            let filtered = self.filtered();
            let people = self
                .pages
                .people(
                    db,
                    scope,
                    filtered
                        .iter()
                        .flat_map(|d| [Some(d.created_by_user_id), d.created_by_impersonator_id]),
                )
                .await?;
            let compact = self.columns.mode() == RowMode::Compact;
            let mut rows = Vec::with_capacity(filtered.len());
            let mut keys = Vec::with_capacity(filtered.len());
            for dim in &filtered {
                keys.push(RowKey(dim.id.to_string()));
                let href = format!("{INDEX}/{}", dim.id);
                let label_html = render(DimensionLink {
                    href: &href,
                    name: &dim.name,
                })?;
                let values_text = if dim.value_count == dim.active_value_count {
                    format!("{}", dim.value_count)
                } else {
                    format!(
                        "{} active / {} total",
                        dim.active_value_count, dim.value_count
                    )
                };
                let active_html = if can_manage {
                    render(Toggle {
                        on: dim.is_active,
                        label: &format!("{} active", dim.name),
                        id: &format!("ledger-dimension-{}-active", dim.id),
                        event: "toggle_dimension",
                        name: "record",
                        value: &format!("{}:{}", dim.id, !dim.is_active),
                        disabled: false,
                    })?
                } else {
                    render(Badge::status(
                        if dim.is_active {
                            BadgeKind::Success
                        } else {
                            BadgeKind::Neutral
                        },
                        if dim.is_active { "Active" } else { "Inactive" },
                    ))?
                };
                let who = people.who(Some(dim.created_by_user_id), dim.created_by_impersonator_id);
                let when = instant(
                    &display,
                    &dim.created_at,
                    &format!("dimension-at-{}", dim.id),
                )?;
                let created_html = if compact {
                    when
                } else {
                    let mut cell = when;
                    cell.push(&Html::text(&format!(" · {who}")));
                    cell
                };
                rows.push(
                    FlexRow::new(dim.id.to_string())
                        .cell("code", Cell::text(&dim.code))
                        .slot("name", label_html)
                        .cell(
                            "description",
                            Cell::text(dim.description.as_deref().unwrap_or("—")),
                        )
                        .slot("values", super::figure(&values_text)?)
                        .slot("rules", super::figure(&dim.rule_count.to_string())?)
                        .slot("active", active_html)
                        .slot("created", created_html),
                );
            }
            self.columns.load(&keys, |k| k.0.clone());
            let mut table =
                FlexTable::new("ledger-dimensions-table", self.columns.flex_columns(), rows)
                    .phone_columns(&["name", "code", "values", "active"]);
            table.caption = "Analytical dimensions";
            table.framed = false;
            table.zoom = self.columns.zoom;
            table.suggestions = self.columns.flex_suggestions();
            table.empty = Some(TableEmpty::Content(Html::text(
                "No analytical dimensions match these filters.",
            )));
            page.push(&render(Card {
                id: "ledger-dimensions-card",
                inner_class: "p-0",
                body: render(table)?,
                ..Card::default()
            })?);

            let checker = self.render_checker(db, scope).await?;
            if !checker.is_empty() {
                page.push(&checker);
            }
        }

        if let Some(draft) = &self.draft {
            page.push(&dimension_modal(&company_name, draft)?);
        }

        Ok(LiveBody {
            html: shell("ledger-dimensions", PageVariant::List, &self.flash, page)?,
            query: self.list.to_params(),
            ..LiveBody::default()
        })
    }

    async fn submit_create(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let posted = params::form_values_checked(value, "dimension", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        let field = |k: &str| posted.get(k).map_or("", String::as_str).trim().to_owned();
        let mut draft = DimensionDraft {
            code: field("code"),
            name: field("name"),
            description: field("description"),
            refusal: Default::default(),
            notice: String::new(),
        };
        let mut input = json!({
            "code": draft.code,
            "name": draft.name,
        });
        if !draft.description.is_empty() {
            input["description"] = json!(draft.description);
        }
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "create_dimension",
                "finance.ledger.dimension.create",
                input,
            )
            .await?
        {
            Ok(_) => {
                self.flash
                    .success(format!("Created dimension {}.", draft.name));
                self.draft = None;
            }
            Err(Failure::Refused(refusal)) => {
                draft.refusal = refusal;
                self.draft = Some(draft);
            }
            Err(failure) => {
                draft.notice = failure.text("The analytical dimension");
                self.draft = Some(draft);
            }
        }
        Ok(())
    }

    async fn submit_toggle(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let record = value
            .get("record")
            .and_then(Value::as_str)
            .ok_or(Error::Invalid)?;
        let (id_str, active_str) = record.split_once(':').ok_or(Error::Invalid)?;
        let id: i64 = id_str.parse().map_err(|_| Error::Invalid)?;
        let is_active: bool = active_str.parse().map_err(|_| Error::Invalid)?;
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "toggle_dimension",
                "finance.ledger.dimension.update",
                json!({"dimension_id": id, "is_active": is_active}),
            )
            .await?
        {
            Ok(_) => self.flash.success(if is_active {
                "Analytical dimension activated."
            } else {
                "Analytical dimension deactivated."
            }),
            Err(failure) => self.flash.error(failure.text("The analytical dimension")),
        }
        Ok(())
    }
}

impl LiveState<Scope, Error> for Dimensions {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match r.input {
                LiveInput::Refresh => {}
                LiveInput::Params(query) => {
                    self.list =
                        ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?;
                }
                LiveInput::Event(value) => match event_type(value)? {
                    "clear-flash" => self.flash.dismiss(value),
                    "filters" => {
                        let posted =
                            params::form_values_checked(value, FILTERS_FORM, params::FIELD_LIMIT)
                                .map_err(Error::refused)?;
                        self.list.apply_filters(&posted);
                    }
                    "grid" => {
                        let payload = params::string_values_checked(value, params::FIELD_LIMIT)
                            .map_err(Error::refused)?;
                        let _ = self.columns.handle(&payload);
                    }
                    "check_account" => {
                        let posted =
                            params::form_values_checked(value, "check", params::FIELD_LIMIT)
                                .map_err(Error::refused)?;
                        self.check_account_id = posted
                            .get("account_id")
                            .map_or("", String::as_str)
                            .trim()
                            .to_owned();
                    }
                    "open_new_dimension" => {
                        self.draft = Some(DimensionDraft::default());
                    }
                    "close_modal" => {
                        self.draft = None;
                    }
                    "create_dimension" => {
                        self.submit_create(r.db, r.scope, r.credential, value)
                            .await?;
                    }
                    "toggle_dimension" => {
                        self.submit_toggle(r.db, r.scope, r.credential, value)
                            .await?;
                    }
                    _ => {}
                },
            }
            let _ = ColumnsOutcome::Noop;
            self.view(r.db, r.scope).await.map(|b| self.flash.finish(b))
        })
    }
}
