//! One payment request: what was asked, who decided, the payment it became and
//! its reversal. The decisions are the contracts the agent doors call:
//! someone other than the submitter approves (or rejects with a reason), and
//! a posted payment is reversed by date.
use super::{company, format as f, render, Pages, Written, PAYMENTS};
use crate::{Document, Payment, PaymentRequest, PAYMENT_SOURCE, POST_PAYMENTS};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{
    Account, DocumentLayout, EntryLink, MinorUnits, RecordAction, RecordActions,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    params, Alert, BackLink, BuiltinColumn, ButtonVariant, Cell, EmptyState, Facts, Field,
    FlashMap, FlexRow, FlexTable, Html, InputKind, ListColumns, StatusKind, NO_FLASH,
};
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq)]
enum Dialog {
    Reject,
    Reverse,
}

pub(super) struct Request {
    pages: Pages,
    id: i64,
    request: Option<PaymentRequest>,
    payment: Option<Payment>,
    reversal: Option<Payment>,
    bills: HashMap<i64, Document>,
    accounts: Vec<Account>,
    units: Option<MinorUnits>,
    pay_units: Option<MinorUnits>,
    can_decide: bool,
    /// The reader requested this payment, so the ledger would refuse their
    /// approval: the page says who it waits for instead of offering Approve.
    awaits_someone_else: bool,
    can_change_approval: bool,
    dialog: Option<Dialog>,
    reason: String,
    date: String,
    description: String,
    flash: Option<(StatusKind, String)>,
    /// The dialog an address asked for (`?do=reject`, `?do=reverse`).
    requested: Option<String>,
    allocations: ListColumns,
}

impl Request {
    pub(super) fn new(
        pages: Pages,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        Ok(Self {
            pages,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            request: None,
            payment: None,
            reversal: None,
            bills: HashMap::new(),
            accounts: vec![],
            units: None,
            pay_units: None,
            can_decide: false,
            awaits_someone_else: false,
            can_change_approval: false,
            dialog: None,
            reason: String::new(),
            date: String::new(),
            description: String::new(),
            flash: None,
            requested: bilibi_finance_ledger::RecordActions::requested(query),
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
        self.bills.clear();
        self.awaits_someone_else = false;
        let Some(company) = company(scope) else {
            return Ok(());
        };
        self.awaits_someone_else = self
            .pages
            .payables
            .payment_awaits_someone_else(db, scope, company, self.id)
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

    pub(super) fn title(&self) -> Option<String> {
        self.request
            .as_ref()
            .map(|r| format!("Payment #{} to {}", r.request_number, r.party_name))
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
        let mut summary = vec![
            bilibi_ui::Fact {
                title: "Status",
                value: f::request_status(&r.status)?,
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
            summary.push(f::fact("Payment", &format!("#{}", p.payment_number)));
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
            rows.push(
                row.cell("number", Cell::text(a.line_number.to_string()))
                    .slot(
                        "bill",
                        render(BillLink {
                            id: a.document_id,
                            text: bill.map_or_else(
                                || format!("Bill record {}", a.document_id),
                                |d| {
                                    format!(
                                        "{} {}",
                                        f::kind(&d.document_type),
                                        f::number(d.document_number)
                                    )
                                },
                            ),
                        })?,
                    )
                    .cell(
                        "party_number",
                        Cell::text(bill.map_or("—", |d| f::optional(&d.party_document_number))),
                    )
                    .cell("amount", Cell::text(paid_text)),
            );
        }
        let mut table = FlexTable::new(&self.allocations.id, self.allocations.flex_columns(), rows);
        table.event = "allocations_grid";
        table.caption = "Bills paid";
        table.framed = false;
        table.zoom = self.allocations.zoom;
        table.suggestions = self.allocations.flex_suggestions();
        table.add_query = &self.allocations.add_query;
        let allocations = render(table)?;
        let dialog = match self.dialog {
            Some(kind) => Some(render(self.dialog_view(kind, r))?),
            None => None,
        };
        let title = format!("Payment #{}", r.request_number);
        let mut parts = Html::EMPTY;
        if self.awaits_someone_else {
            parts.push(&render(Waiting {
                alert: render(Alert {
                    kind: StatusKind::Info,
                    id: "payables-payment-waiting",
                    body: Html::text(OWN_REQUEST),
                    ..Alert::default()
                })?,
                settings: if self.can_change_approval {
                    render(bilibi_ui::Button {
                        id: "payables-approval-settings",
                        href: "/finance/reports/controls",
                        body: Html::text("Approval settings"),
                        ..bilibi_ui::Button::default()
                    })?
                } else {
                    Html::EMPTY
                },
            })?);
        }
        View {
            flash,
            title_actions: f::request_status(&r.status)?,
            subtitle: format!("Payment to {}", r.party_name),
            actions: self.header_actions(r, &title)?,
            layout: DocumentLayout::render(
                "payables-payment-layout",
                render(Sections { facts, allocations })?,
                render(Summary {
                    facts: render(Facts {
                        id: "payables-payment-summary",
                        items: summary,
                    })?,
                    extra: parts,
                })?,
            )?,
            title,
            dialog,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    /// Back, the local Reject and Reverse icons, then Approve and pay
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
            primary = Some(render(bilibi_ui::Button {
                id: "payables-payment-approve",
                button_type: "button",
                event: "approve_payment",
                variant: ButtonVariant::Primary,
                working: "Approving…",
                body: Html::text("Approve and pay"),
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
        RecordActions::render(
            render(BackLink {
                href: PAYMENTS,
                id: "payables-payment-back",
                title: "Back to payments",
                ..BackLink::default()
            })?,
            "payables-payment-actions",
            subject,
            items,
            primary,
        )
    }

    fn dialog_view(&self, kind: Dialog, r: &PaymentRequest) -> DialogView {
        let reverse = kind == Dialog::Reverse;
        let base = if reverse {
            "payables-payment-reverse"
        } else {
            "payables-payment-reject"
        };
        let mut fields = Vec::new();
        if reverse {
            fields.push(
                Field::in_form("dialog", "date")
                    .id(format!("{base}-date"))
                    .kind(InputKind::Date)
                    .label("Reversal date")
                    .value(self.date.clone())
                    .hint(format!(
                        "Not before {}.",
                        bilibi_finance_ledger::dates::display(r.payment_date)
                    ))
                    .required(),
            );
            fields.push(
                Field::in_form("dialog", "description")
                    .id(format!("{base}-description"))
                    .label("Description (optional)")
                    .value(self.description.clone())
                    .attr("maxlength", "500"),
            );
        } else {
            fields.push(
                Field::in_form("dialog", "reason")
                    .id(format!("{base}-reason"))
                    .kind(InputKind::Textarea)
                    .label("Reason (1 to 500 characters)")
                    .value(self.reason.clone())
                    .attr("maxlength", "500")
                    .required(),
            );
        }
        DialogView {
            modal_id: format!("{base}-modal"),
            form_id: format!("{base}-form"),
            close_id: format!("{base}-close"),
            confirm_id: format!("{base}-confirm"),
            title: if reverse {
                "Reverse this payment"
            } else {
                "Reject this request"
            },
            description: if reverse {
                "Posts the exact opposite entry once, and the bills are owed again from the reversal date. It cannot be undone."
            } else {
                "The request stays on record as rejected and nothing is paid; it cannot be undone."
            },
            event: if reverse {
                "reverse_payment"
            } else {
                "reject_payment"
            },
            cancel: if reverse {
                "Keep payment"
            } else {
                "Keep request"
            },
            confirm: if reverse {
                "Reverse payment"
            } else {
                "Reject request"
            },
            working: if reverse {
                "Reversing…"
            } else {
                "Rejecting…"
            },
            variant: ButtonVariant::Danger,
            fields,
        }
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
            "approve_payment" | "reject_payment" | "reverse_payment" => {}
            _ => return Err(Error::Invalid),
        }
        let Some(company) = company(scope) else {
            return Ok(false);
        };
        let (contract, input, doing) = match event {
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
                    "approve_payment" => "Payment approved and posted.".to_owned(),
                    "reject_payment" => "Payment rejected.".to_owned(),
                    _ => "Payment reversed.".to_owned(),
                },
            ),
            Written::Forbidden => (
                StatusKind::Error,
                match event {
                    "approve_payment" | "reject_payment" => {
                        "You do not have permission to decide payments.".to_owned()
                    }
                    _ => "You do not have permission to reverse payments.".to_owned(),
                },
            ),
            Written::Changed => (
                StatusKind::Error,
                format!(
                    "{doing} did not go through because the request changed. Review it and try again."
                ),
            ),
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
                (StatusKind::Error, OWN_REQUEST.to_owned())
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
            let reload = match r.input {
                LiveInput::Refresh | LiveInput::Params(_) => true,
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
        if self.request.is_none() {
            return vec![];
        }
        vec![PanelSpec {
            id: "payables-payment-attachments".into(),
            embed: bilibi_finance_attachments::PANEL_EMBED.into(),
            path: [
                ("panel".into(), "payables-payment-attachments".into()),
                ("source".into(), PAYMENT_SOURCE.into()),
                ("document".into(), self.id.to_string()),
            ]
            .into(),
            query: HashMap::new(),
        }]
    }
}

/// What the requester reads where others read Approve and pay.
const OWN_REQUEST: &str = "You requested this payment, so someone else must approve it.";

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
    subtitle: String,
    actions: Html,
    layout: Html,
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

#[derive(Template)]
#[template(path = "payment_dialog.html")]
struct DialogView {
    modal_id: String,
    form_id: String,
    close_id: String,
    confirm_id: String,
    title: &'static str,
    description: &'static str,
    event: &'static str,
    cancel: &'static str,
    confirm: &'static str,
    working: &'static str,
    variant: ButtonVariant,
    fields: Vec<Field>,
}
