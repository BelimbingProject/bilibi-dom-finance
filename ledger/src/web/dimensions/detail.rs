//! Analytical dimension detail page (`/finance/ledger/dimensions/{id}`):
//! inline-editable overview facts, dimension values list with inline edit and
//! active toggles, and account requirement rules with create/edit/delete.
use super::dialogs::{
    delete_rule_confirm, requirement_badge, rule_modal, rule_target_label, value_modal,
    DimensionDetailData, DimensionRuleRow, RuleDraft, ValueDraft,
};
use super::INDEX;
use crate::web::{
    event_type, figure, instant, no_company, render, shell, unavailable, view, Flash, Pages, Read,
};
use crate::MANAGE_DIMENSIONS;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Alert, BackLink, Badge, BadgeKind, BuiltinColumn, Card, Cell, CommitStates,
    CreateButton, EmptyState, Fact, Facts, FlexRow, FlexTable, Header, Html, IconButton, IconKind,
    InlineEdit, InlineField, ListColumns, PageVariant, RowMode, SectionHeading, StatusKind,
    TableEmpty, Toggle,
};
use serde_json::{json, Value};

#[derive(askama::Template)]
#[template(
    source = r#"<div class="space-y-4">{{ sections|safe }}</div>"#,
    ext = "html"
)]
struct DetailStack {
    sections: Html,
}

#[derive(askama::Template)]
#[template(source = r#"<div>{{ body|safe }}</div>"#, ext = "html")]
struct SectionBlock {
    body: Html,
}

struct RowKey(String);

pub(crate) struct DimensionDetail {
    pub(super) pages: Pages,
    pub(super) id: i64,
    data: Option<DimensionDetailData>,
    value_columns: ListColumns,
    rule_columns: ListColumns,
    pub(super) value_draft: Option<ValueDraft>,
    pub(super) rule_draft: Option<RuleDraft>,
    pub(super) deleting_rule: Option<DimensionRuleRow>,
    pub(super) statuses: CommitStates,
    pub(super) flash: Flash,
}

impl DimensionDetail {
    pub(crate) fn new(pages: Pages, id: i64) -> Result<Self> {
        Ok(Self {
            pages,
            id,
            data: None,
            value_columns: ListColumns::mount(
                "ledger-dimension-values",
                vec![
                    BuiltinColumn::new("code", "Code"),
                    BuiltinColumn::new("name", "Label"),
                    BuiltinColumn::new("description", "Description"),
                    BuiltinColumn::new("active", "Active"),
                    BuiltinColumn::new("created", "Created"),
                ],
            )
            .map_err(|_| Error::Internal)?,
            rule_columns: ListColumns::mount(
                "ledger-dimension-rules",
                vec![
                    BuiltinColumn::new("target", "Applies to"),
                    BuiltinColumn::new("requirement", "Requirement"),
                    BuiltinColumn::new("priority", "Priority"),
                ],
            )
            .map_err(|_| Error::Internal)?,
            value_draft: None,
            rule_draft: None,
            deleting_rule: None,
            statuses: CommitStates::default(),
            flash: Flash::default(),
        })
    }

    async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<Option<Read>> {
        match self
            .pages
            .read(
                db,
                scope,
                "finance.ledger.dimension.get",
                json!({"dimension_id": self.id}),
            )
            .await?
        {
            Read::Found(v) => {
                self.data = view::parse(v);
                Ok(None)
            }
            other => {
                self.data = None;
                Ok(Some(other))
            }
        }
    }

    fn back_link() -> Result<Html> {
        render(BackLink {
            href: INDEX,
            id: "ledger-dimension-back",
            title: "Back to analytical dimensions",
            ..BackLink::default()
        })
    }

    async fn view(&mut self, db: &mut Db, scope: &Scope) -> Result<LiveBody> {
        let Some(_) = Pages::company(scope) else {
            let mut page = render(Header {
                title: Html::text("Analytical dimension"),
                actions: Self::back_link()?,
                ..Header::default()
            })?;
            page.push(&no_company("ledger-dimension-no-company")?);
            return Ok(LiveBody {
                html: shell("ledger-dimension", PageVariant::Detail, &self.flash, page)?,
                ..LiveBody::default()
            });
        };

        let company_name = self.pages.company_name(db, scope).await?;
        let can_manage = self.pages.allowed(db, scope, MANAGE_DIMENSIONS).await?;
        if let Some(refused) = self.load(db, scope).await? {
            let mut page = render(Header {
                title: Html::text("Analytical dimension"),
                subtitle: &company_name,
                actions: Self::back_link()?,
                ..Header::default()
            })?;
            let missing = match refused {
                Read::Refused(_) => render(
                    EmptyState::missing(
                        "This analytical dimension does not exist",
                        "It may belong to another company. Go back to analytical dimensions.",
                    )
                    .id("ledger-dimension-missing"),
                )?,
                other => unavailable(
                    "ledger-dimension-refused",
                    "this analytical dimension",
                    &other,
                )?,
            };
            page.push(&missing);
            return Ok(LiveBody {
                html: shell("ledger-dimension", PageVariant::Detail, &self.flash, page)?,
                ..LiveBody::default()
            });
        }

        let Some(data) = self.data.clone() else {
            let mut page = render(Header {
                title: Html::text("Analytical dimension"),
                subtitle: &company_name,
                actions: Self::back_link()?,
                ..Header::default()
            })?;
            page.push(&render(
                EmptyState::missing(
                    "This analytical dimension does not exist",
                    "Go back to analytical dimensions.",
                )
                .id("ledger-dimension-missing"),
            )?);
            return Ok(LiveBody {
                html: shell("ledger-dimension", PageVariant::Detail, &self.flash, page)?,
                ..LiveBody::default()
            });
        };

        let dim = &data.dimension;
        let display = self.pages.display(db, scope).await?;
        let mut person_ids = vec![Some(dim.created_by_user_id), dim.created_by_impersonator_id];
        for v in &data.values {
            person_ids.push(Some(v.created_by_user_id));
            person_ids.push(v.created_by_impersonator_id);
        }
        let people = self.pages.people(db, scope, person_ids).await?;

        let mut page = render(Header {
            title: Html::text(&dim.name),
            subtitle: &company_name,
            actions: Self::back_link()?,
            ..Header::default()
        })?;
        page.push(&render(crate::web::Announce {
            kind: crate::MODULE,
            record_id: &format!("dimension:{}", dim.id),
        })?);

        let mut sections = render(Alert {
            id: "ledger-dimension-catalog-notice",
            kind: StatusKind::Info,
            body: Html::text(
                "Posting lines can carry one active value of each dimension. Requirement rules are checked when the line posts. A reversal keeps the original values.",
            ),
            ..Alert::default()
        })?;

        // 1. Overview card
        let mut name_field = InlineField::new("ledger-dimension-name", "name", "Label", &dim.name)
            .version(0)
            .status(self.statuses.get("dim-name"));
        name_field.id_value = dim.id.to_string();
        name_field.save_event = "save_dimension_field".into();
        if !can_manage {
            name_field = name_field.readonly();
        }
        let mut desc_field = InlineField::new(
            "ledger-dimension-description",
            "description",
            "Description",
            dim.description.as_deref().unwrap_or(""),
        )
        .version(0)
        .allow_empty()
        .status(self.statuses.get("dim-description"));
        desc_field.id_value = dim.id.to_string();
        desc_field.save_event = "save_dimension_field".into();
        if !can_manage {
            desc_field = desc_field.readonly();
        }
        let active_fact = if can_manage {
            render(Toggle {
                on: dim.is_active,
                label: &format!("{} active", dim.name),
                id: "ledger-dimension-detail-active",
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
        let mut created_fact = instant(&display, &dim.created_at, "ledger-dimension-created-at")?;
        created_fact.push(&Html::text(&format!(
            " · {}",
            people.who(Some(dim.created_by_user_id), dim.created_by_impersonator_id)
        )));

        let mut overview = render(SectionHeading {
            id: "ledger-dimension-overview-heading",
            title: "Dimension details",
            ..SectionHeading::default()
        })?;
        overview.push(&render(Facts {
            id: "ledger-dimension-facts",
            items: vec![
                Fact {
                    title: "Code",
                    id: "ledger-dimension-fact-code",
                    value: Html::text(&dim.code),
                },
                Fact {
                    title: "Label",
                    id: "ledger-dimension-fact-name",
                    value: render(InlineEdit { field: name_field })?,
                },
                Fact {
                    title: "Description",
                    id: "ledger-dimension-fact-description",
                    value: render(InlineEdit { field: desc_field })?,
                },
                Fact {
                    title: "Active",
                    id: "ledger-dimension-fact-active",
                    value: active_fact,
                },
                Fact {
                    title: "Created",
                    id: "ledger-dimension-fact-created",
                    value: created_fact,
                },
            ],
        })?);
        sections.push(&render(Card {
            id: "ledger-dimension-overview-card",
            role: "region",
            labelledby: "ledger-dimension-overview-heading",
            body: overview,
            ..Card::default()
        })?);

        // 2. Values section
        let add_value_btn = if can_manage && dim.is_active {
            render(CreateButton {
                id: "ledger-dimension-add-value",
                noun: "Value",
                event: "open_new_value",
                ..CreateButton::default()
            })?
        } else {
            Html::EMPTY
        };
        let mut values_section = render(SectionHeading {
            id: "ledger-dimension-values-heading",
            title: "Values",
            count: Some(data.values.len()),
            description: "Codes are permanent and never deleted. Deactivating a value stops it being chosen on a new posting. A reversal keeps a value that was active when the original line posted.",
            actions: add_value_btn,
            ..SectionHeading::default()
        })?;
        if data.values.is_empty() {
            let empty_hint = if dim.is_active {
                "Add a code such as a department or a project. Posting lines can carry one active value."
            } else {
                "Activate this dimension before adding values."
            };
            let action = if can_manage && dim.is_active {
                render(CreateButton {
                    id: "ledger-dimension-values-empty-add",
                    noun: "Value",
                    event: "open_new_value",
                    ..CreateButton::default()
                })?
            } else {
                Html::EMPTY
            };
            values_section.push(&render(Card {
                id: "ledger-dimension-values-card",
                body: render(
                    EmptyState::missing("No values yet", empty_hint)
                        .id("ledger-dimension-values-empty")
                        .action(action),
                )?,
                ..Card::default()
            })?);
        } else {
            let compact = self.value_columns.mode() == RowMode::Compact;
            let mut rows = Vec::with_capacity(data.values.len());
            let mut keys = Vec::with_capacity(data.values.len());
            for val in &data.values {
                keys.push(RowKey(val.id.to_string()));
                let name_key = format!("val-{}-name", val.id);
                let mut v_name = InlineField::new(
                    format!("ledger-{name_key}"),
                    "name",
                    "Edit label",
                    &val.name,
                )
                .version(0)
                .status(self.statuses.get(&name_key));
                v_name.id_value = val.id.to_string();
                v_name.save_event = "save_dimension_value_field".into();
                if !can_manage {
                    v_name = v_name.readonly();
                }
                let desc_key = format!("val-{}-description", val.id);
                let mut v_desc = InlineField::new(
                    format!("ledger-{desc_key}"),
                    "description",
                    "Edit description",
                    val.description.as_deref().unwrap_or(""),
                )
                .version(0)
                .allow_empty()
                .status(self.statuses.get(&desc_key));
                v_desc.id_value = val.id.to_string();
                v_desc.save_event = "save_dimension_value_field".into();
                if !can_manage {
                    v_desc = v_desc.readonly();
                }
                let active_html = if can_manage {
                    render(Toggle {
                        on: val.is_active,
                        label: &format!("{} active", val.name),
                        id: &format!("ledger-dim-value-{}-active", val.id),
                        event: "toggle_dimension_value",
                        name: "record",
                        value: &format!("{}:{}", val.id, !val.is_active),
                        disabled: false,
                    })?
                } else {
                    render(Badge::status(
                        if val.is_active {
                            BadgeKind::Success
                        } else {
                            BadgeKind::Neutral
                        },
                        if val.is_active { "Active" } else { "Inactive" },
                    ))?
                };
                let who = people.who(Some(val.created_by_user_id), val.created_by_impersonator_id);
                let when = instant(&display, &val.created_at, &format!("dim-val-at-{}", val.id))?;
                let created_html = if compact {
                    when
                } else {
                    let mut c = when;
                    c.push(&Html::text(&format!(" · {who}")));
                    c
                };
                rows.push(
                    FlexRow::new(val.id.to_string())
                        .cell("code", Cell::text(&val.code))
                        .slot("name", render(InlineEdit { field: v_name })?)
                        .slot("description", render(InlineEdit { field: v_desc })?)
                        .slot("active", active_html)
                        .slot("created", created_html),
                );
            }
            self.value_columns.load(&keys, |k| k.0.clone());
            let mut table = FlexTable::new(
                "ledger-dimension-values-table",
                self.value_columns.flex_columns(),
                rows,
            );
            table.caption = "Dimension values";
            table.framed = false;
            table.zoom = self.value_columns.zoom;
            table.suggestions = self.value_columns.flex_suggestions();
            table.add_query = &self.value_columns.add_query;
            table.empty = Some(TableEmpty::Content(Html::text("No values yet.")));
            values_section.push(&render(Card {
                id: "ledger-dimension-values-card",
                inner_class: "p-0",
                body: render(table)?,
                ..Card::default()
            })?);
        }
        sections.push(&render(SectionBlock {
            body: values_section,
        })?);

        // 3. Account rules section
        let add_rule_btn = if can_manage && dim.is_active {
            render(CreateButton {
                id: "ledger-dimension-add-rule",
                noun: "Rule",
                event: "open_new_rule",
                ..CreateButton::default()
            })?
        } else {
            Html::EMPTY
        };
        let mut rules_section = render(SectionHeading {
            id: "ledger-dimension-rules-heading",
            title: "Account rules",
            count: Some(data.rules.len()),
            description: "Say whether this dimension is required, optional or forbidden by account type or code range. Higher priority wins. The rule is checked when a line posts.",
            actions: add_rule_btn,
            ..SectionHeading::default()
        })?;
        if data.rules.is_empty() {
            let empty_hint = if dim.is_active {
                "Without a rule, this dimension defaults to optional in account rule previews."
            } else {
                "Activate this dimension before adding account rules."
            };
            let action = if can_manage && dim.is_active {
                render(CreateButton {
                    id: "ledger-dimension-rules-empty-add",
                    noun: "Rule",
                    event: "open_new_rule",
                    ..CreateButton::default()
                })?
            } else {
                Html::EMPTY
            };
            rules_section.push(&render(Card {
                id: "ledger-dimension-rules-card",
                body: render(
                    EmptyState::missing("No account rules yet", empty_hint)
                        .id("ledger-dimension-rules-empty")
                        .action(action),
                )?,
                ..Card::default()
            })?);
        } else {
            let mut rows = Vec::with_capacity(data.rules.len());
            let mut keys = Vec::with_capacity(data.rules.len());
            for rule in &data.rules {
                keys.push(RowKey(rule.id.to_string()));
                let mut actions_html = Html::EMPTY;
                if can_manage {
                    actions_html.push(&render(IconButton {
                        id: &format!("ledger-dim-rule-edit-{}", rule.id),
                        title: "Edit rule",
                        event: "open_edit_rule",
                        name: "rule_id",
                        value: &rule.id.to_string(),
                        ..IconButton::new("pencil", "Edit rule")
                    })?);
                    actions_html.push(&render(IconButton {
                        id: &format!("ledger-dim-rule-delete-{}", rule.id),
                        title: "Delete rule",
                        kind: IconKind::Danger,
                        event: "ask_delete_rule",
                        name: "rule_id",
                        value: &rule.id.to_string(),
                        ..IconButton::new("trash", "Delete rule")
                    })?);
                }
                let mut row = FlexRow::new(rule.id.to_string())
                    .cell("target", Cell::text(rule_target_label(rule)))
                    .slot("requirement", requirement_badge(&rule.requirement)?)
                    .slot("priority", figure(&rule.priority.to_string())?);
                row.actions = actions_html;
                rows.push(row);
            }
            self.rule_columns.load(&keys, |k| k.0.clone());
            let mut table = FlexTable::new(
                "ledger-dimension-rules-table",
                self.rule_columns.flex_columns(),
                rows,
            );
            table.actions = can_manage;
            table.caption = "Dimension account rules";
            table.framed = false;
            table.zoom = self.rule_columns.zoom;
            table.suggestions = self.rule_columns.flex_suggestions();
            table.add_query = &self.rule_columns.add_query;
            table.empty = Some(TableEmpty::Content(Html::text("No account rules yet.")));
            rules_section.push(&render(Card {
                id: "ledger-dimension-rules-card",
                inner_class: "p-0",
                body: render(table)?,
                ..Card::default()
            })?);
        }
        sections.push(&render(SectionBlock {
            body: rules_section,
        })?);

        page.push(&render(DetailStack { sections })?);

        if let Some(draft) = &self.value_draft {
            page.push(&value_modal(&company_name, &dim.name, draft)?);
        }
        if let Some(draft) = &self.rule_draft {
            page.push(&rule_modal(&company_name, &dim.name, draft)?);
        }
        if let Some(rule) = &self.deleting_rule {
            page.push(&delete_rule_confirm(&company_name, &dim.name, rule)?);
        }

        Ok(LiveBody {
            html: shell("ledger-dimension", PageVariant::Detail, &self.flash, page)?,
            ..LiveBody::default()
        })
    }
}

impl LiveState<Scope, Error> for DimensionDetail {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match r.input {
                LiveInput::Refresh | LiveInput::Params(_) => {}
                LiveInput::Event(value) => match event_type(value)? {
                    "clear-flash" => self.flash.dismiss(value),
                    "grid" => {
                        let payload = params::string_values_checked(value, params::FIELD_LIMIT)
                            .map_err(Error::refused)?;
                        let _ = self.value_columns.handle(&payload);
                        let _ = self.rule_columns.handle(&payload);
                    }
                    "save_dimension_field" => {
                        self.save_dimension_field(r.db, r.scope, r.credential, value)
                            .await?;
                    }
                    "toggle_dimension" => {
                        self.toggle_dimension(r.db, r.scope, r.credential, value)
                            .await?;
                    }
                    "open_new_value" => {
                        self.value_draft = Some(ValueDraft::default());
                    }
                    "create_dimension_value" => {
                        self.create_value(r.db, r.scope, r.credential, value)
                            .await?;
                    }
                    "save_dimension_value_field" => {
                        self.save_value_field(r.db, r.scope, r.credential, value)
                            .await?;
                    }
                    "toggle_dimension_value" => {
                        self.toggle_value(r.db, r.scope, r.credential, value)
                            .await?;
                    }
                    "open_new_rule" => {
                        self.rule_draft = Some(RuleDraft::fresh());
                    }
                    "open_edit_rule" => {
                        if let Some(id) = value
                            .get("rule_id")
                            .and_then(Value::as_str)
                            .and_then(|s| s.parse::<i64>().ok())
                        {
                            if let Some(rule) = self
                                .data
                                .as_ref()
                                .and_then(|d| d.rules.iter().find(|r| r.id == id))
                            {
                                self.rule_draft = Some(RuleDraft::from_rule(rule));
                            }
                        }
                    }
                    "change_rule_draft" => {
                        self.read_rule_draft(value)?;
                    }
                    "create_dimension_rule" => {
                        self.submit_rule(r.db, r.scope, r.credential, value, false)
                            .await?;
                    }
                    "update_dimension_rule" => {
                        self.submit_rule(r.db, r.scope, r.credential, value, true)
                            .await?;
                    }
                    "ask_delete_rule" => {
                        if let Some(id) = value
                            .get("rule_id")
                            .and_then(Value::as_str)
                            .and_then(|s| s.parse::<i64>().ok())
                        {
                            self.deleting_rule = self
                                .data
                                .as_ref()
                                .and_then(|d| d.rules.iter().find(|r| r.id == id))
                                .cloned();
                        }
                    }
                    "delete_dimension_rule" => {
                        self.delete_rule(r.db, r.scope, r.credential).await?;
                    }
                    "close_modal" => {
                        self.value_draft = None;
                        self.rule_draft = None;
                        self.deleting_rule = None;
                    }
                    _ => {}
                },
            }
            self.view(r.db, r.scope).await
        })
    }
}
