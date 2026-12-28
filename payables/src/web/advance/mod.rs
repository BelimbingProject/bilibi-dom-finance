//! One supplier prepayment advance (`/finance/payables/advances/{id}`):
//! details, open remaining balance, allocations to posted bills, realized FX,
//! reversal, and attachments. Every write calls `finance.payables.prepayment.*`.
mod dialogs;
mod view;

use super::{company, format as f, fx, Pages, Written};
use crate::{Document, DocumentQuery, Prepayment, POST_PAYMENTS, PREPAYMENT_SOURCE};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{Account, MinorUnits, Money, RecordActions};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    params, BuiltinColumn, ListColumns, StatusKind,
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
    for_bill: Option<i64>,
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
            for_bill: params::positive_id(query.get("bill").map(String::as_str)),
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
            let mut after: Option<(jiff::civil::Date, i64)> = None;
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
                if count < 100 {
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
                let mut amounts = BTreeMap::new();
                let mut allocation_date = default_date;
                if let Some(id) = self.for_bill.take() {
                    let Some(bill) = self.open_bills.iter().find(|bill| bill.id == id) else {
                        self.flash = Some((
                            StatusKind::Error,
                            "Choose an open bill for this supplier in the same currency.".into(),
                        ));
                        return Ok(());
                    };
                    allocation_date = allocation_date.max(bill.issue_date.to_string());
                    let units = MinorUnits::new(i64::from(p.currency_minor_units))
                        .ok_or(Error::Internal)?;
                    amounts.insert(id, bill.outstanding.min(p.remaining_amount).shown(units));
                    self.open_bills.sort_by_key(|bill| bill.id != id);
                }
                self.dialog = Some(Dialog::Allocate {
                    allocation_date,
                    reference: String::new(),
                    description: String::new(),
                    amounts,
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

    fn bill_short_label(&self, doc_id: i64) -> String {
        if let Some(b) = self.open_bills.iter().find(|b| b.id == doc_id) {
            format!("Bill {}", f::number(b.number))
        } else if let Some(d) = self.bills.get(&doc_id) {
            format!("Bill {}", f::number(d.document_number))
        } else {
            format!("Bill #{doc_id}")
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
                        self.flash = Some((StatusKind::Success, "Advance applied.".into()));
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
                            *notice = Some(bilibi_ui::forbidden("do that"));
                        }
                        Ok(false)
                    }
                    Written::Changed => {
                        if let Some(Dialog::Allocate { notice, .. }) = &mut self.dialog {
                            *notice = Some(bilibi_ui::stale_record().into());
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
                            *notice = Some(bilibi_ui::forbidden("do that"));
                        }
                        Ok(false)
                    }
                    Written::Changed => {
                        if let Some(Dialog::ReverseAdvance { notice, .. }) = &mut self.dialog {
                            *notice = Some(bilibi_ui::stale_record().into());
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
                            *notice = Some(bilibi_ui::forbidden("do that"));
                        }
                        Ok(false)
                    }
                    Written::Changed => {
                        if let Some(Dialog::ReverseAllocation { notice, .. }) = &mut self.dialog {
                            *notice = Some(bilibi_ui::stale_record().into());
                        }
                        Ok(false)
                    }
                }
            }
            _ => Err(Error::Invalid),
        }
    }
}

/// Reads all `prefix[key]` keys from a live event as typed.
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
            let mut notice = None;
            let reload = match r.input {
                LiveInput::Refresh => true,
                LiveInput::Params(values) => {
                    self.requested = RecordActions::requested(values);
                    self.for_bill = params::positive_id(values.get("bill").map(String::as_str));
                    true
                }
                LiveInput::Event(v) => {
                    let reload = self.event(r.db, r.scope, r.credential, v).await?;
                    notice = self.flash.clone().or_else(|| match self.dialog.as_ref()? {
                        Dialog::Allocate { notice, .. }
                        | Dialog::ReverseAdvance { notice, .. }
                        | Dialog::ReverseAllocation { notice, .. } => {
                            notice.clone().map(|text| (StatusKind::Error, text))
                        }
                    });
                    reload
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
