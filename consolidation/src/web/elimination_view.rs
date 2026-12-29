//! The Eliminations page's markup: the adjustment book, its templates, the
//! entries with their filters, and one dialog each for opening the book,
//! editing a template, preparing an entry, repeating a month and confirming a
//! post or reversal.
use super::eliminations::{
    entry_label, id_of, side_label, status_label, text, EliminationDialog, Screen,
};
use super::{alert_html, render};
use askama::Template;
use bilibi_database::Error;
use bilibi_ui::{
    ActionLink, Alert, BackLink, BadgeKind, BuiltinColumn, Button, ButtonVariant, Card, Cell,
    Choice, Combobox, ConfirmDialog, EmptyState, Field, FlexRow, FlexTable, Form, Header, Html,
    IconButton, InputKind, ListColumns, Modal, StatusKind, TableEmpty, Toggle,
};
use serde_json::Value;

impl Screen {
    pub(super) fn page(&self) -> Result<Html, Error> {
        let group = self
            .book
            .as_ref()
            .and_then(|book| book["group_name"].as_str())
            .unwrap_or("Consolidation group")
            .to_owned();
        let subtitle = format!("Elimination entries · {group}");
        let mut back = Html::EMPTY;
        back.push(&render(BackLink {
            href: "/finance/consolidation",
            id: "eliminations-back",
            title: "Back to Consolidation",
            ..BackLink::default()
        })?);
        let mut actions = Html::EMPTY;
        if self.book.is_some() && self.can_manage {
            actions.push(&render(Button {
                id: "eliminations-repeat",
                button_type: "button",
                event: "repeat_dialog",
                body: Html::text("Repeat a month"),
                ..Button::default()
            })?);
        }
        let mut body = render(Header {
            title: Html::text("Eliminations"),
            subtitle: &subtitle,
            title_actions: back,
            actions,
        })?;
        let Some(book) = &self.book else {
            let reason = if self.can_manage {
                "Open the group's adjustment book to keep elimination templates and entries. It belongs to the group's adjustment company."
            } else {
                "Open the group's adjustment book to keep elimination templates and entries. Someone who manages consolidation must open it."
            };
            let mut empty =
                EmptyState::missing("No adjustment book yet.", reason).id("eliminations-empty");
            if self.can_manage {
                empty = empty.action(render(Button {
                    id: "eliminations-open-empty",
                    button_type: "button",
                    event: "open_book_dialog",
                    variant: ButtonVariant::Primary,
                    body: Html::text("Open the adjustment book"),
                    ..Button::default()
                })?);
            }
            body.push(&render(empty)?);
            body.push(&self.dialogs()?);
            return Ok(body);
        };
        body.push(&self.book_card(book)?);
        body.push(&self.templates_card()?);
        body.push(&self.entries_card()?);
        body.push(&self.dialogs()?);
        Ok(body)
    }

    fn book_card(&self, book: &Value) -> Result<Html, Error> {
        let name = text(book, "name");
        let company = text(book, "company_name");
        let currency = text(book, "currency_code");
        let mut body = Html::text(&format!("Owned by {company}. Amounts are in {currency}."));
        body.push(&Html::text(
            " A prepared entry waits for a second person to post it; a posted entry is corrected by a reversing entry.",
        ));
        render(Card {
            id: "eliminations-book",
            title: &name,
            body,
            ..Card::default()
        })
    }

    fn templates_card(&self) -> Result<Html, Error> {
        let columns = ListColumns::mount(
            "elimination-templates",
            vec![
                BuiltinColumn::new("category", "Category"),
                BuiltinColumn::new("pairs", "Account pairs"),
                BuiltinColumn::new("active", "Active"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let rows: Vec<FlexRow> = self
            .templates
            .iter()
            .map(|template| self.template_row(template))
            .collect::<Result<_, _>>()?;
        let mut table = FlexTable::new("elimination-templates", columns.flex_columns(), rows)
            .phone_columns(&["category", "pairs", "active"]);
        table.caption = "Elimination templates";
        table.framed = false;
        table.actions = true;
        table.empty = Some(TableEmpty::Content(Html::text(
            "No template is kept for this book.",
        )));
        let body = render(table)?;
        render(Card {
            id: "eliminations-templates-card",
            title: "Templates",
            body,
            ..Card::default()
        })
    }

    fn template_row(&self, template: &Value) -> Result<FlexRow, Error> {
        let id = id_of(template, "id");
        let mut row =
            FlexRow::new(id.to_string()).cell("category", Cell::text(text(template, "name")));
        row.slots.insert(
            "pairs".into(),
            render(LineList {
                lines: template["lines"]
                    .as_array()
                    .map(|lines| {
                        lines
                            .iter()
                            .map(|line| {
                                format!(
                                    "{} {}",
                                    side_label(&text(line, "side")),
                                    text(line, "account_code")
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            })?,
        );
        let active = template["active"].as_bool().unwrap_or(true);
        row.slots.insert(
            "active".into(),
            render(Toggle {
                on: active,
                label: "Active",
                id: &format!("elimination-{id}-active"),
                event: "save_template",
                name: "toggle",
                value: &format!("{id}:active:{}", !active),
                disabled: !self.can_manage,
            })?,
        );
        let mut actions = Html::EMPTY;
        if self.can_manage {
            actions.push(&render(IconButton {
                id: &format!("elimination-{id}-edit"),
                title: "Edit template",
                button_type: "button",
                event: "edit_template",
                name: "template",
                value: &id.to_string(),
                ..IconButton::new("edit", "Edit template")
            })?);
            actions.push(&render(Button {
                id: &format!("elimination-{id}-prepare"),
                button_type: "button",
                event: "prepare_entry",
                name: "template",
                value: &id.to_string(),
                body: Html::text("Prepare entry"),
                ..Button::default()
            })?);
        }
        row.actions = actions;
        Ok(row)
    }

    fn entries_card(&self) -> Result<Html, Error> {
        let mut body = self.filter_form()?;
        let columns = ListColumns::mount(
            "elimination-entries",
            vec![
                BuiltinColumn::new("month", "Month"),
                BuiltinColumn::new("entry", "Entry"),
                BuiltinColumn::new("lines", "Lines"),
                BuiltinColumn::new("status", "Status"),
                BuiltinColumn::new("total", "Total"),
                BuiltinColumn::new("prepared", "Prepared by"),
                BuiltinColumn::new("posted", "Posted by"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let rows: Vec<FlexRow> = self
            .entries
            .iter()
            .map(|entry| self.entry_row(entry))
            .collect::<Result<_, _>>()?;
        let mut table = FlexTable::new("elimination-entries", columns.flex_columns(), rows)
            .phone_columns(&["month", "entry", "status", "total"]);
        table.caption = "Elimination entries";
        table.framed = false;
        table.actions = true;
        table.empty = Some(TableEmpty::Content(Html::text(
            "Prepare an entry from a template, or repeat last month.",
        )));
        body.push(&render(table)?);
        render(Card {
            id: "eliminations-entries-card",
            title: "Entries",
            body,
            ..Card::default()
        })
    }

    fn filter_form(&self) -> Result<Html, Error> {
        let mut fields = render(
            Field::in_form("filters", "period")
                .kind(InputKind::Month)
                .label("Month")
                .value(&self.draft.filter_month)
                .hint("Leave empty for every month."),
        )?;
        fields.push(&render(
            Combobox::new("elimination-filter-counterpart", "filters[counterpart]")
                .label("Counterpart company")
                .aria_label("Counterpart company")
                .value(&self.draft.filter_counterpart)
                .options(self.company_choices()),
        )?);
        let actions = render(Button {
            id: "elimination-filter-clear",
            button_type: "button",
            event: "clear_filter",
            body: Html::text("Clear"),
            ..Button::default()
        })?;
        render(Form {
            id: "elimination-filter",
            event: "filter",
            change: true,
            body: fields,
            actions: render(Actions { buttons: actions })?,
            ..Form::default()
        })
    }

    fn entry_row(&self, entry: &Value) -> Result<FlexRow, Error> {
        let id = id_of(entry, "id");
        let status = text(entry, "status");
        let mut row = FlexRow::new(id.to_string())
            .cell("month", Cell::text(text(entry, "period_text")))
            .cell("entry", Cell::text(entry_label(entry)))
            .cell("total", Cell::text(text(entry, "total_display")));
        let mut lines: Vec<String> = entry["lines"]
            .as_array()
            .map(|lines| {
                lines
                    .iter()
                    .map(|line| {
                        format!(
                            "{} {} · {} · {}",
                            side_label(&text(line, "side")),
                            text(line, "account_code"),
                            text(line, "counterpart_company_name"),
                            text(line, "amount_display"),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(reversal) = entry["reversal_of_entry_id"].as_i64() {
            lines.push(format!("Reversal of entry #{reversal}"));
        }
        if let Some(reason) = entry["reject_reason"].as_str() {
            lines.push(format!("Discarded: {reason}"));
        }
        row.slots
            .insert("lines".into(), render(LineList { lines })?);
        row.slots.insert(
            "status".into(),
            bilibi_ui::status_badge(
                match status.as_str() {
                    "posted" => BadgeKind::Success,
                    "reversed" | "discarded" => BadgeKind::Warning,
                    _ => BadgeKind::Neutral,
                },
                status_label(&status),
            ),
        );
        row.slots.insert(
            "prepared".into(),
            Html::text(&self.people.who(
                entry["prepared_by"].as_i64(),
                entry["prepared_by_impersonator"].as_i64(),
            )),
        );
        row.slots.insert(
            "posted".into(),
            Html::text(&self.people.who(
                entry["posted_by"].as_i64(),
                entry["posted_by_impersonator"].as_i64(),
            )),
        );
        let mut actions = Html::EMPTY;
        if self.can_approve {
            match status.as_str() {
                "prepared" => {
                    actions.push(&render(Button {
                        id: &format!("elimination-{id}-post"),
                        button_type: "button",
                        event: "ask_post",
                        name: "entry",
                        value: &id.to_string(),
                        body: Html::text("Post"),
                        ..Button::default()
                    })?);
                    actions.push(&render(Button {
                        id: &format!("elimination-{id}-reject"),
                        button_type: "button",
                        event: "ask_reject",
                        name: "entry",
                        value: &id.to_string(),
                        body: Html::text("Discard"),
                        ..Button::default()
                    })?);
                }
                "posted" if entry["reversed_by_entry_id"].is_null() => {
                    actions.push(&render(Button {
                        id: &format!("elimination-{id}-reverse"),
                        button_type: "button",
                        event: "ask_reverse",
                        name: "entry",
                        value: &id.to_string(),
                        body: Html::text("Prepare reversal"),
                        ..Button::default()
                    })?);
                }
                _ => {}
            }
        }
        row.actions = actions;
        Ok(row)
    }

    fn dialogs(&self) -> Result<Html, Error> {
        let Some(dialog) = &self.dialog else {
            return Ok(Html::EMPTY);
        };
        match dialog {
            EliminationDialog::OpenBook => self.open_book_dialog(),
            EliminationDialog::EditTemplate { template_id } => {
                self.edit_template_dialog(*template_id)
            }
            EliminationDialog::Prepare { template_id } => self.prepare_dialog(*template_id),
            EliminationDialog::Repeat => self.repeat_dialog(),
            EliminationDialog::Post { entry_id: _, label } => self.confirm_dialog(
                "elimination-post-modal",
                "Post this elimination entry?",
                label,
                "Post",
                "Posting…",
                "post_entry",
            ),
            EliminationDialog::Reverse { entry_id: _, label } => self.confirm_dialog(
                "elimination-reverse-modal",
                "Prepare a reversal of this posted entry?",
                label,
                "Prepare reversal",
                "Preparing…",
                "reverse_entry",
            ),
            EliminationDialog::Reject { entry_id: _, label } => self.reject_dialog(label),
        }
    }

    fn confirm_dialog(
        &self,
        id: &'static str,
        consequence: &'static str,
        detail: &str,
        confirm: &'static str,
        working: &'static str,
        event: &'static str,
    ) -> Result<Html, Error> {
        let mut body = alert_html(&format!("{id}-alert"), &self.alert)?;
        body.push(&render(ConfirmDialog {
            id,
            consequence,
            detail,
            confirm,
            working,
            confirm_event: event,
            cancel_event: "cancel_dialog",
        })?);
        Ok(body)
    }

    fn reject_dialog(&self, label: &str) -> Result<Html, Error> {
        let mut body = alert_html("elimination-reject-alert", &self.alert)?;
        body.push(&Html::text(label));
        body.push(&render(
            Field::in_form("reject", "reason")
                .label("Reason *")
                .value(&self.draft.reject_reason)
                .hint("Kept with the discarded entry.")
                .errors(self.errors("reject_reason")),
        )?);
        let form = Form {
            id: "elimination-reject-form",
            event: "reject_entry",
            change: false,
            class: "mt-4",
            body,
            actions: self.dialog_actions("elimination-reject-cancel", "Discard entry")?,
        };
        render(Modal {
            id: "elimination-reject-modal",
            title: "Discard this prepared entry?",
            description: "Keeps this entry on record and frees the month for a corrected one.",
            cancel_event: "cancel_dialog",
            body: render(form)?,
            ..Modal::default()
        })
    }

    fn open_book_dialog(&self) -> Result<Html, Error> {
        let mut body = if self.alert.contains("adjustment company") {
            let mut text = Html::text(&self.alert);
            text.push(&Html::text(" "));
            text.push(&render(ActionLink {
                href: "/finance/consolidation",
                body: Html::text("Go to consolidation"),
                ..ActionLink::default()
            })?);
            render(Alert {
                id: "elimination-book-alert",
                kind: StatusKind::Error,
                body: text,
                ..Alert::default()
            })?
        } else {
            alert_html("elimination-book-alert", &self.alert)?
        };
        body.push(&render(
            Field::in_form("book", "name")
                .label("Book name")
                .value(&self.draft.book_name)
                .hint("Example: adjustment company name.")
                .errors(self.errors("name")),
        )?);
        body.push(&render(
            Combobox::new("elimination-book-currency", "book[currency_code]")
                .label("Currency *")
                .aria_label("Currency")
                .value(&self.draft.currency_code)
                .options(self.currency_choices.clone())
                .errors(self.errors("currency_code")),
        )?);
        if self.currency_choices.is_empty() {
            body.push(&render(
                Field::in_form("book", "minor_units")
                    .kind(InputKind::Number)
                    .label("Decimal places")
                    .value(&self.draft.minor_units)
                    .hint("Currency list missing, so enter decimal places from 0 to 4.")
                    .errors(self.errors("minor_units")),
            )?);
        }
        let form = Form {
            id: "elimination-book-form",
            event: "open_book",
            change: false,
            class: "mt-4",
            body,
            actions: self.dialog_actions("elimination-book-cancel", "Open book")?,
        };
        render(Modal {
            id: "elimination-book-modal",
            title: "Open the adjustment book",
            description: "Opens on the adjustment company with nine starter elimination templates.",
            cancel_event: "cancel_dialog",
            body: render(form)?,
            ..Modal::default()
        })
    }

    fn edit_template_dialog(&self, _template_id: i64) -> Result<Html, Error> {
        let mut body = alert_html("elimination-template-alert", &self.alert)?;
        body.push(&render(
            Field::in_form("template", "name")
                .label("Category name")
                .value(&self.draft.template_name)
                .errors(self.errors("name")),
        )?);
        body.push(&render(
            Field::in_form("template", "active")
                .kind(InputKind::Switch)
                .label("Active")
                .value(if self.draft.template_active { "true" } else { "false" })
                .hint("A turned-off template is left out of a repeated month and cannot prepare an entry."),
        )?);
        for (index, line) in self.draft.template_lines.iter().enumerate() {
            body.push(&render(
                Field::in_form("template", &format!("line.{index}.account_code"))
                    .label("Account code")
                    .value(&line.account_code)
                    .errors(self.errors("account_code")),
            )?);
            body.push(&render(
                Combobox::new(
                    format!("elimination-template-{index}-side"),
                    format!("template[line.{index}.side]"),
                )
                .label("Side")
                .aria_label("Side")
                .value(&line.side)
                .options(vec![
                    Choice::new("Debit", "debit"),
                    Choice::new("Credit", "credit"),
                ]),
            )?);
            body.push(&render(
                Combobox::new(
                    format!("elimination-template-{index}-role"),
                    format!("template[line.{index}.role]"),
                )
                .label("Intercompany check")
                .aria_label("Intercompany check role")
                .value(&line.role)
                .options(
                    crate::LineRole::ALL
                        .into_iter()
                        .map(|role| Choice::new(role.label(), role.as_str()))
                        .collect(),
                )
                .hint(
                    "Compares this line as income or expense, receivable or payable, or no pair.",
                ),
            )?);
            body.push(&render(Button {
                id: &format!("elimination-template-{index}-remove"),
                button_type: "button",
                event: "remove_template_line",
                name: "index",
                value: &index.to_string(),
                body: Html::text("Remove line"),
                ..Button::default()
            })?);
        }
        body.push(&render(Button {
            id: "elimination-template-add",
            button_type: "button",
            event: "add_template_line",
            body: Html::text("Add line"),
            ..Button::default()
        })?);
        let form = Form {
            id: "elimination-template-form",
            event: "save_template",
            change: true,
            class: "mt-4",
            body,
            actions: self.dialog_actions("elimination-template-cancel", "Save template")?,
        };
        render(Modal {
            id: "elimination-template-modal",
            title: "Edit elimination template",
            description: "Every company shares one main account code from the group chart.",
            cancel_event: "cancel_dialog",
            body: render(form)?,
            ..Modal::default()
        })
    }

    fn prepare_dialog(&self, template_id: i64) -> Result<Html, Error> {
        let template = self
            .templates
            .iter()
            .find(|t| id_of(t, "id") == template_id);
        let template_lines: Vec<&Value> = template
            .and_then(|t| t["lines"].as_array())
            .map(|lines| lines.iter().collect())
            .unwrap_or_default();
        let mut body = alert_html("elimination-entry-alert", &self.alert)?;
        body.push(&render(
            Field::in_form("entry", "period")
                .kind(InputKind::Month)
                .label("Month *")
                .value(&self.draft.period)
                .hint("The month the elimination belongs to, like 2026-11.")
                .errors(self.errors("period")),
        )?);
        body.push(&render(
            Field::in_form("entry", "description")
                .label("Description *")
                .value(&self.draft.description)
                .errors(self.errors("description")),
        )?);
        for (index, line) in self.draft.entry_lines.iter().enumerate() {
            body.push(&Html::text(&format!("Account {}", line.account_code)));
            body.push(&render(
                Combobox::new(
                    format!("elimination-entry-{index}-counterpart"),
                    format!("entry[line.{index}.counterpart]"),
                )
                .label("Counterpart company *")
                .aria_label("Counterpart company")
                .value(&line.counterpart)
                .options(self.member_choices())
                .hint("The company whose balance this line eliminates.")
                .errors(self.errors("counterpart")),
            )?);
            body.push(&render(
                Combobox::new(
                    format!("elimination-entry-{index}-side"),
                    format!("entry[line.{index}.side]"),
                )
                .label("Side")
                .aria_label("Side")
                .value(&line.side)
                .options(vec![
                    Choice::new("Debit", "debit"),
                    Choice::new("Credit", "credit"),
                ]),
            )?);
            body.push(&render(
                Field::in_form("entry", &format!("line.{index}.amount"))
                    .kind(InputKind::Number)
                    .label("Amount")
                    .value(&line.amount)
                    .hint("Above zero in the book currency (thousands commas accepted).")
                    .errors(self.errors("amount")),
            )?);
            body.push(&render(Button {
                id: &format!("elimination-entry-{index}-remove"),
                button_type: "button",
                event: "remove_entry_line",
                name: "index",
                value: &index.to_string(),
                body: Html::text("Remove line"),
                ..Button::default()
            })?);
        }
        for line in &template_lines {
            let id = id_of(line, "id");
            body.push(&render(Button {
                id: &format!("elimination-entry-add-{id}"),
                button_type: "button",
                event: "add_entry_line",
                name: "template_line",
                value: &id.to_string(),
                body: Html::text(&format!("Add a {} line", text(line, "account_code"))),
                ..Button::default()
            })?);
        }
        let form = Form {
            id: "elimination-entry-form",
            event: "submit_entry",
            change: true,
            class: "mt-4",
            body,
            actions: self.dialog_actions("elimination-entry-cancel", "Prepare entry")?,
        };
        render(Modal {
            id: "elimination-entry-modal",
            title: "Prepare an elimination entry",
            description: "Each line names a counterpart member, and a second person posts it.",
            cancel_event: "cancel_dialog",
            body: render(form)?,
            ..Modal::default()
        })
    }

    fn repeat_dialog(&self) -> Result<Html, Error> {
        let mut body = alert_html("elimination-repeat-alert", &self.alert)?;
        body.push(&render(
            Field::in_form("entry", "period")
                .kind(InputKind::Month)
                .label("Month *")
                .value(&self.draft.period)
                .hint("Copies entries from the latest earlier month, skipping templates already prepared.")
                .errors(self.errors("period")),
        )?);
        let form = Form {
            id: "elimination-repeat-form",
            event: "repeat_month",
            change: false,
            class: "mt-4",
            body,
            actions: self.dialog_actions("elimination-repeat-cancel", "Repeat month")?,
        };
        render(Modal {
            id: "elimination-repeat-modal",
            title: "Repeat a month",
            description: "Copies prepared entries from the latest earlier month.",
            cancel_event: "cancel_dialog",
            body: render(form)?,
            ..Modal::default()
        })
    }

    fn errors(&self, field: &str) -> Vec<String> {
        self.field_errors.get(field).cloned().into_iter().collect()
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

#[derive(Template)]
#[template(
    source = r#"<div class="min-w-0">{% for line in lines %}<div class="text-sm text-ink-muted">{{ line }}</div>{% endfor %}</div>"#,
    ext = "html"
)]
struct LineList {
    lines: Vec<String>,
}
