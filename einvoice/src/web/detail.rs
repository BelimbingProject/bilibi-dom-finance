//! Bilimbi `Web.DocumentLive`: immutable snapshots and freshly authorized actions.
use super::attention::attention;
use super::*;
use crate::myinvois::TAX_PLACES;
use crate::{DocumentView, PartySnapshot, StatusEvent, CANCEL, ISSUE, SUBMIT, VIEW};
use bilibi_finance_ledger::{bottom_panels, resolve_panels, MountedPanel, RecordPanel};
use bilibi_ui::{
    history::{Circle, Details, Event, History, Person},
    params, BuiltinColumn, Button, ConfirmDialog, EmptyState, Fact, Facts, Field, FlashMap,
    InputKind, Modal, RecordLink, StatusKind, NO_FLASH,
};
use std::collections::HashMap;

pub(super) struct Detail {
    pages: Pages,
    document_id: i64,
    document: Option<DocumentView>,
    /// The records the document was made for, as their own module names
    /// them, in the order of its source links.
    source_records: Vec<Option<crate::SourceRecord>>,
    lines: ListColumns,
    sources: ListColumns,
    available_panels: Vec<RecordPanel>,
    panels: Vec<MountedPanel>,
    framed: bool,
    cancelling: bool,
    confirming: bool,
    linked_note: Option<linked_note::LinkedNoteModal>,
    reason: String,
    copied: Option<bool>,
    flash: Option<(StatusKind, String)>,
}

#[derive(Template)]
#[template(path = "document.html")]
struct View<'a> {
    document: Option<&'a DocumentView>,
    title: String,
    title_actions: Html,
    header_subtitle: Html,
    actions: Html,
    supplier: Vec<String>,
    buyer: Vec<String>,
    authority: Html,
    share: Html,
    lines: Html,
    totals: Html,
    sources: Html,
    events: Html,
    bottom_panels: Html,
    attention: Vec<(&'static str, Html)>,
    dialog: Html,
    flash: FlashMap<'a>,
    flash_action: Html,
}

/// A ledger entry this document posted or reversed, linked to its journal.
#[derive(Template)]
#[template(
    source = r#"<a href="/finance/ledger/journals/entry-{{ id }}" class="text-link hover:underline">{{ text }}</a>"#,
    ext = "html"
)]
struct EntryById<'a> {
    id: i64,
    text: &'a str,
}

/// The record a document was made for, linked to its own page.
#[derive(Template)]
#[template(
    source = r#"<a href="{{ href }}" class="text-action hover:underline">{{ name }}</a>"#,
    ext = "html"
)]
struct SourceRecordLink<'a> {
    href: &'a str,
    name: &'a str,
}

#[derive(Template)]
#[template(path = "document_share.html")]
struct Share<'a> {
    url: Option<&'a str>,
    qr: Html,
    copied: Option<bool>,
}

#[derive(Template)]
#[template(path = "document_cancel.html")]
struct CancelForm {
    reason: Field,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{{ status }}<span class="ml-2 text-ink-muted">{{ environment }}</span>{% if let Some(currency) = foreign_currency %}<span id="einvoice-document-currency" class="ml-2">{% call ui::badge(dot=false) %}{{ currency }}{% endcall %}</span>{% endif %}{% if d.self_billed %}<span id="einvoice-document-self-billed" class="ml-2">{% call ui::badge(dot=false) %}Self-billed{% endcall %}</span>{% endif %}{% if let Some(month) = d.document.details.consolidation_month %}<span id="einvoice-document-consolidated" class="ml-2">{% call ui::badge(dot=false) %}Consolidated {{ month }}{% endcall %}</span>{% endif %}"#,
    ext = "html"
)]
struct Subtitle<'a> {
    d: &'a DocumentView,
    environment: String,
    foreign_currency: Option<&'a str>,
    status: Html,
}

fn columns(name: &str, fields: &[(&str, &str)]) -> Result<ListColumns> {
    ListColumns::mount(
        name,
        fields
            .iter()
            .map(|(key, label)| {
                let column = BuiltinColumn::new(key, label);
                if ["quantity", "unit_price", "amount", "tax", "payable"].contains(key) {
                    column.right()
                } else {
                    column
                }
            })
            .collect(),
    )
    .map_err(|_| Error::Internal)
}
fn text(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("—")
}
fn party_lines(p: &PartySnapshot) -> Vec<String> {
    [
        p.name.clone(),
        Some(format!("TIN {}", p.tax_id.as_deref().unwrap_or(""))),
        p.registration_number
            .as_ref()
            .map(|n| format!("{} {n}", p.registration_type.as_deref().unwrap_or("Reg."))),
        Some(p.address.lines.join(", ")),
        Some(
            [
                &p.address.postcode,
                &p.address.city,
                &p.address.state_code,
                &p.address.country_code,
            ]
            .into_iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>()
            .join(" "),
        ),
        p.phone.clone(),
        p.email.clone(),
    ]
    .into_iter()
    .flatten()
    .filter(|v| !v.is_empty())
    .collect()
}
fn event_circle(event: &str) -> Circle {
    match event {
        "issued" | "released" => Circle::Created,
        "valid" | "submitted" | "posted" | "reversed" | "posting_reversed" | "pdf_generated" => {
            Circle::Done
        }
        "invalid"
        | "rejected"
        | "refused"
        | "cancelled"
        | "cancellation_refused"
        | "posting_failed"
        | "reversal_failed" => Circle::Rejected,
        "duplicate" | "rate_limited" | "unavailable" | "overdue" | "status_unreadable"
        | "search_deferred" => Circle::Attention,
        _ => Circle::Neutral,
    }
}
fn event_comment(e: &StatusEvent) -> Option<String> {
    // A transport code belongs in Details, never the entry comment.
    let reason = e
        .reason
        .as_deref()
        .filter(|reason| !reason.starts_with("HTTP ") && !reason.is_empty());
    match (e.event.as_str(), reason) {
        (_, Some(reason)) => Some(reason.to_owned()),
        ("submitted", None) => Some(format!("Sent to {}", Einvoice::authority().name())),
        _ => None,
    }
}
fn event_details(e: &StatusEvent) -> Option<Details> {
    let mut facts = Vec::new();
    if let Some(v) = &e.authority_status {
        facts.push(("Status at the authority".into(), v.clone()));
    }
    if let Some(v) = &e.submission_uid {
        facts.push(("Submission UID".into(), v.clone()));
    }
    if let Some(v) = &e.document_uuid {
        facts.push(("Document UUID".into(), v.clone()));
    }
    if let Some(v) = e.http_status {
        facts.push(("Answer code".into(), v.to_string()));
    }
    if let Some(reason) = e.reason.as_deref().filter(|r| r.starts_with("HTTP ")) {
        facts.push(("Transport answer".into(), reason.to_owned()));
    }
    (!facts.is_empty()).then(|| Details {
        id: format!("#{}", e.sequence),
        facts,
    })
}
fn actor(e: &StatusEvent, people: &bilibi_finance_ledger::People) -> Person {
    match (e.actor_type.as_str(), e.actor_user_id) {
        ("user", Some(id)) => Person::named(people.who(Some(id), e.actor_impersonator_id)),
        ("system", _) => Person::named(format!("System · {}", text(&e.system_principal))),
        _ => Person::default(),
    }
}
impl Detail {
    pub fn new(pages: &Pages, path: &HashMap<String, String>, framed: bool) -> Result<Self> {
        let document_id = path
            .get("id")
            .and_then(|id| id.parse().ok())
            .filter(|id| *id > 0)
            .unwrap_or(0);
        Ok(Self {
            pages: pages.clone(),
            document_id,
            document: None,
            source_records: Vec::new(),
            available_panels: pages.panels.clone(),
            panels: Vec::new(),
            framed,
            lines: columns(
                "einvoice-lines",
                &[
                    ("number", "#"),
                    ("description", "Description"),
                    ("classification", "Classification"),
                    ("quantity", "Quantity"),
                    ("unit_price", "Unit price"),
                    ("amount", "Amount"),
                    ("tax", "Tax"),
                ],
            )?
            .with_record_fields([bilibi_ui::RecordField::new(
                "unit",
                "Unit",
                bilibi_ui::RecordFieldType::String,
            )]),
            sources: columns(
                "einvoice-sources",
                &[
                    ("number", "Number"),
                    ("issued", "Issued"),
                    ("buyer", "Buyer"),
                    ("lines", "On lines"),
                    ("payable", "Total"),
                ],
            )?,
            cancelling: false,
            confirming: false,
            linked_note: None,
            reason: String::new(),
            copied: None,
            flash: None,
        })
    }
    async fn load(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.panels.clear();
        self.document = match self
            .pages
            .einvoice
            .get_document(db, scope, company(scope)?, self.document_id)
            .await
        {
            Ok(d) => Some(d),
            Err(EinvoiceError::Failed(error)) => return Err(error),
            Err(_) => None,
        };
        self.source_records = match &self.document {
            Some(d) if !d.source_links.is_empty() => self
                .pages
                .einvoice
                .source_records(db, scope, company(scope)?, &d.source_links)
                .await
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        if let Some(d) = &self.document {
            self.lines
                .load(&d.document.lines, |l| l.line_number.to_string());
            self.sources.load(&d.sources, |s| s.document.id.to_string());
            self.panels =
                resolve_panels(db, scope, &self.available_panels, &panels::panel_fields(d)).await?;
        }
        Ok(())
    }
    pub(super) fn title(&self) -> Option<String> {
        self.document.as_ref().map(|d| {
            format!(
                "{} {}",
                type_label(&d.document.document_type),
                d.document.code_number
            )
        })
    }
    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        value: &serde_json::Value,
    ) -> Result<bool> {
        let action = value
            .get("type")
            .and_then(serde_json::Value::as_str)
            .ok_or(Error::Invalid)?;
        match action {
            "clear-flash" => {
                messages::clear_flash(&mut self.flash, value);
                return Ok(false);
            }
            "lines_grid" | "sources_grid" => {
                let c = match action {
                    "lines_grid" => &mut self.lines,
                    _ => &mut self.sources,
                };
                c.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                return Ok(false);
            }
            "link-copied" => {
                self.copied = value.get("copied").and_then(serde_json::Value::as_bool);
                return Ok(false);
            }
            "close_cancel" => {
                self.cancelling = false;
                self.confirming = false;
                self.reason.clear();
                return Ok(false);
            }
            "cancel_reason" | "review_cancel" => {
                // In full: `form_values` drops a value over 1 KiB, and a 300
                // character reason can take 1.2 KiB; the facade bounds it.
                self.reason = value["cancel[reason]"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                if action == "cancel_reason" {
                    return Ok(false);
                }
            }
            "retry_posting" | "retry_reversal" => {
                self.flash = Some(
                    super::retry::run_retry(
                        &self.pages,
                        db,
                        scope,
                        credential,
                        action,
                        self.document_id,
                    )
                    .await?,
                );
                return Ok(true);
            }
            _ => {}
        }
        let capability = match action {
            "submit" | "refresh" => SUBMIT,
            "open_cancel" | "review_cancel" | "cancel" => CANCEL,
            "generate_pdf" => VIEW,
            _ => return Err(Error::Invalid),
        };
        if !self.pages.allowed(db, scope, capability).await? {
            self.cancelling = false;
            self.confirming = false;
            let name = if capability == CANCEL {
                "cancel"
            } else {
                action
            };
            self.flash = Some((
                StatusKind::Error,
                messages::refusal(name, EinvoiceError::Unauthorized),
            ));
            return Ok(true);
        }
        if action == "open_cancel" {
            self.cancelling = true;
            self.reason.clear();
            return Ok(false);
        }
        if action == "review_cancel" {
            if self.reason.trim().is_empty() || self.reason.chars().count() > 300 {
                self.flash = Some((
                    StatusKind::Error,
                    messages::refusal("cancel", EinvoiceError::InvalidReason),
                ));
            } else {
                self.cancelling = false;
                self.confirming = true;
            }
            return Ok(false);
        }
        // An unsolicited cancel event cannot skip the confirmation.
        if action == "cancel" && !self.confirming {
            return Ok(false);
        }
        let company = company(scope)?;
        if action == "submit" {
            self.flash = Some(
                super::retry::queue_submission(
                    &self.pages,
                    db,
                    scope,
                    credential,
                    company,
                    self.document_id,
                )
                .await?,
            );
            self.cancelling = false;
            self.confirming = false;
            self.reason.clear();
            return Ok(true);
        }
        let facade = &self.pages.einvoice;
        let outcome = match action {
            "refresh" => facade
                .refresh_status(db, scope, company, self.document_id)
                .await
                .map(|d| {
                    (
                        StatusKind::Info,
                        format!("Status read from the authority: {}.", d.status),
                    )
                }),
            "cancel" => facade
                .cancel_document(db, scope, company, self.document_id, &self.reason)
                .await
                .map(|d| {
                    let message = if d.already_cancelled {
                        "The tax authority had already cancelled this document. Its status is now updated."
                    } else {
                        "The authority cancelled the document."
                    };
                    (StatusKind::Success, message.into())
                }),
            _ => facade
                .generate_pdf(db, scope, company, self.document_id)
                .await
                .map(|_| (StatusKind::Success, "PDF generated.".into())),
        };
        self.flash =
            Some(outcome.unwrap_or_else(|e| (StatusKind::Error, messages::refusal(action, e))));
        self.cancelling = false;
        self.confirming = false;
        self.reason.clear();
        Ok(true)
    }
    async fn body(&self, db: &bilibi_database::Db, scope: &Scope) -> Result<String> {
        let display = self.pages.display(db, scope).await?;
        let mut flash = NO_FLASH;
        let mut flash_action = Html::EMPTY;
        let note_target = if let Some(d) = &self.document {
            let can_issue = self.pages.allowed(db, scope, ISSUE).await?;
            linked_note::target(
                d,
                can_issue,
                self.source_records.first().is_some_and(Option::is_some),
            )
        } else {
            None
        };
        if let Some((kind, message)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = message,
                StatusKind::Info => flash.info = message,
                _ => {
                    flash.error = message;
                    if message.contains("e-invoice settings") {
                        let href = super::control::settings_href(scope);
                        flash_action = render(Button {
                            id: "einvoice-document-settings",
                            href: &href,
                            body: Html::text("E-invoice settings"),
                            ..Button::default()
                        })?;
                    } else if message.contains("System settings") {
                        flash_action = render(Button {
                            id: "einvoice-document-storage-settings",
                            href: "/system/settings",
                            body: Html::text("File storage settings"),
                            ..Button::default()
                        })?;
                    } else if message.contains("consolidate the month again") {
                        flash_action = render(Button {
                            id: "einvoice-document-consolidation",
                            href: "/finance/einvoice/consolidation",
                            body: Html::text("Go to consolidation"),
                            ..Button::default()
                        })?;
                    } else if message.contains("cancellation window has closed") {
                        if let Some(target) = &note_target {
                            flash_action = render(match target.href() {
                                Some(href) => Button {
                                    id: "einvoice-document-flash-linked-note",
                                    href,
                                    body: Html::text(target.label()),
                                    ..Button::default()
                                },
                                None => Button {
                                    id: "einvoice-document-flash-linked-note",
                                    event: "open_linked_note",
                                    button_type: "button",
                                    body: Html::text(target.label()),
                                    ..Button::default()
                                },
                            })?;
                        }
                    }
                }
            }
        }
        let mut view = View {
            document: self.document.as_ref(),
            title: self.title().unwrap_or_default(),
            title_actions: Html::EMPTY,
            header_subtitle: Html::EMPTY,
            actions: Html::EMPTY,
            supplier: vec![],
            buyer: vec![],
            authority: Html::EMPTY,
            share: Html::EMPTY,
            lines: Html::EMPTY,
            totals: Html::EMPTY,
            sources: Html::EMPTY,
            events: Html::EMPTY,
            bottom_panels: Html::EMPTY,
            attention: vec![],
            dialog: Html::EMPTY,
            flash,
            flash_action,
        };
        if let Some(d) = &self.document {
            view.title_actions = bilibi_ui::Html::EMPTY;
            let can_submit = self.pages.allowed(db, scope, SUBMIT).await?;
            let can_cancel = self.pages.allowed(db, scope, CANCEL).await?;
            let can_retry = can_submit
                && self
                    .pages
                    .allowed(db, scope, bilibi_finance_ledger::POST_ENTRIES)
                    .await?;
            let tax_currency = Einvoice::authority().tax_currency();
            view.header_subtitle = render(Subtitle {
                d,
                environment: sentence(&d.document.environment),
                foreign_currency: (d.document.currency_code != tax_currency)
                    .then_some(d.document.currency_code.as_str()),
                // Queued for the authority: neither "Not sent" nor "Sent" yet.
                status: status_badge(if d.submission_queued {
                    "sending"
                } else {
                    &d.status
                })?,
            })?;
            view.supplier = party_lines(&d.document.supplier);
            view.buyer = party_lines(&d.document.buyer);
            view.attention = d
                .attention
                .iter()
                .map(|flag| attention(*flag, d, can_retry, note_target.as_ref()))
                .collect::<Result<_>>()?;
            view.actions = panels::Actions {
                submit: can_submit
                    && ["issued", "released", "refused", "invalid"].contains(&d.status.as_str())
                    && !d.submission_queued
                    && !(d.consolidated
                        && crate::documents::RELEASING.contains(&d.status.as_str())),
                refresh: can_submit && d.document_uuid.is_some(),
                cancel: can_cancel && ["valid", "rejected"].contains(&d.status.as_str()),
                linked_note: note_target,
                pdf_href: d
                    .pdf_artifact_id
                    .as_ref()
                    .map(|artifact| format!("{ADDRESS}/{}/pdf/{artifact}", d.document.id)),
                panels: &self.panels,
            }
            .render()?;
            view.bottom_panels =
                bottom_panels(&self.panels, panels::HEADER_ACTION_SLOT, Html::EMPTY)?;
            let at = |element, at: Option<jiff::Timestamp>| -> Result<Html> {
                at.map_or(Ok(Html::text("—")), |at| {
                    render(Time {
                        element,
                        r: display.render(at, Format::DateTime, Precision::Second),
                    })
                })
            };
            let mut facts = vec![
                Fact {
                    title: "Submission UID",
                    id: "",
                    value: Html::text(text(&d.submission_uid)),
                },
                Fact {
                    title: "Document UUID",
                    id: "",
                    value: Html::text(text(&d.document_uuid)),
                },
                Fact {
                    title: "Validated",
                    id: "",
                    value: at("einvoice-document-validated-at", d.validated_at)?,
                },
                Fact {
                    title: "Cancellable until",
                    id: "",
                    value: at("einvoice-document-cancellable-until", d.cancellable_until)?,
                },
                Fact {
                    title: "Ledger entry",
                    id: "",
                    value: match (d.ledger_entry_id, d.reversal_entry_id) {
                        // The record it was made for posted the entry.
                        (None, _) => match d.source_links.as_slice() {
                            [only] => render(EntryById {
                                id: only.ledger_entry_id,
                                text: "Open journal",
                            })?,
                            _ => Html::text("—"),
                        },
                        (Some(id), reversal) => {
                            let mut html = render(EntryById {
                                id,
                                text: "Open journal",
                            })?;
                            if let Some(reversal) = reversal {
                                html.push(&Html::text(" · "));
                                html.push(&render(EntryById {
                                    id: reversal,
                                    text: "Open reversal",
                                })?);
                            }
                            html
                        }
                    },
                },
            ];
            if d.recognised_by_source {
                // The record as its own module names it, linked to its page;
                // its journal for a reader that module shows nothing.
                let mut made_for = Html::EMPTY;
                if d.source_links.len() > crate::NAMED_SOURCES {
                    // A consolidated document covers a month of them.
                    made_for = Html::text(&format!("{} posted records", d.source_links.len()));
                } else {
                    for (index, link) in d.source_links.iter().enumerate() {
                        if index > 0 {
                            made_for.push(&Html::text(" · "));
                        }
                        made_for.push(&match self.source_records.get(index) {
                            Some(Some(record)) => render(SourceRecordLink {
                                href: &record.href,
                                name: &record.name,
                            })?,
                            _ => render(EntryById {
                                id: link.ledger_entry_id,
                                text: "Open journal",
                            })?,
                        });
                    }
                }
                facts.push(Fact {
                    title: "Made for",
                    id: "einvoice-document-source-links",
                    value: made_for,
                });
            }
            if let Some(orig_id) = d.document.original_document_id {
                let label = d
                    .document
                    .details
                    .original_code_number
                    .as_deref()
                    .unwrap_or("Open original");
                facts.push(Fact {
                    title: "Original e-invoice",
                    id: "einvoice-document-original",
                    value: render(SourceRecordLink {
                        href: &format!("{ADDRESS}/{orig_id}"),
                        name: label,
                    })?,
                });
            }
            view.authority = render(Facts {
                id: "einvoice-document-authority-facts",
                items: facts,
            })?;
            // Only qrcode's geometry serializer reaches raw HTML, never user SVG.
            let qr = d
                .validation_url
                .as_deref()
                .and_then(|s| crate::qr_code_svg(s, 160))
                .map_or(Html::EMPTY, Html::raw);
            view.share = render(Share {
                url: d.validation_url.as_deref(),
                qr,
                copied: self.copied,
            })?;
            let rows = d
                .document
                .lines
                .iter()
                .map(|l| {
                    let mut row = FlexRow::new(l.line_number.to_string());
                    let q = l.quantity.normalize();
                    row.dom_id = Some(format!("einvoice-line-{}", l.line_number));
                    row.cell("number", Cell::text(l.line_number.to_string()))
                        .cell("description", Cell::text(&l.description))
                        .cell("classification", Cell::text(&l.classification_code))
                        // Stored precision and unit code are the authority's; unit waits in the picker.
                        .cell("quantity", Cell::text(bilibi_locale::money(q, q.scale())))
                        .cell("unit", Cell::text(l.unit_code.as_deref().unwrap_or("—")))
                        .cell(
                            "unit_price",
                            Cell::text(bilibi_locale::money_in_full(
                                l.unit_price,
                                d.document.currency_minor_units,
                            )),
                        )
                        .cell(
                            "amount",
                            Cell::text(crate::currency::shown(l.line_extension_amount)),
                        )
                        .cell(
                            "tax",
                            Cell::text(format!(
                                "{} · {}% · {}",
                                l.tax_type,
                                l.tax_rate.map_or("—".into(), |r| r.normalize().to_string()),
                                crate::currency::shown(l.tax_amount)
                            )),
                        )
                })
                .collect();
            view.lines = table(
                "einvoice-document-lines-table",
                "Lines",
                "lines_grid",
                &self.lines,
                rows,
            )?;
            let mut total_items: Vec<Fact> = [
                ("Tax exclusive", d.document.tax_exclusive_amount),
                ("Tax", d.document.tax_amount),
                ("Tax inclusive", d.document.tax_inclusive_amount),
                ("Total", d.document.payable_amount),
            ]
            .iter()
            .map(|(title, amount)| Fact {
                title,
                id: "",
                value: Html::text(&format!(
                    "{} {}",
                    crate::currency::shown(*amount),
                    d.document.currency_code
                )),
            })
            .collect();
            if let Some(rate) =
                crate::currency::foreign_rate(&d.document.currency_code, d.document.exchange_rate)
            {
                if let Some(rate_text) = crate::currency::format_rate(
                    &d.document.currency_code,
                    d.document.exchange_rate,
                ) {
                    total_items.push(Fact {
                        title: "Exchange rate",
                        id: "einvoice-document-exchange-rate",
                        value: Html::text(&rate_text),
                    });
                }
                if let Some(tax_myr) =
                    crate::currency::document_tax_in_tax_currency(&d.document, Some(rate))
                {
                    total_items.push(Fact {
                        title: "Tax (MYR)",
                        id: "einvoice-document-tax-myr",
                        value: Html::text(&format!(
                            "{} {tax_currency}",
                            crate::currency::shown(tax_myr),
                        )),
                    });
                }
                if let Some(payable_myr) =
                    crate::currency::convert(d.document.payable_amount, rate, TAX_PLACES)
                {
                    total_items.push(Fact {
                        title: "Total (MYR)",
                        id: "einvoice-document-payable-myr",
                        value: Html::text(&format!(
                            "{} {tax_currency}",
                            crate::currency::shown(payable_myr),
                        )),
                    });
                }
            }
            view.totals = render(Facts {
                id: "einvoice-document-totals",
                items: total_items,
            })?;
            let mut rows = Vec::new();
            for source in &d.sources {
                let s = &source.document;
                let key = s.id.to_string();
                let href = format!("{ADDRESS}/{}", s.id);
                let mut row = FlexRow::new(&key);
                row.dom_id = Some(format!("einvoice-source-{}", s.id));
                rows.push(
                    row.slot(
                        "number",
                        render(RecordLink {
                            workspace: self.framed,
                            kind: "finance/einvoice",
                            record_id: &key,
                            href: &href,
                            class: "",
                            body: Html::text(&s.code_number),
                        })?,
                    )
                    .cell(
                        "issued",
                        time_cell(&display, s.issued_at, Precision::Minute),
                    )
                    .cell(
                        "buyer",
                        Cell::text(s.counterparty_name.as_deref().unwrap_or("")),
                    )
                    .cell(
                        "lines",
                        Cell::text(
                            source
                                .line_numbers
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join(", "),
                        ),
                    )
                    .cell(
                        "payable",
                        Cell::text(format!(
                            "{} {}",
                            crate::currency::shown(s.payable_amount),
                            s.currency_code
                        )),
                    ),
                );
            }
            view.sources = table(
                "einvoice-document-sources-table",
                "Covered documents",
                "sources_grid",
                &self.sources,
                rows,
            )?;
            let people = self
                .pages
                .people(
                    db,
                    scope,
                    d.events
                        .iter()
                        .flat_map(|e| [e.actor_user_id, e.actor_impersonator_id]),
                )
                .await?;
            let ordered: Vec<&StatusEvent> = d.events.iter().rev().collect();
            let journal_hrefs: Vec<Option<String>> = ordered
                .iter()
                .map(|e| {
                    e.ledger_entry_id
                        .map(|id| format!("/finance/ledger/journals/entry-{id}"))
                })
                .collect();
            let events = ordered
                .iter()
                .zip(&journal_hrefs)
                .map(|(e, href)| {
                    let mut event = Event::new(
                        format!("einvoice-event-{}", e.sequence),
                        e.recorded_at,
                        sentence(&e.event),
                    );
                    event.circle = event_circle(&e.event);
                    event.person = actor(e, &people);
                    event.comment = event_comment(e);
                    event.details = event_details(e);
                    event.action = href.as_deref().map(|href| Button {
                        href,
                        body: Html::text("Open journal"),
                        ..Button::default()
                    });
                    event
                })
                .collect();
            view.events = render(History::new(
                "einvoice-document-events-list",
                "History",
                events,
                &display.timezone,
                display.mode.as_str(),
            ))?;
        }
        view.dialog =
            if let Some(modal) = &self.linked_note {
                modal.dialog()?
            } else if self.confirming {
                render(
                    ConfirmDialog {
                        id: "einvoice-document-cancel-confirmation",
                        consequence: "Cancel this document",
                        detail: "Ask the authority to cancel this e-invoice?",
                        confirm: "Send request",
                        working: "Cancelling…",
                        confirm_event: "cancel",
                        cancel_event: "close_cancel",
                    }
                    .destructive(),
                )?
            } else if self.cancelling {
                render(Modal {
                    id: "einvoice-document-cancel-modal",
                    title: "Cancel this document",
                    cancel_event: "close_cancel",
                    description: if self.document.as_ref().is_some_and(|d| {
                        d.ledger_entry_id.is_some() && d.reversal_entry_id.is_none()
                    }) {
                        "If the authority accepts, Bilibi will try to reverse the journal entry."
                    } else {
                        ""
                    },
                    body: render(CancelForm {
                        reason: Field::in_form("cancel", "reason")
                            .id("einvoice-document-cancel-reason")
                            .kind(InputKind::Textarea)
                            .label("Reason (1 to 300 characters)")
                            .value(&self.reason)
                            .required()
                            .attr("maxlength", "300"),
                    })?,
                    flash: Some(flash),
                    ..Default::default()
                })?
            } else {
                Html::EMPTY
            };
        view.render().map_err(|_| Error::Internal)
    }
}
impl LiveState<Scope, Error> for Detail {
    fn panels(&self) -> Vec<PanelSpec> {
        self.panels.iter().map(|panel| panel.spec.clone()).collect()
    }

    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            // What this event's action said. The host records a refusal in
            // Base Audit from the reply's notice, not from the painted flash.
            let mut notice = None;
            let mut opened = None;
            let reload = match request.input {
                LiveInput::Event(value) => {
                    let action = value.get("type").and_then(serde_json::Value::as_str);
                    if action == Some("open_linked_note") {
                        self.flash = None;
                        self.cancelling = false;
                        self.confirming = false;
                        if !self.pages.allowed(request.db, request.scope, ISSUE).await? {
                            self.flash =
                                Some((StatusKind::Error, bilibi_ui::forbidden("issue e-invoices")));
                            notice = self.flash.clone();
                        } else if let Some(d) = &self.document {
                            if linked_note::target(d, true, false)
                                == Some(linked_note::Target::Standalone)
                            {
                                self.linked_note = Some(
                                    linked_note::LinkedNoteModal::open(
                                        request.db,
                                        &self.pages,
                                        request.scope,
                                        d,
                                    )
                                    .await?,
                                );
                            }
                        }
                        false
                    } else if matches!(
                        action,
                        Some(
                            "close_linked_note"
                                | "linked_note_change"
                                | "linked_note_add_line"
                                | "linked_note_remove_line"
                                | linked_note::EVENT
                        )
                    ) {
                        if let Some(modal) = self.linked_note.as_mut() {
                            match modal
                                .event(
                                    request.db,
                                    &self.pages,
                                    request.scope,
                                    request.credential,
                                    value,
                                )
                                .await?
                            {
                                linked_note::Outcome::Stay => {}
                                linked_note::Outcome::Close => self.linked_note = None,
                                linked_note::Outcome::Opened(href, flash) => {
                                    self.linked_note = None;
                                    opened = Some((href, flash));
                                }
                            }
                        }
                        false
                    } else {
                        // Bilimbi keeps a flash across table, copy and typing
                        // events; only an action replaces it.
                        let acts = !matches!(
                            action,
                            Some("lines_grid" | "sources_grid")
                                | Some(
                                    "link-copied"
                                        | "cancel_reason"
                                        | "close_cancel"
                                        | "clear-flash"
                                )
                        );
                        if acts {
                            self.flash = None;
                        }
                        let reload = self
                            .event(request.db, request.scope, request.credential, value)
                            .await?;
                        if acts {
                            notice = self.flash.clone();
                        }
                        reload
                    }
                }
                _ => true,
            };
            if let Some((redirect, flash)) = opened {
                return Ok(LiveBody {
                    redirect: Some(redirect),
                    flash: Some(flash),
                    ..Default::default()
                });
            }
            if reload || self.document.is_none() {
                self.load(request.db, request.scope).await?;
            }
            Ok(LiveBody {
                html: self.body(request.db, request.scope).await?,
                notice,
                ..Default::default()
            })
        })
    }
}
