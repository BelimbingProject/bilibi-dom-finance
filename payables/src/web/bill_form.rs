//! Recording a bill or a debit note, and correcting a draft: the Bills list's
//! dialog, as New invoice is the Invoices list's (one thing, one door: no page
//! of its own). The list opens it from "+ Bill", from a bill's "Correct draft"
//! (`?correct=`) and "Record debit note" (`?debit_note=`). It saves the same
//! draft through the `finance.payables.bill.create`, `.bill.replace_draft` and
//! `.debit_note.create` contracts the agent doors call, and leaves approving
//! and posting to the bill's own page.
mod fill;
mod orders;
pub(super) mod setup;
mod view;

use super::{bill_accounts, company, format as f, record_id, render, Pages, Written, INDEX};
use crate::{
    document_tax::{self, BillTax, TaxGroup, TaxedLine},
    order_lines::BillableLine,
    Document, TaxCode, Vendor, APPROVE_DOCUMENTS, CREATE_DOCUMENTS,
};
use askama::Template;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{MinorUnits, Money};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    error_sentence, params, AddMore, Alert, BesideUpload, Button, ButtonVariant, Choice, Combobox,
    ErrorSummary, Fact, Facts, Field, Html, InputKind, Modal, ModalWidth, StatusKind, UploadSpec,
    Uploads,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

const INVOICE_FILE: &str = "invoice_file";
const MAX_LINES: usize = 100;
// The browser sends a field as `bill[<key>]`; a line's are `line_<id>_<field>`.
const PREFIX: &str = "bill";

#[derive(Clone, Default)]
struct Line {
    id: u32,
    description: String,
    account: String,
    tax: String,
    tariff: String,
    amount: String,
    /// The order line this line bills, with its order's facts when they can
    /// be read (both stay here; the browser never sends them), and the
    /// quantity billed against it.
    order_line: Option<i64>,
    order: Option<BillableLine>,
    quantity: String,
    /// What the order last put in `amount`.
    filled_amount: String,
    /// A reference an agent stored; it has no field here and is kept as it was.
    external: Option<String>,
    /// What the vendor's defaults last put in `account` and `tax`.
    filled_account: String,
    filled_tax: String,
    /// Chosen value id for each dimension, as the combobox posted it.
    tags: BTreeMap<i64, String>,
}

/// One active analytical dimension and the values a bill line may carry.
#[derive(Clone)]
struct DimensionOffer {
    id: i64,
    name: String,
    values: Vec<DimensionValueOffer>,
}

#[derive(Clone)]
struct DimensionValueOffer {
    id: i64,
    name: String,
    code: String,
}

#[derive(Default)]
struct Draft {
    vendor: String,
    number: String,
    date: String,
    due: String,
    /// What the vendor's terms last put in `due`.
    filled_due: String,
    currency: String,
    exchange_rate: String,
    /// What the spot-rate lookup last put in `exchange_rate`.
    filled_rate: String,
    rate_note: String,
    description: String,
    lines: Vec<Line>,
    next: u32,
    /// The tax the person typed for a code, from the supplier's document.
    /// A code without one takes what the lines come to.
    taxes: BTreeMap<i64, String>,
}

/// What the lines come to.
struct Worked {
    net: Decimal,
    taxes: Vec<TaxGroup>,
    /// Whether every line has an amount.
    complete: bool,
}

impl Worked {
    fn tax(&self) -> Decimal {
        self.taxes.iter().map(|g| g.tax).sum()
    }
    fn tax_of(&self, code: i64) -> Decimal {
        let of_code = self.taxes.iter().filter(|g| g.tax_code_id == code);
        of_code.map(|g| g.tax).sum()
    }
    /// The amount before tax and the tax of the lines with `code`.
    fn of_code(&self, code: i64) -> (Decimal, Decimal) {
        let of_code = self.taxes.iter().filter(|g| g.tax_code_id == code);
        (of_code.map(|g| g.taxable).sum(), self.tax_of(code))
    }
    /// The tax codes of the lines, in the order they first use them.
    fn codes(&self) -> Vec<i64> {
        let mut codes: Vec<i64> = self.taxes.iter().map(|g| g.tax_code_id).collect();
        codes.dedup();
        codes
    }
}

impl Draft {
    fn add_line(&mut self) {
        self.next += 1;
        self.lines.push(Line {
            id: self.next,
            ..Line::default()
        });
    }
}

pub(super) struct BillForm {
    pages: Pages,
    note: bool,
    /// The posted bill a debit note takes back from.
    for_bill: Option<i64>,
    /// The draft this form replaces when saved.
    correcting: Option<i64>,
    source: Option<Document>,
    draft: Draft,
    fill: fill::Fill,
    pub(super) uploads: Option<Uploads>,
    started: bool,
    errors: Vec<(String, String)>,
    submitted: bool,
    notice: Option<String>,
    /// What the form did on its own because of a change.
    told: Option<String>,
    offers: orders::Offers,
    suppliers: Vec<Vendor>,
    accounts: bill_accounts::Offered,
    taxes: Vec<TaxCode>,
    currencies: Vec<super::fx::CurrencyOption>,
    units: Option<MinorUnits>,
    currency: String,
    unavailable: Option<setup::Stop>,
    /// Setup that stops a bill being posted, not recorded.
    soon: Vec<setup::Step>,
    dimensions: Vec<DimensionOffer>,
    /// The tax of the bill a debit note takes from.
    bill_taxes: Vec<BillTax>,
}

impl BillForm {
    pub(super) fn new(pages: Pages, note: bool, query: &HashMap<String, String>) -> Result<Self> {
        let id = |key: &str| params::positive_id(query.get(key).map(String::as_str));
        Ok(Self {
            pages,
            note,
            for_bill: if note { id("bill") } else { None },
            correcting: if note { None } else { id("correct") },
            source: None,
            draft: Draft::default(),
            fill: fill::Fill::default(),
            uploads: None,
            started: false,
            errors: vec![],
            submitted: false,
            notice: None,
            told: None,
            offers: orders::Offers::default(),
            suppliers: vec![],
            accounts: bill_accounts::Offered::default(),
            taxes: vec![],
            currencies: vec![],
            units: None,
            currency: String::new(),
            unavailable: None,
            soon: Vec::new(),
            dimensions: Vec::new(),
            bill_taxes: Vec::new(),
        })
    }

    fn doc_currency(&self) -> &str {
        if self.draft.currency.is_empty() {
            &self.currency
        } else {
            &self.draft.currency
        }
    }

    fn doc_units(&self) -> Option<MinorUnits> {
        let code = self.doc_currency();
        self.currencies
            .iter()
            .find(|c| c.code == code)
            .map(|c| c.minor_units)
            .or(self.units)
    }

    fn is_foreign(&self) -> bool {
        let code = self.doc_currency();
        !code.is_empty() && !self.currency.is_empty() && code != self.currency
    }

    pub(super) async fn reload(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        self.unavailable = None;
        self.fill
            .owner
            .get_or_insert_with(|| fill::Fill::owner(scope));
        let Some(company) = company(scope) else {
            self.unavailable = Some(setup::Stop::said(
                "Choose a company to record documents for.",
            ));
            return Ok(());
        };
        let book = match setup::book(&self.pages, db, scope, company).await? {
            setup::BookCheck::Open(book) => Some(book),
            setup::BookCheck::NotOpen => None,
            setup::BookCheck::Stop(stop) => {
                self.unavailable = Some(stop);
                return Ok(());
            }
        };
        if let Some(book) = &book {
            self.units = Some(book.minor_units);
            self.currency = book.currency_code.clone();
            self.currencies = self
                .pages
                .currency_options(
                    db,
                    scope,
                    Some(&super::fx::BookCurrency {
                        code: book.currency_code.clone(),
                        minor_units: book.minor_units,
                    }),
                )
                .await;
        }
        let wanted = self.for_bill.or(self.correcting);
        if let (false, Some(id)) = (self.started, wanted) {
            self.source = self
                .pages
                .payables
                .get_document(db, scope, company, id)
                .await
                .ok();
        }
        let source = self.source.as_ref();
        self.accounts = bill_accounts::offered(&self.pages, db, scope, company, source).await;
        if book.is_some() {
            self.dimensions = dimension_offers(&self.pages, db, scope).await;
            self.taxes = self
                .pages
                .payables
                .list_tax_codes(db, scope, company)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|t| t.active)
                .collect();
        }
        if self.started {
            return Ok(());
        }
        if self.note && self.for_bill.is_none() {
            self.unavailable = Some(setup::Stop::said(
                "A debit note is recorded from a posted bill.",
            ));
            return Ok(());
        }
        if wanted.is_some() {
            let usable = self.source.as_ref().is_some_and(|d| {
                d.document_type == "bill"
                    && if self.note {
                        d.status == "posted"
                    } else {
                        d.status == "draft"
                    }
            });
            if !usable {
                self.unavailable = Some(setup::Stop::said(if self.note {
                    "Only a posted bill can be corrected with a debit note."
                } else {
                    "That draft can no longer be corrected here."
                }));
                return Ok(());
            }
        }
        if let Some(bill) = self.for_bill {
            self.bill_taxes = self
                .pages
                .payables
                .bill_taxes(db, scope, company, bill)
                .await
                .map_err(|_| Error::Internal)?;
        }
        let mut suppliers = setup::Suppliers::Usable;
        if !self.note {
            let (usable, state) = self.vendors(db, scope, company).await?;
            self.suppliers = usable;
            suppliers = state;
        }
        if (wanted.is_none() && !self.note) || book.is_none() {
            let (stops, soon) = setup::needed(
                &self.pages,
                db,
                scope,
                company,
                book.is_none(),
                self.accounts.choices.is_empty(),
                suppliers,
            )
            .await?;
            if !stops.is_empty() {
                self.unavailable = Some(setup::Stop::Setup(stops));
                return Ok(());
            }
            self.soon = soon;
        }
        if !self.note
            && self.correcting.is_none()
            && self
                .pages
                .holds(db, scope, bilibi_finance_attachments::CREATE)
                .await?
        {
            self.uploads = Some(Uploads::new([UploadSpec::new(
                INVOICE_FILE,
                bilibi_agent_api::INLINE_FILE_BYTES as u64,
            )
            .accept([
                "application/pdf",
                ".pdf",
                "image/*",
                ".jpg",
                ".jpeg",
                ".png",
            ])
            .not_accepted("Choose a PDF or photo.")]));
        }
        self.start(db, scope).await?;
        if !self.note {
            self.load_orders(db, scope).await;
        }
        Ok(())
    }

    async fn vendors(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
    ) -> Result<(Vec<Vendor>, setup::Suppliers)> {
        let mut input = json!({"company_id":company,"page_size":100,"contacts":false});
        let mut vendors = Vec::new();
        let mut any = false;
        loop {
            let answer = self
                .pages
                .contracts
                .read(db, scope, "finance.payables.vendor.list", &input)
                .await
                .map_err(|_| Error::Forbidden)?;
            for v in answer["result"]["records"].as_array().into_iter().flatten() {
                let v: Vendor = serde_json::from_value(v.clone()).map_err(|_| Error::Internal)?;
                any = true;
                if v.active && v.party.status == "active" {
                    vendors.push(v);
                }
            }
            if answer["result"]["next_after_id"].is_null() {
                break;
            }
            input["after_id"] = answer["result"]["next_after_id"].clone();
        }
        let state = if !vendors.is_empty() {
            setup::Suppliers::Usable
        } else if any {
            setup::Suppliers::NoneUsable
        } else {
            setup::Suppliers::None
        };
        Ok((vendors, state))
    }

    /// The first values of the form: today, or the draft being corrected.
    async fn start(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<()> {
        let book_units = self.units.ok_or(Error::Internal)?;
        let mut draft = Draft::default();
        match (&self.source, self.note) {
            (Some(d), false) => {
                let doc_units = self
                    .currencies
                    .iter()
                    .find(|c| c.code == d.currency_code)
                    .map(|c| c.minor_units)
                    .unwrap_or(book_units);
                draft.vendor = d.vendor_id.map(|id| id.to_string()).unwrap_or_default();
                draft.number = d.party_document_number.clone().unwrap_or_default();
                draft.date = d.document_date.to_string();
                draft.due = d.due_date.to_string();
                draft.currency = d.currency_code.clone();
                if d.currency_code != self.currency {
                    draft.exchange_rate = d.exchange_rate.normalize().to_string();
                }
                draft.description = d.description.clone().unwrap_or_default();
                for l in &d.lines {
                    draft.add_line();
                    let line = draft.lines.last_mut().ok_or(Error::Internal)?;
                    line.description = l.description.clone();
                    line.account = l.account_id.to_string();
                    line.tax = l.tax_code_id.map(|t| t.to_string()).unwrap_or_default();
                    line.tariff = l.tariff_code.clone();
                    line.amount = l.amount.shown(doc_units);
                    line.order_line = l.order_line_id;
                    line.quantity = l
                        .quantity
                        .map(|q| q.normalize().to_string())
                        .unwrap_or_default();
                    line.external = l.external_order_line_id.clone();
                    for tag in &l.dimensions {
                        line.tags.insert(tag.dimension_id, tag.value_id.to_string());
                    }
                }
            }
            (Some(b), true) => {
                draft.date = self.pages.today(db, scope).await?.to_string();
                draft.currency = b.currency_code.clone();
                if b.currency_code != self.currency {
                    draft.exchange_rate = b.exchange_rate.normalize().to_string();
                }
                draft.add_line();
            }
            _ => {
                draft.date = self.pages.today(db, scope).await?.to_string();
                draft.currency = self.currency.clone();
                draft.add_line();
            }
        }
        self.draft = draft;
        if !self.note
            && !self.draft.due.is_empty()
            && self.terms_due().as_deref() == Some(self.draft.due.as_str())
        {
            self.draft.filled_due = self.draft.due.clone();
        }
        if let (Some(d), false) = (&self.source, self.note) {
            let units = self.doc_units().ok_or(Error::Internal)?;
            let mut saved: BTreeMap<i64, Decimal> = BTreeMap::new();
            for tax in &d.tax_lines {
                *saved.entry(tax.tax_code_id).or_default() += tax.tax_amount.amount();
            }
            // Opening a draft never changes its tax: a saved figure the lines
            // do not come to stays until a line changes.
            if let Some(lines) = self.worked(&BTreeMap::new()) {
                saved.retain(|code, tax| lines.tax_of(*code) != *tax);
            }
            for (code, tax) in saved {
                let tax = Money::new(tax, units).map_err(|_| Error::Internal)?;
                self.draft.taxes.insert(code, tax.shown(units));
            }
        }
        self.started = true;
        Ok(())
    }

    /// Reads the browser's fields into the draft. Returns whether currency or date changed.
    fn read(&mut self, v: &Value) -> (bool, bool) {
        let mut fields: HashMap<&str, &str> = HashMap::new();
        let mut lines: BTreeMap<u32, Line> = BTreeMap::new();
        let mut any_line = false;
        let worked_before = self.worked(&BTreeMap::new());
        let typed_before = self.draft.taxes.clone();
        for (name, value) in v.as_object().into_iter().flatten() {
            let Some(key) = name
                .strip_prefix(PREFIX)
                .and_then(|n| n.strip_prefix('['))
                .and_then(|n| n.strip_suffix(']'))
            else {
                continue;
            };
            let Some(text) = value.as_str() else { continue };
            if let Some((id, field)) = key
                .strip_prefix("line_")
                .and_then(|k| k.split_once('_'))
                .and_then(|(id, field)| Some((id.parse::<u32>().ok()?, field)))
            {
                any_line = true;
                let line = lines.entry(id).or_insert_with(|| Line {
                    id,
                    ..Line::default()
                });
                match field {
                    "description" => line.description = text.into(),
                    "account" => line.account = text.into(),
                    "tax" => line.tax = text.into(),
                    "tariff" => line.tariff = text.into(),
                    "amount" => line.amount = text.into(),
                    "quantity" => line.quantity = text.into(),
                    field if field.starts_with("dim_") => {
                        if let Ok(id) = field.trim_start_matches("dim_").parse::<i64>() {
                            if !text.trim().is_empty() {
                                line.tags.insert(id, text.into());
                            }
                        }
                    }
                    _ => {}
                }
            } else {
                fields.insert(key, text);
            }
        }
        let from_user = v.get("type").is_some();
        if self.uploads.is_some() && from_user {
            self.fill
                .track(&self.draft, &mut fields, v["type"] == "edit");
        }
        let units = self.doc_units();
        let d = &mut self.draft;
        let take = |fields: &HashMap<&str, &str>, key: &str, into: &mut String| {
            if let Some(text) = fields.get(key) {
                *into = (*text).into();
            }
        };
        let previous = d.vendor.clone();
        let prev_currency = d.currency.clone();
        let prev_date = d.date.clone();
        take(&fields, "vendor", &mut d.vendor);
        take(&fields, "number", &mut d.number);
        take(&fields, "date", &mut d.date);
        take(&fields, "due", &mut d.due);
        if !self.note {
            take(&fields, "currency", &mut d.currency);
            d.currency = d.currency.trim().to_ascii_uppercase();
            if d.currency.is_empty() {
                d.currency = self.currency.clone();
            }
            let prev_rate = d.exchange_rate.clone();
            take(&fields, "exchange_rate", &mut d.exchange_rate);
            if d.exchange_rate != prev_rate && d.exchange_rate != d.filled_rate {
                d.rate_note.clear();
            }
        }
        take(&fields, "description", &mut d.description);
        if d.currency == self.currency {
            d.exchange_rate.clear();
            d.filled_rate.clear();
            d.rate_note.clear();
        }
        if any_line {
            let before = std::mem::take(&mut d.lines);
            d.lines = lines.into_values().collect();
            for line in &mut d.lines {
                if let Some(old) = before.iter().find(|o| o.id == line.id) {
                    line.filled_account = old.filled_account.clone();
                    line.filled_tax = old.filled_tax.clone();
                    line.filled_amount = old.filled_amount.clone();
                    line.order_line = old.order_line;
                    line.order = old.order.clone();
                    line.external = old.external.clone();
                    // The amount follows the quantity until the person types one.
                    if line.order.is_some()
                        && line.quantity != old.quantity
                        && line.amount == old.amount
                        && (line.amount.is_empty() || line.amount == line.filled_amount)
                    {
                        line.fill_amount(units);
                    }
                }
            }
            d.next = d.next.max(d.lines.last().map_or(0, |l| l.id));
        }
        let defaults = self.vendor_defaults();
        let vendor_changed = previous != self.draft.vendor;
        let date_changed = prev_date != self.draft.date;
        if vendor_changed
            && (self.draft.vendor.is_empty()
                || self
                    .suppliers
                    .iter()
                    .any(|v| v.id.to_string() == self.draft.vendor))
        {
            let (account, tax) = defaults;
            for line in &mut self.draft.lines {
                if line.account.is_empty() || line.account == line.filled_account {
                    line.account = account.clone();
                    line.filled_account = account.clone();
                }
                if line.tax.is_empty() || line.tax == line.filled_tax {
                    line.tax = tax.clone();
                    line.filled_tax = tax.clone();
                }
            }
        }
        if (vendor_changed || date_changed)
            && (from_user || !self.fill.edited("due"))
            && !self.fill.original.contains_key("due")
            && (self.draft.due.is_empty() || self.draft.due == self.draft.filled_due)
        {
            let due = self.terms_due().unwrap_or_default();
            self.draft.due = due.clone();
            self.draft.filled_due = due;
        }
        let d = &mut self.draft;
        for (key, text) in &fields {
            let Some(code) = key
                .strip_prefix("tax_")
                .and_then(|code| code.parse::<i64>().ok())
            else {
                continue;
            };
            // The figure the page had put there comes back beside it: only
            // another one is the person's own.
            let shown = fields.get(format!("tax_{code}_shown").as_str());
            if shown.is_some_and(|shown| shown.trim() == text.trim()) {
                d.taxes.remove(&code);
            } else {
                d.taxes.insert(code, (*text).into());
            }
        }
        let lines = &d.lines;
        d.taxes
            .retain(|code, _| lines.iter().any(|l| l.tax.trim() == code.to_string()));
        self.follow_lines(worked_before, &typed_before);
        let currency_changed = prev_currency != self.draft.currency;
        (currency_changed, date_changed)
    }

    /// The chosen supplier's due date for the current invoice date.
    fn terms_due(&self) -> Option<String> {
        let vendor = self
            .suppliers
            .iter()
            .find(|v| v.id.to_string() == self.draft.vendor)?;
        let date = self.draft.date.parse::<jiff::civil::Date>().ok()?;
        Some(
            date.checked_add(jiff::Span::new().days(i64::from(vendor.payment_terms_days)))
                .map(|d| d.to_string())
                .unwrap_or_default(),
        )
    }

    /// The chosen supplier's usual account and tax code, blank without one.
    fn vendor_defaults(&self) -> (String, String) {
        let vendor = &self.draft.vendor;
        let Some(v) = self.suppliers.iter().find(|v| v.id.to_string() == *vendor) else {
            return Default::default();
        };
        let account = v
            .expense_account_id
            .filter(|id| self.accounts.choices.iter().any(|a| a.id == *id));
        let tax = v
            .tax_code_id
            .filter(|id| self.taxes.iter().any(|t| t.id == *id));
        let text = |id: Option<i64>| id.map(|id| id.to_string()).unwrap_or_default();
        (text(account), text(tax))
    }

    /// Adds a line that starts from the supplier's usual account and tax code.
    fn add_line(&mut self) {
        let (account, tax) = self.vendor_defaults();
        self.draft.add_line();
        if let Some(line) = self.draft.lines.last_mut() {
            line.account = account.clone();
            line.filled_account = account;
            line.tax = tax.clone();
            line.filled_tax = tax;
        }
    }

    /// Drops each tax typed before a change to the lines of its code, so the
    /// field follows the lines again.
    fn follow_lines(&mut self, before: Option<Worked>, typed: &BTreeMap<i64, String>) {
        let (Some(before), Some(after)) = (before, self.worked(&BTreeMap::new())) else {
            return;
        };
        self.draft.taxes.retain(|code, text| {
            typed.get(code) != Some(text) || before.of_code(*code) == after.of_code(*code)
        });
    }

    async fn refresh_spot_rate(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        force: bool,
    ) {
        if self.note {
            return;
        }
        if !self.is_foreign() {
            self.draft.exchange_rate.clear();
            self.draft.filled_rate.clear();
            self.draft.rate_note.clear();
            return;
        }
        let auto_filled = self.draft.exchange_rate.trim().is_empty()
            || self.draft.exchange_rate == self.draft.filled_rate;
        if !force && !auto_filled {
            return;
        }
        let code = self.doc_currency().to_owned();
        let date = self.draft.date.clone();
        if date.trim().is_empty() {
            return;
        }
        match self
            .pages
            .lookup_spot_rate(db, scope, &code, &self.currency, &date)
            .await
        {
            Some((rate, effective)) => {
                self.draft.rate_note =
                    super::fx::spot_rate_hint(&rate, &effective, &code, &self.currency);
                self.draft.filled_rate = rate.clone();
                self.draft.exchange_rate = rate;
            }
            None => {
                if force || auto_filled {
                    self.draft.exchange_rate.clear();
                    self.draft.filled_rate.clear();
                }
                self.draft.rate_note = format!(
                    "No spot rate on or before {}. Enter an exchange rate (1 {code} = ? {}).",
                    bilibi_finance_ledger::dates::display_text(&date),
                    self.currency
                );
            }
        }
    }

    /// The contract's input, leaving out what the person left blank so its
    /// own words say what is missing.
    fn input(&self, company: i64) -> Value {
        let d = &self.draft;
        let mut v = json!({"company_id": company});
        if let Some(bill) = self.for_bill {
            v["bill_id"] = json!(bill);
        } else {
            if let Ok(id) = d.vendor.parse::<i64>() {
                v["vendor_id"] = json!(id);
            }
        }
        put(&mut v, "party_document_number", &d.number);
        put(&mut v, "document_date", &d.date);
        put(&mut v, "due_date", &d.due);
        if !self.note && !d.currency.trim().is_empty() {
            put(&mut v, "currency_code", &d.currency);
        }
        if !self.note && self.is_foreign() {
            put(&mut v, "exchange_rate", &d.exchange_rate);
        }
        put(&mut v, "description", &d.description);
        v["lines"] = json!(d
            .lines
            .iter()
            .map(|l| {
                let mut line = json!({});
                if !l.description.trim().is_empty() {
                    line["description"] = json!(l.description.trim());
                }
                if let Ok(id) = l.account.trim().parse::<i64>() {
                    line["account_id"] = json!(id);
                }
                if let Ok(id) = l.tax.trim().parse::<i64>() {
                    line["tax_code_id"] = json!(id);
                }
                if !l.tariff.trim().is_empty() {
                    line["tariff_code"] = json!(l.tariff.trim());
                }
                if !l.amount.trim().is_empty() {
                    line["amount"] = json!(l.amount.trim());
                }
                if let Some(id) = l.order_line {
                    line["order_line_id"] = json!(id);
                    put(&mut line, "quantity", &l.quantity);
                }
                if let Some(external) = &l.external {
                    line["external_order_line_id"] = json!(external);
                }
                let tags: Vec<Value> = l
                    .tags
                    .iter()
                    .filter_map(|(dimension_id, value)| {
                        let value_id = value.parse::<i64>().ok()?;
                        (value_id > 0)
                            .then(|| json!({"dimension_id": dimension_id, "value_id": value_id}))
                    })
                    .collect();
                if !tags.is_empty() {
                    line["dimensions"] = json!(tags);
                }
                line
            })
            .collect::<Vec<_>>());
        let taxes: Vec<Value> = self
            .sent_taxes()
            .iter()
            .map(|(code, text)| json!({"tax_code_id": code, "tax_amount": text.trim()}))
            .collect();
        if !taxes.is_empty() {
            v["tax_lines"] = json!(taxes);
        }
        v
    }

    /// The typed taxes that differ from what the lines come to.
    fn sent_taxes(&self) -> Vec<(i64, &str)> {
        let lines = self.worked(&BTreeMap::new());
        let stated = self.stated();
        self.draft
            .taxes
            .iter()
            .filter(|(_, text)| !text.trim().is_empty())
            .filter(|(code, _)| match (&lines, stated.get(code)) {
                (Some(lines), Some(tax)) => lines.tax_of(**code) != *tax,
                _ => true,
            })
            .map(|(code, text)| (*code, text.as_str()))
            .collect()
    }

    /// The typed taxes that are amounts.
    fn stated(&self) -> BTreeMap<i64, Decimal> {
        let Some(units) = self.doc_units() else {
            return BTreeMap::new();
        };
        self.draft
            .taxes
            .iter()
            .filter_map(|(code, text)| Some((*code, Money::parse(text, units).ok()?.amount())))
            .filter(|(_, tax)| *tax >= Decimal::ZERO)
            .collect()
    }

    /// Net and taxes as the facade will work them out, with the `stated`
    /// taxes in place of the lines' own.
    fn worked(&self, stated: &BTreeMap<i64, Decimal>) -> Option<Worked> {
        let units = self.doc_units()?;
        let mut worked = Worked {
            net: Decimal::ZERO,
            taxes: vec![],
            complete: true,
        };
        let mut taxed = vec![];
        for l in &self.draft.lines {
            let Ok(amount) = Money::parse(&l.amount, units) else {
                worked.complete = false;
                continue;
            };
            worked.net += amount.amount();
            let code = l.tax.trim().parse::<i64>().ok();
            if let Some(code) = code.and_then(|id| self.taxes.iter().find(|t| t.id == id)) {
                if amount.is_positive() {
                    taxed.push(TaxedLine {
                        tax_code_id: code.id,
                        tariff_code: l.tariff.trim().to_owned(),
                        rate: document_tax::rate(&self.bill_taxes, code.id, code.rate),
                        amount: amount.amount(),
                    });
                }
            }
        }
        worked.taxes = document_tax::groups(&taxed, stated, &self.bill_taxes, units.places())?;
        Some(worked)
    }

    /// The tax a contract path is about: the one it numbers, or the first
    /// typed one that is not an amount.
    fn refused_tax(&self, path: &str) -> Option<i64> {
        let sent = self.sent_taxes();
        let numbered = path
            .strip_prefix("tax_lines.")
            .and_then(|rest| rest.split('.').next()?.parse::<usize>().ok());
        let stated = self.stated();
        let at = numbered.unwrap_or_else(|| {
            sent.iter()
                .position(|(code, _)| !stated.contains_key(code))
                .unwrap_or(0)
        });
        sent.get(at).map(|(code, _)| *code)
    }

    fn problems(&mut self, fields: BTreeMap<String, Vec<String>>) {
        self.errors = fields
            .into_iter()
            .flat_map(|(path, messages)| messages.into_iter().map(move |m| (path.clone(), m)))
            .collect();
    }

    /// The element a contract path belongs to and the name its sentence uses.
    fn locate(&self, path: &str) -> Option<(String, String)> {
        let top = |id: &str, label: &str| Some((format!("payables-record-{id}"), label.to_owned()));
        match path {
            "vendor_id" => top("vendor", "Supplier"),
            "party_document_number" => top("number", "Supplier invoice number"),
            "document_date" => top("date", "Date"),
            "due_date" => top("due", "Due date"),
            "currency_code" => top("currency", "Currency"),
            "exchange_rate" => top("exchange-rate", "Exchange rate"),
            "description" => top("description", "Description"),
            "lines" => Some(("payables-record-add-line".into(), "Lines".into())),
            path if path.starts_with("tax_") => {
                let code = self.refused_tax(path)?;
                top(&format!("tax-{code}"), "Tax")
            }
            _ => {
                let rest = path.strip_prefix("lines.")?;
                let (index, field) = rest.split_once('.')?;
                let line = self.draft.lines.get(index.parse::<usize>().ok()?)?;
                let (element, label) = match field {
                    "description" => ("description".to_owned(), "description".to_owned()),
                    "account_id" => ("account".to_owned(), "account".to_owned()),
                    "tax_code_id" => ("tax".to_owned(), "tax code".to_owned()),
                    "tariff_code" => ("tariff".to_owned(), "tariff code".to_owned()),
                    "amount" => ("amount".to_owned(), "amount".to_owned()),
                    "quantity" => ("quantity".to_owned(), "quantity".to_owned()),
                    "order_line_id" => ("quantity".to_owned(), "purchase order line".to_owned()),
                    "dimensions" => {
                        let offer = self.dimensions.first()?;
                        (format!("dim-{}", offer.id), offer.name.to_lowercase())
                    }
                    _ => return None,
                };
                Some((
                    format!("payables-record-line-{}-{element}", line.id),
                    format!("Line {} {label}", index.parse::<usize>().ok()? + 1),
                ))
            }
        }
    }

    fn errors_for(&self, element: &str) -> Vec<String> {
        self.errors
            .iter()
            .filter_map(|(path, message)| {
                let (id, label) = self.locate(path)?;
                (id == element).then(|| error_sentence(&label, message))
            })
            .collect()
    }

    async fn save(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<Option<String>> {
        self.submitted = true;
        self.errors.clear();
        self.notice = None;
        let Some(company) = company(scope) else {
            self.notice = Some("Choose a company first.".into());
            return Ok(None);
        };
        // A draft cannot be edited: the corrected one replaces it, voiding the
        // old draft in the same step, so a refusal leaves the old draft as it was.
        let (contract, input) = if self.note {
            ("finance.payables.debit_note.create", self.input(company))
        } else if let Some(old) = self.correcting {
            let mut input = self.input(company);
            input["document_id"] = json!(old);
            ("finance.payables.bill.replace_draft", input)
        } else {
            let mut input = self.input(company);
            if let Some(uploads) = &self.uploads {
                if uploads.in_progress(INVOICE_FILE) {
                    self.notice = Some("Wait for the invoice file to finish uploading.".into());
                    return Ok(None);
                }
                if !uploads.errors(INVOICE_FILE).is_empty()
                    || uploads.entries(INVOICE_FILE).any(|entry| !entry.valid())
                {
                    self.notice =
                        Some("Remove or replace the invoice file before you save.".into());
                    return Ok(None);
                }
                // bill.create binds inline files to the reviewed draft. Borrow
                // the upload so a refusal keeps the file until the dialog closes.
                if let Some(file) = uploads.ready(INVOICE_FILE).first() {
                    input["attachments"] = json!([{
                        "file_name": file.name,
                        "content": STANDARD.encode(file.bytes),
                    }]);
                }
            }
            ("finance.payables.bill.create", input)
        };
        let written = self
            .pages
            .write(db, scope, credential, "save", contract, input)
            .await?;
        match written {
            Written::Done(result) => {
                let id = record_id(&result);
                Ok(id.map(|id| format!("{INDEX}/{id}")))
            }
            Written::Forbidden => {
                self.notice = Some(bilibi_ui::forbidden(if self.correcting.is_some() {
                    "replace this draft"
                } else if self.note {
                    "record debit notes"
                } else {
                    "record bills"
                }));
                Ok(None)
            }
            Written::Changed => {
                self.notice = Some(bilibi_ui::stale_record().into());
                Ok(None)
            }
            Written::Fields(fields) => {
                self.problems(fields);
                if self.errors.iter().any(|(path, _)| path == "base")
                    || self.errors.iter().all(|(p, _)| self.locate(p).is_none())
                {
                    let loose: Vec<_> = self
                        .errors
                        .iter()
                        .filter(|(p, _)| self.locate(p).is_none())
                        .map(|(_, m)| m.as_str())
                        .collect();
                    self.notice = Some(loose.join(" "));
                }
                if self.notice.is_none() && self.errors.is_empty() {
                    self.notice = Some("Not saved, so check and try again.".into());
                }
                Ok(None)
            }
        }
    }

    /// The dialog: the form, or why nothing can be recorded, always with a
    /// way out (Cancel, and Escape through the dialog's cancel event).
    pub(super) fn dialog(&self) -> Result<Html> {
        let preview = self
            .uploads
            .as_ref()
            .and_then(|uploads| uploads.preview(INVOICE_FILE, "payables-record-preview"));
        let width = if preview.is_some() {
            ModalWidth::Document
        } else {
            ModalWidth::Wide
        };
        let title = if self.note {
            "New debit note - draft"
        } else if self.source.is_some() {
            "Correct draft bill"
        } else {
            "New bill - draft"
        };
        let body = match &self.unavailable {
            Some(stop) => stop.body(render(Button {
                id: "payables-record-close",
                button_type: "button",
                event: "cancel_record",
                body: Html::text("Close"),
                ..Button::default()
            })?)?,
            None => {
                let mut body = setup::heads_up("payables-record-heads-up", &self.soon)?;
                body.push(&Html::raw(self.body()?));
                render(BesideUpload {
                    id: "payables-record-beside",
                    preview,
                    body,
                })?
            }
        };
        render(Modal {
            id: "payables-record-modal",
            title,
            description: "Saving a draft does not post it to the books.",
            cancel_event: "cancel_record",
            width,
            body,
            ..Modal::default()
        })
    }

    /// The success message the list shows once a draft is saved.
    pub(super) fn saved(&self) -> String {
        format!(
            "{} saved as a draft. Approve it when it is ready.",
            if self.note { "Debit note" } else { "Bill" }
        )
    }

    /// One event of the dialog; `Some(address)` when a saved draft should be
    /// opened (its own page).
    pub(super) async fn act(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<Option<String>> {
        let kind = v["type"].as_str().ok_or(Error::Invalid)?;
        match kind {
            "edit" => {
                self.errors.clear();
                self.notice = None;
                self.told = None;
                let supplier = self.draft.vendor.clone();
                let (currency_changed, date_changed) = self.read(v);
                if !self.note && (currency_changed || date_changed) {
                    self.refresh_spot_rate(db, scope, currency_changed).await;
                }
                if !self.note {
                    let (searched, chosen) = self.read_order(v);
                    let moved = supplier != self.draft.vendor;
                    if moved {
                        self.leave_orders();
                    } else if let Some(chosen) = &chosen {
                        self.pick_order(db, scope, chosen).await;
                    }
                    if searched || moved || chosen.is_some() {
                        self.find_orders(db, scope).await;
                    }
                }
            }
            "add_line" => {
                self.errors.clear();
                if self.draft.lines.len() < MAX_LINES {
                    self.add_line();
                }
            }
            "remove_line" => {
                self.errors.clear();
                if let Some(id) = v["line"].as_str().and_then(|s| s.parse::<u32>().ok()) {
                    self.told = None;
                    self.remove_line(id);
                    self.find_orders(db, scope).await;
                }
            }
            "save" => {
                self.fill.stop();
                let needed = if self.correcting.is_some() {
                    [CREATE_DOCUMENTS, APPROVE_DOCUMENTS].to_vec()
                } else {
                    [CREATE_DOCUMENTS].to_vec()
                };
                self.read(v);
                let mut allowed = true;
                for capability in needed {
                    allowed &= self.pages.allowed(db, scope, capability).await?;
                }
                if !allowed {
                    self.notice = Some(bilibi_ui::forbidden("record this document"));
                } else {
                    return self.save(db, scope, credential).await;
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(None)
    }
}

/// Sets `key` unless the person left the field blank.
fn put(v: &mut Value, key: &str, text: &str) {
    if !text.trim().is_empty() {
        v[key] = json!(text.trim());
    }
}

/// Active dimensions and their active values. A refused catalog read leaves
/// the bill form without tag choices; posting still checks required rules.
async fn dimension_offers(
    pages: &Pages,
    db: &mut bilibi_database::Db,
    scope: &Scope,
) -> Vec<DimensionOffer> {
    let Some(company) = company(scope) else {
        return Vec::new();
    };
    let Ok(listed) = pages
        .contracts
        .read(
            db,
            scope,
            "finance.ledger.dimension.list",
            &json!({"company_id": company}),
        )
        .await
    else {
        return Vec::new();
    };
    let mut offers = Vec::new();
    for record in listed["result"]["records"].as_array().into_iter().flatten() {
        if record["is_active"] != json!(true) {
            continue;
        }
        let Some(id) = record["id"].as_i64() else {
            continue;
        };
        let Ok(detail) = pages
            .contracts
            .read(
                db,
                scope,
                "finance.ledger.dimension.get",
                &json!({"company_id": company, "dimension_id": id}),
            )
            .await
        else {
            return offers;
        };
        let mut values = Vec::new();
        for row in detail["result"]["values"].as_array().into_iter().flatten() {
            if row["is_active"] != json!(true) {
                continue;
            }
            let Some(value_id) = row["id"].as_i64() else {
                continue;
            };
            values.push(DimensionValueOffer {
                id: value_id,
                name: row["name"].as_str().unwrap_or("Value").to_owned(),
                code: row["code"].as_str().unwrap_or("").to_owned(),
            });
        }
        values.sort_by(|left, right| left.name.cmp(&right.name));
        offers.push(DimensionOffer {
            id,
            name: record["name"].as_str().unwrap_or("Dimension").to_owned(),
            values,
        });
    }
    offers.sort_by(|left, right| left.name.cmp(&right.name));
    offers
}
