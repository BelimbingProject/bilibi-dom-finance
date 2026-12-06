//! Supplier prepayment advances tab on `/finance/payables/payments?tab=advances`:
//! open-advance summary by supplier and currency, advances list, and the
//! Record supplier advance dialog backed by `finance.payables.prepayment.*`.
use super::{company, format as f, fx, record_id, render, Pages, Written, ADVANCES};
use crate::{OpenPrepaymentSummary, Prepayment, Vendor};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{
    dates, Account, AccountName, AccountType, MinorUnits, RecordAction, RecordActions,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    error_sentence, params, Alert, Attrs, BadgeKind, BuiltinColumn, Button, ButtonVariant, Card,
    Cell, Choice, Combobox, CreateButton, EmptyState, ErrorSummary, Field, FilterToolbar, FlexRow,
    FlexTable, Form, Html, InputKind, ListColumns, Modal, ModalWidth, PageCounts, Pagination,
    RecordLink, SectionHeading, StatusKind, TableEmpty, ToolbarControl,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const READ_LIMIT: usize = 2000;

pub(super) enum AdvanceOutcome {
    Stay,
    Created(i64),
}

#[derive(Default)]
struct AdvanceDraft {
    vendor_id: String,
    payment_date: String,
    currency_code: String,
    exchange_rate: String,
    rate_hint: Option<String>,
    amount: String,
    paid_from_account_id: String,
    prepayment_account_id: String,
    reference: String,
    description: String,
    errors: BTreeMap<String, Vec<String>>,
    notice: Option<String>,
}

pub(super) struct AdvancesTab {
    summary: Option<OpenPrepaymentSummary>,
    prepayments: Vec<Prepayment>,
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
    cut: bool,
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
                    ("actions", ""),
                ],
                &["amount", "remaining"],
            )?,
            cut: false,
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
        let mut vendor_input = json!({ "company_id": company, "page_size": 100 });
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
            if answer["result"]["next_after_id"].is_null() || self.vendors.len() >= READ_LIMIT {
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
        search: &str,
        status: Option<&str>,
    ) -> Result<()> {
        self.summary = None;
        self.prepayments.clear();
        self.cut = false;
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

        let mut records: Vec<Prepayment> = Vec::new();
        let mut after_id: Option<i64> = None;
        loop {
            let mut list_input = json!({
                "company_id": company,
                "page_size": 100,
            });
            if let Some(st) = status {
                list_input["status"] = json!(st);
            }
            if let Some(after) = after_id {
                list_input["after_id"] = json!(after);
            }
            let Ok(answer) = pages
                .contracts
                .read(db, scope, "finance.payables.prepayment.list", &list_input)
                .await
            else {
                self.unavailable = true;
                return Ok(());
            };
            let page: Vec<Prepayment> =
                serde_json::from_value(answer["result"]["records"].clone()).unwrap_or_default();
            records.extend(page);
            match answer["result"]["next_after_id"].as_i64() {
                None => break,
                Some(_) if records.len() >= READ_LIMIT => {
                    self.cut = true;
                    break;
                }
                Some(next) => after_id = Some(next),
            }
        }
        let needle = search.trim().to_ascii_lowercase();
        if !needle.is_empty() {
            records.retain(|p| {
                p.party_name.to_ascii_lowercase().contains(&needle)
                    || p.currency_code.to_ascii_lowercase().contains(&needle)
                    || format!("#{}", p.prepayment_number).contains(&needle)
                    || p.reference
                        .as_deref()
                        .is_some_and(|r| r.to_ascii_lowercase().contains(&needle))
                    || p.description
                        .as_deref()
                        .is_some_and(|d| d.to_ascii_lowercase().contains(&needle))
            });
        }
        self.columns.load(&records, |p| p.id.to_string());
        self.prepayments = records;
        Ok(())
    }

    pub(super) fn total(&self) -> u64 {
        self.prepayments.len() as u64
    }

    pub(super) fn load_page_columns(&mut self, page: u64, page_size: u64) {
        let total = self.total();
        let size = page_size.max(1);
        let page = page.clamp(1, total.div_ceil(size).max(1));
        let offset = ((page - 1) * size) as usize;
        let end = (offset + size as usize).min(self.prepayments.len());
        self.columns
            .load(&self.prepayments[offset..end], |p| p.id.to_string());
    }

    pub(super) async fn open_new(
        &mut self,
        pages: &Pages,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        if let Some(company) = company(scope) {
            if self.accounts.is_empty() {
                self.load_form_context(pages, db, scope, company).await;
            }
        }
        let today = pages.today(db, scope).await?.to_string();
        let book_code = self
            .book
            .as_ref()
            .map(|b| b.code.clone())
            .unwrap_or_default();
        let mut paid_from_account_id = String::new();
        if let Some(company) = company(scope) {
            if let Ok(Some(last)) = pages.payables.last_paid_from(db, scope, company).await {
                if self.is_eligible_paid_from(last) {
                    paid_from_account_id = last.to_string();
                }
            }
        }
        self.draft = Some(AdvanceDraft {
            payment_date: today,
            currency_code: book_code,
            paid_from_account_id,
            prepayment_account_id: self
                .default_advance_account_id
                .map(|id| id.to_string())
                .unwrap_or_default(),
            ..AdvanceDraft::default()
        });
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

    fn is_eligible_paid_from(&self, id: i64) -> bool {
        self.accounts.iter().any(|a| {
            a.id == id
                && a.postable()
                && matches!(a.account_type, AccountType::Asset | AccountType::Liability)
                && Some(a.id) != self.payable_account_id
        })
    }

    fn paid_from_choices(&self) -> Vec<Choice> {
        let eligible: Vec<Account> = self
            .accounts
            .iter()
            .filter(|a| self.is_eligible_paid_from(a.id))
            .cloned()
            .collect();
        bilibi_finance_ledger::money_first(eligible, &self.bank_linked)
            .into_iter()
            .map(|a| Choice::new(&a.name, a.id.to_string()).detail(&a.code))
            .collect()
    }

    fn account_choices(&self, types: &[AccountType]) -> Vec<Choice> {
        self.accounts
            .iter()
            .filter(|a| a.postable() && (types.is_empty() || types.contains(&a.account_type)))
            .map(|a| Choice::new(&a.name, a.id.to_string()).detail(&a.code))
            .collect()
    }

    fn vendor_choices(&self) -> Vec<Choice> {
        self.vendors
            .iter()
            .filter(|v| v.active && v.party.active())
            .map(|v| {
                let c = Choice::new(&v.party.name, v.id.to_string());
                if v.code.is_empty() {
                    c
                } else {
                    c.detail(&v.code)
                }
            })
            .collect()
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
                    "Search by supplier, currency, reference or number…",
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

        let total = self.total();
        let size = page_size.max(1);
        let page = page.clamp(1, total.div_ceil(size).max(1));
        let offset = ((page - 1) * size) as usize;
        let page_rows: Vec<&Prepayment> = self
            .prepayments
            .iter()
            .skip(offset)
            .take(size as usize)
            .collect();
        let mut rows = Vec::with_capacity(page_rows.len());
        for p in page_rows {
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
                .slot("status", advance_status(&p.status)?)
                .slot(
                    "actions",
                    RecordActions::row(
                        &format!("payables-advance-row-actions-{}", p.id),
                        &subject,
                        row_actions,
                    )
                    .map_err(|_| Error::Internal)?,
                );
            rows.push(row);
        }

        let mut table =
            FlexTable::new("payables-advances-table", self.columns.flex_columns(), rows)
                .phone_columns(&["party", "remaining", "status"]);
        table.event = "advances_grid";
        table.caption = "Supplier advances";
        table.framed = false;
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.add_query = &self.columns.add_query;

        let filtered = !search.is_empty() || !status.is_empty();
        let mut empty = if filtered {
            EmptyState::missing(
                "No supplier advances match",
                "Change the filters to see more supplier advances.",
            )
        } else {
            EmptyState::missing(
                "No supplier advances yet",
                "Record a prepayment paid to a supplier before bills arrive, then allocate it when bills are posted.",
            )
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
        content.push(&render(table)?);
        let mut pager = Pagination::new(
            "payables-advances-pagination",
            PageCounts::new(page, size, total),
            &super::payments::SIZES,
        );
        pager.filters_event = "filter";
        content.push(&render(pager)?);
        if self.cut {
            content.push(&Html::text(
                "Only the first supplier advances are listed. Search or filter to narrow them.",
            ));
        }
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
        table.add_query = &self.summary_columns.add_query;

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

    pub(super) fn render_modal(&self) -> Result<Html> {
        let Some(d) = &self.draft else {
            return Ok(Html::EMPTY);
        };
        let field_errors = |path: &str, label: &str| -> Vec<String> {
            d.errors
                .get(path)
                .into_iter()
                .flatten()
                .map(|m| error_sentence(label, m))
                .collect()
        };
        let mut summary = ErrorSummary::new("payables-advance-errors");
        let mut has_summary = false;
        for (path, msgs) in &d.errors {
            let (el, label) = match path.as_str() {
                "vendor_id" => ("payables-advance-vendor", "Supplier"),
                "payment_date" => ("payables-advance-date", "Payment date"),
                "currency_code" => ("payables-advance-currency", "Currency"),
                "exchange_rate" => ("payables-advance-rate", "Exchange rate"),
                "amount" => ("payables-advance-amount", "Amount"),
                "paid_from_account_id" => ("payables-advance-paid-from", "Paid from account"),
                "prepayment_account_id" => ("payables-advance-account", "Supplier advance account"),
                "reference" => ("payables-advance-reference", "Reference"),
                "description" => ("payables-advance-description", "Description"),
                _ => continue,
            };
            for msg in msgs {
                summary.push(el, error_sentence(label, msg));
                has_summary = true;
            }
        }
        let mut body = if has_summary {
            render(summary)?
        } else {
            Html::EMPTY
        };
        if let Some(notice) = &d.notice {
            body.push(&render(Alert {
                id: "payables-advance-notice",
                kind: StatusKind::Error,
                class: "mb-3",
                body: Html::text(notice),
            })?);
        }
        if let Some(base) = d.errors.get("base") {
            body.push(&render(Alert {
                id: "payables-advance-base-error",
                kind: StatusKind::Error,
                class: "mb-3",
                body: Html::text(&base.join(" ")),
            })?);
        }

        body.push(&render(
            Combobox::new("payables-advance-vendor", "advance[vendor_id]")
                .label("Supplier *")
                .aria_label("Supplier")
                .value(d.vendor_id.clone())
                .placeholder("Choose a supplier")
                .options(self.vendor_choices())
                .errors(field_errors("vendor_id", "Supplier"))
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                }),
        )?);
        body.push(&render(
            Field::in_form("advance", "payment_date")
                .id("payables-advance-date")
                .label("Payment date")
                .kind(InputKind::Date)
                .value(&d.payment_date)
                .required()
                .errors(field_errors("payment_date", "Payment date")),
        )?);
        let book_code = self.book_currency();
        let is_foreign = !d.currency_code.is_empty()
            && !book_code.is_empty()
            && !d.currency_code.eq_ignore_ascii_case(book_code);
        body.push(&render(
            Combobox::new("payables-advance-currency", "advance[currency_code]")
                .label("Currency *")
                .aria_label("Currency")
                .value(d.currency_code.clone())
                .placeholder("Choose a currency")
                .options(fx::currency_choices(&self.currencies))
                .errors(field_errors("currency_code", "Currency"))
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                }),
        )?);
        if is_foreign {
            let hint = d
                .rate_hint
                .as_deref()
                .unwrap_or("Units of book currency per 1 unit of advance currency.");
            body.push(&render(
                Field::in_form("advance", "exchange_rate")
                    .id("payables-advance-rate")
                    .label(format!(
                        "Exchange rate ({} to {})",
                        d.currency_code, book_code
                    ))
                    .value(&d.exchange_rate)
                    .required()
                    .attr("inputmode", "decimal")
                    .hint(hint)
                    .errors(field_errors("exchange_rate", "Exchange rate")),
            )?);
        }
        body.push(&render(
            Field::in_form("advance", "amount")
                .id("payables-advance-amount")
                .label("Amount")
                .value(&d.amount)
                .required()
                .attr("inputmode", "decimal")
                .errors(field_errors("amount", "Amount")),
        )?);
        body.push(&render(
            Combobox::new(
                "payables-advance-paid-from",
                "advance[paid_from_account_id]",
            )
            .label("Paid from account *")
            .aria_label("Paid from account")
            .value(d.paid_from_account_id.clone())
            .placeholder("Choose bank or cash account")
            .options(self.paid_from_choices())
            .errors(field_errors("paid_from_account_id", "Paid from account"))
            .attrs(Attrs {
                required: true,
                ..Attrs::default()
            }),
        )?);
        let adv_hint = if self.default_advance_account_id.is_some() {
            "Defaults to the supplier advance account in Payables settings; choose another active asset account to override."
        } else {
            "Active asset account for supplier advances (or set a default in Payables settings)."
        };
        body.push(&render(
            Combobox::new("payables-advance-account", "advance[prepayment_account_id]")
                .label(if self.default_advance_account_id.is_some() {
                    "Supplier advance account"
                } else {
                    "Supplier advance account *"
                })
                .aria_label("Supplier advance account")
                .value(d.prepayment_account_id.clone())
                .placeholder("Choose an asset account")
                .options(self.account_choices(&[AccountType::Asset]))
                .hint(adv_hint)
                .errors(field_errors(
                    "prepayment_account_id",
                    "Supplier advance account",
                ))
                .attrs(Attrs {
                    required: self.default_advance_account_id.is_none(),
                    ..Attrs::default()
                }),
        )?);
        body.push(&render(
            Field::in_form("advance", "reference")
                .id("payables-advance-reference")
                .label("Reference")
                .value(&d.reference)
                .attr("maxlength", "100")
                .errors(field_errors("reference", "Reference")),
        )?);
        body.push(&render(
            Field::in_form("advance", "description")
                .id("payables-advance-description")
                .label("Description")
                .value(&d.description)
                .attr("maxlength", "500")
                .errors(field_errors("description", "Description")),
        )?);

        let mut actions = render(Button {
            id: "payables-advance-cancel",
            button_type: "button",
            event: "close_advance_form",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: "payables-advance-save",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            working: "Recording…",
            body: Html::text("Record advance"),
            ..Button::default()
        })?);

        render(Modal {
            id: "advance-modal",
            title: "Record supplier advance",
            description: "Post a prepayment to a supplier before bills arrive. Allocate it to posted bills later.",
            cancel_event: "close_advance_form",
            width: ModalWidth::Wide,
            body: Form {
                id: "payables-advance-form",
                event: "advance_form_edit",
                change: true,
                class: "mt-4",
                body,
                actions: f::actions(actions)?,
            }
            .submit_event("save_advance")
            .map_err(|_| Error::Internal)?,
            ..Modal::default()
        })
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
            "advance_form_edit" => {
                let values = params::form_values_checked(v, "advance", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                let book_code = self.book_currency().to_owned();
                let mut lookup_pair: Option<(String, String)> = None;
                if let Some(d) = &mut self.draft {
                    let prev_curr = d.currency_code.clone();
                    let prev_date = d.payment_date.clone();
                    d.vendor_id = values.get("vendor_id").cloned().unwrap_or_default();
                    d.payment_date = values.get("payment_date").cloned().unwrap_or_default();
                    d.currency_code = values
                        .get("currency_code")
                        .cloned()
                        .unwrap_or_else(|| book_code.clone());
                    d.amount = values.get("amount").cloned().unwrap_or_default();
                    d.paid_from_account_id = values
                        .get("paid_from_account_id")
                        .cloned()
                        .unwrap_or_default();
                    d.prepayment_account_id = values
                        .get("prepayment_account_id")
                        .cloned()
                        .unwrap_or_default();
                    d.reference = values.get("reference").cloned().unwrap_or_default();
                    d.description = values.get("description").cloned().unwrap_or_default();
                    if let Some(rate) = values.get("exchange_rate") {
                        d.exchange_rate = rate.clone();
                    }
                    let is_foreign = !d.currency_code.is_empty()
                        && !book_code.is_empty()
                        && !d.currency_code.eq_ignore_ascii_case(&book_code);
                    if !is_foreign {
                        d.exchange_rate.clear();
                        d.rate_hint = None;
                    } else if d.currency_code != prev_curr
                        || (d.payment_date != prev_date && d.exchange_rate.trim().is_empty())
                    {
                        lookup_pair = Some((d.currency_code.clone(), d.payment_date.clone()));
                    }
                }
                if let Some((curr, date)) = lookup_pair {
                    if let Some((rate, eff)) = pages
                        .lookup_spot_rate(db, scope, &curr, &book_code, &date)
                        .await
                    {
                        if let Some(d) = &mut self.draft {
                            d.exchange_rate = rate.clone();
                            d.rate_hint = Some(fx::spot_rate_hint(&rate, &eff, &curr, &book_code));
                        }
                    } else if let Some(d) = &mut self.draft {
                        d.rate_hint = None;
                    }
                }
                Ok(AdvanceOutcome::Stay)
            }
            "save_advance" => {
                let Some(company) = company(scope) else {
                    return Ok(AdvanceOutcome::Stay);
                };
                let values = params::form_values_checked(v, "advance", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                let book_code = self.book_currency().to_owned();
                let mut input = json!({ "company_id": company });
                if let Some(d) = &mut self.draft {
                    d.errors.clear();
                    d.notice = None;
                    d.vendor_id = values.get("vendor_id").cloned().unwrap_or_default();
                    d.payment_date = values.get("payment_date").cloned().unwrap_or_default();
                    d.currency_code = values
                        .get("currency_code")
                        .cloned()
                        .unwrap_or_else(|| book_code.clone());
                    d.amount = values.get("amount").cloned().unwrap_or_default();
                    d.paid_from_account_id = values
                        .get("paid_from_account_id")
                        .cloned()
                        .unwrap_or_default();
                    d.prepayment_account_id = values
                        .get("prepayment_account_id")
                        .cloned()
                        .unwrap_or_default();
                    d.reference = values.get("reference").cloned().unwrap_or_default();
                    d.description = values.get("description").cloned().unwrap_or_default();
                    if let Some(rate) = values.get("exchange_rate") {
                        d.exchange_rate = rate.clone();
                    }

                    if let Ok(vid) = d.vendor_id.trim().parse::<i64>() {
                        input["vendor_id"] = json!(vid);
                    }
                    input["payment_date"] = json!(d.payment_date.trim());
                    input["amount"] = json!(d.amount.trim());
                    if !d.currency_code.trim().is_empty() {
                        input["currency_code"] = json!(d.currency_code.trim());
                    }
                    let is_foreign = !d.currency_code.is_empty()
                        && !book_code.is_empty()
                        && !d.currency_code.eq_ignore_ascii_case(&book_code);
                    if is_foreign && !d.exchange_rate.trim().is_empty() {
                        input["exchange_rate"] = json!(d.exchange_rate.trim());
                    }
                    if let Ok(paid_from) = d.paid_from_account_id.trim().parse::<i64>() {
                        input["paid_from_account_id"] = json!(paid_from);
                    }
                    if let Ok(prep_acc) = d.prepayment_account_id.trim().parse::<i64>() {
                        input["prepayment_account_id"] = json!(prep_acc);
                    }
                    if !d.reference.trim().is_empty() {
                        input["reference"] = json!(d.reference.trim());
                    }
                    if !d.description.trim().is_empty() {
                        input["description"] = json!(d.description.trim());
                    }
                }
                match pages
                    .write(
                        db,
                        scope,
                        credential,
                        "save_advance",
                        "finance.payables.prepayment.record",
                        input,
                    )
                    .await?
                {
                    Written::Done(answer) => {
                        self.draft = None;
                        if let Some(id) = record_id(&answer) {
                            Ok(AdvanceOutcome::Created(id))
                        } else {
                            Ok(AdvanceOutcome::Stay)
                        }
                    }
                    Written::Fields(fields) => {
                        if let Some(d) = &mut self.draft {
                            d.errors = fields;
                        }
                        Ok(AdvanceOutcome::Stay)
                    }
                    Written::Forbidden => {
                        if let Some(d) = &mut self.draft {
                            d.notice = Some("You do not have permission to do that.".into());
                        }
                        Ok(AdvanceOutcome::Stay)
                    }
                    Written::Changed => {
                        if let Some(d) = &mut self.draft {
                            d.notice =
                                Some("Nothing was changed. Reload the page and try again.".into());
                        }
                        Ok(AdvanceOutcome::Stay)
                    }
                }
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
