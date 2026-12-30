//! The invoices and credit notes list. Reads `document.page`,
//! `customer.list` and `series.list`. Its New invoice and New credit note
//! dialog is `documents/invoice_form.rs`; `documents/new_draft.rs` opens it.
mod invoice_form;
mod named_customer;
mod new_draft;
mod orders;
mod readiness;
mod returns;
mod rows;

use super::opening::Opening;
use super::{
    customer_list::CustomerList,
    format::{self as f, Errors},
    fx, render, Flash, Pages, INVOICES, RECEIPTS,
};
use crate::{
    records::DocumentPageRow, Document, Series, TaxCode, ISSUE, MANAGE_CUSTOMERS, MANAGE_DOCUMENTS,
    POST_PAYMENTS, VIEW,
};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::Owed;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BuiltinColumn, Button, Cell, Choice, ColumnsOutcome, CreateButton, EmptyState, Filter,
    FilterToolbar, FlexRow, FlexTable, Header, Html, ListColumns, ListSpec, ListState, PageCounts,
    PageVariant, Pagination, RecordLink, SortDir, StatusKind, TableEmpty, ToolbarControl,
};
use invoice_form::InvoiceForm;
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

const SIZES: [u64; 3] = [25, 50, 100];
static DELIVERY_SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        param_prefix: "delivery_".into(),
        page_sizes: vec![25],
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("delivery invoice list")
});
static RETURN_SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        param_prefix: "return_".into(),
        page_sizes: vec![25],
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("return credit list")
});
static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        sortable: BTreeMap::from([
            ("number".into(), SortDir::Desc),
            ("issue_date".into(), SortDir::Desc),
            ("due_date".into(), SortDir::Asc),
            ("total".into(), SortDir::Desc),
        ]),
        default_sort: Some("number".into()),
        page_sizes: SIZES.to_vec(),
        filters: [
            (
                "kind".into(),
                Filter::one_of(&["", "invoice", "credit_note", "opening_credit"], ""),
            ),
            (
                "status".into(),
                Filter::one_of(
                    &[
                        "",
                        "draft",
                        "unpaid",
                        "overdue",
                        "paid",
                        "issued",
                        "discarded",
                    ],
                    "",
                ),
            ),
            ("customer".into(), Filter::string("")),
            (
                "source".into(),
                Filter::one_of(&["", "ordinary", "opening", "sales_order"], ""),
            ),
        ]
        .into(),
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("documents list spec")
});

/// What an invoice or credit note is called: its issued reference, or a draft
/// by the number the system keeps for it.
pub(super) fn reference(d: &Document) -> String {
    d.document_reference
        .clone()
        .unwrap_or_else(|| format!("Draft #{}", d.id))
}

pub(super) struct Documents {
    pages: Pages,
    /// A customer an actions menu carried (`?drop=`), opened once on first use.
    dropped: Option<String>,
    list: ListState,
    columns: ListColumns,
    documents: Vec<DocumentPageRow>,
    deliveries: Vec<crate::SalesDelivery>,
    delivery_list: ListState,
    delivery_total: u64,
    delivery_columns: ListColumns,
    delivery_errors: BTreeMap<i64, Errors>,
    returns: Vec<crate::SalesReturn>,
    return_list: ListState,
    return_total: u64,
    return_columns: ListColumns,
    return_errors: BTreeMap<i64, Errors>,
    return_invoices: Vec<returns::ReturnCandidateInvoice>,
    customers: CustomerList,
    series: Vec<Series>,
    figures: f::Figures,
    /// The three figures above the list; absent when they cannot be read.
    summary: Option<crate::document_page::InvoiceSummary>,
    readiness: readiness::ReadinessPanel,
    /// Whether this person may read e-invoices here; the column shows only
    /// then.
    fiscal: bool,
    total: u64,
    can_add: bool,
    /// Whether this person may add a customer from the invoice dialog.
    can_add_customer: bool,
    /// The person may keep customers but not record a new one, so the customer
    /// field names the role to ask for instead of offering Create.
    needs_customer_right: bool,
    can_receive: bool,
    can_write_off: bool,
    can_issue: bool,
    /// What the New invoice dialog's lines choose from, read when it opens.
    accounts: Vec<super::Account>,
    tax_codes: Vec<TaxCode>,
    cash_discount_terms: Vec<crate::CashDiscountTerm>,
    fx_catalog: fx::FxCatalog,
    create: Option<InvoiceForm>,
    /// A draft the dialog saved whose issue waits for confirmation.
    issuing: Option<super::issue::Issue>,
    opening: Option<Opening>,
    can_open: bool,
    /// The address asked for the opening invoices dialog (`?opening=1`, the
    /// opening balances page's step), opened once the page knows it may.
    open_opening: bool,
    credit_invoices: Vec<Document>,
    /// The invoice an address asked to credit (`?credit=`), as an invoice's
    /// own "New credit note" sends it here.
    credit: Option<i64>,
    drop_notice: Option<(String, String, String)>,
    flash: Flash,
    framed: bool,
}

impl Documents {
    pub(super) fn new(pages: Pages, query: &HashMap<String, String>, framed: bool) -> Result<Self> {
        let columns = vec![
            BuiltinColumn::new("number", "Number").sortable("number"),
            BuiltinColumn::new("kind", "Type"),
            BuiltinColumn::new("customer", "Customer"),
            BuiltinColumn::new("issue_date", "Issued").sortable("issue_date"),
            BuiltinColumn::new("due_date", "Due").sortable("due_date"),
            BuiltinColumn::new("total", "Total")
                .sortable("total")
                .right(),
            BuiltinColumn::new("outstanding", "Owed").right(),
            BuiltinColumn::new("status", "Status"),
            BuiltinColumn::new("einvoice", "E-invoice"),
        ];
        Ok(Self {
            pages,
            dropped: query.get(bilibi_records::DROP_PARAM).cloned(),
            list: ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?,
            columns: ListColumns::mount("receivables-invoices-table", columns)
                .map_err(|_| Error::Internal)?,
            documents: vec![],
            deliveries: vec![],
            delivery_list: ListState::parse(query, DELIVERY_SPEC.clone())
                .map_err(|_| Error::Invalid)?,
            delivery_total: 0,
            delivery_columns: orders::columns()?,
            delivery_errors: BTreeMap::new(),
            returns: vec![],
            return_list: ListState::parse(query, RETURN_SPEC.clone())
                .map_err(|_| Error::Invalid)?,
            return_total: 0,
            return_columns: returns::columns()?,
            return_errors: BTreeMap::new(),
            return_invoices: vec![],
            customers: CustomerList::default(),
            series: vec![],
            figures: f::Figures::default(),
            summary: None,
            readiness: readiness::ReadinessPanel::new()?,
            fiscal: false,
            total: 0,
            can_add: false,
            can_add_customer: false,
            needs_customer_right: false,
            can_receive: false,
            can_write_off: false,
            can_issue: false,
            accounts: vec![],
            tax_codes: vec![],
            cash_discount_terms: vec![],
            fx_catalog: fx::FxCatalog::default(),
            create: None,
            issuing: None,
            opening: None,
            can_open: false,
            open_opening: query.get("opening").map(String::as_str) == Some("1"),
            credit_invoices: vec![],
            credit: params::positive_id(query.get("credit").map(String::as_str)),
            drop_notice: None,
            flash: Flash::default(),
            framed,
        })
    }

    /// An empty list invites a first invoice only when nothing is filtered.
    /// Overdue with no rows says so and offers a way back to every invoice.
    fn empty_list(&self) -> Result<Html> {
        let overdue_only = self.list.search.trim().is_empty()
            && self.list.filters.get("status").map(String::as_str) == Some("overdue")
            && self
                .list
                .filters
                .iter()
                .all(|(key, value)| key == "status" || value.is_empty());
        let (title, reason) = if !self.list.has_filters() {
            (
                "No invoices yet",
                "A new invoice stays a draft until you issue it.",
            )
        } else if overdue_only {
            (
                "No overdue invoices",
                "Clear the filter to see every invoice and credit note.",
            )
        } else {
            (
                "No invoices match",
                "Change the filters to see more invoices and credit notes.",
            )
        };
        let mut empty = EmptyState::missing(title, reason);
        empty.id = "receivables-invoices-empty".into();
        if !self.list.has_filters()
            && self.can_add
            && self.readiness.draft_setup("invoice").is_none()
        {
            empty.action = render(CreateButton {
                noun: "Invoice",
                id: "receivables-invoices-empty-add",
                event: "show_create_invoice",
                ..CreateButton::default()
            })?;
        } else if self.list.has_filters() {
            empty.action = render(Button {
                id: "receivables-invoices-clear-filters",
                button_type: "button",
                event: "clear_filters",
                body: Html::text("Clear filters"),
                ..Button::default()
            })?;
        }
        render(empty)
    }

    pub(super) async fn first(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<String> {
        self.load(db, scope).await?;
        self.open_dropped(db, scope).await?;
        self.body(db, scope).await
    }

    async fn load(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.load_choices(db, scope).await?;
        self.load_page(db, scope).await?;
        self.load_deliveries(db, scope).await?;
        self.load_returns(db, scope).await?;
        self.readiness.load(db, &self.pages, scope).await
    }

    async fn load_page(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        let mut input = json!({"search":self.list.search,"page":self.list.page,"page_size":self.list.page_size,"as_of":self.pages.today(db, scope).await});
        for (key, input_key) in [
            ("source", "source"),
            ("kind", "kind"),
            ("status", "status"),
            ("customer", "customer_id"),
        ] {
            if let Some(value) = self.list.filters.get(key).filter(|value| !value.is_empty()) {
                input[input_key] = if input_key == "customer_id" {
                    json!(value.parse::<i64>().map_err(|_| Error::Invalid)?)
                } else {
                    json!(value)
                };
            }
        }
        if let Some(sort) = self.list.sort_by.as_deref() {
            input["sort"] = json!(sort);
        }
        if let Some(direction) = self.list.sort_dir {
            input["direction"] = json!(if direction == SortDir::Asc {
                "asc"
            } else {
                "desc"
            });
        }
        let page = self
            .pages
            .read(db, scope, "finance.receivables.document.page", input)
            .await?;
        self.documents =
            serde_json::from_value(page["documents"].clone()).map_err(|_| Error::Internal)?;
        self.total = page["total"].as_u64().ok_or(Error::Internal)?;
        self.fiscal = page["fiscal_documents"] == json!(true);
        self.list.page = page["page"].as_u64().ok_or(Error::Internal)?;
        let ids: Vec<i64> = self.documents.iter().map(|d| d.customer_id).collect();
        self.customers.cover(&self.pages, db, scope, &ids).await
    }

    async fn load_choices(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.customers.update(&self.pages, db, scope).await?;
        self.series = self
            .pages
            .read_all(
                db,
                scope,
                "finance.receivables.series.list",
                json!({}),
                ("after_code", "next_after_code"),
            )
            .await?;
        self.figures = self.pages.figures(db, scope).await;
        self.summary = self
            .pages
            .read(
                db,
                scope,
                "finance.receivables.document.summary",
                json!({"as_of":self.pages.today(db, scope).await}),
            )
            .await
            .ok()
            .and_then(|summary| serde_json::from_value(summary).ok());
        self.can_add = self.pages.allowed(db, scope, MANAGE_DOCUMENTS).await?;
        self.refresh_customer_rights(db, scope).await?;
        self.can_receive = self.pages.allowed(db, scope, POST_PAYMENTS).await?;
        self.can_write_off = self
            .pages
            .allowed(db, scope, crate::SUBMIT_WRITE_OFFS)
            .await?;
        self.can_issue = self.pages.allowed(db, scope, ISSUE).await?;
        self.can_open = self.pages.allowed(db, scope, VIEW).await?;
        if std::mem::take(&mut self.open_opening) && self.can_open {
            self.create = None;
            self.opening = Some(Opening::new(self.pages.contracts.clone())?);
        }
        Ok(())
    }

    async fn refresh_customer_rights(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        let keeps_customers = self.pages.allowed(db, scope, MANAGE_CUSTOMERS).await?;
        let may_record = self.pages.party_picker().may_record(db, scope).await?;
        self.can_add_customer = keeps_customers && may_record;
        self.needs_customer_right = keeps_customers && !may_record;
        Ok(())
    }

    /// The customer's name alone, as a choice's muted detail.
    fn customer_name(&self, d: &Document) -> String {
        d.party_name
            .clone()
            .or_else(|| {
                self.customers
                    .iter()
                    .find(|c| c.id == d.customer_id)
                    .map(|c| c.name.clone())
            })
            .unwrap_or_default()
    }

    fn page_customer_name(&self, d: &DocumentPageRow) -> String {
        let customer = self.customers.iter().find(|c| c.id == d.customer_id);
        let name = d
            .party_name
            .as_deref()
            .or(customer.map(|c| c.name.as_str()))
            .unwrap_or("Customer unavailable");
        name.to_owned()
    }

    async fn body(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<String> {
        let framed = self.framed;
        self.columns.load(&self.documents, |d| d.id.to_string());
        // Header actions: the rarer ones first, the one primary verb last.
        let mut actions = Html::EMPTY;
        if self.can_open {
            actions.push(&render(Button {
                id: "receivables-opening",
                button_type: "button",
                event: "open_opening",
                body: Html::text("Opening invoices"),
                ..Button::default()
            })?);
        }
        if self.can_add
            && self.readiness.draft_setup("credit_note").is_none()
            && self
                .series
                .iter()
                .any(|series| series.active && series.kind == "credit_note")
        {
            actions.push(&render(Button {
                id: "receivables-credit-notes-add",
                button_type: "button",
                event: "show_create_credit_note",
                body: Html::text("New credit note"),
                ..Button::default()
            })?);
        }
        if let Some(step) = self
            .readiness
            .draft_setup("invoice")
            .filter(|_| self.can_add)
        {
            if self.readiness.can_set_up(&step.key) {
                actions.push(&render(Button {
                    id: "receivables-invoice-next-step",
                    href: &format!(
                        "{}?return_to=%2Ffinance%2Freceivables%2Finvoices",
                        step.href
                    ),
                    body: Html::text(&step.title),
                    variant: bilibi_ui::ButtonVariant::Primary,
                    ..Button::default()
                })?);
            }
        } else if self.can_add {
            actions.push(&render(CreateButton {
                noun: "Invoice",
                id: "receivables-invoices-add",
                event: "show_create_invoice",
                ..CreateButton::default()
            })?);
        }
        let mut customer_choices = vec![Choice::new("All customers", "")];
        customer_choices.extend(
            self.customers
                .iter()
                .map(|c| Choice::new(&c.name, c.id.to_string())),
        );
        let mut content = self.readiness.render()?;
        if let Some((message, href, label)) = &self.drop_notice {
            let mut text = Html::text(message);
            text.push(&Html::text(" "));
            text.push(&f::link(href, label)?);
            content.push(&render(bilibi_ui::Alert {
                id: "receivables-invoices-drop-notice",
                kind: StatusKind::Warning,
                body: text,
                ..bilibi_ui::Alert::default()
            })?);
        }
        content.push(&self.strips()?);
        content.push(&render(FilterToolbar {
            event: "filter",
            ..FilterToolbar::new(
                "receivables-invoices-filters",
                vec![
                    ToolbarControl::search(
                        "receivables-invoices-search",
                        "search",
                        "Search invoices",
                        &self.list.search,
                        "Search by number, customer or description…",
                    ),
                    ToolbarControl::select(
                        "receivables-invoices-kind",
                        "kind",
                        "Filter by type",
                        &self.list.filters["kind"],
                        [
                            ("All types", ""),
                            ("Invoices", "invoice"),
                            ("Credit notes", "credit_note"),
                            ("Customer credits", "opening_credit"),
                        ]
                        .map(|(l, v)| Choice::new(l, v))
                        .to_vec(),
                    ),
                    ToolbarControl::select(
                        "receivables-invoices-source",
                        "source",
                        "Filter by source",
                        &self.list.filters["source"],
                        [
                            ("All sources", ""),
                            ("Ordinary", "ordinary"),
                            ("Opening", "opening"),
                            ("Sales order", "sales_order"),
                        ]
                        .map(|(l, v)| Choice::new(l, v))
                        .to_vec(),
                    ),
                    ToolbarControl::select(
                        "receivables-invoices-status",
                        "status",
                        "Filter by status",
                        &self.list.filters["status"],
                        [
                            ("All statuses", ""),
                            ("Draft", "draft"),
                            ("Awaiting payment", "unpaid"),
                            ("Overdue", "overdue"),
                            ("Paid", "paid"),
                            ("Issued", "issued"),
                            ("Discarded", "discarded"),
                        ]
                        .map(|(l, v)| Choice::new(l, v))
                        .to_vec(),
                    ),
                    ToolbarControl::select(
                        "receivables-invoices-customer",
                        "customer",
                        "Filter by customer",
                        &self.list.filters["customer"],
                        customer_choices,
                    ),
                ],
            )
        })?);
        let mut rows = Vec::new();
        for d in &self.documents {
            let mut row = FlexRow::new(d.id.to_string());
            row.dom_id = Some(format!("receivables-invoice-{}", d.id));
            row = row
                .slot(
                    "number",
                    render(RecordLink {
                        workspace: framed,
                        kind: crate::MODULE,
                        record_id: &d.id.to_string(),
                        href: &format!("{INVOICES}/{}", d.id),
                        class: "font-medium whitespace-nowrap text-ink-strong hover:underline",
                        body: Html::text(&Self::page_reference(d)),
                    })?,
                )
                .cell("kind", Cell::text(Self::kind(d)))
                .cell("customer", Cell::text(self.page_customer_name(d)))
                .cell(
                    "issue_date",
                    Cell::text(bilibi_finance_ledger::dates::display_text(f::optional(
                        &d.issue_date,
                    ))),
                )
                .cell(
                    "due_date",
                    Cell::text(if d.kind == "opening_credit" {
                        "—".to_owned()
                    } else {
                        bilibi_finance_ledger::dates::display_text(f::optional(&d.due_date))
                    }),
                )
                .slot(
                    "total",
                    fx::dual_money_cell(
                        d.total,
                        &d.currency_code,
                        d.currency_minor_units,
                        d.exchange_rate.map(|_| d.functional_total),
                        &self.figures,
                    )?,
                )
                .slot(
                    "outstanding",
                    if d.status == "issued"
                        && matches!(d.kind.as_str(), "invoice" | "opening_credit")
                    {
                        match d.outstanding {
                            Some(out) => fx::dual_money_cell(
                                out,
                                &d.currency_code,
                                d.currency_minor_units,
                                d.functional_outstanding,
                                &self.figures,
                            )?,
                            None => f::tabular("—")?,
                        }
                    } else {
                        f::tabular("—")?
                    },
                )
                .slot(
                    "status",
                    f::money_status(
                        &d.status,
                        d.replaced,
                        Owed::read(d.payment_status, d.days_overdue),
                    )?,
                )
                .slot("einvoice", Self::einvoice(d));
            row.actions = self.row_actions(d)?;
            rows.push(row);
        }
        let mut columns = self.columns.flex_columns();
        if !self.fiscal {
            columns.retain(|column| column.id != "einvoice" && column.spec != "einvoice");
        }
        let mut table = FlexTable::new("receivables-invoices-table", columns, rows)
            .phone_columns(&["customer", "number", "outstanding", "status"])
            .sorted(self.list.sort_by.as_deref(), self.list.sort_dir)
            .pagination(Pagination {
                filters_event: "filter",
                ..Pagination::new(
                    "receivables-invoices-pagination",
                    PageCounts::new(self.list.page, self.list.page_size, self.total),
                    &SIZES,
                )
            });
        table.caption = "Invoices and credit notes";
        table.actions = self.can_add
            || self.can_receive
            || self.can_write_off
            || self.can_issue
            || self.documents.iter().any(|d| d.fiscal.start.is_some());
        table.framed = false;
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.empty = Some(TableEmpty::Content(self.empty_list()?));
        content.push(&render(table)?);
        let mut body = render(Header {
            title: Html::text("Invoices"),
            title_actions: bilibi_ui::Html::EMPTY,
            actions,
            ..Header::default()
        })?;
        body.push(&content);
        body.push(&self.delivery_table()?);
        body.push(&self.return_table()?);
        let modal = if let Some(opening) = &mut self.opening {
            Some(opening.body(db, scope).await?)
        } else if let Some(issuing) = &self.issuing {
            let display = self.pages.display(db, scope).await?;
            Some(issuing.dialog(&self.figures, &display, "issue", "cancel_issue")?)
        } else {
            self.create
                .as_ref()
                .map(|form| self.invoice_dialog(form))
                .transpose()?
        };
        let html = f::frame(
            "receivables-invoices",
            PageVariant::List,
            &self.flash,
            body,
            modal,
        )?;
        Ok(self.drop_zone(html))
    }

    fn query(&self) -> HashMap<String, String> {
        let mut query = self.list.to_params();
        query.extend(self.delivery_list.to_params());
        query.extend(self.return_list.to_params());
        query
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &serde_json::Value,
    ) -> Result<LiveBody> {
        let mut redirect = None;
        let kind = v["type"].as_str().ok_or(Error::Invalid)?;
        // A message answers the action before it: it does not follow the
        // person into the next dialog or the next action.
        if !matches!(
            kind,
            "clear-flash"
                | "grid"
                | "delivery_grid"
                | "return_grid"
                | "readiness_grid"
                | "draft_change"
        ) {
            self.flash.clear();
            self.drop_notice = None;
        }
        match kind {
            "invoice_delivery" => {
                redirect = self
                    .invoice_delivery_event(db, scope, credential, v)
                    .await?;
            }
            "credit_return" => {
                redirect = self.credit_return_event(db, scope, credential, v).await?;
            }
            "delivery_page" => {
                self.delivery_list.put_page(v["page"].as_str());
                self.load_deliveries(db, scope).await?;
            }
            "return_page" => {
                self.return_list.put_page(v["page"].as_str());
                self.load_returns(db, scope).await?;
            }
            "delivery_filter" => {
                self.delivery_list.apply_filters(
                    &params::form_values_checked(v, "filters", params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                self.load_deliveries(db, scope).await?;
            }
            "return_filter" => {
                self.return_list.apply_filters(
                    &params::form_values_checked(v, "filters", params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                self.load_returns(db, scope).await?;
            }
            "clear-flash" => self.flash.dismiss(v),
            "filter" => {
                self.list.apply_filters(
                    &params::form_values_checked(v, "filters", params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                self.load_page(db, scope).await?;
            }
            "clear_filters" => {
                self.list.search.clear();
                for value in self.list.filters.values_mut() {
                    value.clear();
                }
                self.list.page = 1;
                self.load_page(db, scope).await?;
            }
            "page" => {
                self.list.put_page(v["page"].as_str());
                self.load_page(db, scope).await?;
            }
            "delivery_grid" => {
                self.delivery_columns.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "return_grid" => {
                self.return_columns.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "readiness_grid" => self.readiness.grid(v)?,
            bilibi_finance_ledger::OPEN_NEXT_YEAR_EVENT => {
                let (kind, msg) = bilibi_finance_ledger::open_next_year(
                    &self.pages.contracts,
                    db,
                    scope,
                    credential,
                    super::PAGES,
                    v,
                )
                .await?;
                self.flash.set(kind, msg);
                self.readiness.load(db, &self.pages, scope).await?;
            }
            "grid" => {
                if let ColumnsOutcome::Sort(column) = self.columns.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                ) {
                    self.list.next_sort(&column);
                    self.load_page(db, scope).await?;
                }
            }
            kind @ ("show_create_invoice" | "show_create_credit_note") => {
                let kind = if kind == "show_create_invoice" {
                    "invoice"
                } else {
                    "credit_note"
                };
                self.start_draft(db, scope, kind).await?;
            }
            bilibi_records::DROP_EVENT => {
                let text = v["records"].as_str().ok_or(Error::Invalid)?;
                self.receive_drop(db, scope, text).await?;
            }
            _ => match self.form_event(db, scope, credential, v).await? {
                Some(to) => redirect = to,
                None => return Err(Error::Invalid),
            },
        }
        let flash = redirect
            .is_some()
            .then(|| self.flash.take_redirect())
            .flatten();
        Ok(LiveBody {
            html: self.body(db, scope).await?,
            query: self.query(),
            notice: self.flash.take_notice(),
            redirect,
            flash,
            ..LiveBody::default()
        })
    }
}

impl LiveState<Scope, Error> for Documents {
    fn update<'a>(&'a mut self, mut r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            if let LiveInput::Event(value) = r.input {
                match value["type"].as_str().unwrap_or("") {
                    "open_opening" if self.can_open => {
                        self.create = None;
                        self.opening = Some(Opening::new(self.pages.contracts.clone())?);
                    }
                    "close_opening" => self.opening = None,
                    "preview_opening"
                    | "import_opening"
                    | "cancel_opening"
                    | "stage_grid"
                    | "balance_grid"
                    | "classification_grid"
                    | "opening_grid"
                    | "clear-flash"
                        if self.opening.is_some() =>
                    {
                        let opening = self.opening.as_mut().expect("opening dialog");
                        opening.update(&mut r).await?;
                        if opening.completed {
                            self.opening = None;
                            self.flash.set(StatusKind::Success, "The opening invoices were reconciled. Open an invoice below to read the source evidence.");
                            self.list.search.clear();
                            self.list.apply_filters(&HashMap::from([
                                ("source".into(), "opening".into()),
                                ("status".into(), "".into()),
                                ("kind".into(), "".into()),
                                ("customer".into(), "".into()),
                            ]));
                            self.load_page(r.db, r.scope).await?;
                        }
                    }
                    _ => return self.event(r.db, r.scope, r.credential, value).await,
                }
            }
            match r.input {
                LiveInput::Refresh => self.load(r.db, r.scope).await?,
                LiveInput::Params(values) => {
                    self.list =
                        ListState::parse(values, SPEC.clone()).map_err(|_| Error::Internal)?;
                    self.delivery_list = ListState::parse(values, DELIVERY_SPEC.clone())
                        .map_err(|_| Error::Invalid)?;
                    self.return_list = ListState::parse(values, RETURN_SPEC.clone())
                        .map_err(|_| Error::Invalid)?;
                    self.load_page(r.db, r.scope).await?;
                    self.load_deliveries(r.db, r.scope).await?;
                    self.load_returns(r.db, r.scope).await?;
                }
                LiveInput::Event(_) => {}
            }
            Ok(LiveBody {
                html: self.body(r.db, r.scope).await?,
                query: self.query(),
                notice: self.flash.take_notice(),
                ..LiveBody::default()
            })
        })
    }
}
