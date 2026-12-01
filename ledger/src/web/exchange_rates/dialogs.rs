//! Modals, currency choices and view DTOs for `/finance/ledger/exchange-rates`.
use super::super::{dialog_actions, error_text, instant, render, Refusal};
use crate::{dates, People};
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_ui::{
    Alert, Attrs, Badge, BadgeKind, Button, ButtonVariant, Choice, Combobox, Field, Form, Html,
    InputKind, Modal, StatusKind,
};
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
pub(super) struct RateTypeRow {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub active: bool,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub created_at: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct RateRow {
    pub id: i64,
    pub rate_type_code: String,
    pub rate_type_name: String,
    pub from_currency: String,
    pub to_currency: String,
    pub effective_date: String,
    pub rate: String,
    pub source: Option<String>,
    pub note: Option<String>,
    pub supersede_reason: Option<String>,
    pub superseded_by_rate_id: Option<i64>,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    pub recorded_at: String,
}
impl RateRow {
    pub(super) fn is_current(&self) -> bool {
        self.superseded_by_rate_id.is_none()
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct LookupResult {
    pub from_currency: String,
    pub to_currency: String,
    pub rate_type: String,
    pub rate_type_name: Option<String>,
    pub effective_date: String,
    pub rate: String,
    pub source: Option<String>,
    pub identity: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct CurrencyOptions {
    #[serde(default)]
    pub reference: String,
    #[serde(default)]
    pub currencies: Vec<CurrencyOption>,
}
impl CurrencyOptions {
    pub(super) fn listed(&self) -> bool {
        self.reference == "iso4217"
    }
    pub(super) fn choices(&self) -> Vec<Choice> {
        self.currencies.iter().map(CurrencyOption::choice).collect()
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct CurrencyOption {
    pub code: String,
    pub name: String,
    #[serde(default)]
    pub common_names: Vec<String>,
}
impl CurrencyOption {
    /// Mirrors Core Currency's `Currency::choice`: ISO code and name with the
    /// primary common name in the label and extra common names in the muted
    /// detail, so typing "RMB" or "RM" finds CNY and MYR.
    pub(super) fn choice(&self) -> Choice {
        fn words(text: &str) -> Vec<String> {
            text.to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(str::to_owned)
                .collect()
        }
        let iso_words = words(&self.name);
        let extras: Vec<&String> = self
            .common_names
            .iter()
            .filter(|common| {
                let cw = words(common);
                cw.is_empty() || !iso_words.windows(cw.len()).any(|run| run == cw)
            })
            .collect();
        let display_name = match extras.first() {
            Some(common) => format!("{} ({common})", self.name),
            None => self.name.clone(),
        };
        let label = format!("{} — {display_name}", self.code);
        let detail = extras
            .into_iter()
            .skip(1)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let choice = Choice::new(label, self.code.clone());
        if detail.is_empty() {
            choice
        } else {
            choice.detail(detail)
        }
    }
}

#[derive(Default)]
pub(super) struct RateDraft {
    pub rate_type: String,
    pub from_currency: String,
    pub to_currency: String,
    pub effective_date: String,
    pub rate: String,
    pub source: String,
    pub note: String,
    pub refusal: Refusal,
    pub notice: String,
}

pub(super) struct SupersedeDraft {
    pub current: RateRow,
    pub rate: String,
    pub source: String,
    pub note: String,
    pub reason: String,
    pub refusal: Refusal,
    pub notice: String,
}

#[derive(Default)]
pub(super) struct TypeDraft {
    pub code: String,
    pub name: String,
    pub description: String,
    pub refusal: Refusal,
    pub notice: String,
}

pub(super) struct HistoryDialog {
    pub subject: RateRow,
    pub revisions: Vec<RateRow>,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="grid gap-3 sm:grid-cols-2">{{ fields|safe }}</div>"#,
    ext = "html"
)]
struct PairRow {
    fields: Html,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="space-y-4 mt-4">{{ items|safe }}</div>"#,
    ext = "html"
)]
struct HistoryList {
    items: Html,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="text-sm text-ink"><div class="flex flex-wrap items-center gap-2"><strong class="font-semibold tabular-nums">1 {{ from }} = {{ rate }} {{ to }}</strong>{{ badge|safe }}</div><p class="mt-2 text-xs text-ink-muted">Recorded by {{ who }} · {{ when|safe }}</p>{% if !source.is_empty() %}<p class="mt-2 text-xs text-ink-muted">Source: {{ source }}</p>{% endif %}{% if !note.is_empty() %}<p class="mt-2 text-xs text-ink-muted">Note: {{ note }}</p>{% endif %}{% if !reason.is_empty() %}<p class="mt-2 text-xs text-ink-muted">Reason for change: {{ reason }}</p>{% endif %}</div>"#,
    ext = "html"
)]
struct HistoryEntry<'a> {
    from: &'a str,
    to: &'a str,
    rate: &'a str,
    badge: Html,
    who: &'a str,
    when: Html,
    source: &'a str,
    note: &'a str,
    reason: &'a str,
}

fn dialog_alert(id: &str, refusal: &Refusal, placed: &[&str], notice: &str) -> Result<Html> {
    let mut messages = refusal.alert(placed);
    if !notice.is_empty() {
        messages.push(notice.to_owned());
    }
    if messages.is_empty() {
        return Ok(Html::EMPTY);
    }
    render(Alert {
        id,
        kind: StatusKind::Error,
        class: "mb-3",
        body: Html::text(&messages.join(" ")),
    })
}

fn field_errors(refusal: &Refusal, field: &str) -> Vec<String> {
    refusal
        .field(field)
        .iter()
        .map(|m| error_text(field, m))
        .collect()
}

pub(super) fn currency_control(
    id: &str,
    name: &str,
    label: &str,
    required: bool,
    value: &str,
    options: &CurrencyOptions,
    errors: Vec<String>,
) -> Result<Html> {
    if options.listed() {
        let display_label = if required {
            format!("{label} *")
        } else {
            label.to_owned()
        };
        render(
            Combobox::new(id, name)
                .label(display_label)
                .aria_label(label)
                .value(value.trim().to_uppercase())
                .options(options.choices())
                .placeholder("Search currencies")
                .errors(errors)
                .attrs(Attrs {
                    required,
                    ..Attrs::default()
                }),
        )
    } else {
        let mut field = Field::named(name)
            .id(id)
            .label(label)
            .value(value)
            .hint("Three-letter code, like USD.")
            .errors(errors)
            .attr("maxlength", "3");
        if required {
            field = field.required();
        }
        render(field)
    }
}

pub(super) fn record_rate_modal(
    company_name: &str,
    types: &[RateTypeRow],
    currencies: &CurrencyOptions,
    draft: &RateDraft,
) -> Result<Html> {
    let active_types: Vec<Choice> = types
        .iter()
        .filter(|rt| rt.active)
        .map(|rt| Choice::new(format!("{} ({})", rt.name, rt.code), rt.code.clone()))
        .collect();
    let mut body = dialog_alert(
        "exchange-rate-modal-alert",
        &draft.refusal,
        &[
            "rate_type",
            "from_currency",
            "to_currency",
            "effective_date",
            "rate",
            "source",
            "note",
        ],
        &draft.notice,
    )?;
    body.push(&render(
        Field::in_form("rate", "rate_type")
            .id("exchange-rate-type")
            .label("Rate type")
            .kind(InputKind::Select)
            .value(&draft.rate_type)
            .options(active_types)
            .required()
            .errors(field_errors(&draft.refusal, "rate_type")),
    )?);
    let mut pair_fields = currency_control(
        "exchange-rate-from",
        "rate[from_currency]",
        "From currency",
        true,
        &draft.from_currency,
        currencies,
        field_errors(&draft.refusal, "from_currency"),
    )?;
    pair_fields.push(&currency_control(
        "exchange-rate-to",
        "rate[to_currency]",
        "To currency",
        true,
        &draft.to_currency,
        currencies,
        field_errors(&draft.refusal, "to_currency"),
    )?);
    body.push(&render(PairRow {
        fields: pair_fields,
    })?);
    let from = draft.from_currency.trim().to_uppercase();
    let to = draft.to_currency.trim().to_uppercase();
    let rate_hint = if from.len() == 3 && to.len() == 3 {
        format!("1 {from} = ? {to}. Up to 12 decimal places.")
    } else {
        "Up to 12 decimal places.".to_owned()
    };
    let mut date_and_rate = render(
        Field::in_form("rate", "effective_date")
            .id("exchange-rate-date")
            .label("Effective date")
            .kind(InputKind::Date)
            .value(&draft.effective_date)
            .required()
            .errors(field_errors(&draft.refusal, "effective_date")),
    )?;
    date_and_rate.push(&render(
        Field::in_form("rate", "rate")
            .id("exchange-rate-value")
            .label("Rate")
            .value(&draft.rate)
            .required()
            .hint(rate_hint)
            .errors(field_errors(&draft.refusal, "rate")),
    )?);
    body.push(&render(PairRow {
        fields: date_and_rate,
    })?);
    body.push(&render(
        Field::in_form("rate", "source")
            .id("exchange-rate-source")
            .label("Source")
            .value(&draft.source)
            .hint("Example: Central bank closing rate")
            .errors(field_errors(&draft.refusal, "source")),
    )?);
    body.push(&render(
        Field::in_form("rate", "note")
            .id("exchange-rate-note")
            .label("Note")
            .value(&draft.note)
            .errors(field_errors(&draft.refusal, "note")),
    )?);
    let mut buttons = render(Button {
        id: "exchange-rate-cancel",
        button_type: "button",
        event: "close_modal",
        body: Html::text("Cancel"),
        ..Button::default()
    })?;
    buttons.push(&render(Button {
        id: "exchange-rate-submit",
        button_type: "submit",
        variant: ButtonVariant::Primary,
        working: "Recording…",
        body: Html::text("Record rate"),
        ..Button::default()
    })?);
    let form = Form {
        id: "exchange-rate-form",
        event: "rate_draft_change",
        change: true,
        class: "mt-4",
        body,
        actions: dialog_actions(buttons)?,
    }
    .submit_event("record_rate")
    .map_err(|_| Error::Internal)?;
    render(Modal {
        id: "exchange-rate-modal",
        title: "Record exchange rate",
        description: company_name,
        cancel_event: "close_modal",
        body: form,
        ..Modal::default()
    })
}

pub(super) fn supersede_rate_modal(draft: &SupersedeDraft) -> Result<Html> {
    let mut body = dialog_alert(
        "supersede-rate-modal-alert",
        &draft.refusal,
        &["rate", "source", "note", "reason"],
        &draft.notice,
    )?;
    body.push(&render(Alert {
        id: "supersede-rate-info",
        kind: StatusKind::Info,
        class: "mb-3",
        body: Html::text(&format!(
            "Current rate: 1 {} = {} {}. The previous row stays in the audit history.",
            draft.current.from_currency, draft.current.rate, draft.current.to_currency
        )),
    })?);
    body.push(&render(
        Field::in_form("supersede", "rate")
            .id("supersede-rate-value")
            .label("New rate")
            .value(&draft.rate)
            .required()
            .hint(format!(
                "1 {} = ? {}. Up to 12 decimal places.",
                draft.current.from_currency, draft.current.to_currency
            ))
            .errors(field_errors(&draft.refusal, "rate")),
    )?);
    body.push(&render(
        Field::in_form("supersede", "source")
            .id("supersede-rate-source")
            .label("Source")
            .value(&draft.source)
            .errors(field_errors(&draft.refusal, "source")),
    )?);
    body.push(&render(
        Field::in_form("supersede", "note")
            .id("supersede-rate-note")
            .label("Note")
            .value(&draft.note)
            .errors(field_errors(&draft.refusal, "note")),
    )?);
    body.push(&render(
        Field::in_form("supersede", "reason")
            .id("supersede-rate-reason")
            .label("Reason for change")
            .value(&draft.reason)
            .required()
            .hint("Kept permanently in the audit history.")
            .errors(field_errors(&draft.refusal, "reason")),
    )?);
    let mut buttons = render(Button {
        id: "supersede-rate-cancel",
        button_type: "button",
        event: "close_modal",
        body: Html::text("Cancel"),
        ..Button::default()
    })?;
    buttons.push(&render(Button {
        id: "supersede-rate-submit",
        button_type: "submit",
        variant: ButtonVariant::Primary,
        working: "Saving…",
        body: Html::text("Supersede rate"),
        ..Button::default()
    })?);
    let form = render(Form {
        id: "supersede-rate-form",
        event: "supersede_rate",
        change: false,
        class: "mt-4",
        body,
        actions: dialog_actions(buttons)?,
    })?;
    let description = format!(
        "{} → {} · {} · {}",
        draft.current.from_currency,
        draft.current.to_currency,
        draft.current.rate_type_name,
        dates::display_text(&draft.current.effective_date)
    );
    render(Modal {
        id: "supersede-rate-modal",
        title: "Supersede exchange rate",
        description: &description,
        cancel_event: "close_modal",
        body: form,
        ..Modal::default()
    })
}

pub(super) fn rate_type_modal(company_name: &str, draft: &TypeDraft) -> Result<Html> {
    let mut body = dialog_alert(
        "rate-type-modal-alert",
        &draft.refusal,
        &["code", "name", "description"],
        &draft.notice,
    )?;
    body.push(&render(
        Field::in_form("rate_type", "code")
            .id("rate-type-code")
            .label("Code")
            .value(&draft.code)
            .required()
            .hint("Lowercase letters, digits, hyphens and underscores; cannot be changed later. Example: spot")
            .errors(field_errors(&draft.refusal, "code")),
    )?);
    body.push(&render(
        Field::in_form("rate_type", "name")
            .id("rate-type-name")
            .label("Label")
            .value(&draft.name)
            .required()
            .hint("Example: Spot")
            .errors(field_errors(&draft.refusal, "name")),
    )?);
    body.push(&render(
        Field::in_form("rate_type", "description")
            .id("rate-type-description")
            .label("Description")
            .value(&draft.description)
            .hint("Example: Daily transaction rate")
            .errors(field_errors(&draft.refusal, "description")),
    )?);
    let mut buttons = render(Button {
        id: "rate-type-cancel",
        button_type: "button",
        event: "close_modal",
        body: Html::text("Cancel"),
        ..Button::default()
    })?;
    buttons.push(&render(Button {
        id: "rate-type-submit",
        button_type: "submit",
        variant: ButtonVariant::Primary,
        working: "Adding…",
        body: Html::text("Add rate type"),
        ..Button::default()
    })?);
    let form = render(Form {
        id: "rate-type-form",
        event: "create_rate_type",
        change: false,
        class: "mt-4",
        body,
        actions: dialog_actions(buttons)?,
    })?;
    render(Modal {
        id: "rate-type-modal",
        title: "Add rate type",
        description: company_name,
        cancel_event: "close_modal",
        body: form,
        ..Modal::default()
    })
}

pub(super) fn rate_history_modal(
    dialog: &HistoryDialog,
    people: &People,
    display: &DisplayContext,
) -> Result<Html> {
    let mut items = Html::EMPTY;
    for rev in dialog.revisions.iter().rev() {
        let badge = render(Badge::status(
            if rev.is_current() {
                BadgeKind::Success
            } else {
                BadgeKind::Neutral
            },
            if rev.is_current() {
                "Current"
            } else {
                "Superseded"
            },
        ))?;
        let who = people.who(
            Some(rev.recorded_by_user_id),
            rev.recorded_by_impersonator_id,
        );
        let when = instant(
            display,
            &rev.recorded_at,
            &format!("rate-history-at-{}", rev.id),
        )?;
        items.push(&render(HistoryEntry {
            from: &rev.from_currency,
            to: &rev.to_currency,
            rate: &rev.rate,
            badge,
            who: &who,
            when,
            source: rev.source.as_deref().unwrap_or(""),
            note: rev.note.as_deref().unwrap_or(""),
            reason: rev.supersede_reason.as_deref().unwrap_or(""),
        })?);
    }
    let mut body = render(HistoryList { items })?;
    let close = render(Button {
        id: "rate-history-close",
        button_type: "button",
        event: "close_modal",
        body: Html::text("Close"),
        ..Button::default()
    })?;
    body.push(&render(ModalFooter {
        actions: dialog_actions(close)?,
    })?);
    let description = format!(
        "{} → {} · {} · {}",
        dialog.subject.from_currency,
        dialog.subject.to_currency,
        dialog.subject.rate_type_name,
        dates::display_text(&dialog.subject.effective_date)
    );
    render(Modal {
        id: "rate-history-modal",
        title: "Rate history",
        description: &description,
        cancel_event: "close_modal",
        body,
        ..Modal::default()
    })
}

#[derive(askama::Template)]
#[template(source = r#"<div class="mt-4">{{ actions|safe }}</div>"#, ext = "html")]
struct ModalFooter {
    actions: Html,
}
