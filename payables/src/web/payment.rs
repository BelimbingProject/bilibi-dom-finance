//! One payment request: what was asked, who decided, the payment it became and
//! its reversal. The decisions are the contracts the agent doors call:
//! someone other than the submitter approves (or rejects with a reason), and
//! a posted payment is reversed by date.
use super::payment_dialog::{dialog_view, Dialog};
use super::{company, format as f, render, Pages, Written, PAYMENTS};
use crate::{Document, Payment, PaymentRequest, PAYMENT_SOURCE, POST_PAYMENTS};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{
    bottom_panels, header_panels, resolve_panels, Account, DocumentLayout, EntryLink, MinorUnits,
    MountedPanel, RecordAction, RecordActions, RecordPanel,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    params, Alert, BackLink, BuiltinColumn, ButtonVariant, Cell, EmptyState, Facts, FlashMap,
    FlexRow, FlexTable, Html, ListColumns, StatusKind, NO_FLASH,
};
use serde_json::{json, Value};
use std::collections::HashMap;

const HEADER_ACTION_SLOT: &str = "record.payables_payment.actions";

pub(super) struct Request {
    pages: Pages,
    id: i64,
    posted_id: Option<i64>,
    request: Option<PaymentRequest>,
    payment: Option<Payment>,
    reversal: Option<Payment>,
    batch_link: Option<crate::PaymentBatchLink>,
    supplier_issues: Vec<crate::supplier_issues::BillSupplierIssue>,
    bills: HashMap<i64, Document>,
    accounts: Vec<Account>,
    units: Option<MinorUnits>,
    pay_units: Option<MinorUnits>,
    can_decide: bool,
    /// The reader requested this payment, or recorded or approved a bill it
    /// pays, so the ledger would refuse their approval: the page says who it
    /// waits for instead of offering Approve.
    awaits_someone_else: bool,
    takes_three: bool,
    can_change_approval: bool,
    dialog: Option<Dialog>,
    reason: String,
    date: String,
    description: String,
    flash: Option<(StatusKind, String)>,
    /// The dialog an address asked for (`?do=reject`, `?do=reverse`).
    requested: Option<String>,
    allocations: ListColumns,
    available_panels: Vec<RecordPanel>,
    panels: Vec<MountedPanel>,
}

impl Request {
    pub(super) fn new(
        pages: Pages,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        let available_panels = pages.panels.clone();
        let key = path.get("id").map(String::as_str);
        Ok(Self {
            pages,
            id: params::positive_id(key).unwrap_or(0),
            posted_id: params::positive_id(key.and_then(|k| k.strip_prefix("posted-"))),
            request: None,
            payment: None,
            reversal: None,
            batch_link: None,
            supplier_issues: Vec::new(),
            bills: HashMap::new(),
            accounts: vec![],
            units: None,
            pay_units: None,
            can_decide: false,
            awaits_someone_else: false,
            takes_three: false,
            can_change_approval: false,
            dialog: None,
            reason: String::new(),
            date: String::new(),
            description: String::new(),
            flash: None,
            requested: bilibi_finance_ledger::RecordActions::requested(query),
            available_panels,
            panels: Vec::new(),
            allocations: ListColumns::mount(
                "payables-payment-allocations-table",
                [
                    ("number", "#"),
                    ("bill", "Bill"),
                    ("party_number", "Supplier's number"),
                    ("amount", "Paid"),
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
                .collect(),
            )
            .map_err(|_| Error::Internal)?,
        })
    }

    pub(super) async fn reload(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        self.can_decide = self.pages.allowed(db, scope, POST_PAYMENTS).await?;
        self.request = None;
        self.payment = None;
        self.reversal = None;
        self.batch_link = None;
        self.supplier_issues.clear();
        self.bills.clear();
        self.panels.clear();
        self.awaits_someone_else = false;
        self.takes_three = false;
        let Some(company) = company(scope) else {
            return Ok(());
        };
        // A journal names the posted payment. Only a request ID may reach
        // the page's decisions, attachments and panels.
        if let Some(payment_id) = self.posted_id {
            let Ok(payment) = self
                .pages
                .contracts
                .read(
                    db,
                    scope,
                    "finance.payables.payment.get",
                    &json!({"company_id": company, "payment_id": payment_id}),
                )
                .await
            else {
                return Ok(());
            };
            self.id = payment["result"]["request_id"]
                .as_i64()
                .ok_or(Error::Invalid)?;
            self.posted_id = None;
        }
        self.awaits_someone_else = self
            .pages
            .payables
            .payment_awaits_someone_else(db, scope, company, self.id)
            .await
            .unwrap_or(false);
        self.takes_three = self
            .pages
            .payables
            .payment_takes_three(db, scope, company)
            .await
            .unwrap_or(false);
        self.can_change_approval = self.awaits_someone_else
            && self
                .pages
                .allowed(db, scope, bilibi_finance_ledger::MANAGE_DUTY_SEPARATION)
                .await?;
        self.request = self
            .pages
            .payables
            .get_payment_request(db, scope, company, self.id)
            .await
            .ok();
        let Some(request) = &self.request else {
            return Ok(());
        };
        if let Ok(mut answer) = self
            .pages
            .contracts
            .read(
                db,
                scope,
                "finance.payables.payment_request.get",
                &json!({"company_id": company, "request_id": request.id}),
            )
            .await
        {
            if answer["result"]["supplier_issues"].is_array() {
                self.supplier_issues =
                    serde_json::from_value(answer["result"]["supplier_issues"].take())
                        .unwrap_or_default();
            }
        }
        if let Some(id) = request.decision.as_ref().and_then(|d| d.payment_id) {
            self.payment = self
                .pages
                .payables
                .get_payment(db, scope, company, id)
                .await
                .ok();
        }
        if let Some(id) = self.payment.as_ref().and_then(|p| p.reversed_by_payment_id) {
            self.reversal = self
                .pages
                .payables
                .get_payment(db, scope, company, id)
                .await
                .ok();
        }
        self.batch_link = self
            .pages
            .payables
            .batch_links_for_requests(db, scope, company, &[request.id])
            .await
            .ok()
            .and_then(|mut links| links.remove(&request.id));
        for a in &request.allocations {
            if let Ok(d) = self
                .pages
                .payables
                .get_document(db, scope, company, a.document_id)
                .await
            {
                self.bills.insert(d.id, d);
            }
        }
        let book = self.pages.book_currency(db, scope).await;
        self.units = book.as_ref().map(|b| b.minor_units);
        let units_map = self.pages.units_map(db, scope, book.as_ref()).await;
        self.pay_units = super::fx::minor_units_for(&units_map, self.units, &request.currency_code);
        self.accounts = self
            .pages
            .ledger
            .list_accounts(db, scope, company)
            .await
            .unwrap_or_default();
        self.allocations
            .load(&request.allocations, |a| a.line_number.to_string());
        if let Some(req) = &self.request {
            let payment_id = self
                .payment
                .as_ref()
                .map(|p| p.id.to_string())
                .or_else(|| {
                    req.decision
                        .as_ref()
                        .and_then(|d| d.payment_id)
                        .map(|id| id.to_string())
                })
                .unwrap_or_default();
            let fields = [
                ("id", req.id.to_string()),
                ("status", req.status.clone()),
                ("payment_id", payment_id),
            ];
            self.panels = resolve_panels(db, scope, &self.available_panels, &fields).await?;
        }
        Ok(())
    }

    /// Opens the dialog an address asked for, as its menu item's link does.
    pub(super) async fn open_requested(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        if let Some(action) = self.requested.take() {
            if matches!(action.as_str(), "reject" | "reverse") && self.request.is_some() {
                self.event(
                    db,
                    scope,
                    "",
                    &json!({"type": "open_dialog", "dialog": action}),
                )
                .await?;
            }
        }
        Ok(())
    }

    fn heading(&self, r: &PaymentRequest) -> String {
        match &self.payment {
            Some(p) => format!("Payment #{}", p.payment_number),
            None => format!("Payment request #{}", r.request_number),
        }
    }

    pub(super) fn title(&self) -> Option<String> {
        self.request
            .as_ref()
            .map(|r| format!("{} to {}", self.heading(r), r.party_name))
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
        let Some(r) = &self.request else {
            let mut missing = EmptyState::missing(
                "Payment not found",
                "There is no such payment for this company, or it cannot be read with your current access.",
            );
            missing.id = "payables-payment-missing".into();
            missing.action = render(BackLink {
                href: PAYMENTS,
                id: "payables-payment-back",
                title: "Back to payments",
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
        let mut mentioned = vec![Some(r.submitted_by_user_id), r.submitted_by_impersonator_id];
        if let Some(d) = &r.decision {
            mentioned.extend([Some(d.actor_user_id), d.actor_impersonator_id]);
        }
        if let Some(re) = &self.reversal {
            mentioned.extend([Some(re.posted_by_user_id), re.posted_by_impersonator_id]);
        }
        let people = self.pages.people(db, scope, mentioned).await?;
        let account = self
            .accounts
            .iter()
            .find(|a| a.id == r.paid_from_account_id)
            .map_or_else(
                || "Account unavailable".into(),
                |a| format!("{} · {}", a.name, a.code),
            );
        let pay_units = self.pay_units.or(self.units);
        let is_foreign = r.currency_code != r.book_currency_code;
        let amount = super::fx::format_amount_pair(
            r.amount,
            pay_units,
            &r.currency_code,
            r.functional_amount,
            self.units,
            &r.book_currency_code,
            true,
        );
        let mut fact_items = vec![
            f::fact("Supplier", &r.party_name),
            f::fact(
                "Payment date",
                &bilibi_finance_ledger::dates::display(r.payment_date),
            ),
            bilibi_ui::Fact {
                title: "Paid from",
                value: bilibi_finance_ledger::AccountName::label(&account)?,
                ..bilibi_ui::Fact::default()
            },
            f::fact("Amount", &amount),
        ];
        let in_active_batch = self
            .batch_link
            .as_ref()
            .is_some_and(|l| matches!(l.item_status.as_str(), "pending" | "exported" | "accepted"));
        let can_toggle_already_paid = self.can_decide
            && !r.bank_review_resolved
            && !in_active_batch
            && (r.status == "submitted"
                || (r.status == "posted"
                    && self.payment.as_ref().is_some_and(|p| {
                        p.reversed_by_payment_id.is_none() && p.reverses_payment_id.is_none()
                    })));
        if r.needs_paid_review {
            let mut bank_check =
                Html::text("Check the bank statement before batching this payment.");
            bank_check.push(&Html::text(" "));
            bank_check.push(&render(bilibi_ui::ActionLink {
                href: "/finance/reconciliation",
                body: Html::text("Go to bank reconciliation"),
                ..bilibi_ui::ActionLink::default()
            })?);
            fact_items.push(bilibi_ui::Fact {
                title: "Bank check",
                value: bank_check,
                ..bilibi_ui::Fact::default()
            });
            if can_toggle_already_paid {
                let mut choices = Html::EMPTY;
                for (value, label) in [("true", "Already paid"), ("false", "Not paid")] {
                    choices.push(&render(bilibi_ui::Button {
                        id: &format!("payables-payment-bank-check-{value}"),
                        button_type: "button",
                        event: "toggle_already_paid",
                        data_key: value,
                        body: Html::text(label),
                        ..bilibi_ui::Button::default()
                    })?);
                }
                fact_items.push(bilibi_ui::Fact {
                    title: "Bank statement result",
                    value: f::actions(choices)?,
                    ..bilibi_ui::Fact::default()
                });
            }
        } else if r.bank_review_resolved {
            fact_items.push(f::fact(
                "Bank check",
                "Reconciled. Excluded from new payment batches.",
            ));
            if r.already_paid {
                fact_items.push(f::fact("Already paid", "Yes, outside a payment file"));
            }
        } else if can_toggle_already_paid {
            let toggle = render(bilibi_ui::Toggle {
                on: r.already_paid,
                label: "Already paid outside this file",
                id: "payables-payment-already-paid",
                event: "toggle_already_paid",
                name: "already_paid",
                value: if r.already_paid { "false" } else { "true" },
                ..bilibi_ui::Toggle::default()
            })?;
            fact_items.push(bilibi_ui::Fact {
                title: "Already paid",
                value: toggle,
                ..bilibi_ui::Fact::default()
            });
        } else if r.already_paid {
            fact_items.push(f::fact("Already paid", "Yes, outside a payment file"));
        } else if in_active_batch {
            fact_items.push(f::fact("Already paid", "No (in a payment batch)"));
        }
        if is_foreign {
            fact_items.push(f::fact(
                "Exchange rate",
                &super::fx::format_rate_pair(
                    r.exchange_rate,
                    &r.currency_code,
                    &r.book_currency_code,
                ),
            ));
            if let Some(p) = &self.payment {
                fact_items.push(f::fact(
                    "Realized FX",
                    &super::fx::format_fx_gain_loss(
                        p.realized_fx_gain_loss,
                        self.units,
                        &p.book_currency_code,
                    ),
                ));
            }
        }
        fact_items.push(f::fact("Reference", f::optional(&r.reference)));
        fact_items.push(f::fact("Description", f::optional(&r.description)));
        let facts = render(Facts {
            id: "payables-payment-facts",
            items: fact_items,
        })?;
        let stamp = |title: &'static str,
                     user: i64,
                     impersonator: Option<i64>,
                     at: &str,
                     element: &str|
         -> Result<bilibi_ui::Fact<'static>> {
            Ok(bilibi_ui::Fact {
                title,
                value: f::actor_at(
                    &display,
                    &people,
                    Some(user),
                    impersonator,
                    Some(at),
                    element,
                    " · ",
                )?,
                ..bilibi_ui::Fact::default()
            })
        };
        // The request stays posted even after the payment is reversed.
        let status = if self
            .payment
            .as_ref()
            .is_some_and(|p| p.reversed_by_payment_id.is_some())
        {
            f::badge("Reversed", bilibi_ui::BadgeKind::Warning, false)?
        } else {
            f::request_status(&r.status)?
        };
        let mut summary = vec![
            bilibi_ui::Fact {
                title: "Status",
                value: status.clone(),
                ..bilibi_ui::Fact::default()
            },
            stamp(
                "Requested",
                r.submitted_by_user_id,
                r.submitted_by_impersonator_id,
                &r.submitted_at,
                "payables-payment-submitted-at",
            )?,
        ];
        if let Some(d) = &r.decision {
            summary.push(stamp(
                if d.event == "rejected" {
                    "Rejected"
                } else {
                    "Approved"
                },
                d.actor_user_id,
                d.actor_impersonator_id,
                &d.occurred_at,
                "payables-payment-decided-at",
            )?);
            if let Some(reason) = &d.reason {
                summary.push(f::fact("Reason", reason));
            }
        }
        if let Some(p) = &self.payment {
            summary.push(f::fact(
                "Payment request",
                &format!("#{}", r.request_number),
            ));
            summary.push(bilibi_ui::Fact {
                title: "Journal",
                value: EntryLink::html(Some(p.entry_id), Some(p.entry_number))?,
                ..bilibi_ui::Fact::default()
            });
            if let Some(re) = &self.reversal {
                summary.push(stamp(
                    "Reversed",
                    re.posted_by_user_id,
                    re.posted_by_impersonator_id,
                    &re.posted_at,
                    "payables-payment-reversed-at",
                )?);
                summary.push(f::fact(
                    "Reversal date",
                    &bilibi_finance_ledger::dates::display(re.payment_date),
                ));
                summary.push(bilibi_ui::Fact {
                    title: "Reversal journal",
                    value: EntryLink::html(Some(re.entry_id), Some(re.entry_number))?,
                    ..bilibi_ui::Fact::default()
                });
            }
        }
        let mut rows = Vec::new();
        let alloc_source = self
            .payment
            .as_ref()
            .map(|p| p.allocations.as_slice())
            .unwrap_or(&r.allocations);
        for a in alloc_source {
            let bill = self.bills.get(&a.document_id);
            let mut row = FlexRow::new(a.line_number.to_string());
            row.dom_id = Some(format!("payables-payment-allocation-{}", a.line_number));
            let paid_text = if is_foreign {
                let func_amt = a.functional_settlement_amount.unwrap_or_else(|| {
                    crate::currency::convert_to_functional(
                        a.amount.amount(),
                        r.exchange_rate,
                        self.units.unwrap_or_else(|| MinorUnits::new(2).unwrap()),
                        "amount",
                    )
                    .unwrap_or(a.amount)
                });
                let mut text = super::fx::format_amount_pair(
                    a.amount,
                    pay_units,
                    &r.currency_code,
                    func_amt,
                    self.units,
                    &r.book_currency_code,
                    true,
                );
                if let Some(fx) = a.realized_fx_gain_loss.filter(|m| !m.is_zero()) {
                    text.push_str(" · FX ");
                    text.push_str(&super::fx::format_fx_gain_loss(
                        fx,
                        self.units,
                        &r.book_currency_code,
                    ));
                }
                text
            } else {
                a.amount.display(pay_units)
            };
            let bill_text = match bill {
                Some(d) => format!(
                    "{} {}",
                    f::kind(&d.document_type),
                    f::number(d.document_number)
                ),
                None => format!("Bill record {}", a.document_id),
            };
            rows.push(
                row.cell("number", Cell::text(a.line_number.to_string()))
                    .slot(
                        "bill",
                        render(BillLink {
                            id: a.document_id,
                            text: bill_text,
                        })?,
                    )
                    .cell(
                        "party_number",
                        Cell::text(bill.map_or("—", |d| f::optional(&d.party_document_number))),
                    )
                    .cell("amount", Cell::text(paid_text)),
            );
        }
        let mut table = FlexTable::new(&self.allocations.id, self.allocations.flex_columns(), rows)
            .phone_columns(&["bill", "amount", "party_number"]);
        table.event = "allocations_grid";
        table.caption = "Bills paid";
        table.framed = false;
        table.zoom = self.allocations.zoom;
        table.suggestions = self.allocations.flex_suggestions();
        let allocations = render(table)?;
        let dialog = self
            .dialog
            .map(|kind| {
                render(dialog_view(
                    kind,
                    r,
                    &self.date,
                    &self.description,
                    &self.reason,
                ))
            })
            .transpose()?;
        let sections = bottom_panels(
            &self.panels,
            HEADER_ACTION_SLOT,
            render(Sections { facts, allocations })?,
        )?;
        let title = self.heading(r);
        let mut parts = Html::EMPTY;
        if self.awaits_someone_else {
            parts.push(&render(Waiting {
                alert: render(Alert {
                    kind: StatusKind::Info,
                    id: "payables-payment-waiting",
                    body: Html::text(own_part(r, scope, self.takes_three)),
                    ..Alert::default()
                })?,
                settings: if self.can_change_approval {
                    render(bilibi_ui::Button {
                        id: "payables-approval-settings",
                        href: "/finance/ledger/books",
                        body: Html::text("Approval settings"),
                        ..bilibi_ui::Button::default()
                    })?
                } else {
                    Html::EMPTY
                },
            })?);
        }
        let mut title_actions = status.clone();
        if !self.supplier_issues.is_empty() {
            title_actions.push(&f::badge(
                "Needs supplier check",
                bilibi_ui::BadgeKind::Warning,
                false,
            )?);
        }
        let mut page_parts = Vec::new();
        if let Some(card) = super::supplier_issues::payment_card(&self.supplier_issues)? {
            page_parts.push(card);
        }
        page_parts.push(DocumentLayout::render(
            "payables-payment-layout",
            sections,
            render(Summary {
                facts: render(Facts {
                    id: "payables-payment-summary",
                    items: summary,
                })?,
                extra: parts,
            })?,
        )?);
        View {
            flash,
            title_actions,
            subtitle: "",
            actions: self.header_actions(r, &title)?,
            parts: page_parts,
            title,
            dialog,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    /// Back, the local Reject and Reverse icons, then Approve and pay (or post)
    /// while the request waits.
    fn header_actions(&self, r: &PaymentRequest, subject: &str) -> Result<Html> {
        let here = format!("{PAYMENTS}/{}", r.id);
        let waiting = r.status == "submitted";
        let can_reverse = self
            .payment
            .as_ref()
            .is_some_and(|p| p.reversed_by_payment_id.is_none() && p.reverses_payment_id.is_none());
        let mut items = Vec::new();
        let mut primary = None;
        if waiting && self.awaits_someone_else {
            primary = Some(render(WaitingNote)?);
        } else if self.can_decide && waiting {
            // A payment already made is only recorded by approving it.
            let verb = if r.already_paid { "post" } else { "pay" };
            let label = format!(
                "Approve and {verb} {} {}",
                r.currency_code,
                r.amount.display(self.pay_units.or(self.units))
            );
            primary = Some(render(bilibi_ui::Button {
                id: "payables-payment-approve",
                button_type: "button",
                event: "approve_payment",
                variant: ButtonVariant::Primary,
                working: "Approving…",
                body: Html::text(&label),
                ..bilibi_ui::Button::default()
            })?);
        }
        if self.can_decide && waiting {
            items.push(RecordAction::here("x-mark", "Reject", &here, "reject"));
        }
        if self.can_decide && can_reverse {
            items.push(RecordAction::here(
                "arrow-uturn-left",
                "Reverse payment",
                &here,
                "reverse",
            ));
        }
        let mut html = RecordActions::render(
            render(BackLink {
                href: PAYMENTS,
                id: "payables-payment-back",
                title: "Back to payments",
                ..BackLink::default()
            })?,
            "payables-payment-actions",
            subject,
            items,
            None,
        )?;
        html.push(&header_panels(&self.panels, HEADER_ACTION_SLOT)?);
        if let Some(primary) = primary {
            html.push(&primary);
        }
        Ok(html)
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<bool> {
        let event = v["type"].as_str().ok_or(Error::Invalid)?;
        match event {
            "clear-flash" => {
                if self
                    .flash
                    .as_ref()
                    .is_some_and(|(kind, _)| v["key"].as_str() == Some(kind.name()))
                {
                    self.flash = None;
                }
                return Ok(false);
            }
            "allocations_grid" => {
                self.allocations.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                return Ok(false);
            }
            "close_dialog" => {
                self.dialog = None;
                return Ok(false);
            }
            "dialog_edit" => {
                let values = params::form_values_checked(v, "dialog", params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?;
                if let Some(text) = values.get("reason") {
                    self.reason = text.clone();
                }
                if let Some(text) = values.get("date") {
                    self.date = text.clone();
                }
                if let Some(text) = values.get("description") {
                    self.description = text.clone();
                }
                return Ok(false);
            }
            "open_dialog" => {
                if !self.can_decide {
                    return Ok(false);
                }
                self.flash = None;
                self.reason.clear();
                self.description.clear();
                self.date = self.pages.today(db, scope).await?.to_string();
                self.dialog = match v["dialog"].as_str() {
                    Some("reject") => Some(Dialog::Reject),
                    Some("reverse") => Some(Dialog::Reverse),
                    _ => None,
                };
                return Ok(false);
            }
            "approve_payment" | "reject_payment" | "reverse_payment" | "toggle_already_paid" => {}
            _ => return Err(Error::Invalid),
        }
        let Some(company) = company(scope) else {
            return Ok(false);
        };
        let paid_choice = v["already_paid"].as_str().or_else(|| v["key"].as_str());
        let (contract, input, doing) = match event {
            "toggle_already_paid" => {
                let target = match paid_choice {
                    Some("true") => true,
                    Some("false") => false,
                    _ => return Err(Error::Invalid),
                };
                (
                    "finance.payables.payment.set_already_paid",
                    json!({"company_id": company, "request_id": self.id, "already_paid": target}),
                    "The update",
                )
            }
            "approve_payment" => (
                "finance.payables.payment.approve",
                json!({"company_id": company, "request_id": self.id}),
                "The approval",
            ),
            "reject_payment" => {
                let values = params::form_values_checked(v, "dialog", params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?;
                self.reason = values.get("reason").cloned().unwrap_or_default();
                (
                    "finance.payables.payment.reject",
                    json!({"company_id": company, "request_id": self.id, "reason": self.reason.trim()}),
                    "The rejection",
                )
            }
            _ => {
                let values = params::form_values_checked(v, "dialog", params::FIELD_LIMIT)
                    .map_err(bilibi_database::Error::refused)?;
                self.date = values.get("date").cloned().unwrap_or_default();
                self.description = values.get("description").cloned().unwrap_or_default();
                let Some(payment) = self.payment.as_ref().map(|p| p.id) else {
                    return Ok(false);
                };
                let mut input = json!({"company_id": company, "payment_id": payment, "payment_date": self.date.trim()});
                if !self.description.trim().is_empty() {
                    input["description"] = json!(self.description.trim());
                }
                ("finance.payables.payment.reverse", input, "The reversal")
            }
        };
        let written = self
            .pages
            .write(db, scope, credential, event, contract, input)
            .await?;
        self.flash = Some(match written {
            Written::Done(_) => (
                StatusKind::Success,
                match event {
                    "toggle_already_paid" => {
                        if paid_choice == Some("false") {
                            "Allowed in payment batches again.".to_owned()
                        } else {
                            "Marked already paid outside this file.".to_owned()
                        }
                    }
                    "approve_payment" => "Payment approved and posted.".to_owned(),
                    "reject_payment" => "Payment rejected.".to_owned(),
                    _ => "Payment reversed.".to_owned(),
                },
            ),
            Written::Forbidden => (
                StatusKind::Error,
                match event {
                    "approve_payment" | "reject_payment" => bilibi_ui::forbidden("decide payments"),
                    "toggle_already_paid" => bilibi_ui::forbidden("update payments"),
                    _ => bilibi_ui::forbidden("reverse payments"),
                },
            ),
            Written::Changed => (StatusKind::Error, bilibi_ui::stale_record().into()),
            // The ledger refused the requester's own approval (a second tab).
            Written::Fields(_)
                if event == "approve_payment"
                    && self
                        .pages
                        .payables
                        .payment_awaits_someone_else(db, scope, company, self.id)
                        .await
                        .unwrap_or(false) =>
            {
                let takes_three = self
                    .pages
                    .payables
                    .payment_takes_three(db, scope, company)
                    .await
                    .unwrap_or(self.takes_three);
                let fallback = if takes_three {
                    OWN_BILL_OF_THREE
                } else {
                    OWN_BILL
                };
                let part = self
                    .request
                    .as_ref()
                    .map_or(fallback, |r| own_part(r, scope, takes_three));
                (StatusKind::Error, part.to_owned())
            }
            Written::Fields(fields) => (StatusKind::Error, f::refused(doing, &fields)),
        });
        self.dialog = None;
        self.reason.clear();
        Ok(true)
    }
}

impl LiveState<Scope, Error> for Request {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut notice = None;
            let reload = match r.input {
                LiveInput::Refresh | LiveInput::Params(_) => true,
                LiveInput::Event(v) => {
                    let event = v["type"].as_str();
                    if matches!(event, Some("clear-flash" | "open_dialog")) {
                        self.event(r.db, r.scope, r.credential, v).await?
                    } else {
                        let shown = self.flash.take();
                        let done = self.event(r.db, r.scope, r.credential, v).await;
                        notice = self.flash.clone();
                        self.flash = notice.clone().or(shown);
                        done?
                    }
                }
            };
            if reload {
                self.reload(r.db, r.scope).await?;
            }
            self.open_requested(r.db, r.scope).await?;
            Ok(LiveBody {
                html: self.body(r.db, r.scope).await?,
                notice,
                ..LiveBody::default()
            })
        })
    }
    fn panels(&self) -> Vec<PanelSpec> {
        if self.request.is_none() {
            return vec![];
        }
        let mut specs = vec![PanelSpec {
            id: "payables-payment-attachments".into(),
            embed: bilibi_finance_attachments::PANEL_EMBED.into(),
            path: [
                ("panel".into(), "payables-payment-attachments".into()),
                ("source".into(), PAYMENT_SOURCE.into()),
                ("document".into(), self.id.to_string()),
            ]
            .into(),
            query: HashMap::new(),
        }];
        specs.extend(self.panels.iter().map(|panel| panel.spec.clone()));
        specs
    }
}

/// What someone who prepared this payment reads where others read Approve and
/// pay (or post).
const OWN_REQUEST: &str = "You requested this payment, so someone else must approve it.";
const OWN_BILL: &str =
    "You recorded a bill in this payment, so someone else must approve the payment.";
const OWN_BILL_OF_THREE: &str =
    "You recorded or approved a bill in this payment, so someone else must approve the payment.";

fn own_part(r: &PaymentRequest, scope: &Scope, takes_three: bool) -> &'static str {
    let me = [Some(scope.user()), scope.impersonator().map(|p| p.user())];
    let requester = [Some(r.submitted_by_user_id), r.submitted_by_impersonator_id];
    if me.iter().flatten().any(|id| requester.contains(&Some(*id))) {
        OWN_REQUEST
    } else if takes_three {
        OWN_BILL_OF_THREE
    } else {
        OWN_BILL
    }
}

#[derive(Template)]
#[template(
    source = r#"<span id="payables-payment-waiting-note" class="text-sm text-ink-muted">Waiting for someone else to approve</span>"#,
    ext = "html"
)]
struct WaitingNote;

#[derive(Template)]
#[template(
    source = r#"<div class="mt-4 space-y-3">{{ alert|safe }}{{ settings|safe }}</div>"#,
    ext = "html"
)]
struct Waiting {
    alert: Html,
    settings: Html,
}

#[derive(Template)]
#[template(path = "payment.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    title_actions: Html,
    title: String,
    subtitle: &'a str,
    actions: Html,
    parts: Vec<Html>,
    dialog: Option<Html>,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% call ui::card(id="payables-payment-request", role="region", labelledby="payables-payment-request-heading") %}{% call ui::section_heading(id="payables-payment-request-heading", title="Request") %}{% endcall %}{{ facts|safe }}{% endcall %}{% call ui::card(id="payables-payment-bills", inner_class="p-0", role="region", labelledby="payables-payment-bills-heading") %}{% call ui::section_heading(id="payables-payment-bills-heading", title="Bills", class="p-5 pb-0") %}{% endcall %}{{ allocations|safe }}{% endcall %}"#,
    ext = "html"
)]
struct Sections {
    facts: Html,
    allocations: Html,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% call ui::card(id="payables-payment-summary-card", role="region", labelledby="payables-payment-summary-heading") %}{% call ui::section_heading(id="payables-payment-summary-heading", title="Summary") %}{% endcall %}{{ facts|safe }}{{ extra|safe }}{% endcall %}<div id="payables-payment-attachments-slot" data-live-ignore><div id="payables-payment-attachments"></div></div>"#,
    ext = "html"
)]
struct Summary {
    facts: Html,
    extra: Html,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% import "feedback.html" as feedback %}{% call feedback::flash_group(messages=flash) %}{% endcall %}{% call ui::page(id="payables-payment", variant=bilibi_ui::PageVariant::Detail) %}{{ missing|safe }}{% endcall %}"#,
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
