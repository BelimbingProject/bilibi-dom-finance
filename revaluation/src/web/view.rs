//! The revaluation list, the posted-run page, and the dialog that posts one.
use super::{amount, render, text_of, units_of, Screen};
use askama::Template;
use bilibi_database::Error;
use bilibi_datetime::DisplayContext;
use bilibi_finance_ledger::dates;
use bilibi_ui::{
    ActionLink, Alert, BuiltinColumn, Button, ButtonVariant, Card, Cell, Choice, Combobox,
    EmptyState, Field, FlexRow, FlexTable, Fold, Form, Header, Html, InputKind, ListColumns, Modal,
    RecordLink, StatusKind,
};
use serde_json::Value;

pub(super) fn alert_of(preview: &Value) -> String {
    let missing: Vec<String> = preview["missing_rates"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if !missing.is_empty() {
        return format!(
            "Record a rate for {} on or before this date.",
            missing.join(", ")
        );
    }
    if let Some(message) = preview["refusals"]
        .as_array()
        .and_then(|rows| rows.first())
        .and_then(|row| row["message"].as_str())
    {
        return message.to_string();
    }
    if preview["lines"]
        .as_array()
        .is_none_or(|lines| lines.is_empty())
    {
        return "Nothing is open in a foreign currency on this date.".into();
    }
    if preview["postable"].as_bool() != Some(true) {
        return "Nothing was changed. Reload the page and try again.".into();
    }
    String::new()
}

fn choices(rows: &[Value]) -> Vec<Choice> {
    rows.iter()
        .map(|row| {
            Choice::new(
                text_of(row, "name"),
                row["id"].as_i64().unwrap_or(0).to_string(),
            )
            .detail(text_of(row, "code"))
        })
        .collect()
}

fn preview_lines(preview: &Value) -> Result<Html, Error> {
    let units = units_of(preview);
    let heading = format!(
        "Gain {} · Loss {}",
        amount(&preview["functional_gain"], units),
        amount(&preview["functional_loss"], units),
    );
    let columns = ListColumns::mount(
        "revaluation-preview",
        vec![
            BuiltinColumn::new("source", "Open balance"),
            BuiltinColumn::new("currency", "Currency"),
            BuiltinColumn::new("adjustment", "Gain or loss").right(),
        ],
    )
    .map_err(|_| Error::Internal)?;
    let rows = preview["lines"]
        .as_array()
        .map(|lines| {
            lines
                .iter()
                .enumerate()
                .map(|(index, line)| {
                    FlexRow::new((index + 1).to_string())
                        .cell("source", Cell::text(text_of(line, "source_label")))
                        .cell("currency", Cell::text(text_of(line, "currency_code")))
                        .cell("adjustment", Cell::text(amount(&line["gain_loss"], units)))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut table =
        FlexTable::new("revaluation-preview", columns.flex_columns(), rows).phone_table();
    table.caption = "What this revaluation would post";
    table.framed = false;
    let mut body = Html::text(&heading);
    body.push(&render(table)?);
    Ok(body)
}

fn account_name(context: &Value, id: i64) -> String {
    context["accounts"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["id"].as_i64() == Some(id))
                .map(|row| format!("{} · {}", text_of(row, "name"), text_of(row, "code")))
        })
        .unwrap_or_else(|| "Account unavailable".into())
}

fn account_box(
    id: &str,
    name: &str,
    label: &str,
    value: &str,
    options: Vec<Choice>,
    error: Option<&str>,
    hint: &str,
) -> Result<Html, Error> {
    render(
        Combobox::new(id, name)
            .label(label)
            .aria_label(label)
            .value(value)
            .options(options)
            .errors(error.into_iter().map(str::to_string).collect())
            .hint(hint),
    )
}

impl Screen {
    pub(super) fn page(
        &self,
        company_id: i64,
        company_name: &str,
        display: &DisplayContext,
    ) -> Result<Html, Error> {
        if self.book_not_open {
            let mut body = render(Header {
                title: Html::text("Foreign currency revaluation"),
                subtitle: company_name,
                ..Header::default()
            })?;
            let href = format!("/finance/ledger/books/{company_id}?next=/finance/revaluation");
            body.push(&render(
                EmptyState::missing(
                    "The book is not open yet",
                    "Open the company's book before revaluing foreign balances.",
                )
                .id("revaluation-no-book")
                .action(render(Button {
                    id: "revaluation-open-book",
                    href: &href,
                    variant: ButtonVariant::Primary,
                    body: Html::text("Open the book"),
                    ..Button::default()
                })?),
            )?);
            return Ok(body);
        }
        if self.operation == "run" {
            return self.detail(company_name, display);
        }
        let actions = render(Button {
            id: "revaluation-open",
            button_type: "button",
            event: "open_run",
            variant: ButtonVariant::Primary,
            body: Html::text("Revalue"),
            ..Button::default()
        })?;
        let mut body = render(Header {
            title: Html::text("Foreign currency revaluation"),
            subtitle: company_name,
            actions,
            ..Header::default()
        })?;
        if let Some(notice) = &self.next_year {
            body.push(&notice.render("revaluation-next-year", None)?);
        }
        body.push(&self.settings_card()?);
        body.push(&self.runs_table()?);
        if self.dialog {
            body.push(&self.dialog_body()?);
        }
        let _ = display;
        Ok(body)
    }

    fn settings_card(&self) -> Result<Html, Error> {
        let gain = choices(
            self.context["gain_accounts"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        );
        let loss = choices(
            self.context["loss_accounts"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        );
        let mut fields = account_box(
            "revaluation-gain",
            "settings[gain_account_id]",
            "Unrealized gain account",
            &self.draft.gain_account_id,
            gain,
            self.field_errors.get("gain_account_id").map(String::as_str),
            "",
        )?;
        fields.push(&account_box(
            "revaluation-loss",
            "settings[loss_account_id]",
            "Unrealized loss account",
            &self.draft.loss_account_id,
            loss,
            self.field_errors.get("loss_account_id").map(String::as_str),
            "",
        )?);
        let form = render(Form {
            id: "revaluation-settings-form",
            event: "save_settings",
            class: "mt-4",
            body: fields,
            actions: render(Button {
                id: "revaluation-save-settings",
                button_type: "submit",
                variant: ButtonVariant::Primary,
                body: Html::text("Save accounts"),
                ..Button::default()
            })?,
            ..Form::default()
        })?;
        let settings = self
            .context
            .get("settings")
            .filter(|value| !value.is_null());
        let configured_ids = settings.and_then(|value| {
            Some((
                value["gain_account_id"].as_i64()?,
                value["loss_account_id"].as_i64()?,
            ))
        });
        let has_error = self.field_errors.contains_key("gain_account_id")
            || self.field_errors.contains_key("loss_account_id");
        let summary = match configured_ids {
            Some((gain_id, loss_id)) => format!(
                "Gain: {} · Loss: {}",
                account_name(&self.context, gain_id),
                account_name(&self.context, loss_id),
            ),
            None => "Not configured yet".into(),
        };
        render(Card {
            id: "revaluation-settings",
            body: render(Fold {
                id: "revaluation-settings-fold",
                title: "Gain and loss accounts",
                summary: &summary,
                open: configured_ids.is_none() || has_error,
                body: form,
            })?,
            ..Card::default()
        })
    }

    fn runs_table(&self) -> Result<Html, Error> {
        let columns = ListColumns::mount(
            "revaluation-runs",
            vec![
                BuiltinColumn::new("date", "Valuation date"),
                BuiltinColumn::new("rate_type", "Rate type"),
                BuiltinColumn::new("gain", "Gain"),
                BuiltinColumn::new("loss", "Loss"),
                BuiltinColumn::new("reversal", "Reverses"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let mut rows = Vec::new();
        for run in &self.runs {
            let Some(id) = run["id"].as_i64() else {
                continue;
            };
            let units = units_of(run);
            let date = dates::display_text(&text_of(run, "valuation_date"));
            rows.push(
                FlexRow::new(id.to_string())
                    .slot(
                        "date",
                        render(RecordLink {
                            workspace: false,
                            kind: crate::MODULE,
                            record_id: &id.to_string(),
                            href: &format!("/finance/revaluation/runs/{id}"),
                            class: "font-medium whitespace-nowrap text-link hover:underline",
                            body: Html::text(&date),
                        })?,
                    )
                    .cell("rate_type", Cell::text(text_of(run, "rate_type")))
                    .cell("gain", Cell::text(amount(&run["functional_gain"], units)))
                    .cell("loss", Cell::text(amount(&run["functional_loss"], units)))
                    .cell(
                        "reversal",
                        Cell::text(
                            run["reversal_date"]
                                .as_str()
                                .map(dates::display_text)
                                .unwrap_or_else(|| "Not reversed".into()),
                        ),
                    ),
            );
        }
        let mut table = FlexTable::new("revaluation-runs", columns.flex_columns(), rows)
            .phone_columns(&["date", "gain", "loss", "rate_type"]);
        table.caption = "Posted revaluations";
        table.framed = true;
        table.empty = Some(bilibi_ui::TableEmpty::Content(Html::text(
            "No revaluation is posted yet.",
        )));
        render(table)
    }

    fn dialog_body(&self) -> Result<Html, Error> {
        let rate_types = self.context["rate_types"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .map(|row| Choice::new(text_of(row, "name"), text_of(row, "code")))
                    .collect()
            })
            .unwrap_or_default();
        let mut fields = render(
            Field::in_form("revaluation", "valuation_date")
                .kind(InputKind::Date)
                .label("Valuation date")
                .value(&self.draft.valuation_date)
                .hint("Open balances are restated at this date.")
                .errors(
                    self.field_errors
                        .get("valuation_date")
                        .cloned()
                        .into_iter()
                        .collect(),
                ),
        )?;
        fields.push(&account_box(
            "revaluation_rate_type",
            "revaluation[rate_type]",
            "Exchange rate type",
            &self.draft.rate_type,
            rate_types,
            self.field_errors.get("rate_type").map(String::as_str),
            "A rate type this company already uses.",
        )?);
        fields.push(&render(
            Field::in_form("revaluation", "auto_reverse")
                .kind(InputKind::Switch)
                .label("Reverse on day 1 of the next period")
                .value(if self.draft.auto_reverse {
                    "true"
                } else {
                    "false"
                })
                .hint("Stays through this period and reverses when the next period opens.")
                .errors(
                    self.field_errors
                        .get("auto_reverse")
                        .cloned()
                        .into_iter()
                        .collect(),
                ),
        )?);
        if let Some(preview) = &self.preview {
            fields.push(&preview_lines(preview)?);
        }
        let mut body = Html::EMPTY;
        if !self.alert.is_empty() {
            let mut alert_body = Html::text(&self.alert);
            if self.alert.starts_with("Record a rate for ") {
                alert_body.push(&Html::text(" "));
                alert_body.push(&render(ActionLink {
                    href: "/finance/ledger/exchange-rates",
                    body: Html::text("Go to exchange rates"),
                    ..ActionLink::default()
                })?);
            } else if self.alert.contains("Open the next period")
                || self.alert.contains("first fiscal year")
                || self.alert.contains("open the fiscal year")
            {
                alert_body.push(&Html::text(" "));
                alert_body.push(&render(ActionLink {
                    href: "/finance/ledger/fiscal-years",
                    body: Html::text("Go to fiscal years"),
                    ..ActionLink::default()
                })?);
            }
            body.push(&render(Alert {
                id: "revaluation-modal-alert",
                kind: StatusKind::Error,
                body: alert_body,
                ..Alert::default()
            })?);
        }
        body.push(&fields);
        let mut actions = render(Button {
            id: "revaluation-modal-cancel",
            button_type: "button",
            event: "cancel_run",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: "revaluation-modal-preview",
            button_type: "button",
            event: "preview_run",
            body: Html::text("Preview"),
            ..Button::default()
        })?);
        if self
            .preview
            .as_ref()
            .and_then(|preview| preview["postable"].as_bool())
            .unwrap_or(false)
            && self.alert.is_empty()
        {
            actions.push(&render(Button {
                id: "revaluation-modal-post",
                button_type: "submit",
                variant: ButtonVariant::Primary,
                working: "Posting…",
                body: Html::text("Post"),
                ..Button::default()
            })?);
        }
        let form = Form {
            id: "revaluation-modal-form",
            event: "revaluation_change",
            change: true,
            class: "mt-4",
            body,
            actions: render(Actions { buttons: actions })?,
        };
        let form = form.submit_event("post_run").map_err(|_| Error::Internal)?;
        render(Modal {
            id: "revaluation-modal",
            title: "Revalue foreign balances",
            description: "Posts the functional gain or loss without altering foreign amounts.",
            cancel_event: "cancel_run",
            body: form,
            ..Modal::default()
        })
    }

    fn detail(&self, company_name: &str, display: &DisplayContext) -> Result<Html, Error> {
        let Some(run) = &self.run else {
            let mut stack = render(Header {
                title: Html::text("Foreign currency revaluation"),
                subtitle: company_name,
                actions: render(Button {
                    id: "revaluation-back",
                    href: "/finance/revaluation",
                    body: Html::text("Back"),
                    ..Button::default()
                })?,
                ..Header::default()
            })?;
            stack.push(&render(
                EmptyState::missing(
                    "That revaluation could not be found.",
                    "Open the list and choose a posted revaluation.",
                )
                .id("revaluation-missing"),
            )?);
            return Ok(stack);
        };
        let units = units_of(run);
        let mut stack = render(Header {
            title: Html::text("Foreign currency revaluation"),
            subtitle: company_name,
            actions: render(Button {
                id: "revaluation-back",
                href: "/finance/revaluation",
                body: Html::text("Back"),
                ..Button::default()
            })?,
            ..Header::default()
        })?;
        let summary_text = format!(
            "{} · {} · Gain {} · Loss {}",
            dates::display_text(&text_of(run, "valuation_date")),
            text_of(run, "rate_type"),
            amount(&run["functional_gain"], units),
            amount(&run["functional_loss"], units),
        );
        let mut summary = Html::text(&summary_text);
        if let (Some(id), Some(number)) = (run["entry_id"].as_i64(), run["entry_number"].as_i64()) {
            summary.push(&Html::raw(format!(
                " <a href=\"/finance/ledger/journals/entry-{id}\">Entry #{number}</a>"
            )));
        }
        if let (Some(id), Some(number)) = (
            run["reversal_entry_id"].as_i64(),
            run["reversal_entry_number"].as_i64(),
        ) {
            let reverses = format!(
                " · Reverses {}",
                dates::display_text(&text_of(run, "reversal_date"))
            );
            summary.push(&Html::text(&reverses));
            summary.push(&Html::raw(format!(
                " <a href=\"/finance/ledger/journals/entry-{id}\">Entry #{number}</a>"
            )));
        }
        let _ = display;
        let lines = run["lines"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let columns = ListColumns::mount(
            "revaluation-lines",
            vec![
                BuiltinColumn::new("source", "Open balance"),
                BuiltinColumn::new("account", "Account"),
                BuiltinColumn::new("currency", "Currency"),
                BuiltinColumn::new("foreign", "Foreign amount").right(),
                BuiltinColumn::new("carrying", "Carrying amount").right(),
                BuiltinColumn::new("rate", "Closing rate").right(),
                BuiltinColumn::new("adjustment", "Gain or loss").right(),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let rows = lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                FlexRow::new((index + 1).to_string())
                    .cell("source", Cell::text(text_of(line, "source_label")))
                    .cell(
                        "account",
                        Cell::text(account_name(
                            &self.context,
                            line["account_id"].as_i64().unwrap_or(0),
                        )),
                    )
                    .cell("currency", Cell::text(text_of(line, "currency_code")))
                    .cell("foreign", Cell::text(amount(&line["foreign_amount"], None)))
                    .cell(
                        "carrying",
                        Cell::text(amount(&line["carrying_amount"], units)),
                    )
                    .cell("rate", Cell::text(amount(&line["closing_rate"], None)))
                    .cell("adjustment", Cell::text(amount(&line["gain_loss"], units)))
            })
            .collect();
        let mut table = FlexTable::new("revaluation-lines", columns.flex_columns(), rows)
            .phone_table()
            .phone_columns(&["source", "currency", "carrying", "adjustment"]);
        table.caption = "Balances restated";
        table.framed = false;
        let mut cards = render(Card {
            id: "revaluation-summary",
            title: "This revaluation",
            body: summary,
            ..Card::default()
        })?;
        cards.push(&render(Card {
            id: "revaluation-lines-card",
            title: "Open balances",
            body: render(table)?,
            ..Card::default()
        })?);
        stack.push(&Html::raw(format!(
            "<div class=\"space-y-4\">{cards}</div>"
        )));
        Ok(stack)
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
