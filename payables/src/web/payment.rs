//! One payment request: what was asked, who decided, the payment it became and
//! its reversal. The decisions are the contracts the agent doors call:
//! someone other than the submitter approves (or rejects with a reason), and
//! a posted payment is reversed by date. The page is drawn in `payment/view.rs`.
mod view;

use super::payment_dialog::Dialog;
use super::{company, format as f, Pages, Written};
use crate::{Document, Payment, PaymentRequest, PAYMENT_SOURCE, POST_PAYMENTS};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{resolve_panels, Account, MinorUnits, MountedPanel, RecordPanel};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    params, BuiltinColumn, ListColumns, StatusKind,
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
