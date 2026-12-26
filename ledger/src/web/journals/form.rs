//! Manual journal modal form rendering (account, currency, live FX rate row,
//! book-currency totals and dialog actions).
use super::super::{dialog_actions, error_text, render, view};
use super::draft::{DimensionOffer, Draft, RateTypeOption, Side, MAX_LINES};
use askama::Template;
use bilibi_database::Result;
use bilibi_ui::{
    Alert, Attrs, Button, ButtonVariant, Choice, Combobox, Field, Form, Html, InputKind, StatusKind,
};

impl Draft {
    pub(super) fn render_form(
        &self,
        accounts: &[view::Account],
        currencies: &view::CurrencyOptions,
        rate_types: &[RateTypeOption],
        dimensions: &[DimensionOffer],
        rule: &std::result::Result<view::SubmissionRule, String>,
    ) -> Result<Html> {
        let errors = |name: &str| -> Vec<String> {
            self.refusal
                .field(name)
                .iter()
                .map(|m| error_text(name, m))
                .collect()
        };
        let account_choices: Vec<Choice> = view::by_name(accounts.iter().filter(|a| a.postable()))
            .iter()
            .map(|a| view::account_choice(a))
            .collect();
        let currency_choices = currencies.choices();
        let active_types: Vec<&RateTypeOption> = rate_types.iter().filter(|t| t.active).collect();

        let mut body = Html::EMPTY;
        let mut messages = self.refusal.alert(&[
            "entry_date",
            "description",
            "reference",
            "reason",
            "account_id",
            "debit",
            "credit",
            "transaction_currency_code",
            "exchange_rate",
            "rate_type",
            "transaction_debit",
            "transaction_credit",
            "dimensions",
        ]);
        if !self.notice.is_empty() {
            messages.push(self.notice.clone());
        }
        if let Err(rule_error) = rule {
            messages.push(rule_error.clone());
        }
        if !messages.is_empty() {
            body.push(&render(Alert {
                id: "ledger-journal-notice",
                kind: StatusKind::Error,
                class: "mb-3",
                body: Html::text(&messages.join(" ")),
            })?);
        }
        let awaiting_rule = matches!(rule, Ok(r) if !r.requires_approval && !r.can_post_directly);
        if awaiting_rule {
            body.push(&render(Alert {
                id: "ledger-journal-rule-needed",
                kind: StatusKind::Info,
                class: "mb-2",
                body: Html::text(
                    "Ask an administrator to turn on Manual journals in Approval rules before you submit a journal.",
                ),
            })?);
        }
        if !self.note.is_empty() {
            body.push(&render(Alert {
                id: "ledger-journal-prefill-note",
                kind: StatusKind::Info,
                class: "mb-3",
                body: Html::text(&self.note),
            })?);
        }
        for field in [
            Field::in_form("journal", "entry_date")
                .id("ledger-journal-date")
                .label("Date")
                .kind(InputKind::Date)
                .value(&self.date)
                .required()
                .errors(errors("entry_date")),
            Field::in_form("journal", "description")
                .id("ledger-journal-description")
                .label("Description")
                .value(&self.description)
                .required()
                .errors(errors("description"))
                .attr("data-debounce", "300"),
            Field::in_form("journal", "reference")
                .id("ledger-journal-reference")
                .label("Reference")
                .value(&self.reference)
                .errors(errors("reference"))
                .attr("data-debounce", "300"),
        ] {
            body.push(&render(field)?);
        }
        if self.replaces.is_some() {
            body.push(&render(
                Field::in_form("journal", "reason")
                    .id("ledger-journal-reason")
                    .label("Reason for the correction")
                    .hint("Optional, up to 500 characters, kept with the withdrawn journal.")
                    .value(&self.reason)
                    .errors(errors("reason"))
                    .attr("data-debounce", "300"),
            )?);
        }

        for (i, line) in self.lines.iter().enumerate() {
            let foreign = line.is_foreign(&self.book_currency);
            let line_code = if line.currency.trim().is_empty() {
                self.book_currency.as_str()
            } else {
                line.currency.trim()
            };
            let mut remove = Html::EMPTY;
            if self.lines.len() > 2 {
                remove = render(Button {
                    id: &format!("ledger-journal-remove-{i}"),
                    button_type: "button",
                    event: "remove_line",
                    name: "index",
                    value: &i.to_string(),
                    body: Html::text("Remove"),
                    ..Button::default()
                })?;
            }
            let account = render(
                Combobox::new(
                    format!("ledger-journal-line{i}-account"),
                    format!("journal[line{i}_account]"),
                )
                .label("Account")
                .aria_label("Account")
                .placeholder("Choose an account")
                .wrapper_class("mb-0")
                .options(account_choices.clone())
                .value(&line.account)
                .errors(self.line_errors(i, &["account_id"]))
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                }),
            )?;
            let currency = if currencies.listed() {
                render(
                    Combobox::new(
                        format!("ledger-journal-line{i}-currency"),
                        format!("journal[line{i}_currency]"),
                    )
                    .label("Currency")
                    .aria_label("Currency")
                    .placeholder(&self.book_currency)
                    .wrapper_class("mb-0")
                    .options(currency_choices.clone())
                    .value(line_code)
                    .errors(self.line_errors(i, &["transaction_currency_code"]))
                    .attrs(Attrs {
                        required: true,
                        ..Attrs::default()
                    }),
                )?
            } else {
                render(
                    Field::in_form("journal", &format!("line{i}_currency"))
                        .id(format!("ledger-journal-line{i}-currency"))
                        .label("Currency")
                        .wrapper_class("mb-0")
                        .value(line_code)
                        .required()
                        .errors(self.line_errors(i, &["transaction_currency_code"]))
                        .attr("data-debounce", "300"),
                )?
            };
            let debit_label = if foreign {
                format!("Debit ({line_code})")
            } else {
                "Debit".to_owned()
            };
            let credit_label = if foreign {
                format!("Credit ({line_code})")
            } else {
                "Credit".to_owned()
            };
            let amount_field =
                |side: Side, key: &str, label: &str, value: &str, err_keys: &[&str]| {
                    let mut field = Field::in_form("journal", &format!("line{i}_{key}"))
                        .id(format!("ledger-journal-line{i}-{key}"))
                        .label(label)
                        .wrapper_class("mb-0")
                        .value(value)
                        .errors(self.line_errors(i, err_keys))
                        .attr("inputmode", "decimal")
                        .attr("data-debounce", "300");
                    if !foreign && self.suggested(i, side) {
                        field = field.hint("Filled to balance the journal (edit if needed).");
                    }
                    field
                };
            let debit = render(amount_field(
                Side::Debit,
                "debit",
                &debit_label,
                &line.debit,
                &["transaction_debit", "debit"],
            ))?;
            let credit = render(amount_field(
                Side::Credit,
                "credit",
                &credit_label,
                &line.credit,
                &["transaction_credit", "credit"],
            ))?;

            let fx_row = if foreign {
                let rate_type = if active_types.is_empty() {
                    Html::EMPTY
                } else {
                    let mut opts: Vec<Choice> = active_types
                        .iter()
                        .map(|t| Choice::new(&t.name, &t.code))
                        .collect();
                    opts.push(Choice::new("Custom rate", ""));
                    render(
                        Field::in_form("journal", &format!("line{i}_rate_type"))
                            .id(format!("ledger-journal-line{i}-rate-type"))
                            .label("Rate type")
                            .kind(InputKind::Select)
                            .wrapper_class("mb-0")
                            .value(&line.rate_type)
                            .options(opts)
                            .errors(self.line_errors(i, &["rate_type"])),
                    )?
                };
                let mut rate_field = Field::in_form("journal", &format!("line{i}_rate"))
                    .id(format!("ledger-journal-line{i}-rate"))
                    .label(format!(
                        "Exchange rate (1 {line_code} → {})",
                        self.book_currency
                    ))
                    .wrapper_class("mb-0")
                    .value(&line.rate)
                    .required()
                    .errors(self.line_errors(i, &["exchange_rate"]))
                    .attr("inputmode", "decimal")
                    .attr("data-debounce", "300");
                if !line.rate_note.is_empty() {
                    rate_field = rate_field.hint(&line.rate_note);
                }
                let rate_html = render(rate_field)?;
                let book_preview =
                    match line.single_book(&self.book_currency, self.units, currencies) {
                        Some((side, money)) => format!(
                            "{} {} {}",
                            self.book_currency,
                            money.display(self.units),
                            match side {
                                Side::Debit => "debit",
                                Side::Credit => "credit",
                            }
                        ),
                        None => String::new(),
                    };
                render(FxRow {
                    n: i,
                    rate_type,
                    rate: rate_html,
                    book_preview,
                })?
            } else {
                Html::EMPTY
            };

            let note = render(
                Field::in_form("journal", &format!("line{i}_description"))
                    .id(format!("ledger-journal-line{i}-description"))
                    .label("Line description")
                    .wrapper_class("mb-0")
                    .value(&line.description)
                    .errors(self.line_errors(i, &["description"]))
                    .attr("data-debounce", "300"),
            )?;

            let mut fill = Html::EMPTY;
            if self.lines.len() > 2 && !foreign {
                let replacing = self
                    .replacing
                    .filter(|l| *l == i)
                    .and_then(|l| self.balancing(l, currencies).ok());
                fill = render(Button {
                    id: &format!("ledger-journal-fill-{i}"),
                    button_type: "button",
                    event: "fill_difference",
                    name: "index",
                    value: &i.to_string(),
                    body: render(FillLabel {
                        n: i + 1,
                        replace: replacing.as_ref().map(|b| {
                            format!(
                                "{} {}",
                                match b.side {
                                    Side::Debit => "debit",
                                    Side::Credit => "credit",
                                },
                                b.money.display(self.units)
                            )
                        }),
                    })?,
                    ..Button::default()
                })?;
            }

            let mut dimension_fields = Html::EMPTY;
            for offer in dimensions {
                let selected = line.tags.get(&offer.id).map(String::as_str).unwrap_or("");
                let mut options: Vec<Choice> = offer
                    .values
                    .iter()
                    .map(|value| Choice::new(&value.name, value.id.to_string()).detail(&value.code))
                    .collect();
                if !selected.is_empty() && options.iter().all(|choice| choice.value != selected) {
                    options.insert(0, Choice::new(selected, selected));
                }
                dimension_fields.push(&render(
                    Combobox::new(
                        format!("ledger-journal-line{i}-dim-{}", offer.id),
                        format!("journal[line{i}_dim_{}]", offer.id),
                    )
                    .label(&offer.name)
                    .aria_label(&offer.name)
                    .placeholder("None")
                    .wrapper_class("mb-0")
                    .options(options)
                    .value(selected)
                    .errors(self.line_errors(i, &["dimensions"])),
                )?);
            }
            body.push(&render(LineRow {
                n: i,
                account,
                currency,
                debit,
                credit,
                fx_row,
                dimensions: dimension_fields,
                note,
                fill,
                remove,
            })?);
        }

        let (debits, credits, pending_fx) = self.book_totals(currencies);
        let difference = debits - credits;
        let units = self.units.get();
        if self.lines.iter().any(|line| !line.no_amount()) {
            let status = if pending_fx {
                "Enter an exchange rate on every foreign-currency line to calculate book totals."
                    .to_owned()
            } else if difference.is_zero() {
                "They match.".to_owned()
            } else {
                format!(
                    "The difference is {} {}.",
                    self.book_currency,
                    view::amount(&difference.abs().to_string(), units)
                )
            };
            body.push(&render(Totals {
                text: format!(
                    "Debits {} {}. Credits {} {}. {status}",
                    self.book_currency,
                    view::amount(&debits.to_string(), units),
                    self.book_currency,
                    view::amount(&credits.to_string(), units),
                ),
            })?);
        }

        let mut actions = render(Button {
            id: "ledger-journal-add-line",
            button_type: "button",
            event: "add_line",
            disabled: self.lines.len() >= MAX_LINES,
            body: Html::text("Add line"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: "ledger-journal-cancel",
            button_type: "button",
            event: "close_modal",
            class: "ml-auto",
            body: Html::text("Cancel"),
            ..Button::default()
        })?);
        let requires_approval = rule.as_ref().is_ok_and(|r| r.requires_approval);
        let blocked = rule.is_err() || awaiting_rule;
        let (working, submit_label) = match (self.replaces.is_some(), requires_approval) {
            (true, true) => ("Submitting…", "Submit correction"),
            (true, false) => ("Posting…", "Post correction"),
            (false, true) => ("Submitting…", "Submit for approval"),
            (false, false) => ("Posting…", "Post journal"),
        };
        actions.push(&render(Button {
            id: "ledger-journal-submit",
            button_type: "button",
            event: if self.replaces.is_some() {
                "replace_journal"
            } else {
                "submit_journal"
            },
            variant: ButtonVariant::Primary,
            disabled: blocked,
            working,
            body: Html::text(submit_label),
            ..Button::default()
        })?);
        render(Form {
            id: "ledger-journal-form",
            event: "validate",
            change: true,
            class: "mt-4",
            body,
            actions: dialog_actions(actions)?,
        })
    }
}

#[derive(Template)]
#[template(
    source = r#"<div id="ledger-journal-line-{{ n }}" class="mt-3 border-t border-low-contrast-line pt-3"><div class="grid grid-cols-1 items-start gap-2 sm:grid-cols-2">{{ account|safe }}{{ currency|safe }}</div><div class="mt-2 grid grid-cols-1 items-start gap-2 sm:grid-cols-2">{{ debit|safe }}{{ credit|safe }}</div>{{ fx_row|safe }}{% if !dimensions.is_empty() %}<div class="mt-2 grid grid-cols-1 items-start gap-2 sm:grid-cols-2">{{ dimensions|safe }}</div>{% endif %}<div class="mt-2 flex flex-col gap-2 sm:flex-row sm:items-start"><div class="min-w-0 flex-1">{{ note|safe }}</div>{% if !fill.is_empty() || !remove.is_empty() %}<div class="flex flex-wrap items-center gap-2">{{ fill|safe }}{{ remove|safe }}</div>{% endif %}</div></div>"#,
    ext = "html"
)]
struct LineRow {
    n: usize,
    account: Html,
    currency: Html,
    debit: Html,
    credit: Html,
    fx_row: Html,
    dimensions: Html,
    note: Html,
    fill: Html,
    remove: Html,
}

#[derive(Template)]
#[template(
    source = r#"<div id="ledger-journal-line{{ n }}-fx" class="mt-2"><div class="grid grid-cols-1 items-start gap-2 sm:grid-cols-2">{% if !rate_type.is_empty() %}{{ rate_type|safe }}{% endif %}{{ rate|safe }}</div>{% if !book_preview.is_empty() %}<p id="ledger-journal-line{{ n }}-book" class="mt-1.5 text-sm text-ink"><span class="text-ink-muted mr-1">Book amount:</span><span class="font-medium tabular-nums">{{ book_preview }}</span></p>{% endif %}</div>"#,
    ext = "html"
)]
struct FxRow {
    n: usize,
    rate_type: Html,
    rate: Html,
    book_preview: String,
}

#[derive(Template)]
#[template(
    source = r#"{% match replace %}{% when Some with (amount) %}Replace with {{ amount }}<span class="sr-only"> on line {{ n }}</span>{% when None %}Fill difference<span class="sr-only"> on line {{ n }}</span>{% endmatch %}"#,
    ext = "html"
)]
struct FillLabel {
    n: usize,
    replace: Option<String>,
}

#[derive(Template)]
#[template(
    source = r#"<p id="ledger-journal-totals" class="mt-3 text-sm tabular-nums text-ink-muted">{{ text }}</p>"#,
    ext = "html"
)]
struct Totals {
    text: String,
}
