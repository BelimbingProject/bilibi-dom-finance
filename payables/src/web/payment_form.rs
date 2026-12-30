//! Requesting a supplier payment: the supplier, the account it is paid from
//! and how much goes to each bill still owed. Bilimbi's payables had no page
//! for it; this saves the request through `finance.payables.payment.submit`,
//! the contract the agent doors call. Someone else approves it afterwards.
use super::{company, format as f, record_id, render, Pages, Written, PAYMENTS};
use crate::{AgedDocument, AgedParty, AgingQuery, SUBMIT_PAYMENTS};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{Account, AccountType, MinorUnits, Money, MoneySeen};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    error_sentence,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Alert, Attrs, BackLink, Button, ButtonVariant, Choice, Combobox, EmptyState,
    ErrorSummary, Facts, Field, Html, InputKind, StatusKind,
};
use jiff::civil::Date;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const PREFIX: &str = "payment";

#[derive(Default)]
struct Draft {
    date: String,
    party: String,
    account: String,
    exchange_rate: String,
    rate_note: String,
    rate_currency: String,
    rate_date: String,
    reference: String,
    description: String,
    amounts: BTreeMap<i64, String>,
    /// Paid by cheque, cash or online banking: kept out of payment files.
    already_paid: bool,
}

pub(super) struct PaymentForm {
    pages: Pages,
    for_bill: Option<i64>,
    /// Money another page saw leave and sent here to pay bills with (a bank
    /// statement line), with the page to go back to once it is saved.
    seen: Option<MoneySeen>,
    draft: Draft,
    started: bool,
    errors: Vec<(String, String)>,
    asked: Vec<i64>,
    submitted: bool,
    notice: Option<String>,
    owed: Vec<AgedParty>,
    advances: super::advances::Available,
    accounts: Vec<Account>,
    units: Option<MinorUnits>,
    units_map: super::fx::UnitsMap,
    currency: String,
    unavailable: Option<&'static str>,
    book_not_open_company: Option<i64>,
}

impl PaymentForm {
    pub(super) fn new(pages: Pages, query: &HashMap<String, String>) -> Result<Self> {
        Ok(Self {
            pages,
            for_bill: params::positive_id(query.get("bill").map(String::as_str)),
            seen: MoneySeen::read(query),
            draft: Draft::default(),
            started: false,
            errors: vec![],
            asked: vec![],
            submitted: false,
            notice: None,
            owed: vec![],
            advances: Default::default(),
            accounts: vec![],
            units: None,
            units_map: super::fx::UnitsMap::new(),
            currency: String::new(),
            unavailable: None,
            book_not_open_company: None,
        })
    }

    fn selected_bills(&self) -> impl Iterator<Item = &AgedDocument> {
        self.party()
            .into_iter()
            .flat_map(|p| &p.documents)
            .filter(move |doc| {
                self.draft
                    .amounts
                    .get(&doc.id)
                    .is_some_and(|a| !a.trim().is_empty())
            })
    }

    fn active_currency(&self) -> Option<String> {
        if let Some(doc) = self.selected_bills().next() {
            return Some(doc.currency_code.clone());
        }
        let party = self.party()?;
        let first = party.documents.first()?;
        if party
            .documents
            .iter()
            .all(|d| d.currency_code == first.currency_code)
        {
            Some(first.currency_code.clone())
        } else {
            None
        }
    }

    fn is_foreign(&self) -> bool {
        self.active_currency()
            .is_some_and(|c| !self.currency.is_empty() && c != self.currency)
    }

    fn doc_units(&self, code: &str) -> Option<MinorUnits> {
        super::fx::minor_units_for(&self.units_map, self.units, code)
    }

    pub(super) async fn reload(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        self.unavailable = None;
        self.book_not_open_company = None;
        let Some(company) = company(scope) else {
            self.unavailable = Some("Choose a company to request payments for.");
            return Ok(());
        };
        let book = match self.pages.ledger.get_book(db, scope, company).await {
            Ok(book) => book,
            Err(bilibi_finance_ledger::LedgerError::BookNotOpen) => {
                self.book_not_open_company = Some(company);
                self.unavailable = Some("Open this company's book before requesting payments.");
                return Ok(());
            }
            Err(_) => {
                self.unavailable =
                    Some("This company's books are not open yet, or you cannot read them.");
                return Ok(());
            }
        };
        self.units = Some(book.minor_units);
        self.currency = book.currency_code.clone();
        self.units_map = self
            .pages
            .units_map(
                db,
                scope,
                Some(&super::fx::BookCurrency {
                    code: book.currency_code,
                    minor_units: book.minor_units,
                }),
            )
            .await;
        // Keep the full ordered list so clearing amounts restores the choices.
        let linked = self
            .pages
            .ledger
            .bank_linked_account_ids(db, scope, company)
            .await
            .unwrap_or_default();
        self.accounts = bilibi_finance_ledger::money_first(
            self.pages
                .ledger
                .list_accounts(db, scope, company)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|a| {
                    a.postable()
                        && matches!(a.account_type, AccountType::Asset | AccountType::Liability)
                })
                .collect(),
            &linked,
        );
        let starting = !self.started;
        if starting {
            self.draft.date = self.pages.today(db, scope).await?.to_string();
            self.started = true;
            // Start on the account the last request was paid from.
            if let Ok(Some(last)) = self.pages.payables.last_paid_from(db, scope, company).await {
                if self.accounts.iter().any(|a| a.id == last) {
                    self.draft.account = last.to_string();
                }
            }
            if let Some(bill) = self.for_bill {
                self.prefill(db, scope, company, bill).await;
            }
            if let Some(seen) = &self.seen {
                if seen.date.parse::<Date>().is_ok() {
                    self.draft.date = seen.date.clone();
                }
                if let Some(account) = seen
                    .account_id
                    .filter(|id| self.accounts.iter().any(|a| a.id == *id))
                {
                    self.draft.account = account.to_string();
                }
                self.draft.reference = seen.reference.chars().take(100).collect();
                self.draft.description = seen.text.clone();
                // The bank already shows this money leaving.
                self.draft.already_paid = true;
            }
        }
        let as_of = self
            .draft
            .date
            .parse::<Date>()
            .unwrap_or(self.pages.today(db, scope).await?);
        self.owed = match self
            .pages
            .payables
            .aged_payables(db, scope, company, as_of, &AgingQuery::default())
            .await
        {
            Ok(aged) => aged.parties,
            Err(_) => {
                self.unavailable =
                    Some("What is owed to suppliers cannot be read with your current access.");
                vec![]
            }
        };
        // Only a bill dated on or before the payment can be paid by it.
        for party in &mut self.owed {
            party.documents.retain(|d| d.document_date <= as_of);
        }
        self.owed.retain(|p| !p.documents.is_empty());
        if starting {
            self.prefill_seen();
        }
        self.advances = match self.party().and_then(|p| p.vendor_id) {
            Some(vendor) => {
                super::advances::Available::load(&self.pages, db, scope, vendor, None).await?
            }
            None => Default::default(),
        };
        self.sync_spot_rate(db, scope).await;
        Ok(())
    }

    async fn sync_spot_rate(&mut self, db: &mut bilibi_database::Db, scope: &Scope) {
        let Some(cur) = self.active_currency() else {
            self.draft.exchange_rate.clear();
            self.draft.rate_note.clear();
            self.draft.rate_currency.clear();
            return;
        };
        if cur == self.currency {
            self.draft.exchange_rate.clear();
            self.draft.rate_note.clear();
            self.draft.rate_currency.clear();
            return;
        }
        let changed = self.draft.rate_currency != cur || self.draft.rate_date != self.draft.date;
        if !changed
            && (!self.draft.exchange_rate.trim().is_empty() || !self.draft.rate_note.is_empty())
        {
            return;
        }
        self.draft.rate_currency = cur.clone();
        self.draft.rate_date = self.draft.date.clone();
        if self.draft.date.trim().is_empty() {
            return;
        }
        match self
            .pages
            .lookup_spot_rate(db, scope, &cur, &self.currency, &self.draft.date)
            .await
        {
            Some((rate, effective)) => {
                self.draft.rate_note =
                    super::fx::spot_rate_hint(&rate, &effective, &cur, &self.currency);
                self.draft.exchange_rate = rate;
            }
            None => {
                if changed {
                    self.draft.exchange_rate.clear();
                }
                self.draft.rate_note = format!(
                    "No spot rate on or before {}. Enter an exchange rate (1 {cur} = ? {}).",
                    bilibi_finance_ledger::dates::display_text(&self.draft.date),
                    self.currency
                );
            }
        }
    }

    /// For money another page saw leave: the supplier it most likely went
    /// to, with the amount applied to what they are owed.
    fn prefill_seen(&mut self) {
        let (Some(seen), Some(units)) = (&self.seen, self.units) else {
            return;
        };
        let owed: Vec<Vec<rust_decimal::Decimal>> = self
            .owed
            .iter()
            .map(|p| p.documents.iter().map(|d| d.outstanding.amount()).collect())
            .collect();
        let Some(index) = seen.likely(
            self.owed
                .iter()
                .zip(&owed)
                .map(|(p, amounts)| (p.party_name.as_str(), amounts.as_slice())),
        ) else {
            return;
        };
        let party = &self.owed[index];
        self.draft.party = party.party_key.clone();
        self.draft.amounts = party
            .documents
            .iter()
            .zip(seen.split(&owed[index]))
            .filter_map(|(d, take)| {
                Money::new(take, units)
                    .ok()
                    .filter(|m| m.is_positive())
                    .map(|m| (d.id, m.shown(units)))
            })
            .collect();
    }

    /// Starts from a bill that is still owed: its supplier and the whole amount.
    async fn prefill(&mut self, db: &bilibi_database::Db, scope: &Scope, company: i64, bill: i64) {
        let Ok(d) = self
            .pages
            .payables
            .get_document(db, scope, company, bill)
            .await
        else {
            return;
        };
        if d.document_type != "bill" || d.status != "posted" {
            return;
        }
        if let (Some(owed), Some(units)) = (d.outstanding, self.doc_units(&d.currency_code)) {
            if owed.is_positive() {
                self.draft.party = d.party.key.clone();
                self.draft.amounts.insert(d.id, owed.shown(units));
            }
        }
    }

    fn read(&mut self, v: &Value) {
        let mut fields: HashMap<String, String> = HashMap::new();
        let mut amounts: BTreeMap<i64, String> = BTreeMap::new();
        for (name, value) in v.as_object().into_iter().flatten() {
            let Some(key) = name
                .strip_prefix(PREFIX)
                .and_then(|n| n.strip_prefix('['))
                .and_then(|n| n.strip_suffix(']'))
            else {
                continue;
            };
            let Some(text) = (match value {
                Value::String(text) => Some(text.clone()),
                Value::Bool(b) => Some(b.to_string()),
                Value::Array(items) => items
                    .iter()
                    .rev()
                    .find_map(Value::as_str)
                    .map(str::to_string),
                _ => None,
            }) else {
                continue;
            };
            match key
                .strip_prefix("amount_")
                .and_then(|id| id.parse::<i64>().ok())
            {
                Some(id) => {
                    amounts.insert(id, text);
                }
                None => {
                    fields.insert(key.to_owned(), text);
                }
            }
        }
        let d = &mut self.draft;
        let take = |fields: &HashMap<String, String>, key: &str, into: &mut String| {
            if let Some(text) = fields.get(key) {
                *into = text.clone();
            }
        };
        take(&fields, "date", &mut d.date);
        take(&fields, "account", &mut d.account);
        take(&fields, "exchange_rate", &mut d.exchange_rate);
        take(&fields, "reference", &mut d.reference);
        take(&fields, "description", &mut d.description);
        if let Some(text) = fields.get("already_paid") {
            d.already_paid = matches!(text.as_str(), "true" | "on");
        }
        let before = d.party.clone();
        take(&fields, "party", &mut d.party);
        if d.party != before {
            // Amounts belong to one supplier's bills.
            d.amounts.clear();
            d.exchange_rate.clear();
            d.rate_note.clear();
            d.rate_currency.clear();
        } else if !amounts.is_empty() || fields.contains_key("party") {
            d.amounts = amounts;
        }
    }

    fn party(&self) -> Option<&AgedParty> {
        self.owed.iter().find(|p| p.party_key == self.draft.party)
    }

    fn total(&self) -> Option<(Money, MinorUnits, String, bool)> {
        let cur = self
            .active_currency()
            .unwrap_or_else(|| self.currency.clone());
        let units = self.doc_units(&cur)?;
        let mut total = Money::ZERO;
        let mut complete = true;
        for amount in self.draft.amounts.values().filter(|a| !a.trim().is_empty()) {
            match Money::parse(amount, units) {
                Ok(m) => total = total + m,
                Err(_) => complete = false,
            }
        }
        Some((total, units, cur, complete))
    }

    fn locate(&self, path: &str) -> Option<(String, String)> {
        let top = |id: &str, label: &str| Some((format!("payables-pay-{id}"), label.to_owned()));
        match path {
            "payment_date" => top("date", "Payment date"),
            "supplier_key" | "vendor_id" => top("party", "Supplier"),
            "paid_from_account_id" => top("account", "Paid from"),
            "exchange_rate" => top("exchange-rate", "Exchange rate"),
            "reference" => top("reference", "Reference"),
            "description" => top("description", "Description"),
            _ => {
                let rest = path.strip_prefix("allocations.")?;
                let (index, field) = rest.split_once('.')?;
                let doc = self.asked.get(index.parse::<usize>().ok()?)?;
                let bill = self
                    .party()
                    .and_then(|p| p.documents.iter().find(|d| d.id == *doc))
                    .map_or_else(
                        || format!("bill {doc}"),
                        |d| format!("bill #{}", d.document_number),
                    );
                match field {
                    "amount" | "document_id" => Some((
                        format!("payables-pay-amount-{doc}"),
                        format!("Amount for {bill}"),
                    )),
                    _ => None,
                }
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
        self.asked = self
            .draft
            .amounts
            .iter()
            .filter(|(_, a)| !a.trim().is_empty())
            .map(|(id, _)| *id)
            .collect();
        if self.asked.is_empty() {
            self.notice = Some("Enter how much to pay against at least one bill.".into());
            return Ok(None);
        }
        let d = &self.draft;
        let mut input = json!({
            "company_id": company,
            "allocations": self.asked.iter().map(|id| json!({"document_id": id, "amount": d.amounts[id].trim()})).collect::<Vec<_>>(),
        });
        for (key, text) in [
            ("payment_date", &d.date),
            ("supplier_key", &d.party),
            ("reference", &d.reference),
            ("description", &d.description),
        ] {
            if !text.trim().is_empty() {
                input[key] = json!(text.trim());
            }
        }
        if let Some(vendor) = self.party().and_then(|p| p.vendor_id) {
            input["vendor_id"] = json!(vendor);
        }
        if let Ok(id) = d.account.trim().parse::<i64>() {
            input["paid_from_account_id"] = json!(id);
        }
        if d.already_paid {
            input["already_paid"] = json!(true);
        }
        if self.is_foreign() && !d.exchange_rate.trim().is_empty() {
            input["exchange_rate"] = json!(d.exchange_rate.trim());
        }
        match self
            .pages
            .write(
                db,
                scope,
                credential,
                "save_payment",
                "finance.payables.payment.submit",
                input,
            )
            .await?
        {
            Written::Done(result) => {
                // Back to the page that sent the person here; else the request.
                // Nothing is posted yet, so there is no entry to name.
                let back = self.seen.as_ref().and_then(|seen| seen.back(None));
                Ok(back.or_else(|| record_id(&result).map(|id| format!("{PAYMENTS}/{id}"))))
            }
            Written::Forbidden => {
                self.notice = Some(bilibi_ui::forbidden("request payments"));
                Ok(None)
            }
            Written::Changed => {
                self.notice = Some(bilibi_ui::stale_record().into());
                Ok(None)
            }
            Written::Fields(fields) => {
                self.errors = fields
                    .into_iter()
                    .flat_map(|(path, messages)| {
                        messages.into_iter().map(move |m| (path.clone(), m))
                    })
                    .collect();
                let loose: Vec<_> = self
                    .errors
                    .iter()
                    .filter(|(p, _)| self.locate(p).is_none())
                    .map(|(_, m)| m.as_str())
                    .collect();
                if !loose.is_empty() || self.errors.is_empty() {
                    self.notice = Some(if loose.is_empty() {
                        "The request was not saved. Check the form and try again.".into()
                    } else {
                        loose.join(" ")
                    });
                }
                Ok(None)
            }
        }
    }

    /// Reconcile every way amounts change, including bill and statement
    /// prefills and Pay everything owed. Never silently pick another account.
    fn paid_from_choices(&mut self) -> Vec<Choice> {
        let excluded: BTreeSet<_> = self
            .selected_bills()
            .map(|b| b.control_account_id)
            .collect();
        let selected = self.draft.account.parse::<i64>().ok();
        if selected.is_some_and(|id| excluded.contains(&id)) {
            self.draft.account.clear();
        }
        self.accounts
            .iter()
            .filter(|a| !excluded.contains(&a.id))
            .map(|a| Choice::new(&a.name, a.id.to_string()).detail(&a.code))
            .collect()
    }

    pub(super) fn body(&mut self) -> Result<String> {
        let returning = self.seen.as_ref().and_then(|seen| seen.back(None));
        let back = render(BackLink {
            href: returning.as_deref().unwrap_or(PAYMENTS),
            id: "payables-pay-back",
            title: if returning.is_some() {
                "Back"
            } else {
                "Back to payments"
            },
            class: "",
        })?;
        if let Some(why) = self.unavailable {
            let mut empty = EmptyState::missing("Nothing to request here", why);
            empty.id = "payables-pay-unavailable".into();
            if let Some(company_id) = self.book_not_open_company {
                let href = format!("/finance/ledger/books/{company_id}?next={PAYMENTS}/new");
                empty = empty.action(render(Button {
                    id: "payables-pay-open-book",
                    href: &href,
                    variant: ButtonVariant::Primary,
                    body: Html::text("Open the book"),
                    ..Button::default()
                })?);
            }
            return Unavailable {
                back,
                empty: render(empty)?,
            }
            .render()
            .map_err(|_| Error::Internal);
        }
        let units = self.units.ok_or(Error::Internal)?;
        let paid_from = self.paid_from_choices();
        let d = &self.draft;
        let field = |key: &str, element: &str, label: &str, value: &str| {
            Field::in_form(PREFIX, key)
                .id(format!("payables-pay-{element}"))
                .label(label)
                .value(value)
                .errors(self.errors_for(&format!("payables-pay-{element}")))
        };
        let mut details = vec![
            field("date", "date", "Payment date", &d.date)
                .kind(InputKind::Date)
                .required(),
            field("party", "party", "Supplier and amount owed", &d.party)
                .kind(InputKind::Select)
                .prompt("Choose a supplier")
                .options(
                    self.owed
                        .iter()
                        .map(|p| {
                            Choice::new(
                                format!(
                                    "{} · {} {}",
                                    p.party_name,
                                    p.total.display(units),
                                    self.currency
                                ),
                                p.party_key.clone(),
                            )
                        })
                        .collect(),
                )
                .required(),
            field("reference", "reference", "Reference", &d.reference),
            field("description", "description", "Description", &d.description),
        ];
        if let Some(cur) = self.active_currency().filter(|c| *c != self.currency) {
            let hint = if d.rate_note.is_empty() {
                format!("1 {cur} = ? {}", self.currency)
            } else {
                d.rate_note.clone()
            };
            details.insert(
                2,
                field(
                    "exchange_rate",
                    "exchange-rate",
                    &format!("Exchange rate ({cur} → {})", self.currency),
                    &d.exchange_rate,
                )
                .attr("inputmode", "decimal")
                .attr("data-debounce", "400")
                .hint(hint),
            );
        }
        let account = Combobox::new("payables-pay-account", format!("{PREFIX}[account]"))
            .label("Paid from")
            .attrs(Attrs {
                required: true,
                ..Attrs::default()
            })
            .aria_label("Paid from")
            .value(d.account.clone())
            .placeholder("Search accounts")
            .options(paid_from)
            .errors(self.errors_for("payables-pay-account"));
        let already_paid = Field::in_form(PREFIX, "already_paid")
            .id("payables-pay-already-paid")
            .label("Already paid")
            .kind(InputKind::Switch)
            .value(if d.already_paid { "true" } else { "false" })
            .hint("Turn on for payments made outside a bank payment file.");
        let mut rows = Vec::new();
        if let Some(party) = self.party() {
            for doc in &party.documents {
                let element = format!("payables-pay-amount-{}", doc.id);
                rows.push(Row {
                    dom_id: format!("payables-pay-bill-{}", doc.id),
                    bill_id: doc.id,
                    bill: format!("Bill #{}", doc.document_number),
                    detail: format!(
                        "{} · dated {}",
                        f::optional(&doc.party_document_number),
                        bilibi_finance_ledger::dates::display(doc.document_date)
                    ),
                    due: format!(
                        "Due {}",
                        bilibi_finance_ledger::dates::display(doc.due_date)
                    ),
                    overdue: (doc.days_overdue > 0).then(|| late(doc.days_overdue)),
                    owed: format!(
                        "Owed {}",
                        super::fx::format_amount_pair(
                            doc.outstanding,
                            self.doc_units(&doc.currency_code),
                            &doc.currency_code,
                            doc.functional_outstanding,
                            Some(units),
                            &self.currency,
                            true,
                        )
                    ),
                    advances: self.advances.for_bill(doc.id, &doc.currency_code)?,
                    amount: Field::in_form(PREFIX, &format!("amount_{}", doc.id))
                        .id(element.clone())
                        .label("Amount to pay")
                        .value(d.amounts.get(&doc.id).cloned().unwrap_or_default())
                        .attr("inputmode", "decimal")
                        .attr("data-debounce", "400")
                        .errors(self.errors_for(&element)),
                });
            }
        }
        let total = match self.total() {
            Some((total, pay_units, pay_cur, complete))
                if !d.amounts.values().all(|a| a.trim().is_empty()) =>
            {
                let mut items = vec![f::fact(
                    if complete {
                        "Total payment"
                    } else {
                        "Total so far"
                    },
                    &format!("{} {pay_cur}", total.display(pay_units)),
                )];
                if pay_cur != self.currency {
                    if let Ok(rate) =
                        crate::currency::parse_rate_text(&d.exchange_rate, "exchange_rate")
                    {
                        if let Ok(func_total) = crate::currency::convert_to_functional(
                            total.amount(),
                            rate,
                            units,
                            "exchange_rate",
                        ) {
                            items.push(f::fact(
                                "Book equivalent",
                                &format!("{} {}", func_total.display(units), self.currency),
                            ));
                            if let Some(party) = self.party() {
                                let mut booking_sum = Money::ZERO;
                                let mut all_valid = true;
                                for doc in &party.documents {
                                    let Some(raw) =
                                        d.amounts.get(&doc.id).filter(|s| !s.trim().is_empty())
                                    else {
                                        continue;
                                    };
                                    if doc.currency_code != pay_cur {
                                        all_valid = false;
                                        break;
                                    }
                                    let Ok(alloc) = Money::parse(raw, pay_units) else {
                                        all_valid = false;
                                        break;
                                    };
                                    let book_amt = if alloc == doc.outstanding {
                                        doc.functional_outstanding
                                    } else {
                                        match crate::currency::convert_to_functional(
                                            alloc.amount(),
                                            doc.exchange_rate,
                                            units,
                                            "amount",
                                        ) {
                                            Ok(m) => m,
                                            Err(_) => {
                                                all_valid = false;
                                                break;
                                            }
                                        }
                                    };
                                    booking_sum = booking_sum + book_amt;
                                }
                                if all_valid {
                                    let est_fx = booking_sum - func_total;
                                    items.push(f::fact(
                                        "Estimated realized FX",
                                        &super::fx::format_fx_gain_loss(
                                            est_fx,
                                            Some(units),
                                            &self.currency,
                                        ),
                                    ));
                                }
                            }
                        }
                    }
                }
                Some(render(Facts {
                    id: "payables-pay-total",
                    items,
                })?)
            }
            _ => None,
        };
        let summary = if self.submitted && !self.errors.is_empty() {
            let mut summary = ErrorSummary::new("payables-pay-errors");
            for (path, message) in &self.errors {
                if let Some((element, label)) = self.locate(path) {
                    summary.push(element, error_sentence(&label, message));
                }
            }
            Some(render(summary)?)
        } else {
            None
        };
        let notice = self
            .notice
            .as_ref()
            .map(|message| {
                let mut body = Html::text(message);
                if message.contains("Payables settings") {
                    body.push(&Html::text(" "));
                    body.push(&render(bilibi_ui::ActionLink {
                        href: super::SETUP,
                        body: Html::text("Payables settings"),
                        ..bilibi_ui::ActionLink::default()
                    })?);
                }
                render(Alert {
                    kind: StatusKind::Error,
                    id: "payables-pay-notice",
                    body,
                    ..Alert::default()
                })
            })
            .transpose()?;
        let button = |id: &str, event: &str, label: &str| {
            render(Button {
                id,
                button_type: "button",
                event,
                body: Html::text(label),
                ..Button::default()
            })
        };
        let none_owed = self.owed.is_empty();
        let chosen = self.party().is_some();
        let fill = if chosen {
            Some((
                button("payables-pay-fill", "fill", "Pay everything owed")?,
                button("payables-pay-clear", "clear", "Clear amounts")?,
            ))
        } else {
            None
        };
        View {
            back,
            summary,
            notice,
            details,
            account,
            already_paid,
            rows,
            fill,
            none_owed,
            chosen,
            total,
            actions: {
                let mut buttons = render(Button {
                    id: "payables-pay-cancel",
                    href: PAYMENTS,
                    body: Html::text("Cancel"),
                    ..Button::default()
                })?;
                buttons.push(&render(Button {
                    id: "payables-pay-save",
                    button_type: "submit",
                    variant: ButtonVariant::Primary,
                    working: "Saving…",
                    body: Html::text("Request payment"),
                    ..Button::default()
                })?);
                f::actions(buttons)?
            },
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<LiveBody> {
        let kind = v["type"].as_str().ok_or(Error::Invalid)?;
        let mut redirect = None;
        match kind {
            "edit" => {
                self.read(v);
                self.errors.clear();
                self.notice = None;
                self.reload(db, scope).await?;
            }
            "fill" => {
                self.errors.clear();
                if let Some(party) = self.party() {
                    let target_currency = self
                        .active_currency()
                        .or_else(|| party.documents.first().map(|d| d.currency_code.clone()));
                    if let Some(cur) = target_currency {
                        if let Some(units) = self.doc_units(&cur) {
                            let all: BTreeMap<i64, String> = party
                                .documents
                                .iter()
                                .filter(|d| d.currency_code == cur)
                                .map(|d| (d.id, d.outstanding.shown(units)))
                                .collect();
                            self.draft.amounts = all;
                        }
                    }
                }
                self.sync_spot_rate(db, scope).await;
            }
            "clear" => {
                self.errors.clear();
                self.draft.amounts.clear();
            }
            "save_payment" => {
                self.read(v);
                if self.pages.allowed(db, scope, SUBMIT_PAYMENTS).await? {
                    redirect = self.save(db, scope, credential).await?;
                } else {
                    self.notice = Some(bilibi_ui::forbidden("request payments"));
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(match redirect {
            Some(to) => LiveBody {
                redirect: Some(to),
                flash: Some((
                    StatusKind::Success,
                    if self.draft.already_paid {
                        "Payment recorded for approval."
                    } else {
                        "Payment requested."
                    }
                    .into(),
                )),
                ..LiveBody::default()
            },
            None => LiveBody {
                html: self.body()?,
                notice: (kind == "save_payment")
                    .then(|| self.notice.clone().map(|text| (StatusKind::Error, text)))
                    .flatten(),
                ..LiveBody::default()
            },
        })
    }
}

impl LiveState<Scope, Error> for PaymentForm {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match r.input {
                LiveInput::Refresh | LiveInput::Params(_) => {
                    self.reload(r.db, r.scope).await?;
                    Ok(LiveBody {
                        html: self.body()?,
                        ..LiveBody::default()
                    })
                }
                LiveInput::Event(v) => self.event(r.db, r.scope, r.credential, v).await,
            }
        })
    }
}

struct Row {
    dom_id: String,
    bill_id: i64,
    bill: String,
    detail: String,
    due: String,
    overdue: Option<String>,
    owed: String,
    advances: Html,
    amount: Field,
}

#[derive(Template)]
#[template(path = "payment_form.html")]
struct View {
    back: Html,
    summary: Option<Html>,
    notice: Option<Html>,
    details: Vec<Field>,
    account: Combobox,
    already_paid: Field,
    rows: Vec<Row>,
    fill: Option<(Html, Html)>,
    none_owed: bool,
    chosen: bool,
    total: Option<Html>,
    actions: Html,
}

/// "1 day late", "10 days late": the words the aging pages use.
fn late(days: i32) -> String {
    format!("{days} day{} late", if days == 1 { "" } else { "s" })
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% call ui::page(id="payables-pay", variant=bilibi_ui::PageVariant::Form) %}{% call ui::header(actions=back) %}Request a payment{% endcall %}{{ empty|safe }}{% endcall %}"#,
    ext = "html"
)]
struct Unavailable {
    back: Html,
    empty: Html,
}
