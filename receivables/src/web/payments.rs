//! The receipts list and its Record receipt dialog. Reads `payment.list`,
//! `customer.list`, `series.list`, `document.list` and the ledger's account
//! list; recording calls `payment.record`. A receipt is allocated in full to
//! issued invoices of one customer, so the dialog lists that customer's open
//! invoices and asks how much of the receipt goes to each.
use super::{
    customer_list::CustomerList,
    denied,
    deposits::DepositsTab,
    format::{self as f, Errors},
    fx, render, Account, Flash, Pages, Written, RECEIPTS,
};
use crate::{CashDiscountTerm, Document, Payment, Series, Setup, POST_PAYMENTS};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{MoneySeen, RecordAction, RecordActions};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BadgeKind, BuiltinColumn, Cell, Choice, ColumnsOutcome, CreateButton, EmptyState,
    Filter, FilterToolbar, FlexRow, FlexTable, Header, Html, ListColumns, ListSpec, ListState,
    PageCounts, PageVariant, Pagination, RecordLink, SortDir, StatusKind, Tab, TableEmpty, Tabs,
    ToolbarControl,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

mod dialog;
mod discounts;
mod seen;

const SIZES: [u64; 3] = [25, 50, 100];
static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        sortable: BTreeMap::from([
            ("number".into(), SortDir::Desc),
            ("payment_date".into(), SortDir::Desc),
            ("amount".into(), SortDir::Desc),
        ]),
        default_sort: Some("number".into()),
        page_sizes: SIZES.to_vec(),
        filters: [
            (
                "tab".into(),
                Filter::one_of(&["", "receipts", "deposits"], ""),
            ),
            (
                "status".into(),
                Filter::one_of(
                    &[
                        "",
                        "posted",
                        "reversed",
                        "unallocated",
                        "open",
                        "partially_allocated",
                        "allocated",
                    ],
                    "",
                ),
            ),
            ("customer".into(), Filter::string("")),
        ]
        .into(),
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("receipts list spec")
});

pub(super) fn status_badge(p: &Payment) -> Result<Html> {
    if p.reversal.is_some() {
        Ok(bilibi_ui::status_badge(BadgeKind::Warning, "Reversed"))
    } else {
        Ok(bilibi_ui::status_badge(BadgeKind::Success, "Posted"))
    }
}

/// The Record receipt dialog while it is open.
pub(super) struct Draft {
    pub values: HashMap<String, String>,
    /// The chosen customer's issued invoices that still owe something.
    pub open: Vec<Document>,
    pub fx: fx::FxFormState,
    pub errors: Errors,
}

#[derive(askama::Template)]
#[template(
    source = r#"<p id="{{ id }}" class="text-xs text-ink-muted">{{ text }}</p>"#,
    ext = "html"
)]
pub(super) struct Note<'a> {
    pub id: &'a str,
    pub text: &'a str,
}

pub(super) struct Payments {
    pages: Pages,
    list: ListState,
    columns: ListColumns,
    /// The page of receipts the address asks for, and how many match.
    rows: Vec<Payment>,
    total: u64,
    customers: CustomerList,
    series: Vec<Series>,
    accounts: Vec<Account>,
    cash_discount_terms: Vec<CashDiscountTerm>,
    fx_catalog: fx::FxCatalog,
    control: Option<i64>,
    discount_account: Option<i64>,
    setup: Option<Setup>,
    deposits: DepositsTab,
    figures: f::Figures,
    can_record: bool,
    draft: Option<Draft>,
    /// The invoice an address asked to record a receipt for (`?receive=`),
    /// as an invoice's own "Record receipt" sends it here.
    receive: Option<i64>,
    /// The customer an address asked to record a receipt from (`?customer=`),
    /// as a customer's own page sends it here.
    receive_from: Option<i64>,
    /// Money another page saw and sent here to record (a bank statement
    /// line), with the page to go back to once it is saved.
    seen: Option<MoneySeen>,
    /// Whether the dialog for `seen` is still to be opened.
    open_seen: bool,
    next_year: Option<bilibi_finance_ledger::NextYearNotice>,
    flash: Flash,
    framed: bool,
}

impl Payments {
    pub(super) fn new(pages: Pages, query: &HashMap<String, String>, framed: bool) -> Result<Self> {
        let columns = vec![
            BuiltinColumn::new("number", "Receipt").sortable("number"),
            BuiltinColumn::new("customer", "Customer"),
            BuiltinColumn::new("payment_date", "Date").sortable("payment_date"),
            BuiltinColumn::new("amount", "Amount")
                .sortable("amount")
                .right(),
            BuiltinColumn::new("discount", "Cash discount").right(),
            BuiltinColumn::new("deposit", "Deposited to"),
            BuiltinColumn::new("reference", "Reference"),
            BuiltinColumn::new("status", "Status"),
        ];
        let list = ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?;
        let deposits_tab = list.filters.get("tab").map(String::as_str) == Some("deposits");
        Ok(Self {
            pages,
            list,
            columns: ListColumns::mount("receivables-receipts-table", columns)
                .map_err(|_| Error::Internal)?,
            rows: vec![],
            total: 0,
            customers: CustomerList::default(),
            series: vec![],
            accounts: vec![],
            cash_discount_terms: vec![],
            fx_catalog: fx::FxCatalog::default(),
            control: None,
            discount_account: None,
            setup: None,
            deposits: DepositsTab::new()?,
            figures: f::Figures::default(),
            can_record: false,
            draft: None,
            receive: (!deposits_tab)
                .then(|| params::positive_id(query.get("receive").map(String::as_str)))
                .flatten(),
            receive_from: (!deposits_tab)
                .then(|| params::positive_id(query.get("customer").map(String::as_str)))
                .flatten(),
            seen: (!deposits_tab).then(|| MoneySeen::read(query)).flatten(),
            open_seen: !deposits_tab,
            next_year: None,
            flash: Flash::default(),
            framed,
        })
    }

    pub(super) async fn first(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<String> {
        self.mounted(db, scope).await?;
        self.body()
    }

    /// Load, then open Record receipt on the invoice the address named.
    pub(super) async fn mounted(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        self.load(db, scope).await?;
        if self.deposits_tab() {
            self.receive = None;
            self.receive_from = None;
            self.open_seen = false;
            return Ok(());
        }
        if let Some(invoice) = self.receive.take() {
            self.start_receipt(db, scope, Some(invoice)).await?;
        } else if let Some(customer) = self.receive_from.take() {
            self.start_receipt(db, scope, None).await?;
            self.customers
                .reread(&self.pages, db, scope, customer)
                .await?;
            let open = self.open_invoices(db, scope, &customer.to_string()).await?;
            if let Some(draft) = &mut self.draft {
                draft
                    .values
                    .insert("customer_id".into(), customer.to_string());
                let cur = draft
                    .fx
                    .effective_currency(&self.figures.currency)
                    .to_owned();
                if !open.is_empty() && !open.iter().any(|d| d.currency_code == cur) {
                    draft.fx.currency_code = open[0].currency_code.clone();
                    let pay_date = draft
                        .values
                        .get("payment_date")
                        .cloned()
                        .unwrap_or_default();
                    draft
                        .fx
                        .lookup(
                            db,
                            &self.pages,
                            scope,
                            &self.fx_catalog,
                            &self.figures.currency,
                            &pay_date,
                        )
                        .await;
                }
                draft.open = open;
            }
        } else if self.seen.is_some() && std::mem::take(&mut self.open_seen) {
            self.start_seen(db, scope).await?;
        }
        Ok(())
    }

    /// Open the Record receipt dialog: today, the only open series, and for
    /// an invoice, its customer with what it still owes applied to it.
    async fn start_receipt(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        invoice: Option<i64>,
    ) -> Result<()> {
        if !self.can_record {
            self.flash.set(StatusKind::Error, denied());
            return Ok(());
        }
        self.fx_catalog = fx::FxCatalog::load(db, &self.pages, scope, &self.figures).await;
        let today = self.pages.today(db, scope).await;
        let mut values = HashMap::from([("payment_date".to_owned(), today.clone())]);
        let mut fx_state =
            fx::FxFormState::new(&self.figures.currency, self.fx_catalog.default_rate_type());
        let mut open = self
            .series
            .iter()
            .filter(|s| s.kind == "payment" && s.active);
        if let (Some(only), None) = (open.next(), open.next()) {
            values.insert("series_id".into(), only.id.to_string());
        }
        let mut owed = vec![];
        if let Some(id) = invoice {
            let invoice: Option<Document> = self
                .pages
                .read(
                    db,
                    scope,
                    "finance.receivables.document.get",
                    json!({"document_id": id}),
                )
                .await
                .ok()
                .and_then(|v| serde_json::from_value(v).ok());
            match invoice.filter(|d| d.outstanding.is_some_and(|m| m.is_positive())) {
                Some(d) => {
                    let customer_id = d.customer_id;
                    let customer = customer_id.to_string();
                    self.customers
                        .reread(&self.pages, db, scope, customer_id)
                        .await?;
                    owed = self.open_invoices(db, scope, &customer).await?;
                    values.insert("customer_id".into(), customer);
                    fx_state.currency_code = d.currency_code.clone();
                    fx_state
                        .lookup(
                            db,
                            &self.pages,
                            scope,
                            &self.fx_catalog,
                            &self.figures.currency,
                            &today,
                        )
                        .await;
                    let txn_figures =
                        f::Figures::for_currency(&fx_state.currency_code, d.currency_minor_units);
                    let customer_rec = self.customers.iter().find(|c| c.id == customer_id);
                    let net_cash = discounts::prefill_for_invoice(
                        &mut values,
                        &d,
                        customer_rec,
                        &self.cash_discount_terms,
                        self.discount_account,
                        &txn_figures,
                    )
                    .map(|m| txn_figures.shown(m))
                    .unwrap_or_default();
                    values.insert("amount".into(), net_cash);
                }
                None => self
                    .flash
                    .set(StatusKind::Info, "That invoice owes nothing now."),
            }
        }
        // Start on the account the last receipt was deposited to.
        let latest = self
            .pages
            .page::<Payment>(
                db,
                scope,
                "finance.receivables.payment.list",
                json!({"page_size": 1, "names": false}),
            )
            .await?;
        if let Some(last) = latest.records.first() {
            if self
                .deposit_accounts()
                .iter()
                .any(|a| a.id == last.deposit_account_id)
            {
                values.insert(
                    "deposit_account_id".into(),
                    last.deposit_account_id.to_string(),
                );
            }
        }
        self.draft = Some(Draft {
            values,
            open: owed,
            fx: fx_state,
            errors: Errors::default(),
        });
        Ok(())
    }

    /// Where a receipt may be deposited: asset accounts, bank-linked ones
    /// first, never the receivable control. The facade still accepts the
    /// wider set; this list is an order, not a name match.
    fn deposit_accounts(&self) -> Vec<&Account> {
        let selected = self.draft.as_ref().and_then(|d| {
            d.values
                .get("deposit_account_id")
                .and_then(|v| v.parse::<i64>().ok())
        });
        let mut accounts: Vec<&Account> = self
            .accounts
            .iter()
            .filter(|a| {
                a.postable()
                    && (a.account_type == "asset" || selected == Some(a.id))
                    && Some(a.id) != self.control
            })
            .collect();
        accounts.sort_by_key(|a| (!a.bank_linked, a.code.as_str()));
        accounts
    }

    /// The open tab's page of records, searched and sorted in the database.
    async fn read_rows(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        let ids: Vec<i64> = if self.deposits_tab() {
            self.deposits
                .load(db, &self.pages, scope, &mut self.list)
                .await?;
            self.deposits.rows.iter().map(|p| p.customer_id).collect()
        } else {
            let mut input = super::list_input(&self.list);
            input["names"] = json!(false);
            if let Some(status) = self.list.filters.get("status") {
                if matches!(status.as_str(), "posted" | "reversed") {
                    input["status"] = json!(status);
                }
            }
            if let Some(customer) =
                params::positive_id(self.list.filters.get("customer").map(String::as_str))
            {
                input["customer_id"] = json!(customer);
            }
            let found = self
                .pages
                .page(db, scope, "finance.receivables.payment.list", input)
                .await?;
            self.rows = found.records;
            self.total = found.total.max(0) as u64;
            self.list.page = found.page.max(1) as u64;
            self.rows.iter().map(|p| p.customer_id).collect()
        };
        self.customers.cover(&self.pages, db, scope, &ids).await
    }

    async fn load(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.customers.update(&self.pages, db, scope).await?;
        self.read_rows(db, scope).await?;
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
        self.accounts = self.pages.accounts(db, scope).await;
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
        let setup = self
            .pages
            .read(db, scope, "finance.receivables.setup.get", json!({}))
            .await
            .ok();
        self.setup = setup
            .as_ref()
            .and_then(|v| serde_json::from_value(v["setup"].clone()).ok());
        self.control = self.setup.as_ref().map(|s| s.receivable_account_id);
        self.discount_account = self.setup.as_ref().and_then(|s| s.cash_discount_account_id);
        self.figures = self.pages.figures(db, scope).await;
        self.can_record = self.pages.allowed(db, scope, POST_PAYMENTS).await?;
        self.next_year = self.pages.next_year_notice(db, scope).await;
        Ok(())
    }

    fn customer_name(&self, id: i64) -> String {
        self.customers
            .iter()
            .find(|c| c.id == id)
            .map_or_else(|| format!("Customer #{id}"), |c| c.name.clone())
    }

    fn deposits_tab(&self) -> bool {
        self.list.filters.get("tab").map(String::as_str) == Some("deposits")
    }

    fn body(&mut self) -> Result<String> {
        let framed = self.framed;
        let deposits_tab = self.deposits_tab();
        let mut r_tab = Tab::patch(RECEIPTS, "All receipts", !deposits_tab);
        r_tab.id = "receivables-tab-receipts";
        let mut d_tab = Tab::patch(
            "/finance/receivables/receipts?tab=deposits",
            "Customer deposits",
            deposits_tab,
        );
        d_tab.id = "receivables-tab-deposits";
        let tabs_html = render(Tabs {
            id: "receivables-receipts-tabs",
            label: "Receipt views",
            class: "mb-2",
            tabs: vec![r_tab, d_tab],
        })?;
        if deposits_tab {
            let actions = if self.can_record {
                render(CreateButton {
                    noun: "Deposit",
                    id: "receivables-deposits-add",
                    event: "show_deposit",
                    ..CreateButton::default()
                })?
            } else {
                Html::EMPTY
            };
            let mut body = render(Header {
                title: Html::text("Receipts"),
                title_actions: bilibi_ui::Html::EMPTY,
                actions,
                ..Header::default()
            })?;
            if let Some(notice) = &self.next_year {
                body.push(&notice.render("receivables-receipts-next-year", None)?);
            }
            body.push(&tabs_html);
            body.push(&self.deposits.render(
                &self.list,
                &self.customers,
                &self.accounts,
                &self.figures,
                self.can_record,
                framed,
            )?);
            let modal = match &self.deposits.draft {
                Some(draft) => Some(self.deposits.dialog(
                    draft,
                    &self.customers,
                    &self.accounts,
                    self.control,
                    &self.fx_catalog,
                    &self.figures,
                    &self.flash,
                )?),
                None => None,
            };
            return f::frame(
                "receivables-receipts",
                PageVariant::List,
                &self.flash,
                body,
                modal,
            );
        }
        self.columns.load(&self.rows, |p| p.id.to_string());
        let actions = if self.can_record {
            render(CreateButton {
                noun: "Receipt",
                id: "receivables-receipts-add",
                event: "show_record",
                ..CreateButton::default()
            })?
        } else {
            Html::EMPTY
        };
        let mut customer_choices = vec![Choice::new("All customers", "")];
        customer_choices.extend(
            self.customers
                .iter()
                .map(|c| Choice::new(&c.name, c.id.to_string())),
        );
        let mut content = Html::EMPTY;
        if let Some(notice) = &self.next_year {
            content.push(&notice.render("receivables-receipts-next-year", None)?);
        }
        content.push(&tabs_html);
        content.push(&render(FilterToolbar {
            event: "filter",
            ..FilterToolbar::new(
                "receivables-receipts-filters",
                vec![
                    ToolbarControl::search(
                        "receivables-receipts-search",
                        "search",
                        "Search receipts",
                        &self.list.search,
                        "Search by number, customer or reference…",
                    ),
                    ToolbarControl::select(
                        "receivables-receipts-status",
                        "status",
                        "Filter by status",
                        &self.list.filters["status"],
                        [
                            ("All statuses", ""),
                            ("Posted", "posted"),
                            ("Reversed", "reversed"),
                        ]
                        .map(|(l, v)| Choice::new(l, v))
                        .to_vec(),
                    ),
                    ToolbarControl::select(
                        "receivables-receipts-customer",
                        "customer",
                        "Filter by customer",
                        &self.list.filters["customer"],
                        customer_choices,
                    ),
                ],
            )
        })?);
        let mut rows = Vec::new();
        for p in &self.rows {
            let mut row = FlexRow::new(p.id.to_string());
            row.dom_id = Some(format!("receivables-receipt-{}", p.id));
            let mut items = Vec::new();
            if self.can_record && p.reversal.is_none() {
                items.push(RecordAction::here(
                    "arrow-uturn-left",
                    "Reverse receipt",
                    &format!("{RECEIPTS}/{}", p.id),
                    "reverse",
                ));
            }
            row.actions = RecordActions::row(
                &format!("receivables-receipt-{}-actions", p.id),
                &p.payment_reference,
                items,
            )?;
            rows.push(
                row.slot(
                    "number",
                    render(RecordLink {
                        workspace: framed,
                        kind: crate::MODULE,
                        record_id: &p.id.to_string(),
                        href: &format!("{RECEIPTS}/{}", p.id),
                        class: "font-medium whitespace-nowrap text-ink-strong hover:underline",
                        body: Html::text(&p.payment_reference),
                    })?,
                )
                .cell("customer", Cell::text(self.customer_name(p.customer_id)))
                .cell(
                    "payment_date",
                    Cell::text(bilibi_finance_ledger::dates::display_text(&p.payment_date)),
                )
                .slot(
                    "amount",
                    fx::dual_money_cell(
                        p.amount,
                        &p.currency_code,
                        p.currency_minor_units,
                        Some(p.functional_amount),
                        &self.figures,
                    )?,
                )
                .slot(
                    "discount",
                    if p.discount_total.is_positive() {
                        fx::dual_money_cell(
                            p.discount_total,
                            &p.currency_code,
                            p.currency_minor_units,
                            Some(p.functional_discount_total),
                            &self.figures,
                        )?
                    } else {
                        Html::text("—")
                    },
                )
                .slot(
                    "deposit",
                    super::account_html(&self.accounts, p.deposit_account_id)?,
                )
                .cell("reference", Cell::text(f::optional(&p.reference)))
                .slot("status", status_badge(p)?),
            );
        }
        let mut table = FlexTable::new(
            "receivables-receipts-table",
            self.columns.flex_columns(),
            rows,
        )
        .phone_columns(&["customer", "number", "amount", "status"])
        .sorted(self.list.sort_by.as_deref(), self.list.sort_dir)
        .pagination(Pagination {
            filters_event: "filter",
            ..Pagination::new(
                "receivables-receipts-pagination",
                PageCounts::new(self.list.page, self.list.page_size, self.total),
                &SIZES,
            )
        });
        table.caption = "Receipts";
        table.actions = self.can_record;
        table.framed = false;
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        let filtered = !self.list.search.trim().is_empty()
            || matches!(self.list.filters["status"].as_str(), "posted" | "reversed")
            || !self.list.filters["customer"].is_empty();
        let mut empty = if filtered {
            EmptyState::missing(
                "No receipts match",
                "Change the filters to see more receipts.",
            )
        } else {
            EmptyState::missing(
                "No receipts yet",
                "Each receipt is applied to the invoices it settles.",
            )
        };
        if !filtered && self.can_record {
            empty.action = render(CreateButton {
                noun: "Receipt",
                id: "receivables-receipts-empty-add",
                event: "show_record",
                ..CreateButton::default()
            })?;
        }
        table.empty = Some(TableEmpty::Content(render(empty)?));
        content.push(&render(table)?);
        let mut body = render(Header {
            title: Html::text("Receipts"),
            title_actions: bilibi_ui::Html::EMPTY,
            actions,
            ..Header::default()
        })?;
        body.push(&content);
        let modal = match &self.draft {
            Some(draft) => Some(self.dialog(draft)?),
            None => None,
        };
        f::frame(
            "receivables-receipts",
            PageVariant::List,
            &self.flash,
            body,
            modal,
        )
    }

    /// The issued invoices of one customer that still owe something, oldest due first.
    async fn open_invoices(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        customer: &str,
    ) -> Result<Vec<Document>> {
        let Ok(id) = customer.parse::<i64>() else {
            return Ok(vec![]);
        };
        let mut open: Vec<Document> = self
            .pages
            .read_all::<Document>(
                db,
                scope,
                "finance.receivables.document.list",
                json!({"customer_id": id, "kind": "invoice", "status": "issued"}),
                ("after", "next_after"),
            )
            .await?
            .into_iter()
            .filter(|d| d.outstanding.is_some_and(|m| m.is_positive()))
            .collect();
        open.sort_by(|a, b| (&a.due_date, a.id).cmp(&(&b.due_date, b.id)));
        Ok(open)
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &serde_json::Value,
    ) -> Result<LiveBody> {
        let mut redirect = None;
        let event = v["type"].as_str().ok_or(Error::Invalid)?;
        if !matches!(
            event,
            "clear-flash"
                | "grid"
                | "deposits_grid"
                | "deposit_summary_grid"
                | "deposit_change"
                | "receipt_change"
                | "apply_oldest"
        ) {
            self.flash.clear();
        }
        match event {
            "clear-flash" => self.flash.dismiss(v),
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
                self.next_year = self.pages.next_year_notice(db, scope).await;
            }
            "filter" => {
                let current_tab = self.list.filters.get("tab").cloned().unwrap_or_default();
                self.list.apply_filters(
                    &params::form_values_checked(v, "filters", params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                if !current_tab.is_empty() {
                    self.list.filters.insert("tab".into(), current_tab);
                }
                self.read_rows(db, scope).await?;
            }
            "page" => {
                self.list.put_page(v["page"].as_str());
                self.read_rows(db, scope).await?;
            }
            "grid" => {
                if let ColumnsOutcome::Sort(column) = self.columns.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                ) {
                    self.list.next_sort(&column);
                    self.read_rows(db, scope).await?;
                }
            }
            "deposits_grid" => {
                if let ColumnsOutcome::Sort(column) = self.deposits.columns.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                ) {
                    self.list.next_sort(&column);
                    self.read_rows(db, scope).await?;
                }
            }
            "deposit_summary_grid" => {
                self.deposits.summary_columns.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "show_deposit" => {
                self.deposits
                    .start_deposit(
                        db,
                        &self.pages,
                        scope,
                        self.can_record,
                        &mut self.fx_catalog,
                        &self.figures,
                        self.setup.as_ref(),
                        &self.accounts,
                        self.control,
                        None,
                        &mut self.flash,
                    )
                    .await?;
            }
            "cancel_deposit" => self.deposits.draft = None,
            "deposit_change" => {
                let picked = |deposits: &DepositsTab| {
                    let draft = deposits.draft.as_ref()?;
                    draft.values.get("customer_id")?.parse::<i64>().ok()
                };
                let before = picked(&self.deposits);
                self.deposits
                    .handle_change(db, &self.pages, scope, &self.fx_catalog, &self.figures, v)
                    .await?;
                if let Some(id) = picked(&self.deposits).filter(|id| Some(*id) != before) {
                    self.customers.reread(&self.pages, db, scope, id).await?;
                }
            }
            "save_deposit" => {
                if let Some(target) = self
                    .deposits
                    .handle_save(
                        db,
                        &self.pages,
                        scope,
                        credential,
                        &self.figures,
                        &mut self.flash,
                    )
                    .await?
                {
                    redirect = Some(target);
                    self.load(db, scope).await?;
                }
            }
            "show_record" => self.start_receipt(db, scope, None).await?,
            "cancel_record" => {
                self.draft = None;
                // Sent here by another page: Cancel goes back to it.
                redirect = self.seen.take().and_then(|seen| seen.back(None));
            }
            "receipt_change" => {
                let mut form = discounts::read_receipt_form(v);
                let after = form.get("customer_id").cloned().unwrap_or_default();
                let changed = self.draft.as_ref().is_some_and(|d| {
                    d.values.get("customer_id").cloned().unwrap_or_default() != after
                });
                let open = if changed {
                    if let Ok(id) = after.parse() {
                        self.customers.reread(&self.pages, db, scope, id).await?;
                    }
                    Some(self.open_invoices(db, scope, &after).await?)
                } else {
                    None
                };
                if let Some(draft) = &mut self.draft {
                    let prev_date = draft
                        .values
                        .get("payment_date")
                        .cloned()
                        .unwrap_or_default();
                    let next_date = form.get("payment_date").cloned().unwrap_or_default();
                    let date_changed = prev_date != next_date;
                    let default_rt = self.fx_catalog.default_rate_type();
                    let mut next_currency = form.get("currency_code").cloned();
                    if let Some(open) = open {
                        let current_cur = draft
                            .fx
                            .effective_currency(&self.figures.currency)
                            .to_owned();
                        let user_picked_cur = next_currency
                            .as_deref()
                            .is_some_and(|c| !c.eq_ignore_ascii_case(&current_cur));
                        if !user_picked_cur
                            && !open.is_empty()
                            && !open
                                .iter()
                                .any(|d| d.currency_code.eq_ignore_ascii_case(&current_cur))
                        {
                            next_currency = Some(open[0].currency_code.clone());
                        }
                        draft.open = open;
                    }
                    let (_, needs_lookup) = draft.fx.apply_change(
                        next_currency.as_deref(),
                        form.get("rate_type").map(String::as_str),
                        form.get("exchange_rate").map(String::as_str),
                        &self.figures.currency,
                        &default_rt,
                        date_changed,
                    );
                    if needs_lookup {
                        draft
                            .fx
                            .lookup(
                                db,
                                &self.pages,
                                scope,
                                &self.fx_catalog,
                                &self.figures.currency,
                                &next_date,
                            )
                            .await;
                    }
                    let open_cur = draft.open_for_currency(&self.figures.currency);
                    let txn_figures = draft.txn_figures(&self.fx_catalog, &self.figures);
                    let customer = after
                        .parse::<i64>()
                        .ok()
                        .and_then(|id| self.customers.iter().find(|c| c.id == id));
                    discounts::sync_on_change(
                        &draft.values,
                        &mut form,
                        &open_cur,
                        customer,
                        &self.cash_discount_terms,
                        self.discount_account,
                        &txn_figures,
                    );
                    draft.values = form;
                }
            }
            "apply_oldest" => {
                if let Some(draft) = &mut self.draft {
                    let open_cur = draft.open_for_currency(&self.figures.currency);
                    let txn_figures = draft.txn_figures(&self.fx_catalog, &self.figures);
                    let customer = draft
                        .values
                        .get("customer_id")
                        .and_then(|s| s.parse::<i64>().ok())
                        .and_then(|id| self.customers.iter().find(|c| c.id == id));
                    discounts::apply_oldest(
                        &mut draft.values,
                        &open_cur,
                        customer,
                        &self.cash_discount_terms,
                        self.discount_account,
                        &txn_figures,
                    );
                }
            }
            "save_receipt" => {
                if let Some(draft) = &mut self.draft {
                    let mut input = json!({});
                    let mut local = Errors::default();
                    for key in ["series_id", "customer_id", "deposit_account_id"] {
                        match f::posted(&draft.values, key).parse::<i64>() {
                            Ok(id) if id > 0 => input[key] = json!(id),
                            _ => local
                                .0
                                .entry(key.into())
                                .or_default()
                                .push("can't be blank".into()),
                        }
                    }
                    for key in ["payment_date", "amount"] {
                        let text = f::posted(&draft.values, key);
                        if text.is_empty() {
                            local
                                .0
                                .entry(key.into())
                                .or_default()
                                .push("can't be blank".into());
                        } else {
                            input[key] = json!(text);
                        }
                    }
                    for key in ["reference", "description"] {
                        f::put(&mut input, key, f::posted(&draft.values, key));
                    }
                    draft
                        .fx
                        .put_contract_input(&mut input, &self.figures.currency);
                    let open_cur = draft.open_for_currency(&self.figures.currency);
                    let allocations = discounts::build_allocations(&draft.values, &open_cur);
                    input["allocations"] = json!(allocations);
                    if !local.is_empty() {
                        draft.errors = local;
                    } else {
                        let mut draft = self.draft.take().ok_or(Error::Internal)?;
                        match self
                            .pages
                            .write(
                                db,
                                scope,
                                credential,
                                "save_receipt",
                                "finance.receivables.payment.record",
                                input,
                            )
                            .await?
                        {
                            Written::Done(record) => {
                                self.flash.set(
                                    StatusKind::Success,
                                    "Receipt recorded and posted to the ledger.",
                                );
                                // Back to the page that sent the person here,
                                // told which entry was posted; else the receipt.
                                redirect = self
                                    .seen
                                    .take()
                                    .and_then(|seen| seen.back(record["ledger_entry_id"].as_i64()))
                                    // That page says what happened to its line.
                                    .inspect(|_| self.flash = Flash::default())
                                    .or_else(|| {
                                        record["id"].as_i64().map(|id| format!("{RECEIPTS}/{id}"))
                                    });
                                self.load(db, scope).await?;
                            }
                            Written::Invalid(fields) => {
                                draft.errors = Errors(fields);
                                self.draft = Some(draft);
                            }
                            Written::Refused(message) => self
                                .flash
                                .set(StatusKind::Error, super::worded(message, "record receipts")),
                        }
                    }
                }
            }
            _ => return Err(Error::Invalid),
        }
        let flash = redirect
            .is_some()
            .then(|| self.flash.take_redirect())
            .flatten();
        Ok(LiveBody {
            html: self.body()?,
            query: self.list.to_params(),
            notice: self.flash.take_notice(),
            redirect,
            flash,
            ..LiveBody::default()
        })
    }
}

impl LiveState<Scope, Error> for Payments {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match r.input {
                LiveInput::Refresh => self.load(r.db, r.scope).await?,
                LiveInput::Params(values) => {
                    self.flash.clear();
                    self.list =
                        ListState::parse(values, SPEC.clone()).map_err(|_| Error::Internal)?;
                    self.read_rows(r.db, r.scope).await?;
                }
                LiveInput::Event(v) => return self.event(r.db, r.scope, r.credential, v).await,
            }
            Ok(LiveBody {
                html: self.body()?,
                query: self.list.to_params(),
                notice: self.flash.take_notice(),
                ..LiveBody::default()
            })
        })
    }
}
