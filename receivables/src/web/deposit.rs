//! One customer prepayment deposit (`/finance/receivables/deposits/{id}`):
//! deposit details, remaining unallocated balance, allocations to invoices,
//! Allocate to invoices dialog, Reverse deposit dialog, Reverse allocation
//! dialog and source documents panel.
use super::{
    deposits::status_badge,
    documents::reference,
    format::{self as f, Errors},
    fx, render, Account, Flash, Pages, Written, CUSTOMERS, DENIED, DEPOSITS, INVOICES, RECEIPTS,
};
use crate::{Customer, Document, Prepayment as Record, POST_PAYMENTS};
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_finance_ledger::{DocumentLayout, EntryLink, People, RecordAction, RecordActions};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    params, BackLink, BadgeKind, Button, ButtonVariant, Card, Cell, EmptyState, Facts, Field,
    FlexRow, FlexTable, Form, Header, Html, IconButton, InputKind, ListColumns, ModalWidth,
    PageVariant, SectionHeading, StatusKind, TableEmpty,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

struct AllocDraft {
    allocation_date: String,
    reference: String,
    description: String,
    amounts: HashMap<i64, String>,
    doc_ids: Vec<i64>,
    errors: Errors,
}

enum ModalState {
    Allocate(AllocDraft),
    ReverseDeposit(HashMap<String, String>, Errors),
    ReverseAllocation {
        alloc_id: i64,
        alloc_number: i64,
        values: HashMap<String, String>,
        errors: Errors,
    },
}

pub(super) struct Deposit {
    pages: Pages,
    id: i64,
    record: Option<Record>,
    customer: Option<Customer>,
    documents: Vec<Document>,
    accounts: Vec<Account>,
    figures: f::Figures,
    can_post: bool,
    flash: Flash,
    modal: Option<ModalState>,
    requested: Option<String>,
    allocations: ListColumns,
}

impl Deposit {
    pub(super) fn new(
        pages: Pages,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        Ok(Self {
            pages,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            record: None,
            customer: None,
            documents: vec![],
            accounts: vec![],
            figures: f::Figures::default(),
            can_post: false,
            flash: Flash::default(),
            modal: None,
            requested: RecordActions::requested(query),
            allocations: f::columns(
                "receivables-deposit-allocations-table",
                &[
                    ("number", "#"),
                    ("date", "Date"),
                    ("invoices", "Invoices"),
                    ("amount", "Allocated"),
                    ("fx", "Realized FX"),
                    ("journal", "Journal"),
                    ("status", "Status"),
                ],
                &["amount", "fx"],
            )?,
        })
    }

    pub(super) fn title(&self) -> Option<String> {
        self.record
            .as_ref()
            .map(|p| format!("Deposit {}", p.prepayment_reference))
    }

    pub(super) async fn first(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<String> {
        self.mounted(db, scope).await?;
        self.body(db, scope).await
    }

    pub(super) async fn mounted(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        self.load(db, scope).await?;
        match self.requested.take().as_deref() {
            Some("allocate") => self.open_allocate(db, scope).await,
            Some("reverse") => self.open_reverse_deposit(db, scope).await,
            _ => (),
        }
        Ok(())
    }

    async fn load(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.record = match self
            .pages
            .read(
                db,
                scope,
                "finance.receivables.prepayment.get",
                json!({"prepayment_id": self.id}),
            )
            .await
        {
            Ok(value) => serde_json::from_value(value).ok(),
            Err(Error::NotFound) => None,
            Err(error) => return Err(error),
        };
        self.can_post = self.pages.allowed(db, scope, POST_PAYMENTS).await?;
        let Some(p) = &self.record else { return Ok(()) };
        let customer_id = p.customer_id;
        self.figures = self.pages.figures(db, scope).await;
        self.accounts = self.pages.accounts(db, scope).await;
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
        self.documents = self
            .pages
            .read_all(
                db,
                scope,
                "finance.receivables.document.list",
                json!({"customer_id": customer_id, "kind": "invoice", "status": "issued"}),
                ("after", "next_after"),
            )
            .await?
            .0;
        Ok(())
    }

    async fn open_allocate(&mut self, db: &bilibi_database::Db, scope: &Scope) {
        let Some(p) = &self.record else { return };
        if !self.can_post || p.reversal.is_some() || !p.remaining_amount.is_positive() {
            self.flash.set(
                StatusKind::Error,
                if !self.can_post {
                    DENIED
                } else {
                    "This deposit has no remaining balance to allocate."
                },
            );
            return;
        }
        let today = self.pages.today(db, scope).await;
        let alloc_date = if today.as_str() < p.deposit_date.as_str() {
            p.deposit_date.clone()
        } else {
            today
        };
        self.modal = Some(ModalState::Allocate(AllocDraft {
            allocation_date: alloc_date,
            reference: String::new(),
            description: String::new(),
            amounts: HashMap::new(),
            doc_ids: Vec::new(),
            errors: Errors::default(),
        }));
    }

    async fn open_reverse_deposit(&mut self, db: &bilibi_database::Db, scope: &Scope) {
        let Some(p) = &self.record else { return };
        if !self.can_post {
            self.flash.set(StatusKind::Error, DENIED);
            return;
        }
        if p.reversal.is_some() {
            self.flash
                .set(StatusKind::Error, "This deposit is already reversed.");
            return;
        }
        if p.allocations.iter().any(|a| a.reversal.is_none()) {
            self.flash.set(
                StatusKind::Error,
                "Reverse all active allocations before reversing this deposit.",
            );
            return;
        }
        let today = self.pages.today(db, scope).await;
        let rev_date = if today.as_str() < p.deposit_date.as_str() {
            p.deposit_date.clone()
        } else {
            today
        };
        self.modal = Some(ModalState::ReverseDeposit(
            HashMap::from([("reversal_date".to_owned(), rev_date)]),
            Errors::default(),
        ));
    }

    async fn open_reverse_allocation(
        &mut self,
        db: &bilibi_database::Db,
        scope: &Scope,
        alloc_id: i64,
    ) {
        let Some(p) = &self.record else { return };
        if !self.can_post {
            self.flash.set(StatusKind::Error, DENIED);
            return;
        }
        let Some(alloc) = p
            .allocations
            .iter()
            .find(|a| a.id == alloc_id && a.reversal.is_none())
        else {
            return;
        };
        let today = self.pages.today(db, scope).await;
        let rev_date = if today.as_str() < alloc.allocation_date.as_str() {
            alloc.allocation_date.clone()
        } else {
            today
        };
        self.modal = Some(ModalState::ReverseAllocation {
            alloc_id,
            alloc_number: alloc.allocation_number,
            values: HashMap::from([("reversal_date".to_owned(), rev_date)]),
            errors: Errors::default(),
        });
    }

    fn eligible_invoices<'a>(&'a self, p: &Record) -> Vec<&'a Document> {
        let mut open: Vec<&Document> = self
            .documents
            .iter()
            .filter(|d| {
                d.kind == "invoice"
                    && d.status == "issued"
                    && d.currency_code == p.currency_code
                    && d.outstanding.is_some_and(|m| m.is_positive())
            })
            .collect();
        open.sort_by(|a, b| (&a.due_date, a.id).cmp(&(&b.due_date, b.id)));
        open
    }

    async fn body(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<String> {
        let back_href = format!("{RECEIPTS}?tab=deposits");
        let back = render(BackLink {
            href: &back_href,
            id: "receivables-deposit-back",
            title: "Back to customer deposits",
            ..BackLink::default()
        })?;
        let Some(p) = self.record.clone() else {
            let mut missing = EmptyState::missing(
                "Customer deposit not found",
                "There is no such customer deposit in this company, or you cannot read it.",
            );
            missing.id = "receivables-deposit-missing".into();
            missing.action = back;
            return f::frame(
                "receivables-deposit",
                PageVariant::Detail,
                &self.flash,
                render(missing)?,
                None,
            );
        };
        let display = self.pages.display(db, scope).await?;
        let people = self
            .pages
            .people(
                db,
                scope,
                [
                    Some(p.recorded_by_user_id),
                    p.recorded_by_impersonator_id,
                    p.reversal.as_ref().map(|r| r.reversed_by_user_id),
                    p.reversal
                        .as_ref()
                        .and_then(|r| r.reversed_by_impersonator_id),
                ],
            )
            .await?;

        let mut items = Vec::new();
        let has_active_allocs = p.allocations.iter().any(|a| a.reversal.is_none());
        if self.can_post && p.reversal.is_none() && !has_active_allocs {
            items.push(RecordAction::here(
                "arrow-uturn-left",
                "Reverse deposit",
                &format!("{DEPOSITS}/{}", p.id),
                "reverse",
            ));
        }
        let primary = if self.can_post && p.reversal.is_none() && p.remaining_amount.is_positive() {
            Some(render(Button {
                id: "receivables-deposit-allocate-btn",
                button_type: "button",
                variant: ButtonVariant::Primary,
                event: "show_allocate",
                body: Html::text("Allocate to invoices"),
                ..Button::default()
            })?)
        } else {
            None
        };
        let actions = RecordActions::render(
            back,
            "receivables-deposit-actions",
            &p.prepayment_reference,
            items,
            primary,
        )?;

        let customer_name = self.customer.as_ref().map_or_else(
            || format!("Customer #{}", p.customer_id),
            |c| c.name.clone(),
        );
        let is_foreign = fx::is_foreign_code(&p.currency_code, &self.figures.currency);
        let mut fact_items = vec![
            f::fact_html(
                "Customer",
                f::link(&format!("{CUSTOMERS}/{}", p.customer_id), &customer_name)?,
            ),
            f::fact(
                "Deposit date",
                &bilibi_finance_ledger::dates::display_text(&p.deposit_date),
            ),
        ];
        if is_foreign {
            fact_items.push(f::fact("Currency", &p.currency_code));
            fact_items.push(f::fact(
                "Exchange rate",
                &fx::format_rate(
                    &p.currency_code,
                    &self.figures.currency,
                    p.exchange_rate,
                    p.rate_type.as_deref(),
                ),
            ));
        }
        fact_items.extend([
            f::fact(
                "Deposit amount",
                &fx::dual_fact_text(
                    p.amount,
                    &p.currency_code,
                    p.currency_minor_units,
                    Some(p.functional_amount),
                    &self.figures,
                ),
            ),
            f::fact(
                "Remaining unallocated",
                &fx::dual_fact_text(
                    p.remaining_amount,
                    &p.currency_code,
                    p.currency_minor_units,
                    Some(p.functional_remaining_amount),
                    &self.figures,
                ),
            ),
            f::fact_html(
                "Deposited to",
                super::account_html(&self.accounts, p.deposit_account_id)?,
            ),
            f::fact_html(
                "Customer deposit account",
                super::account_html(&self.accounts, p.prepayment_account_id)?,
            ),
            f::fact("Reference", f::optional(&p.reference)),
            f::fact("Description", f::optional(&p.description)),
        ]);

        self.allocations.load(&p.allocations, |a| a.id.to_string());
        let mut alloc_rows = Vec::with_capacity(p.allocations.len());
        for a in &p.allocations {
            let mut row = FlexRow::new(a.id.to_string());
            let mut inv_links = Html::EMPTY;
            for (idx, line) in a.lines.iter().enumerate() {
                if idx > 0 {
                    inv_links.push(&Html::text(", "));
                }
                let label = self
                    .documents
                    .iter()
                    .find(|d| d.id == line.document_id)
                    .map_or_else(|| format!("Invoice #{}", line.document_id), reference);
                inv_links.push(&f::link(
                    &format!("{INVOICES}/{}", line.document_id),
                    &label,
                )?);
            }
            if self.can_post && a.reversal.is_none() {
                let id_str = format!("receivables-deposit-alloc-{}-reverse", a.id);
                let val_str = a.id.to_string();
                let mut rev_btn = IconButton::new("arrow-uturn-left", "Reverse allocation");
                rev_btn.id = &id_str;
                rev_btn.event = "ask_reverse_allocation";
                rev_btn.name = "allocation_id";
                rev_btn.value = &val_str;
                rev_btn.title = "Reverse allocation";
                row.actions = render(rev_btn)?;
            }
            let badge = if a.reversal.is_some() {
                bilibi_ui::status_badge(BadgeKind::Warning, "Reversed")
            } else {
                bilibi_ui::status_badge(BadgeKind::Success, "Posted")
            };
            alloc_rows.push(
                row.cell("number", Cell::text(format!("#{}", a.allocation_number)))
                    .cell(
                        "date",
                        Cell::text(bilibi_finance_ledger::dates::display_text(
                            &a.allocation_date,
                        )),
                    )
                    .slot("invoices", inv_links)
                    .slot(
                        "amount",
                        fx::dual_money_cell(
                            a.amount,
                            &a.currency_code,
                            a.currency_minor_units,
                            Some(a.functional_deposit_amount),
                            &self.figures,
                        )?,
                    )
                    .slot(
                        "fx",
                        match fx::fx_gain_loss_label_value(a.realized_fx_gain_loss, &self.figures) {
                            Some(("Realized FX gain", val)) => f::tabular(&format!("+{val}"))?,
                            Some((_, val)) => f::tabular(&format!("−{val}"))?,
                            None => Html::text("—"),
                        },
                    )
                    .slot(
                        "journal",
                        EntryLink::html(Some(a.ledger_entry_id), Some(a.ledger_entry_number))?,
                    )
                    .slot("status", badge),
            );
        }

        let mut body = f::announce(p.id)?;
        body.push(&render(Header {
            title: Html::text(&p.prepayment_reference),
            title_actions: status_badge(&p.status),
            subtitle: &format!("Customer deposit from {customer_name}"),
            actions,
        })?);

        let mut document = render(Card {
            id: "receivables-deposit-details",
            role: "region",
            labelledby: "receivables-deposit-details-heading",
            body: {
                let mut b = render(SectionHeading {
                    id: "receivables-deposit-details-heading",
                    title: "Deposit",
                    ..SectionHeading::default()
                })?;
                b.push(&render(Facts {
                    id: "receivables-deposit-facts",
                    items: fact_items,
                })?);
                b
            },
            ..Card::default()
        })?;
        document.push(&render(Card {
            id: "receivables-deposit-allocations",
            role: "region",
            labelledby: "receivables-deposit-allocations-heading",
            inner_class: "p-0",
            body: {
                let mut b = render(SectionHeading {
                    id: "receivables-deposit-allocations-heading",
                    title: "Allocations",
                    class: "p-5 pb-0",
                    ..SectionHeading::default()
                })?;
                let mut table = FlexTable::new(
                    &self.allocations.id,
                    self.allocations.flex_columns(),
                    alloc_rows,
                );
                table.event = "allocations_grid";
                table.caption = "Allocations from this deposit";
                table.actions = self.can_post && p.allocations.iter().any(|a| a.reversal.is_none());
                table.framed = false;
                table.zoom = self.allocations.zoom;
                table.suggestions = self.allocations.flex_suggestions();
                table.add_query = &self.allocations.add_query;
                table.empty = Some(TableEmpty::Content(Html::text(
                    "This deposit has not been allocated to any invoice yet.",
                )));
                b.push(&render(table)?);
                b
            },
            ..Card::default()
        })?);

        let mut summary_items = vec![
            f::fact_html("Status", status_badge(&p.status)),
            f::fact(
                "Remaining",
                &fx::dual_fact_text(
                    p.remaining_amount,
                    &p.currency_code,
                    p.currency_minor_units,
                    Some(p.functional_remaining_amount),
                    &self.figures,
                ),
            ),
            f::fact_html(
                "Journal",
                EntryLink::html(Some(p.ledger_entry_id), Some(p.ledger_entry_number))?,
            ),
            f::fact_html(
                "Recorded",
                stamp(
                    &display,
                    &people,
                    p.recorded_by_user_id,
                    p.recorded_by_impersonator_id,
                    &p.recorded_at,
                    "receivables-deposit-recorded-at",
                )?,
            ),
        ];
        if let Some(r) = &p.reversal {
            summary_items.extend([
                f::fact(
                    "Reversal date",
                    &bilibi_finance_ledger::dates::display_text(&r.reversal_date),
                ),
                f::fact("Reversal reason", &r.reason),
                f::fact_html(
                    "Reversal journal",
                    EntryLink::html(Some(r.ledger_entry_id), Some(r.ledger_entry_number))?,
                ),
                f::fact_html(
                    "Reversed",
                    stamp(
                        &display,
                        &people,
                        r.reversed_by_user_id,
                        r.reversed_by_impersonator_id,
                        &r.reversed_at,
                        "receivables-deposit-reversed-at",
                    )?,
                ),
            ]);
        }
        let mut summary = render(Card {
            id: "receivables-deposit-summary-card",
            role: "region",
            labelledby: "receivables-deposit-summary-heading",
            body: {
                let mut b = render(SectionHeading {
                    id: "receivables-deposit-summary-heading",
                    title: "Summary",
                    ..SectionHeading::default()
                })?;
                b.push(&render(Facts {
                    id: "receivables-deposit-summary",
                    items: summary_items,
                })?);
                b
            },
            ..Card::default()
        })?;
        summary.push(&render(SlotHtml)?);
        body.push(&DocumentLayout::render(
            "receivables-deposit-layout",
            document,
            summary,
        )?);

        let modal = match &self.modal {
            Some(ModalState::Allocate(draft)) => Some(self.allocate_dialog(&p, draft)?),
            Some(ModalState::ReverseDeposit(values, errors)) => {
                Some(self.reverse_deposit_dialog(&p, values, errors)?)
            }
            Some(ModalState::ReverseAllocation {
                alloc_number,
                values,
                errors,
                ..
            }) => Some(self.reverse_alloc_dialog(*alloc_number, values, errors)?),
            None => None,
        };
        f::frame(
            "receivables-deposit",
            PageVariant::Detail,
            &self.flash,
            body,
            modal,
        )
    }

    fn allocate_dialog(&self, p: &Record, draft: &AllocDraft) -> Result<Html> {
        let open = self.eligible_invoices(p);
        let txn_fig = f::Figures::for_currency(&p.currency_code, p.currency_minor_units);
        let mut labels = vec![
            (
                "allocation_date".to_owned(),
                "receivables-allocate-allocation_date".to_owned(),
                "Allocation date".to_owned(),
            ),
            (
                "reference".to_owned(),
                "receivables-allocate-reference".to_owned(),
                "Reference".to_owned(),
            ),
            (
                "description".to_owned(),
                "receivables-allocate-description".to_owned(),
                "Description".to_owned(),
            ),
            (
                "allocations".to_owned(),
                "deposit-allocate-form".to_owned(),
                "Allocations".to_owned(),
            ),
            (
                "prepayment_id".to_owned(),
                "deposit-allocate-form".to_owned(),
                "Deposit".to_owned(),
            ),
        ];
        for (idx, &doc_id) in draft.doc_ids.iter().enumerate() {
            let inv_ref = self
                .documents
                .iter()
                .find(|d| d.id == doc_id)
                .map_or_else(|| format!("Invoice #{doc_id}"), reference);
            let el = format!("receivables-allocate-inv-{doc_id}");
            labels.push((
                format!("allocations.{idx}.amount"),
                el.clone(),
                format!("Amount for {inv_ref}"),
            ));
            labels.push((format!("allocations.{idx}.document_id"), el, inv_ref));
        }
        let mut fields = render(draft.errors.summary("deposit-allocate-errors", &labels))?;
        fields.push(&render(
            Field::in_form("alloc", "allocation_date")
                .id("receivables-allocate-allocation_date")
                .label("Allocation date")
                .kind(InputKind::Date)
                .required()
                .value(&draft.allocation_date)
                .errors(draft.errors.under("allocation_date", "Allocation date")),
        )?);
        fields.push(&render(
            Field::in_form("alloc", "reference")
                .id("receivables-allocate-reference")
                .label("Reference")
                .value(&draft.reference)
                .errors(draft.errors.under("reference", "Reference")),
        )?);
        fields.push(&render(
            Field::in_form("alloc", "description")
                .id("receivables-allocate-description")
                .label("Description")
                .value(&draft.description)
                .errors(draft.errors.under("description", "Description")),
        )?);

        if open.is_empty() {
            fields.push(&Html::text(&format!(
                "This customer has no open {} invoices to allocate this deposit to.",
                p.currency_code
            )));
        } else {
            for inv in &open {
                let inv_ref = reference(inv);
                let owed = inv.outstanding.unwrap_or_default();
                let label = format!(
                    "{} · due {} · owes {}",
                    inv_ref,
                    bilibi_finance_ledger::dates::display_text(f::optional(&inv.due_date)),
                    txn_fig.money(owed),
                );
                let mut inv_errors = Vec::new();
                for (idx, &doc_id) in draft.doc_ids.iter().enumerate() {
                    if doc_id == inv.id {
                        inv_errors.extend(draft.errors.under(
                            &format!("allocations.{idx}.amount"),
                            &format!("Amount for {inv_ref}"),
                        ));
                        inv_errors.extend(
                            draft
                                .errors
                                .under(&format!("allocations.{idx}.document_id"), &inv_ref),
                        );
                    }
                }
                let val = draft.amounts.get(&inv.id).map(String::as_str).unwrap_or("");
                fields.push(&render(
                    Field::in_form("alloc", &format!("inv_{}", inv.id))
                        .id(format!("receivables-allocate-inv-{}", inv.id))
                        .label(&label)
                        .placeholder("0.00")
                        .value(val)
                        .attr("inputmode", "decimal")
                        .errors(inv_errors),
                )?);
            }
        }

        let actions = if open.is_empty() {
            f::actions(render(Button {
                id: "deposit-allocate-cancel",
                button_type: "button",
                variant: ButtonVariant::Secondary,
                event: "cancel_modal",
                body: Html::text("Close"),
                ..Button::default()
            })?)?
        } else {
            let mut btns = render(Button {
                id: "deposit-allocate-cancel",
                button_type: "button",
                variant: ButtonVariant::Secondary,
                event: "cancel_modal",
                body: Html::text("Cancel"),
                ..Button::default()
            })?;
            btns.push(&render(Button {
                id: "deposit-allocate-submit",
                button_type: "submit",
                variant: ButtonVariant::Primary,
                working: "Allocating…",
                body: Html::text("Allocate deposit"),
                ..Button::default()
            })?);
            f::actions(btns)?
        };
        let form = render(Form {
            id: "deposit-allocate-form",
            event: "save_allocation",
            change: false,
            class: "mt-4",
            body: fields,
            actions,
        })?;
        f::modal(
            "deposit-allocate-modal",
            &format!("Allocate {}", p.prepayment_reference),
            &format!(
                "Remaining unallocated: {}. Enter the amount to apply to one or more {} invoices.",
                txn_fig.money(p.remaining_amount),
                p.currency_code
            ),
            "cancel_modal",
            ModalWidth::Wide,
            &self.flash,
            form,
        )
    }

    fn reverse_deposit_dialog(
        &self,
        p: &Record,
        values: &HashMap<String, String>,
        errors: &Errors,
    ) -> Result<Html> {
        let labels = vec![
            (
                "reversal_date".to_owned(),
                "receivables-reverse-reversal_date".to_owned(),
                "Reversal date".to_owned(),
            ),
            (
                "reason".to_owned(),
                "receivables-reverse-reason".to_owned(),
                "Reason".to_owned(),
            ),
        ];
        let mut fields = render(errors.summary("deposit-reverse-errors", &labels))?;
        fields.push(&render(
            Field::in_form("rev", "reversal_date")
                .id("receivables-reverse-reversal_date")
                .label("Reversal date")
                .kind(InputKind::Date)
                .required()
                .value(
                    values
                        .get("reversal_date")
                        .map(String::as_str)
                        .unwrap_or(""),
                )
                .errors(errors.under("reversal_date", "Reversal date")),
        )?);
        fields.push(&render(
            Field::in_form("rev", "reason")
                .id("receivables-reverse-reason")
                .label("Reason")
                .required()
                .value(values.get("reason").map(String::as_str).unwrap_or(""))
                .errors(errors.under("reason", "Reason")),
        )?);
        let mut btns = render(Button {
            id: "deposit-reverse-cancel",
            button_type: "button",
            variant: ButtonVariant::Secondary,
            event: "cancel_modal",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        btns.push(&render(Button {
            id: "deposit-reverse-submit",
            button_type: "submit",
            variant: ButtonVariant::Danger,
            working: "Reversing…",
            body: Html::text("Reverse deposit"),
            ..Button::default()
        })?);
        let form = render(Form {
            id: "deposit-reverse-form",
            event: "reverse_deposit",
            change: false,
            class: "mt-4",
            body: fields,
            actions: f::actions(btns)?,
        })?;
        f::modal(
            "deposit-reverse-modal",
            &format!("Reverse {}", p.prepayment_reference),
            "Posts a mirror ledger entry reversing this unallocated customer deposit.",
            "cancel_modal",
            ModalWidth::Narrow,
            &self.flash,
            form,
        )
    }

    fn reverse_alloc_dialog(
        &self,
        alloc_number: i64,
        values: &HashMap<String, String>,
        errors: &Errors,
    ) -> Result<Html> {
        let labels = vec![
            (
                "reversal_date".to_owned(),
                "receivables-alloc-rev-reversal_date".to_owned(),
                "Reversal date".to_owned(),
            ),
            (
                "reason".to_owned(),
                "receivables-alloc-rev-reason".to_owned(),
                "Reason".to_owned(),
            ),
        ];
        let mut fields = render(errors.summary("alloc-reverse-errors", &labels))?;
        fields.push(&render(
            Field::in_form("rev", "reversal_date")
                .id("receivables-alloc-rev-reversal_date")
                .label("Reversal date")
                .kind(InputKind::Date)
                .required()
                .value(
                    values
                        .get("reversal_date")
                        .map(String::as_str)
                        .unwrap_or(""),
                )
                .errors(errors.under("reversal_date", "Reversal date")),
        )?);
        fields.push(&render(
            Field::in_form("rev", "reason")
                .id("receivables-alloc-rev-reason")
                .label("Reason")
                .required()
                .value(values.get("reason").map(String::as_str).unwrap_or(""))
                .errors(errors.under("reason", "Reason")),
        )?);
        let mut btns = render(Button {
            id: "deposit-alloc-reverse-cancel",
            button_type: "button",
            variant: ButtonVariant::Secondary,
            event: "cancel_modal",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        btns.push(&render(Button {
            id: "deposit-alloc-reverse-submit",
            button_type: "submit",
            variant: ButtonVariant::Danger,
            working: "Reversing…",
            body: Html::text("Reverse allocation"),
            ..Button::default()
        })?);
        let form = render(Form {
            id: "deposit-alloc-reverse-form",
            event: "reverse_allocation",
            change: false,
            class: "mt-4",
            body: fields,
            actions: f::actions(btns)?,
        })?;
        f::modal(
            "deposit-alloc-reverse-modal",
            &format!("Reverse allocation #{alloc_number}"),
            "Restores both this deposit's remaining balance and the allocated invoices.",
            "cancel_modal",
            ModalWidth::Narrow,
            &self.flash,
            form,
        )
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<LiveBody> {
        let event = v["type"].as_str().ok_or(Error::Invalid)?;
        if !matches!(event, "clear-flash" | "allocations_grid") {
            self.flash.0 = None;
        }
        match event {
            "clear-flash" => self.flash.dismiss(v),
            "allocations_grid" => {
                self.allocations.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
            }
            "show_allocate" => self.open_allocate(db, scope).await,
            "ask_reverse_allocation" => {
                if let Some(id) = v["allocation_id"]
                    .as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                {
                    self.open_reverse_allocation(db, scope, id).await;
                }
            }
            "cancel_modal" => self.modal = None,
            "save_allocation" => {
                let mut alloc_date = String::new();
                let mut reference = String::new();
                let mut description = String::new();
                let mut amounts = HashMap::new();
                let mut doc_ids = Vec::new();
                let mut items = Vec::new();
                if let Some(map) = v.as_object() {
                    for (k, val) in map {
                        let Some(inner) =
                            k.strip_prefix("alloc[").and_then(|s| s.strip_suffix(']'))
                        else {
                            continue;
                        };
                        let text = val.as_str().unwrap_or("").trim().to_owned();
                        if inner == "allocation_date" {
                            alloc_date = text;
                        } else if inner == "reference" {
                            reference = text;
                        } else if inner == "description" {
                            description = text;
                        } else if let Some(id_str) = inner.strip_prefix("inv_") {
                            if let Ok(doc_id) = id_str.parse::<i64>() {
                                if !text.is_empty() {
                                    amounts.insert(doc_id, text.clone());
                                    doc_ids.push(doc_id);
                                    items.push(json!({"document_id": doc_id, "amount": text}));
                                }
                            }
                        }
                    }
                }
                let mut payload = json!({
                    "prepayment_id": self.id,
                    "allocation_date": alloc_date,
                    "allocations": items,
                });
                if !reference.is_empty() {
                    payload["reference"] = json!(reference);
                }
                if !description.is_empty() {
                    payload["description"] = json!(description);
                }
                match self
                    .pages
                    .write(
                        db,
                        scope,
                        credential,
                        "save_allocation",
                        "finance.receivables.prepayment.allocate",
                        payload,
                    )
                    .await?
                {
                    Written::Done(_) => {
                        self.modal = None;
                        self.flash
                            .set(StatusKind::Success, "Deposit allocated to invoices.");
                        self.load(db, scope).await?;
                    }
                    Written::Invalid(errors) => {
                        self.modal = Some(ModalState::Allocate(AllocDraft {
                            allocation_date: alloc_date,
                            reference,
                            description,
                            amounts,
                            doc_ids,
                            errors: Errors(errors),
                        }));
                    }
                    Written::Refused(msg) => {
                        self.modal = Some(ModalState::Allocate(AllocDraft {
                            allocation_date: alloc_date,
                            reference,
                            description,
                            amounts,
                            doc_ids,
                            errors: Errors(BTreeMap::from([(
                                String::from("base"),
                                vec![super::worded(msg, DENIED)],
                            )])),
                        }));
                    }
                }
            }
            "reverse_deposit" => {
                let form = params::form_values_checked(v, "rev", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                let payload = json!({
                    "prepayment_id": self.id,
                    "reversal_date": form.get("reversal_date").cloned().unwrap_or_default(),
                    "reason": form.get("reason").cloned().unwrap_or_default(),
                });
                match self
                    .pages
                    .write(
                        db,
                        scope,
                        credential,
                        "reverse_deposit",
                        "finance.receivables.prepayment.reverse",
                        payload,
                    )
                    .await?
                {
                    Written::Done(_) => {
                        self.modal = None;
                        self.flash
                            .set(StatusKind::Success, "Customer deposit reversed.");
                        self.load(db, scope).await?;
                    }
                    Written::Invalid(errors) => {
                        self.modal = Some(ModalState::ReverseDeposit(form, Errors(errors)));
                    }
                    Written::Refused(msg) => {
                        self.modal = Some(ModalState::ReverseDeposit(
                            form,
                            Errors(BTreeMap::from([(
                                String::from("base"),
                                vec![super::worded(msg, DENIED)],
                            )])),
                        ));
                    }
                }
            }
            "reverse_allocation" => {
                let (alloc_id, alloc_number) = match &self.modal {
                    Some(ModalState::ReverseAllocation {
                        alloc_id,
                        alloc_number,
                        ..
                    }) => (*alloc_id, *alloc_number),
                    _ => {
                        return Ok(LiveBody {
                            html: self.body(db, scope).await?,
                            ..LiveBody::default()
                        })
                    }
                };
                let form = params::form_values_checked(v, "rev", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                let payload = json!({
                    "allocation_id": alloc_id,
                    "reversal_date": form.get("reversal_date").cloned().unwrap_or_default(),
                    "reason": form.get("reason").cloned().unwrap_or_default(),
                });
                match self
                    .pages
                    .write(
                        db,
                        scope,
                        credential,
                        "reverse_allocation",
                        "finance.receivables.prepayment.allocation.reverse",
                        payload,
                    )
                    .await?
                {
                    Written::Done(_) => {
                        self.modal = None;
                        self.flash
                            .set(StatusKind::Success, "Deposit allocation reversed.");
                        self.load(db, scope).await?;
                    }
                    Written::Invalid(errors) => {
                        self.modal = Some(ModalState::ReverseAllocation {
                            alloc_id,
                            alloc_number,
                            values: form,
                            errors: Errors(errors),
                        });
                    }
                    Written::Refused(msg) => {
                        self.modal = Some(ModalState::ReverseAllocation {
                            alloc_id,
                            alloc_number,
                            values: form,
                            errors: Errors(BTreeMap::from([(
                                String::from("base"),
                                vec![super::worded(msg, DENIED)],
                            )])),
                        });
                    }
                }
            }
            _ => (),
        }
        Ok(LiveBody {
            html: self.body(db, scope).await?,
            ..LiveBody::default()
        })
    }
}

impl LiveState<Scope, Error> for Deposit {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match r.input {
                LiveInput::Event(v) => self.event(r.db, r.scope, r.credential, v).await,
                LiveInput::Params(query) => {
                    self.flash.0 = None;
                    self.requested = RecordActions::requested(query);
                    self.mounted(r.db, r.scope).await?;
                    Ok(LiveBody {
                        html: self.body(r.db, r.scope).await?,
                        ..LiveBody::default()
                    })
                }
                LiveInput::Refresh => {
                    self.load(r.db, r.scope).await?;
                    Ok(LiveBody {
                        html: self.body(r.db, r.scope).await?,
                        ..LiveBody::default()
                    })
                }
            }
        })
    }

    fn panels(&self) -> Vec<PanelSpec> {
        if self.record.is_none() {
            return vec![];
        }
        vec![PanelSpec {
            id: "receivables-deposit-attachments".into(),
            embed: bilibi_finance_attachments::PANEL_EMBED.into(),
            path: HashMap::from([
                ("panel".into(), "receivables-deposit-attachments".into()),
                (
                    "source".into(),
                    crate::prepayments::PREPAYMENT_SOURCE.into(),
                ),
                ("document".into(), self.id.to_string()),
            ]),
            query: HashMap::new(),
        }]
    }
}

#[derive(askama::Template)]
#[template(
    source = r#"<div id="receivables-deposit-attachments" data-live-panel="receivables-deposit-attachments" data-target="receivables-deposit-attachments"></div>"#,
    ext = "html"
)]
struct SlotHtml;

#[derive(askama::Template)]
#[template(source = r#"<span>{{ who }} · {{ at|safe }}</span>"#, ext = "html")]
struct Stamp {
    who: String,
    at: Html,
}

fn stamp(
    display: &DisplayContext,
    people: &People,
    user: i64,
    impersonator: Option<i64>,
    at: &str,
    id: &str,
) -> Result<Html> {
    render(Stamp {
        who: people.who(Some(user), impersonator),
        at: f::time(display, id, at)?,
    })
}
