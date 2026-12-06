//! One supplier prepayment advance (`/finance/payables/advances/{id}`):
//! details, open remaining balance, allocations to posted bills, realized FX,
//! reversal, and attachments. Every write calls `finance.payables.prepayment.*`.
use super::{
    advances::advance_status, company, format as f, fx, render, Pages, Written, ADVANCES, PAYMENTS,
};
use crate::{
    Document, DocumentQuery, Prepayment, PrepaymentAllocation, POST_PAYMENTS, PREPAYMENT_SOURCE,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{
    dates, Account, AccountName, DocumentLayout, EntryLink, MinorUnits, Money, RecordAction,
    RecordActions,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    error_sentence,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    params, Alert, BackLink, BadgeKind, BuiltinColumn, Button, ButtonVariant, Cell, EmptyState,
    ErrorSummary, Fact, Facts, Field, FlashMap, FlexRow, FlexTable, Form, Html, IconButton,
    InputKind, ListColumns, Modal, ModalWidth, StatusKind, TableEmpty, NO_FLASH,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

struct OpenBillOption {
    id: i64,
    number: Option<i64>,
    party_number: Option<String>,
    issue_date: jiff::civil::Date,
    outstanding: Money,
}

enum Dialog {
    Allocate {
        allocation_date: String,
        reference: String,
        description: String,
        amounts: BTreeMap<i64, String>,
        doc_ids: Vec<i64>,
        errors: BTreeMap<String, Vec<String>>,
        notice: Option<String>,
    },
    ReverseAdvance {
        reversal_date: String,
        reason: String,
        errors: BTreeMap<String, Vec<String>>,
        notice: Option<String>,
    },
    ReverseAllocation {
        allocation_id: i64,
        allocation_number: i64,
        reversal_date: String,
        reason: String,
        errors: BTreeMap<String, Vec<String>>,
        notice: Option<String>,
    },
}

pub(super) struct AdvancePage {
    pages: Pages,
    id: i64,
    prepayment: Option<Prepayment>,
    bills: HashMap<i64, Document>,
    open_bills: Vec<OpenBillOption>,
    accounts: Vec<Account>,
    book_units: Option<MinorUnits>,
    txn_units: Option<MinorUnits>,
    can_post: bool,
    dialog: Option<Dialog>,
    flash: Option<(StatusKind, String)>,
    requested: Option<String>,
    allocations_cols: ListColumns,
}

impl AdvancePage {
    pub(super) fn new(
        pages: Pages,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        let allocations_cols = ListColumns::mount(
            "payables-advance-allocations-table",
            [
                ("number", "Allocation"),
                ("date", "Date"),
                ("bills", "Bills"),
                ("amount", "Allocated"),
                ("fx", "Realized FX"),
                ("entry", "Journal"),
                ("status", "Status"),
                ("actions", ""),
            ]
            .into_iter()
            .map(|(id, label)| {
                let c = BuiltinColumn::new(id, label);
                if matches!(id, "amount" | "fx") {
                    c.right()
                } else {
                    c
                }
            })
            .collect(),
        )
        .map_err(|_| Error::Internal)?;
        Ok(Self {
            pages,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            prepayment: None,
            bills: HashMap::new(),
            open_bills: Vec::new(),
            accounts: Vec::new(),
            book_units: None,
            txn_units: None,
            can_post: false,
            dialog: None,
            flash: None,
            requested: RecordActions::requested(query),
            allocations_cols,
        })
    }

    pub(super) async fn reload(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        self.can_post = self.pages.allowed(db, scope, POST_PAYMENTS).await?;
        self.prepayment = None;
        self.bills.clear();
        self.open_bills.clear();
        let Some(company) = company(scope) else {
            return Ok(());
        };
        let Ok(answer) = self
            .pages
            .contracts
            .read(
                db,
                scope,
                "finance.payables.prepayment.get",
                &json!({ "company_id": company, "prepayment_id": self.id }),
            )
            .await
        else {
            return Ok(());
        };
        let Ok(prep) = serde_json::from_value::<Prepayment>(answer["result"].clone()) else {
            return Ok(());
        };

        for alloc in &prep.allocations {
            for line in &alloc.lines {
                if !self.bills.contains_key(&line.document_id) {
                    if let Ok(doc) = self
                        .pages
                        .payables
                        .get_document(db, scope, company, line.document_id)
                        .await
                    {
                        self.bills.insert(doc.id, doc);
                    }
                }
            }
        }

        if prep.reversal.is_none() && prep.remaining_amount.is_positive() {
            const READ_LIMIT: usize = 2000;
            let mut after: Option<(jiff::civil::Date, i64)> = None;
            let mut fetched = 0usize;
            loop {
                let docs = self
                    .pages
                    .payables
                    .list_documents(
                        db,
                        scope,
                        company,
                        &DocumentQuery {
                            party_key: Some(prep.party_key.clone()),
                            status: Some("posted".into()),
                            document_type: Some("bill".into()),
                            after,
                            limit: 100,
                            ..DocumentQuery::default()
                        },
                    )
                    .await
                    .unwrap_or_default();
                let count = docs.len();
                let last = docs.last().map(|d| (d.document_date, d.id));
                for doc in docs {
                    if doc.currency_code != prep.currency_code {
                        continue;
                    }
                    if let Some(rem) = doc.outstanding.filter(|m| m.is_positive()) {
                        self.open_bills.push(OpenBillOption {
                            id: doc.id,
                            number: doc.document_number,
                            party_number: doc.party_document_number.clone(),
                            issue_date: doc.document_date,
                            outstanding: rem,
                        });
                    }
                }
                fetched += count;
                if count < 100 || fetched >= READ_LIMIT {
                    break;
                }
                after = last;
            }
        }

        let book = self.pages.book_currency(db, scope).await;
        self.book_units = book.as_ref().map(|b| b.minor_units);
        let units_map = self.pages.units_map(db, scope, book.as_ref()).await;
        self.txn_units = fx::minor_units_for(&units_map, self.book_units, &prep.currency_code);
        self.accounts = self
            .pages
            .ledger
            .list_accounts(db, scope, company)
            .await
            .unwrap_or_default();
        self.allocations_cols
            .load(&prep.allocations, |a| a.id.to_string());
        self.prepayment = Some(prep);
        Ok(())
    }

    pub(super) async fn open_requested(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        if let Some(action) = self.requested.take() {
            if matches!(action.as_str(), "allocate" | "reverse") && self.prepayment.is_some() {
                self.open_dialog(db, scope, &action, None).await?;
            }
        }
        Ok(())
    }

    async fn open_dialog(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        kind: &str,
        allocation_id: Option<i64>,
    ) -> Result<()> {
        let Some(p) = &self.prepayment else {
            return Ok(());
        };
        let today = self.pages.today(db, scope).await?;
        let today_str = today.to_string();
        let default_date = if today_str.as_str() < p.payment_date.as_str() {
            p.payment_date.clone()
        } else {
            today_str.clone()
        };
        match kind {
            "allocate"
                if self.can_post && p.reversal.is_none() && p.remaining_amount.is_positive() =>
            {
                self.dialog = Some(Dialog::Allocate {
                    allocation_date: default_date,
                    reference: String::new(),
                    description: String::new(),
                    amounts: BTreeMap::new(),
                    doc_ids: Vec::new(),
                    errors: BTreeMap::new(),
                    notice: None,
                });
            }
            "reverse"
                if self.can_post && p.reversal.is_none() && p.remaining_amount == p.amount =>
            {
                self.dialog = Some(Dialog::ReverseAdvance {
                    reversal_date: default_date,
                    reason: String::new(),
                    errors: BTreeMap::new(),
                    notice: None,
                });
            }
            "reverse_allocation" if self.can_post => {
                if let Some(alloc) = allocation_id.and_then(|aid| {
                    p.allocations
                        .iter()
                        .find(|a| a.id == aid && a.reversal.is_none())
                }) {
                    let rev_date = if today_str.as_str() < alloc.allocation_date.as_str() {
                        alloc.allocation_date.clone()
                    } else {
                        today_str
                    };
                    self.dialog = Some(Dialog::ReverseAllocation {
                        allocation_id: alloc.id,
                        allocation_number: alloc.allocation_number,
                        reversal_date: rev_date,
                        reason: String::new(),
                        errors: BTreeMap::new(),
                        notice: None,
                    });
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn title(&self) -> Option<String> {
        self.prepayment
            .as_ref()
            .map(|p| format!("Advance #{} to {}", p.prepayment_number, p.party_name))
    }

    fn account_label(&self, id: i64) -> String {
        self.accounts.iter().find(|a| a.id == id).map_or_else(
            || "Account unavailable".into(),
            |a| format!("{} · {}", a.name, a.code),
        )
    }

    pub(super) async fn body(&self, db: &bilibi_database::Db, scope: &Scope) -> Result<String> {
        let mut flash = NO_FLASH;
        if let Some((kind, message)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = message,
                StatusKind::Warning => flash.warning = message,
                StatusKind::Error => flash.error = message,
                StatusKind::Info => flash.info = message,
            }
        }
        let Some(p) = &self.prepayment else {
            let mut missing = EmptyState::missing(
                "Supplier advance not found",
                "There is no such supplier advance for this company, or it cannot be read with your current access.",
            );
            missing.id = "payables-advance-missing".into();
            missing.action = render(BackLink {
                href: &format!("{PAYMENTS}?tab=advances"),
                id: "payables-advance-back",
                title: "Back to supplier advances",
                ..BackLink::default()
            })?;
            return Missing {
                flash,
                missing: render(missing)?,
            }
            .render()
            .map_err(|_| Error::Internal);
        };

        let display = self.pages.display(db, scope).await?;
        let mut mentioned = vec![Some(p.recorded_by_user_id), p.recorded_by_impersonator_id];
        if let Some(rev) = &p.reversal {
            mentioned.extend([
                Some(rev.reversed_by_user_id),
                rev.reversed_by_impersonator_id,
            ]);
        }
        let people = self.pages.people(db, scope, mentioned).await?;
        let txn_units = self.txn_units.or(self.book_units);
        let is_foreign = p.currency_code != p.book_currency_code;
        let allocated_amount = if p.reversal.is_some() {
            Money::ZERO
        } else {
            p.amount - p.remaining_amount
        };
        let allocated_functional = if p.reversal.is_some() {
            Money::ZERO
        } else {
            p.functional_amount - p.functional_remaining_amount
        };

        let amount_text = fx::format_amount_pair(
            p.amount,
            txn_units,
            &p.currency_code,
            p.functional_amount,
            self.book_units,
            &p.book_currency_code,
            true,
        );
        let allocated_text = fx::format_amount_pair(
            allocated_amount,
            txn_units,
            &p.currency_code,
            allocated_functional,
            self.book_units,
            &p.book_currency_code,
            true,
        );
        let remaining_text = fx::format_amount_pair(
            p.remaining_amount,
            txn_units,
            &p.currency_code,
            p.functional_remaining_amount,
            self.book_units,
            &p.book_currency_code,
            true,
        );

        let mut detail_items = vec![
            f::fact("Supplier", &p.party_name),
            f::fact("Payment date", &dates::display_text(&p.payment_date)),
            f::fact("Amount", &amount_text),
            f::fact("Allocated", &allocated_text),
            f::fact("Remaining", &remaining_text),
        ];
        if is_foreign {
            detail_items.push(f::fact(
                "Exchange rate",
                &fx::format_rate_pair(p.exchange_rate, &p.currency_code, &p.book_currency_code),
            ));
        }
        detail_items.push(Fact {
            title: "Paid from account",
            value: AccountName::label(&self.account_label(p.paid_from_account_id))?,
            ..Fact::default()
        });
        detail_items.push(Fact {
            title: "Supplier advance account",
            value: AccountName::label(&self.account_label(p.prepayment_account_id))?,
            ..Fact::default()
        });
        if let Some(r) = p.reference.as_deref().filter(|s| !s.is_empty()) {
            detail_items.push(f::fact("Reference", r));
        }
        if let Some(d) = p.description.as_deref().filter(|s| !s.is_empty()) {
            detail_items.push(f::fact("Description", d));
        }
        let facts = render(Facts {
            id: "payables-advance-facts",
            items: detail_items,
        })?;

        let mut summary_items = vec![
            Fact {
                title: "Status",
                value: advance_status(&p.status)?,
                ..Fact::default()
            },
            f::fact("Remaining", &remaining_text),
            Fact {
                title: "Journal entry",
                value: EntryLink::named(p.entry_id, &format!("Advance #{}", p.prepayment_number))?,
                ..Fact::default()
            },
            Fact {
                title: "Recorded by",
                value: f::actor_at(
                    &display,
                    &people,
                    Some(p.recorded_by_user_id),
                    p.recorded_by_impersonator_id,
                    Some(&p.recorded_at),
                    "payables-advance-created-at",
                    " · ",
                )?,
                ..Fact::default()
            },
        ];
        if let Some(rev) = &p.reversal {
            summary_items.push(f::fact(
                "Reversed on",
                &dates::display_text(&rev.reversal_date),
            ));
            summary_items.push(f::fact("Reversal reason", &rev.reason));
            summary_items.push(Fact {
                title: "Reversal journal",
                value: EntryLink::named(
                    rev.entry_id,
                    &format!("Reversal of advance #{}", p.prepayment_number),
                )?,
                ..Fact::default()
            });
            summary_items.push(Fact {
                title: "Reversed by",
                value: f::actor_at(
                    &display,
                    &people,
                    Some(rev.reversed_by_user_id),
                    rev.reversed_by_impersonator_id,
                    Some(&rev.reversed_at),
                    "payables-advance-reversed-at",
                    " · ",
                )?,
                ..Fact::default()
            });
        }

        let allocations = self.render_allocations(p, txn_units)?;
        let title = format!("Advance #{}", p.prepayment_number);
        let dialog = self.render_dialog(p, txn_units)?;

        View {
            flash,
            title_actions: advance_status(&p.status)?,
            subtitle: format!("Supplier advance to {}", p.party_name),
            actions: self.header_actions(p, &title)?,
            layout: DocumentLayout::render(
                "payables-advance-layout",
                render(Sections { facts, allocations })?,
                render(Summary {
                    facts: render(Facts {
                        id: "payables-advance-summary",
                        items: summary_items,
                    })?,
                })?,
            )?,
            title,
            dialog,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    fn render_allocations(&self, p: &Prepayment, txn_units: Option<MinorUnits>) -> Result<Html> {
        let mut rows = Vec::with_capacity(p.allocations.len());
        for a in &p.allocations {
            rows.push(self.allocation_row(p, a, txn_units)?);
        }
        let mut table = FlexTable::new(
            &self.allocations_cols.id,
            self.allocations_cols.flex_columns(),
            rows,
        )
        .phone_columns(&["bills", "amount", "status"]);
        table.event = "allocations_grid";
        table.caption = "Allocations to bills";
        table.framed = false;
        table.zoom = self.allocations_cols.zoom;
        table.suggestions = self.allocations_cols.flex_suggestions();
        table.add_query = &self.allocations_cols.add_query;
        table.empty = Some(TableEmpty::Content(Html::text(
            "No allocations yet. Allocate this advance to posted bills of the same supplier and currency.",
        )));
        render(table)
    }

    fn allocation_row(
        &self,
        p: &Prepayment,
        a: &PrepaymentAllocation,
        txn_units: Option<MinorUnits>,
    ) -> Result<FlexRow> {
        let mut bills_html = Html::EMPTY;
        for (idx, line) in a.lines.iter().enumerate() {
            if idx > 0 {
                bills_html.push(&Html::text(", "));
            }
            let label = match self.bills.get(&line.document_id) {
                Some(doc) => format!(
                    "Bill {} ({})",
                    f::number(doc.document_number),
                    fx::display_amount(line.amount, txn_units)
                ),
                None => format!(
                    "Bill #{} ({})",
                    line.document_id,
                    fx::display_amount(line.amount, txn_units)
                ),
            };
            bills_html.push(&render(BillLink {
                id: line.document_id,
                text: label,
            })?);
        }
        let amount = fx::format_amount_pair(
            a.amount,
            txn_units,
            &p.currency_code,
            a.functional_advance_amount,
            self.book_units,
            &p.book_currency_code,
            true,
        );
        let fx_text = if a.realized_fx_gain_loss.is_zero() {
            "—".to_owned()
        } else {
            fx::format_fx_gain_loss(
                a.realized_fx_gain_loss,
                self.book_units,
                &p.book_currency_code,
            )
        };
        let status_html = if a.reversal.is_some() {
            f::badge("Reversed", BadgeKind::Danger, true)?
        } else {
            f::badge("Active", BadgeKind::Success, true)?
        };
        let action_html = if self.can_post && a.reversal.is_none() {
            let mut btn = IconButton::new("arrow-uturn-left", "Reverse allocation");
            let id_str = format!("payables-advance-alloc-reverse-{}", a.id);
            let val_str = a.id.to_string();
            btn.id = &id_str;
            btn.event = "open_reverse_allocation";
            btn.name = "allocation_id";
            btn.value = &val_str;
            btn.title = "Reverse allocation";
            render(btn)?
        } else {
            Html::EMPTY
        };
        let mut row = FlexRow::new(a.id.to_string());
        row.dom_id = Some(format!("payables-advance-allocation-{}", a.id));
        Ok(row
            .cell("number", Cell::text(format!("#{}", a.allocation_number)))
            .cell("date", Cell::text(dates::display_text(&a.allocation_date)))
            .slot("bills", bills_html)
            .slot("amount", render(Tabular { text: amount })?)
            .slot("fx", render(Tabular { text: fx_text })?)
            .slot(
                "entry",
                EntryLink::named(a.entry_id, &format!("Allocation #{}", a.allocation_number))?,
            )
            .slot("status", status_html)
            .slot("actions", action_html))
    }

    fn header_actions(&self, p: &Prepayment, subject: &str) -> Result<Html> {
        let here = format!("{ADVANCES}/{}", p.id);
        let mut items = Vec::new();
        let primary = if self.can_post && p.reversal.is_none() && p.remaining_amount.is_positive() {
            Some(render(Button {
                id: "payables-advance-allocate-open",
                button_type: "button",
                event: "open_allocate",
                variant: ButtonVariant::Primary,
                body: Html::text("Allocate to bills"),
                ..Button::default()
            })?)
        } else {
            None
        };
        if self.can_post && p.reversal.is_none() && p.remaining_amount == p.amount {
            items.push(RecordAction::here(
                "arrow-uturn-left",
                "Reverse advance",
                &here,
                "reverse",
            ));
        }
        RecordActions::render(
            render(BackLink {
                href: &format!("{PAYMENTS}?tab=advances"),
                id: "payables-advance-back",
                title: "Back to supplier advances",
                ..BackLink::default()
            })?,
            "payables-advance-actions",
            subject,
            items,
            primary,
        )
    }

    fn bill_short_label(&self, doc_id: i64) -> String {
        if let Some(b) = self.open_bills.iter().find(|b| b.id == doc_id) {
            format!("Bill {}", f::number(b.number))
        } else if let Some(d) = self.bills.get(&doc_id) {
            format!("Bill {}", f::number(d.document_number))
        } else {
            format!("Bill #{doc_id}")
        }
    }

    fn render_dialog(&self, p: &Prepayment, txn_units: Option<MinorUnits>) -> Result<Option<Html>> {
        let Some(dialog) = &self.dialog else {
            return Ok(None);
        };
        let html = match dialog {
            Dialog::Allocate {
                allocation_date,
                reference,
                description,
                amounts,
                doc_ids,
                errors,
                notice,
            } => {
                let mut body = Html::EMPTY;
                if let Some(n) = notice {
                    body.push(&render(Alert {
                        id: "payables-advance-alloc-notice",
                        kind: StatusKind::Error,
                        class: "mb-3",
                        body: Html::text(n),
                    })?);
                }
                let field_err = |k: &str, label: &str| -> Vec<String> {
                    errors
                        .get(k)
                        .into_iter()
                        .flatten()
                        .map(|m| error_sentence(label, m))
                        .collect()
                };
                let mut summary = ErrorSummary::new("payables-advance-alloc-errors");
                let mut has_summary = false;
                for (path, msgs) in errors {
                    let (el, label): (String, String) = match path.as_str() {
                        "base" => continue,
                        "allocation_date" => (
                            "payables-advance-alloc-date".into(),
                            "Allocation date".into(),
                        ),
                        "allocations" => ("payables-advance-alloc-bills".into(), "Allocations".into()),
                        "prepayment_id" => ("payables-advance-alloc-bills".into(), "Advance".into()),
                        "reference" => (
                            "payables-advance-alloc-reference".into(),
                            "Reference".into(),
                        ),
                        "description" => (
                            "payables-advance-alloc-description".into(),
                            "Description".into(),
                        ),
                        other => {
                            if let Some((idx_str, field)) =
                                other.strip_prefix("allocations.").and_then(|r| r.split_once('.'))
                            {
                                if let Some(&doc_id) =
                                    idx_str.parse::<usize>().ok().and_then(|i| doc_ids.get(i))
                                {
                                    let bill_short = self.bill_short_label(doc_id);
                                    let label = if field == "amount" {
                                        format!("Amount for {bill_short}")
                                    } else {
                                        bill_short
                                    };
                                    (format!("payables-advance-alloc-bill-{doc_id}"), label)
                                } else {
                                    ("payables-advance-alloc-bills".into(), "Allocations".into())
                                }
                            } else {
                                ("payables-advance-alloc-bills".into(), "Allocations".into())
                            }
                        }
                    };
                    for m in msgs {
                        summary.push(el.as_str(), error_sentence(&label, m));
                        has_summary = true;
                    }
                }
                if has_summary {
                    body.push(&render(summary)?);
                }
                if let Some(base) = errors.get("base") {
                    body.push(&render(Alert {
                        id: "payables-advance-alloc-base-error",
                        kind: StatusKind::Error,
                        class: "mb-3",
                        body: Html::text(&base.join(" ")),
                    })?);
                }
                let rem_display = format!(
                    "Remaining to allocate: {} {}",
                    fx::display_amount(p.remaining_amount, txn_units),
                    p.currency_code
                );
                body.push(&render(Alert {
                    id: "payables-advance-alloc-remaining",
                    kind: StatusKind::Info,
                    class: "mb-3",
                    body: Html::text(&rem_display),
                })?);

                if self.open_bills.is_empty() {
                    body.push(&render(Alert {
                        id: "payables-advance-alloc-no-bills",
                        kind: StatusKind::Warning,
                        class: "mb-3",
                        body: Html::text(&format!(
                            "No open posted {} bills found for {}.",
                            p.currency_code, p.party_name
                        )),
                    })?);
                    let close = render(Button {
                        id: "payables-advance-alloc-close",
                        button_type: "button",
                        event: "close_dialog",
                        body: Html::text("Close"),
                        ..Button::default()
                    })?;
                    return Ok(Some(render(Modal {
                        id: "advance-allocate-modal",
                        title: &format!("Allocate advance #{}", p.prepayment_number),
                        description: &format!("Apply open balance to {} bills.", p.party_name),
                        cancel_event: "close_dialog",
                        width: ModalWidth::Wide,
                        body: render(ModalBodyWithActions {
                            body,
                            actions: f::actions(close)?,
                        })?,
                        ..Modal::default()
                    })?));
                }

                body.push(&render(
                    Field::in_form("alloc", "allocation_date")
                        .id("payables-advance-alloc-date")
                        .label("Allocation date")
                        .kind(InputKind::Date)
                        .value(allocation_date)
                        .required()
                        .errors(field_err("allocation_date", "Allocation date")),
                )?);
                let mut bill_fields = Html::EMPTY;
                for b in &self.open_bills {
                    let val = amounts.get(&b.id).map(String::as_str).unwrap_or("");
                    let bill_short = format!("Bill {}", f::number(b.number));
                    let bill_label = format!(
                        "{}{} — issued {} (outstanding {} {})",
                        bill_short,
                        b.party_number
                            .as_deref()
                            .map(|n| format!(" ({n})"))
                            .unwrap_or_default(),
                        dates::display(b.issue_date),
                        fx::display_amount(b.outstanding, txn_units),
                        p.currency_code,
                    );
                    let mut bill_errors = Vec::new();
                    for (idx, &doc_id) in doc_ids.iter().enumerate() {
                        if doc_id == b.id {
                            bill_errors.extend(field_err(
                                &format!("allocations.{idx}.amount"),
                                &format!("Amount for {bill_short}"),
                            ));
                            bill_errors.extend(field_err(
                                &format!("allocations.{idx}.document_id"),
                                &bill_short,
                            ));
                        }
                    }
                    bill_fields.push(&render(
                        Field::in_form("alloc", &format!("bill_{}", b.id))
                            .id(format!("payables-advance-alloc-bill-{}", b.id))
                            .label(&bill_label)
                            .value(val)
                            .placeholder("0.00")
                            .attr("inputmode", "decimal")
                            .errors(bill_errors),
                    )?);
                }
                body.push(&render(BillsGroup {
                    id: "payables-advance-alloc-bills",
                    fields: bill_fields,
                })?);
                body.push(&render(
                    Field::in_form("alloc", "reference")
                        .id("payables-advance-alloc-reference")
                        .label("Reference")
                        .value(reference)
                        .attr("maxlength", "100")
                        .errors(field_err("reference", "Reference")),
                )?);
                body.push(&render(
                    Field::in_form("alloc", "description")
                        .id("payables-advance-alloc-description")
                        .label("Description")
                        .value(description)
                        .attr("maxlength", "500")
                        .errors(field_err("description", "Description")),
                )?);

                let mut actions = render(Button {
                    id: "payables-advance-alloc-cancel",
                    button_type: "button",
                    event: "close_dialog",
                    body: Html::text("Cancel"),
                    ..Button::default()
                })?;
                actions.push(&render(Button {
                    id: "payables-advance-alloc-save",
                    button_type: "submit",
                    variant: ButtonVariant::Primary,
                    working: "Allocating…",
                    body: Html::text("Allocate"),
                    ..Button::default()
                })?);
                render(Modal {
                    id: "advance-allocate-modal",
                    title: &format!("Allocate advance #{}", p.prepayment_number),
                    description: &format!(
                        "Apply open balance to posted {} bills for {}.",
                        p.currency_code, p.party_name
                    ),
                    cancel_event: "close_dialog",
                    width: ModalWidth::Wide,
                    body: Form {
                        id: "payables-advance-alloc-form",
                        event: "alloc_form_edit",
                        change: true,
                        class: "mt-4",
                        body,
                        actions: f::actions(actions)?,
                    }
                    .submit_event("save_advance_allocation")
                    .map_err(|_| Error::Internal)?,
                    ..Modal::default()
                })?
            }
            Dialog::ReverseAdvance {
                reversal_date,
                reason,
                errors,
                notice,
            } => self.render_reverse_modal(
                "advance-reverse-modal",
                &format!("Reverse advance #{}", p.prepayment_number),
                "Reverse this unallocated supplier advance and its journal entry.",
                "reverse_advance",
                reversal_date,
                reason,
                errors,
                notice.as_deref(),
            )?,
            Dialog::ReverseAllocation {
                allocation_number,
                reversal_date,
                reason,
                errors,
                notice,
                ..
            } => self.render_reverse_modal(
                "advance-alloc-reverse-modal",
                &format!("Reverse allocation #{allocation_number}"),
                "Reverse this allocation and restore both the advance balance and the bill balance.",
                "reverse_advance_allocation",
                reversal_date,
                reason,
                errors,
                notice.as_deref(),
            )?,
        };
        Ok(Some(html))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_reverse_modal(
        &self,
        modal_id: &str,
        title: &str,
        description: &str,
        submit_event: &str,
        reversal_date: &str,
        reason: &str,
        errors: &BTreeMap<String, Vec<String>>,
        notice: Option<&str>,
    ) -> Result<Html> {
        let mut body = Html::EMPTY;
        if let Some(n) = notice {
            body.push(&render(Alert {
                id: &format!("{modal_id}-notice"),
                kind: StatusKind::Error,
                class: "mb-3",
                body: Html::text(n),
            })?);
        }
        if let Some(base) = errors.get("base") {
            body.push(&render(Alert {
                id: &format!("{modal_id}-base"),
                kind: StatusKind::Error,
                class: "mb-3",
                body: Html::text(&base.join(" ")),
            })?);
        }
        let field_err = |k: &str, label: &str| -> Vec<String> {
            errors
                .get(k)
                .into_iter()
                .flatten()
                .map(|m| error_sentence(label, m))
                .collect()
        };
        body.push(&render(
            Field::in_form("rev", "reversal_date")
                .id(format!("{modal_id}-date"))
                .label("Reversal date")
                .kind(InputKind::Date)
                .value(reversal_date)
                .required()
                .errors(field_err("reversal_date", "Reversal date")),
        )?);
        body.push(&render(
            Field::in_form("rev", "reason")
                .id(format!("{modal_id}-reason"))
                .label("Reason")
                .value(reason)
                .required()
                .attr("maxlength", "500")
                .errors(field_err("reason", "Reason")),
        )?);
        let mut actions = render(Button {
            id: &format!("{modal_id}-cancel"),
            button_type: "button",
            event: "close_dialog",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: &format!("{modal_id}-confirm"),
            button_type: "submit",
            variant: ButtonVariant::Danger,
            working: "Reversing…",
            body: Html::text("Reverse"),
            ..Button::default()
        })?);
        render(Modal {
            id: modal_id,
            title,
            description,
            cancel_event: "close_dialog",
            width: ModalWidth::Narrow,
            body: Form {
                id: &format!("{modal_id}-form"),
                event: "rev_form_edit",
                change: true,
                class: "mt-4",
                body,
                actions: f::actions(actions)?,
            }
            .submit_event(submit_event)
            .map_err(|_| Error::Internal)?,
            ..Modal::default()
        })
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<bool> {
        let event = v["type"].as_str().ok_or(Error::Invalid)?;
        self.flash = None;
        match event {
            "clear-flash" => Ok(false),
            "open_allocate" => {
                self.open_dialog(db, scope, "allocate", None).await?;
                Ok(false)
            }
            "open_reverse_allocation" => {
                let aid = v["value"]
                    .as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .or_else(|| v["allocation_id"].as_str().and_then(|s| s.parse().ok()));
                self.open_dialog(db, scope, "reverse_allocation", aid)
                    .await?;
                Ok(false)
            }
            "close_dialog" => {
                self.dialog = None;
                Ok(false)
            }
            "allocations_grid" => {
                self.allocations_cols.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                Ok(false)
            }
            "alloc_form_edit" => {
                let values = read_prefixed(v, "alloc");
                if let Some(Dialog::Allocate {
                    allocation_date,
                    reference,
                    description,
                    amounts,
                    ..
                }) = &mut self.dialog
                {
                    if let Some(d) = values.get("allocation_date") {
                        *allocation_date = d.clone();
                    }
                    if let Some(r) = values.get("reference") {
                        *reference = r.clone();
                    }
                    if let Some(desc) = values.get("description") {
                        *description = desc.clone();
                    }
                    for (k, val) in &values {
                        if let Some(id) =
                            k.strip_prefix("bill_").and_then(|s| s.parse::<i64>().ok())
                        {
                            amounts.insert(id, val.clone());
                        }
                    }
                }
                Ok(false)
            }
            "rev_form_edit" => {
                let values = read_prefixed(v, "rev");
                if let Some(
                    Dialog::ReverseAdvance {
                        reversal_date,
                        reason,
                        ..
                    }
                    | Dialog::ReverseAllocation {
                        reversal_date,
                        reason,
                        ..
                    },
                ) = &mut self.dialog
                {
                    if let Some(d) = values.get("reversal_date") {
                        *reversal_date = d.clone();
                    }
                    if let Some(r) = values.get("reason") {
                        *reason = r.clone();
                    }
                }
                Ok(false)
            }
            "save_advance_allocation" => {
                let Some(company) = company(scope) else {
                    return Ok(false);
                };
                let values = read_prefixed(v, "alloc");
                let mut alloc_lines = Vec::new();
                let mut date = String::new();
                let mut reference = String::new();
                let mut description = String::new();
                if let Some(Dialog::Allocate {
                    allocation_date,
                    reference: ref_val,
                    description: desc_val,
                    amounts,
                    doc_ids,
                    errors,
                    notice,
                }) = &mut self.dialog
                {
                    errors.clear();
                    doc_ids.clear();
                    *notice = None;
                    if let Some(d) = values.get("allocation_date") {
                        *allocation_date = d.clone();
                    }
                    if let Some(r) = values.get("reference") {
                        *ref_val = r.clone();
                    }
                    if let Some(desc) = values.get("description") {
                        *desc_val = desc.clone();
                    }
                    for (k, val) in &values {
                        if let Some(id) =
                            k.strip_prefix("bill_").and_then(|s| s.parse::<i64>().ok())
                        {
                            amounts.insert(id, val.clone());
                        }
                    }
                    date = allocation_date.trim().to_owned();
                    reference = ref_val.trim().to_owned();
                    description = desc_val.trim().to_owned();
                    for (doc_id, amt) in amounts.iter() {
                        let trimmed = amt.trim();
                        if !trimmed.is_empty() && trimmed != "0" && trimmed != "0.00" {
                            doc_ids.push(*doc_id);
                            alloc_lines.push(json!({
                                "document_id": doc_id,
                                "amount": trimmed,
                            }));
                        }
                    }
                }
                let mut input = json!({
                    "company_id": company,
                    "prepayment_id": self.id,
                    "allocation_date": date,
                    "allocations": alloc_lines,
                });
                if !reference.is_empty() {
                    input["reference"] = json!(reference);
                }
                if !description.is_empty() {
                    input["description"] = json!(description);
                }
                match self
                    .pages
                    .write(
                        db,
                        scope,
                        credential,
                        "save_advance_allocation",
                        "finance.payables.prepayment.allocate",
                        input,
                    )
                    .await?
                {
                    Written::Done(_) => {
                        self.dialog = None;
                        self.flash = Some((StatusKind::Success, "Advance allocated.".into()));
                        Ok(true)
                    }
                    Written::Fields(fields) => {
                        if let Some(Dialog::Allocate { errors, .. }) = &mut self.dialog {
                            *errors = fields;
                        }
                        Ok(false)
                    }
                    Written::Forbidden => {
                        if let Some(Dialog::Allocate { notice, .. }) = &mut self.dialog {
                            *notice = Some("You do not have permission to do that.".into());
                        }
                        Ok(false)
                    }
                    Written::Changed => {
                        if let Some(Dialog::Allocate { notice, .. }) = &mut self.dialog {
                            *notice =
                                Some("Nothing was changed. Reload the page and try again.".into());
                        }
                        Ok(false)
                    }
                }
            }
            "reverse_advance" => {
                let Some(company) = company(scope) else {
                    return Ok(false);
                };
                let values = read_prefixed(v, "rev");
                let mut date = String::new();
                let mut reason = String::new();
                if let Some(Dialog::ReverseAdvance {
                    reversal_date,
                    reason: reason_val,
                    errors,
                    notice,
                }) = &mut self.dialog
                {
                    errors.clear();
                    *notice = None;
                    if let Some(d) = values.get("reversal_date") {
                        *reversal_date = d.clone();
                    }
                    if let Some(r) = values.get("reason") {
                        *reason_val = r.clone();
                    }
                    date = reversal_date.trim().to_owned();
                    reason = reason_val.trim().to_owned();
                }
                match self
                    .pages
                    .write(
                        db,
                        scope,
                        credential,
                        "reverse_advance",
                        "finance.payables.prepayment.reverse",
                        json!({
                            "company_id": company,
                            "prepayment_id": self.id,
                            "reversal_date": date,
                            "reason": reason,
                        }),
                    )
                    .await?
                {
                    Written::Done(_) => {
                        self.dialog = None;
                        self.flash = Some((StatusKind::Success, "Advance reversed.".into()));
                        Ok(true)
                    }
                    Written::Fields(fields) => {
                        if let Some(Dialog::ReverseAdvance { errors, .. }) = &mut self.dialog {
                            *errors = fields;
                        }
                        Ok(false)
                    }
                    Written::Forbidden => {
                        if let Some(Dialog::ReverseAdvance { notice, .. }) = &mut self.dialog {
                            *notice = Some("You do not have permission to do that.".into());
                        }
                        Ok(false)
                    }
                    Written::Changed => {
                        if let Some(Dialog::ReverseAdvance { notice, .. }) = &mut self.dialog {
                            *notice =
                                Some("Nothing was changed. Reload the page and try again.".into());
                        }
                        Ok(false)
                    }
                }
            }
            "reverse_advance_allocation" => {
                let Some(company) = company(scope) else {
                    return Ok(false);
                };
                let values = read_prefixed(v, "rev");
                let mut alloc_id = 0_i64;
                let mut date = String::new();
                let mut reason = String::new();
                if let Some(Dialog::ReverseAllocation {
                    allocation_id,
                    reversal_date,
                    reason: reason_val,
                    errors,
                    notice,
                    ..
                }) = &mut self.dialog
                {
                    errors.clear();
                    *notice = None;
                    alloc_id = *allocation_id;
                    if let Some(d) = values.get("reversal_date") {
                        *reversal_date = d.clone();
                    }
                    if let Some(r) = values.get("reason") {
                        *reason_val = r.clone();
                    }
                    date = reversal_date.trim().to_owned();
                    reason = reason_val.trim().to_owned();
                }
                match self
                    .pages
                    .write(
                        db,
                        scope,
                        credential,
                        "reverse_advance_allocation",
                        "finance.payables.prepayment.allocation.reverse",
                        json!({
                            "company_id": company,
                            "allocation_id": alloc_id,
                            "reversal_date": date,
                            "reason": reason,
                        }),
                    )
                    .await?
                {
                    Written::Done(_) => {
                        self.dialog = None;
                        self.flash = Some((StatusKind::Success, "Allocation reversed.".into()));
                        Ok(true)
                    }
                    Written::Fields(fields) => {
                        if let Some(Dialog::ReverseAllocation { errors, .. }) = &mut self.dialog {
                            *errors = fields;
                        }
                        Ok(false)
                    }
                    Written::Forbidden => {
                        if let Some(Dialog::ReverseAllocation { notice, .. }) = &mut self.dialog {
                            *notice = Some("You do not have permission to do that.".into());
                        }
                        Ok(false)
                    }
                    Written::Changed => {
                        if let Some(Dialog::ReverseAllocation { notice, .. }) = &mut self.dialog {
                            *notice =
                                Some("Nothing was changed. Reload the page and try again.".into());
                        }
                        Ok(false)
                    }
                }
            }
            _ => Err(Error::Invalid),
        }
    }
}

/// Reads all `prefix[key]` keys from a live event without a 64-field ceiling.
fn read_prefixed(v: &Value, prefix: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let head = format!("{prefix}[");
    if let Some(obj) = v.as_object() {
        for (k, val) in obj {
            if let Some(rest) = k.strip_prefix(&head).and_then(|s| s.strip_suffix(']')) {
                if let Some(s) = val.as_str() {
                    out.insert(rest.to_owned(), s.to_owned());
                }
            }
        }
    }
    out
}

impl LiveState<Scope, Error> for AdvancePage {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let reload = match r.input {
                LiveInput::Refresh => true,
                LiveInput::Params(values) => {
                    self.requested = RecordActions::requested(values);
                    true
                }
                LiveInput::Event(v) => self.event(r.db, r.scope, r.credential, v).await?,
            };
            if reload {
                self.reload(r.db, r.scope).await?;
            }
            self.open_requested(r.db, r.scope).await?;
            Ok(LiveBody {
                html: self.body(r.db, r.scope).await?,
                ..LiveBody::default()
            })
        })
    }

    fn panels(&self) -> Vec<PanelSpec> {
        if self.prepayment.is_none() {
            return vec![];
        }
        vec![PanelSpec {
            id: "payables-advance-attachments".into(),
            embed: bilibi_finance_attachments::PANEL_EMBED.into(),
            path: [
                ("panel".into(), "payables-advance-attachments".into()),
                ("source".into(), PREPAYMENT_SOURCE.into()),
                ("document".into(), self.id.to_string()),
            ]
            .into(),
            query: HashMap::new(),
        }]
    }
}

#[derive(Template)]
#[template(path = "payment.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    title_actions: Html,
    title: String,
    subtitle: String,
    actions: Html,
    layout: Html,
    dialog: Option<Html>,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% call ui::card(id="payables-advance-details", role="region", labelledby="payables-advance-details-heading") %}{% call ui::section_heading(id="payables-advance-details-heading", title="Advance") %}{% endcall %}{{ facts|safe }}{% endcall %}{% call ui::card(id="payables-advance-allocations", inner_class="p-0", role="region", labelledby="payables-advance-allocations-heading") %}{% call ui::section_heading(id="payables-advance-allocations-heading", title="Allocations", class="p-5 pb-0") %}{% endcall %}{{ allocations|safe }}{% endcall %}"#,
    ext = "html"
)]
struct Sections {
    facts: Html,
    allocations: Html,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% call ui::card(id="payables-advance-summary-card", role="region", labelledby="payables-advance-summary-heading") %}{% call ui::section_heading(id="payables-advance-summary-heading", title="Summary") %}{% endcall %}{{ facts|safe }}{% endcall %}<div id="payables-advance-attachments-slot" data-live-ignore><div id="payables-advance-attachments"></div></div>"#,
    ext = "html"
)]
struct Summary {
    facts: Html,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% import "feedback.html" as feedback %}{% call feedback::flash_group(messages=flash) %}{% endcall %}{% call ui::page(id="payables-advance", variant=bilibi_ui::PageVariant::Detail) %}{{ missing|safe }}{% endcall %}"#,
    ext = "html"
)]
struct Missing<'a> {
    flash: FlashMap<'a>,
    missing: Html,
}

#[derive(Template)]
#[template(
    source = r#"<a href="/finance/payables/bills/{{ id }}" class="text-action hover:underline">{{ text }}</a>"#,
    ext = "html"
)]
struct BillLink {
    id: i64,
    text: String,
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
    source = r#"<div id="{{ id }}" class="space-y-3">{{ fields|safe }}</div>"#,
    ext = "html"
)]
struct BillsGroup {
    id: &'static str,
    fields: Html,
}

#[derive(Template)]
#[template(
    source = r#"<div class="mt-4">{{ body|safe }}<div class="mt-4">{{ actions|safe }}</div></div>"#,
    ext = "html"
)]
struct ModalBodyWithActions {
    body: Html,
    actions: Html,
}
