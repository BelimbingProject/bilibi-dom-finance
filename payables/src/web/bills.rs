//! Bilimbi Payables.Web.BillsLive: filters, paging and built-in ListColumns.
use super::opening::Opening;
use super::{bill_form::BillForm, company, format, render, Pages, INDEX, NEW_PAYMENT};
use crate::{DocumentPageRow, APPROVE_DOCUMENTS, CREATE_DOCUMENTS, SUBMIT_PAYMENTS, VIEW};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{
    MinorUnits, Money, Owed, OwedFigure, OwedSummary, RecordAction, RecordActions, Tally,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BadgeKind, BuiltinColumn, Button, Cell, Choice, ColumnsOutcome, CreateButton,
    EmptyState, Filter, FilterToolbar, FlashGroup, FlexRow, FlexTable, Html, ListColumns, ListSpec,
    ListState, PageCounts, Pagination, RecordField, RecordFieldType, RecordLink, RowMode, SortDir,
    StatusKind, TableEmpty, ToolbarControl,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

const SIZES: [u64; 3] = [25, 50, 100];

fn clear_list_filters(list: &mut ListState) {
    list.search.clear();
    for value in list.filters.values_mut() {
        value.clear();
    }
    list.page = 1;
}
static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        sortable: BTreeMap::from([
            ("document_number".into(), SortDir::Desc),
            ("party_name".into(), SortDir::Asc),
            ("party_document_number".into(), SortDir::Asc),
            ("document_date".into(), SortDir::Desc),
            ("due_date".into(), SortDir::Asc),
            ("total".into(), SortDir::Desc),
            ("status".into(), SortDir::Asc),
        ]),
        default_sort: Some("document_date".into()),
        page_sizes: SIZES.to_vec(),
        filters: [
            (
                "source".into(),
                Filter::one_of(&["", "ordinary", "opening"], ""),
            ),
            (
                "status".into(),
                Filter::one_of(
                    &[
                        "",
                        "draft",
                        "approved",
                        "held",
                        "unpaid",
                        "overdue",
                        "paid",
                        "posted",
                        "voided",
                        "not_posted",
                    ],
                    "",
                ),
            ),
            (
                "document_type".into(),
                Filter::one_of(&["", "bill", "debit_note", "opening_credit"], ""),
            ),
        ]
        .into(),
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("bills list spec")
});

pub(super) struct Bills {
    pages: Pages,
    list: ListState,
    columns: ListColumns,
    documents: Vec<DocumentPageRow>,
    opening: Option<Opening>,
    /// The New bill / debit note / correction dialog while it is open.
    record: Option<Box<BillForm>>,
    fill_wake: tokio::sync::broadcast::Sender<bilibi_ui::page::Change>,
    /// What an address asked the dialog to open on (`?record=bill`,
    /// `?correct=<draft>`, `?debit_note=<bill>`), opened once the list loads.
    requested: Option<(bool, HashMap<String, String>)>,
    /// The address asked for the opening bills dialog (`?opening=1`, the
    /// opening balances page's step), opened once the page knows it may.
    open_opening: bool,
    can_open: bool,
    success: bool,
    flash: Option<(StatusKind, String)>,
    next_year: Option<bilibi_finance_ledger::NextYearNotice>,
    total: u64,
    units: Option<MinorUnits>,
    units_map: super::fx::UnitsMap,
    /// The three figures above the list; absent when they cannot be read.
    summary: Option<OwedSummary>,
    currency: String,
    can_pay: bool,
    can_create: bool,
    can_approve: bool,
    can_match: bool,
    unavailable: bool,
    framed: bool,
}

impl Bills {
    pub(super) fn new(pages: Pages, query: &HashMap<String, String>, framed: bool) -> Result<Self> {
        let mut party_doc =
            BuiltinColumn::new("party_document_number", "Supplier's invoice number")
                .sortable("party_document_number");
        party_doc.short_label = "Invoice no.".into();
        let columns = vec![
            BuiltinColumn::new("number", "Number").sortable("document_number"),
            BuiltinColumn::new("document_type", "Type"),
            BuiltinColumn::new("party", "Supplier").sortable("party_name"),
            party_doc,
            BuiltinColumn::new("document_date", "Date").sortable("document_date"),
            BuiltinColumn::new("due_date", "Due").sortable("due_date"),
            BuiltinColumn::new("total", "Total")
                .sortable("total")
                .right(),
            BuiltinColumn::new("outstanding", "Owed").right(),
            BuiltinColumn::new("status", "Status").sortable("status"),
        ];
        Ok(Self {
            pages,
            list: ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?,
            // Three-way match waits in the column picker by default so bills
            // without purchase orders do not carry an empty column of dashes.
            columns: ListColumns::mount("payables-bills-table", columns)
                .map_err(|_| Error::Internal)?
                .with_record_fields([RecordField::new(
                    "match_status",
                    "Match",
                    RecordFieldType::String,
                )]),
            documents: vec![],
            opening: None,
            record: None,
            fill_wake: tokio::sync::broadcast::channel(1).0,
            requested: requested(query),
            open_opening: query.get("opening").map(String::as_str) == Some("1"),
            can_open: false,
            success: false,
            flash: None,
            next_year: None,
            total: 0,
            units: None,
            units_map: super::fx::UnitsMap::new(),
            summary: None,
            currency: String::new(),
            can_pay: false,
            can_create: false,
            can_approve: false,
            can_match: false,
            unavailable: false,
            framed,
        })
    }

    pub(super) async fn reload(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        self.can_create = self.pages.allowed(db, scope, CREATE_DOCUMENTS).await?;
        self.can_approve = self.pages.allowed(db, scope, APPROVE_DOCUMENTS).await?;
        self.can_match = self.pages.allowed(db, scope, crate::APPROVE_MATCH).await?;
        self.can_open = self.pages.allowed(db, scope, VIEW).await?;
        self.can_pay = self.pages.allowed(db, scope, SUBMIT_PAYMENTS).await?;
        if std::mem::take(&mut self.open_opening) && self.can_open {
            self.opening = Some(Opening::new(self.pages.contracts.clone())?);
        }
        self.documents.clear();
        self.total = 0;
        self.unavailable = true;
        self.summary = None;
        self.next_year =
            bilibi_finance_ledger::read_next_year_notice(&self.pages.contracts, db, scope, false)
                .await;
        if let Some(company) = company(scope) {
            let today = self.pages.today(db, scope).await?.to_string();
            let mut input = json!({"company_id":company,"search":self.list.search,"page":self.list.page,"page_size":self.list.page_size,"as_of":today});
            if let Some(sort_by) = self.list.sort_by.as_deref() {
                input["sort_by"] = json!(sort_by);
            }
            if let Some(sort_dir) = self.list.sort_dir {
                input["sort_dir"] = json!(sort_dir.key());
            }
            for key in ["document_type", "status", "source"] {
                if let Some(value) = self.list.filters.get(key).filter(|value| !value.is_empty()) {
                    input[key] = json!(value);
                }
            }
            if let Ok(answer) = self
                .pages
                .contracts
                .read(db, scope, "finance.payables.document.page", &input)
                .await
            {
                let page = &answer["result"];
                self.documents = serde_json::from_value(page["documents"].clone())
                    .map_err(|_| Error::Internal)?;
                self.total = page["total"].as_u64().ok_or(Error::Internal)?;
                self.list.page = page["page"].as_u64().ok_or(Error::Internal)?;
                let book = self.pages.book_currency(db, scope).await;
                self.units = book.as_ref().map(|b| b.minor_units);
                self.currency = book
                    .as_ref()
                    .map(|b| b.code.clone())
                    .or_else(|| self.documents.first().map(|d| d.book_currency_code.clone()))
                    .unwrap_or_default();
                self.units_map = self.pages.units_map(db, scope, book.as_ref()).await;
                self.unavailable = false;
                self.summary = self
                    .pages
                    .contracts
                    .read(
                        db,
                        scope,
                        "finance.payables.document.summary",
                        &json!({"company_id":company,"as_of":today}),
                    )
                    .await
                    .ok()
                    .and_then(|answer| serde_json::from_value(answer["result"].clone()).ok());
            }
        }
        self.columns.load(&self.documents, |d| d.id.to_string());
        Ok(())
    }

    pub(super) async fn body(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<String> {
        // Header actions: the rarer one first, the one primary verb last.
        // Held bills are the Status filter's "Held", not a link of their own.
        let mut actions = Html::EMPTY;
        if self.can_open {
            actions.push(&render(Button {
                id: "payables-opening",
                event: "open_opening",
                button_type: "button",
                body: Html::text("Opening bills"),
                ..Button::default()
            })?);
        }
        if self.can_create {
            actions.push(&render(CreateButton {
                noun: "Bill",
                event: "show_record",
                id: "payables-bills-new",
                ..CreateButton::default()
            })?);
        }
        let mut content = Html::EMPTY;
        if self.success || self.flash.is_some() {
            let mut flash = bilibi_ui::NO_FLASH;
            if self.success {
                flash.success = "The opening bills were reconciled. Open a bill below to read the source evidence.";
            }
            if let Some((kind, text)) = &self.flash {
                match kind {
                    StatusKind::Success => flash.success = text,
                    StatusKind::Info => flash.info = text,
                    StatusKind::Warning => flash.warning = text,
                    StatusKind::Error => flash.error = text,
                }
            }
            content.push(&render(FlashGroup {
                id: "payables-bills-flash",
                flash,
            })?);
        }
        if let Some(notice) = &self.next_year {
            content.push(&notice.render("payables-bills-next-year", None)?);
        }
        let mut toolbar = FilterToolbar::new(
            "payables-bills-filters",
            vec![
                ToolbarControl::search(
                    "payables-bills-search",
                    "search",
                    "Search bills",
                    &self.list.search,
                    "Search by supplier or invoice number…",
                ),
                ToolbarControl::select(
                    "payables-bills-source",
                    "source",
                    "Filter by origin",
                    &self.list.filters["source"],
                    [
                        ("All origins", ""),
                        ("Regular", "ordinary"),
                        ("Opening balances", "opening"),
                    ]
                    .map(|(label, value)| Choice::new(label, value))
                    .to_vec(),
                ),
                ToolbarControl::select(
                    "payables-bills-status",
                    "status",
                    "Filter by status",
                    &self.list.filters["status"],
                    [
                        ("All statuses", ""),
                        ("Draft", "draft"),
                        ("Approved", "approved"),
                        ("Held", "held"),
                        ("Awaiting payment", "unpaid"),
                        ("Overdue", "overdue"),
                        ("Paid", "paid"),
                        ("Posted", "posted"),
                        ("Voided", "voided"),
                        ("Not posted yet", "not_posted"),
                    ]
                    .map(|(l, v)| Choice::new(l, v))
                    .to_vec(),
                ),
                ToolbarControl::select(
                    "payables-bills-type",
                    "document_type",
                    "Filter by type",
                    &self.list.filters["document_type"],
                    [
                        ("All types", ""),
                        ("Bill", "bill"),
                        ("Debit note", "debit_note"),
                        ("Supplier credit", "opening_credit"),
                    ]
                    .map(|(l, v)| Choice::new(l, v))
                    .to_vec(),
                ),
            ],
        );
        toolbar.event = "filter";
        if !self.unavailable {
            content.push(&self.strips()?);
        }
        content.push(&render(toolbar)?);
        if self.unavailable {
            let mut empty = EmptyState::missing(
                "Bills unavailable",
                "This company's bills cannot be read with your current access.",
            );
            empty.id = "payables-bills-unavailable".into();
            content.push(&render(empty)?);
        } else {
            let compact = self.columns.mode() == RowMode::Compact;
            let mut rows = Vec::new();
            for d in &self.documents {
                let mut row = FlexRow::new(d.id.to_string());
                row.dom_id = Some(format!("payables-bill-{}", d.id));
                // The supplier's own invoice number is what a person looks a
                // bill up by, so it is the link; ours comes only on posting.
                let kind = format::kind(&d.document_type);
                let doc_units =
                    super::fx::minor_units_for(&self.units_map, self.units, &d.currency_code);
                row = row
                    .slot(
                        "number",
                        super::fx::tabular_cell(
                            &format::typed_number(&d.document_type, d.document_number),
                            d.document_number.is_none(),
                        )?,
                    )
                    .slot(
                        "document_type",
                        format::badge(
                            &if d.opening && d.document_type == "bill" {
                                format!("{kind} · Opening")
                            } else {
                                kind.to_owned()
                            },
                            BadgeKind::Neutral,
                            false,
                        )?,
                    )
                    .cell("party", Cell::text(&d.party_name))
                    .slot(
                        "party_document_number",
                        render(RecordLink {
                            workspace: self.framed,
                            kind: crate::MODULE,
                            record_id: &d.id.to_string(),
                            href: &format!("{INDEX}/{}", d.id),
                            class: "font-medium whitespace-nowrap text-ink-strong hover:underline",
                            // A bill not posted yet has no number of ours,
                            // so the supplier's invoice number is its link.
                            body: Html::text(
                                d.party_document_number.as_deref().unwrap_or("No number"),
                            ),
                        })?,
                    )
                    .slot(
                        "document_date",
                        super::fx::tabular_cell(
                            &bilibi_finance_ledger::dates::display_text(&d.document_date),
                            false,
                        )?,
                    )
                    .slot(
                        "due_date",
                        if d.document_type == "opening_credit" {
                            super::fx::tabular_cell("—", true)?
                        } else {
                            super::fx::tabular_cell(
                                &bilibi_finance_ledger::dates::display_text(&d.due_date),
                                false,
                            )?
                        },
                    )
                    .slot(
                        "total",
                        super::fx::dual_money_cell(
                            d.total,
                            doc_units,
                            &d.currency_code,
                            Some(d.functional_total),
                            self.units,
                            &d.book_currency_code,
                            compact,
                        )?,
                    )
                    .slot(
                        "outstanding",
                        super::fx::owed_cell(
                            d.outstanding,
                            doc_units,
                            &d.currency_code,
                            d.functional_outstanding,
                            self.units,
                            &d.book_currency_code,
                            compact,
                        )?,
                    )
                    .slot(
                        "status",
                        match Owed::read(d.payment_status, d.days_overdue) {
                            Some(owed) => owed.badges(),
                            None if d.replaced && d.status == "posted" => {
                                format::badge("Replaced", BadgeKind::Neutral, true)?
                            }
                            None => format::status(&d.status)?,
                        },
                    )
                    .slot(
                        "match_status",
                        match &d.match_status {
                            Some(s) => format::match_badge(s, "")?,
                            None => Html::text("—"),
                        },
                    );
                row.actions = self.row_actions(d)?;
                rows.push(row);
            }
            let mut pager = Pagination::new(
                "payables-bills-pagination",
                PageCounts::new(self.list.page, self.list.page_size, self.total),
                &SIZES,
            );
            pager.filters_event = "filter";
            let mut table =
                FlexTable::new("payables-bills-table", self.columns.flex_columns(), rows)
                    .phone_columns(&["party", "party_document_number", "outstanding", "status"])
                    .sorted(self.list.sort_by.as_deref(), self.list.sort_dir)
                    .pagination(pager);
            table.actions = self.can_approve || self.can_match || self.can_pay;
            table.event = "bills_grid";
            table.caption = "Bills";
            table.framed = false;
            table.zoom = self.columns.zoom;
            table.suggestions = self.columns.flex_suggestions();
            table.empty = Some(TableEmpty::Content(self.empty_list()?));
            content.push(&render(table)?);
        }
        if let Some(opening) = &mut self.opening {
            content.push(&opening.body(db, scope).await?);
        }
        if let Some(record) = &self.record {
            content.push(&record.dialog()?);
        }
        View {
            title_actions: bilibi_ui::Html::EMPTY,
            actions,
            content,
        }
        .render()
        .map_err(|_| Error::Internal)
    }
}

#[derive(Template)]
#[template(path = "bills.html")]
struct View {
    title_actions: Html,
    actions: Html,
    content: Html,
}

impl Bills {
    /// An empty list invites a first bill only when nothing is filtered.
    /// Overdue with no rows says so and offers a way back to every bill.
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
                "No bills yet",
                "A new bill stays a draft until you post it.",
            )
        } else if overdue_only {
            ("No overdue bills", "Clear the filter to see every bill.")
        } else {
            ("No bills match", "Change the filters to see more bills.")
        };
        let mut empty = EmptyState::missing(title, reason);
        empty.id = "payables-bills-empty".into();
        if !self.list.has_filters() && self.can_create {
            empty.action = render(CreateButton {
                noun: "Bill",
                event: "show_record",
                id: "payables-bills-empty-add",
                ..CreateButton::default()
            })?;
        } else if self.list.has_filters() {
            empty.action = render(Button {
                id: "payables-bills-clear-filters",
                button_type: "button",
                event: "clear_filters",
                body: Html::text("Clear filters"),
                ..Button::default()
            })?;
        }
        render(empty)
    }

    /// Awaiting payment, overdue and what is not posted yet above the list.
    /// Each opens the list narrowed to it. Nothing while there are no bills.
    fn strips(&self) -> Result<Html> {
        let Some(s) = self.summary.as_ref().filter(|s| {
            s.not_posted.count > 0 || s.awaiting_payment.count > 0 || s.overdue.count > 0
        }) else {
            return Ok(Html::EMPTY);
        };
        let amount = |tally: &Tally| {
            format!(
                "{} {}",
                Money::display_decimal(tally.amount, self.units),
                self.currency
            )
            .trim_end()
            .to_owned()
        };
        let count = |tally: &Tally| OwedSummary::counted(tally.count, "bill", "bills");
        OwedSummary::strips(
            "payables-bills-summary",
            vec![
                OwedFigure {
                    title: "Awaiting payment",
                    detail: count(&s.awaiting_payment),
                    amount: amount(&s.awaiting_payment),
                    href: format!("{INDEX}?status=unpaid"),
                },
                OwedFigure {
                    title: "Overdue",
                    detail: s.overdue_detail("bill", "bills"),
                    amount: amount(&s.overdue),
                    href: format!("{INDEX}?status=overdue"),
                },
                OwedFigure {
                    title: "Not posted yet",
                    detail: count(&s.not_posted),
                    amount: amount(&s.not_posted),
                    href: format!("{INDEX}?status=not_posted"),
                },
            ],
        )
    }

    /// A row's next step, local icons and menu: what its bill page offers for
    /// its state. Request payment is the named next step on a bill still owed.
    fn row_actions(&self, d: &DocumentPageRow) -> Result<Html> {
        let here = format!("{INDEX}/{}", d.id);
        let mut items = Vec::new();
        if d.status == "draft" && self.can_approve {
            // Approve posts from the bill page. The row only opens that page.
            items.push(RecordAction::next("Approve", here.clone()));
        }
        if d.document_type == "bill"
            && d.status == "posted"
            && self.can_pay
            && d.outstanding
                .is_some_and(|owed| owed > rust_decimal::Decimal::ZERO)
        {
            items.push(RecordAction::next(
                "Request payment",
                format!("{NEW_PAYMENT}?bill={}", d.id),
            ));
        }
        if self.can_match
            && matches!(d.status.as_str(), "approved" | "held")
            && d.match_status.as_deref() == Some("held")
        {
            items.push(RecordAction::here(
                "check-badge",
                "Approve exceptions",
                &here,
                "approve_exception",
            ));
        }
        if self.can_approve && matches!(d.status.as_str(), "draft" | "approved" | "held") {
            items.push(RecordAction::here("no-symbol", "Void", &here, "void"));
        }
        RecordActions::row(
            &format!("payables-bill-{}-actions", d.id),
            &format!(
                "{} {}",
                format::kind(&d.document_type),
                format::number(d.document_number)
            ),
            items,
        )
    }
}

impl Bills {
    /// Opens the bill dialog: a new bill, or what an address asked for.
    pub(super) async fn open_record(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        note: bool,
        query: HashMap<String, String>,
    ) -> Result<()> {
        if !self.pages.allowed(db, scope, CREATE_DOCUMENTS).await? {
            return Ok(());
        }
        let mut form = BillForm::new(self.pages.clone(), note, &query)?;
        form.reload(db, scope).await?;
        self.record = Some(Box::new(form));
        Ok(())
    }

    /// Opens the dialog an address asked for, once.
    pub(super) async fn open_requested(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        if let Some((note, query)) = self.requested.take() {
            self.open_record(db, scope, note, query).await?;
        }
        Ok(())
    }
}

/// `?record=bill` (a new bill), `?correct=<draft>` or `?debit_note=<bill>`:
/// the dialog an address opens, as `BillForm::new` reads it.
fn requested(query: &HashMap<String, String>) -> Option<(bool, HashMap<String, String>)> {
    let id = |key: &str| params::positive_id(query.get(key).map(String::as_str));
    if let Some(bill) = id("debit_note") {
        return Some((true, HashMap::from([("bill".into(), bill.to_string())])));
    }
    if let Some(draft) = id("correct") {
        return Some((
            false,
            HashMap::from([("correct".into(), draft.to_string())]),
        ));
    }
    (query.get("record").map(String::as_str) == Some("bill")).then(|| (false, HashMap::new()))
}

impl LiveState<Scope, Error> for Bills {
    fn subscriptions(&mut self) -> Vec<bilibi_ui::page::Subscription> {
        vec![bilibi_ui::page::Subscription {
            receiver: self.fill_wake.subscribe(),
        }]
    }

    fn uploads(&mut self) -> Option<&mut bilibi_ui::Uploads> {
        self.record.as_mut()?.uploads.as_mut()
    }

    fn update<'a>(&'a mut self, mut r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            if self
                .record
                .as_ref()
                .is_some_and(|form| !form.belongs_to(r.scope))
            {
                self.record = None;
            }
            if let LiveInput::Event(value) = r.input {
                let kind = value["type"].as_str().unwrap_or("");
                if kind == "show_record" {
                    self.open_record(r.db, r.scope, false, HashMap::new())
                        .await?;
                } else if kind == "cancel_record" {
                    self.record = None;
                } else if matches!(kind, "fill_file" | "undo_fill") {
                    if let Some(record) = self.record.as_mut() {
                        if kind == "fill_file" {
                            record.begin_fill(
                                r.scope,
                                value["key"].as_str(),
                                self.fill_wake.clone(),
                            );
                        } else {
                            record.undo_fill(r.db, r.scope).await;
                        }
                    }
                } else if matches!(kind, "edit" | "add_line" | "remove_line" | "save") {
                    let Some(record) = self.record.as_mut() else {
                        return Err(Error::Invalid);
                    };
                    if let Some(to) = record.act(r.db, r.scope, r.credential, value).await? {
                        let message = record.saved();
                        self.record = None;
                        return Ok(LiveBody {
                            redirect: Some(to),
                            flash: Some((StatusKind::Success, message)),
                            ..LiveBody::default()
                        });
                    }
                    return Ok(LiveBody {
                        html: self.body(r.db, r.scope).await?,
                        query: self.list.to_params(),
                        ..LiveBody::default()
                    });
                }
                match kind {
                    "open_opening" if self.can_open => {
                        self.opening = Some(Opening::new(self.pages.contracts.clone())?)
                    }
                    "close_opening" => self.opening = None,
                    "clear-flash" if self.opening.is_none() => {
                        if value["key"].as_str() == Some(StatusKind::Success.name()) {
                            self.success = false;
                        }
                        if self
                            .flash
                            .as_ref()
                            .is_some_and(|(kind, _)| value["key"].as_str() == Some(kind.name()))
                        {
                            self.flash = None;
                        }
                    }
                    bilibi_finance_ledger::OPEN_NEXT_YEAR_EVENT => {
                        let outcome = bilibi_finance_ledger::open_next_year(
                            &self.pages.contracts,
                            r.db,
                            r.scope,
                            r.credential,
                            super::PAGES,
                            value,
                        )
                        .await?;
                        self.flash = Some(outcome.clone());
                        self.reload(r.db, r.scope).await?;
                        return Ok(LiveBody {
                            html: self.body(r.db, r.scope).await?,
                            query: self.list.to_params(),
                            notice: Some(outcome),
                            ..LiveBody::default()
                        });
                    }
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
                            self.success = true;
                            self.list.search.clear();
                            self.list.apply_filters(&HashMap::from([
                                ("source".into(), "opening".into()),
                                ("status".into(), "".into()),
                                ("document_type".into(), "".into()),
                            ]));
                            self.reload(r.db, r.scope).await?;
                        }
                        return Ok(LiveBody {
                            html: self.body(r.db, r.scope).await?,
                            query: self.list.to_params(),
                            ..LiveBody::default()
                        });
                    }
                    _ => {}
                }
            }
            let reload = match r.input {
                LiveInput::Refresh => {
                    if let Some(record) = self.record.as_mut() {
                        record.refresh_fill(r.db, r.scope).await;
                    }
                    true
                }
                LiveInput::Params(values) => {
                    self.list =
                        ListState::parse(values, SPEC.clone()).map_err(|_| Error::Internal)?;
                    true
                }
                LiveInput::Event(v) => match v["type"].as_str() {
                    Some("filter") => {
                        self.list.apply_filters(
                            &params::form_values_checked(v, "filters", params::FIELD_LIMIT)
                                .map_err(bilibi_database::Error::refused)?,
                        );
                        true
                    }
                    Some("clear_filters") => {
                        clear_list_filters(&mut self.list);
                        true
                    }
                    Some("page") => {
                        self.list.put_page(v["page"].as_str());
                        true
                    }
                    Some("bills_grid") => match self.columns.handle(
                        &params::string_values_checked(v, params::FIELD_LIMIT)
                            .map_err(bilibi_database::Error::refused)?,
                    ) {
                        ColumnsOutcome::Sort(column) => {
                            self.list.next_sort(&column);
                            true
                        }
                        ColumnsOutcome::Update | ColumnsOutcome::Noop => false,
                    },
                    Some(
                        "open_opening" | "close_opening" | "clear-flash" | "show_record"
                        | "cancel_record" | "fill_file" | "undo_fill",
                    ) => false,
                    _ => return Err(Error::Invalid),
                },
            };
            if reload {
                self.reload(r.db, r.scope).await?;
            }
            self.open_requested(r.db, r.scope).await?;
            Ok(LiveBody {
                html: self.body(r.db, r.scope).await?,
                query: self.list.to_params(),
                ..LiveBody::default()
            })
        })
    }
}
