//! Supplier prepayment advances tab on `/finance/payables/payments?tab=advances`:
//! open-advance summary by supplier and currency, advances list, and the
//! Record supplier advance dialog backed by `finance.payables.prepayment.*`.
mod form;

use super::{company, format as f, fx, render, Pages, ADVANCES};
use crate::{OpenPrepaymentSummary, Prepayment, Vendor};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{
    dates, Account, AccountName, ListPage, MinorUnits, RecordAction, RecordActions,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, BadgeKind, BuiltinColumn, Card, Cell, Choice, CreateButton, EmptyState, FilterToolbar,
    FlexRow, FlexTable, Html, ListColumns, ListState, PageCounts, Pagination, RecordLink,
    SectionHeading, TableEmpty, ToolbarControl,
};
use form::AdvanceDraft;
use serde_json::{json, Value};

/// The same choices on a bill and on the payment form. Fetch once for
/// the selected supplier, including partial advances, never once per bill.
#[derive(Default)]
pub(super) struct Available {
    choices: Vec<Prepayment>,
    can_apply: bool,
}

impl Available {
    pub(super) async fn load(
        pages: &Pages,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        vendor: i64,
        currency: Option<&str>,
    ) -> Result<Self> {
        let mut input = json!({"company_id":company(scope).ok_or(Error::Unauthorized)?,
            "vendor_id":vendor,"status":"unallocated","page_size":100});
        if let Some(currency) = currency {
            input["currency_code"] = json!(currency);
        }
        let mut choices = Vec::new();
        for page in 1.. {
            input["page"] = json!(page);
            let mut answer = pages
                .contracts
                .read(db, scope, "finance.payables.prepayment.list", &input)
                .await
                .map_err(|_| Error::Invalid)?;
            let found: ListPage<Prepayment> =
                serde_json::from_value(answer["result"].take()).map_err(|_| Error::Internal)?;
            choices.extend(found.records);
            if page * found.page_size >= found.total {
                break;
            }
        }
        Ok(Self {
            choices,
            can_apply: pages.allowed(db, scope, crate::POST_PAYMENTS).await?,
        })
    }

    pub(super) fn for_bill(&self, bill: i64, currency: &str) -> Result<Html> {
        let mut body = Html::EMPTY;
        for p in self
            .choices
            .iter()
            .filter(|p| p.currency_code == currency && p.remaining_amount.is_positive())
        {
            let units = MinorUnits::new(i64::from(p.currency_minor_units));
            let mut parts = vec![Html::text(&format!(
                "Advance #{} has {} {} left.",
                p.prepayment_number,
                p.remaining_amount.display(units),
                currency
            ))];
            if self.can_apply {
                parts.push(render(bilibi_ui::ActionLink {
                    href: &format!("{ADVANCES}/{}?do=allocate&bill={bill}", p.id),
                    body: Html::text("Use it on this bill"),
                    ..Default::default()
                })?);
            }
            body.push(&render(bilibi_ui::Cluster { parts })?);
        }
        Ok(body)
    }
}

pub(super) enum AdvanceOutcome {
    Stay,
    Created(i64),
}

pub(super) struct AdvancesTab {
    summary: Option<OpenPrepaymentSummary>,
    /// The page of advances the address asks for, and how many match.
    prepayments: Vec<Prepayment>,
    total: u64,
    vendors: Vec<Vendor>,
    accounts: Vec<Account>,
    bank_linked: Vec<i64>,
    book: Option<fx::BookCurrency>,
    currencies: Vec<fx::CurrencyOption>,
    units_map: fx::UnitsMap,
    payable_account_id: Option<i64>,
    default_advance_account_id: Option<i64>,
    summary_columns: ListColumns,
    columns: ListColumns,
    draft: Option<AdvanceDraft>,
    unavailable: bool,
}

impl AdvancesTab {
    pub(super) fn new() -> Result<Self> {
        let mount = |id: &str, cols: &[(&str, &str)], right: &[&str]| {
            ListColumns::mount(
                id,
                cols.iter()
                    .map(|(cid, label)| {
                        let c = BuiltinColumn::new(cid, label);
                        if right.contains(cid) {
                            c.right()
                        } else {
                            c
                        }
                    })
                    .collect(),
            )
            .map_err(|_| Error::Internal)
        };
        Ok(Self {
            summary: None,
            prepayments: Vec::new(),
            total: 0,
            vendors: Vec::new(),
            accounts: Vec::new(),
            bank_linked: Vec::new(),
            book: None,
            currencies: Vec::new(),
            units_map: fx::UnitsMap::new(),
            payable_account_id: None,
            default_advance_account_id: None,
            summary_columns: mount(
                "payables-open-advances-summary-table",
                &[
                    ("party", "Supplier"),
                    ("currency", "Currency"),
                    ("open_count", "Open advances"),
                    ("remaining", "Remaining"),
                    ("functional", "Book equivalent"),
                ],
                &["open_count", "remaining", "functional"],
            )?,
            columns: mount(
                "payables-advances-table",
                &[
                    ("number", "Advance"),
                    ("payment_date", "Date"),
                    ("party", "Supplier"),
                    ("paid_from", "Paid from"),
                    ("amount", "Amount"),
                    ("remaining", "Remaining"),
                    ("status", "Status"),
                ],
                &["amount", "remaining"],
            )?,
            draft: None,
            unavailable: false,
        })
    }

    async fn load_form_context(
        &mut self,
        pages: &Pages,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
    ) {
        self.book = pages.book_currency(db, scope).await;
        self.currencies = pages.currency_options(db, scope, self.book.as_ref()).await;
        self.units_map = pages.units_map(db, scope, self.book.as_ref()).await;
        self.accounts = pages
            .ledger
            .list_accounts(db, scope, company)
            .await
            .unwrap_or_default();
        self.bank_linked = pages
            .ledger
            .bank_linked_account_ids(db, scope, company)
            .await
            .unwrap_or_default();
        self.vendors.clear();
        let mut vendor_input =
            json!({ "company_id": company, "page_size": 100, "contacts": false });
        loop {
            let Ok(answer) = pages
                .contracts
                .read(db, scope, "finance.payables.vendor.list", &vendor_input)
                .await
            else {
                break;
            };
            let page: Vec<Vendor> =
                serde_json::from_value(answer["result"]["records"].clone()).unwrap_or_default();
            self.vendors.extend(page);
            if answer["result"]["next_after_id"].is_null() {
                break;
            }
            vendor_input["after_id"] = answer["result"]["next_after_id"].clone();
        }
        let settings = pages.payables.get_settings(db, scope, company).await.ok();
        self.payable_account_id = settings.as_ref().map(|s| s.payable_account_id);
        self.default_advance_account_id = settings.and_then(|s| s.supplier_advance_account_id);
    }

    pub(super) async fn reload(
        &mut self,
        pages: &Pages,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        list: &mut ListState,
    ) -> Result<()> {
        self.summary = None;
        self.prepayments.clear();
        self.total = 0;
        self.unavailable = false;
        let Some(company) = company(scope) else {
            self.unavailable = true;
            return Ok(());
        };
        self.load_form_context(pages, db, scope, company).await;

        if let Ok(answer) = pages
            .contracts
            .read(
                db,
                scope,
                "finance.payables.prepayment.open_summary",
                &json!({ "company_id": company }),
            )
            .await
        {
            if let Ok(summary) =
                serde_json::from_value::<OpenPrepaymentSummary>(answer["result"].clone())
            {
                self.summary_columns.load(&summary.parties, |p| {
                    format!("{}-{}", p.vendor_id, p.currency_code)
                });
                self.summary = Some(summary);
            }
        }

        let mut input = json!({
            "company_id": company,
            "search": list.search.trim(),
            "page": list.page.max(1),
            "page_size": list.page_size,
        });
        if let Some(status) = list.filters.get("status").filter(|s| !s.is_empty()) {
            input["status"] = json!(status);
        }
        let Ok(answer) = pages
            .contracts
            .read(db, scope, "finance.payables.prepayment.list", &input)
            .await
        else {
            self.unavailable = true;
            return Ok(());
        };
        let found: ListPage<Prepayment> =
            serde_json::from_value(answer["result"].clone()).map_err(|_| Error::Internal)?;
        self.total = found.total.max(0) as u64;
        list.page = found.page.max(1) as u64;
        self.prepayments = found.records;
        self.columns.load(&self.prepayments, |p| p.id.to_string());
        Ok(())
    }

    fn book_units(&self) -> Option<MinorUnits> {
        self.book.as_ref().map(|b| b.minor_units)
    }

    fn book_currency(&self) -> &str {
        self.book.as_ref().map_or("", |b| b.code.as_str())
    }

    fn account_label(&self, id: i64) -> String {
        self.accounts.iter().find(|a| a.id == id).map_or_else(
            || "Account unavailable".into(),
            |a| format!("{} · {}", a.name, a.code),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render(
        &self,
        content: &mut Html,
        can_post: bool,
        search: &str,
        status: &str,
        page: u64,
        page_size: u64,
        framed: bool,
    ) -> Result<()> {
        if let Some(summary) = &self.summary {
            if !summary.parties.is_empty() {
                self.render_summary(content, summary)?;
            }
        }
        let mut toolbar = FilterToolbar::new(
            "payables-advances-filters",
            vec![
                ToolbarControl::search(
                    "payables-advances-search",
                    "search",
                    "Search supplier advances",
                    search,
                    "Search by number, supplier or reference…",
                ),
                ToolbarControl::select(
                    "payables-advances-status",
                    "status",
                    "Filter by status",
                    status,
                    [
                        ("All statuses", ""),
                        ("Unallocated (open)", "unallocated"),
                        ("Open", "open"),
                        ("Partially allocated", "partially_allocated"),
                        ("Allocated", "allocated"),
                        ("Reversed", "reversed"),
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
                "Supplier advances unavailable",
                "This company's supplier advances cannot be read with your current access.",
            );
            empty.id = "payables-advances-unavailable".into();
            content.push(&render(empty)?);
            return Ok(());
        }

        let mut rows = Vec::with_capacity(self.prepayments.len());
        for p in &self.prepayments {
            let txn_units =
                fx::minor_units_for(&self.units_map, self.book_units(), &p.currency_code);
            let amount = fx::format_amount_pair(
                p.amount,
                txn_units,
                &p.currency_code,
                p.functional_amount,
                self.book_units(),
                &p.book_currency_code,
                true,
            );
            let remaining = fx::format_amount_pair(
                p.remaining_amount,
                txn_units,
                &p.currency_code,
                p.functional_remaining_amount,
                self.book_units(),
                &p.book_currency_code,
                true,
            );
            let href = format!("{ADVANCES}/{}", p.id);
            let mut row_actions = Vec::new();
            if can_post && p.reversal.is_none() && p.remaining_amount.is_positive() {
                row_actions.push(RecordAction::next(
                    "Allocate",
                    format!("{href}?do=allocate"),
                ));
            }
            if can_post && p.reversal.is_none() && p.remaining_amount == p.amount {
                row_actions.push(RecordAction::local(
                    "arrow-uturn-left",
                    "Reverse advance",
                    format!("{href}?do=reverse"),
                ));
            }
            let subject = format!("Advance #{} to {}", p.prepayment_number, p.party_name);
            let mut row = FlexRow::new(p.id.to_string());
            row.dom_id = Some(format!("payables-advance-{}", p.id));
            row.label = Some(subject.clone());
            row.actions = RecordActions::row(
                &format!("payables-advance-row-actions-{}", p.id),
                &subject,
                row_actions,
            )
            .map_err(|_| Error::Internal)?;
            row = row
                .slot(
                    "number",
                    render(RecordLink {
                        workspace: framed,
                        kind: "finance/payables_prepayments",
                        record_id: &p.id.to_string(),
                        href: &href,
                        class: "font-medium whitespace-nowrap text-ink-strong hover:underline",
                        body: Html::text(&format!("#{}", p.prepayment_number)),
                    })?,
                )
                .cell(
                    "payment_date",
                    Cell::text(dates::display_text(&p.payment_date)),
                )
                .cell("party", Cell::text(&p.party_name))
                .slot(
                    "paid_from",
                    AccountName::label(&self.account_label(p.paid_from_account_id))?,
                )
                .slot("amount", render(Tabular { text: amount })?)
                .slot("remaining", render(Tabular { text: remaining })?)
                .slot("status", advance_status(&p.status)?);
            rows.push(row);
        }

        let mut table =
            FlexTable::new("payables-advances-table", self.columns.flex_columns(), rows)
                .phone_columns(&["party", "number", "remaining", "status"]);
        table.event = "advances_grid";
        table.caption = "Supplier advances";
        table.actions = can_post;
        table.framed = false;
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();

        let filtered = !search.is_empty() || !status.is_empty();
        let mut empty = if filtered {
            EmptyState::missing(
                "No supplier advances match",
                "Change the filters to see more supplier advances.",
            )
        } else {
            EmptyState::missing("No supplier advances yet", "")
        };
        if !filtered && can_post {
            empty.action = render(CreateButton {
                noun: "Supplier advance",
                event: "open_advance_form",
                button_type: "button",
                id: "payables-advances-empty-new",
                ..CreateButton::default()
            })?;
        }
        table.empty = Some(TableEmpty::Content(render(empty)?));
        let mut pager = Pagination::new(
            "payables-advances-pagination",
            PageCounts::new(page, page_size, self.total),
            &super::payments::SIZES,
        );
        pager.filters_event = "filter";
        content.push(&render(table.pagination(pager))?);
        Ok(())
    }

    fn render_summary(&self, content: &mut Html, summary: &OpenPrepaymentSummary) -> Result<()> {
        let mut rows = Vec::with_capacity(summary.parties.len());
        for p in &summary.parties {
            let txn_units =
                fx::minor_units_for(&self.units_map, self.book_units(), &p.currency_code);
            let mut row = FlexRow::new(format!("{}-{}", p.vendor_id, p.currency_code));
            row.dom_id = Some(format!(
                "payables-open-advance-summary-{}-{}",
                p.vendor_id, p.currency_code
            ));
            row = row
                .cell("party", Cell::text(&p.party_name))
                .cell("currency", Cell::text(&p.currency_code))
                .slot(
                    "open_count",
                    render(Tabular {
                        text: p.open_count.to_string(),
                    })?,
                )
                .slot(
                    "remaining",
                    render(Tabular {
                        text: format!(
                            "{} {}",
                            fx::display_amount(p.remaining_amount, txn_units),
                            p.currency_code
                        ),
                    })?,
                )
                .slot(
                    "functional",
                    render(Tabular {
                        text: format!(
                            "{} {}",
                            fx::display_amount(p.functional_remaining_amount, self.book_units()),
                            summary.book_currency_code
                        ),
                    })?,
                );
            rows.push(row);
        }
        let mut table = FlexTable::new(
            "payables-open-advances-summary-table",
            self.summary_columns.flex_columns(),
            rows,
        )
        .phone_columns(&["party", "remaining"]);
        table.event = "advances_summary_grid";
        table.caption = "Open supplier advances by supplier and currency";
        table.framed = false;
        table.zoom = self.summary_columns.zoom;
        table.suggestions = self.summary_columns.flex_suggestions();

        let open_total: i64 = summary.parties.iter().map(|p| p.open_count).sum();
        let total_text = format!(
            "Total open: {} {} ({open_total} open)",
            fx::display_amount(summary.total_functional_remaining, self.book_units()),
            summary.book_currency_code,
        );
        let mut section = render(SectionHeading {
            id: "payables-open-advances-heading",
            title: "Open supplier advances",
            description: &total_text,
            class: "mb-2",
            ..SectionHeading::default()
        })?;
        section.push(&render(Card {
            id: "payables-open-advances-card",
            role: "region",
            labelledby: "payables-open-advances-heading",
            inner_class: "p-0",
            class: "mb-4",
            body: render(table)?,
            ..Card::default()
        })?);
        content.push(&section);
        Ok(())
    }

    pub(super) async fn event(
        &mut self,
        pages: &Pages,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        v: &Value,
    ) -> Result<AdvanceOutcome> {
        match event {
            "open_advance_form" => {
                self.open_new(pages, db, scope).await?;
                Ok(AdvanceOutcome::Stay)
            }
            "close_advance_form" => {
                self.draft = None;
                Ok(AdvanceOutcome::Stay)
            }
            "advances_grid" => {
                self.columns.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                Ok(AdvanceOutcome::Stay)
            }
            "advances_summary_grid" => {
                self.summary_columns.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                Ok(AdvanceOutcome::Stay)
            }
            "advance_form_edit" => self.handle_form_edit(pages, db, scope, v).await,
            "save_advance" => {
                self.handle_save_advance(pages, db, scope, credential, v)
                    .await
            }
            _ => Err(Error::Invalid),
        }
    }
}

pub(super) fn advance_status(status: &str) -> Result<Html> {
    let (label, kind) = match status {
        "open" => ("Open", BadgeKind::Success),
        "partially_allocated" => ("Partially allocated", BadgeKind::Warning),
        "allocated" => ("Allocated", BadgeKind::Neutral),
        "reversed" => ("Reversed", BadgeKind::Danger),
        other => (other, BadgeKind::Neutral),
    };
    f::badge(label, kind, true)
}

#[derive(Template)]
#[template(
    source = r#"<span class="whitespace-nowrap tabular-nums">{{ text }}</span>"#,
    ext = "html"
)]
struct Tabular {
    text: String,
}
