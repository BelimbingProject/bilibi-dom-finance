//! One customer prepayment deposit (`/finance/receivables/deposits/{id}`):
//! deposit details, remaining unallocated balance, allocations to invoices,
//! Allocate to invoices dialog, Reverse deposit dialog, Reverse allocation
//! dialog and source documents panel.
mod dialogs;
mod view;

use super::{
    denied,
    format::{self as f, Errors},
    Account, Flash, Pages, Written,
};
use crate::{Customer, Document, Prepayment as Record, POST_PAYMENTS};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::RecordActions;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    params, ListColumns, StatusKind,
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
    for_invoice: Option<i64>,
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
            for_invoice: params::positive_id(query.get("invoice").map(String::as_str)),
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
            .await?;
        Ok(())
    }

    async fn open_allocate(&mut self, db: &bilibi_database::Db, scope: &Scope) {
        let Some(p) = &self.record else { return };
        if !self.can_post || p.reversal.is_some() || !p.remaining_amount.is_positive() {
            self.flash.set(
                StatusKind::Error,
                if !self.can_post {
                    denied()
                } else {
                    "This deposit has no remaining balance to allocate.".into()
                },
            );
            return;
        }
        let today = self.pages.today(db, scope).await;
        let mut alloc_date = if today.as_str() < p.deposit_date.as_str() {
            p.deposit_date.clone()
        } else {
            today
        };
        let target = self.for_invoice.take();
        let mut amounts = HashMap::new();
        let figures = f::Figures::for_currency(&p.currency_code, p.currency_minor_units);
        let mut left = p.remaining_amount;
        for invoice in self.eligible_invoices(p) {
            if target.is_some_and(|id| id != invoice.id) {
                continue;
            }
            if let Some(day) = &invoice.issue_date {
                if target.is_some() {
                    alloc_date = alloc_date.max(day.clone());
                } else if day > &alloc_date {
                    continue;
                }
            }
            let amount = left.min(invoice.outstanding.unwrap_or_default());
            amounts.insert(invoice.id, figures.shown(amount));
            left = left - amount;
            if left.is_zero() || amounts.len() == 500 {
                break;
            }
        }
        if target.is_some() && amounts.is_empty() {
            self.flash.set(
                StatusKind::Error,
                "Choose an open invoice for this customer in the same currency.",
            );
            return;
        }
        self.modal = Some(ModalState::Allocate(AllocDraft {
            allocation_date: alloc_date,
            reference: String::new(),
            description: String::new(),
            amounts,
            doc_ids: Vec::new(),
            errors: Errors::default(),
        }));
    }

    async fn open_reverse_deposit(&mut self, db: &bilibi_database::Db, scope: &Scope) {
        let Some(p) = &self.record else { return };
        if !self.can_post {
            self.flash.set(StatusKind::Error, denied());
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
            self.flash.set(StatusKind::Error, denied());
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

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<LiveBody> {
        let event = v["type"].as_str().ok_or(Error::Invalid)?;
        if !matches!(event, "clear-flash" | "allocations_grid") {
            self.flash.clear();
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
                        self.flash.set(StatusKind::Success, "Deposit applied.");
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
                                vec![super::worded(msg, "do that")],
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
                                vec![super::worded(msg, "do that")],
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
                            notice: self.flash.take_notice(),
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
                                vec![super::worded(msg, "do that")],
                            )])),
                        });
                    }
                }
            }
            _ => (),
        }
        Ok(LiveBody {
            html: self.body(db, scope).await?,
            notice: self.flash.take_notice(),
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
                    self.flash.clear();
                    self.requested = RecordActions::requested(query);
                    self.for_invoice =
                        params::positive_id(query.get("invoice").map(String::as_str));
                    self.mounted(r.db, r.scope).await?;
                    Ok(LiveBody {
                        html: self.body(r.db, r.scope).await?,
                        notice: self.flash.take_notice(),
                        ..LiveBody::default()
                    })
                }
                LiveInput::Refresh => {
                    self.load(r.db, r.scope).await?;
                    Ok(LiveBody {
                        html: self.body(r.db, r.scope).await?,
                        notice: self.flash.take_notice(),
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
