//! The New invoice and New credit note dialog of the Invoices list: customer,
//! dates, lines and live totals together, as New bill is in Payables. Save
//! draft calls `draft.create`. Issue saves the same draft, then asks for the
//! `document.issue` review and shows its confirmation here, so an invoice is
//! entered and issued without leaving the list; a refused or cancelled issue
//! opens the saved draft's page, where nothing typed is lost.
use super::{Documents, Errors};
use crate::web::{
    format as f,
    fx::{self, FxFormState},
    issue::{self, Asked, Issue},
    lines::Lines,
    render, Written, INVOICES, SETTINGS,
};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::PartnerRight;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Alert, Attrs, Button, ButtonVariant, Choice, Combobox, Field, Form, Html, InputKind,
    ModalWidth, SectionHeading, StatusKind,
};
use serde_json::{json, Value};

const FORM: &str = "draft";

/// What the person has typed into the dialog.
pub(in crate::web) struct InvoiceForm {
    pub kind: &'static str,
    pub customer: String,
    pub credited: String,
    pub cash_discount_term_id: String,
    term_touched: bool,
    pub(super) company_tax: Option<i64>,
    pub fx: FxFormState,
    series: String,
    issue_date: String,
    due_date: String,
    description: String,
    pub(super) lines: Lines,
    errors: Errors,
    /// A refusal of the whole save, shown in the dialog's own alert.
    notice: Option<String>,
}

impl InvoiceForm {
    /// A new document dated today; `series` is the one series that numbers
    /// this kind, when there is exactly one.
    pub(super) fn new(
        kind: &'static str,
        today: String,
        series: Option<i64>,
        book_currency: &str,
        default_rate_type: String,
    ) -> Self {
        Self {
            kind,
            customer: String::new(),
            credited: String::new(),
            cash_discount_term_id: String::new(),
            term_touched: false,
            company_tax: None,
            fx: FxFormState::new(book_currency, default_rate_type),
            series: series.map(|id| id.to_string()).unwrap_or_default(),
            issue_date: today,
            due_date: String::new(),
            description: String::new(),
            lines: Lines::new(),
            errors: Errors::default(),
            notice: None,
        }
    }

    pub(super) fn issue_date(&self) -> &str {
        &self.issue_date
    }

    pub(super) fn credit(&self) -> bool {
        self.kind == "credit_note"
    }

    fn read(
        &mut self,
        v: &Value,
        book_currency: &str,
        default_rate_type: &str,
        forced_currency: Option<&str>,
    ) -> bool {
        let prev_term = self.cash_discount_term_id.clone();
        let prev_date = self.issue_date.clone();
        for (key, into) in [
            ("customer_id", &mut self.customer),
            ("credited_document_id", &mut self.credited),
            ("cash_discount_term_id", &mut self.cash_discount_term_id),
            ("series_id", &mut self.series),
            ("issue_date", &mut self.issue_date),
            ("due_date", &mut self.due_date),
            ("description", &mut self.description),
        ] {
            if let Some(text) = v[format!("{FORM}[{key}]")].as_str() {
                *into = text.to_owned();
            }
        }
        if self.cash_discount_term_id != prev_term {
            self.term_touched = true;
        }
        let date_changed = self.issue_date != prev_date;
        let next_currency =
            forced_currency.or_else(|| v[format!("{FORM}[currency_code]")].as_str());
        let next_rate_type = v[format!("{FORM}[rate_type]")].as_str();
        let next_rate = v[format!("{FORM}[exchange_rate]")].as_str();
        let (_, needs_lookup) = self.fx.apply_change(
            next_currency,
            next_rate_type,
            next_rate,
            book_currency,
            default_rate_type,
            date_changed,
        );
        self.lines.read(v);
        needs_lookup
    }

    pub(super) fn refuse(&mut self, path: &str, message: &str) {
        self.errors
            .0
            .entry(path.into())
            .or_default()
            .push(message.into());
    }

    /// The `draft.create` input, or nothing while a required choice is
    /// missing (each is then marked on its own field).
    fn input(&mut self, issue: bool, book_currency: &str) -> Option<Value> {
        self.errors = Errors::default();
        self.notice = None;
        let mut input = json!({"kind": self.kind});
        let mut ids = vec![("customer_id", self.customer.clone(), true)];
        ids.push(("series_id", self.series.clone(), true));
        if self.credit() {
            ids.push(("credited_document_id", self.credited.clone(), true));
        }
        for (key, text, required) in ids {
            match text.trim().parse::<i64>() {
                Ok(id) if id > 0 => input[key] = json!(id),
                _ if required => self.refuse(key, "can't be blank"),
                _ => {}
            }
        }
        for (key, text) in [
            ("issue_date", &self.issue_date),
            ("due_date", &self.due_date),
            ("description", &self.description),
        ] {
            f::put(&mut input, key, text.trim());
        }
        self.fx.put_contract_input(&mut input, book_currency);
        if !self.credit() {
            let term = self.cash_discount_term_id.trim();
            if term.is_empty() {
                if self.term_touched {
                    input["clear_cash_discount_term"] = json!(true);
                }
            } else if let Ok(tid) = term.parse::<i64>() {
                if tid > 0 {
                    input["cash_discount_term_id"] = json!(tid);
                }
            }
        }
        input["lines"] = self.lines.input();
        if issue && !self.lines.any() {
            self.refuse("lines", "needs at least one line before it is issued");
        }
        self.errors.is_empty().then_some(input)
    }

    /// Loads the company's active dimension values for the line comboboxes.
    pub(super) async fn load_dimensions(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        pages: &crate::web::Pages,
    ) -> Result<()> {
        self.lines
            .set_offers(crate::web::lines::dimension_offers(pages, db, scope).await?);
        Ok(())
    }
}

impl Documents {
    /// One event of the dialog or of the issue confirmation it leads to.
    /// `Ok(None)` when the event is not theirs.
    pub(super) async fn form_event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<Option<Option<String>>> {
        let kind = v["type"].as_str().ok_or(Error::Invalid)?;
        let mut redirect = None;
        match kind {
            "cancel_create" => self.create = None,
            "draft_change" => {
                let mut pending = None;
                let mut needs_lookup = false;
                let mut prev_customer = String::new();
                let mut prev_credited = String::new();
                if let Some(form) = &mut self.create {
                    prev_customer = form.customer.clone();
                    prev_credited = form.credited.clone();
                    let default_rate_type = self.fx_catalog.default_rate_type();
                    let next_credited = v[format!("{FORM}[credited_document_id]")]
                        .as_str()
                        .unwrap_or(&form.credited);
                    let credited_currency = if form.credit() {
                        next_credited
                            .trim()
                            .parse::<i64>()
                            .ok()
                            .and_then(|id| self.credit_invoices.iter().find(|d| d.id == id))
                            .map(|d| d.currency_code.clone())
                    } else {
                        None
                    };
                    needs_lookup = form.read(
                        v,
                        &self.figures.currency,
                        &default_rate_type,
                        credited_currency.as_deref(),
                    );
                    if let Some(name) = form.customer.strip_prefix("new-company:") {
                        pending = Some(("company", name.trim().to_string()));
                        form.customer.clear();
                    } else if let Some(name) = form.customer.strip_prefix("new-person:") {
                        pending = Some(("person", name.trim().to_string()));
                        form.customer.clear();
                    }
                    if form.credit() && form.customer.is_empty() && pending.is_none() {
                        if let Some(cid) = form
                            .credited
                            .trim()
                            .parse::<i64>()
                            .ok()
                            .and_then(|id| self.credit_invoices.iter().find(|d| d.id == id))
                            .map(|d| d.customer_id)
                        {
                            form.customer = cid.to_string();
                        }
                    }
                }
                if let Some((kind, name)) = pending {
                    self.add_named_customer(db, scope, credential, kind, &name)
                        .await?;
                }
                if self
                    .create
                    .as_ref()
                    .is_some_and(|form| form.credited != prev_credited)
                {
                    self.read_credited(db, scope).await?;
                }
                let picked = self
                    .create
                    .as_ref()
                    .filter(|form| form.customer != prev_customer)
                    .and_then(|form| form.customer.parse().ok());
                if let Some(id) = picked {
                    self.customers.reread(&self.pages, db, scope, id).await?;
                }
                if let Some(form) = &mut self.create {
                    if !form.credit() && form.customer != prev_customer {
                        let customer_tax = self
                            .customers
                            .iter()
                            .find(|c| Some(c.id) == picked)
                            .and_then(|c| c.default_tax_code_id);
                        form.lines
                            .suggest_tax(&self.tax_codes, customer_tax, form.company_tax);
                    }
                    if !form.credit() && form.customer != prev_customer && !form.term_touched {
                        let default_term = self
                            .customers
                            .iter()
                            .find(|c| c.id.to_string() == form.customer)
                            .and_then(|c| c.cash_discount_term_id)
                            .filter(|tid| {
                                self.cash_discount_terms
                                    .iter()
                                    .any(|t| t.id == *tid && t.active)
                            });
                        form.cash_discount_term_id =
                            default_term.map(|id| id.to_string()).unwrap_or_default();
                    }
                    if needs_lookup {
                        let issue_date = form.issue_date.clone();
                        form.fx
                            .lookup(
                                db,
                                &self.pages,
                                scope,
                                &self.fx_catalog,
                                &self.figures.currency,
                                &issue_date,
                            )
                            .await;
                    }
                }
            }
            "add_line" | "remove_line" | "paste_open" | "paste_close" | "paste_lines" => {
                if let Some(form) = &mut self.create {
                    form.lines.event(v);
                }
            }
            "create_draft" => redirect = self.save_form(db, scope, credential, v).await?,
            "issue" => {
                let Some(issuing) = self.issuing.take() else {
                    return Ok(Some(None));
                };
                let id = issuing.id;
                let written = issuing
                    .commit(db, &self.pages, scope, credential, "issue")
                    .await?;
                match written {
                    Written::Done(record) => {
                        self.flash.set(StatusKind::Success, issue::issued(&record))
                    }
                    Written::Invalid(fields) => self.flash.set(
                        StatusKind::Error,
                        format!(
                            "The draft is saved, but it was not issued. {}",
                            f::sentences(&fields)
                        ),
                    ),
                    Written::Refused(message) => self.flash.set(
                        StatusKind::Error,
                        format!("The draft is saved, but it was not issued. {message}"),
                    ),
                }
                redirect = Some(format!("{INVOICES}/{id}"));
            }
            "cancel_issue" => {
                if let Some(issuing) = self.issuing.take() {
                    self.flash
                        .set(StatusKind::Info, "Draft saved. It has not been issued.");
                    redirect = Some(format!("{INVOICES}/{}", issuing.id));
                }
            }
            _ => return Ok(None),
        }
        Ok(Some(redirect))
    }

    /// Save draft, or Issue: the same draft, then the issue review.
    async fn save_form(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<Option<String>> {
        let Some(form) = &mut self.create else {
            return Ok(None);
        };
        let default_rate_type = self.fx_catalog.default_rate_type();
        let next_credited = v[format!("{FORM}[credited_document_id]")]
            .as_str()
            .unwrap_or(&form.credited);
        let credited_currency = if form.credit() {
            next_credited
                .trim()
                .parse::<i64>()
                .ok()
                .and_then(|id| self.credit_invoices.iter().find(|d| d.id == id))
                .map(|d| d.currency_code.clone())
        } else {
            None
        };
        let _ = form.read(
            v,
            &self.figures.currency,
            &default_rate_type,
            credited_currency.as_deref(),
        );
        let issue = v["then"].as_str() == Some("issue") && self.can_issue;
        let Some(input) = form.input(issue, &self.figures.currency) else {
            return Ok(None);
        };
        let written = self
            .pages
            .write(
                db,
                scope,
                credential,
                "create_draft",
                "finance.receivables.draft.create",
                input,
            )
            .await?;
        let record = match written {
            Written::Done(record) => record,
            Written::Invalid(fields) => {
                form.errors = Errors(fields);
                return Ok(None);
            }
            Written::Refused(message) => {
                form.notice = Some(crate::web::worded(message, "start documents"));
                return Ok(None);
            }
        };
        self.create = None;
        let Some(id) = record["id"].as_i64() else {
            self.flash.set(StatusKind::Success, "Draft saved.");
            self.load_page(db, scope).await?;
            return Ok(None);
        };
        if issue {
            match Issue::ask(db, &self.pages, scope, credential, "create_draft", id).await? {
                Asked::Ready(issuing) => {
                    self.issuing = Some(issuing);
                    return Ok(None);
                }
                Asked::Refused(_) => {}
            }
        } else {
            self.flash.set(StatusKind::Success, "Draft saved.");
        }
        Ok(Some(format!("{INVOICES}/{id}")))
    }

    pub(super) fn invoice_dialog(&self, form: &InvoiceForm) -> Result<Html> {
        let credit = form.credit();
        let noun = if credit { "credit note" } else { "invoice" };
        let at = |key: &str| format!("receivables-draft-{key}");
        let mut labels: Vec<(String, String, String)> = [
            ("customer_id", "Customer"),
            ("credited_document_id", "Credited invoice"),
            ("currency_code", "Currency"),
            ("rate_type", "Rate type"),
            ("exchange_rate", "Exchange rate"),
            ("series_id", "Numbering series"),
            ("issue_date", "Issue date"),
            ("due_date", "Due date"),
            ("description", "Description"),
        ]
        .into_iter()
        .map(|(key, label)| (key.to_owned(), at(key), label.to_owned()))
        .collect();
        labels.extend(form.lines.labels());
        let mut body = Html::EMPTY;
        if let Some(notice) = &form.notice {
            body.push(&render(Alert {
                kind: StatusKind::Error,
                id: "receivables-draft-notice",
                class: "mb-3",
                body: Html::text(notice),
            })?);
        }
        body.push(&render(
            form.errors.summary("receivables-draft-errors", &labels),
        )?);
        let series: Vec<_> = self
            .series
            .iter()
            .filter(|s| s.kind == form.kind && s.active)
            .collect();
        if series.is_empty() {
            let mut text = Html::text(&format!(
                "There is no numbering series for {noun}s yet. Add one in "
            ));
            text.push(&f::link(SETTINGS, "Receivables settings")?);
            text.push(&Html::text(", then come back."));
            body.push(&render(Alert {
                kind: StatusKind::Warning,
                id: "receivables-draft-no-series",
                class: "mb-3",
                body: text,
            })?);
        }
        let customer = self
            .customers
            .iter()
            .find(|c| c.id.to_string() == form.customer);
        let mut customer_box = Combobox::new(at("customer_id"), format!("{FORM}[customer_id]"))
            .label("Customer")
            .aria_label("Customer")
            .placeholder("Choose a customer")
            .options(
                self.customers
                    .iter()
                    .filter(|c| c.active || credit)
                    .map(|c| Choice::new(&c.name, c.id.to_string()).detail(&c.code))
                    .collect(),
            )
            .value(&form.customer)
            .errors(form.errors.under("customer_id", "Customer"))
            .attrs(Attrs {
                required: true,
                ..Attrs::default()
            });
        if self.can_add_customer {
            customer_box = customer_box
                .create("new-company:", "Create company")
                .also_create("new-person:", "Create person");
        } else if self.needs_customer_right {
            customer_box = customer_box.hint(PartnerRight::CUSTOMER.create_hint());
        }
        let mut who = render(customer_box)?;
        if credit {
            let invoices: Vec<Choice> = self
                .credit_invoices
                .iter()
                .filter(|d| d.kind == "invoice" && d.status == "issued")
                .filter(|d| customer.is_none_or(|c| c.id == d.customer_id))
                .map(|d| {
                    Choice::new(super::reference(d), d.id.to_string()).detail(self.customer_name(d))
                })
                .collect();
            who.push(&render(
                Combobox::new(
                    at("credited_document_id"),
                    format!("{FORM}[credited_document_id]"),
                )
                .label("Credited invoice")
                .aria_label("Credited invoice")
                .placeholder("Choose the invoice this credits")
                .options(invoices)
                .value(&form.credited)
                .hint("An issued invoice to the same customer.")
                .errors(
                    form.errors
                        .under("credited_document_id", "Credited invoice"),
                )
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                }),
            )?);
        }
        body.push(&if credit { f::two(who)? } else { who });
        let mut head = Html::EMPTY;
        let issue_date = form.issue_date.trim().parse::<jiff::civil::Date>().ok();
        let mut issue_field = Field::in_form(FORM, "issue_date")
            .id(at("issue_date"))
            .label("Issue date")
            .kind(InputKind::Date)
            .value(&form.issue_date)
            .errors(form.errors.under("issue_date", "Issue date"));
        if form.issue_date.trim().is_empty() {
            issue_field = issue_field.hint("Leave empty to use the day you issue it.");
        }
        head.push(&render(issue_field)?);
        if !credit {
            // What an empty due date becomes, when the page can already tell.
            let terms = customer
                .filter(|_| form.due_date.trim().is_empty())
                .zip(issue_date)
                .and_then(|(c, date)| {
                    let due = date
                        .checked_add(jiff::Span::new().days(i64::from(c.payment_terms_days)))
                        .ok()?;
                    Some(format!(
                        "Leave empty for {}: this customer pays in {} days.",
                        bilibi_finance_ledger::dates::display(due),
                        c.payment_terms_days
                    ))
                });
            head.push(&render(
                Field::in_form(FORM, "due_date")
                    .id(at("due_date"))
                    .label("Due date")
                    .kind(InputKind::Date)
                    .value(&form.due_date)
                    .hint(terms.unwrap_or_else(|| {
                        "Leave empty to use the payment terms set for the customer.".into()
                    }))
                    .errors(form.errors.under("due_date", "Due date")),
            )?);
        }
        body.push(&f::two(head)?);
        if credit {
            if let Some(inv) = form
                .credited
                .trim()
                .parse::<i64>()
                .ok()
                .and_then(|id| self.credit_invoices.iter().find(|d| d.id == id))
            {
                if fx::is_foreign_code(&inv.currency_code, &self.figures.currency) {
                    let booked = inv
                        .exchange_rate
                        .map(|r| {
                            fx::format_rate(
                                &inv.currency_code,
                                &self.figures.currency,
                                r,
                                inv.rate_type.as_deref(),
                            )
                        })
                        .unwrap_or_else(|| inv.currency_code.clone());
                    body.push(&render(Alert {
                        kind: StatusKind::Info,
                        id: "receivables-draft-credit-currency",
                        class: "mb-3",
                        body: Html::text(&format!(
                            "Credited invoice currency: {} (issued at {}).",
                            inv.currency_code, booked
                        )),
                    })?);
                }
            }
        } else {
            body.push(&form.fx.render_currency_picker(
                FORM,
                &at("currency_code"),
                "Currency",
                &self.fx_catalog,
                &self.figures.currency,
                form.errors.under("currency_code", "Currency"),
                None,
            )?);
        }
        body.push(&form.fx.render_rate_fields(
            FORM,
            "receivables-draft",
            &self.fx_catalog,
            &self.figures.currency,
            &form.errors,
            false,
        )?);
        if !credit && self.cash_discount_terms.iter().any(|t| t.active) {
            body.push(&render(
                Combobox::new(
                    at("cash_discount_term_id"),
                    format!("{FORM}[cash_discount_term_id]"),
                )
                .label("Early-payment cash discount")
                .aria_label("Early-payment cash discount")
                .placeholder("None")
                .options(f::discount_term_choices(&self.cash_discount_terms, "None"))
                .value(&form.cash_discount_term_id)
                .errors(
                    form.errors
                        .under("cash_discount_term_id", "Early-payment cash discount"),
                ),
            )?);
        }
        body.push(&render(SectionHeading {
            id: "receivables-draft-lines-heading",
            title: "Lines",
            ..SectionHeading::default()
        })?);
        let saved_units = form
            .credit()
            .then(|| {
                form.credited
                    .trim()
                    .parse::<i64>()
                    .ok()
                    .and_then(|id| self.credit_invoices.iter().find(|d| d.id == id))
                    .map(|d| d.currency_minor_units)
            })
            .flatten();
        let txn_figures = self.fx_catalog.figures(
            form.fx.effective_currency(&self.figures.currency),
            saved_units,
            &self.figures,
        );
        body.push(&form.lines.body_with_fx(
            &form.errors,
            &self.accounts,
            &self.tax_codes,
            &txn_figures,
            form.fx.parsed_rate(&self.figures.currency),
            &self.figures,
        )?);
        let mut foot = render(
            Field::in_form(FORM, "description")
                .id(at("description"))
                .label(format!("Description of the {noun}"))
                .kind(InputKind::Textarea)
                .attr("maxlength", "500")
                .attr("rows", "2")
                .value(&form.description)
                .errors(form.errors.under("description", "Description")),
        )?;
        match series.as_slice() {
            // The one series is chosen already; it needs no field.
            [only] => foot.push(&render(
                Field::in_form(FORM, "series_id")
                    .id(at("series_id"))
                    .kind(InputKind::Hidden)
                    .value(only.id.to_string()),
            )?),
            many => foot.push(&render(
                Field::in_form(FORM, "series_id")
                    .id(at("series_id"))
                    .label("Numbering series")
                    .kind(InputKind::Select)
                    .prompt("Choose a series")
                    .options(
                        many.iter()
                            .map(|s| {
                                Choice::new(format!("{} ({})", s.name, s.code), s.id.to_string())
                            })
                            .collect(),
                    )
                    .value(&form.series)
                    .required()
                    .errors(form.errors.under("series_id", "Numbering series")),
            )?),
        }
        body.push(&render(Foot { body: foot })?);
        let mut actions = render(Button {
            id: "receivables-draft-cancel",
            button_type: "button",
            event: "cancel_create",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        // Enter saves the draft: the first submit button is the form's default.
        actions.push(&render(Button {
            id: "receivables-draft-save",
            button_type: "submit",
            name: "then",
            value: "save",
            variant: if self.can_issue {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Primary
            },
            working: "Saving…",
            body: Html::text("Save draft"),
            ..Button::default()
        })?);
        if self.can_issue {
            actions.push(&render(Button {
                id: "receivables-draft-issue",
                button_type: "submit",
                name: "then",
                value: "issue",
                variant: ButtonVariant::Primary,
                working: "Checking…",
                body: Html::text("Issue"),
                ..Button::default()
            })?);
        }
        let form_html = Form {
            id: "receivables-draft-form",
            event: "draft_change",
            change: true,
            class: "mt-4",
            body,
            actions: f::actions(actions)?,
        }
        .submit_event("create_draft")
        .map_err(|_| Error::Internal)?;
        f::modal(
            "receivables-draft-modal",
            if credit {
                "New credit note"
            } else {
                "New invoice"
            },
            "No number and no posting until you issue it.",
            "cancel_create",
            ModalWidth::Wide,
            &self.flash,
            form_html,
        )
    }
}

#[derive(askama::Template)]
#[template(
    source = r#"<div id="receivables-draft-foot" class="mt-3 border-t border-line pt-3">{{ body|safe }}</div>"#,
    ext = "html"
)]
struct Foot {
    body: Html,
}
