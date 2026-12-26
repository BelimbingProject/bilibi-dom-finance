//! A trial balance too long to type or paste at once (more than 500 rows,
//! for example one per account and analytical dimension value): the person
//! pastes it in batches of up to 500 rows, sees what is staged, and submits
//! every batch together. The page only calls the staged-opening contracts, the
//! same ones an agent calls (`opening_stages`, `opening_stage_operations`).
use super::{Opening, Stage};
use crate::web::{dialog_actions, error_text, render, view, Failure, Read, Refusal, Review};
use askama::Template;
use bilibi_database::Result;
use bilibi_datetime::DisplayContext;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Alert, Badge, BadgeKind, Button, ButtonVariant, Card, Cell, Field, FlexRow, FlexTable, Form,
    Html, InputKind, Modal, SectionHeading, StatusKind,
};
use serde_json::{json, Value};

pub(super) const STAGE: &str = "finance.ledger.opening_balances.stage";
pub(super) const SUBMIT: &str = "finance.ledger.opening_balances.submit_staged";
pub(super) const DISCARD: &str = "finance.ledger.opening_balances.discard";
const STAGES: &str = "finance.ledger.opening_balances.stages";
const FORM: &str = "opening_batch";
/// The most a pasted batch holds, as the contract states it.
const MAX_BYTES: usize = 131072;

/// One staged source, from `opening_balances.stages`.
#[derive(serde::Deserialize)]
pub(super) struct Source {
    source_reference: String,
    conversion_date: String,
    parts: Vec<i32>,
    rows: i64,
    complete: bool,
    state: String,
    journal_id: Option<i64>,
}

/// What the person has typed for the next batch, and the staged sources.
#[derive(Default)]
pub(super) struct Batches {
    reference: String,
    date: String,
    part: String,
    csv: String,
    refusal: Refusal,
    sources: Vec<Source>,
    /// The source whose submission is being reviewed.
    pub(super) reviewing: Option<String>,
    /// The source waiting for the person to confirm its discard.
    discarding: Option<String>,
    /// The discard's review, committed once confirmed.
    discard: Option<Review>,
}

impl Batches {
    /// The next batch number of the source named, one more than the last
    /// consecutive one staged.
    fn next_part(&self) -> i32 {
        self.sources
            .iter()
            .find(|s| s.source_reference == self.reference.trim() && s.state == "staging")
            .map_or(1, |s| (1..=20).find(|n| !s.parts.contains(n)).unwrap_or(20))
    }

    fn staging(&self) -> Option<&Source> {
        self.sources
            .iter()
            .find(|s| s.source_reference == self.reference.trim() && s.state == "staging")
    }
}

impl Opening {
    /// Reads the staged sources into the page's state.
    pub(super) async fn load_sources(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        self.batches.sources = match self.pages.read(db, scope, STAGES, json!({})).await? {
            Read::Found(value) => {
                serde_json::from_value(value["stages"].clone()).unwrap_or_default()
            }
            _ => Vec::new(),
        };
        Ok(())
    }

    pub(super) fn batch_input(&self) -> Value {
        let b = &self.batches;
        let part = b
            .part
            .trim()
            .parse::<i64>()
            .unwrap_or_else(|_| i64::from(b.next_part()));
        let mut input = json!({
            "source_reference": b.reference.trim(),
            "part": part,
            "conversion_date": b.date.trim(),
            "currency_code": "",
            "csv": b.csv,
        });
        if let Some(id) = self.correct {
            input["replaces_journal_id"] = json!(id);
        }
        input
    }

    pub(super) fn batch_read(&mut self, value: &Value) {
        let previous = self.batches.reference.trim().to_owned();
        for (name, target) in [
            ("reference", &mut self.batches.reference),
            ("date", &mut self.batches.date),
            ("part", &mut self.batches.part),
            ("csv", &mut self.batches.csv),
        ] {
            if let Some(text) = value.get(format!("{FORM}[{name}]")).and_then(Value::as_str) {
                *target = text.to_owned();
            }
        }
        if self.batches.reference.trim() != previous {
            self.batches.part.clear();
        }
        self.batches.refusal = Refusal::default();
    }

    /// Stages the pasted batch, sending the book's currency along.
    pub(super) async fn stage_batch(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        currency: &str,
    ) -> Result<()> {
        if self.batches.csv.len() > MAX_BYTES {
            self.flash
                .error("The pasted rows are larger than 128 KiB. Paste fewer rows in each batch.");
            return Ok(());
        }
        let mut input = self.batch_input();
        input["currency_code"] = json!(currency);
        if input["conversion_date"].as_str().is_some_and(str::is_empty) {
            input["conversion_date"] = json!(self.draft.date);
        }
        match self
            .pages
            .submit(db, scope, credential, "stage_opening", STAGE, input)
            .await?
        {
            Ok(done) => {
                let part = done["result"]["record"]["parts"]
                    .as_array()
                    .map_or(0, Vec::len);
                self.flash.success(format!(
                    "Batch staged. {part} {} staged for this source; nothing is submitted until you review and submit them together.",
                    if part == 1 { "batch is" } else { "batches are" }
                ));
                self.batches.csv.clear();
                self.batches.part.clear();
                self.batches.date = done["result"]["record"]["conversion_date"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned();
            }
            Err(Failure::Refused(refusal)) => self.batches.refusal = refusal,
            Err(other) => self.flash.error(other.text("The batch")),
        }
        Ok(())
    }

    /// Checks the whole staged source and shows what would be submitted.
    pub(super) async fn review_staged(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        reference: &str,
    ) -> Result<()> {
        self.review = None;
        self.batches.reviewing = None;
        match self
            .pages
            .review(
                db,
                scope,
                credential,
                "review_staged",
                SUBMIT,
                json!({"source_reference": reference}),
            )
            .await?
        {
            Ok(review) => {
                if let Some(rows) = review.facts["rows"].as_array() {
                    let key = |row: &Value| row["source_id"].as_str().unwrap_or("").to_owned();
                    self.reviewed.load(rows, key);
                    self.reviewed_split.load(rows, key);
                }
                self.batches.reviewing = Some(reference.to_owned());
                self.review = Some(review);
            }
            Err(Failure::Refused(refusal)) => self.flash.error(plain(&refusal)),
            Err(other) => self.flash.error(other.text("The staged balances")),
        }
        Ok(())
    }

    pub(super) async fn review_discard(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        reference: &str,
    ) -> Result<()> {
        match self
            .pages
            .review(
                db,
                scope,
                credential,
                "review_discard",
                DISCARD,
                json!({"source_reference": reference}),
            )
            .await?
        {
            Ok(review) => {
                self.batches.discarding = Some(reference.to_owned());
                self.batches.discard = Some(review);
            }
            Err(Failure::Refused(refusal)) => self.flash.error(plain(&refusal)),
            Err(other) => self.flash.error(other.text("The staged balances")),
        }
        Ok(())
    }

    pub(super) async fn discard_staged(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        let (Some(review), Some(reference)) =
            (self.batches.discard.take(), self.batches.discarding.take())
        else {
            return Ok(());
        };
        match self
            .pages
            .commit(db, scope, credential, "discard_staged", DISCARD, review)
            .await?
        {
            Ok(_) => {
                if self.batches.reference.trim() == reference {
                    self.batches.reference.clear();
                    self.batches.part.clear();
                }
                self.flash.success(format!(
                    "{reference} is discarded. Its batches stay on record; stage the balances again under a new name."
                ));
            }
            Err(Failure::Refused(refusal)) => self.flash.error(plain(&refusal)),
            Err(other) => self.flash.error(other.text("The staged balances")),
        }
        Ok(())
    }

    pub(super) fn cancel_discard(&mut self) {
        self.batches.discarding = None;
        self.batches.discard = None;
    }

    pub(super) fn staged_card(
        &mut self,
        stage: Stage,
        can_submit: bool,
        rule: &std::result::Result<view::SubmissionRule, String>,
        display: &DisplayContext,
    ) -> Result<Html> {
        let editable = can_submit && matches!(stage, Stage::Open | Stage::Correcting);
        if !editable && self.batches.sources.is_empty() {
            return Ok(Html::EMPTY);
        }
        let mut body = render(SectionHeading {
            id: "opening-staged-heading",
            title: "Long trial balance",
            description: "Paste up to 500 rows per batch before reviewing all batches together.",
            ..SectionHeading::default()
        })?;
        if editable {
            body.push(&self.batch_form()?);
        }
        if !self.batches.sources.is_empty() {
            body.push(&self.sources_table(editable, rule, display)?);
        }
        let mut html = render(Card {
            id: "opening-staged",
            class: "mt-4",
            role: "region",
            labelledby: "opening-staged-heading",
            body,
            ..Card::default()
        })?;
        if let Some(reference) = &self.batches.discarding {
            html.push(&self.discard_modal(reference)?);
        }
        Ok(html)
    }

    fn batch_form(&self) -> Result<Html> {
        let b = &self.batches;
        let errors = |name: &str| -> Vec<String> {
            b.refusal
                .field(name)
                .iter()
                .map(|m| error_text(name, m))
                .collect()
        };
        let messages = b
            .refusal
            .alert(&["source_reference", "part", "conversion_date", "csv"]);
        let mut body = Html::EMPTY;
        if !messages.is_empty() {
            body.push(&render(Alert {
                id: "opening-batch-refusal",
                kind: StatusKind::Error,
                class: "mb-3",
                body: Html::text(&messages.join(" ")),
            })?);
        }
        let date = match (b.date.is_empty(), b.staging()) {
            (false, _) => b.date.clone(),
            (true, Some(source)) => source.conversion_date.clone(),
            (true, None) => self.draft.date.clone(),
        };
        let part = if b.part.is_empty() {
            b.next_part().to_string()
        } else {
            b.part.clone()
        };
        let mut fields = render(
            Field::in_form(FORM, "reference")
                .id("opening-batch-reference")
                .label("Name of the report")
                .value(&b.reference)
                .required()
                .hint("The same name for every batch of this trial balance.")
                .errors(errors("source_reference"))
                .attr("data-debounce", "400")
                .wrapper_class("mb-0"),
        )?;
        fields.push(&render(
            Field::in_form(FORM, "part")
                .id("opening-batch-part")
                .label("Batch number")
                .kind(InputKind::Number)
                .value(&part)
                .required()
                .hint("Batches are added in order, from 1.")
                .errors(errors("part"))
                .attr("data-debounce", "400")
                .wrapper_class("mb-0"),
        )?);
        fields.push(&render(
            Field::in_form(FORM, "date")
                .id("opening-batch-date")
                .label("Conversion date")
                .kind(InputKind::Date)
                .value(&date)
                .required()
                .hint("First day recorded in Bilibi (same for every batch).")
                .errors(errors("conversion_date"))
                .wrapper_class("mb-0"),
        )?);
        let mut html = render(Form {
            id: "opening-batch-form",
            event: "batch_change",
            change: true,
            class: "mt-4",
            body: {
                let mut grid = render(ThreeUp { fields })?;
                grid.push(&render(
                    Field::in_form(FORM, "csv")
                        .id("opening-batch-csv")
                        .label("Rows of this batch")
                        .kind(InputKind::Textarea)
                        .value(&b.csv)
                        .required()
                        .hint("Heading row: source_id, account_code, debit, credit, plus dimension:<dimension code> columns.")
                        .attr("rows", "5")
                        .attr("data-debounce", "500")
                        .errors(errors("csv"))
                        .wrapper_class("mt-3 mb-0"),
                )?);
                body.push(&grid);
                body
            },
            actions: Html::EMPTY,
        })?;
        let buttons = render(Button {
            id: "opening-batch-stage",
            button_type: "button",
            event: "stage_opening",
            variant: ButtonVariant::Primary,
            disabled: b.csv.trim().is_empty() || b.reference.trim().is_empty(),
            working: "Staging…",
            body: Html::text("Stage this batch"),
            ..Button::default()
        })?;
        html.push(&render(Spaced {
            body: dialog_actions(buttons)?,
        })?);
        Ok(html)
    }

    fn sources_table(
        &mut self,
        editable: bool,
        rule: &std::result::Result<view::SubmissionRule, String>,
        display: &DisplayContext,
    ) -> Result<Html> {
        let requires_approval = rule.as_ref().is_ok_and(|r| r.requires_approval);
        let can_act = matches!(rule, Ok(r) if r.requires_approval || r.can_post_directly);
        let mut rows = Vec::new();
        for source in &self.batches.sources {
            let (kind, status, detail) = match (source.state.as_str(), source.complete) {
                ("submitted", _) => (
                    BadgeKind::Success,
                    "Submitted",
                    "Submitted as an opening journal.".to_owned(),
                ),
                ("discarded", _) => (
                    BadgeKind::Neutral,
                    "Discarded",
                    "Discarded; its batches stay on record.".to_owned(),
                ),
                (_, true) if requires_approval => (
                    BadgeKind::Warning,
                    "Staged",
                    "Review it, then submit it for approval.".to_owned(),
                ),
                (_, true) => (
                    BadgeKind::Warning,
                    "Staged",
                    "Review it, then post it.".to_owned(),
                ),
                _ => (
                    BadgeKind::Danger,
                    "Missing batches",
                    "Stage every batch from 1 to the last.".to_owned(),
                ),
            };
            let batches = source.parts.len().to_string();
            let mut actions = Html::EMPTY;
            if source.state == "submitted" {
                if let Some(id) = source.journal_id {
                    actions.push(&render(Button {
                        id: &format!("opening-source-journal-{id}"),
                        href: &format!("/finance/ledger/journals/{id}"),
                        body: Html::text("Go to journal"),
                        ..Button::default()
                    })?);
                }
            } else if source.state == "staging" && editable {
                actions.push(&render(Button {
                    id: &format!("opening-source-discard-{}", source.source_reference),
                    button_type: "button",
                    event: "review_discard",
                    name: "reference",
                    value: &source.source_reference,
                    body: Html::text("Discard"),
                    ..Button::default()
                })?);
                actions.push(&render(Button {
                    id: &format!("opening-source-review-{}", source.source_reference),
                    button_type: "button",
                    event: "review_staged",
                    name: "reference",
                    value: &source.source_reference,
                    variant: ButtonVariant::Primary,
                    disabled: !source.complete || !can_act,
                    working: "Checking…",
                    body: Html::text(if requires_approval {
                        "Review and submit"
                    } else {
                        "Review and post"
                    }),
                    ..Button::default()
                })?);
            }
            rows.push(
                FlexRow::new(source.source_reference.clone())
                    .slot("source", Html::text(&source.source_reference))
                    .cell("batches", Cell::text(&batches))
                    .cell("rows", Cell::text(source.rows.to_string()))
                    .slot("status", render(Badge::status(kind, status))?)
                    .slot(
                        "detail",
                        Html::text(&format!(
                            "{detail} Conversion date {}.",
                            super::date(display, &source.conversion_date)
                        )),
                    )
                    .slot("actions", actions),
            );
        }
        let keys: Vec<String> = rows.iter().map(|r| r.key.clone()).collect();
        self.staged_columns.load(&keys, Clone::clone);
        let mut table = FlexTable::new(
            "opening-staged-sources",
            self.staged_columns.flex_columns(),
            rows,
        )
        .phone_columns(&["source", "status", "detail", "batches", "rows", "actions"]);
        table.caption = "Staged trial balances";
        table.class = "mt-4";
        self.staged_columns.apply_to(&mut table);
        render(table)
    }

    fn discard_modal(&self, reference: &str) -> Result<Html> {
        let mut body = render(Alert {
            id: "opening-discard-summary",
            kind: StatusKind::Warning,
            body: Html::text(&format!(
                "{reference} is retired and cannot be submitted. Its batches stay on record for the audit trail, and its name cannot be used again."
            )),
            ..Alert::default()
        })?;
        let mut buttons = render(Button {
            id: "opening-discard-cancel",
            button_type: "button",
            event: "cancel_discard",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        buttons.push(&render(Button {
            id: "opening-discard-confirm",
            button_type: "button",
            event: "discard_staged",
            variant: ButtonVariant::Danger,
            working: "Discarding…",
            body: Html::text("Discard"),
            ..Button::default()
        })?);
        body.push(&render(Spaced {
            body: dialog_actions(buttons)?,
        })?);
        render(Modal {
            id: "opening-discard-modal",
            title: "Discard this trial balance?",
            description: "Nothing was submitted from it.",
            cancel_event: "cancel_discard",
            body,
            ..Modal::default()
        })
    }
}

#[derive(Template)]
#[template(source = r#"<div class="mt-3">{{ body|safe }}</div>"#, ext = "html")]
struct Spaced {
    body: Html,
}

#[derive(Template)]
#[template(
    source = r#"<div class="grid gap-3 sm:grid-cols-3">{{ fields|safe }}</div>"#,
    ext = "html"
)]
struct ThreeUp {
    fields: Html,
}

/// A refusal's messages as sentences, without the field names the page's
/// other forms put in front of them (this card has no field for them).
pub(super) fn plain(refusal: &Refusal) -> String {
    let mut messages: Vec<String> = refusal.fields.values().flatten().cloned().collect();
    messages.dedup();
    if messages.is_empty() {
        return refusal.message();
    }
    messages
        .into_iter()
        .map(|m| {
            if m.ends_with(['.', '!', '?']) {
                m
            } else {
                format!("{m}.")
            }
        })
        .map(|m| {
            let mut c = m.chars();
            c.next().map_or(String::new(), |f| {
                f.to_uppercase().collect::<String>() + c.as_str()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}
