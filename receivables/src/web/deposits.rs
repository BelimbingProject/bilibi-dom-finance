//! Customer prepayment deposits tab on `/finance/receivables/receipts?tab=deposits`
//! and its Record deposit dialog (`finance.receivables.prepayment.record`).
use super::{
    format::{self as f, Errors},
    fx, render, Account, Flash, Pages, Written, DENIED, DEPOSITS,
};
use crate::{Customer, OpenPrepaymentSummary, Prepayment, Setup};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{RecordAction, RecordActions};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Attrs, BadgeKind, BuiltinColumn, Button, ButtonVariant, Card, Cell, Choice, Combobox,
    CreateButton, EmptyState, Field, FilterToolbar, FlexRow, FlexTable, Form, Html, InputKind,
    ListColumns, ListState, ModalWidth, PageCounts, Pagination, RecordLink, SectionHeading,
    StatusKind, TableEmpty, ToolbarControl,
};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};

const SIZES: [u64; 3] = [25, 50, 100];

pub(super) fn status_badge(status: &str) -> Html {
    match status {
        "reversed" => bilibi_ui::status_badge(BadgeKind::Warning, "Reversed"),
        "allocated" => bilibi_ui::status_badge(BadgeKind::Neutral, "Allocated"),
        "partially_allocated" => bilibi_ui::status_badge(BadgeKind::Warning, "Part allocated"),
        _ => bilibi_ui::status_badge(BadgeKind::Success, "Open"),
    }
}

pub(super) struct DepositDraft {
    pub values: HashMap<String, String>,
    pub fx: fx::FxFormState,
    pub errors: Errors,
}

pub(super) struct DepositsTab {
    pub columns: ListColumns,
    pub summary_columns: ListColumns,
    pub all: Vec<Prepayment>,
    pub summary: Option<OpenPrepaymentSummary>,
    pub cut: bool,
    pub draft: Option<DepositDraft>,
}

impl DepositsTab {
    pub(super) fn new() -> Result<Self> {
        let columns = vec![
            BuiltinColumn::new("number", "Deposit").sortable("number"),
            BuiltinColumn::new("customer", "Customer"),
            BuiltinColumn::new("deposit_date", "Date").sortable("payment_date"),
            BuiltinColumn::new("amount", "Amount")
                .sortable("amount")
                .right(),
            BuiltinColumn::new("remaining", "Remaining").right(),
            BuiltinColumn::new("deposit", "Deposited to"),
            BuiltinColumn::new("liability", "Deposit account"),
            BuiltinColumn::new("status", "Status"),
        ];
        let summary_columns = f::columns(
            "receivables-open-deposits-summary-table",
            &[
                ("customer", "Customer"),
                ("currency", "Currency"),
                ("count", "Open deposits"),
                ("remaining", "Unallocated"),
                ("functional", "Book value"),
            ],
            &["count", "remaining", "functional"],
        )?;
        Ok(Self {
            columns: ListColumns::mount("receivables-deposits-table", columns)
                .map_err(|_| Error::Internal)?,
            summary_columns,
            all: vec![],
            summary: None,
            cut: false,
            draft: None,
        })
    }

    pub(super) async fn load(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
    ) -> Result<()> {
        (self.all, self.cut) = pages
            .read_all(
                db,
                scope,
                "finance.receivables.prepayment.list",
                json!({}),
                ("after", "next_after"),
            )
            .await?;
        self.summary = pages
            .read(
                db,
                scope,
                "finance.receivables.prepayment.open_summary",
                json!({}),
            )
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok());
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn start_deposit(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
        can_record: bool,
        fx_catalog: &mut fx::FxCatalog,
        figures: &f::Figures,
        setup: Option<&Setup>,
        accounts: &[Account],
        control: Option<i64>,
        customer: Option<i64>,
        flash: &mut Flash,
    ) -> Result<()> {
        if !can_record {
            flash.set(StatusKind::Error, DENIED);
            return Ok(());
        }
        *fx_catalog = fx::FxCatalog::load(db, pages, scope, figures).await;
        let today = pages.today(db, scope).await;
        let mut values = HashMap::from([("deposit_date".to_owned(), today)]);
        if let Some(cid) = customer {
            values.insert("customer_id".into(), cid.to_string());
        }
        if let Some(acct) = setup.and_then(|s| s.customer_deposit_account_id) {
            values.insert("prepayment_account_id".into(), acct.to_string());
        }
        if let Some(latest) = self.all.iter().max_by_key(|p| p.id).filter(|_| !self.cut) {
            if accounts.iter().any(|a| {
                a.id == latest.deposit_account_id
                    && a.postable()
                    && a.account_type == "asset"
                    && Some(a.id) != control
            }) {
                values.insert(
                    "deposit_account_id".into(),
                    latest.deposit_account_id.to_string(),
                );
            }
        }
        self.draft = Some(DepositDraft {
            values,
            fx: fx::FxFormState::new(&figures.currency, fx_catalog.default_rate_type()),
            errors: Errors::default(),
        });
        Ok(())
    }

    pub(super) fn filter_and_render(
        &mut self,
        list: &mut ListState,
        customers: &[Customer],
        accounts: &[Account],
        figures: &f::Figures,
        can_record: bool,
        framed: bool,
    ) -> Result<Html> {
        let mut content = Html::EMPTY;

        if let Some(summary) = &self.summary {
            if !summary.parties.is_empty() {
                self.summary_columns.load(&summary.parties, |p| {
                    format!("{}-{}", p.customer_id, p.currency_code)
                });
                let mut sum_rows = Vec::with_capacity(summary.parties.len());
                for p in &summary.parties {
                    let txn_fig =
                        f::Figures::for_currency(&p.currency_code, p.currency_minor_units);
                    sum_rows.push(
                        FlexRow::new(format!("{}-{}", p.customer_id, p.currency_code))
                            .cell("customer", Cell::text(&p.customer_name))
                            .cell("currency", Cell::text(&p.currency_code))
                            .cell("count", Cell::text(p.open_count.to_string()))
                            .cell("remaining", Cell::text(txn_fig.money(p.remaining_amount)))
                            .cell(
                                "functional",
                                Cell::text(figures.money(p.functional_remaining_amount)),
                            ),
                    );
                }
                let sum_table = f::table_in(
                    &self.summary_columns,
                    "deposit_summary_grid",
                    "Open deposits by customer and currency",
                    sum_rows,
                    "No open deposits.",
                    false,
                )?;
                content.push(&render(Card {
                    id: "receivables-open-deposits-card",
                    role: "region",
                    labelledby: "receivables-open-deposits-heading",
                    inner_class: "p-0",
                    body: {
                        let mut b = render(SectionHeading {
                            title: "Open deposits by customer and currency",
                            id: "receivables-open-deposits-heading",
                            class: "p-5 pb-0",
                            ..SectionHeading::default()
                        })?;
                        b.push(&sum_table);
                        b
                    },
                    ..Card::default()
                })?);
            }
        }

        let needle = list.search.trim().to_lowercase();
        let status_filter = list.filters.get("status").map(String::as_str).unwrap_or("");
        let customer_filter = list
            .filters
            .get("customer")
            .and_then(|s| s.parse::<i64>().ok());
        let customer_name = |id: i64| -> String {
            customers
                .iter()
                .find(|c| c.id == id)
                .map_or_else(|| format!("Customer #{id}"), |c| c.name.clone())
        };

        let mut shown: Vec<&Prepayment> = self
            .all
            .iter()
            .filter(|p| {
                let status_ok = match status_filter {
                    "" => true,
                    "unallocated" => p.status == "open" || p.status == "partially_allocated",
                    other => p.status == other,
                };
                let customer_ok = customer_filter.is_none_or(|id| p.customer_id == id);
                let search_ok = needle.is_empty()
                    || p.prepayment_reference.to_lowercase().contains(&needle)
                    || customer_name(p.customer_id)
                        .to_lowercase()
                        .contains(&needle)
                    || p.currency_code.to_lowercase().contains(&needle)
                    || p.reference
                        .as_deref()
                        .unwrap_or_default()
                        .to_lowercase()
                        .contains(&needle);
                status_ok && customer_ok && search_ok
            })
            .collect();

        let desc = list.sort_dir == Some(bilibi_ui::SortDir::Desc);
        shown.sort_by(|a, b| {
            let ord = match list.sort_by.as_deref() {
                Some("payment_date") => (&a.deposit_date, a.id).cmp(&(&b.deposit_date, b.id)),
                Some("amount") => (a.functional_amount, a.id).cmp(&(b.functional_amount, b.id)),
                _ => a.prepayment_number.cmp(&b.prepayment_number),
            };
            if desc {
                ord.reverse()
            } else {
                ord
            }
        });
        let total = shown.len() as u64;
        let size = list.page_size.max(1);
        list.page = list.page.clamp(1, total.div_ceil(size).max(1));
        let offset = ((list.page - 1) * size) as usize;
        let page_rows: Vec<&Prepayment> =
            shown.into_iter().skip(offset).take(size as usize).collect();

        let mut customer_choices = vec![Choice::new("All customers", "")];
        customer_choices.extend(
            customers
                .iter()
                .map(|c| Choice::new(&c.name, c.id.to_string()).detail(&c.code)),
        );
        let status_choices = vec![
            Choice::new("All statuses", ""),
            Choice::new("Open balance", "unallocated"),
            Choice::new("Unallocated", "open"),
            Choice::new("Part allocated", "partially_allocated"),
            Choice::new("Allocated", "allocated"),
            Choice::new("Reversed", "reversed"),
        ];
        content.push(&render(FilterToolbar {
            event: "filter",
            ..FilterToolbar::new(
                "receivables-deposits-filters",
                vec![
                    ToolbarControl::search(
                        "receivables-deposits-search",
                        "search",
                        "Search deposits",
                        &list.search,
                        "Search by number, customer, currency or reference…",
                    ),
                    ToolbarControl::select(
                        "receivables-deposits-status",
                        "status",
                        "Filter by status",
                        status_filter,
                        status_choices,
                    ),
                    ToolbarControl::select(
                        "receivables-deposits-customer",
                        "customer",
                        "Filter by customer",
                        list.filters
                            .get("customer")
                            .map(String::as_str)
                            .unwrap_or(""),
                        customer_choices,
                    ),
                ],
            )
        })?);

        self.columns.load(&page_rows, |p| p.id.to_string());
        let mut rows = Vec::with_capacity(page_rows.len());
        for p in page_rows {
            let mut row = FlexRow::new(p.id.to_string());
            let mut items = Vec::new();
            if can_record && p.reversal.is_none() && p.remaining_amount.is_positive() {
                items.push(RecordAction::next(
                    "Allocate",
                    format!("{DEPOSITS}/{}?do=allocate", p.id),
                ));
            }
            if can_record
                && p.reversal.is_none()
                && p.allocations.iter().all(|a| a.reversal.is_some())
            {
                items.push(RecordAction::here(
                    "arrow-uturn-left",
                    "Reverse deposit",
                    &format!("{DEPOSITS}/{}", p.id),
                    "reverse",
                ));
            }
            row.actions = RecordActions::row(
                &format!("receivables-deposit-{}-actions", p.id),
                &p.prepayment_reference,
                items,
            )?;
            rows.push(
                row.slot(
                    "number",
                    render(RecordLink {
                        workspace: framed,
                        kind: crate::MODULE,
                        record_id: &p.id.to_string(),
                        href: &format!("{DEPOSITS}/{}", p.id),
                        class: "font-medium whitespace-nowrap text-ink-strong hover:underline",
                        body: Html::text(&p.prepayment_reference),
                    })?,
                )
                .cell("customer", Cell::text(customer_name(p.customer_id)))
                .cell(
                    "deposit_date",
                    Cell::text(bilibi_finance_ledger::dates::display_text(&p.deposit_date)),
                )
                .slot(
                    "amount",
                    fx::dual_money_cell(
                        p.amount,
                        &p.currency_code,
                        p.currency_minor_units,
                        Some(p.functional_amount),
                        figures,
                    )?,
                )
                .slot(
                    "remaining",
                    fx::dual_money_cell(
                        p.remaining_amount,
                        &p.currency_code,
                        p.currency_minor_units,
                        Some(p.functional_remaining_amount),
                        figures,
                    )?,
                )
                .slot(
                    "deposit",
                    super::account_html(accounts, p.deposit_account_id)?,
                )
                .slot(
                    "liability",
                    super::account_html(accounts, p.prepayment_account_id)?,
                )
                .slot("status", status_badge(&p.status)),
            );
        }

        let mut table = FlexTable::new(
            "receivables-deposits-table",
            self.columns.flex_columns(),
            rows,
        )
        .phone_columns(&["customer", "remaining", "status"])
        .sorted(list.sort_by.as_deref(), list.sort_dir);
        table.event = "deposits_grid";
        table.caption = "Customer deposits";
        table.actions = can_record;
        table.framed = false;
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.add_query = &self.columns.add_query;
        let mut empty = if self.all.is_empty() {
            EmptyState::missing(
                "No customer deposits yet",
                "Record a prepayment deposit when a customer pays in advance, then allocate it to invoices later.",
            )
        } else {
            EmptyState::missing(
                "No deposits match",
                "Change the filters to see more customer deposits.",
            )
        };
        if self.all.is_empty() && can_record {
            empty.action = render(CreateButton {
                noun: "Deposit",
                id: "receivables-deposits-empty-add",
                event: "show_deposit",
                ..CreateButton::default()
            })?;
        }
        table.empty = Some(TableEmpty::Content(render(empty)?));
        content.push(&render(table)?);
        content.push(&render(Pagination {
            filters_event: "filter",
            ..Pagination::new(
                "receivables-deposits-pagination",
                PageCounts::new(list.page, size, total),
                &SIZES,
            )
        })?);
        if self.cut {
            content.push(&Html::text(
                "Only the first deposits are listed. Search to narrow them.",
            ));
        }
        Ok(content)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn dialog(
        &self,
        draft: &DepositDraft,
        customers: &[Customer],
        accounts: &[Account],
        control: Option<i64>,
        fx_catalog: &fx::FxCatalog,
        figures: &f::Figures,
        flash: &Flash,
    ) -> Result<Html> {
        let val = |k: &str| draft.values.get(k).map(String::as_str).unwrap_or("");
        let labels = vec![
            (
                "customer_id".to_owned(),
                "receivables-deposit-customer_id".to_owned(),
                "Customer".to_owned(),
            ),
            (
                "deposit_date".to_owned(),
                "receivables-deposit-deposit_date".to_owned(),
                "Deposit date".to_owned(),
            ),
            (
                "currency_code".to_owned(),
                "receivables-deposit-currency_code".to_owned(),
                "Currency".to_owned(),
            ),
            (
                "exchange_rate".to_owned(),
                "receivables-deposit-exchange_rate".to_owned(),
                "Exchange rate".to_owned(),
            ),
            (
                "amount".to_owned(),
                "receivables-deposit-amount".to_owned(),
                "Amount".to_owned(),
            ),
            (
                "deposit_account_id".to_owned(),
                "receivables-deposit-deposit_account_id".to_owned(),
                "Deposited to".to_owned(),
            ),
            (
                "prepayment_account_id".to_owned(),
                "receivables-deposit-prepayment_account_id".to_owned(),
                "Customer deposit account".to_owned(),
            ),
        ];
        let mut fields = render(draft.errors.summary("deposit-errors", &labels))?;
        let customer_choices: Vec<Choice> = customers
            .iter()
            .filter(|c| c.active && c.party.active())
            .map(|c| Choice::new(&c.name, c.id.to_string()).detail(&c.code))
            .collect();
        fields.push(&render(
            Combobox::new("receivables-deposit-customer_id", "deposit[customer_id]")
                .label("Customer *")
                .aria_label("Customer")
                .placeholder("Choose a customer")
                .options(customer_choices)
                .value(val("customer_id"))
                .errors(draft.errors.under("customer_id", "Customer"))
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                }),
        )?);
        fields.push(&render(
            Field::in_form("deposit", "deposit_date")
                .id("receivables-deposit-deposit_date")
                .label("Deposit date")
                .kind(InputKind::Date)
                .required()
                .value(val("deposit_date"))
                .errors(draft.errors.under("deposit_date", "Deposit date")),
        )?);
        fields.push(&draft.fx.render_currency_picker(
            "deposit",
            "receivables-deposit-currency_code",
            "Currency",
            fx_catalog,
            &figures.currency,
            draft.errors.under("currency_code", "Currency"),
            None,
        )?);
        fields.push(&draft.fx.render_rate_fields(
            "deposit",
            "receivables-deposit",
            fx_catalog,
            &figures.currency,
            &draft.errors,
            true,
        )?);
        fields.push(&render(
            Field::in_form("deposit", "amount")
                .id("receivables-deposit-amount")
                .label(format!(
                    "Deposit amount ({})",
                    draft.fx.effective_currency(&figures.currency)
                ))
                .required()
                .value(val("amount"))
                .attr("inputmode", "decimal")
                .errors(draft.errors.under("amount", "Amount")),
        )?);
        let mut deposit_accounts: Vec<&Account> = accounts
            .iter()
            .filter(|a| a.postable() && a.account_type == "asset" && Some(a.id) != control)
            .collect();
        deposit_accounts.sort_by_key(|a| (!a.bank_linked, a.code.as_str()));
        let deposit_choices: Vec<Choice> =
            deposit_accounts.into_iter().map(Account::choice).collect();
        fields.push(&render(
            Combobox::new(
                "receivables-deposit-deposit_account_id",
                "deposit[deposit_account_id]",
            )
            .label("Deposited to *")
            .aria_label("Deposited to")
            .placeholder("Choose a bank or cash account")
            .options(deposit_choices)
            .value(val("deposit_account_id"))
            .errors(draft.errors.under("deposit_account_id", "Deposited to"))
            .attrs(Attrs {
                required: true,
                ..Attrs::default()
            }),
        )?);
        let liability_choices: Vec<Choice> = accounts
            .iter()
            .filter(|a| a.postable() && a.account_type == "liability")
            .map(Account::choice)
            .collect();
        fields.push(&render(
            Combobox::new(
                "receivables-deposit-prepayment_account_id",
                "deposit[prepayment_account_id]",
            )
            .label("Customer deposit account *")
            .aria_label("Customer deposit account")
            .placeholder("Choose a liability account")
            .options(liability_choices)
            .value(val("prepayment_account_id"))
            .errors(
                draft
                    .errors
                    .under("prepayment_account_id", "Customer deposit account"),
            )
            .attrs(Attrs {
                required: true,
                ..Attrs::default()
            }),
        )?);
        fields.push(&render(
            Field::in_form("deposit", "reference")
                .id("receivables-deposit-reference")
                .label("Reference")
                .value(val("reference"))
                .errors(draft.errors.under("reference", "Reference")),
        )?);
        fields.push(&render(
            Field::in_form("deposit", "description")
                .id("receivables-deposit-description")
                .label("Description")
                .value(val("description"))
                .errors(draft.errors.under("description", "Description")),
        )?);

        let mut btns = render(Button {
            id: "deposit-cancel",
            button_type: "button",
            variant: ButtonVariant::Secondary,
            event: "cancel_deposit",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        btns.push(&render(Button {
            id: "deposit-submit",
            button_type: "button",
            variant: ButtonVariant::Primary,
            event: "save_deposit",
            working: "Recording…",
            body: Html::text("Record deposit"),
            ..Button::default()
        })?);
        let form = render(Form {
            id: "deposit-form",
            event: "deposit_change",
            class: "mt-4",
            change: true,
            body: fields,
            actions: f::actions(btns)?,
        })?;
        f::modal(
            "deposit-modal",
            "Record customer deposit",
            "Posts cash to the customer deposit liability account. Allocate it to invoices later.",
            "cancel_deposit",
            ModalWidth::Wide,
            flash,
            form,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_change(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
        fx_catalog: &fx::FxCatalog,
        figures: &f::Figures,
        v: &serde_json::Value,
    ) -> Result<()> {
        let form = params::form_values_checked(v, "deposit", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        if let Some(draft) = &mut self.draft {
            let prev_date = draft
                .values
                .get("deposit_date")
                .cloned()
                .unwrap_or_default();
            let next_date = form.get("deposit_date").cloned().unwrap_or_default();
            let date_changed = prev_date != next_date;
            let default_rt = fx_catalog.default_rate_type();
            let (_, needs_lookup) = draft.fx.apply_change(
                form.get("currency_code").map(String::as_str),
                form.get("rate_type").map(String::as_str),
                form.get("exchange_rate").map(String::as_str),
                &figures.currency,
                &default_rt,
                date_changed,
            );
            if needs_lookup {
                draft
                    .fx
                    .lookup(db, pages, scope, fx_catalog, &figures.currency, &next_date)
                    .await;
            }
            draft.values = form;
        }
        Ok(())
    }

    pub(super) async fn handle_save(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
        credential: &str,
        figures: &f::Figures,
        flash: &mut Flash,
    ) -> Result<Option<String>> {
        let Some(draft) = self.draft.as_ref() else {
            return Ok(None);
        };
        let form = draft.values.clone();
        let mut payload = json!({});
        if let Ok(cid) = form
            .get("customer_id")
            .map(String::as_str)
            .unwrap_or("")
            .trim()
            .parse::<i64>()
        {
            payload["customer_id"] = json!(cid);
        }
        if let Some(d) = form.get("deposit_date").filter(|s| !s.trim().is_empty()) {
            payload["deposit_date"] = json!(d.trim());
        }
        if let Some(a) = form.get("amount").filter(|s| !s.trim().is_empty()) {
            payload["amount"] = json!(a.trim());
        }
        if let Ok(acct) = form
            .get("deposit_account_id")
            .map(String::as_str)
            .unwrap_or("")
            .trim()
            .parse::<i64>()
        {
            payload["deposit_account_id"] = json!(acct);
        }
        if let Ok(acct) = form
            .get("prepayment_account_id")
            .map(String::as_str)
            .unwrap_or("")
            .trim()
            .parse::<i64>()
        {
            payload["prepayment_account_id"] = json!(acct);
        }
        if let Some(r) = form.get("reference").filter(|s| !s.trim().is_empty()) {
            payload["reference"] = json!(r.trim());
        }
        if let Some(d) = form.get("description").filter(|s| !s.trim().is_empty()) {
            payload["description"] = json!(d.trim());
        }
        draft.fx.put_contract_input(&mut payload, &figures.currency);
        match pages
            .write(
                db,
                scope,
                credential,
                "save_deposit",
                "finance.receivables.prepayment.record",
                payload,
            )
            .await?
        {
            Written::Done(answer) => {
                self.draft = None;
                let id = answer["id"].as_i64().unwrap_or(0);
                let label = answer["prepayment_reference"].as_str().unwrap_or("Deposit");
                flash.set(
                    StatusKind::Success,
                    format!("Customer deposit {label} recorded."),
                );
                Ok((id > 0).then(|| format!("{DEPOSITS}/{id}")))
            }
            Written::Invalid(errors) => {
                if let Some(draft) = &mut self.draft {
                    draft.errors = Errors(errors);
                }
                Ok(None)
            }
            Written::Refused(msg) => {
                if let Some(draft) = &mut self.draft {
                    draft.errors = Errors(BTreeMap::from([(
                        String::from("base"),
                        vec![super::worded(msg, DENIED)],
                    )]));
                }
                Ok(None)
            }
        }
    }
}
