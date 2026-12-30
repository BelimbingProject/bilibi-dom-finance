//! Opening the New invoice and New credit note dialogs: from their buttons,
//! and New invoice for a customer another list carried: a customer row's actions
//! menu (or a Companies or Contacts row) links here with `?drop=kind:id`, and
//! a row dropped on the page raises `drop_records`. Both open the New invoice
//! dialog with that customer chosen, as if it had been picked there; nothing
//! is saved until the person saves the draft through `draft.create`.
use super::{Documents, InvoiceForm};
use crate::{
    web::{CUSTOMERS, INVOICE_TARGET},
    ISSUE, MANAGE_DOCUMENTS,
};
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{Html, StatusKind};
use serde_json::json;

impl Documents {
    /// Opens the New invoice or New credit note dialog, as its button does.
    /// False when the person may not start documents.
    pub(super) async fn start_draft(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        kind: &'static str,
    ) -> Result<bool> {
        if !self.pages.allowed(db, scope, MANAGE_DOCUMENTS).await? {
            self.flash.set(StatusKind::Error, crate::web::denied());
            return Ok(false);
        }
        if let Some(step) = self.readiness.draft_setup(kind) {
            self.flash.set(
                StatusKind::Warning,
                format!(
                    "Ask your accountant to finish {} in Finance.",
                    step.title.to_lowercase()
                ),
            );
            return Ok(false);
        }
        if !self
            .series
            .iter()
            .any(|series| series.active && series.kind == kind)
        {
            let name = if kind == "credit_note" {
                "credit note"
            } else {
                "invoice"
            };
            self.flash.set(
                StatusKind::Warning,
                format!(
                    "Ask your accountant to add a {name} numbering series in Receivables settings."
                ),
            );
            return Ok(false);
        }
        self.opening = None;
        if kind == "credit_note" {
            self.credit_invoices = self
                .pages
                .read_all(
                    db,
                    scope,
                    "finance.receivables.document.list",
                    json!({"kind":"invoice","status":"issued"}),
                    ("after", "next_after"),
                )
                .await?;
        }
        self.accounts = self.pages.accounts(db, scope).await;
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
        self.can_issue = self.pages.allowed(db, scope, ISSUE).await?;
        self.refresh_customer_rights(db, scope).await?;
        if self.figures.currency.is_empty() {
            self.figures = self.pages.figures(db, scope).await;
        }
        self.fx_catalog =
            crate::web::fx::FxCatalog::load(db, &self.pages, scope, &self.figures).await;
        let default_rate_type = self.fx_catalog.default_rate_type();
        let mut open = self.series.iter().filter(|s| s.kind == kind && s.active);
        let only = match (open.next(), open.next()) {
            (Some(only), None) => Some(only.id),
            _ => None,
        };
        self.issuing = None;
        self.create = Some(InvoiceForm::new(
            kind,
            self.pages.today(db, scope).await,
            only,
            &self.figures.currency,
            default_rate_type,
        ));
        if let Some(form) = &mut self.create {
            if !form.credit() {
                form.company_tax = crate::web::tax::company(&self.pages, db, scope).await?;
                form.lines
                    .suggest_tax(&self.tax_codes, None, form.company_tax);
            }
            form.load_dimensions(db, scope, &self.pages).await?;
        }
        Ok(true)
    }

    /// The live page opens on the same customer the first render did.
    pub(in crate::web) async fn mounted(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        if self.dropped.is_some() || self.credit.is_some() {
            self.load(db, scope).await?;
        }
        self.open_dropped(db, scope).await
    }

    /// Reads what the chosen invoice's credit notes already took of it, so the
    /// lines show the amounts the credit note will have.
    pub(super) async fn read_credited(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        let Some(form) = &mut self.create else {
            return Ok(());
        };
        let invoice = form.credited.trim().parse::<i64>().ok();
        let whole = match invoice.filter(|_| form.credit()) {
            Some(id) => {
                let key = "finance.receivables.document.get";
                let found = self.pages.read(db, scope, key, json!({"document_id": id}));
                serde_json::from_value(found.await?["part_of"].take())
                    .map_err(|_| Error::Internal)?
            }
            None => None,
        };
        form.lines.set_whole(whole);
        Ok(())
    }

    /// Opens what the address carried: a dropped customer's New invoice, or
    /// New credit note on the invoice named by `?credit=`.
    pub(super) async fn open_dropped(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        if let Some(invoice) = self.credit.take() {
            if self.start_draft(db, scope, "credit_note").await? {
                let matched = self
                    .credit_invoices
                    .iter()
                    .find(|d| d.id == invoice)
                    .map(|d| (d.customer_id, d.currency_code.clone()));
                if let Some((customer, _)) = &matched {
                    self.customers
                        .reread(&self.pages, db, scope, *customer)
                        .await?;
                }
                if let (Some(form), Some((customer, inv_currency))) =
                    (self.create.as_mut(), matched)
                {
                    form.credited = invoice.to_string();
                    form.customer = customer.to_string();
                    form.fx.currency_code = inv_currency;
                    let issue_date = form.issue_date().to_owned();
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
                self.read_credited(db, scope).await?;
            }
        }
        match self.dropped.take() {
            Some(text) => self.receive_drop(db, scope, &text).await,
            None => Ok(()),
        }
    }

    /// The package is a request only: `Records::receive` re-reads the record
    /// under this person's scope, it must be the party of one of this
    /// company's active customers, and `draft.create` decides on save. A
    /// company or contact that is not a customer here gets a notice instead.
    pub(super) async fn receive_drop(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        text: &str,
    ) -> Result<()> {
        let dropped = match self
            .pages
            .records
            .receive(db, scope, INVOICE_TARGET, text)
            .await?
        {
            Ok(dropped) => dropped,
            Err(refusal) => {
                self.flash.set(StatusKind::Error, refusal.message());
                return Ok(());
            }
        };
        let [party] = dropped.as_slice() else {
            return Ok(());
        };
        let reference = format!("{}:{}", party.reference.kind, party.id);
        let name = party.label.clone().unwrap_or_default();
        let customer = self
            .customers
            .iter()
            .find(|customer| customer.party.reference() == reference)
            .map(|customer| customer.id);
        if let Some(id) = customer {
            self.customers.reread(&self.pages, db, scope, id).await?;
        }
        let customer = customer
            .and_then(|id| self.customers.iter().find(|c| c.id == id))
            .map(|customer| (customer.id, customer.active));
        match customer {
            Some((id, true)) => {
                if self.start_draft(db, scope, "invoice").await? {
                    let default_term = self
                        .customers
                        .iter()
                        .find(|c| c.id == id)
                        .and_then(|c| c.cash_discount_term_id)
                        .filter(|tid| {
                            self.cash_discount_terms
                                .iter()
                                .any(|t| t.id == *tid && t.active)
                        });
                    if let Some(form) = self.create.as_mut() {
                        form.customer = id.to_string();
                        let customer_tax = self
                            .customers
                            .iter()
                            .find(|c| c.id == id)
                            .and_then(|c| c.default_tax_code_id);
                        form.lines
                            .suggest_tax(&self.tax_codes, customer_tax, form.company_tax);
                        if let Some(tid) = default_term {
                            form.cash_discount_term_id = tid.to_string();
                        }
                    }
                }
            }
            Some((id, false)) => {
                self.drop_notice = Some((
                    format!("{name} is inactive, so it cannot be invoiced. Make it active on its customer page first."),
                    format!("{CUSTOMERS}/{id}"),
                    format!("Open {name}"),
                ));
            }
            None => {
                self.drop_notice = Some((
                    format!("{name} is not a customer of this company yet. Add it as a customer first, then start its invoice."),
                    CUSTOMERS.to_owned(),
                    "Go to customers".to_owned(),
                ));
            }
        }
        Ok(())
    }

    /// Companies and contacts dropped on the page open the same dialog as
    /// "+ Invoice", so the tile accepts them only while that button shows.
    pub(super) fn drop_zone(&self, html: String) -> String {
        match self
            .pages
            .records
            .drop_target(INVOICE_TARGET)
            .filter(|_| self.can_add)
        {
            Some(target) => target
                .zone()
                .wrap("receivables-invoices-drop", Html::raw(html))
                .to_string(),
            None => html,
        }
    }
}
