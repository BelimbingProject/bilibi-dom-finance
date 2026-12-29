//! The Payments page's "New payment batch" dialog (`#new-batch-modal`).
//! Groups eligible approved supplier payments paid from one account into a
//! batch run through `finance.payables.payment_batch.create`.
use super::{company, format as f, record_id, render, Pages, Written};
use crate::{
    payment_batches::MAX_BATCH_ITEMS, PaymentBatchCandidate, PaymentFileFormatInfo, POST_PAYMENTS,
};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{dates, Account, AccountType, MinorUnits, Money};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Alert, Button, ButtonVariant, Choice, Combobox, EmptyState, Field, Html, InputKind, Modal,
    ModalWidth, StatusKind,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const PREFIX: &str = "batch";

#[derive(Default)]
pub(super) struct BatchForm {
    pub open: bool,
    date: String,
    account: String,
    format_key: String,
    reference: String,
    description: String,
    picked: BTreeSet<i64>,
    /// The requests selected on the list: their payments are candidates even
    /// when older than the newest ones listed.
    wanted: BTreeSet<i64>,
    candidates: Vec<PaymentBatchCandidate>,
    formats: Vec<PaymentFileFormatInfo>,
    accounts: Vec<Account>,
    units: Option<MinorUnits>,
    units_map: super::fx::UnitsMap,
    currency: String,
    errors: BTreeMap<String, Vec<String>>,
    notice: Option<(StatusKind, String)>,
    last_marked_already_paid: Option<(i64, i64)>,
    unavailable: Option<String>,
    book_not_open_company: Option<i64>,
}

pub(super) enum Outcome {
    Stay,
    Created(i64),
}

impl BatchForm {
    pub(super) async fn open_fresh(
        &mut self,
        pages: &Pages,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        self.reset();
        self.open = true;
        self.load(pages, db, scope, true).await?;
        self.reconcile();
        Ok(())
    }

    pub(super) async fn open_for_requests(
        &mut self,
        pages: &Pages,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        request_ids: &[i64],
    ) -> Result<()> {
        self.reset();
        self.open = true;
        self.wanted = request_ids.iter().copied().collect();
        self.load(pages, db, scope, false).await?;
        let wanted = self.wanted.clone();
        let matching: Vec<&PaymentBatchCandidate> = self
            .candidates
            .iter()
            .filter(|c| wanted.contains(&c.request_id))
            .collect();
        if let Some(first) = matching.first() {
            self.account = first.paid_from_account_id.to_string();
            for candidate in &matching {
                if candidate.paid_from_account_id == first.paid_from_account_id
                    && candidate.currency_code == first.currency_code
                {
                    self.picked.insert(candidate.payment_id);
                }
            }
        } else if let Some(first) = self
            .candidates
            .first()
            .map(|c| c.paid_from_account_id)
            .or_else(|| self.accounts.first().map(|a| a.id))
        {
            self.account = first.to_string();
        }
        let skipped = wanted.len().saturating_sub(self.picked.len());
        if self.picked.is_empty() && !wanted.is_empty() {
            self.notice = Some((
                StatusKind::Warning,
                "Only approved payments not already paid, reversed or in a batch can join a batch."
                    .into(),
            ));
        } else if skipped > 0 {
            self.notice = Some((
                StatusKind::Info,
                format!(
                    "Ticked {} of {} selected requests (only approved unbatched payments not already paid can join).",
                    self.picked.len(),
                    wanted.len()
                ),
            ));
        }
        self.reconcile();
        Ok(())
    }

    pub(super) fn close(&mut self) {
        self.reset();
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    async fn load(
        &mut self,
        pages: &Pages,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        pick_default_account: bool,
    ) -> Result<()> {
        self.unavailable = None;
        self.book_not_open_company = None;
        if !pages.allowed(db, scope, POST_PAYMENTS).await? {
            self.unavailable = Some(bilibi_ui::forbidden("create payment batches"));
            return Ok(());
        }
        let Some(company) = company(scope) else {
            self.unavailable = Some("Choose a company to create payment batches for.".into());
            return Ok(());
        };
        let book = match pages.ledger.get_book(db, scope, company).await {
            Ok(book) => book,
            Err(bilibi_finance_ledger::LedgerError::BookNotOpen) => {
                self.book_not_open_company = Some(company);
                self.unavailable =
                    Some("Open this company's book before creating payment batches.".into());
                return Ok(());
            }
            Err(_) => {
                self.unavailable =
                    Some("This company's books are not open yet, or you cannot read them.".into());
                return Ok(());
            }
        };
        self.units = Some(book.minor_units);
        self.currency = book.currency_code.clone();
        self.units_map = pages
            .units_map(
                db,
                scope,
                Some(&super::fx::BookCurrency {
                    code: book.currency_code,
                    minor_units: book.minor_units,
                }),
            )
            .await;
        if self.date.is_empty() {
            self.date = pages.today(db, scope).await?.to_string();
        }
        let linked = pages
            .ledger
            .bank_linked_account_ids(db, scope, company)
            .await
            .unwrap_or_default();
        self.accounts = bilibi_finance_ledger::money_first(
            pages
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
        let formats = pages
            .contracts
            .read(
                db,
                scope,
                "finance.payables.payment_batch.formats",
                &json!({"company_id": company}),
            )
            .await;
        self.formats = formats
            .ok()
            .and_then(|v| serde_json::from_value(v["result"]["formats"].clone()).ok())
            .unwrap_or_default();
        if self.format_key.is_empty() {
            if let Some(first) = self.formats.first() {
                self.format_key = first.format_key.clone();
            }
        }
        let mut inputs = vec![json!({"company_id": company})];
        if !self.wanted.is_empty() {
            inputs.push(json!({"company_id": company, "request_ids": self.wanted}));
        }
        let mut candidates = BTreeMap::new();
        for input in inputs {
            let answer = pages
                .contracts
                .read(
                    db,
                    scope,
                    "finance.payables.payment_batch.candidates",
                    &input,
                )
                .await;
            let found: Vec<PaymentBatchCandidate> = answer
                .ok()
                .and_then(|v| serde_json::from_value(v["result"]["candidates"].clone()).ok())
                .unwrap_or_default();
            candidates.extend(found.into_iter().map(|c| (c.payment_number, c)));
        }
        self.candidates = candidates.into_values().rev().collect();
        if pick_default_account && self.account.is_empty() {
            if let Some(id) = self
                .candidates
                .first()
                .map(|c| c.paid_from_account_id)
                .or_else(|| self.accounts.first().map(|a| a.id))
            {
                self.account = id.to_string();
            }
        }
        Ok(())
    }

    fn selected_account_id(&self) -> Option<i64> {
        self.account.trim().parse::<i64>().ok().filter(|id| *id > 0)
    }

    fn account_candidates(&self) -> Vec<&PaymentBatchCandidate> {
        let Some(account_id) = self.selected_account_id() else {
            return Vec::new();
        };
        self.candidates
            .iter()
            .filter(|c| c.paid_from_account_id == account_id)
            .collect()
    }

    fn reconcile(&mut self) {
        let eligible: BTreeSet<i64> = self
            .account_candidates()
            .into_iter()
            .map(|c| c.payment_id)
            .collect();
        self.picked.retain(|id| eligible.contains(id));
        if !self.format_key.is_empty()
            && !self.formats.iter().any(|f| f.format_key == self.format_key)
        {
            self.format_key.clear();
        }
    }

    fn read_form(&mut self, v: &Value) {
        let mut fields: HashMap<&str, &str> = HashMap::new();
        let mut picks: BTreeMap<i64, bool> = BTreeMap::new();
        for (name, value) in v.as_object().into_iter().flatten() {
            let Some(key) = name
                .strip_prefix(PREFIX)
                .and_then(|n| n.strip_prefix('['))
                .and_then(|n| n.strip_suffix(']'))
            else {
                continue;
            };
            let Some(text) = value.as_str() else {
                continue;
            };
            if let Some(id) = key
                .strip_prefix("pick_")
                .and_then(|s| s.parse::<i64>().ok())
            {
                if text == "true" {
                    picks.insert(id, true);
                } else {
                    picks.entry(id).or_insert(false);
                }
            } else {
                fields.insert(key, text);
            }
        }
        let previous_account = self.account.clone();
        if let Some(v) = fields.get("payment_date") {
            self.date = (*v).to_owned();
        }
        if let Some(v) = fields.get("paid_from_account_id") {
            self.account = (*v).to_owned();
        }
        if let Some(v) = fields.get("format_key") {
            self.format_key = (*v).to_owned();
        }
        if let Some(v) = fields.get("reference") {
            self.reference = (*v).to_owned();
        }
        if let Some(v) = fields.get("description") {
            self.description = (*v).to_owned();
        }
        if self.account == previous_account {
            for (id, checked) in picks {
                if checked {
                    self.picked.insert(id);
                } else {
                    self.picked.remove(&id);
                }
            }
        }
        self.reconcile();
    }

    pub(super) async fn event(
        &mut self,
        pages: &Pages,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        v: &Value,
    ) -> Result<Outcome> {
        match event {
            "close_batch_form" => {
                self.close();
                Ok(Outcome::Stay)
            }
            "batch_form_edit" => {
                self.errors.clear();
                self.last_marked_already_paid = None;
                self.read_form(v);
                Ok(Outcome::Stay)
            }
            "mark_candidate_already_paid" | "undo_candidate_already_paid" => {
                self.errors.clear();
                self.notice = None;
                let undo = event == "undo_candidate_already_paid";
                let Some(request_id) = v["key"].as_str().and_then(|s| s.parse::<i64>().ok()) else {
                    return Err(Error::Invalid);
                };
                let Some(company) = company(scope) else {
                    self.notice = Some((
                        StatusKind::Error,
                        "Choose a company to update payment requests.".into(),
                    ));
                    return Ok(Outcome::Stay);
                };
                let marked_payment = self
                    .candidates
                    .iter()
                    .find(|c| c.request_id == request_id)
                    .map(|c| (c.payment_id, c.payment_number));
                match pages
                    .write(
                        db,
                        scope,
                        credential,
                        event,
                        "finance.payables.payment.set_already_paid",
                        json!({"company_id": company, "request_id": request_id, "already_paid": !undo}),
                    )
                    .await?
                {
                    Written::Done(_) => {
                        if let Some((payment_id, _)) = marked_payment {
                            self.picked.remove(&payment_id);
                        }
                        self.load(pages, db, scope, false).await?;
                        self.reconcile();
                        if undo {
                            self.last_marked_already_paid = None;
                            self.notice = Some((
                                StatusKind::Success,
                                "Payment restored to eligible payments.".into(),
                            ));
                        } else if let Some((_, payment_number)) = marked_payment {
                            self.last_marked_already_paid = Some((request_id, payment_number));
                        }
                        Ok(Outcome::Stay)
                    }
                    Written::Forbidden => {
                        self.last_marked_already_paid = None;
                        self.notice = Some((
                            StatusKind::Error,
                            bilibi_ui::forbidden("update payments"),
                        ));
                        Ok(Outcome::Stay)
                    }
                    Written::Changed => {
                        self.last_marked_already_paid = None;
                        self.load(pages, db, scope, false).await?;
                        self.reconcile();
                        self.notice = Some((StatusKind::Error, bilibi_ui::stale_record().into()));
                        Ok(Outcome::Stay)
                    }
                    Written::Fields(fields) => {
                        self.last_marked_already_paid = None;
                        self.load(pages, db, scope, false).await?;
                        self.reconcile();
                        self.errors = fields;
                        Ok(Outcome::Stay)
                    }
                }
            }
            "batch_pick_all" => {
                self.errors.clear();
                let eligible = self.account_candidates();
                let target_cur = eligible
                    .iter()
                    .find(|c| self.picked.contains(&c.payment_id))
                    .or_else(|| eligible.first())
                    .map(|c| c.currency_code.clone());
                if let Some(cur) = target_cur {
                    let room = MAX_BATCH_ITEMS.saturating_sub(self.picked.len());
                    let ids: Vec<i64> = eligible
                        .into_iter()
                        .filter(|c| c.currency_code == cur && !self.picked.contains(&c.payment_id))
                        .map(|c| c.payment_id)
                        .take(room)
                        .collect();
                    self.picked.extend(ids);
                }
                Ok(Outcome::Stay)
            }
            "batch_pick_none" => {
                self.errors.clear();
                self.picked.clear();
                Ok(Outcome::Stay)
            }
            "create_payment_batch" => {
                self.errors.clear();
                self.notice = None;
                self.last_marked_already_paid = None;
                self.read_form(v);
                let Some(company) = company(scope) else {
                    self.notice = Some((
                        StatusKind::Error,
                        "Choose a company to create payment batches for.".into(),
                    ));
                    return Ok(Outcome::Stay);
                };
                let mut errors = BTreeMap::new();
                if self.date.trim().is_empty() {
                    errors.insert("payment_date".into(), vec!["Choose a payment date.".into()]);
                }
                let account_id = match self.selected_account_id() {
                    Some(id) => Some(id),
                    None => {
                        errors.insert(
                            "paid_from_account_id".into(),
                            vec!["Choose the account these payments are paid from.".into()],
                        );
                        None
                    }
                };
                if self.format_key.trim().is_empty() {
                    errors.insert(
                        "format_key".into(),
                        vec!["Choose a payment file format.".into()],
                    );
                }
                if self.picked.is_empty() {
                    errors.insert(
                        "payment_ids".into(),
                        vec!["Tick at least one eligible supplier payment.".into()],
                    );
                }
                if !errors.is_empty() {
                    self.errors = errors;
                    return Ok(Outcome::Stay);
                }
                let payment_ids: Vec<i64> = self.picked.iter().copied().collect();
                let mut input = json!({
                    "company_id": company,
                    "payment_date": self.date.trim(),
                    "paid_from_account_id": account_id.unwrap_or_default(),
                    "format_key": self.format_key.trim(),
                    "payment_ids": payment_ids,
                });
                if !self.reference.trim().is_empty() {
                    input["reference"] = json!(self.reference.trim());
                }
                if !self.description.trim().is_empty() {
                    input["description"] = json!(self.description.trim());
                }
                match pages
                    .write(
                        db,
                        scope,
                        credential,
                        "create_payment_batch",
                        "finance.payables.payment_batch.create",
                        input,
                    )
                    .await?
                {
                    Written::Done(answer) => {
                        let id = record_id(&answer).ok_or(Error::Internal)?;
                        self.close();
                        Ok(Outcome::Created(id))
                    }
                    Written::Forbidden => {
                        self.notice = Some((
                            StatusKind::Error,
                            bilibi_ui::forbidden("create payment batches"),
                        ));
                        Ok(Outcome::Stay)
                    }
                    Written::Changed => {
                        self.load(pages, db, scope, false).await?;
                        self.reconcile();
                        self.notice = Some((
                            StatusKind::Error,
                            "Nothing was changed because the eligible payments changed. Check the list below and try again.".into(),
                        ));
                        Ok(Outcome::Stay)
                    }
                    Written::Fields(fields) => {
                        self.load(pages, db, scope, false).await?;
                        self.reconcile();
                        self.errors = fields;
                        Ok(Outcome::Stay)
                    }
                }
            }
            _ => Err(Error::Invalid),
        }
    }

    fn field_errors(&self, key: &str) -> Vec<String> {
        self.errors.get(key).cloned().unwrap_or_default()
    }

    fn dialog_alert(&self) -> Result<Html> {
        let mut messages = Vec::new();
        if let Some((_, text)) = &self.notice {
            messages.push(text.as_str());
        }
        for (key, list) in &self.errors {
            if !matches!(
                key.as_str(),
                "payment_date"
                    | "paid_from_account_id"
                    | "format_key"
                    | "reference"
                    | "description"
            ) {
                for item in list {
                    messages.push(item.as_str());
                }
            }
        }
        if messages.is_empty() {
            return Ok(Html::EMPTY);
        }
        let kind = if self.errors.keys().any(|k| {
            !matches!(
                k.as_str(),
                "payment_date"
                    | "paid_from_account_id"
                    | "format_key"
                    | "reference"
                    | "description"
            )
        }) {
            StatusKind::Error
        } else {
            self.notice.as_ref().map_or(StatusKind::Error, |(k, _)| *k)
        };
        render(Alert {
            kind,
            id: "new-batch-alert",
            class: "",
            body: Html::text(&messages.join(" ")),
        })
    }

    pub(super) fn render_modal(&self) -> Result<Html> {
        if !self.open {
            return Ok(Html::EMPTY);
        }
        if let Some(reason) = &self.unavailable {
            let alert = render(Alert {
                kind: StatusKind::Error,
                id: "new-batch-unavailable",
                class: "",
                body: Html::text(reason),
            })?;
            let mut buttons = render(Button {
                id: "new-batch-close",
                button_type: "button",
                event: "close_batch_form",
                body: Html::text("Close"),
                ..Button::default()
            })?;
            if let Some(company_id) = self.book_not_open_company {
                let href =
                    format!("/finance/ledger/books/{company_id}?next=/finance/payables/payments");
                buttons.push(&render(Button {
                    id: "new-batch-open-book",
                    href: &href,
                    variant: ButtonVariant::Primary,
                    body: Html::text("Open the book"),
                    ..Button::default()
                })?);
            }
            let body = render(UnavailableBody {
                alert,
                actions: f::actions(buttons)?,
            })?;
            return render(Modal {
                id: "new-batch-modal",
                title: "New payment batch",
                description: "Group approved supplier payments into one payment file run.",
                cancel_event: "close_batch_form",
                width: ModalWidth::Wide,
                body,
                ..Modal::default()
            });
        }

        let date_field = render(
            Field::in_form(PREFIX, "payment_date")
                .id("new-batch-date")
                .kind(InputKind::Date)
                .label("Batch payment date")
                .value(self.date.clone())
                .errors(self.field_errors("payment_date"))
                .wrapper_class("mb-0")
                .required(),
        )?;
        let account_options: Vec<Choice> = self
            .accounts
            .iter()
            .map(|a| Choice::new(&a.name, a.id.to_string()).detail(&a.code))
            .collect();
        let account_combo = render(
            Combobox::new("new-batch-account-input", "batch[paid_from_account_id]")
                .label("Paid from")
                .aria_label("Paid from")
                .placeholder("Search bank or cash account…")
                .value(&self.account)
                .options(account_options)
                .errors(self.field_errors("paid_from_account_id"))
                .wrapper_class("mb-0"),
        )?;
        let format_options: Vec<Choice> = self
            .formats
            .iter()
            .map(|fmt| Choice::new(&fmt.display_name, &fmt.format_key))
            .collect();
        let format_combo = render(
            Combobox::new("new-batch-format-input", "batch[format_key]")
                .label("Payment file format")
                .aria_label("Payment file format")
                .placeholder("Search file format…")
                .value(&self.format_key)
                .options(format_options)
                .errors(self.field_errors("format_key"))
                .wrapper_class("mb-0"),
        )?;
        let reference_field = render(
            Field::in_form(PREFIX, "reference")
                .id("new-batch-reference")
                .label("Batch reference (optional)")
                .value(self.reference.clone())
                .errors(self.field_errors("reference"))
                .wrapper_class("mb-0")
                .attr("maxlength", "100"),
        )?;
        let description_field = render(
            Field::in_form(PREFIX, "description")
                .id("new-batch-description")
                .label("Description (optional)")
                .value(self.description.clone())
                .errors(self.field_errors("description"))
                .wrapper_class("mb-0")
                .attr("maxlength", "500"),
        )?;

        let eligible = self.account_candidates();
        let mut selected_total = Money::ZERO;
        let mut selected_func_total = Money::ZERO;
        let mut selected_currency: Option<String> = None;
        let mut mixed_currencies = false;
        let mut selected_count = 0usize;
        let mut rows = Vec::with_capacity(eligible.len());
        for c in &eligible {
            let checked = self.picked.contains(&c.payment_id);
            if checked {
                selected_count += 1;
                if let Some(ref cur) = selected_currency {
                    if *cur != c.currency_code {
                        mixed_currencies = true;
                    }
                } else {
                    selected_currency = Some(c.currency_code.clone());
                }
                selected_total = selected_total + c.amount;
                selected_func_total = selected_func_total + c.functional_amount;
            }
            let tick = render(
                Field::in_form(PREFIX, &format!("pick_{}", c.payment_id))
                    .id(format!("new-batch-pick-{}", c.payment_id))
                    .kind(InputKind::Checkbox)
                    .label(format!("Payment #{}", c.payment_number))
                    .checked(checked)
                    .wrapper_class("mb-0"),
            )?;
            let mut detail = format!(
                "Request #{} · {}",
                c.request_number,
                dates::display(c.payment_date)
            );
            if !c.document_numbers.is_empty() {
                detail.push_str(" · Bills ");
                detail.push_str(&c.document_numbers.join(", "));
            }
            let mark_paid = render(Button {
                id: &format!("new-batch-mark-paid-{}", c.payment_id),
                button_type: "button",
                event: "mark_candidate_already_paid",
                data_key: &c.request_id.to_string(),
                class: "text-xs",
                working: "Marking…",
                body: Html::text("Already paid outside this file"),
                ..Button::default()
            })?;
            let item_units =
                super::fx::minor_units_for(&self.units_map, self.units, &c.currency_code);
            rows.push(CandidateRow {
                payment_id: c.payment_id,
                tick,
                party_name: c.party_name.clone(),
                detail,
                mark_paid,
                amount: super::fx::format_amount_pair(
                    c.amount,
                    item_units,
                    &c.currency_code,
                    c.functional_amount,
                    self.units,
                    &self.currency,
                    true,
                ),
            });
        }

        let candidates_html = if self.selected_account_id().is_none() {
            let mut empty = EmptyState::missing(
                "Choose a payment account",
                "Pick the account above to see approved supplier payments waiting for a batch.",
            );
            empty.id = "new-batch-choose-account".into();
            render(empty)?
        } else if rows.is_empty() {
            let mut empty = EmptyState::missing(
                "No eligible payments on this account",
                "Approve a supplier payment request paid from this account first, or choose another account.",
            );
            empty.id = "new-batch-empty-candidates".into();
            render(empty)?
        } else {
            let mut pick_buttons = render(Button {
                id: "new-batch-pick-all",
                button_type: "button",
                event: "batch_pick_all",
                body: Html::text("Select all"),
                ..Button::default()
            })?;
            pick_buttons.push(&render(Button {
                id: "new-batch-pick-none",
                button_type: "button",
                event: "batch_pick_none",
                body: Html::text("Clear"),
                ..Button::default()
            })?);
            let summary = if mixed_currencies {
                format!(
                    "{selected_count} of {} selected · Mixed currencies (a batch must use one currency)",
                    rows.len()
                )
            } else {
                let cur = selected_currency.as_deref().unwrap_or(&self.currency);
                let sel_units = super::fx::minor_units_for(&self.units_map, self.units, cur);
                let total_label = super::fx::format_amount_pair(
                    selected_total,
                    sel_units,
                    cur,
                    selected_func_total,
                    self.units,
                    &self.currency,
                    true,
                );
                let limit = if selected_count == MAX_BATCH_ITEMS && rows.len() > selected_count {
                    ", the most one batch can hold"
                } else {
                    ""
                };
                format!(
                    "{selected_count} of {} selected{limit} · Total {total_label}",
                    rows.len()
                )
            };
            render(CandidatesSection {
                summary,
                pick_buttons,
                rows,
            })?
        };

        let too_many = selected_count > MAX_BATCH_ITEMS;
        let mut buttons = render(Button {
            id: "new-batch-cancel",
            button_type: "button",
            event: "close_batch_form",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        buttons.push(&render(Button {
            id: "new-batch-submit",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            disabled: selected_count == 0 || too_many,
            working: "Creating…",
            body: Html::text("Create batch"),
            ..Button::default()
        })?);
        let alert = if too_many {
            render(Alert {
                kind: StatusKind::Error,
                id: "new-batch-alert",
                class: "",
                body: Html::text(&format!(
                    "A batch holds at most {MAX_BATCH_ITEMS} payments. Untick some, or search the list to select fewer."
                )),
            })?
        } else {
            self.dialog_alert()?
        };
        let undo_banner = if let Some((request_id, payment_number)) = self.last_marked_already_paid
        {
            let undo = render(Button {
                id: "new-batch-undo-already-paid",
                button_type: "button",
                event: "undo_candidate_already_paid",
                data_key: &request_id.to_string(),
                class: "text-xs",
                working: "Undoing…",
                body: Html::text("Undo"),
                ..Button::default()
            })?;
            render(UndoBanner {
                message: format!(
                    "Payment #{payment_number} marked already paid outside this file."
                ),
                undo,
            })?
        } else {
            Html::EMPTY
        };
        let body = render(FormBody {
            alert,
            undo_banner,
            date_field,
            account_combo,
            format_combo,
            reference_field,
            description_field,
            candidates: candidates_html,
            actions: f::actions(buttons)?,
        })?;
        render(Modal {
            id: "new-batch-modal",
            title: "New payment batch",
            description: "Group approved supplier payments paid from one account into a bank payment file run.",
            cancel_event: "close_batch_form",
            width: ModalWidth::Wide,
            body,
            ..Modal::default()
        })
    }
}

#[derive(Template)]
#[template(
    source = r#"<div class="mt-4 space-y-4">{{ alert|safe }}{{ actions|safe }}</div>"#,
    ext = "html"
)]
struct UnavailableBody {
    alert: Html,
    actions: Html,
}

struct CandidateRow {
    payment_id: i64,
    tick: Html,
    party_name: String,
    detail: String,
    mark_paid: Html,
    amount: String,
}

#[derive(Template)]
#[template(
    source = r#"<div id="new-batch-undo-banner" class="flex flex-wrap items-center justify-between gap-2 border border-line bg-surface-subtle px-3 py-2 text-sm text-ink-strong"><span>{{ message }}</span>{{ undo|safe }}</div>"#,
    ext = "html"
)]
struct UndoBanner {
    message: String,
    undo: Html,
}

#[derive(Template)]
#[template(
    source = r#"<div class="space-y-2"><div class="flex flex-wrap items-center justify-between gap-2"><span id="new-batch-selection-summary" class="text-sm font-medium tabular-nums text-ink">{{ summary }}</span><div class="flex flex-wrap items-center gap-2">{{ pick_buttons|safe }}</div></div><div id="new-batch-candidates" class="max-h-60 divide-y divide-line overflow-y-auto border-y border-line">{% for row in rows %}<div id="new-batch-candidate-{{ row.payment_id }}" class="flex flex-col gap-2 px-3 py-2 sm:flex-row sm:items-center sm:justify-between sm:gap-3"><div class="flex min-w-0 flex-1 flex-wrap items-center gap-3"><div class="shrink-0 whitespace-nowrap">{{ row.tick|safe }}</div><div class="min-w-0 flex-1"><div class="font-medium text-ink-strong">{{ row.party_name }}</div><div class="text-xs text-ink-muted">{{ row.detail }}</div></div></div><div class="flex flex-wrap items-center justify-between gap-2 shrink-0 sm:justify-end">{{ row.mark_paid|safe }}<span class="font-medium tabular-nums text-ink-strong">{{ row.amount }}</span></div></div>{% endfor %}</div></div>"#,
    ext = "html"
)]
struct CandidatesSection {
    summary: String,
    pick_buttons: Html,
    rows: Vec<CandidateRow>,
}

#[derive(Template)]
#[template(
    source = r#"<form id="new-batch-form" data-event="batch_form_edit" data-change data-submit-event="create_payment_batch" class="mt-4 space-y-4">{{ alert|safe }}{{ undo_banner|safe }}<div class="grid gap-4 sm:grid-cols-2">{{ date_field|safe }}{{ account_combo|safe }}</div><div class="grid gap-4 sm:grid-cols-2">{{ format_combo|safe }}{{ reference_field|safe }}</div>{{ description_field|safe }}<section aria-labelledby="new-batch-candidates-heading" class="space-y-2 pt-2"><h3 id="new-batch-candidates-heading" class="text-sm font-medium text-ink">Eligible supplier payments</h3>{{ candidates|safe }}</section>{{ actions|safe }}</form>"#,
    ext = "html"
)]
struct FormBody {
    alert: Html,
    undo_banner: Html,
    date_field: Html,
    account_combo: Html,
    format_combo: Html,
    reference_field: Html,
    description_field: Html,
    candidates: Html,
    actions: Html,
}
