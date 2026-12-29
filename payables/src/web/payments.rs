//! Supplier payments (`/finance/payables/payments`): payment requests waiting
//! for approval, paid or rejected, and multi-supplier payment batch runs
//! (`?tab=batches`).
mod batches;

use super::{
    advances::{AdvanceOutcome, AdvancesTab},
    batch_form::{BatchForm, Outcome},
    company, format as f, render, Pages, ADVANCES, NEW_PAYMENT, PAYMENTS,
};
use crate::{
    Payment, PaymentBatchLink, PaymentBatchSummary, PaymentRequest, PaymentRequestMatch,
    PaymentRequestPageQuery, POST_PAYMENTS, SUBMIT_PAYMENTS,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{
    dates, Account, AccountName, MinorUnits, Money, RecordAction, RecordActions,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BadgeKind, BuiltinColumn, Button, ButtonVariant, Cell, Choice, CreateButton,
    EmptyState, Filter, FilterToolbar, FlashGroup, FlexRow, FlexTable, Html, ListColumns, ListSpec,
    ListState, PageCounts, Pagination, RecordLink, Selection, StatusKind, Tab, TableEmpty, Tabs,
    ToolbarControl,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, LazyLock},
};

pub(super) const SIZES: [u64; 3] = [25, 50, 100];

static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        page_sizes: SIZES.to_vec(),
        filters: [
            (
                "tab".into(),
                Filter::one_of(&["", "requests", "batches", "advances"], ""),
            ),
            (
                "status".into(),
                Filter::one_of(
                    &[
                        "",
                        "submitted",
                        "posted",
                        "rejected",
                        "draft",
                        "exported",
                        "confirmed",
                        "cancelled",
                        "open",
                        "partially_allocated",
                        "unallocated",
                        "allocated",
                        "reversed",
                    ],
                    "",
                ),
            ),
        ]
        .into(),
        ..ListSpec::default()
    }
    .shared()
    .expect("payments list spec")
});

pub(super) struct Payments {
    pages: Pages,
    list: ListState,
    request_columns: ListColumns,
    batch_columns: ListColumns,
    requests: Vec<PaymentRequest>,
    /// Submitted requests this person prepared, while someone else must approve.
    waiting: HashSet<i64>,
    /// Submitted requests the ledger would let this person approve.
    approvable: HashSet<i64>,
    payments: HashMap<i64, Payment>,
    batch_links: BTreeMap<i64, PaymentBatchLink>,
    batches: Vec<PaymentBatchSummary>,
    accounts: Vec<Account>,
    units: Option<MinorUnits>,
    units_map: super::fx::UnitsMap,
    book_currency: String,
    total: u64,
    can_submit: bool,
    can_batch: bool,
    unavailable: bool,
    framed: bool,
    selection: Selection,
    /// Every request the status and search match, on any page.
    matching: Vec<PaymentRequestMatch>,
    batch_form: BatchForm,
    advances: AdvancesTab,
    open_new_batch_on_load: bool,
    open_new_advance_on_load: bool,
    redirect_message: Option<String>,
    flash: Option<(StatusKind, String)>,
    next_year: Option<bilibi_finance_ledger::NextYearNotice>,
}

impl Payments {
    pub(super) fn new(pages: Pages, query: &HashMap<String, String>, framed: bool) -> Result<Self> {
        let request_columns = [
            ("number", "Request"),
            ("payment_date", "Date"),
            ("party", "Supplier"),
            ("paid_from", "Paid from"),
            ("amount", "Amount"),
            ("status", "Status"),
            ("payment", "Payment"),
            ("batch", "Batch"),
        ]
        .into_iter()
        .map(|(id, label)| {
            let c = BuiltinColumn::new(id, label);
            if id == "amount" {
                c.right()
            } else {
                c
            }
        })
        .collect();
        let batch_columns = [
            ("number", "Batch"),
            ("payment_date", "Date"),
            ("paid_from", "Paid from"),
            ("format", "Format"),
            ("items", "Payments"),
            ("amount", "Total"),
            ("status", "Status"),
        ]
        .into_iter()
        .map(|(id, label)| {
            let c = BuiltinColumn::new(id, label);
            if matches!(id, "amount" | "items") {
                c.right()
            } else {
                c
            }
        })
        .collect();
        let mut state = Self {
            pages,
            list: ListState::parse(query, SPEC.clone()).map_err(|_| Error::Internal)?,
            request_columns: ListColumns::mount("payables-payments-table", request_columns)
                .map_err(|_| Error::Internal)?,
            batch_columns: ListColumns::mount("payables-payment-batches-table", batch_columns)
                .map_err(|_| Error::Internal)?,
            requests: Vec::new(),
            waiting: HashSet::new(),
            approvable: HashSet::new(),
            payments: HashMap::new(),
            batch_links: BTreeMap::new(),
            batches: Vec::new(),
            accounts: Vec::new(),
            units: None,
            units_map: super::fx::UnitsMap::new(),
            book_currency: String::new(),
            total: 0,
            can_submit: false,
            can_batch: false,
            unavailable: false,
            framed,
            selection: Selection {
                event: "select_requests".into(),
                noun: "payment requests".into(),
                ..Selection::default()
            },
            matching: Vec::new(),
            batch_form: BatchForm::default(),
            advances: AdvancesTab::new()?,
            open_new_batch_on_load: query.get("new_batch").is_some_and(|v| v == "1"),
            open_new_advance_on_load: query.get("new_advance").is_some_and(|v| v == "1"),
            redirect_message: None,
            flash: None,
            next_year: None,
        };
        state.normalize_tab_status();
        Ok(state)
    }

    fn batches_tab(&self) -> bool {
        self.list.filters.get("tab").map(String::as_str) == Some("batches")
    }

    fn advances_tab(&self) -> bool {
        self.list.filters.get("tab").map(String::as_str) == Some("advances")
    }

    fn normalize_tab_status(&mut self) {
        let status = self
            .list
            .filters
            .get("status")
            .map(String::as_str)
            .unwrap_or("");
        let valid = if self.batches_tab() {
            matches!(
                status,
                "" | "draft" | "exported" | "confirmed" | "cancelled"
            )
        } else if self.advances_tab() {
            matches!(
                status,
                "" | "open" | "partially_allocated" | "unallocated" | "allocated" | "reversed"
            )
        } else {
            matches!(status, "" | "submitted" | "posted" | "rejected")
        };
        if !valid {
            self.list.filters.insert("status".into(), String::new());
        }
    }

    pub(super) async fn open_requested(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        if self.open_new_batch_on_load {
            self.open_new_batch_on_load = false;
            self.batch_form.open_fresh(&self.pages, db, scope).await?;
        }
        if self.open_new_advance_on_load {
            self.open_new_advance_on_load = false;
            self.advances.open_new(&self.pages, db, scope).await?;
        }
        Ok(())
    }

    pub(super) async fn reload(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        self.normalize_tab_status();
        self.can_submit = self.pages.allowed(db, scope, SUBMIT_PAYMENTS).await?;
        self.can_batch = self.pages.allowed(db, scope, POST_PAYMENTS).await?;
        self.requests.clear();
        self.waiting.clear();
        self.approvable.clear();
        self.payments.clear();
        self.batch_links.clear();
        self.batches.clear();
        self.matching.clear();
        self.total = 0;
        let Some(company) = company(scope) else {
            self.unavailable = true;
            self.next_year = None;
            return Ok(());
        };
        self.unavailable = false;
        self.next_year =
            bilibi_finance_ledger::read_next_year_notice(&self.pages.contracts, db, scope, false)
                .await;
        let book = self.pages.book_currency(db, scope).await;
        self.units = book.as_ref().map(|b| b.minor_units);
        self.book_currency = book.as_ref().map(|b| b.code.clone()).unwrap_or_default();
        self.units_map = self.pages.units_map(db, scope, book.as_ref()).await;
        self.accounts = self
            .pages
            .ledger
            .list_accounts(db, scope, company)
            .await
            .unwrap_or_default();

        let status = params::blank_to_none(self.list.filters.get("status").map(String::as_str));
        if self.advances_tab() {
            self.advances
                .reload(&self.pages, db, scope, &mut self.list)
                .await?;
            return Ok(());
        }
        if self.batches_tab() {
            let mut input = json!({
                "company_id": company,
                "search": self.list.search.trim(),
                "page": self.list.page.max(1),
                "page_size": self.list.page_size,
            });
            if let Some(status) = status {
                input["status"] = json!(status);
            }
            let Ok(answer) = self
                .pages
                .contracts
                .read(db, scope, "finance.payables.payment_batch.page", &input)
                .await
            else {
                self.unavailable = true;
                return Ok(());
            };
            let result = &answer["result"];
            self.total = result["total"].as_i64().unwrap_or(0).max(0) as u64;
            self.list.page = result["page"].as_i64().unwrap_or(1).max(1) as u64;
            self.batches = serde_json::from_value(result["batches"].clone()).unwrap_or_default();
            self.batch_columns.load(&self.batches, |b| b.id.to_string());
            return Ok(());
        }

        let query = PaymentRequestPageQuery {
            status,
            search: self.list.search.trim().to_owned(),
            page: self.list.page.max(1) as i64,
            page_size: self.list.page_size as i64,
        };
        let page = self
            .pages
            .payables
            .page_payment_requests(db, scope, company, &query)
            .await;
        let Ok(page) = page else {
            self.unavailable = true;
            return Ok(());
        };
        if self.can_batch {
            let Ok(matching) = self
                .pages
                .payables
                .matching_payment_requests(db, scope, company, &query)
                .await
            else {
                self.unavailable = true;
                return Ok(());
            };
            self.matching = matching;
        }
        self.keep_matching_selection();
        self.total = page.total.max(0) as u64;
        self.list.page = page.page.max(1) as u64;
        self.requests = page.requests;
        for request in &self.requests {
            if request.status != "submitted" {
                continue;
            }
            match self
                .pages
                .payables
                .payment_awaits_someone_else(db, scope, company, request.id)
                .await
            {
                Ok(true) => {
                    self.waiting.insert(request.id);
                }
                Ok(false) => {
                    self.approvable.insert(request.id);
                }
                Err(_) => {}
            }
        }
        let request_ids: Vec<i64> = self.requests.iter().map(|r| r.id).collect();
        self.batch_links = self
            .pages
            .payables
            .batch_links_for_requests(db, scope, company, &request_ids)
            .await
            .unwrap_or_default();
        let paid: Vec<i64> = self
            .requests
            .iter()
            .filter_map(|r| r.decision.as_ref()?.payment_id)
            .collect();
        for id in paid {
            if let Ok(payment) = self
                .pages
                .payables
                .get_payment(db, scope, company, id)
                .await
            {
                self.payments.insert(payment.id, payment);
            }
        }
        self.request_columns
            .load(&self.requests, |r| r.id.to_string());
        Ok(())
    }

    /// Drops a tick, or an untick, of a request that no longer matches, so
    /// the count is of the rows a batch would be offered.
    fn keep_matching_selection(&mut self) {
        let ids: HashSet<String> = self.matching.iter().map(|m| m.id.to_string()).collect();
        self.selection.matching = ids.len() as u64;
        self.selection.selected.retain(|key| ids.contains(key));
        self.selection.excluded.retain(|key| ids.contains(key));
    }

    /// The selected requests: matching rows the person ticked, or did not
    /// untick after selecting all.
    fn selected_requests(&self) -> impl Iterator<Item = &PaymentRequestMatch> {
        self.matching.iter().filter(|m| {
            let key = m.id.to_string();
            if self.selection.all_matching {
                !self.selection.excluded.contains(&key)
            } else {
                self.selection.selected.contains(&key)
            }
        })
    }

    /// What the selected requests add up to, one figure for each currency.
    fn selected_total(&self) -> String {
        let mut totals: BTreeMap<&str, Money> = BTreeMap::new();
        for m in self.selected_requests() {
            let total = totals.entry(&m.currency_code).or_insert(Money::ZERO);
            *total = *total + m.amount;
        }
        totals
            .into_iter()
            .map(|(currency, total)| {
                let units = super::fx::minor_units_for(&self.units_map, self.units, currency);
                format!("{} {currency}", super::fx::display_amount(total, units))
            })
            .collect::<Vec<_>>()
            .join(" + ")
    }

    fn account_label(&self, id: i64) -> String {
        self.accounts.iter().find(|a| a.id == id).map_or_else(
            || "Account unavailable".into(),
            |a| format!("{} · {}", a.name, a.code),
        )
    }

    pub(super) fn body(&self) -> Result<String> {
        let batches_tab = self.batches_tab();
        let advances_tab = self.advances_tab();
        let actions = if batches_tab {
            if self.can_batch {
                render(CreateButton {
                    noun: "Payment batch",
                    event: "open_batch_form",
                    button_type: "button",
                    id: "payables-payment-batches-new",
                    ..CreateButton::default()
                })?
            } else {
                Html::EMPTY
            }
        } else if advances_tab {
            if self.can_batch {
                render(CreateButton {
                    noun: "Supplier advance",
                    event: "open_advance_form",
                    button_type: "button",
                    id: "payables-advances-new",
                    ..CreateButton::default()
                })?
            } else {
                Html::EMPTY
            }
        } else if self.can_submit {
            render(CreateButton {
                noun: "Payment",
                href: NEW_PAYMENT,
                id: "payables-payments-new",
                ..CreateButton::default()
            })?
        } else {
            Html::EMPTY
        };

        let mut content = Html::EMPTY;
        if let Some((kind, text)) = &self.flash {
            let mut flash = bilibi_ui::NO_FLASH;
            match kind {
                StatusKind::Success => flash.success = text,
                StatusKind::Info => flash.info = text,
                StatusKind::Warning => flash.warning = text,
                StatusKind::Error => flash.error = text,
            }
            content.push(&render(FlashGroup {
                id: "payables-payments-flash",
                flash,
            })?);
        }
        if let Some(notice) = &self.next_year {
            content.push(&notice.render("payables-payments-next-year", None)?);
        }
        let mut req_tab = Tab::patch(PAYMENTS, "Payment requests", !batches_tab && !advances_tab);
        req_tab.id = "payables-tab-requests";
        let mut bat_tab = Tab::patch(
            "/finance/payables/payments?tab=batches",
            "Payment batches",
            batches_tab,
        );
        bat_tab.id = "payables-tab-batches";
        let mut adv_tab = Tab::patch(
            "/finance/payables/payments?tab=advances",
            "Supplier advances",
            advances_tab,
        );
        adv_tab.id = "payables-tab-advances";
        content.push(&render(Tabs {
            id: "payables-payments-tabs",
            label: "Payment views",
            class: "mb-2",
            tabs: vec![req_tab, bat_tab, adv_tab],
        })?);

        if batches_tab {
            self.render_batches(&mut content)?;
        } else if advances_tab {
            let status = self
                .list
                .filters
                .get("status")
                .map(String::as_str)
                .unwrap_or("");
            self.advances.render(
                &mut content,
                self.can_batch,
                &self.list.search,
                status,
                self.list.page,
                self.list.page_size,
                self.framed,
            )?;
        } else {
            self.render_requests(&mut content)?;
        }

        let mut modal = self.batch_form.render_modal()?;
        modal.push(&self.advances.render_modal()?);
        View {
            title_actions: Html::EMPTY,
            actions,
            content,
            modal,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    fn render_requests(&self, content: &mut Html) -> Result<()> {
        let mut toolbar = FilterToolbar::new(
            "payables-payments-filters",
            vec![
                ToolbarControl::search(
                    "payables-payments-search",
                    "search",
                    "Search payments",
                    &self.list.search,
                    "Search by supplier, reference or number…",
                ),
                ToolbarControl::select(
                    "payables-payments-status",
                    "status",
                    "Filter by status",
                    &self.list.filters["status"],
                    [
                        ("All statuses", ""),
                        ("Waiting for approval", "submitted"),
                        ("Paid", "posted"),
                        ("Rejected", "rejected"),
                    ]
                    .map(|(l, v)| Choice::new(l, v))
                    .to_vec(),
                ),
            ],
        );
        toolbar.event = "filter";
        content.push(&render(toolbar)?);

        if self.unavailable {
            let mut empty = EmptyState::missing(
                "Payments unavailable",
                "This company's payments cannot be read with your current access.",
            );
            empty.id = "payables-payments-unavailable".into();
            content.push(&render(empty)?);
            return Ok(());
        }

        let mut rows = Vec::with_capacity(self.requests.len());
        for r in &self.requests {
            let account = self.account_label(r.paid_from_account_id);
            let req_units =
                super::fx::minor_units_for(&self.units_map, self.units, &r.currency_code);
            let amount = super::fx::format_amount_pair(
                r.amount,
                req_units,
                &r.currency_code,
                r.functional_amount,
                self.units,
                &r.book_currency_code,
                true,
            );
            let payment = r
                .decision
                .as_ref()
                .and_then(|d| d.payment_id)
                .and_then(|id| self.payments.get(&id));
            let batch_slot = match self.batch_links.get(&r.id) {
                Some(link) => render(RecordLink {
                    workspace: self.framed,
                    kind: "finance/payables_payment_batches",
                    record_id: &link.batch_id.to_string(),
                    href: &format!("/finance/payables/payment-batches/{}", link.batch_id),
                    class: "font-medium whitespace-nowrap text-action hover:underline",
                    body: Html::text(&format!("#{}", link.batch_number)),
                })?,
                None if r.already_paid => Html::text("Already paid"),
                None => Html::text("—"),
            };
            let mut status = f::request_status(&r.status)?;
            if self.waiting.contains(&r.id) {
                status.push(&Html::text(" · Waiting for someone else"));
            }
            if r.needs_paid_review {
                status.push(&Html::text(" · Needs bank check"));
            } else if r.bank_review_resolved {
                status.push(&Html::text(" · Reconciled"));
            }
            let mut row = FlexRow::new(r.id.to_string());
            row.dom_id = Some(format!("payables-payment-request-{}", r.id));
            row.label = Some(format!("Request #{} to {}", r.request_number, r.party_name));
            row = row
                .slot(
                    "number",
                    render(RecordLink {
                        workspace: self.framed,
                        kind: "finance/payables_payments",
                        record_id: &r.id.to_string(),
                        href: &format!("{PAYMENTS}/{}", r.id),
                        class: "font-medium whitespace-nowrap text-ink-strong hover:underline",
                        body: Html::text(&format!("#{}", r.request_number)),
                    })?,
                )
                .cell("payment_date", Cell::text(dates::display(r.payment_date)))
                .cell("party", Cell::text(&r.party_name))
                .slot("paid_from", AccountName::label(&account)?)
                .slot("amount", render(Tabular { text: amount })?)
                .slot("status", status)
                .slot(
                    "payment",
                    match payment {
                        Some(p) if p.reversed_by_payment_id.is_some() => f::badge(
                            &format!("#{} · reversed", p.payment_number),
                            BadgeKind::Warning,
                            false,
                        )?,
                        Some(p) => Html::text(&format!("#{}", p.payment_number)),
                        None => Html::text("—"),
                    },
                )
                .slot("batch", batch_slot);
            if r.status == "submitted" && self.can_batch && self.approvable.contains(&r.id) {
                // The payment page still approves. The row only opens it.
                row.actions = RecordActions::row(
                    &format!("payables-payment-{}-actions", r.id),
                    &format!("Request #{} to {}", r.request_number, r.party_name),
                    vec![RecordAction::next(
                        "Approve and pay",
                        format!("{PAYMENTS}/{}", r.id),
                    )],
                )?;
            }
            rows.push(row);
        }

        let show_actions = rows.iter().any(|row| !row.actions.is_empty());
        let mut table = FlexTable::new(
            "payables-payments-table",
            self.request_columns.flex_columns(),
            rows,
        )
        .phone_columns(&["party", "number", "amount", "status"]);
        table.event = "payments_grid";
        table.actions = show_actions;
        table.caption = "Payments";
        table.framed = false;
        table.zoom = self.request_columns.zoom;
        table.suggestions = self.request_columns.flex_suggestions();
        if self.can_batch {
            let mut sel = self.selection.clone();
            sel.actions = render(SelectedTotal {
                total: self.selected_total(),
            })?;
            sel.actions.push(&render(Button {
                id: "payables-payments-batch-selected",
                button_type: "button",
                event: "batch_selected",
                variant: ButtonVariant::Primary,
                body: Html::text("New payment batch"),
                ..Button::default()
            })?);
            table.selection = Some(sel);
        }
        let filtered = !self.list.search.is_empty() || !self.list.filters["status"].is_empty();
        let mut empty = if filtered {
            EmptyState::missing(
                "No payments match",
                "Change the filters to see more payments.",
            )
        } else {
            EmptyState::missing("No payments yet", "Pay a supplier's posted bills.")
        };
        if !filtered && self.can_submit {
            empty.action = render(CreateButton {
                noun: "Payment",
                href: NEW_PAYMENT,
                id: "payables-payments-empty-new",
                ..CreateButton::default()
            })?;
        }
        table.empty = Some(TableEmpty::Content(render(empty)?));
        let mut pager = Pagination::new(
            "payables-payments-pagination",
            PageCounts::new(self.list.page, self.list.page_size, self.total),
            &SIZES,
        );
        pager.filters_event = "filter";
        content.push(&render(table.pagination(pager))?);
        Ok(())
    }

    async fn handle_event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<(bool, Option<String>)> {
        let event = v["type"].as_str().ok_or(Error::Invalid)?;
        match event {
            "filter" => {
                let current_tab = self.list.filters.get("tab").cloned().unwrap_or_default();
                self.list.apply_filters(
                    &params::form_values_checked(v, "filters", params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                if !current_tab.is_empty() {
                    self.list.filters.insert("tab".into(), current_tab);
                }
                self.selection.clear();
                Ok((true, None))
            }
            "page" => {
                self.list.put_page(v["page"].as_str());
                Ok((true, None))
            }
            "payments_grid" => {
                self.request_columns.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                Ok((false, None))
            }
            "batches_grid" => {
                self.batch_columns.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                Ok((false, None))
            }
            "clear-flash" => {
                if self
                    .flash
                    .as_ref()
                    .is_some_and(|(kind, _)| v["key"].as_str() == Some(kind.name()))
                {
                    self.flash = None;
                }
                Ok((false, None))
            }
            bilibi_finance_ledger::OPEN_NEXT_YEAR_EVENT => {
                let outcome = bilibi_finance_ledger::open_next_year(
                    &self.pages.contracts,
                    db,
                    scope,
                    credential,
                    super::PAGES,
                    v,
                )
                .await?;
                self.flash = Some(outcome);
                Ok((true, None))
            }
            "select_requests" => {
                let page_keys: Vec<String> =
                    self.requests.iter().map(|r| r.id.to_string()).collect();
                let op = v["op"].as_str().unwrap_or("");
                self.selection.apply(op, v["key"].as_str(), &page_keys);
                // "Every match" is of the rows that match now, not at the
                // last read.
                Ok((op == "all", None))
            }
            "open_batch_form" => {
                self.batch_form.open_fresh(&self.pages, db, scope).await?;
                Ok((false, None))
            }
            "batch_selected" => {
                let ids: Vec<i64> = self.selected_requests().map(|m| m.id).collect();
                self.batch_form
                    .open_for_requests(&self.pages, db, scope, &ids)
                    .await?;
                Ok((false, None))
            }
            "mark_candidate_already_paid" | "undo_candidate_already_paid" => {
                match self
                    .batch_form
                    .event(&self.pages, db, scope, credential, event, v)
                    .await?
                {
                    Outcome::Stay => Ok((true, None)),
                    Outcome::Created(id) => {
                        self.selection.clear();
                        self.redirect_message = Some("Payment batch created.".to_owned());
                        Ok((
                            true,
                            Some(format!("/finance/payables/payment-batches/{id}")),
                        ))
                    }
                }
            }
            "close_batch_form"
            | "batch_form_edit"
            | "batch_pick_all"
            | "batch_pick_none"
            | "create_payment_batch" => {
                match self
                    .batch_form
                    .event(&self.pages, db, scope, credential, event, v)
                    .await?
                {
                    Outcome::Stay => Ok((false, None)),
                    Outcome::Created(id) => {
                        self.selection.clear();
                        self.redirect_message = Some("Payment batch created.".to_owned());
                        Ok((
                            true,
                            Some(format!("/finance/payables/payment-batches/{id}")),
                        ))
                    }
                }
            }
            "open_advance_form"
            | "close_advance_form"
            | "advance_form_edit"
            | "save_advance"
            | "advances_grid"
            | "advances_summary_grid" => {
                match self
                    .advances
                    .event(&self.pages, db, scope, credential, event, v)
                    .await?
                {
                    AdvanceOutcome::Stay => Ok((false, None)),
                    AdvanceOutcome::Created(id) => {
                        self.redirect_message = Some("Supplier advance recorded.".to_owned());
                        Ok((true, Some(format!("{ADVANCES}/{id}"))))
                    }
                }
            }
            _ => Err(Error::Invalid),
        }
    }
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% call ui::page(id="payables-payments") %}{% call ui::header(subtitle="Supplier payment requests and bank payment batch runs.", title_actions=title_actions, actions=actions) %}Payments{% endcall %}{{ content|safe }}{{ modal|safe }}{% endcall %}"#,
    ext = "html"
)]
struct View {
    title_actions: Html,
    actions: Html,
    content: Html,
    modal: Html,
}

#[derive(Template)]
#[template(
    source = r#"<span class="whitespace-nowrap tabular-nums">{{ text }}</span>"#,
    ext = "html"
)]
struct Tabular {
    text: String,
}

#[derive(Template)]
#[template(
    source = r#"<span id="payables-payments-selected-total" class="mr-2 font-semibold tabular-nums">Total {{ total }}</span>"#,
    ext = "html"
)]
struct SelectedTotal {
    total: String,
}

impl LiveState<Scope, Error> for Payments {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut redirect = None;
            let reload = match r.input {
                LiveInput::Refresh => true,
                LiveInput::Params(values) => {
                    self.open_new_batch_on_load = values.get("new_batch").is_some_and(|v| v == "1");
                    self.open_new_advance_on_load =
                        values.get("new_advance").is_some_and(|v| v == "1");
                    self.list =
                        ListState::parse(values, SPEC.clone()).map_err(|_| Error::Internal)?;
                    self.normalize_tab_status();
                    self.selection.clear();
                    true
                }
                LiveInput::Event(v) => {
                    self.redirect_message = None;
                    let is_open_year =
                        v["type"].as_str() == Some(bilibi_finance_ledger::OPEN_NEXT_YEAR_EVENT);
                    let (rel, redir) = self.handle_event(r.db, r.scope, r.credential, v).await?;
                    redirect = redir;
                    if is_open_year {
                        self.reload(r.db, r.scope).await?;
                        return Ok(LiveBody {
                            html: self.body()?,
                            query: self.list.to_params(),
                            notice: self.flash.clone(),
                            ..LiveBody::default()
                        });
                    }
                    rel
                }
            };
            if reload {
                self.reload(r.db, r.scope).await?;
            }
            self.open_requested(r.db, r.scope).await?;
            let flash = redirect.as_ref().map(|_| {
                (
                    StatusKind::Success,
                    self.redirect_message
                        .take()
                        .unwrap_or_else(|| "Saved.".to_owned()),
                )
            });
            Ok(LiveBody {
                html: self.body()?,
                query: self.list.to_params(),
                redirect,
                flash,
                ..LiveBody::default()
            })
        })
    }
}
