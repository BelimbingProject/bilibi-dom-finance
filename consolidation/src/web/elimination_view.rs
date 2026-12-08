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
    BackLink, BadgeKind, BuiltinColumn, Button, ButtonVariant, Card, Cell, Choice, Combobox,
    ConfirmDialog, EmptyState, Field, FlexRow, FlexTable, Form, Header, Html, IconButton,
    InputKind, ListColumns, Modal, TableEmpty, Toggle,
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
                BuiltinColumn::new("balances", "Fill from balances"),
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
        let mut body = render(table)?;
        if self.can_manage {
            body.push(&Html::text(
                " A template with Fill from balances lets a line leave its amount blank and take the counterpart company's balance for the month.",
            ));
        }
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
        let pull = template["pull_balances"].as_bool().unwrap_or(false);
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
        row.slots.insert(
            "balances".into(),
            render(Toggle {
                on: pull,
                label: "Fill amounts from member balances",
                id: &format!("elimination-{id}-pull"),
                event: "save_template",
                name: "toggle",
                value: &format!("{id}:pull_balances:{}", !pull),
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
            "No elimination entry yet. Prepare one from a template, or repeat last month.",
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
        row.slots
            .insert("lines".into(), render(LineList { lines })?);
        row.slots.insert(
            "status".into(),
            bilibi_ui::status_badge(
                match status.as_str() {
                    "posted" => BadgeKind::Success,
                    "reversed" => BadgeKind::Warning,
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
                "prepared" => actions.push(&render(Button {
                    id: &format!("elimination-{id}-post"),
                    button_type: "button",
                    event: "ask_post",
                    name: "entry",
                    value: &id.to_string(),
                    body: Html::text("Post"),
                    ..Button::default()
                })?),
                "posted" => actions.push(&render(Button {
                    id: &format!("elimination-{id}-reverse"),
                    button_type: "button",
                    event: "ask_reverse",
                    name: "entry",
                    value: &id.to_string(),
                    body: Html::text("Reverse"),
                    ..Button::default()
                })?),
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
            EliminationDialog::Post { entry_id: _, label } => render(ConfirmDialog {
                id: "elimination-post-modal",
                consequence: "Post this elimination entry?",
                detail: label,
                confirm: "Post",
                working: "Posting…",
                confirm_event: "post_entry",
                cancel_event: "cancel_dialog",
            })
            .map_err(|_| Error::Internal),
            EliminationDialog::Reverse { entry_id, label } => {
                let _ = entry_id;
                render(ConfirmDialog {
                    id: "elimination-reverse-modal",
                    consequence: "Reverse this posted entry?",
                    detail: label,
                    confirm: "Reverse",
                    working: "Reversing…",
                    confirm_event: "reverse_entry",
                    cancel_event: "cancel_dialog",
                })
                .map_err(|_| Error::Internal)
            }
        }
    }

    fn open_book_dialog(&self) -> Result<Html, Error> {
        let mut body = alert_html("elimination-book-alert", &self.alert)?;
        body.push(&render(
            Field::in_form("book", "name")
                .label("Book name")
                .value(&self.draft.book_name)
                .hint("For example, the adjustment company's name.")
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
                    .hint("The currency list is not installed, so give its decimal places, 0 to 4.")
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
            description: "It belongs to the group's adjustment company and starts with nine templates from the SBG elimination categories.",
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
        body.push(&render(
            Field::in_form("template", "pull_balances")
                .kind(InputKind::Switch)
                .label("Fill amounts from member balances")
                .value(if self.draft.template_pull { "true" } else { "false" })
                .hint("A line may then leave its amount blank and take the counterpart company's balance on its account for the month."),
        )?);
        for line in &self.draft.template_lines {
            let id = line.line_id;
            body.push(&render(
                Field::in_form("template", &format!("line.{id}.account_code"))
                    .label("Account code")
                    .value(&line.account_code)
                    .errors(self.errors("account_code")),
            )?);
            body.push(&render(
                Combobox::new(
                    format!("elimination-template-{id}-side"),
                    format!("template[line.{id}.side]"),
                )
                .label("Side")
                .aria_label("Side")
                .value(&line.side)
                .options(vec![
                    Choice::new("Debit", "debit"),
                    Choice::new("Credit", "credit"),
                ]),
            )?);
        }
        let form = Form {
            id: "elimination-template-form",
            event: "save_template",
            change: false,
            class: "mt-4",
            body,
            actions: self.dialog_actions("elimination-template-cancel", "Save template")?,
        };
        render(Modal {
            id: "elimination-template-modal",
            title: "Edit elimination template",
            description: "The account codes are the group's own chart: every company shares one main account code.",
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
        let pull = template
            .map(|t| t["pull_balances"].as_bool().unwrap_or(false))
            .unwrap_or(false);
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
        for line in &self.draft.entry_lines {
            let id = line.template_line_id;
            body.push(&Html::text(&format!(
                "{} {}",
                side_label(&line.side),
                line.account_code
            )));
            body.push(&render(
                Combobox::new(
                    format!("elimination-entry-{id}-counterpart"),
                    format!("entry[line.{id}.counterpart]"),
                )
                .label("Counterpart company *")
                .aria_label("Counterpart company")
                .value(&line.counterpart)
                .options(self.member_choices())
                .errors(self.errors("counterpart")),
            )?);
            body.push(&render(
                Field::in_form("entry", &format!("line.{id}.amount"))
                    .kind(InputKind::Number)
                    .label("Amount")
                    .value(&line.amount)
                    .hint(if pull {
                        "Leave blank to take the counterpart company's balance for the month."
                    } else {
                        "Above zero, in the book's currency."
                    })
                    .errors(self.errors("amount")),
            )?);
        }
        let form = Form {
            id: "elimination-entry-form",
            event: "submit_entry",
            change: false,
            class: "mt-4",
            body,
            actions: self.dialog_actions("elimination-entry-cancel", "Prepare entry")?,
        };
        render(Modal {
            id: "elimination-entry-modal",
            title: "Prepare an elimination entry",
            description: "Each line names the group member it eliminates against. A second person posts the entry.",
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
                .hint("Copies the latest earlier month's entries, skipping a template that already has one in this month.")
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
            description: "Creates this month's prepared entries from the latest earlier month.",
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
