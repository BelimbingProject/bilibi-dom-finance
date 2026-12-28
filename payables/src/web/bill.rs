//! Bilimbi Payables.Web.BillLive. The reviewed hold belongs to the dialog,
//! not to a subsequent refreshed document or a value supplied by the browser.
//! The page is drawn in `bill/view.rs`; an address with `?do=void` or
//! `?do=approve_exception` (its local icon buttons) opens that dialog.
mod dialogs;
mod settlements;
mod summary;
mod view;

use super::{bill_form::BillForm, company, format as f, render, Pages, Written};
use crate::{
    Document, PayablesError, APPROVE_DOCUMENTS, APPROVE_MATCH, CREATE_DOCUMENTS, POST_DOCUMENTS,
};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{MinorUnits, RecordActions};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    params, BuiltinColumn, FlexRow, FlexTable, Html, ListColumns, StatusKind,
};
use dialogs::{
    approved, exception_flash, Attention, Corrects, DialogView, ExceptionView, MatchResult, Missing,
};
use serde_json::{json, Value};
use std::collections::HashMap;

enum Dialog {
    Void,
    ApproveException { held_event_id: i64 },
}

pub(super) struct Bill {
    pages: Pages,
    id: i64,
    balance_input: Value,
    balance_pins: Value,
    document: Option<Document>,
    units: Option<MinorUnits>,
    doc_units: Option<MinorUnits>,
    accounts: Vec<(i64, String, String)>,
    /// The purchase order lines the bill names.
    orders: HashMap<i64, crate::order_lines::BillableLine>,
    dialog: Option<Dialog>,
    /// The Record debit note modal while it is open directly on this bill.
    debit_note: Option<Box<BillForm>>,
    credit_actions: super::credits::Credits,
    reason: String,
    flash: Option<(StatusKind, String)>,
    /// The dialog an address asked for (`?do=`), opened once the bill loads.
    requested: Option<String>,
    lines: ListColumns,
    matches: ListColumns,
    settlements_cols: ListColumns,
    payments: Vec<Value>,
    applied: Vec<crate::prepayments::operations::Applied>,
    advances: super::advances::Available,
    can_contra: bool,
    contra_party: Option<String>,
}

impl Bill {
    pub(super) fn new(
        pages: Pages,
        path: &HashMap<String, String>,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        Ok(Self {
            pages,
            id: params::positive_id(path.get("id").map(String::as_str)).unwrap_or(0),
            balance_input: super::credits::balance_query(query)?,
            balance_pins: Value::Null,
            document: None,
            units: None,
            doc_units: None,
            accounts: vec![],
            orders: HashMap::new(),
            dialog: None,
            debit_note: None,
            credit_actions: super::credits::Credits::new()?,
            reason: String::new(),
            flash: None,
            requested: RecordActions::requested(query),
            lines: columns(
                "payables-bill-lines-table",
                &[
                    ("number", "#"),
                    ("description", "Description"),
                    ("account", "Account"),
                    ("order_line", "Order line"),
                    ("quantity", "Quantity"),
                    ("amount", "Amount"),
                ],
                &["quantity", "amount"],
            )?,
            matches: columns(
                "payables-bill-match-table",
                &[
                    ("number", "#"),
                    ("order", "Order"),
                    ("billed", "Billed"),
                    ("ordered", "Ordered"),
                    ("received", "Received"),
                    ("billed_before", "Billed before"),
                    ("tolerances", "Tolerances"),
                    ("result", "Result"),
                ],
                &["billed", "ordered", "received", "billed_before"],
            )?,
            settlements_cols: columns(
                "payables-bill-settlements-table",
                &[
                    ("document", "Document"),
                    ("date", "Date"),
                    ("amount", "Amount"),
                    ("status", "Status"),
                ],
                &["amount"],
            )?,
            payments: Vec::new(),
            applied: vec![],
            advances: Default::default(),
            can_contra: false,
            contra_party: None,
        })
    }

    pub(super) async fn reload(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        let historical = !self.balance_input["as_of"].is_null();
        self.document = None;
        self.payments.clear();
        self.can_contra = false;
        self.contra_party = None;
        (self.units, self.accounts) = self.pages.account_context(db, scope).await?;
        self.applied.clear();
        self.advances = Default::default();
        if let Some(company) = company(scope) {
            let mut input = self.balance_input.clone();
            input["company_id"] = json!(company);
            input["document_id"] = json!(self.id);
            let mut answer = match self
                .pages
                .contracts
                .read(db, scope, "finance.payables.document.get", &input)
                .await
            {
                Ok(answer) => answer,
                Err(_) if !historical => return Ok(()),
                Err(_) => return Err(Error::Invalid),
            };
            let mut result = answer["result"].take();
            self.applied = serde_json::from_value(result["prepayment_allocations"].take())
                .map_err(|_| Error::Internal)?;
            self.balance_pins = result["balance_pins"].take();
            result["match_events"] = result["match_context"].take();
            self.document = Some(serde_json::from_value(result).map_err(|_| Error::Internal)?);
            if historical {
                self.balance_input = self.balance_pins.clone();
                self.credit_actions = super::credits::Credits::new()?;
                self.dialog = None;
                self.debit_note = None;
            }
        }

        let named: Vec<i64> = self
            .document
            .iter()
            .flat_map(|d| d.lines.iter().filter_map(|l| l.order_line_id))
            .collect();
        self.orders = self.pages.named_order_lines(db, scope, &named, None).await;
        if let Some(d) = &self.document {
            let book = self.pages.book_currency(db, scope).await;
            let units_map = self.pages.units_map(db, scope, book.as_ref()).await;
            self.doc_units = super::fx::minor_units_for(&units_map, self.units, &d.currency_code);
            if !historical {
                self.credit_actions
                    .load(db, &self.pages, scope, d.id, &d.document_type)
                    .await?;
            }
            self.lines.load(&d.lines, |l| l.id.to_string());
            if let Some(e) = f::last_match(d) {
                self.matches.load(&e.lines, |l| l.line_number.to_string());
            }
            if !historical && d.status == "posted" && d.document_type == "bill" {
                if let Some(comp) = company(scope) {
                    let mut pay_input =
                        json!({"company_id": comp, "party_key": d.party.key, "page_size": 100});
                    loop {
                        let Ok(resp) = self
                            .pages
                            .contracts
                            .read(db, scope, "finance.payables.payment.list", &pay_input)
                            .await
                        else {
                            break;
                        };
                        self.payments.extend(
                            resp["result"]["records"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter(|p| {
                                    p["allocations"]
                                        .as_array()
                                        .into_iter()
                                        .flatten()
                                        .any(|a| a["document_id"].as_i64() == Some(d.id))
                                })
                                .cloned(),
                        );
                        let Some(next) = resp["result"]["next_after_id"].as_i64() else {
                            break;
                        };
                        pay_input["after_id"] = json!(next);
                    }
                    if d.outstanding.is_some_and(|m| m.is_positive()) {
                        if let Some(vid) = d.vendor_id {
                            self.advances = super::advances::Available::load(
                                &self.pages,
                                db,
                                scope,
                                vid,
                                Some(&d.currency_code),
                            )
                            .await?;
                            if let Ok(v_resp) = self
                                .pages
                                .contracts
                                .read(
                                    db,
                                    scope,
                                    "finance.payables.vendor.get",
                                    &json!({"company_id": comp, "vendor_id": vid}),
                                )
                                .await
                            {
                                if let Ok(vendor) = serde_json::from_value::<crate::Vendor>(
                                    v_resp["result"].clone(),
                                ) {
                                    let party_ref = vendor.party.reference();
                                    if let Ok(ctx_resp) = self
                                        .pages
                                        .contracts
                                        .read(
                                            db,
                                            scope,
                                            "finance.ledger.contra.context",
                                            &json!({
                                                "company_id": comp,
                                                "party_kind": vendor.party.kind,
                                                "party_id": vendor.party.id,
                                            }),
                                        )
                                        .await
                                    {
                                        let ctx = &ctx_resp["result"];
                                        self.can_contra = ctx["can_post"].as_bool() == Some(true)
                                            && !ctx["open_invoices"]
                                                .as_array()
                                                .is_none_or(Vec::is_empty)
                                            && !ctx["open_bills"]
                                                .as_array()
                                                .is_none_or(Vec::is_empty);
                                        if self.can_contra {
                                            self.contra_party = Some(party_ref);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Opens the Record debit note modal directly in place on this posted bill.
    async fn open_debit_note(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        if !self.pages.allowed(db, scope, CREATE_DOCUMENTS).await? {
            self.flash = Some((
                StatusKind::Error,
                bilibi_ui::forbidden("record debit notes"),
            ));
            return Ok(());
        }
        if !self
            .document
            .as_ref()
            .is_some_and(|d| d.document_type == "bill" && d.status == "posted")
        {
            self.flash = Some((
                StatusKind::Error,
                "Only a posted bill can be corrected with a debit note.".into(),
            ));
            return Ok(());
        }
        self.dialog = None;
        self.reason.clear();
        self.flash = None;
        let query = HashMap::from([("bill".into(), self.id.to_string())]);
        let mut form = BillForm::new(self.pages.clone(), true, &query)?;
        form.reload(db, scope).await?;
        self.debit_note = Some(Box::new(form));
        Ok(())
    }

    /// Opens the dialog an address asked for, as its menu item's link does.
    pub(super) async fn open_requested(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        if let Some(action) = self.requested.take() {
            if action == "debit_note" && self.document.is_some() {
                self.open_debit_note(db, scope).await?;
            } else if matches!(action.as_str(), "void" | "approve_exception")
                && self.document.is_some()
            {
                self.event(
                    db,
                    scope,
                    credential,
                    &json!({"type": "open_dialog", "dialog": action}),
                )
                .await?;
            }
        }
        Ok(())
    }

    /// `Bill #3`, or `Bill from Acme` while it has no number to name it by.
    fn heading(&self, d: &Document) -> String {
        match d.document_number {
            Some(n) => format!("{} #{n}", f::kind(&d.document_type)),
            None => format!("{} from {}", f::kind(&d.document_type), d.party.name),
        }
    }

    pub(super) fn title(&self) -> Option<String> {
        self.document.as_ref().map(|d| match d.document_number {
            Some(_) => format!("{} from {}", self.heading(d), d.party.name),
            None => self.heading(d),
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
        if self.balance_pins.is_object()
            && !matches!(
                event,
                "clear-flash"
                    | "lines_grid"
                    | "matches_grid"
                    | "credit_grid"
                    | "bill_settlements_grid"
            )
        {
            return Err(Error::Invalid);
        }
        match event {
            "ask_credit_apply" | "ask_credit_refund" | "ask_credit_reverse" | "cancel_credit"
            | "change_credit" | "preview_credit" | "commit_credit" | "credit_grid" => {
                self.credit_actions
                    .event(db, &self.pages, scope, credential, v, self.id)
                    .await?;
                return Ok(true);
            }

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
            "lines_grid" | "matches_grid" | "bill_settlements_grid" => {
                let columns = match event {
                    "lines_grid" => &mut self.lines,
                    "matches_grid" => &mut self.matches,
                    _ => &mut self.settlements_cols,
                };
                columns.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
                return Ok(false);
            }
            "close_dialog" => {
                self.dialog = None;
                self.reason.clear();
                return Ok(false);
            }
            "reason" => {
                self.reason = reason(v).unwrap_or_default().to_owned();
                return Ok(false);
            }
            _ => (),
        }
        let action = if event == "open_dialog" {
            v["dialog"].as_str().unwrap_or("")
        } else {
            event
        };
        let capability = match action {
            "approve" | "void" => APPROVE_DOCUMENTS,
            "post" => POST_DOCUMENTS,
            "approve_exception" => APPROVE_MATCH,
            _ => return Err(Error::Invalid),
        };
        if !self.pages.allowed(db, scope, capability).await? {
            self.flash = Some((
                StatusKind::Error,
                f::refusal(action, PayablesError::Unauthorized),
            ));
            self.dialog = None;
            self.reason.clear();
            return Ok(true);
        }
        if event == "open_dialog" {
            self.flash = None;
            self.debit_note = None;
            self.dialog = match action {
                "void" => Some(Dialog::Void),
                "approve_exception" => self
                    .document
                    .as_ref()
                    .filter(|d| d.match_status.as_deref() == Some("held"))
                    .and_then(f::last_match)
                    .filter(|e| e.event == "held")
                    .map(|e| Dialog::ApproveException {
                        held_event_id: e.id,
                    }),
                _ => None,
            };
            self.reason.clear();
            return Ok(false);
        }
        let Some(company) = company(scope) else {
            self.flash = Some((
                StatusKind::Error,
                f::refusal(action, PayablesError::Unauthorized),
            ));
            self.dialog = None;
            return Ok(true);
        };
        if action == "approve_exception" {
            let written = match self.dialog {
                Some(Dialog::ApproveException { held_event_id }) => {
                    self.pages
                        .write(
                            db,
                            scope,
                            credential,
                            action,
                            "finance.payables.match_exception.approve",
                            json!({
                                "company_id": company,
                                "document_id": self.id,
                                "held_event_id": held_event_id,
                                "reason": reason(v).unwrap_or(""),
                            }),
                        )
                        .await?
                }
                _ => {
                    self.dialog = None;
                    self.reason.clear();
                    self.flash = Some((
                        StatusKind::Error,
                        f::refusal(action, PayablesError::NotHeld),
                    ));
                    return Ok(true);
                }
            };
            self.dialog = None;
            self.reason.clear();
            self.flash = Some(exception_flash(written));
            return Ok(true);
        }
        // The rest are the contracts the agent doors call.
        let (contract, input, verb) = match action {
            "approve" => (
                "finance.payables.document.approve",
                json!({"company_id": company, "document_id": self.id}),
                "The approval",
            ),
            "post" => (
                "finance.payables.document.post",
                json!({"company_id": company, "document_id": self.id}),
                "The posting",
            ),
            "void" if matches!(self.dialog, Some(Dialog::Void)) => (
                "finance.payables.document.void",
                json!({"company_id": company, "document_id": self.id, "void_reason": reason(v).unwrap_or("")}),
                "The void",
            ),
            _ => return Err(Error::Invalid),
        };
        let written = self
            .pages
            .write(db, scope, credential, action, contract, input)
            .await?;
        self.dialog = None;
        self.reason.clear();
        let mut reload = true;
        self.flash = Some(match written {
            Written::Done(answer) => {
                // The page shows what the contract did, so read it back
                // before wording the outcome (a post may be a hold).
                self.reload(db, scope).await?;
                reload = false;
                let d = self.document.as_ref();
                match action {
                    "approve" => approved(d, &answer["result"]["not_posted"]),
                    "post" if d.is_some_and(|d| d.status == "held") => (
                        StatusKind::Warning,
                        format!(
                            "Not posted: the three-way match found {} exception(s), so the bill is held.",
                            d.and_then(f::last_match).map_or(0, f::exceptions)
                        ),
                    ),
                    "post" => (
                        StatusKind::Success,
                        format!(
                            "{} posted as #{}.",
                            d.map_or("Bill", |d| f::kind(&d.document_type)),
                            d.and_then(|d| d.document_number).unwrap_or_default()
                        ),
                    ),
                    _ => (StatusKind::Success, "Document voided.".into()),
                }
            }
            Written::Forbidden => (
                StatusKind::Error,
                f::refusal(action, PayablesError::Unauthorized),
            ),
            Written::Changed => (
                StatusKind::Error,
                format!(
                    "{verb} did not go through because the document changed. Review it and try again."
                ),
            ),
            Written::Fields(fields) if action == "void" && fields.contains_key("void_reason") => (
                StatusKind::Error,
                "Give a reason of 1 to 500 characters.".into(),
            ),
            Written::Fields(fields) => (StatusKind::Error, f::refused(verb, &fields)),
        });
        Ok(reload)
    }
}

impl LiveState<Scope, Error> for Bill {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            if let LiveInput::Event(v) = r.input {
                let kind = v["type"].as_str().unwrap_or("");
                if !self.balance_pins.is_object() {
                    if kind == "show_debit_note" {
                        self.open_debit_note(r.db, r.scope).await?;
                        return Ok(LiveBody {
                            html: self.body(r.db, r.scope).await?,
                            query: super::credits::balance_params(&self.balance_pins),
                            notice: self.flash.clone(),
                            ..LiveBody::default()
                        });
                    }
                    if kind == "cancel_record" {
                        self.debit_note = None;
                        return Ok(LiveBody {
                            html: self.body(r.db, r.scope).await?,
                            query: super::credits::balance_params(&self.balance_pins),
                            ..LiveBody::default()
                        });
                    }
                    if matches!(kind, "edit" | "add_line" | "remove_line" | "save") {
                        let Some(record) = self.debit_note.as_mut() else {
                            return Err(Error::Invalid);
                        };
                        if let Some(to) = record.act(r.db, r.scope, r.credential, v).await? {
                            let message = record.saved();
                            self.debit_note = None;
                            return Ok(LiveBody {
                                redirect: Some(to),
                                flash: Some((StatusKind::Success, message)),
                                ..LiveBody::default()
                            });
                        }
                        return Ok(LiveBody {
                            html: self.body(r.db, r.scope).await?,
                            query: super::credits::balance_params(&self.balance_pins),
                            ..LiveBody::default()
                        });
                    }
                }
            }
            let mut notice = None;
            let reload = match r.input {
                LiveInput::Refresh => true,
                LiveInput::Params(query) => {
                    self.balance_input = super::credits::balance_query(query)?;
                    self.balance_pins = Value::Null;
                    true
                }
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
            self.open_requested(r.db, r.scope, r.credential).await?;
            Ok(LiveBody {
                html: self.body(r.db, r.scope).await?,
                query: super::credits::balance_params(&self.balance_pins),
                notice,
                ..LiveBody::default()
            })
        })
    }
    fn panels(&self) -> Vec<PanelSpec> {
        if self.document.is_none() || self.balance_pins.is_object() {
            return vec![];
        }
        vec![PanelSpec {
            id: "payables-bill-attachments".into(),
            embed: bilibi_finance_attachments::PANEL_EMBED.into(),
            path: [
                ("panel".into(), "payables-bill-attachments".into()),
                ("source".into(), crate::DOCUMENT_SOURCE.into()),
                ("document".into(), self.id.to_string()),
            ]
            .into(),
            query: HashMap::new(),
        }]
    }
}

fn columns(id: &str, cols: &[(&str, &str)], right: &[&str]) -> Result<ListColumns> {
    ListColumns::mount(
        id,
        cols.iter()
            .map(|(id, label)| {
                let c = BuiltinColumn::new(id, label);
                if right.contains(id) {
                    c.right()
                } else {
                    c
                }
            })
            .collect(),
    )
    .map_err(|_| Error::Internal)
}
/// `phone` names the columns a phone keeps.
fn table(
    columns: &ListColumns,
    event: &str,
    caption: &str,
    phone: &[&str],
    rows: Vec<FlexRow>,
) -> Result<Html> {
    let mut table = FlexTable::new(&columns.id, columns.flex_columns(), rows)
        .phone_table()
        .phone_columns(phone);
    table.event = event;
    table.caption = caption;
    table.framed = false;
    table.zoom = columns.zoom;
    table.suggestions = columns.flex_suggestions();
    render(table)
}
// Unlike form_values' general 1 KiB limit, 500 Unicode characters can use
// 2 KiB. Pass the whole known field for facade validation, never truncate it.
fn reason(v: &serde_json::Value) -> Option<&str> {
    v["dialog[reason]"].as_str()
}
