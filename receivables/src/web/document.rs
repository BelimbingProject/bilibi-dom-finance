//! One invoice or credit note: header, party, lines, tax and posting status,
//! the receipts and credits applied to it, and its source documents. A draft
//! edits in place (dates through the shared date box, and the description)
//! and its lines open in a dialog (`lines.rs`, the editor New invoice uses);
//! it is issued (`issue.rs`) or discarded after a confirmation. Reads
//! `document.get`; writes call `draft.update`, `draft.discard` and
//! `document.issue`. The page is drawn in `document/view.rs`; an address with
//! `?do=discard` or `?do=write_off` (its local icon buttons) opens that dialog.
mod dialogs;
mod live;
mod summary;
mod view;

use super::{
    format::{self as f, Errors},
    fx,
    issue::{self, Asked, Issue},
    lines::Lines,
    Account, Flash, Pages, Written, INVOICES,
};
use crate::{
    Customer, Document as Record, Payment, Series, TaxCode, ISSUE, MANAGE_DOCUMENTS, POST_PAYMENTS,
};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{
    resolve_panels, subledger::pages::CreditPanel, MountedPanel, RecordActions, RecordPanel,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{params, CommitStates, CommitStatus, ListColumns, StatusKind};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) struct Mailing {
    pub values: HashMap<String, String>,
    pub errors: Errors,
}

pub(super) struct Editing {
    pub lines: Lines,
    pub errors: Errors,
}

pub(super) struct Document {
    pages: Pages,
    id: i64,
    balance_input: Value,
    balance_pins: Value,
    record: Option<Record>,
    source: Option<bilibi_records::Resolved>,
    mail_status: Option<String>,
    customer: Option<Customer>,
    series: Option<Series>,
    accounts: Vec<Account>,
    tax_codes: Vec<TaxCode>,
    cash_discount_terms: Vec<crate::CashDiscountTerm>,
    fx_catalog: fx::FxCatalog,
    /// Receipts that settle this invoice, and credit notes that credit it.
    receipts: Vec<Payment>,
    applied: Vec<crate::prepayments::operations::Applied>,
    deposits: Vec<crate::Prepayment>,
    credits: Vec<Record>,
    figures: f::Figures,
    can_manage: bool,
    can_issue: bool,
    can_receive: bool,
    can_contra: bool,
    /// The reference of the invoice a credit note credits.
    credited: Option<String>,
    /// The dialog an address asked for (`?do=`), opened once the record loads.
    requested: Option<String>,
    statuses: CommitStates,
    flash: Flash,
    discarding: bool,
    mailing: Option<Mailing>,
    /// The reviewed issue that waits for the person's confirmation.
    issuing: Option<Issue>,
    /// Why this draft cannot be issued yet, shown on the invoice.
    issue_block: Option<String>,
    /// Where to go once this event is answered: the page itself after an
    /// issue, so the browser tab takes the document's new name.
    redirect: Option<String>,
    editing: Option<Editing>,
    lines_cols: ListColumns,
    tax_cols: ListColumns,
    applied_cols: ListColumns,
    write_offs: super::write_offs::Journals,
    credit_actions: CreditPanel,
    available_panels: Vec<RecordPanel>,
    panels: Vec<MountedPanel>,
}

impl Document {
    pub(super) fn new(
        pages: Pages,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        let available_panels = pages.panels.clone();
        Ok(Self {
            write_offs: super::write_offs::Journals::new()?,
            credit_actions: super::credits::panel(&pages)?,
            pages,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            balance_input: super::credits::balance_query(query)?,
            balance_pins: Value::Null,
            record: None,
            source: None,
            mail_status: None,
            customer: None,
            series: None,
            accounts: vec![],
            tax_codes: vec![],
            cash_discount_terms: vec![],
            fx_catalog: fx::FxCatalog::default(),
            receipts: vec![],
            applied: vec![],
            deposits: vec![],
            credits: vec![],
            figures: f::Figures::default(),
            can_manage: false,
            can_issue: false,
            can_receive: false,
            can_contra: false,
            credited: None,
            requested: RecordActions::requested(query),
            statuses: CommitStates::default(),
            flash: Flash::default(),
            discarding: false,
            mailing: None,
            issuing: None,
            issue_block: None,
            redirect: None,
            editing: None,
            lines_cols: f::columns(
                "receivables-invoice-lines-table",
                &[
                    ("number", "#"),
                    ("description", "Description"),
                    ("quantity", "Quantity"),
                    ("unit_price", "Unit price"),
                    ("account", "Account"),
                    ("tax", "Tax code"),
                    ("tax_amount", "Tax"),
                    ("amount", "Amount"),
                ],
                &["quantity", "unit_price", "tax_amount", "amount"],
            )?,
            tax_cols: f::columns(
                "receivables-invoice-tax-table",
                &[
                    ("code", "Tax code"),
                    ("rate", "Rate"),
                    ("taxable", "Taxable amount"),
                    ("tax", "Tax"),
                ],
                &["rate", "taxable", "tax"],
            )?,
            applied_cols: f::columns(
                "receivables-invoice-applied-table",
                &[
                    ("document", "Document"),
                    ("date", "Date"),
                    ("amount", "Amount"),
                    ("status", "Status"),
                ],
                &["amount"],
            )?,
            available_panels,
            panels: Vec::new(),
        })
    }

    pub(super) fn title(&self) -> Option<String> {
        self.record.as_ref().map(|d| {
            format!(
                "{} {}",
                f::kind_label(&d.kind),
                super::documents::reference(d)
            )
        })
    }

    pub(super) async fn first(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<String> {
        self.mounted(db, scope).await?;
        self.body(db, scope).await
    }

    /// Load, then open the dialog the address asked for, so the live page
    /// starts as the first render showed it.
    pub(super) async fn mounted(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        self.load(db, scope).await?;
        if let Some(action) = self.requested.take() {
            self.open(db, scope, &action).await?;
        }
        Ok(())
    }

    /// A local action, reached through its icon button's link.
    async fn open(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        action: &str,
    ) -> Result<()> {
        match action {
            "send" => {
                if self.can_issue {
                    if let Some(d) = self.record.as_ref().filter(|d| {
                        d.status == "issued" && d.kind == "invoice" && d.opening.is_none()
                    }) {
                        self.mailing = Some(Mailing {
                            values: [
                                (
                                    "recipient".into(),
                                    d.party_email.clone().unwrap_or_default(),
                                ),
                                (
                                    "subject".into(),
                                    format!(
                                        "Invoice {}",
                                        d.document_reference.as_deref().unwrap_or("")
                                    ),
                                ),
                                ("body".into(), "Please find your invoice attached.".into()),
                            ]
                            .into(),
                            errors: Errors::default(),
                        });
                    }
                }
            }
            "discard" => {
                self.discarding = self.editable();
            }
            "write_off" => {
                self.write_offs
                    .event(
                        db,
                        &self.pages,
                        scope,
                        "",
                        &json!({"type": "ask_submit_write_off"}),
                        self.record.as_ref(),
                        &mut self.flash,
                    )
                    .await?
            }
            _ => {}
        }
        Ok(())
    }

    async fn load(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.receipts.clear();
        self.applied.clear();
        self.deposits.clear();
        self.credits.clear();
        self.panels.clear();
        let mut input = self.balance_input.clone();
        input["document_id"] = json!(self.id);
        self.record = match self
            .pages
            .read(db, scope, "finance.receivables.document.get", input)
            .await
        {
            Ok(mut value) => {
                self.applied = serde_json::from_value(value["prepayment_allocations"].take())
                    .map_err(|_| Error::Internal)?;
                self.mail_status = value["mail_status"].as_str().map(str::to_owned);
                self.balance_pins = value["balance_pins"].clone();
                if self.balance_pins.is_object() {
                    self.balance_input = self.balance_pins.clone();
                    self.receipts = serde_json::from_value(value["receipts"].take())
                        .map_err(|_| Error::Internal)?;
                    self.credits = serde_json::from_value(value["credits"].take())
                        .map_err(|_| Error::Internal)?;
                }
                serde_json::from_value(value).ok()
            }
            Err(Error::NotFound) => None,
            Err(error) => return Err(error),
        };
        let historical = self.balance_pins.is_object();
        if historical {
            self.write_offs = super::write_offs::Journals::new()?;
            self.credit_actions = super::credits::panel(&self.pages)?;
            self.can_manage = false;
            self.can_issue = false;
        } else {
            self.write_offs.load(db, &self.pages, scope).await?;
            self.can_manage = self.pages.allowed(db, scope, MANAGE_DOCUMENTS).await?;
            self.can_issue = self.pages.allowed(db, scope, ISSUE).await?;
            self.can_receive = self.pages.allowed(db, scope, POST_PAYMENTS).await?;
        }
        self.can_contra = false;
        let Some(d) = &self.record else { return Ok(()) };
        if !historical {
            let fields = [
                ("id", d.id.to_string()),
                ("kind", d.kind.clone()),
                ("status", d.status.clone()),
                ("opening", d.opening.is_some().to_string()),
            ];
            self.panels = resolve_panels(db, scope, &self.available_panels, &fields).await?;
        }
        if !historical {
            self.credit_actions.load(db, scope, d.id, &d.kind).await?;
        }
        let customer_id = d.customer_id;
        let series_id = d.series_id;
        let credited = d.credited_document_id;
        let issued = d.status == "issued";
        let is_draft = d.status == "draft";
        self.figures = self.pages.figures(db, scope).await;
        if is_draft {
            self.fx_catalog = fx::FxCatalog::load(db, &self.pages, scope, &self.figures).await;
        }
        self.customer = self
            .pages
            .read(
                db,
                scope,
                "finance.receivables.customer.get",
                json!({"customer_id": customer_id}),
            )
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok());
        if issued && !historical {
            if let Some(cust) = &self.customer {
                if let Ok(ctx) = self
                    .pages
                    .read(
                        db,
                        scope,
                        "finance.ledger.contra.context",
                        json!({"party_kind": cust.party.kind, "party_id": cust.party.id}),
                    )
                    .await
                {
                    self.can_contra = ctx["can_post"].as_bool() == Some(true)
                        && !ctx["open_invoices"].as_array().is_none_or(Vec::is_empty)
                        && !ctx["open_bills"].as_array().is_none_or(Vec::is_empty);
                }
            }
        }
        let series: Vec<Series> = self
            .pages
            .read_all(
                db,
                scope,
                "finance.receivables.series.list",
                json!({}),
                ("after_code", "next_after_code"),
            )
            .await?;
        self.series = series.into_iter().find(|s| s.id == series_id);
        self.tax_codes = self
            .pages
            .read_all(
                db,
                scope,
                "finance.receivables.tax_code.list",
                json!({}),
                ("after_code", "next_after_code"),
            )
            .await?;
        self.cash_discount_terms = self
            .pages
            .read_all(
                db,
                scope,
                "finance.receivables.cash_discount.list",
                json!({}),
                ("after_code", "next_after_code"),
            )
            .await?;
        self.source = match (d.source_kind.as_deref(), d.source_id) {
            (Some("commerce/quotation" | "commerce/sales_order"), Some(id)) => {
                let kind = if d.source_kind.as_deref() == Some("commerce/quotation") {
                    "commerce.sales.quotation"
                } else {
                    "commerce.sales.order"
                };
                self.pages
                    .records
                    .resolve(
                        db,
                        scope,
                        &[bilibi_records::Reference::new(kind, id.to_string())],
                    )
                    .await?
                    .pop()
            }
            _ => None,
        };
        let chart = self.pages.chart(db, scope).await;
        let has_chart = chart.is_some();
        self.lines_cols.set_available(
            &[bilibi_ui::RecordField::new(
                "account",
                "Account",
                bilibi_ui::RecordFieldType::Integer,
            )],
            |_| has_chart,
        );
        self.accounts = chart.unwrap_or_default();
        if d.source_kind.is_some() && !has_chart {
            self.can_manage = false;
        }
        self.credited = match credited {
            Some(id) => self
                .pages
                .read(
                    db,
                    scope,
                    "finance.receivables.document.get",
                    json!({"document_id": id}),
                )
                .await
                .ok()
                .and_then(|v| v["document_reference"].as_str().map(str::to_owned)),
            None => None,
        };
        if issued && !historical {
            if d.kind == "invoice" && d.outstanding.is_some_and(|m| m.is_positive()) {
                self.deposits = self.pages.every_page(db,scope,"finance.receivables.prepayment.list",
                    json!({"customer_id":customer_id,"currency_code":d.currency_code,"status":"unallocated","names":false})).await?;
            }
            let id = self.id;
            self.receipts = self
                .pages
                .every_page(
                    db,
                    scope,
                    "finance.receivables.payment.list",
                    json!({"document_id": id, "direction": "asc", "names": false}),
                )
                .await?;
            let documents: Vec<Record> = self
                .pages
                .read_all(
                    db,
                    scope,
                    "finance.receivables.document.list",
                    json!({"customer_id": customer_id, "kind": "credit_note", "status": "issued"}),
                    ("after", "next_after"),
                )
                .await?;
            self.credits = documents
                .into_iter()
                .filter(|c| c.credited_document_id == Some(id))
                .collect();
        }
        Ok(())
    }

    fn draft(&self) -> bool {
        self.record.as_ref().is_some_and(|d| d.status == "draft")
    }

    fn editable(&self) -> bool {
        self.draft() && self.can_manage
    }

    fn tax_code(&self, id: Option<i64>) -> String {
        id.map_or_else(
            || "—".into(),
            |id| {
                self.tax_codes
                    .iter()
                    .find(|t| t.id == id)
                    .map_or_else(|| format!("Tax code #{id}"), |t| t.code.clone())
            },
        )
    }

    async fn save_field(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        let key = v["field"].as_str().ok_or(Error::Invalid)?;
        let label = match key {
            "issue_date" => "Issue date",
            "due_date" => "Due date",
            "description" => "Description",
            "currency_code" => "Currency",
            "exchange_rate" => "Exchange rate",
            "cash_discount_term_id" => "Early-payment cash discount",
            _ => return Err(Error::Invalid),
        };
        if v["id"].as_str() != Some(&self.id.to_string()) {
            return Err(Error::Invalid);
        }
        let submitted = v["value"].as_str().ok_or(Error::Invalid)?.trim().to_owned();
        if !self.editable() {
            self.statuses.put(
                key,
                CommitStatus::Error("This document can no longer be changed.".into()),
            );
            return Ok(());
        }
        let mut payload = json!({"document_id": self.id});
        let mut shown = submitted.clone();
        if key == "cash_discount_term_id" {
            if submitted.is_empty() {
                payload["clear_cash_discount_term"] = json!(true);
                shown = "None".into();
            } else if let Ok(tid) = submitted.parse::<i64>() {
                payload["cash_discount_term_id"] = json!(tid);
                shown = f::discount_term_label(&self.cash_discount_terms, Some(tid), None);
            } else {
                self.statuses.put(
                    key,
                    CommitStatus::refusal(label, &submitted, &["must be a cash discount term"]),
                );
                return Ok(());
            }
        } else if key == "currency_code" {
            let code = submitted.to_ascii_uppercase();
            payload["currency_code"] = json!(code);
            if fx::is_foreign_code(&code, &self.figures.currency) {
                let default_rt = self.fx_catalog.default_rate_type();
                if !default_rt.is_empty() {
                    payload["rate_type"] = json!(default_rt);
                }
            }
            shown = code;
        } else if key == "exchange_rate" {
            if submitted.is_empty() {
                let default_rt = self.fx_catalog.default_rate_type();
                payload["rate_type"] = json!(if default_rt.is_empty() {
                    bilibi_finance_ledger::SPOT_RATE_TYPE
                } else {
                    &default_rt
                });
                shown = "Looked up on issue".into();
            } else {
                payload["exchange_rate"] = json!(submitted);
            }
        } else {
            payload[key] = json!(submitted);
        }
        let written = self
            .pages
            .write(
                db,
                scope,
                credential,
                "save_draft",
                "finance.receivables.draft.update",
                payload,
            )
            .await?;
        self.statuses
            .put(key, f::commit_status(&written, key, label, &shown));
        Ok(())
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        let event = v["type"].as_str().ok_or(Error::Invalid)?;
        if self.balance_pins.is_object()
            && !matches!(
                event,
                "clear-flash"
                    | "lines_grid"
                    | "tax_grid"
                    | "applied_grid"
                    | "write_off_grid"
                    | "credit_grid"
            )
        {
            return Err(Error::Invalid);
        }
        // A message answers the action before it: it does not follow the
        // person into the next dialog or the next action.
        if !matches!(
            event,
            "clear-flash"
                | "lines_grid"
                | "tax_grid"
                | "applied_grid"
                | "write_off_grid"
                | "credit_grid"
                | "lines_change"
        ) {
            self.flash.clear();
        }
        match event {
            "ask_credit_apply" | "ask_credit_refund" | "ask_credit_reverse" | "cancel_credit"
            | "change_credit" | "preview_credit" | "commit_credit" | "credit_grid" => {
                let today = if CreditPanel::opens(v) {
                    self.pages.today(db, scope).await
                } else {
                    String::new()
                };
                self.credit_actions
                    .event(db, scope, credential, v, self.id, today)
                    .await?;
            }

            "ask_submit_write_off"
            | "ask_approve_write_off"
            | "ask_reject_write_off"
            | "ask_reverse_write_off"
            | "save_write_off"
            | "cancel_write_off"
            | "write_off_grid" => {
                self.write_offs
                    .event(
                        db,
                        &self.pages,
                        scope,
                        credential,
                        v,
                        self.record.as_ref(),
                        &mut self.flash,
                    )
                    .await?
            }
            "clear-flash" => self.flash.dismiss(v),
            "lines_grid" => {
                self.lines_cols.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "tax_grid" => {
                self.tax_cols.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "applied_grid" => {
                self.applied_cols.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "save_draft" => self.save_field(db, scope, credential, v).await?,
            "send_invoice" => {
                if let Some(d) = &mut self.mailing {
                    d.values.extend(
                        params::form_values_checked(v, "mail", params::FIELD_LIMIT)
                            .map_err(bilibi_database::Error::refused)?,
                    );
                    let input = json!({"document_id":self.id, "recipient":d.values.get("recipient"), "subject":d.values.get("subject"), "body":d.values.get("body")});
                    match self
                        .pages
                        .write(
                            db,
                            scope,
                            credential,
                            "send_invoice",
                            "finance.receivables.document.send",
                            input,
                        )
                        .await?
                    {
                        Written::Done(_) => {
                            self.mailing = None;
                            self.flash
                                .set(StatusKind::Success, "Invoice queued for sending.");
                        }
                        Written::Invalid(fields) => d.errors = Errors(fields),
                        Written::Refused(message) => self.flash.set(StatusKind::Error, message),
                    }
                }
            }
            "cancel_dialog" => {
                self.discarding = false;
                self.issuing = None;
                self.mailing = None;
            }
            "ask_issue" => {
                if self.can_issue && self.draft() {
                    match Issue::ask(db, &self.pages, scope, credential, "ask_issue", self.id)
                        .await?
                    {
                        Asked::Ready(issuing) => {
                            self.issue_block = None;
                            self.issuing = Some(issuing);
                        }
                        Asked::Refused(message) => self.issue_block = Some(message),
                    }
                } else {
                    self.flash
                        .set(StatusKind::Error, bilibi_ui::forbidden("issue documents"));
                }
            }
            "issue" | "discard" => {
                let issue = event == "issue";
                self.discarding = false;
                let written = if issue {
                    let Some(issuing) = self.issuing.take() else {
                        self.flash
                            .set(StatusKind::Error, "Review this invoice before issuing it.");
                        return Ok(());
                    };
                    issuing
                        .commit(db, &self.pages, scope, credential, "issue")
                        .await?
                } else {
                    self.pages
                        .write(
                            db,
                            scope,
                            credential,
                            "discard",
                            "finance.receivables.draft.discard",
                            json!({"document_id":self.id}),
                        )
                        .await?
                };
                match written {
                    Written::Done(record) => {
                        if issue {
                            // The page is opened again under its new name, so
                            // the browser tab says INV-00006, not "Draft #9".
                            self.redirect = Some(format!("{INVOICES}/{}", self.id));
                            self.flash.set(StatusKind::Success, issue::issued(&record));
                        } else {
                            self.issue_block = None;
                            self.flash.set(StatusKind::Success, "Draft discarded.");
                        }
                    }
                    Written::Invalid(fields) => {
                        let message = f::sentences(&fields);
                        self.flash.set(
                            StatusKind::Error,
                            if message.is_empty() {
                                "Nothing was changed. Reload the page and try again.".into()
                            } else {
                                message
                            },
                        );
                    }
                    Written::Refused(message) => self.flash.set(
                        StatusKind::Error,
                        super::worded(
                            message,
                            if issue {
                                "issue documents"
                            } else {
                                "discard drafts"
                            },
                        ),
                    ),
                }
            }
            "edit_lines" => {
                if let Some(d) = self.record.as_ref().filter(|_| self.editable()) {
                    let mut lines = Lines::of(&d.lines);
                    if d.kind == "invoice" {
                        let company_tax = super::tax::company(&self.pages, db, scope).await?;
                        let customer_tax =
                            self.customer.as_ref().and_then(|c| c.default_tax_code_id);
                        lines.suggest_tax(&self.tax_codes, customer_tax, company_tax);
                    }
                    lines.set_whole(d.part_of.clone());
                    lines.set_offers(
                        crate::web::lines::dimension_offers(&self.pages, db, scope).await?,
                    );
                    self.editing = Some(Editing {
                        lines,
                        errors: Errors::default(),
                    });
                } else {
                    self.flash
                        .set(StatusKind::Error, bilibi_ui::forbidden("change this draft"));
                }
            }
            "lines_change" => {
                if let Some(editing) = &mut self.editing {
                    editing.lines.read(v);
                }
            }
            "add_line" | "remove_line" | "paste_open" | "paste_close" | "paste_lines" => {
                if let Some(editing) = &mut self.editing {
                    editing.lines.event(v);
                }
            }
            "cancel_lines" => self.editing = None,
            "save_lines" => {
                if let Some(editing) = &mut self.editing {
                    editing.lines.read(v);
                    let input = json!({"document_id": self.id, "lines": editing.lines.input()});
                    match self
                        .pages
                        .write(
                            db,
                            scope,
                            credential,
                            "save_lines",
                            "finance.receivables.draft.update",
                            input,
                        )
                        .await?
                    {
                        Written::Done(_) => {
                            self.editing = None;
                            self.issue_block = None;
                            self.flash.set(StatusKind::Success, "Lines saved.");
                        }
                        Written::Invalid(fields) => editing.errors = Errors(fields),
                        Written::Refused(message) => {
                            self.editing = None;
                            self.flash.set(
                                StatusKind::Error,
                                super::worded(message, "change this draft"),
                            );
                        }
                    }
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }
}
