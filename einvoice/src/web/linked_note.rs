//! Linked-note action and modal on `/finance/einvoice/documents/{id}`.
//!
//! For a validated or buyer-rejected e-invoice linked to Receivables, the
//! action opens Receivables' New credit note dialog (`/finance/receivables/invoices?credit={id}`).
//! For a self-billed e-invoice linked to Payables, it opens the bill's debit
//! note dialog. For a standalone e-invoice without a source module, it opens a
//! modal backed by `finance.einvoice.note.issue` and `finance.einvoice.document.submit`.
use super::{company, new_document, render, type_label, Pages, ADDRESS, PAGES};
use crate::{Authority, DocumentView, Einvoice};
use bilibi_agent_api::{page::Call, Error as ContractError};
use bilibi_currency::Places;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Alert, Attrs, Button, ButtonVariant, Choice, Combobox, Fact, Facts, Field, Form, Html,
    InputKind, Modal, ModalWidth, StatusKind,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const FORM: &str = "linked_note";
pub(super) const EVENT: &str = "create_linked_note";
pub(super) const ISSUE: &str = crate::linked_note::KEY;

/// How a linked note is created for this validated/buyer-rejected invoice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    ReceivablesCredit { href: String },
    PayablesDebit { href: String },
    Standalone,
}

impl Target {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::ReceivablesCredit { .. } => "Linked credit note",
            Self::PayablesDebit { .. } => "Linked debit note",
            Self::Standalone => "Linked note",
        }
    }

    pub(super) fn href(&self) -> Option<&str> {
        match self {
            Self::ReceivablesCredit { href } | Self::PayablesDebit { href } => Some(href),
            Self::Standalone => None,
        }
    }
}

/// Resolves whether a linked note can be issued for `d`, and where it goes.
pub(super) fn target(d: &DocumentView, can_issue: bool, has_source_access: bool) -> Option<Target> {
    if !matches!(d.status.as_str(), "valid" | "rejected")
        || d.document_uuid.is_none()
        || d.consolidated
    {
        return None;
    }
    let doc_type = d.document.document_type.as_str();
    if !matches!(doc_type, "01" | "11") {
        return None;
    }
    if d.recognised_by_source {
        if !(has_source_access || can_issue) {
            return None;
        }
        let [only] = d.source_links.as_slice() else {
            return None;
        };
        let source_id = only
            .record
            .strip_prefix("document:")
            .and_then(|id| id.parse::<i64>().ok())
            .filter(|id| *id > 0)?;
        return match (doc_type, only.module.as_str()) {
            ("01", "finance/receivables") => Some(Target::ReceivablesCredit {
                href: format!("/finance/receivables/invoices?credit={source_id}"),
            }),
            ("11", "finance/payables") => Some(Target::PayablesDebit {
                href: format!("/finance/payables/bills/{source_id}?do=debit_note"),
            }),
            _ => None,
        };
    }
    can_issue.then_some(Target::Standalone)
}

#[derive(Clone, Default)]
struct NoteLine {
    description: String,
    classification: String,
    quantity: String,
    unit_price: String,
    tax_type: String,
    tax_rate: String,
    exemption_reason: String,
}

pub(super) enum Outcome {
    Stay,
    Close,
    Opened(String, (StatusKind, String)),
}

pub(super) struct LinkedNoteModal {
    original_id: i64,
    original_code: String,
    original_type: String,
    self_billed: bool,
    counterparty_name: String,
    currency_code: String,
    currency_minor_units: u32,
    document_type: String,
    code_number: String,
    number_edited: bool,
    exchange_rate: String,
    lines: Vec<NoteLine>,
    codes: Value,
    errors: BTreeMap<String, Vec<String>>,
    notice: Option<String>,
}

fn suggested_number(doc_type: &str, original_code: &str) -> String {
    let prefix = match doc_type {
        "02" | "12" => "CN-",
        "03" | "13" => "DN-",
        _ => "RN-",
    };
    let mut number = format!("{prefix}{original_code}");
    if number.chars().count() > 50 {
        number = number.chars().take(50).collect();
    }
    number
}

/// A typed figure without its thousands commas. Text with any other comma
/// stays as typed, so it is refused instead of reading `1,25` as 125.
fn clean_decimal(raw: &str) -> String {
    bilibi_locale::ungrouped(raw).unwrap_or_else(|| raw.trim().to_owned())
}

fn line_field(path: &str) -> Option<(usize, &str)> {
    let (n, field) = path.strip_prefix("lines.")?.split_once('.')?;
    Some((n.parse().ok()?, field))
}

impl LinkedNoteModal {
    pub(super) async fn open(
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
        d: &DocumentView,
    ) -> Result<Self> {
        let codes = pages
            .read(db, scope, "finance.einvoice.code.list", json!({}))
            .await
            .unwrap_or(Value::Null);
        let self_billed = d.document.document_type == "11";
        let document_type = if self_billed { "12" } else { "02" }.to_owned();
        let counterparty_name = if self_billed {
            d.document.supplier.name.clone()
        } else {
            d.document.buyer.name.clone()
        }
        .unwrap_or_default();
        let lines: Vec<NoteLine> = d
            .document
            .lines
            .iter()
            .map(|l| NoteLine {
                description: l.description.clone(),
                classification: l.classification_code.clone(),
                quantity: l.quantity.normalize().to_string(),
                unit_price: l.unit_price.normalize().to_string(),
                tax_type: l.tax_type.clone(),
                tax_rate: l
                    .tax_rate
                    .map_or_else(|| "0".into(), |r| r.normalize().to_string()),
                exemption_reason: l.tax_exemption_reason.clone().unwrap_or_default(),
            })
            .collect();
        let code_number = suggested_number(&document_type, &d.document.code_number);
        Ok(Self {
            original_id: d.document.id,
            original_code: d.document.code_number.clone(),
            original_type: type_label(&d.document.document_type),
            self_billed,
            counterparty_name,
            currency_code: d.document.currency_code.clone(),
            currency_minor_units: d.document.currency_minor_units,
            document_type,
            code_number,
            number_edited: false,
            exchange_rate: d
                .document
                .exchange_rate
                .map(|r| r.normalize().to_string())
                .unwrap_or_default(),
            lines: if lines.is_empty() {
                vec![NoteLine::default()]
            } else {
                lines
            },
            codes,
            errors: BTreeMap::new(),
            notice: None,
        })
    }

    pub(super) async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<Outcome> {
        match v["type"].as_str() {
            Some("close_linked_note") => return Ok(Outcome::Close),
            Some("linked_note_change") => self.read(v),
            Some("linked_note_add_line") => {
                let template = self.lines.first().cloned().unwrap_or_default();
                self.lines.push(NoteLine {
                    description: String::new(),
                    classification: template.classification,
                    quantity: "1".into(),
                    unit_price: String::new(),
                    tax_type: template.tax_type,
                    tax_rate: template.tax_rate,
                    exemption_reason: template.exemption_reason,
                });
            }
            Some("linked_note_remove_line") => {
                if self.lines.len() > 1 {
                    if let Some(idx) = v["key"].as_str().and_then(|s| s.parse::<usize>().ok()) {
                        if idx < self.lines.len() {
                            self.lines.remove(idx);
                            self.errors.clear();
                        }
                    }
                }
            }
            Some(EVENT) => {
                self.read(v);
                return self.save(db, pages, scope, credential).await;
            }
            _ => return Err(Error::Invalid),
        }
        Ok(Outcome::Stay)
    }

    fn read(&mut self, v: &Value) {
        let field = |key: &str| v[format!("{FORM}[{key}]")].as_str().map(str::to_owned);
        let prev_type = self.document_type.clone();
        if let Some(doc_type) = field("document_type") {
            self.document_type = doc_type;
        }
        if let Some(number) = field("code_number") {
            if number != self.code_number {
                self.number_edited = true;
            }
            self.code_number = number;
        }
        if self.document_type != prev_type && !self.number_edited {
            self.code_number = suggested_number(&self.document_type, &self.original_code);
        }
        if let Some(rate) = field("exchange_rate") {
            self.exchange_rate = rate;
        }
        for (n, line) in self.lines.iter_mut().enumerate() {
            if let Some(val) = field(&format!("description_{n}")) {
                line.description = val;
            }
            if let Some(val) = field(&format!("classification_{n}")) {
                line.classification = val;
            }
            if let Some(val) = field(&format!("quantity_{n}")) {
                line.quantity = val;
            }
            if let Some(val) = field(&format!("unit_price_{n}")) {
                line.unit_price = val;
            }
            if let Some(val) = field(&format!("tax_type_{n}")) {
                line.tax_type = val;
            }
            if let Some(val) = field(&format!("tax_rate_{n}")) {
                line.tax_rate = val;
            }
            if let Some(val) = field(&format!("tax_exemption_reason_{n}")) {
                line.exemption_reason = val;
            }
        }
    }

    fn input(&self, company_id: i64) -> Value {
        let authority = Einvoice::authority();
        let now = jiff::Timestamp::now();
        let issued_at = jiff::Timestamp::from_second(now.as_second())
            .unwrap_or(now)
            .to_string();
        let lines: Vec<Value> = self
            .lines
            .iter()
            .map(|line| {
                let mut item = json!({
                    "description": line.description.trim(),
                    "classification_code": line.classification.trim(),
                    "quantity": clean_decimal(&line.quantity),
                    "unit_price": clean_decimal(&line.unit_price),
                    "tax_type": line.tax_type.trim(),
                    "tax_rate": clean_decimal(&line.tax_rate),
                });
                let reason = line.exemption_reason.trim();
                if authority.exempt(line.tax_type.trim()) && !reason.is_empty() {
                    item["tax_exemption_reason"] = json!(reason);
                }
                item
            })
            .collect();
        let mut input = json!({
            "company_id": company_id,
            "original_document_id": self.original_id,
            "document_type": self.document_type.trim(),
            "code_number": self.code_number.trim(),
            "issued_at": issued_at,
            "lines": lines,
        });
        if self.currency_code != authority.tax_currency() {
            let rate = clean_decimal(&self.exchange_rate);
            if !rate.is_empty() {
                input["exchange_rate"] = json!(rate);
            }
        }
        input
    }

    async fn save(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
        credential: &str,
    ) -> Result<Outcome> {
        self.errors.clear();
        self.notice = None;
        let company_id = company(scope)?;
        let input = self.input(company_id);
        let call = |contract| Call {
            scope,
            credential,
            service: PAGES,
            event: EVENT,
            contract,
        };
        let recorded = match pages.contracts.submit(db, &call(ISSUE), input).await {
            Ok(answer) => answer["result"]["record"].clone(),
            Err(error) => {
                self.refusal(error)?;
                return Ok(Outcome::Stay);
            }
        };
        let Some(id) = recorded["document"]["id"].as_i64() else {
            return Ok(Outcome::Close);
        };
        let number = recorded["document"]["code_number"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let sent = pages
            .contracts
            .submit(
                db,
                &call(new_document::SUBMIT),
                json!({"company_id": company_id, "document_id": id}),
            )
            .await;
        let flash = match sent {
            Ok(_) => (
                StatusKind::Success,
                format!(
                    "E-invoice {number} is being sent to the tax authority. Reload this page to see the answer."
                ),
            ),
            Err(error) => {
                let why = match error {
                    ContractError::InvalidInput(fields) => fields
                        .into_values()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" "),
                    ContractError::Forbidden | ContractError::Backend(Error::Forbidden) => {
                        bilibi_ui::forbidden("submit documents")
                    }
                    ContractError::Backend(
                        error @ (Error::Unauthorized | Error::StepUpRequired { .. }),
                    ) => return Err(error),
                    _ => "Open it and press Submit to authority to try again.".into(),
                };
                (
                    StatusKind::Error,
                    format!("E-invoice {number} was recorded, but it was not sent. {why}"),
                )
            }
        };
        Ok(Outcome::Opened(format!("{ADDRESS}/{id}"), flash))
    }

    fn refusal(&mut self, error: ContractError) -> Result<()> {
        let fields = match error {
            ContractError::InvalidInput(fields) => fields,
            ContractError::Forbidden | ContractError::Backend(Error::Forbidden) => {
                self.notice = Some(bilibi_ui::forbidden("issue e-invoices"));
                return Ok(());
            }
            ContractError::Backend(Error::Conflict) => {
                self.notice = Some(bilibi_ui::stale_record().into());
                return Ok(());
            }
            ContractError::Backend(
                error @ (Error::Unauthorized | Error::StepUpRequired { .. }),
            ) => return Err(error),
            other => {
                eprintln!("e-invoice linked note: issue failed: {other:?}");
                self.notice = Some("Could not record the note.".into());
                return Ok(());
            }
        };
        let mut notices = Vec::new();
        for (path, messages) in fields {
            let message = messages.join(", ");
            let own = match path.as_str() {
                "document_type" => Some("document_type".to_owned()),
                "code_number" => Some("code_number".to_owned()),
                "exchange_rate" => Some("exchange_rate".to_owned()),
                p => line_field(p).and_then(|(n, field)| {
                    let key = match field {
                        "description" => "description",
                        "classification_code" => "classification",
                        "quantity" => "quantity",
                        "unit_price" => "unit_price",
                        "tax_type" => "tax_type",
                        "tax_rate" => "tax_rate",
                        "tax_exemption_reason" => "tax_exemption_reason",
                        _ => return None,
                    };
                    Some(format!("{key}_{n}"))
                }),
            };
            match own {
                Some(field) => self.errors.entry(field).or_default().push(message),
                None => match path.as_str() {
                    "base" if message.contains("already issued that number") => {
                        self.errors
                            .entry("code_number".into())
                            .or_default()
                            .push("is already used by another e-invoice".into());
                    }
                    "base" => notices.push(message),
                    "supplier" => {
                        notices.push(format!("Your company's e-invoice profile {message}."))
                    }
                    "original_document_id" => {
                        notices.push(format!("Original e-invoice {message}."))
                    }
                    _ => notices.push(format!("The note {message}.")),
                },
            }
        }
        if !notices.is_empty() {
            self.notice = Some(notices.join(" "));
        }
        Ok(())
    }

    fn errors(&self, key: &str, label: &str) -> Vec<String> {
        self.errors
            .get(key)
            .into_iter()
            .flatten()
            .map(|message| format!("{label} {message}"))
            .collect()
    }

    fn codes(&self, list: &str) -> Vec<Choice> {
        self.codes[list]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let code = entry["code"].as_str()?;
                Some(Choice::new(entry["name"].as_str().unwrap_or(code), code).detail(code))
            })
            .collect()
    }

    fn totals(&self) -> Option<(Decimal, Decimal, Decimal)> {
        let places = Places::new(self.currency_minor_units);
        let mut net = Decimal::ZERO;
        let mut tax = Decimal::ZERO;
        for line in &self.lines {
            let qty = Decimal::from_str_exact(&clean_decimal(&line.quantity)).ok()?;
            let price = Decimal::from_str_exact(&clean_decimal(&line.unit_price)).ok()?;
            let rate = Decimal::from_str_exact(&clean_decimal(&line.tax_rate)).ok()?;
            let amount = places.line(qty, price)?;
            let line_tax = places.tax(amount, rate)?;
            net = net.checked_add(amount)?;
            tax = tax.checked_add(line_tax)?;
        }
        Some((net, tax, net.checked_add(tax)?))
    }

    pub(super) fn dialog(&self) -> Result<Html> {
        let at = |key: &str| format!("einvoice-linked-note-{key}");
        let mut body = Html::EMPTY;
        if let Some(notice) = &self.notice {
            body.push(&render(Alert {
                kind: StatusKind::Error,
                id: "einvoice-linked-note-notice",
                class: "mb-2",
                body: Html::text(notice),
            })?);
        }
        body.push(&render(OriginLine {
            text: format!(
                "{} {} · {} · {}",
                self.original_type, self.original_code, self.counterparty_name, self.currency_code
            ),
        })?);
        let note_types = if self.self_billed {
            vec![
                Choice::new("Self-billed credit note", "12"),
                Choice::new("Self-billed debit note", "13"),
                Choice::new("Self-billed refund note", "14"),
            ]
        } else {
            vec![
                Choice::new("Credit note", "02"),
                Choice::new("Debit note", "03"),
                Choice::new("Refund note", "04"),
            ]
        };
        let mut header_fields = render(
            Field::in_form(FORM, "document_type")
                .id(at("document_type"))
                .kind(InputKind::Select)
                .label("Note type")
                .options(note_types)
                .value(&self.document_type)
                .required()
                .errors(self.errors("document_type", "Note type")),
        )?;
        header_fields.push(&render(
            Field::in_form(FORM, "code_number")
                .id(at("code_number"))
                .label("Note number")
                .value(&self.code_number)
                .required()
                .attr("maxlength", "50")
                .errors(self.errors("code_number", "Note number")),
        )?);
        let tax_currency = Einvoice::authority().tax_currency();
        if self.currency_code != tax_currency {
            header_fields.push(&render(
                Field::in_form(FORM, "exchange_rate")
                    .id(at("exchange_rate"))
                    .label(format!(
                        "Exchange rate (1 {} to {tax_currency})",
                        self.currency_code
                    ))
                    .value(&self.exchange_rate)
                    .required()
                    .attr("inputmode", "decimal")
                    .errors(self.errors("exchange_rate", "Exchange rate")),
            )?);
        }
        body.push(&render(Grid {
            body: header_fields,
        })?);
        let authority = Einvoice::authority();
        let mut lines_html = Html::EMPTY;
        for (n, line) in self.lines.iter().enumerate() {
            let mut fields = render(
                Field::in_form(FORM, &format!("description_{n}"))
                    .id(at(&format!("description-{n}")))
                    .label("Description")
                    .value(&line.description)
                    .required()
                    .attr("maxlength", "300")
                    .errors(self.errors(&format!("description_{n}"), "Description")),
            )?;
            fields.push(&render(
                Combobox::new(
                    at(&format!("classification-{n}")),
                    format!("{FORM}[classification_{n}]"),
                )
                .label("Classification")
                .aria_label(format!("Classification of line {}", n + 1))
                .placeholder("Choose a classification")
                .options(self.codes("classification"))
                .value(&line.classification)
                .errors(self.errors(&format!("classification_{n}"), "Classification"))
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                }),
            )?);
            fields.push(&render(
                Field::in_form(FORM, &format!("quantity_{n}"))
                    .id(at(&format!("quantity-{n}")))
                    .label("Quantity")
                    .value(&line.quantity)
                    .required()
                    .attr("inputmode", "decimal")
                    .errors(self.errors(&format!("quantity_{n}"), "Quantity")),
            )?);
            fields.push(&render(
                Field::in_form(FORM, &format!("unit_price_{n}"))
                    .id(at(&format!("unit-price-{n}")))
                    .label("Unit price")
                    .value(&line.unit_price)
                    .required()
                    .attr("inputmode", "decimal")
                    .errors(self.errors(&format!("unit_price_{n}"), "Unit price")),
            )?);
            fields.push(&render(
                Combobox::new(
                    at(&format!("tax-type-{n}")),
                    format!("{FORM}[tax_type_{n}]"),
                )
                .label("Tax type")
                .aria_label(format!("Tax type of line {}", n + 1))
                .placeholder("Choose a tax type")
                .options(self.codes("tax_type"))
                .value(&line.tax_type)
                .errors(self.errors(&format!("tax_type_{n}"), "Tax type"))
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                }),
            )?);
            fields.push(&render(
                Field::in_form(FORM, &format!("tax_rate_{n}"))
                    .id(at(&format!("tax-rate-{n}")))
                    .label("Tax rate (%)")
                    .value(&line.tax_rate)
                    .required()
                    .attr("inputmode", "decimal")
                    .errors(self.errors(&format!("tax_rate_{n}"), "Tax rate")),
            )?);
            if authority.exempt(line.tax_type.trim()) {
                fields.push(&render(
                    Field::in_form(FORM, &format!("tax_exemption_reason_{n}"))
                        .id(at(&format!("tax-exemption-reason-{n}")))
                        .label("Reason for exemption")
                        .value(&line.exemption_reason)
                        .required()
                        .attr("maxlength", "300")
                        .errors(
                            self.errors(
                                &format!("tax_exemption_reason_{n}"),
                                "Reason for exemption",
                            ),
                        ),
                )?);
            }
            let remove = if self.lines.len() > 1 {
                render(Button {
                    id: &at(&format!("remove-line-{n}")),
                    button_type: "button",
                    event: "linked_note_remove_line",
                    data_key: &n.to_string(),
                    body: Html::text("Remove"),
                    ..Button::default()
                })?
            } else {
                Html::EMPTY
            };
            lines_html.push(&render(LineCard { n, fields, remove })?);
        }
        lines_html.push(&render(Button {
            id: "einvoice-linked-note-add-line",
            button_type: "button",
            event: "linked_note_add_line",
            body: Html::text("Add line"),
            ..Button::default()
        })?);
        body.push(&render(LinesSection { body: lines_html })?);
        if let Some((net, tax, total)) = self.totals() {
            let places = self.currency_minor_units;
            let show =
                |v: Decimal| format!("{} {}", bilibi_locale::money(v, places), self.currency_code);
            body.push(&render(Facts {
                id: "einvoice-linked-note-totals",
                items: vec![
                    Fact {
                        title: "Net",
                        id: "",
                        value: Html::text(&show(net)),
                    },
                    Fact {
                        title: "Tax",
                        id: "",
                        value: Html::text(&show(tax)),
                    },
                    Fact {
                        title: "Total",
                        id: "",
                        value: Html::text(&show(total)),
                    },
                ],
            })?);
        }
        let mut actions = render(Button {
            id: "einvoice-linked-note-cancel",
            button_type: "button",
            event: "close_linked_note",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: "einvoice-linked-note-submit",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            working: "Sending…",
            body: Html::text("Submit note"),
            ..Button::default()
        })?);
        let form = Form {
            id: "einvoice-linked-note-form",
            event: "linked_note_change",
            change: true,
            class: "mt-2",
            body,
            actions: render(ActionRow { buttons: actions })?,
        }
        .submit_event(EVENT)
        .map_err(|_| Error::Internal)?;
        render(Modal {
            id: "einvoice-linked-note-modal",
            title: "Linked note",
            cancel_event: "close_linked_note",
            width: ModalWidth::Wide,
            description: "Records and sends a note linked to this e-invoice.",
            role: "",
            close_icon: false,
            flash: None,
            body: form,
        })
    }
}

#[derive(askama::Template)]
#[template(
    source = r#"<p id="einvoice-linked-note-origin" class="mb-2 text-sm text-ink">{{ text }}</p>"#,
    ext = "html"
)]
struct OriginLine {
    text: String,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="grid items-start gap-x-3 sm:grid-cols-2">{{ body }}</div>"#,
    ext = "html"
)]
struct Grid {
    body: Html,
}

#[derive(askama::Template)]
#[template(
    source = r#"{% import "forms.html" as forms %}{% call forms::section(labelledby="einvoice-linked-note-lines", heading="Lines") %}<div class="space-y-2">{{ body }}</div>{% endcall %}"#,
    ext = "html"
)]
struct LinesSection {
    body: Html,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div id="einvoice-linked-note-line-{{ n }}" class="border-t border-line pt-2 first:border-t-0 first:pt-0"><div class="flex items-center justify-between gap-2"><p class="text-sm font-medium text-ink-strong">Line {{ n + 1 }}</p>{{ remove }}</div><div class="mt-2 grid items-start gap-x-3 sm:grid-cols-2">{{ fields }}</div></div>"#,
    ext = "html"
)]
struct LineCard {
    n: usize,
    fields: Html,
    remove: Html,
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="flex w-full flex-wrap justify-end gap-2">{{ buttons }}</div>"#,
    ext = "html"
)]
struct ActionRow {
    buttons: Html,
}
