//! How an invoice or credit note reads: the document itself on the left
//! (customer, dates, lines, totals) and a narrow summary on the right
//! (status, amount due, receipts and credits, its journal, files), with Back,
//! its local actions as icon buttons, one "Non-local actions" menu and the one primary verb for its state in the header
//! (`bilibi_finance_ledger::DocumentLayout`, `RecordActions`). Every action
//! still raises the same event or opens the same page as before.
use super::{
    super::{
        account_html, documents::reference, format as f, fx, render, CUSTOMERS, INVOICES, RECEIPTS,
    },
    Document,
};
use bilibi_database::Result;
use bilibi_datetime::DisplayContext;
use bilibi_finance_ledger::{
    bottom_panels, header_panels, DocumentLayout, DocumentTotals, RecordAction, RecordActions,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Alert, BackLink, Button, ButtonVariant, Card, Cell, Combobox, EmptyState, Facts, FlexRow,
    Header, Html, InlineChoice, InlineEdit, InlineLongText, PageVariant, SectionHeading,
    StatusKind,
};
use serde_json::Value;

pub(super) const HEADER_ACTION_SLOT: &str = "record.receivables_document.actions";

impl Document {
    pub(super) async fn body(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<String> {
        let back = render(BackLink {
            href: INVOICES,
            id: "receivables-invoice-back",
            title: "Back to invoices",
            ..BackLink::default()
        })?;
        let Some(d) = self.record.clone() else {
            let mut missing = EmptyState::missing(
                "Document not found",
                "There is no such invoice or credit note in this company, or you cannot read it.",
            );
            missing.id = "receivables-invoice-missing".into();
            missing.action = back;
            return f::frame(
                "receivables-invoice",
                PageVariant::Detail,
                &self.flash,
                render(missing)?,
                None,
            );
        };
        let display = self.pages.display(db, scope).await?;
        let mut mentioned = vec![
            d.issued_by_user_id,
            d.issued_by_impersonator_id,
            d.discarded_by_user_id,
        ];
        for w in &d.write_offs {
            mentioned.push(Some(w.submitted_by_user_id));
            mentioned.push(w.submitted_by_impersonator_id);
            for e in &w.events {
                mentioned.push(Some(e.actor_user_id));
                mentioned.push(e.actor_impersonator_id);
            }
        }
        let people = self.pages.people(db, scope, mentioned).await?;
        let kind = f::kind_label(&d.kind);
        let customer_name = d
            .party_name
            .clone()
            .or_else(|| self.customer.as_ref().map(|c| c.name.clone()))
            .unwrap_or_default();
        let name = reference(&d);
        // Where the money is today; a balance read as of an earlier date
        // keeps the plain status, since "overdue" would be about today.
        let replaced = d
            .opening
            .as_ref()
            .is_some_and(|o| !o["replaced_by_batch_id"].is_null());
        let owed = match self
            .pages
            .today(db, scope)
            .await
            .parse::<jiff::civil::Date>()
        {
            Ok(today) if !self.balance_pins.is_object() => crate::records::owed(
                &d.kind,
                &d.status,
                replaced,
                d.total,
                d.outstanding,
                d.due_date.as_deref(),
                today,
            ),
            _ => None,
        };
        let status = f::money_status(&d.status, replaced, owed)?;

        let mut body = f::announce(d.id)?;
        body.push(&render(Header {
            title: Html::text(&name),
            title_actions: status.clone(),
            subtitle: &format!("{kind} for {customer_name}"),
            actions: self.header_actions(&d, back)?,
        })?);

        for p in &self.deposits {
            let figures = f::Figures::for_currency(&p.currency_code, p.currency_minor_units);
            let mut parts = vec![Html::text(&format!(
                "Deposit {} has {} {} left.",
                p.prepayment_reference,
                figures.money(p.remaining_amount),
                p.currency_code
            ))];
            let href = format!("{}/{}", crate::web::DEPOSITS, p.id);
            parts.push(if self.can_receive {
                f::link(
                    &format!("{href}?do=allocate&invoice={}", d.id),
                    "Apply to this invoice",
                )?
            } else {
                f::link(&href, "View deposit")?
            });
            body.push(&render(bilibi_ui::Cluster { parts })?);
        }

        let mut document = Html::EMPTY;
        if let Some(message) = self.issue_block.clone() {
            let mut text = Html::text(&message);
            if message.contains("Record a company address before issuing a taxable document.") {
                if let Some(company_id) = super::super::Pages::company(scope).filter(|id| *id > 0) {
                    let company = self.pages.company_name(db, scope).await;
                    text.push(&Html::text(" "));
                    text.push(&f::link(&format!("/companies/{company_id}"), &company)?);
                }
            }
            document.push(&render(Alert {
                id: "receivables-invoice-issue-block",
                kind: StatusKind::Warning,
                class: "mb-4",
                body: text,
            })?);
        }
        document.push(&self.document_card(&d, kind, &customer_name, &display)?);
        document.push(&self.lines_card(&d)?);
        document.push(&self.write_offs.body(
            &d,
            &self.accounts,
            &self.figures,
            &display,
            &people,
        )?);
        document.push(
            &self
                .credit_actions
                .body(
                    &self.pages,
                    d.id,
                    &d.kind,
                    &d.currency_code,
                    d.currency_minor_units,
                    &d.settlements,
                    &self.figures,
                )
                .await?,
        );
        let mut summary = self.summary_card(&d, status, owed, &display, &people)?;
        if let Some(status) = self.mail_status.as_deref() {
            let words = match status {
                "queued" => "Invoice email is queued.",
                "sent" => "Invoice email was sent.",
                "failed" => "The invoice email could not be sent. Try again.",
                _ => {
                    "Delivery could not be confirmed. Check with the recipient before sending again."
                }
            };
            summary.push(&render(Card {
                id: "invoice-mail-status",
                body: Html::text(words),
                ..Card::default()
            })?);
        }
        if let Some(applied) = self.applied_card(&d)? {
            summary.push(&applied);
        }
        if !self.balance_pins.is_object() {
            summary.push(&attachments_slot()?);
        }
        let document = bottom_panels(&self.panels, HEADER_ACTION_SLOT, document)?;
        body.push(&DocumentLayout::render(
            "receivables-invoice-layout",
            document,
            summary,
        )?);

        let modal = self.modal(&display)?;
        f::frame(
            "receivables-invoice",
            PageVariant::Detail,
            &self.flash,
            body,
            modal,
        )
    }

    /// Back, the local actions, the "Non-local actions" menu, then the one primary verb for this state:
    /// Issue a draft; Record receipt while an invoice is owed.
    fn header_actions(&self, d: &crate::Document, back: Html) -> Result<Html> {
        let here = format!("{INVOICES}/{}", d.id);
        let historical = self.balance_pins.is_object();
        let issued = d.status == "issued";
        let owed = d.outstanding.is_some_and(|m| m.is_positive());
        let mut items = Vec::new();
        let mut primary = None;
        if self.draft() {
            if self.can_issue {
                primary = Some(render(Button {
                    id: "receivables-invoice-issue",
                    button_type: "button",
                    event: "ask_issue",
                    variant: ButtonVariant::Primary,
                    body: Html::text(&format!("Issue {}", f::kind_label(&d.kind).to_lowercase())),
                    ..Button::default()
                })?);
            }
            if self.can_manage {
                items.push(RecordAction::here(
                    "trash",
                    "Discard draft",
                    &here,
                    "discard",
                ));
            }
        }
        if issued && !historical && d.kind == "invoice" {
            if self.can_issue && d.opening.is_none() {
                items.push(RecordAction::here(
                    "envelope",
                    "Send invoice",
                    &here,
                    "send",
                ));
            }
            if owed && self.can_receive {
                primary = Some(render(Button {
                    id: "receivables-invoice-receive",
                    href: &format!("{RECEIPTS}?receive={}", d.id),
                    variant: ButtonVariant::Primary,
                    body: Html::text("Record receipt"),
                    ..Button::default()
                })?);
            }
            if self.can_manage {
                items.push(RecordAction::link(
                    "New credit note",
                    format!("{INVOICES}?credit={}", d.id),
                ));
            }
            if owed && self.write_offs.can_propose() {
                // Rare and serious, so in the menu, not a one-click icon.
                items.push(RecordAction::link(
                    "Write off",
                    format!("{here}?{}=write_off", bilibi_finance_ledger::RECORD_DO),
                ));
            }
            if owed && self.can_contra {
                if let Some(cust) = &self.customer {
                    items.push(RecordAction::link(
                        "Contra settlement",
                        format!(
                            "/finance/ledger/contras?{}={}",
                            bilibi_records::DROP_PARAM,
                            cust.party.reference()
                        ),
                    ));
                }
            }
        }
        if let Some(start) = d.fiscal.start.as_ref().filter(|_| !historical) {
            items.push(RecordAction::link("Submit e-invoice", start.clone()));
        }
        if issued && d.opening.is_none() && matches!(d.kind.as_str(), "invoice" | "credit_note") {
            items.push(RecordAction::local(
                "printer",
                "Print",
                format!("{INVOICES}/{}/pdf", d.id),
            ));
        }
        let mut html = RecordActions::render(
            back,
            "receivables-invoice-actions",
            &reference(d),
            items,
            None,
        )?;
        html.push(&header_panels(&self.panels, HEADER_ACTION_SLOT)?);
        if let Some(primary) = primary {
            html.push(&primary);
        }
        Ok(html)
    }

    /// The document as the customer reads it: who, when, what for, and the
    /// details it was issued with.
    fn document_card(
        &self,
        d: &crate::Document,
        kind: &str,
        customer: &str,
        display: &DisplayContext,
    ) -> Result<Html> {
        let editable = self.editable();
        // A date reads as the pages write dates ("9 Nov 2026") and edits in
        // the shared date box, which takes that form, 9/11/2026 or a calendar
        // pick. `empty` says what the document gets when the draft has none.
        let date_fact = |key: &str,
                         label: &'static str,
                         value: &str,
                         empty: &str|
         -> Result<bilibi_ui::Fact<'static>> {
            let mut field = f::inline(
                key,
                label,
                value,
                d.id,
                "save_draft",
                editable,
                &self.statuses,
            )
            .input_type("date");
            match value.parse::<jiff::civil::Date>() {
                Ok(date) => field = field.display_value(display.render_date(date)),
                Err(_) if value.is_empty() && self.draft() => field = field.display_value(empty),
                Err(_) => {}
            }
            Ok(f::fact_html(label, render(InlineEdit { field })?))
        };
        // An issued document names its customer under "Billed to".
        let mut items = Vec::new();
        if d.status != "issued" {
            items.push(f::fact_html(
                "Customer",
                f::link(&format!("{CUSTOMERS}/{}", d.customer_id), customer)?,
            ));
        }
        if let Some(credited) = d.credited_document_id {
            items.push(f::fact_html(
                "Credits invoice",
                f::link(
                    &format!("{INVOICES}/{credited}"),
                    &self.credited.clone().unwrap_or_else(|| "Invoice".into()),
                )?,
            ));
        }
        items.push(date_fact(
            "issue_date",
            "Issue date",
            d.issue_date.as_deref().unwrap_or(""),
            "The day you issue it",
        )?);
        items.push(date_fact(
            "due_date",
            "Due date",
            if d.kind == "opening_credit" {
                d.opening
                    .as_ref()
                    .and_then(|v| v["due_date"].as_str())
                    .unwrap_or("—")
            } else {
                d.due_date.as_deref().unwrap_or("")
            },
            "From the payment terms",
        )?);
        if d.kind == "invoice"
            && self.draft()
            && d.sales_order.is_none()
            && d.sales_delivery.is_none()
            && self.fx_catalog.listed()
        {
            let mut field = f::inline(
                "currency_code",
                "Currency",
                &d.currency_code,
                d.id,
                "save_draft",
                editable,
                &self.statuses,
            );
            field.allow_empty = false;
            let editor = Combobox::new("receivables-invoice-currency_code-input", "currency_code")
                .aria_label("Currency")
                .placeholder(&self.figures.currency)
                .wrapper_class("mb-0")
                .value(&d.currency_code)
                .options(self.fx_catalog.choices());
            items.push(f::fact_html(
                "Currency",
                render(InlineChoice {
                    field,
                    display: Html::text(&d.currency_code),
                    editor: render(editor)?,
                })?,
            ));
        } else if fx::is_foreign_code(&d.currency_code, &self.figures.currency) {
            items.push(f::fact("Currency", &d.currency_code));
        }
        if fx::is_foreign_code(&d.currency_code, &self.figures.currency) {
            if self.draft() {
                let current_rate = d.exchange_rate.map(f::decimal).unwrap_or_default();
                let mut field = f::inline(
                    "exchange_rate",
                    "Exchange rate",
                    &current_rate,
                    d.id,
                    "save_draft",
                    editable,
                    &self.statuses,
                );
                let display_text = match d.exchange_rate {
                    Some(rate) => fx::format_rate(
                        &d.currency_code,
                        &self.figures.currency,
                        rate,
                        d.rate_type.as_deref(),
                    ),
                    None => format!(
                        "Looked up on issue ({})",
                        d.rate_type
                            .as_deref()
                            .unwrap_or(crate::fx::DEFAULT_RATE_TYPE)
                    ),
                };
                field = field.display_value(display_text).hint(format!(
                    "1 {} in {} (leave empty for the issue-date spot rate).",
                    d.currency_code, self.figures.currency
                ));
                items.push(f::fact_html("Exchange rate", render(InlineEdit { field })?));
            } else if let Some(rate) = d.exchange_rate {
                items.push(f::fact(
                    "Exchange rate",
                    &fx::format_rate(
                        &d.currency_code,
                        &self.figures.currency,
                        rate,
                        d.rate_type.as_deref(),
                    ),
                ));
            }
        }
        if d.kind == "invoice" {
            if self.draft()
                && (!self.cash_discount_terms.is_empty() || d.cash_discount_term_id.is_some())
            {
                let current = d
                    .cash_discount_term_id
                    .map(|id| id.to_string())
                    .unwrap_or_default();
                let field = f::inline(
                    "cash_discount_term_id",
                    "Early-payment cash discount",
                    &current,
                    d.id,
                    "save_draft",
                    editable,
                    &self.statuses,
                );
                let editor = Combobox::new(
                    "receivables-invoice-cash_discount_term_id-input",
                    "cash_discount_term_id",
                )
                .aria_label("Early-payment cash discount")
                .placeholder("None")
                .wrapper_class("mb-0")
                .value(current)
                .options(f::discount_term_choices(&self.cash_discount_terms, "None"));
                items.push(f::fact_html(
                    "Early-payment cash discount",
                    render(InlineChoice {
                        field,
                        display: Html::text(&f::discount_term_label(
                            &self.cash_discount_terms,
                            d.cash_discount_term_id,
                            d.issue_date.as_deref(),
                        )),
                        editor: render(editor)?,
                    })?,
                ));
            } else if d.cash_discount_term_id.is_some() {
                items.push(f::fact(
                    "Early-payment cash discount",
                    &f::discount_term_label(
                        &self.cash_discount_terms,
                        d.cash_discount_term_id,
                        d.issue_date.as_deref(),
                    ),
                ));
            }
        }
        if self.draft() {
            items.push(f::fact(
                "Series",
                self.series.as_ref().map_or("—", |s| s.name.as_str()),
            ));
        }
        if let (Some(kind), Some(source_id)) = (d.source_kind.as_deref(), d.source_id) {
            let href = match kind {
                "commerce/quotation" => format!("/commerce/quotations/{source_id}"),
                "commerce/sales_order" => format!("/commerce/sales-orders/{source_id}"),
                _ => String::new(),
            };
            if !href.is_empty() {
                // TODO(copy): use the quotation or sales order number when Commerce sends one. The link shows the source id.
                let title = if kind == "commerce/sales_order" {
                    "Sales order"
                } else {
                    "Quotation"
                };
                let link = render(Button {
                    id: "receivables-invoice-source",
                    href: &href,
                    body: Html::text(&format!("#{source_id}")),
                    ..Button::default()
                })?;
                items.push(f::fact_html(title, link));
            }
        }
        if let Some(order) = &d.sales_order {
            items.push(f::fact("Sales order", &order.order_number));
            if order.status == "cancelled" {
                items.push(f::fact("Order status", "Cancelled — review this invoice."));
            }
        } else if let Some(delivery) = &d.sales_delivery {
            items.push(f::fact("Sales order", &delivery.order_number));
            items.push(f::fact("Delivery order", &delivery.delivery_number));
            if delivery.order_status.as_deref() == Some("cancelled") {
                items.push(f::fact("Order status", "Cancelled — review this invoice."));
            }
        } else if let Some(ret) = &d.sales_return {
            items.push(f::fact("Sales order", &ret.order_number));
            items.push(f::fact("Sales return", &ret.return_number));
        }
        if self.draft() {
            let mut field = f::inline(
                "description",
                "Description",
                d.description.as_deref().unwrap_or(""),
                d.id,
                "save_draft",
                editable,
                &self.statuses,
            );
            if editable {
                field.placeholder = "Add a description".into();
            }
            items.push(f::fact_html(
                "Description",
                render(InlineLongText { field, rows: 3 })?,
            ));
        } else if d.description.is_some() {
            items.push(f::fact("Description", f::optional(&d.description)));
        }
        if let Some(opening) = &d.opening {
            items.extend(self.opening_facts(d, opening));
        }
        if d.status == "issued" {
            if let Some(bank) = d
                .print_facts
                .as_ref()
                .map(|facts| facts.bank_details.trim())
                .filter(|bank| !bank.is_empty())
            {
                items.push(f::fact("Bank details", bank));
            }
        }
        let mut b = render(SectionHeading {
            id: "receivables-invoice-document-heading",
            title: kind,
            ..SectionHeading::default()
        })?;
        b.push(&render(Facts {
            id: "receivables-invoice-facts",
            items,
        })?);
        if d.status == "issued" {
            let mut party = render(SectionHeading {
                id: "receivables-invoice-party-heading",
                title: "Billed to",
                class: "mt-6",
                ..SectionHeading::default()
            })?;
            party.push(&render(Facts {
                id: "receivables-invoice-party",
                items: vec![
                    f::fact_html(
                        "Name",
                        f::link(&format!("{CUSTOMERS}/{}", d.customer_id), customer)?,
                    ),
                    f::fact("Tax ID", f::optional(&d.party_tax_identifier)),
                    f::fact(
                        "Registration number",
                        f::optional(&d.party_registration_identifier),
                    ),
                    f::fact("Email", f::optional(&d.party_email)),
                    f::fact("Phone", f::optional(&d.party_phone)),
                    f::fact("Address", &billed_address(d)),
                ],
            })?);
            b.push(&party);
        }
        render(Card {
            id: "receivables-invoice-document",
            role: "region",
            labelledby: "receivables-invoice-document-heading",
            body: b,
            ..Card::default()
        })
    }

    fn opening_facts(&self, d: &crate::Document, opening: &Value) -> Vec<bilibi_ui::Fact<'static>> {
        let text = |key: &str| opening[key].as_str().unwrap_or("").to_owned();
        let doc_figures = f::Figures::for_currency(&d.currency_code, d.currency_minor_units);
        let mut items = vec![
            f::fact(
                "Opening item",
                f::opening_item_kind_label(opening["item_kind"].as_str().unwrap_or("")),
            ),
            f::fact("Source system", &text("source_system")),
            f::fact("Source reference", &text("source_reference")),
            f::fact("Source document", &text("document_reference")),
            f::fact(
                "Conversion date",
                &bilibi_finance_ledger::dates::display_text(&text("conversion_date")),
            ),
        ];
        if let Some(value) = opening["original_total"]
            .as_str()
            .and_then(|v| v.parse::<rust_decimal::Decimal>().ok())
        {
            let orig_text = if fx::is_foreign_code(&d.currency_code, &self.figures.currency) {
                match opening["functional_original_total"]
                    .as_str()
                    .and_then(|v| v.parse::<rust_decimal::Decimal>().ok())
                {
                    Some(func) => format!(
                        "{} {} ({} {})",
                        doc_figures.decimal(value),
                        d.currency_code,
                        self.figures.decimal(func),
                        self.figures.currency
                    ),
                    None => format!("{} {}", doc_figures.decimal(value), d.currency_code),
                }
            } else {
                doc_figures.beside(&doc_figures.decimal(value))
            };
            items.push(f::fact("Original total", &orig_text));
        }
        if let Some(batch) = opening["replaced_by_batch_id"].as_i64() {
            items.push(f::fact(
                "Opening register",
                &format!("Replaced by register {batch}; kept as source evidence."),
            ));
        }
        items
    }

    /// The lines, the tax summary and the totals, as one part of the document.
    fn lines_card(&mut self, d: &crate::Document) -> Result<Html> {
        let doc_figures = f::Figures::for_currency(&d.currency_code, d.currency_minor_units);
        let is_foreign = fx::is_foreign_code(&d.currency_code, &self.figures.currency);
        self.lines_cols
            .load(&d.lines, |l| l.line_number.to_string());
        self.tax_cols.load(&d.tax_lines, |t| t.id.to_string());
        let mut line_rows = Vec::new();
        for l in &d.lines {
            let mut row = FlexRow::new(l.line_number.to_string());
            row.dom_id = Some(format!("receivables-invoice-line-{}", l.line_number));
            line_rows.push(
                row.cell("number", Cell::text(l.line_number.to_string()))
                    .cell("description", Cell::text(&l.description))
                    .slot("quantity", f::tabular(&f::quantity(l.quantity))?)
                    .slot(
                        "unit_price",
                        f::tabular(&doc_figures.beside(&doc_figures.decimal(l.unit_price)))?,
                    )
                    .slot("account", account_html(&self.accounts, l.account_id)?)
                    .cell(
                        "tax",
                        Cell::text(match (l.tax_code_id, l.tax_rate) {
                            (Some(id), Some(rate)) => {
                                format!("{} ({}%)", self.tax_code(Some(id)), f::decimal(rate))
                            }
                            (Some(id), None) => self.tax_code(Some(id)),
                            _ => "—".into(),
                        }),
                    )
                    .slot(
                        "tax_amount",
                        f::tabular(&doc_figures.beside(&doc_figures.money(l.tax_amount)))?,
                    )
                    .slot(
                        "amount",
                        f::tabular(&doc_figures.beside(&doc_figures.money(l.amount)))?,
                    ),
            );
        }
        let mut tax_rows = Vec::new();
        for t in &d.tax_lines {
            let mut row = FlexRow::new(t.id.to_string());
            row.dom_id = Some(format!("receivables-invoice-tax-{}", t.id));
            tax_rows.push(
                row.cell("code", Cell::text(&t.tax_code))
                    .slot("rate", f::tabular(&format!("{}%", f::decimal(t.tax_rate)))?)
                    .slot(
                        "taxable",
                        fx::dual_money_cell(
                            t.taxable_amount,
                            &d.currency_code,
                            d.currency_minor_units,
                            d.exchange_rate.map(|_| t.functional_taxable_amount),
                            &self.figures,
                        )?,
                    )
                    .slot(
                        "tax",
                        fx::dual_money_cell(
                            t.tax_amount,
                            &d.currency_code,
                            d.currency_minor_units,
                            d.exchange_rate.map(|_| t.functional_tax_amount),
                            &self.figures,
                        )?,
                    ),
            );
        }
        let edit = if self.editable() {
            render(Button {
                id: "receivables-invoice-edit-lines",
                button_type: "button",
                event: "edit_lines",
                body: Html::text(if d.lines.is_empty() {
                    "Add lines"
                } else {
                    "Edit lines"
                }),
                ..Button::default()
            })?
        } else {
            Html::EMPTY
        };
        let mut b = render(SectionHeading {
            title: "Lines",
            id: "receivables-invoice-lines-heading",
            class: "p-5 pb-0",
            actions: edit,
            ..SectionHeading::default()
        })?;
        b.push(&f::phone_table(
            &self.lines_cols,
            "lines_grid",
            "Lines",
            line_rows,
            if self.draft() {
                "No lines yet."
            } else {
                "This document has no lines."
            },
            &["description", "quantity", "unit_price", "amount"],
        )?);
        if !d.tax_lines.is_empty() {
            b.push(&render(SectionHeading {
                title: "Tax summary",
                class: "p-5 pb-0",
                ..SectionHeading::default()
            })?);
            let tax = f::phone_table(&self.tax_cols, "tax_grid", "Tax summary", tax_rows, "", &[])?;
            b.push(&tax);
        }
        let mut totals_rows = vec![
            (
                "Subtotal",
                doc_figures.beside(&doc_figures.money(d.subtotal)),
            ),
            ("Tax", doc_figures.beside(&doc_figures.money(d.tax_total))),
            ("Total", doc_figures.beside(&doc_figures.money(d.total))),
        ];
        if is_foreign && d.exchange_rate.is_some() {
            totals_rows.push((
                "Book total",
                self.figures.beside(&self.figures.money(d.functional_total)),
            ));
        }
        b.push(&DocumentTotals::render(
            "receivables-invoice-totals",
            totals_rows,
        )?);
        render(Card {
            id: "receivables-invoice-lines",
            role: "region",
            labelledby: "receivables-invoice-lines-heading",
            inner_class: "p-0",
            body: b,
            ..Card::default()
        })
    }
}

/// The billing address frozen on an issued document, as one line.
fn billed_address(d: &crate::Document) -> String {
    let mut lines: Vec<String> = [&d.party_line1, &d.party_line2, &d.party_line3]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let place = [
        &d.party_postcode,
        &d.party_locality,
        &d.party_admin1_code,
        &d.party_country_iso,
    ]
    .into_iter()
    .flatten()
    .cloned()
    .collect::<Vec<_>>()
    .join(" ");
    if !place.is_empty() {
        lines.push(place);
    }
    if lines.is_empty() {
        "—".into()
    } else {
        lines.join(", ")
    }
}

#[derive(askama::Template)]
#[template(
    source = r#"<div id="receivables-invoice-attachments-slot" data-live-ignore><div id="receivables-invoice-attachments"></div></div>"#,
    ext = "html"
)]
struct AttachmentsSlot;

fn attachments_slot() -> Result<Html> {
    render(AttachmentsSlot)
}
