//! One-step direct expense ("spend money" / paid-by-card or director) recording
//! and settlement inside a single audited `MutationTransaction`.
//!
//! Creates, approves, and posts the supplier bill, then submits and approves
//! its full settlement payment against an active asset or liability account
//! (bank, petty cash, corporate card, or director clearing/payable account).
//! Honors `duty_separation` strictly: when the company requires an independent
//! approver, both preview and execution fail closed with
//! `PayablesError::Ledger(LedgerError::SamePerson)` before any row is written.
use crate::settings::{account, optional};
use crate::*;
use bilibi_database::Db;
use bilibi_finance_ledger::{Account, AccountType, Approval, NewEntry, PostOptions, Preparer};
use serde_json::Value;

/// Every Payables capability required to record, approve, post, and settle a
/// direct expense in one atomic write. Ledger additionally enforces
/// `finance.ledger.view` and `finance.ledger.entries.post`.
pub(crate) const DIRECT_EXPENSE_CAPABILITIES: [&str; 5] = [
    CREATE_DOCUMENTS,
    APPROVE_DOCUMENTS,
    POST_DOCUMENTS,
    SUBMIT_PAYMENTS,
    POST_PAYMENTS,
];

/// Input for recording and settling an already-paid supplier expense in one
/// atomic step.
#[derive(Clone, Debug)]
pub struct NewDirectExpense {
    pub vendor_id: i64,
    pub party_document_number: String,
    pub document_date: Date,
    /// Optional settlement date; defaults to `document_date`. Cannot precede
    /// `document_date`.
    pub payment_date: Option<Date>,
    /// Active postable asset or liability account (bank, petty cash, corporate
    /// card, or director clearing/payable account). Cannot be the bill's own
    /// payable control account.
    pub paid_from_account_id: i64,
    /// Optional 3-letter ISO currency code; defaults to the book's currency.
    pub currency_code: Option<String>,
    /// Optional positive exchange rate (`1 currency = rate book`). When omitted
    /// on a foreign expense, resolved from Ledger's `spot` rate on or before
    /// `document_date` (and on `payment_date` when settlement is later).
    pub exchange_rate: Option<Decimal>,
    /// Optional payment reference (max 100 chars); defaults to
    /// `party_document_number`.
    pub reference: Option<String>,
    pub description: Option<String>,
    /// Positive expense lines matching `NewDocument::lines` (excluding
    /// purchase-order matching fields `order_line_id` and `quantity`).
    pub lines: Vec<DocumentLineInput>,
    /// `None` computes tax from line tax codes; `Some` overrides tax amounts.
    pub tax_lines: Option<Vec<TaxAmountInput>>,
}

/// Settled direct expense returned after an atomic commit.
#[derive(Clone, Debug, Serialize)]
pub struct DirectExpense {
    pub document: Document,
    pub payment_request: PaymentRequest,
    pub payment: Payment,
}

/// Pure read-only validation and preview plan for a direct expense.
pub(crate) struct PreparedDirectExpense {
    pub new_document: NewDocument,
    pub payment_date: Date,
    pub payment_reference: Option<String>,
    pub payment_exchange_rate: Option<Decimal>,
    pub payable_account_id: i64,
    pub header: Value,
    pub lines: Vec<Value>,
    pub taxes: Vec<Value>,
    pub book: bilibi_finance_ledger::Book,
    pub approval: Value,
    pub bill_posting: Value,
    pub payment_posting: Value,
    pub payment_plan: fx_posting::PaymentPlan,
    pub accounts: Vec<Account>,
}

fn value_money(v: &Value, key: &str) -> Result<Money> {
    serde_json::from_value(v[key].clone()).map_err(|_| Error::Internal.into())
}

fn value_decimal(v: &Value, key: &str) -> Result<Decimal> {
    store::decimal_value(v, key).map_err(Into::into)
}

fn value_text(v: &Value, key: &str) -> Result<String> {
    v[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::Internal.into())
}

fn synthetic_document(
    vendor_id: i64,
    payable_account_id: i64,
    header: &Value,
    lines: &[Value],
    taxes: &[Value],
) -> Result<Document> {
    let mut doc_lines = Vec::with_capacity(lines.len());
    for l in lines {
        doc_lines.push(DocumentLine {
            id: 0,
            line_number: l["line_number"].as_i64().unwrap_or(1) as i32,
            description: value_text(l, "description")?,
            account_id: l["account_id"].as_i64().ok_or(Error::Internal)?,
            amount: value_money(l, "amount")?,
            functional_amount: value_money(l, "functional_amount")?,
            tax_code_id: l["tax_code_id"].as_i64(),
            external_order_line_id: l["external_order_line_id"].as_str().map(str::to_owned),
            order_line_id: None,
            quantity: None,
            tariff_code: l["tariff_code"].as_str().unwrap_or_default().to_owned(),
            dimensions: bilibi_finance_ledger::parse_dimension_tags(l.get("dimensions"))
                .map_err(|_| Error::Internal)?,
        });
    }
    let mut doc_taxes = Vec::with_capacity(taxes.len());
    for t in taxes {
        doc_taxes.push(TaxLine {
            id: 0,
            line_number: t["line_number"].as_i64().unwrap_or(1) as i32,
            tax_code_id: t["tax_code_id"].as_i64().ok_or(Error::Internal)?,
            tax_code: value_text(t, "tax_code")?,
            rate: value_decimal(t, "rate")?,
            account_id: t["account_id"].as_i64().ok_or(Error::Internal)?,
            taxable_amount: value_money(t, "taxable_amount")?,
            tax_amount: value_money(t, "tax_amount")?,
            functional_taxable_amount: value_money(t, "functional_taxable_amount")?,
            functional_tax_amount: value_money(t, "functional_tax_amount")?,
            tariff_code: t["tariff_code"].as_str().unwrap_or_default().to_owned(),
        });
    }
    let document_date: Date = value_text(header, "document_date")?
        .parse()
        .map_err(|_| Error::Internal)?;
    let due_date: Date = value_text(header, "due_date")?
        .parse()
        .map_err(|_| Error::Internal)?;
    Ok(Document {
        settlements: Vec::new(),
        opening: None,
        id: 0,
        vendor_id: Some(vendor_id),
        document_type: "bill".into(),
        status: "posted".into(),
        document_number: None,
        corrects_document_id: None,
        party: Party {
            key: value_text(header, "party_key")?,
            code: value_text(header, "party_code")?,
            name: value_text(header, "party_name")?,
            tax_id: header["party_tax_id"].as_str().map(str::to_owned),
            registration_id: header["party_registration_id"].as_str().map(str::to_owned),
            address: header["party_address"].as_str().map(str::to_owned),
        },
        party_document_number: header["party_document_number"].as_str().map(str::to_owned),
        document_date,
        due_date,
        currency_code: value_text(header, "currency_code")?,
        book_currency_code: value_text(header, "book_currency_code")?,
        exchange_rate: value_decimal(header, "exchange_rate")?,
        description: header["description"].as_str().map(str::to_owned),
        total_net: value_money(header, "total_net")?,
        total_tax: value_money(header, "total_tax")?,
        total: value_money(header, "total")?,
        functional_total_net: value_money(header, "functional_total_net")?,
        functional_total_tax: value_money(header, "functional_total_tax")?,
        functional_total: value_money(header, "functional_total")?,
        created_by_user_id: header["created_by_user_id"].as_i64().unwrap_or(0),
        created_by_impersonator_id: header["created_by_impersonator_id"].as_i64(),
        created_at: String::new(),
        approved_by_user_id: None,
        approved_by_impersonator_id: None,
        approved_at: None,
        posted_by_user_id: None,
        posted_by_impersonator_id: None,
        posted_at: None,
        voided_by_user_id: None,
        voided_by_impersonator_id: None,
        voided_at: None,
        void_reason: None,
        payable_account_id: Some(payable_account_id),
        entry_id: None,
        entry_number: None,
        lines: doc_lines,
        tax_lines: doc_taxes,
        debit_note_ids: Vec::new(),
        outstanding: Some(Money::ZERO),
        functional_outstanding: Some(Money::ZERO),
        match_status: None,
        match_events: Vec::new(),
        match_reviews: Vec::new(),
        contra_settlements: Vec::new(),
    })
}

fn map_ledger_entry_date(e: PayablesError, field: &'static str) -> PayablesError {
    match e {
        PayablesError::Ledger(LedgerError::Invalid(mut errors)) => {
            for err in &mut errors {
                if err.field == "entry_date" {
                    err.field = field;
                }
            }
            PayablesError::Ledger(LedgerError::Invalid(errors))
        }
        other => other,
    }
}

impl Payables {
    /// Records and settles a direct expense (card receipt, petty cash, or
    /// director out-of-pocket expense) in one atomic audited transaction.
    ///
    /// Requires all five Payables lifecycle capabilities (`documents.create`,
    /// `documents.approve`, `documents.post`, `payments.submit`,
    /// `payments.post`) plus `finance.ledger.view` and
    /// `finance.ledger.entries.post`. Refuses with
    /// `PayablesError::Ledger(LedgerError::SamePerson)` when the company
    /// requires separation of duties.
    pub async fn record_direct_expense(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        input: &NewDirectExpense,
    ) -> Result<DirectExpense> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write_all(
                c,
                s,
                company,
                &DIRECT_EXPENSE_CAPABILITIES,
                "finance.payables.record_direct_expense",
            )
            .await?;
        let result = self
            .record_direct_expense_on(&mut tx, s, company, input)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(crate) async fn prepare_direct_expense(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &NewDirectExpense,
    ) -> Result<PreparedDirectExpense> {
        for (i, line) in input.lines.iter().enumerate() {
            if line.order_line_id.is_some() || line.quantity.is_some() {
                let mut err = FieldError::new(
                    "order_line_id",
                    "is not supported on a direct expense; use bill.create for purchase-order bills",
                );
                err.line = Some(i + 1);
                return Err(PayablesError::Invalid(vec![err]));
            }
        }
        let payment_date = input.payment_date.unwrap_or(input.document_date);
        if payment_date < input.document_date {
            return Err(invalid(
                "payment_date",
                "cannot be before the document date",
            ));
        }
        let new_document = NewDocument {
            vendor_id: Some(input.vendor_id),
            party_document_number: Some(input.party_document_number.clone()),
            document_date: input.document_date,
            due_date: Some(input.document_date),
            currency_code: input.currency_code.clone(),
            exchange_rate: input.exchange_rate,
            description: input.description.clone(),
            lines: input.lines.clone(),
            tax_lines: input.tax_lines.clone(),
        };
        let (header, lines, taxes, _) = self
            .prepare_document(c, s, company, None, &new_document, None)
            .await?;

        let book = self.ledger.get_book_on(c, s, company).await?;
        let accounts = self.ledger.list_accounts_on(c, s, company).await?;
        account(
            &accounts,
            input.paid_from_account_id,
            "paid_from_account_id",
            &[AccountType::Asset, AccountType::Liability],
        )?;
        let settings = store::settings(c, s.tenant(), company)
            .await?
            .ok_or(PayablesError::PayablesNotConfigured)?
            .1;
        let vendor = self.vendor_read_on(c, s, company, input.vendor_id).await?;
        let payable_account_id = vendor
            .payable_account_id
            .unwrap_or(settings.payable_account_id);
        if input.paid_from_account_id == payable_account_id {
            return Err(invalid(
                "paid_from_account_id",
                "cannot be the bill's payable control account; choose a bank, cash, card or clearing account",
            ));
        }
        let payment_reference = optional(&input.reference, "reference", 100)?
            .or_else(|| header["party_document_number"].as_str().map(str::to_owned));

        let party_name = value_text(&header, "party_name")?;
        let party_doc_number = header["party_document_number"].as_str().unwrap_or_default();
        let preview_approval = Approval {
            source: MODULE.into(),
            action: "document_approval".into(),
            subject_type: "bill".into(),
            subject_id: 1,
            subject: format!("Bill {party_doc_number} from {party_name}")
                .chars()
                .take(200)
                .collect(),
            prepared_by: vec![Preparer {
                user_id: s.user(),
                impersonator_id: s.impersonator().map(|p| p.user()),
            }],
            override_reason: None,
        };
        // Honors company duty_separation strictly: returns LedgerError::SamePerson
        // when a second approver is required.
        let approval = self
            .ledger
            .preview_approval_on(c, s, company, &preview_approval)
            .await?;

        let doc = synthetic_document(input.vendor_id, payable_account_id, &header, &lines, &taxes)?;
        let bill_lines =
            fx_posting::document_entry_lines(&doc, payable_account_id, book.minor_units)?;
        let bill_entry = NewEntry {
            entry_date: doc.document_date,
            description: format!("Bill {party_doc_number} from {party_name}")
                .chars()
                .take(500)
                .collect(),
            reference: doc.party_document_number.clone(),
            lines: bill_lines,
        };
        let bill_options = PostOptions {
            owner: None,
            settlement_account_ids: vec![],
            allow_withdrawn_currencies: true,
            copied: false,
        };
        let bill_posting = self
            .ledger
            .preview_post_entry_on(c, s, company, &bill_entry, &bill_options)
            .await
            .map_err(|e| map_ledger_entry_date(e.into(), "document_date"))?;

        let is_foreign = doc.currency_code != book.currency_code;
        let txn_units = book.units_of(c, &doc.currency_code).await?;
        let currency_spec = bilibi_finance_ledger::TransactionCurrency {
            code: doc.currency_code.clone(),
            minor_units: txn_units,
            is_foreign,
        };
        let payment_rate_override = if payment_date == doc.document_date {
            Some(doc.exchange_rate)
        } else {
            input.exchange_rate
        };
        let payment_rate = currency::resolve_exchange_rate_on(
            &self.ledger,
            c,
            s,
            company,
            &book,
            &currency_spec.code,
            payment_rate_override,
            payment_date,
        )
        .await?;
        let payment_plan = fx_posting::plan_payment(
            &doc.currency_code,
            &book.currency_code,
            book.minor_units,
            payment_rate,
            doc.total,
            &[(doc.clone(), doc.total, doc.total, doc.functional_total)],
            Some(&settings),
            &accounts,
        )?;
        let (payment_entry, payment_options) = fx_posting::payment_entry(
            payment_date,
            input.paid_from_account_id,
            &party_name,
            payment_reference.clone(),
            optional(&input.description, "description", 500)?,
            &payment_plan,
        );
        let payment_posting = self
            .ledger
            .preview_post_entry_on(c, s, company, &payment_entry, &payment_options)
            .await
            .map_err(|e| map_ledger_entry_date(e.into(), "payment_date"))?;

        let mut account_ids = vec![
            Some(payable_account_id),
            Some(input.paid_from_account_id),
            payment_plan.fx_gain_account_id,
            payment_plan.fx_loss_account_id,
        ];
        account_ids.extend(
            lines
                .iter()
                .chain(&taxes)
                .map(|row| row["account_id"].as_i64()),
        );
        let referenced = accounts
            .into_iter()
            .filter(|a| account_ids.contains(&Some(a.id)))
            .collect();

        Ok(PreparedDirectExpense {
            new_document,
            payment_date,
            payment_reference,
            payment_exchange_rate: payment_rate_override,
            payable_account_id,
            header,
            lines,
            taxes,
            book,
            approval,
            bill_posting,
            payment_posting,
            payment_plan,
            accounts: referenced,
        })
    }

    pub(crate) async fn record_direct_expense_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &NewDirectExpense,
    ) -> Result<DirectExpense> {
        for cap in DIRECT_EXPENSE_CAPABILITIES {
            join(tx, s, company, cap).await?;
        }
        let prepared = self
            .prepare_direct_expense(tx.sql(), s, company, input)
            .await?;

        let draft = self
            .create_document_on(tx, s, company, None, &prepared.new_document, None)
            .await?;
        self.ledger
            .check_approval(tx, s, company, &documents::approval(&draft))
            .await?;
        documents::advance(tx, s, company, draft.id, "approved", None, None).await?;
        let posted_bill = self
            .post_document_on(tx, s, company, draft.id)
            .await
            .map_err(|e| map_ledger_entry_date(e, "document_date"))?;

        let new_payment = NewPayment {
            payment_date: prepared.payment_date,
            vendor_id: Some(input.vendor_id),
            supplier_key: None,
            paid_from_account_id: input.paid_from_account_id,
            exchange_rate: prepared.payment_exchange_rate,
            reference: prepared.payment_reference,
            description: input.description.clone(),
            allocations: vec![AllocationInput {
                document_id: posted_bill.id,
                amount: posted_bill.total,
            }],
            already_paid: true,
        };
        let submitted = self.submit_payment_on(tx, s, company, &new_payment).await?;
        let payment = self
            .approve_payment_on(tx, s, company, submitted.id, None)
            .await
            .map_err(|e| map_ledger_entry_date(e, "payment_date"))?;

        let tenant = s.tenant();
        let document = store::document(tx.sql(), tenant, company, posted_bill.id)
            .await?
            .ok_or(PayablesError::DocumentNotFound)?;
        let payment_request = payments::request(tx.sql(), tenant, company, submitted.id).await?;

        Ok(DirectExpense {
            document,
            payment_request,
            payment,
        })
    }
}
