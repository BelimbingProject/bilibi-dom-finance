//! How a bill or debit note reads, as its twin the invoice does: the document
//! on the left (supplier, dates, lines, totals, the three-way match) and a
//! narrow summary on the right (status, amount due, its journal, who recorded,
//! approved and posted it, files), with Back, its local actions as icon buttons, one "Non-local actions" menu and the one
//! primary verb for its state in the header
//! (`bilibi_finance_ledger::DocumentLayout`, `RecordActions`).
use super::{
    super::{
        bill_form::setup::{heads_up, payables_step},
        company, format as f, render, INDEX, NEW_PAYMENT,
    },
    table, Attention, Bill, Corrects, Dialog, DialogView, ExceptionView, MatchResult, Missing,
};
use crate::{
    Document, APPROVE_DOCUMENTS, APPROVE_MATCH, CREATE_DOCUMENTS, MANAGE_SETTINGS, POST_DOCUMENTS,
    SUBMIT_PAYMENTS,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_finance_ledger::{
    AccountName, DocumentLayout, DocumentTotals, MinorUnits, Money, Owed, People, RecordAction,
    RecordActions,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    history::{Circle, Event, History, Person},
    BackLink, BadgeKind, Button, ButtonVariant, Card, Cell, EmptyState, Fact, Facts, FlashMap,
    FlexRow, Html, SectionHeading, NO_FLASH,
};
use serde_json::Value;

/// What this person may do to the bill now.
struct Can {
    approve: bool,
    post: bool,
    match_: bool,
    create: bool,
    pay: bool,
}

impl Bill {
    pub(in crate::web) async fn body(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
    ) -> Result<String> {
        let mut flash = NO_FLASH;
        if let Some((kind, message)) = &self.flash {
            match kind {
                bilibi_ui::StatusKind::Success => flash.success = message,
                bilibi_ui::StatusKind::Warning => flash.warning = message,
                bilibi_ui::StatusKind::Error => flash.error = message,
                bilibi_ui::StatusKind::Info => flash.info = message,
            }
        }
        let back = render(BackLink {
            href: INDEX,
            id: "payables-bill-back",
            title: "Back to bills",
            ..BackLink::default()
        })?;
        let Some(d) = &self.document else {
            let mut missing = if self.read_failed {
                EmptyState::missing(
                    "Document and payment history unavailable",
                    "Reload the page to try again.",
                )
            } else {
                EmptyState::missing(
                    "Document not found",
                    "There is no such document for this company, or it cannot be read with your current access.",
                )
            };
            missing.id = "payables-bill-missing".into();
            missing.action = back;
            return Missing {
                flash,
                missing: render(missing)?,
            }
            .render()
            .map_err(|_| Error::Internal);
        };
        let historical = self.balance_pins.is_object();
        let can = Can {
            approve: !historical && self.pages.allowed(db, scope, APPROVE_DOCUMENTS).await?,
            post: !historical && self.pages.allowed(db, scope, POST_DOCUMENTS).await?,
            match_: !historical && self.pages.allowed(db, scope, APPROVE_MATCH).await?,
            create: !historical && self.pages.allowed(db, scope, CREATE_DOCUMENTS).await?,
            pay: !historical && self.pages.allowed(db, scope, SUBMIT_PAYMENTS).await?,
        };
        let display = self.pages.display(db, scope).await?;
        let mut mentioned = vec![
            Some(d.created_by_user_id),
            d.created_by_impersonator_id,
            d.approved_by_user_id,
            d.approved_by_impersonator_id,
            d.posted_by_user_id,
            d.posted_by_impersonator_id,
            d.voided_by_user_id,
            d.voided_by_impersonator_id,
        ];
        for e in &d.match_events {
            mentioned.push(Some(e.actor_user_id));
            mentioned.push(e.actor_impersonator_id);
        }
        let people = self.pages.people(db, scope, mentioned).await?;
        let book_units = self.units;
        let units = self.doc_units.or(book_units);
        // Where the money is today; a balance read as of an earlier date
        // keeps the plain status, since "overdue" would be about today.
        let replaced = d
            .opening
            .as_ref()
            .is_some_and(|o| !o["replaced_by_batch_id"].is_null());
        let owed = match d.outstanding {
            Some(outstanding)
                if !historical
                    && !replaced
                    && d.document_type == "bill"
                    && d.status == "posted" =>
            {
                Some(Owed::of(
                    d.total.amount(),
                    outstanding.amount(),
                    Some(d.due_date),
                    self.pages.today(db, scope).await?,
                ))
            }
            _ => None,
        };
        let status = match owed {
            Some(owed) => owed.badges(),
            None if replaced && d.status == "posted" => {
                f::badge("Replaced", BadgeKind::Neutral, true)?
            }
            None => f::status(&d.status)?,
        };

        let mut document = self.document_card(d)?;
        document.push(&self.lines_card(d, units, book_units)?);
        if let Some(matches) = self.match_card(d)? {
            document.push(&matches);
        }
        if let Some(events) = self.events_card(d, &display, &people)? {
            document.push(&events);
        }
        if let Some(settlements) = self.settlements_card(d, units, book_units)? {
            document.push(&settlements);
        }
        document.push(&super::super::credits::body(
            &self.credit_actions,
            &d.document_type,
            &d.settlements,
            units,
        )?);
        let mut summary = self.summary_card(
            d,
            status.clone(),
            owed,
            units,
            book_units,
            &display,
            &people,
        )?;
        summary.push(&render(AttachmentsSlot)?);

        let mut parts = Vec::new();
        let mut needs_setup = false;
        if let (true, Some(company)) = (d.status == "draft" && can.approve, company(scope)) {
            let can_settings = self.pages.holds(db, scope, MANAGE_SETTINGS).await?;
            if let Some(step) = payables_step(&self.pages, db, scope, company, can_settings).await?
            {
                needs_setup = true;
                parts.push(heads_up("payables-bill-setup", &[step])?);
            }
        }
        let advances = self.advances.for_bill(d.id, &d.currency_code)?;
        if !advances.is_empty() {
            parts.push(advances);
        }
        if let Some(check) = super::super::supplier_issues::bill_card(
            &self.supplier_issues,
            d.id,
            &d.status,
            can.create && can.approve,
        )? {
            parts.push(check);
        }
        if let Some(attention) = self.attention(d)? {
            parts.push(attention);
        }
        parts.push(DocumentLayout::render(
            "payables-bill-layout",
            document,
            summary,
        )?);
        let mut title_actions = status;
        if !self.supplier_issues.is_empty() {
            title_actions.push(&f::badge(
                "Needs supplier check",
                BadgeKind::Warning,
                false,
            )?);
        }
        if let Some(status) = d.match_status.as_deref() {
            title_actions.push(&f::match_badge(status, "Match: ")?);
        }
        let dialog = if let Some(record) = &self.debit_note {
            Some(record.dialog()?)
        } else {
            match self.dialog {
                Some(Dialog::Void) => Some(DialogView::new("void", &self.reason)),
                Some(Dialog::ApproveException { .. }) => {
                    Some(DialogView::new("approve-exception", &self.reason))
                }
                None => None,
            }
            .map(render)
            .transpose()?
        };
        View {
            flash,
            record: d.id,
            title: self.heading(d),
            subtitle: self.subtitle(d),
            title_actions,
            actions: self.header_actions(d, &can, needs_setup, back)?,
            parts,
            dialog,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    /// "Bill from Acme" under a numbered title; the supplier's own number
    /// while it has none of ours.
    fn subtitle(&self, d: &Document) -> String {
        match (d.document_number, d.party_document_number.as_deref()) {
            (Some(_), _) => format!("{} from {}", f::kind(&d.document_type), d.party.name),
            (None, Some(number)) => format!("Supplier's invoice {number}"),
            (None, None) => String::new(),
        }
    }

    /// Back, the local actions, the "Non-local actions" menu, then the one primary verb for this state:
    /// Approve a draft (once Payables is set up), Post an approved bill, Request payment while it is owed.
    fn header_actions(
        &self,
        d: &Document,
        can: &Can,
        needs_setup: bool,
        back: Html,
    ) -> Result<Html> {
        let here = format!("{INDEX}/{}", d.id);
        let bill = d.document_type == "bill";
        let mut items = Vec::new();
        let mut secondary = None;
        let mut primary = None;
        let event = |id: &str, event: &str, label: &str| {
            render(Button {
                id,
                button_type: "button",
                event,
                variant: ButtonVariant::Primary,
                body: Html::text(label),
                ..Button::default()
            })
        };
        match d.status.as_str() {
            "draft" => {
                if can.approve && !needs_setup {
                    // Approving posts in the same write, so the button says
                    // what goes into the books.
                    let label = if can.post {
                        format!(
                            "Approve and post {} {}",
                            d.currency_code,
                            d.total.display(self.doc_units.or(self.units))
                        )
                    } else {
                        "Approve".into()
                    };
                    primary = Some(event("payables-bill-approve", "approve", &label)?);
                }
                if can.create && can.approve && bill {
                    items.push(RecordAction::local(
                        "pencil-square",
                        "Correct draft",
                        format!("{INDEX}?correct={}", d.id),
                    ));
                }
            }
            "approved" | "held" => {
                if can.post {
                    primary = Some(event("payables-bill-post", "post", "Post")?);
                }
                if can.match_ && d.match_status.as_deref() == Some("held") {
                    items.push(RecordAction::here(
                        "check-badge",
                        "Approve exceptions",
                        &here,
                        "approve_exception",
                    ));
                }
            }
            "posted" if bill => {
                if can.pay && d.outstanding.is_some_and(|m| m.is_positive()) {
                    primary = Some(render(Button {
                        id: "payables-bill-pay",
                        href: &format!("{NEW_PAYMENT}?bill={}", d.id),
                        variant: ButtonVariant::Primary,
                        body: Html::text("Request payment"),
                        ..Button::default()
                    })?);
                }
                if can.create {
                    secondary = Some(render(Button {
                        id: "payables-bill-debit-note",
                        button_type: "button",
                        event: "show_debit_note",
                        body: Html::text("Record debit note"),
                        ..Button::default()
                    })?);
                }
                if self.can_contra && d.outstanding.is_some_and(|m| m.is_positive()) {
                    if let Some(party_ref) = &self.contra_party {
                        items.push(RecordAction::link(
                            "Contra settlement",
                            format!(
                                "/finance/ledger/contras?{}={}",
                                bilibi_records::DROP_PARAM,
                                party_ref
                            ),
                        ));
                    }
                }
            }
            _ => {}
        }
        if can.approve && matches!(d.status.as_str(), "draft" | "approved" | "held") {
            items.push(RecordAction::here("no-symbol", "Void", &here, "void"));
        }
        let mut html =
            RecordActions::render(back, "payables-bill-actions", &self.heading(d), items, None)?;
        if let Some(secondary) = secondary {
            html.push(&secondary);
        }
        if let Some(primary) = primary {
            html.push(&primary);
        }
        Ok(html)
    }

    /// The document as the supplier sent it.
    fn document_card(&self, d: &Document) -> Result<Html> {
        let mut items = vec![
            f::fact("Supplier", &d.party.name),
            f::fact(
                "Supplier's invoice number",
                f::optional(&d.party_document_number),
            ),
            f::fact(
                "Date",
                &bilibi_finance_ledger::dates::display(d.document_date),
            ),
        ];
        if d.document_type != "opening_credit" {
            items.push(f::fact(
                "Due date",
                &bilibi_finance_ledger::dates::display(d.due_date),
            ));
        }
        if d.currency_code != d.book_currency_code {
            items.push(f::fact("Currency", &d.currency_code));
            items.push(f::fact(
                "Exchange rate",
                &super::super::fx::format_rate_pair(
                    d.exchange_rate,
                    &d.currency_code,
                    &d.book_currency_code,
                ),
            ));
        }
        if d.description.is_some() {
            items.push(f::fact("Description", f::optional(&d.description)));
        }
        if let Some(record) = d.corrects_document_id {
            items.push(Fact {
                title: "Corrects",
                value: render(Corrects { record })?,
                ..Fact::default()
            });
        }
        if let Some(opening) = &d.opening {
            items.extend(self.opening_facts(opening));
        }
        let mut b = render(SectionHeading {
            id: "payables-bill-document-heading",
            title: f::kind(&d.document_type),
            ..SectionHeading::default()
        })?;
        b.push(&render(Facts {
            id: "payables-bill-document-facts",
            items,
        })?);
        b.push(&render(SectionHeading {
            id: "payables-bill-party-heading",
            title: "Supplier details",
            class: "mt-4",
            ..SectionHeading::default()
        })?);
        b.push(&render(Facts {
            id: "payables-bill-party-facts",
            items: vec![
                f::fact("Tax ID", f::optional(&d.party.tax_id)),
                f::fact("Registration number", f::optional(&d.party.registration_id)),
                f::fact("Address", f::optional(&d.party.address)),
            ],
        })?);
        render(Card {
            id: "payables-bill-facts",
            role: "region",
            labelledby: "payables-bill-document-heading",
            body: b,
            ..Card::default()
        })
    }

    fn opening_facts(&self, opening: &Value) -> Vec<Fact<'static>> {
        let text = |key: &str| opening[key].as_str().unwrap_or("").to_owned();
        let mut items = vec![
            f::fact(
                "Opening item",
                f::opening_item_kind(opening["item_kind"].as_str().unwrap_or("")),
            ),
            f::fact("Source system", &text("source_system")),
            f::fact("Source reference", &text("source_reference")),
            f::fact(
                "Conversion date",
                &bilibi_finance_ledger::dates::display_text(&text("conversion_date")),
            ),
        ];
        if let Some(amount) = opening["original_total"]
            .as_str()
            .and_then(|v| v.parse::<rust_decimal::Decimal>().ok())
        {
            items.push(f::fact(
                "Original total",
                &bilibi_finance_ledger::Money::display_decimal(amount, self.units),
            ));
        }
        if let Some(batch) = opening["replaced_by_batch_id"].as_i64() {
            items.push(f::fact(
                "Opening register",
                &format!("Replaced by register {batch}; kept as source evidence."),
            ));
        }
        items
    }

    fn lines_card(
        &self,
        d: &Document,
        units: Option<MinorUnits>,
        book_units: Option<MinorUnits>,
    ) -> Result<Html> {
        let mut rows = Vec::new();
        for l in &d.lines {
            let mut row = FlexRow::new(l.id.to_string());
            row.dom_id = Some(format!("payables-line-{}", l.line_number));
            rows.push(
                row.cell("number", Cell::text(l.line_number.to_string()))
                    .cell("description", Cell::text(&l.description))
                    .slot("account", AccountName::label(&self.account(l.account_id))?)
                    .cell(
                        "order_line",
                        Cell::text(l.order_line_id.map_or_else(
                            || f::optional(&l.external_order_line_id).to_owned(),
                            |id| self.order_line(id, None),
                        )),
                    )
                    .cell("quantity", Cell::text(f::decimal(l.quantity)))
                    .cell("amount", Cell::text(l.amount.display(units))),
            );
        }
        let mut b = render(SectionHeading {
            id: "payables-bill-lines-heading",
            title: "Lines",
            class: "p-5 pb-0",
            ..SectionHeading::default()
        })?;
        // On a phone the order a line bills says more than its account.
        let ordered = d.lines.iter().any(|l| l.order_line_id.is_some());
        let second = if ordered { "order_line" } else { "account" };
        let phone = ["description", second, "quantity", "amount"];
        b.push(&table(&self.lines, "lines_grid", "Lines", &phone, rows)?);
        let mut totals = vec![
            ("Net", d.total_net.display(units)),
            ("Tax", d.total_tax.display(units)),
            ("Total", amount(d.total.display(units), &d.currency_code)),
        ];
        if d.currency_code != d.book_currency_code {
            totals.push((
                "Book equivalent",
                amount(
                    d.functional_total.display(book_units),
                    &d.book_currency_code,
                ),
            ));
        }
        b.push(&DocumentTotals::render("payables-bill-totals", totals)?);
        render(Card {
            id: "payables-bill-lines",
            role: "region",
            labelledby: "payables-bill-lines-heading",
            inner_class: "p-0",
            body: b,
            ..Card::default()
        })
    }

    /// "PO #7 line 2", as the order's own page names it.
    fn order_line(&self, id: i64, recorded: Option<i64>) -> String {
        let found = self.orders.get(&id);
        if let Some(line) = found.filter(|line| line.line_number.is_some()) {
            return line.reference();
        }
        match found.and_then(|line| line.order_number).or(recorded) {
            Some(order) => format!("PO #{order} · #{id}"),
            None => format!("#{id}"),
        }
    }

    pub(super) fn account(&self, id: i64) -> String {
        self.accounts
            .iter()
            .find(|a| a.0 == id)
            .map(|a| a.1.clone())
            .unwrap_or_else(|| "Account unavailable".into())
    }

    /// What the last three-way match compared, line by line.
    fn match_card(&self, d: &Document) -> Result<Option<Html>> {
        let Some(e) = f::last_match(d) else {
            return Ok(None);
        };
        let mut rows = Vec::new();
        for l in &e.lines {
            let mut row = FlexRow::new(l.line_number.to_string());
            row.dom_id = Some(format!("payables-match-line-{}", l.line_number));
            let result = if l.exceptions.is_empty() {
                f::badge("Matched", BadgeKind::Success, true)?
            } else {
                render(MatchResult {
                    details: l.exceptions.iter().map(|e| e.detail.as_str()).collect(),
                    compact: self.matches.mode() == bilibi_ui::RowMode::Compact,
                })?
            };
            rows.push(
                row.cell("number", Cell::text(l.line_number.to_string()))
                    .cell(
                        "order",
                        Cell::text(self.order_line(l.order_line_id, l.order_number)),
                    )
                    .cell(
                        "billed",
                        Cell::text(format!(
                            "{} at {}",
                            f::quantity(l.billed_quantity),
                            Money::display_decimal(l.billed_unit_price, None)
                        )),
                    )
                    .cell(
                        "ordered",
                        Cell::text(format!(
                            "{} at {}",
                            f::decimal(l.ordered_quantity),
                            l.ordered_unit_price.map_or_else(
                                || "—".into(),
                                |price| Money::display_decimal(price, None),
                            )
                        )),
                    )
                    .cell("received", Cell::text(f::decimal(l.received_quantity)))
                    .cell(
                        "billed_before",
                        Cell::text(f::quantity(l.previously_billed_quantity)),
                    )
                    .cell(
                        "tolerances",
                        Cell::text(format!(
                            "qty {} · price {}",
                            f::tolerance(&l.quantity_tolerance),
                            f::tolerance(&l.price_tolerance)
                        )),
                    )
                    .slot("result", result),
            );
        }
        let mut b = render(SectionHeading {
            id: "payables-bill-match-heading",
            title: "Three-way match",
            class: "p-5 pb-0",
            description: "Billed against ordered and received, within the tolerances in force.",
            ..SectionHeading::default()
        })?;
        let phone = ["order", "billed", "ordered", "received", "result"];
        b.push(&table(
            &self.matches,
            "matches_grid",
            "Match lines",
            &phone,
            rows,
        )?);
        Ok(Some(render(Card {
            id: "payables-bill-match",
            role: "region",
            labelledby: "payables-bill-match-heading",
            inner_class: "p-0",
            body: b,
            ..Card::default()
        })?))
    }

    fn events_card(
        &self,
        d: &Document,
        display: &DisplayContext,
        people: &People,
    ) -> Result<Option<Html>> {
        if d.match_events.is_empty() {
            return Ok(None);
        }
        let mut events = Vec::with_capacity(d.match_events.len());
        for e in d.match_events.iter().rev() {
            let mut event = Event::new(
                format!("payables-match-event-{}", e.id),
                f::timestamp(&e.occurred_at)?,
                sentence(&e.event),
            );
            event.circle = match e.event.as_str() {
                "posted" | "matched" | "exception_approved" => Circle::Done,
                "held" => Circle::Attention,
                "rejected" => Circle::Rejected,
                _ => Circle::Neutral,
            };
            event.person =
                Person::named(people.who(Some(e.actor_user_id), e.actor_impersonator_id));
            let count = f::exceptions(e);
            if count > 0 {
                event.tags.push(if count == 1 {
                    "1 exception".to_owned()
                } else {
                    format!("{count} exceptions")
                });
            }
            event.comment = e.reason.clone().filter(|s| !s.is_empty());
            events.push(event);
        }
        let mut b = render(SectionHeading {
            id: "payables-bill-match-events-heading",
            title: "Match history",
            ..SectionHeading::default()
        })?;
        b.push(&render(History::new(
            "payables-bill-match-events-list",
            "Match history",
            events,
            &display.timezone,
            display.mode.as_str(),
        ))?);
        Ok(Some(render(Card {
            id: "payables-bill-match-events",
            role: "region",
            labelledby: "payables-bill-match-events-heading",
            body: b,
            ..Card::default()
        })?))
    }

    /// The hold or post-posting review the three-way match put on the bill,
    /// above everything else.
    fn attention(&self, d: &Document) -> Result<Option<Html>> {
        if !matches!(
            d.match_status.as_deref(),
            Some("held" | "exception_approved" | "review_needed")
        ) {
            return Ok(None);
        }
        let review_needed = d.match_status.as_deref() == Some("review_needed");
        let last_match = f::last_match(d);
        Ok(Some(render(Attention {
            review_needed,
            approved: d.match_status.as_deref() == Some("exception_approved"),
            has_match: !review_needed && last_match.is_some(),
            exceptions: if review_needed {
                Vec::new()
            } else {
                last_match
                    .into_iter()
                    .flat_map(|e| &e.lines)
                    .flat_map(|l| {
                        l.exceptions.iter().map(move |e| ExceptionView {
                            line: l.line_number,
                            code: e.code.clone(),
                            detail: e.detail.clone(),
                        })
                    })
                    .collect()
            },
            reviews: d
                .match_reviews
                .iter()
                .filter(|r| r.status == "open")
                .map(|r| r.reason.clone())
                .collect(),
        })?))
    }
}

pub(super) fn amount(text: String, currency: &str) -> String {
    format!("{text} {currency}")
}

/// A stored word ("exception_approved") as a sentence-case label.
fn sentence(word: &str) -> String {
    let text = word.replace('_', " ");
    let mut chars = text.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[derive(Template)]
#[template(path = "bill.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    record: i64,
    title: String,
    subtitle: String,
    title_actions: Html,
    actions: Html,
    parts: Vec<Html>,
    dialog: Option<Html>,
}

#[derive(Template)]
#[template(
    source = r#"<div id="payables-bill-attachments-slot" data-live-ignore><div id="payables-bill-attachments"></div></div>"#,
    ext = "html"
)]
struct AttachmentsSlot;
