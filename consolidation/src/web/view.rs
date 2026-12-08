//! The Consolidation page's markup: one card per group, its members as
//! read-first facts, and the create, add and remove dialogs.
use super::{alert_html, render, shown_date, Dialog, Screen};
use askama::Template;
use bilibi_database::Error;
use bilibi_ui::{
    BadgeKind, BuiltinColumn, Button, ButtonVariant, Card, Choice, Combobox, ConfirmDialog,
    EmptyState, Field, FlexRow, FlexTable, Form, Header, Html, IconButton, InlineChoice,
    InlineEdit, InlineField, InputKind, ListColumns, Modal, Toggle,
};
use serde_json::Value;

fn text_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn id_of(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn method_label(text: &str) -> &str {
    match text {
        "full" => "Full consolidation",
        "equity" => "Equity accounted",
        other => other,
    }
}

fn method_choices() -> Vec<Choice> {
    vec![
        Choice::new("Full consolidation", "full"),
        Choice::new("Equity accounted", "equity"),
    ]
}

fn company_choices(companies: &[Value]) -> Vec<Choice> {
    companies
        .iter()
        .map(|company| {
            let choice = Choice::new(text_of(company, "name"), id_of(company, "id").to_string());
            if company["archived"].as_bool() == Some(true) {
                choice.detail("archived")
            } else {
                choice
            }
        })
        .collect()
}

impl Screen {
    pub(super) fn page(&self) -> Result<Html, Error> {
        let header = Header {
            title: Html::text("Consolidation"),
            subtitle: "Groups of companies reported as one",
            actions: if self.can_manage {
                render(Button {
                    id: "consolidation-new-group",
                    button_type: "button",
                    event: "new_group",
                    variant: ButtonVariant::Primary,
                    body: Html::text("New group"),
                    ..Button::default()
                })?
            } else {
                Html::EMPTY
            },
            ..Header::default()
        };
        let mut body = render(header)?;
        if self.groups.is_empty() {
            let reason = if self.can_manage {
                "A group holds the companies you report as one, with each member's ownership share and consolidation method. Create one to start."
            } else {
                "A group holds the companies you report as one. Someone who manages consolidation must create one."
            };
            let mut empty = EmptyState::missing("No consolidation group yet.", reason)
                .id("consolidation-empty");
            if self.can_manage {
                empty = empty.action(render(Button {
                    id: "consolidation-empty-new",
                    button_type: "button",
                    event: "new_group",
                    variant: ButtonVariant::Primary,
                    body: Html::text("Create a consolidation group"),
                    ..Button::default()
                })?);
            }
            body.push(&render(empty)?);
        }
        for group in &self.groups {
            body.push(&self.group_card(group)?);
        }
        if let Some(dialog) = &self.dialog {
            body.push(&match dialog {
                Dialog::NewGroup => self.new_group_dialog()?,
                Dialog::AddMember { .. } => self.add_member_dialog()?,
                Dialog::RemoveMember { company_name, .. } => render(ConfirmDialog {
                    id: "consolidation-remove-modal",
                    consequence: "Remove this company from the group?",
                    detail: company_name,
                    confirm: "Remove",
                    working: "Removing…",
                    confirm_event: "remove_member",
                    cancel_event: "cancel_dialog",
                })?,
            });
        }
        Ok(body)
    }

    fn group_card(&self, group: &Value) -> Result<Html, Error> {
        let id = id_of(group, "id");
        let name = text_of(group, "name");
        let parent = text_of(group, "parent_label");
        let members = group["members"].as_array().cloned().unwrap_or_default();
        let adjustment = group["adjustment_company_id"].as_i64();
        let mut body = Html::raw(format!(
            "<p class=\"text-sm text-ink-muted\">Parent label: <span class=\"font-medium text-ink\">{}</span></p>",
            Html::text(&parent)
        ));
        let member_count = format!(
            "{} member{}",
            members.len(),
            if members.len() == 1 { "" } else { "s" }
        );
        let mut line = Html::text(&member_count);
        if adjustment.is_some() {
            line.push(&Html::text(" · one adjustment company"));
        }
        body.push(&bilibi_ui::status_badge(BadgeKind::Neutral, line.as_str()));
        body.push(&self.members_table(id, &members)?);
        if self.can_manage {
            let group_value = id.to_string();
            body.push(&render(Button {
                id: &format!("consolidation-add-{id}"),
                button_type: "button",
                event: "add_member",
                name: "group",
                value: &group_value,
                body: Html::text("Add member"),
                ..Button::default()
            })?);
        }
        render(Card {
            id: &format!("consolidation-group-{id}"),
            title: &name,
            body,
            ..Card::default()
        })
    }

    fn members_table(&self, group_id: i64, members: &[Value]) -> Result<Html, Error> {
        let columns = ListColumns::mount(
            &format!("consolidation-members-{group_id}"),
            vec![
                BuiltinColumn::new("company", "Company"),
                BuiltinColumn::new("method", "Method"),
                BuiltinColumn::new("share", "Share"),
                BuiltinColumn::new("effective", "Effective from"),
                BuiltinColumn::new("adjustment", "Adjustment company"),
                BuiltinColumn::new("actions", "Actions"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let rows: Vec<FlexRow> = members
            .iter()
            .map(|member| self.member_row(member))
            .collect::<Result<_, _>>()?;
        let table_id = format!("consolidation-members-{group_id}");
        let mut table = FlexTable::new(&table_id, columns.flex_columns(), rows);
        table.caption = "Member companies";
        table.framed = false;
        table.empty = Some(bilibi_ui::TableEmpty::Content(Html::text(
            "No company is a member yet.",
        )));
        render(table)
    }

    fn member_row(&self, member: &Value) -> Result<FlexRow, Error> {
        let id = id_of(member, "id");
        let company = text_of(member, "company_name");
        let archived = member["company_archived"].as_bool() == Some(true);
        let method = text_of(member, "method");
        let method_shown = method_label(&method).to_string();
        let share = text_of(member, "share");
        let effective = text_of(member, "effective_from");
        let adjustment = member["adjustment"].as_bool() == Some(true);
        let company_text = if archived {
            format!("{company} (archived)")
        } else {
            company
        };
        let mut row =
            FlexRow::new(id.to_string()).cell("company", bilibi_ui::Cell::text(company_text));
        row.slots.insert(
            "method".into(),
            self.inline_choice(
                id,
                "method",
                "Consolidation method",
                &method_shown,
                method,
                method_choices(),
            )?,
        );
        row.slots.insert(
            "share".into(),
            self.inline_text(id, "share", "Ownership share (%)", &share, None)?,
        );
        row.slots.insert(
            "effective".into(),
            self.inline_text(
                id,
                "effective_from",
                "Effective from",
                &effective,
                Some(("date", shown_date(&effective))),
            )?,
        );
        row.slots.insert(
            "adjustment".into(),
            render(Toggle {
                on: adjustment,
                label: "Adjustment company",
                id: &format!("consolidation-{id}-adjustment"),
                event: "save_adjustment",
                name: "member",
                value: &format!("{id}:{}", !adjustment),
                disabled: !self.can_manage,
            })?,
        );
        let member_value = id.to_string();
        row.slots.insert(
            "actions".into(),
            if self.can_manage {
                render(IconButton {
                    id: &format!("consolidation-{id}-remove"),
                    title: "Remove from group",
                    button_type: "button",
                    event: "ask_remove_member",
                    name: "member",
                    value: &member_value,
                    ..IconButton::new("delete", "Remove member")
                })?
            } else {
                Html::EMPTY
            },
        );
        Ok(row)
    }

    fn inline_field(&self, member_id: i64, field: &str, label: &str, value: &str) -> InlineField {
        let key = format!("member-{member_id}-{field}");
        let mut inline = InlineField::new(format!("consolidation-{key}"), field, label, value)
            .version(0)
            .status(self.statuses.get(&key));
        inline.save_event = "save_member".into();
        inline.id_value = member_id.to_string();
        if !self.can_manage {
            inline = inline.readonly();
        }
        inline
    }

    fn inline_text(
        &self,
        member_id: i64,
        field: &str,
        label: &str,
        value: &str,
        typed: Option<(&'static str, String)>,
    ) -> Result<Html, Error> {
        let mut inline = self.inline_field(member_id, field, label, value);
        if let Some((kind, shown)) = typed {
            inline = inline.input_type(kind).display_value(shown);
        }
        render(InlineEdit { field: inline })
    }

    fn inline_choice(
        &self,
        member_id: i64,
        field: &str,
        label: &str,
        shown: &str,
        value: String,
        options: Vec<Choice>,
    ) -> Result<Html, Error> {
        let inline = self.inline_field(member_id, field, label, &value);
        let editor = Combobox::new(
            format!("consolidation-member-{member_id}-{field}-input"),
            field,
        )
        .aria_label(label)
        .wrapper_class("mb-0")
        .value(value)
        .options(options);
        render(InlineChoice {
            field: inline,
            display: Html::text(shown),
            editor: render(editor)?,
        })
    }

    fn new_group_dialog(&self) -> Result<Html, Error> {
        let mut fields = render(
            Field::in_form("group", "name")
                .label("Group name")
                .value(&self.draft.name)
                .hint("For example, the group's short name.")
                .errors(self.field_errors.get("name").cloned().into_iter().collect()),
        )?;
        fields.push(&render(
            Field::in_form("group", "parent_label")
                .label("Parent label")
                .value(&self.draft.parent_label)
                .hint("The top of the reporting tree, for example SBG CONSO.")
                .errors(
                    self.field_errors
                        .get("parent_label")
                        .cloned()
                        .into_iter()
                        .collect(),
                ),
        )?);
        let mut body = alert_html("consolidation-new-group-alert", &self.alert)?;
        body.push(&fields);
        let form = Form {
            id: "consolidation-new-group-form",
            event: "create_group",
            change: false,
            class: "mt-4",
            body,
            actions: self.dialog_actions("consolidation-new-group-cancel", "Create group")?,
        };
        render(Modal {
            id: "consolidation-new-group-modal",
            title: "New consolidation group",
            description: "A group of companies of this tenant, reported as one.",
            cancel_event: "cancel_dialog",
            body: render(form)?,
            ..Modal::default()
        })
    }

    fn add_member_dialog(&self) -> Result<Html, Error> {
        let group_id = self.draft.group_id.unwrap_or(0);
        let mut fields = Html::raw(format!(
            "<input type=\"hidden\" name=\"member[group_id]\" value=\"{group_id}\">"
        ));
        fields.push(&render(
            Combobox::new("consolidation-member-company", "member[company_id]")
                .label("Company *")
                .aria_label("Company")
                .value(&self.draft.company_id)
                .options(company_choices(&self.companies))
                .errors(
                    self.field_errors
                        .get("company_id")
                        .cloned()
                        .into_iter()
                        .collect(),
                )
                .hint("Any company of this tenant, including an archived one."),
        )?);
        fields.push(&render(
            Combobox::new("consolidation-member-method", "member[method]")
                .label("Method *")
                .aria_label("Method")
                .value(&self.draft.method)
                .options(method_choices())
                .errors(
                    self.field_errors
                        .get("method")
                        .cloned()
                        .into_iter()
                        .collect(),
                )
                .hint("Full consolidation adds all of the company's figures, so its share is 100; equity accounting brings an associate in through share of results."),
        )?);
        fields.push(&render(
            Field::in_form("member", "share")
                .kind(InputKind::Number)
                .label("Ownership share (%) *")
                .value(&self.draft.share)
                .hint("100 for full consolidation. For an associate, above 0 and at most 100, with up to 4 decimal places.")
                .errors(
                    self.field_errors
                        .get("share")
                        .cloned()
                        .into_iter()
                        .collect(),
                ),
        )?);
        fields.push(&render(
            Field::in_form("member", "effective_from")
                .kind(InputKind::Date)
                .label("Effective from *")
                .value(&self.draft.effective_from)
                .hint("The date this company joins the group.")
                .errors(
                    self.field_errors
                        .get("effective_from")
                        .cloned()
                        .into_iter()
                        .collect(),
                ),
        )?);
        fields.push(&render(
            Field::in_form("member", "adjustment")
                .kind(InputKind::Switch)
                .label("Adjustment company")
                .value(if self.draft.adjustment { "true" } else { "false" })
                .hint("The fully consolidated member that holds eliminations and group adjustments. A group has at most one.")
                .errors(
                    self.field_errors
                        .get("adjustment")
                        .cloned()
                        .into_iter()
                        .collect(),
                ),
        )?);
        let mut body = alert_html("consolidation-member-alert", &self.alert)?;
        body.push(&fields);
        let form = Form {
            id: "consolidation-member-form",
            event: "submit_member",
            change: false,
            class: "mt-4",
            body,
            actions: self.dialog_actions("consolidation-member-cancel", "Add member")?,
        };
        render(Modal {
            id: "consolidation-member-modal",
            title: "Add a group member",
            description:
                "The company keeps its own books; the group only records how it is consolidated.",
            cancel_event: "cancel_dialog",
            body: render(form)?,
            ..Modal::default()
        })
    }

    fn dialog_actions(&self, cancel_id: &str, primary: &str) -> Result<Html, Error> {
        let mut buttons = render(Button {
            id: cancel_id,
            button_type: "button",
            event: "cancel_dialog",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        buttons.push(&render(Button {
            id: &format!("{cancel_id}-submit"),
            button_type: "submit",
            variant: ButtonVariant::Primary,
            body: Html::text(primary),
            ..Button::default()
        })?);
        render(Actions { buttons })
    }
}

#[derive(Template)]
#[template(
    source = r#"<div class="flex w-full flex-wrap justify-end gap-2">{{ buttons|safe }}</div>"#,
    ext = "html"
)]
struct Actions {
    buttons: Html,
}
