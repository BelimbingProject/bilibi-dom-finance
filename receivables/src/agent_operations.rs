//! H2 reach for Bilimbi.Finance.Receivables's facade-only actions. Transport,
//! consent codes and the outer audited commit belong to Base Agent API.
mod schemas;

use super::*;
use crate::store::{self, Table, CUSTOMERS, HISTORY, SERIES, SETUPS, TAX};
use bilibi_agent_api::{
    Channels, CreatedRecord, Definitions, Guide, Handler, Operation, OperationClient,
    OperationFuture, ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_finance_ledger::{on_heap, ListRequest};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use schemas::{
    aging, codes, configure, contact_search, customer, customer_create, customer_update, customers,
    dated_document, document, document_issue, document_page, document_summary, documents,
    draft_create, draft_update, history, invoicing_readiness, invoicing_readiness_output, output,
    payment, payment_record, payment_reverse, payments, send_invoice, series_create, series_update,
    target, tax_create, tax_update, write_off_decide, write_off_reverse, write_off_submit,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, future::Future, pin::Pin, sync::OnceLock};

/// A review's changes, and the prepared issue when the action issues.
type Changes = (Value, Option<posting::PreparedIssue>);

static OWNER: OnceLock<Arc<Receivables>> = OnceLock::new();
pub(super) fn bind(owner: Arc<Receivables>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate receivables operation binding".into()))
}
pub(super) fn owner() -> bilibi_agent_api::Result<&'static Receivables> {
    OWNER.get().map(Arc::as_ref).ok_or(Error::Internal.into())
}

pub(super) fn failure(error: ReceivableError, children: &str) -> bilibi_agent_api::Error {
    use bilibi_agent_api::Error as E;
    let errors = match error {
        ReceivableError::Unauthorized | ReceivableError::Ledger(LedgerError::Unauthorized) => {
            return E::Forbidden;
        }
        ReceivableError::CompanyNotFound
        | ReceivableError::SeriesNotFound
        | ReceivableError::TaxCodeNotFound
        | ReceivableError::CashDiscountTermNotFound
        | ReceivableError::CustomerNotFound
        | ReceivableError::DocumentNotFound
        | ReceivableError::PaymentNotFound
        | ReceivableError::PrepaymentNotFound
        | ReceivableError::PrepaymentAllocationNotFound => return E::NotFound,
        ReceivableError::Failed(error) | ReceivableError::Ledger(LedgerError::Failed(error)) => {
            return error.into();
        }
        ReceivableError::Invalid(errors) => errors,
        ReceivableError::Ledger(LedgerError::Invalid(errors)) => errors
            .into_iter()
            .map(|e| FieldError {
                field: e.field.into(),
                line: e.line,
                message: e.message,
            })
            .collect(),
        ReceivableError::Ledger(LedgerError::BookNotOpen) => {
            return E::InvalidInput(BTreeMap::from([(
                "base".into(),
                vec![
                    "The company's book is not open. Call finance.receivables.invoicing.readiness to see every missing setup step, or open the book with finance.ledger.book.open.".into(),
                ],
            )]));
        }
        ReceivableError::NotConfigured => {
            return E::InvalidInput(BTreeMap::from([(
                "base".into(),
                vec![
                    "Receivables is not configured. Call finance.receivables.invoicing.readiness to see every missing setup step, or configure default accounts with finance.receivables.setup.configure.".into(),
                ],
            )]));
        }
        other => {
            return E::InvalidInput(BTreeMap::from([("base".into(), vec![other.to_string()])]));
        }
    };
    let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for e in errors {
        let field = e.line.map_or_else(
            || e.field.clone(),
            |n| format!("{children}.{}.{}", n - 1, e.field),
        );
        fields.entry(field).or_default().push(e.message);
    }
    E::InvalidInput(fields)
}
fn company(scope: &Scope, input: &Value) -> Result<i64> {
    bilibi_finance_ledger::company_input::target(scope, input)
        .map_err(|_| ReceivableError::InvalidOption)
}
fn id(input: &Value, field: &str) -> Result<i64> {
    input[field]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or(ReceivableError::InvalidOption)
}

#[derive(Clone, Copy)]
enum Write {
    Configure,
    SendInvoice,
    Code(Table, Option<&'static str>),
    Draft(bool),
    Discard,
    Issue,
    Payment,
    Reverse,
    BadDebt(&'static str),
}
impl Write {
    fn capability(self) -> &'static str {
        match self {
            Self::Configure => MANAGE_SETUP,
            Self::SendInvoice => ISSUE,
            Self::Code(t, _) => {
                if t.name == CUSTOMERS.name {
                    MANAGE_CUSTOMERS
                } else {
                    MANAGE_SETUP
                }
            }
            Self::Draft(_) | Self::Discard => MANAGE_DOCUMENTS,
            Self::Issue => ISSUE,
            Self::Payment | Self::Reverse => POST_PAYMENTS,
            Self::BadDebt("submit") => SUBMIT_WRITE_OFFS,
            Self::BadDebt(_) => APPROVE_WRITE_OFFS,
        }
    }
    fn summary(self) -> &'static str {
        match self {
            Self::BadDebt("submit") => {
                "Propose an invoice-linked bad-debt journal; nothing posts until approval. No tax relief is inferred."
            }
            Self::BadDebt("approve") => {
                "Approve and post the bad-debt journal atomically with the invoice write-off. Revenue and tax remain unchanged."
            }
            Self::BadDebt("reverse") => {
                "Reverse the owned write-off journal and restore the invoice balance before recording any recovery receipt."
            }
            Self::BadDebt(_) => {
                "Reject the proposed bad-debt journal without posting; retain its evidence and decision."
            }
            Self::SendInvoice => "Queue the reviewed invoice and PDF for email delivery.",
            Self::Configure => {
                "Change document defaults or the printed layout; issued invoices keep their original control account."
            }
            Self::Code(t, None) if t.name == SERIES.name => {
                "Create a numbering series; code, kind, prefix and width are permanent."
            }
            Self::Code(t, Some(_)) if t.name == SERIES.name => {
                "Change the series name or active flag; preserve its numbering definition."
            }
            Self::Code(t, None) if t.name == TAX.name => {
                "Create a tax code; code and rate are permanent. Saved document snapshots do not change."
            }
            Self::Code(t, Some(_)) if t.name == TAX.name => {
                "Change tax code name, account or active flag; saved document snapshots do not change."
            }
            Self::Code(_, None) => {
                "Create the company when requested, link the Finance customer and record its current customer relationship in one transaction."
            }
            Self::Code(_, Some(_)) => {
                "Change the customer's payment terms or availability; already issued documents retain their party snapshot."
            }
            Self::Draft(false) => {
                "Keep an unnumbered draft with rounded line and tax snapshots; no entry posts."
            }
            Self::Draft(true) => {
                "Change the draft; omitted lines keep snapshots, an array replaces them, and an empty array clears them."
            }
            Self::Discard => {
                "Discard the draft permanently, retaining its lines and totals without numbering or posting."
            }
            Self::Issue => {
                "Issue this saved invoice or credit note permanently: freeze party and due date, number it and post its owned entry."
            }
            Self::Payment => {
                "Number and post a receipt allocated in full to these invoices using their original control accounts."
            }
            Self::Reverse => {
                "Correct the receipt once with a dated mirror entry; retain its original record and allocations."
            }
        }
    }
    fn error(self, error: ReceivableError) -> bilibi_agent_api::Error {
        failure(
            error,
            if matches!(self, Self::Payment) {
                "allocations"
            } else {
                "lines"
            },
        )
    }
    async fn review(
        self,
        client: &dyn OperationClient,
        scope: &Scope,
        input: &Value,
    ) -> Result<Changes> {
        let service = OWNER.get().ok_or(Error::Internal)?;
        let company = company(scope, input)?;
        service
            .join(client, scope, company, self.capability())
            .await?;
        let (changes, prepared_issue) =
            self.changes(service, client, scope, company, input).await?;
        let mut review = json!({"company_id":company,"summary":self.summary(),"changes":changes});
        decimal_text(&mut review);
        Ok((review, prepared_issue))
    }
    /// What each action would change, with the issue it prepared. Picking the
    /// action here and not in an `async fn` leaves its caller polling that one
    /// action, without stack room for all the others.
    fn changes<'a>(
        self,
        service: &'a Receivables,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company: i64,
        input: &'a Value,
    ) -> Pin<Box<dyn Future<Output = Result<Changes>> + Send + 'a>> {
        match self {
            Self::SendInvoice => Box::pin(async move {
                Ok((
                    service.review_mail(client, scope, company, input).await?,
                    None,
                ))
            }),
            Self::BadDebt(action) => Box::pin(async move {
                Ok((
                    service
                        .review_write_off(client, scope, company, action, input)
                        .await?,
                    None,
                ))
            }),
            Self::Configure | Self::Code(_, _) => Box::pin(async move {
                let p = match self {
                    Self::Configure => service.prepare_setup(client, scope, company, input).await?,
                    Self::Code(table, field) => {
                        service
                            .prepare_code(
                                client,
                                scope,
                                company,
                                table,
                                field.map(|f| id(input, f)).transpose()?,
                                input,
                            )
                            .await?
                    }
                    _ => unreachable!(),
                };
                let mut review = json!({"before":p.before,"after":p.after,"accounts":p.accounts,"target":p.target});
                if !p.default_series.is_empty() {
                    review["default_series"] = json!(p.default_series);
                }
                Ok((review, None))
            }),
            Self::Draft(update) => Box::pin(async move {
                let p = service
                    .prepare_draft(
                        client,
                        scope,
                        company,
                        update.then(|| id(input, "document_id")).transpose()?,
                        input,
                    )
                    .await?;
                Ok((
                    json!({"before":p.before,"after":p.after,"replacement_lines_and_tax":p.replacement,"facts":p.facts}),
                    None,
                ))
            }),
            Self::Discard => Box::pin(async move {
                let document = id(input, "document_id")?;
                documents::draft(client, scope.tenant(), company, document).await?;
                Ok((
                    json!({"before":documents::read(client,scope.tenant(),company,document).await?,"status":"discarded"}),
                    None,
                ))
            }),
            Self::Issue => Box::pin(async move {
                let p = service
                    .prepare_issue(client, scope, company, id(input, "document_id")?, input)
                    .await?;
                let posting = service
                    .ledger
                    .preview_post_entry_on(client, scope, company, &p.entry, &p.options)
                    .await?;
                let changes = json!({"after":p.after,"facts":p.facts,"posting":posting});
                Ok((changes, Some(p)))
            }),
            Self::Payment => Box::pin(async move {
                let p = service
                    .prepare_payment(client, scope, company, input)
                    .await?;
                let posting = service
                    .ledger
                    .preview_post_entry_on(client, scope, company, &p.entry, &p.options)
                    .await?;
                Ok((
                    json!({"after":p.after,"allocations":p.allocations,"facts":p.facts,"posting":posting}),
                    None,
                ))
            }),
            Self::Reverse => Box::pin(async move {
                let p = service
                    .prepare_reversal(client, scope, company, id(input, "payment_id")?, input)
                    .await?;
                let posting = service
                    .ledger
                    .preview_reverse_owned_entry_on(
                        client,
                        scope,
                        company,
                        p.before.ledger_entry_id,
                        &p.owner,
                        &p.reversal,
                    )
                    .await?;
                let mut changes = json!({"before":p.before,"after":p.after,"posting":posting});
                if !p.fiscal_notes.is_empty() {
                    changes["fiscal_notes"] = json!(p.fiscal_notes);
                }
                Ok((changes, None))
            }),
        }
    }
}

// SQL JSON snapshots retain arbitrary precision. Wire reviews use text for
// decimals too, including before images nested in facts and tax snapshots.
pub(super) fn decimal_text(value: &mut Value) {
    match value {
        Value::Array(rows) => rows.iter_mut().for_each(decimal_text),
        Value::Object(fields) => {
            for (key, v) in fields {
                if matches!(
                    key.as_str(),
                    "rate"
                        | "exchange_rate"
                        | "invoice_exchange_rate"
                        | "quantity"
                        | "unit_price"
                        | "amount"
                        | "settled_amount"
                        | "cash_received"
                        | "discount_amount"
                        | "discount_total"
                        | "tax_rate"
                        | "tax_amount"
                        | "taxable_amount"
                        | "functional_tax_amount"
                        | "functional_taxable_amount"
                        | "subtotal"
                        | "tax_total"
                        | "total"
                        | "outstanding"
                        | "functional_subtotal"
                        | "functional_tax_total"
                        | "functional_total"
                        | "functional_settled_amount"
                        | "functional_deposit_amount"
                        | "functional_outstanding"
                        | "functional_amount"
                        | "remaining_amount"
                        | "functional_remaining_amount"
                        | "original_amount"
                        | "total_functional_remaining"
                        | "deposit_exchange_rate"
                        | "functional_discount_total"
                        | "functional_cash_received"
                        | "functional_discount_amount"
                        | "realized_fx_gain_loss"
                        | "transaction_original_total"
                        | "transaction_outstanding"
                        | "functional_original_total"
                        | "target_functional_amount"
                ) && v.is_number()
                {
                    *v = Value::String(v.to_string());
                } else {
                    decimal_text(v);
                }
            }
        }
        _ => (),
    }
}

// The pinned engine previews every step before running any. Fence again at
// execution so earlier plan steps cannot silently change later reviewed facts.
// Only hashes live in this transaction-local FIFO, never inputs or credentials.
pub(super) async fn fence(
    client: &dyn OperationClient,
    facts: &Value,
    consume: bool,
) -> bilibi_agent_api::Result<()> {
    let encoded = facts.to_string();
    let row = client.query_opt("SELECT encode(sha256(convert_to($1,'UTF8')),'hex'), COALESCE(NULLIF(current_setting('finance.receivables_reviews',true),''),'[]')::jsonb", &[&encoded]).await?.ok_or(Error::Internal)?;
    let digest: String = row.get(0);
    let mut pending: Vec<String> =
        serde_json::from_value(row.get(1)).map_err(|_| Error::Internal)?;
    if consume {
        if pending.first() != Some(&digest) {
            return Err(bilibi_agent_api::Error::Backend(
                bilibi_database::Error::Conflict,
            ));
        }
        pending.remove(0);
    } else {
        pending.push(digest);
    }
    client
        .query_opt(
            "SELECT set_config('finance.receivables_reviews',$1,true)",
            &[&json!(pending).to_string()],
        )
        .await?;
    Ok(())
}
impl Write {
    /// The page a person opens to see what this write changed: the record's
    /// own page, or the settings page for setup, series and tax codes.
    fn page(&self, record: &Value) -> Value {
        use crate::web::{CUSTOMERS as CUSTOMER_PAGES, INVOICES, RECEIPTS, SETTINGS};
        let record_page = |base: &str| json!(format!("{base}/{}", record["id"]));
        match self {
            Self::BadDebt(_) => json!(format!("{INVOICES}/{}", record["document_id"])),
            Self::Configure => json!(SETTINGS),
            Self::SendInvoice => json!(format!("{INVOICES}/{}", record["document_id"])),
            Self::Code(table, _) if table.name == CUSTOMERS.name => record_page(CUSTOMER_PAGES),
            Self::Code(..) => json!(SETTINGS),
            Self::Draft(_) | Self::Discard | Self::Issue => record_page(INVOICES),
            Self::Payment | Self::Reverse => record_page(RECEIPTS),
        }
    }
}
impl WriteHandler for Write {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        let kind = match self {
            Self::Code(t, None) if t.name == SERIES.name => "finance.receivables.series",
            Self::Code(t, None) if t.name == TAX.name => "finance.receivables.tax_code",
            Self::Code(t, None) if t.name == CUSTOMERS.name => "finance.receivables.customer",
            Self::Draft(false) => "finance.receivables.document",
            Self::Payment => "finance.receivables.payment",
            Self::BadDebt("submit") => "finance.receivables.write_off",
            _ => return None,
        };
        Some(CreatedRecord {
            kind,
            id_pointer: "/record/id",
        })
    }
    fn in_import_picker(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let (review, _) = self
                .review(client, scope, input)
                .await
                .map_err(|e| self.error(e))?;
            fence(
                client,
                &json!({"action":self.summary(),"input":input,"review":review}),
                false,
            )
            .await?;
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company(scope, input).map_err(|e| self.error(e))?;
            let (review, prepared_issue) = on_heap(|| self.review(tx.sql(), scope, input))
                .await
                .map_err(|e| self.error(e))?;
            fence(
                tx.sql(),
                &json!({"action":self.summary(),"input":input,"review":review}),
                true,
            )
            .await?;
            // One handler runs every write, so each arm keeps its own on the heap.
            let record: Result<Value> = async {
                Ok(match *self {
                    Self::BadDebt(action) => json!(
                        on_heap(|| service.write_off_on(tx, scope, company, action, input)).await?
                    ),
                    Self::SendInvoice => {
                        on_heap(|| service.queue_mail_on(tx, scope, company, input)).await?
                    }
                    Self::Configure => {
                        json!(on_heap(|| service.configure_on(tx, scope, company, input)).await?)
                    }
                    Self::Code(table, field) => {
                        let id = field.map(|f| id(input, f)).transpose()?;
                        if table.name == CUSTOMERS.name {
                            json!(
                                on_heap(|| service.save_customer_on(tx, scope, company, id, input))
                                    .await?
                            )
                        } else {
                            let row = on_heap(|| {
                                service.save_code_on(tx, scope, company, table, id, input)
                            })
                            .await?;
                            if table.name == TAX.name {
                                json!(store::decode::<TaxCode>(row)?)
                            } else {
                                json!(store::decode::<Series>(row)?)
                            }
                        }
                    }
                    Self::Draft(update) => {
                        let id = update.then(|| id(input, "document_id")).transpose()?;
                        let document =
                            on_heap(|| service.save_draft_on(tx, scope, company, id, input))
                                .await?;
                        if !update {
                            on_heap(|| service.publish_invoice_draft(tx, company, &document))
                                .await?;
                        }
                        json!(document)
                    }
                    Self::Discard => {
                        let id = id(input, "document_id")?;
                        json!(on_heap(|| service.discard_draft_on(tx, scope, company, id)).await?)
                    }
                    Self::Issue => {
                        let id = id(input, "document_id")?;
                        let issue = prepared_issue.ok_or(Error::Internal)?;
                        json!(
                            on_heap(|| service.issue_prepared_on(tx, scope, company, id, issue))
                                .await?
                        )
                    }
                    Self::Payment => json!(
                        on_heap(|| service.record_payment_on(tx, scope, company, input)).await?
                    ),
                    Self::Reverse => {
                        let id = id(input, "payment_id")?;
                        json!(
                            on_heap(|| service.reverse_payment_on(tx, scope, company, id, input))
                                .await?
                        )
                    }
                })
            }
            .await;
            let record = record.map_err(|e| self.error(e))?;
            let path = self.page(&record);
            Ok(json!({"record":record,"path":path}).into())
        })
    }
}

enum Read {
    Setup,
    History,
    Codes(Table),
    Customer,
    CustomersByContact,
    Document,
    Documents,
    DocumentPage,
    DocumentSummary,
    Payment,
    Payments,
    Aging,
    WriteOffAccounts,
    BookFigures,
    InvoicingReadiness,
}
impl ReadHandler for Read {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_transaction(&self) -> bool {
        matches!(self, Self::Aging | Self::Document)
    }

    fn isolation(&self) -> tokio_postgres::IsolationLevel {
        tokio_postgres::IsolationLevel::RepeatableRead
    }

    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company(scope, input).map_err(|e| failure(e, "lines"))?;
            let pinned_document = matches!(self, Self::Document)
                && (!input["as_of"].is_null()
                    || [
                        "through_entry_number",
                        "through_opening_batch_id",
                        "through_settlement_number",
                    ]
                    .iter()
                    .any(|key| !input[key].is_null()));
            service
                .authorize_on(client, scope, company, VIEW)
                .await
                .map_err(|e| failure(e, "lines"))?;
            let tenant = scope.tenant();
            let limit = input["page_size"].as_i64().unwrap_or(100).clamp(1, 100);
            let after = input["after"].as_i64().unwrap_or(0);
            let result:Result<Value> = async {
                Ok(match *self {
                    // Only how an amount is written (currency and decimal places), decided
                    // under Receivables view, so a page can format money without ledger view.
                    Self::BookFigures => json!({"book":service.ledger.book_figures_on(client,scope,company,VIEW).await?}),
                    Self::InvoicingReadiness => {
                        let as_of = input["as_of"]
                            .as_str()
                            .map(|text| text.parse::<jiff::civil::Date>().map_err(|_| invalid("as_of", "is not a date")))
                            .transpose()?;
                        json!(service.invoicing_readiness_on(client, scope, company, as_of).await?)
                    }
                    Self::WriteOffAccounts => json!({"accounts":write_offs::eligible_offsets(client,service,scope,company).await?}),
                    Self::Setup => {
                        let paid_into: Vec<i64> = client.query("SELECT deposit_account_id FROM finance_receivables_payments WHERE tenant_id=$1 AND company_id=$2 UNION SELECT deposit_account_id FROM finance_receivables_prepayments WHERE tenant_id=$1 AND company_id=$2", &[&tenant,&company]).await?.iter().map(|r| r.get(0)).collect();
                        json!({"setup":store::find(client,SETUPS,tenant,company,None).await?.map(store::decode::<Setup>).transpose()?,"paid_into_account_ids":paid_into})
                    }
                    Self::Codes(table) => {
                        let customer=table.name==CUSTOMERS.name;
                        let mut rows:Vec<Value> = if customer {
                            let only:Option<Vec<i64>>=input["customer_ids"].as_array().map(|ids|ids.iter().filter_map(Value::as_i64).collect());
                            client.query("SELECT to_jsonb(r) FROM finance_receivables_customers r WHERE tenant_id=$1 AND company_id=$2 AND id>$3 AND ($5::bigint[] IS NULL OR id=ANY($5)) ORDER BY id LIMIT $4",&[&tenant,&company,&after,&(limit+1),&only]).await?.iter().map(|r|r.get(0)).collect()
                        } else {
                            let cursor=input["after_code"].as_str();
                            let sql=format!("SELECT to_jsonb(r) FROM {} r WHERE tenant_id=$1 AND company_id=$2 AND ($3::text IS NULL OR code>$3) ORDER BY code LIMIT $4",table.name);
                            client.query(&sql,&[&tenant,&company,&cursor,&(limit+1)]).await?.iter().map(|r|r.get(0)).collect()
                        };
                        let more=rows.len()>limit as usize;rows.truncate(limit as usize);
                        let next=more.then(||rows.last().map(|r|r[if customer {"id"} else {"code"}].clone())).flatten();
                        let mut records=Vec::with_capacity(rows.len());
                        let contacts=input["contacts"]!=json!(false);
                        let finance_only=input["finance_only"]==json!(true);
                        if customer && !finance_only {
                            records.extend(service.customers(client,scope,rows,contacts).await?.into_iter().map(|c|json!(c)));
                        } else {
                            for row in rows {records.push(if customer {json!({"id":row["id"],"payment_terms_days":row["payment_terms_days"],"cash_discount_term_id":row["cash_discount_term_id"],"active":row["active"]})} else if table.name==TAX.name {json!(store::decode::<TaxCode>(row)?)} else {json!(store::decode::<Series>(row)?)});}
                        }
                        if customer {json!({"records":records,"next_after_id":next})} else {json!({"records":records,"next_after_code":next})}
                    }
                    Self::Aging => {
                        let as_of: jiff::civil::Date = input["as_of"].as_str().ok_or(ReceivableError::InvalidOption)?.parse().map_err(|_| invalid("as_of", "is not a date"))?;
                        let mut options = AgingOptions {through_entry_number:input["through_entry_number"].as_i64(),through_opening_batch_id:input["through_opening_batch_id"].as_i64(),through_settlement_number:input["through_settlement_number"].as_i64(),..Default::default()};
                        if let Some(days) = input["bucket_days"].as_array() {
                            options.bucket_days = days.iter().filter_map(Value::as_i64).collect();
                        }
                        let report = service.aged_receivables_on(client.transaction().ok_or(bilibi_database::Error::Internal)?, scope, company, as_of, &options).await?;
                        let ids: Vec<i64> = report.customers.iter().map(|c| c.customer_id).collect();
                        let rows = client.query("SELECT DISTINCT ON (customer_id) customer_id,status FROM finance_receivables_mail WHERE tenant_id=$1 AND company_id=$2 AND customer_id=ANY($3) ORDER BY customer_id,id DESC", &[&tenant,&company,&ids]).await?;
                        let statuses: BTreeMap<i64, String> = rows.into_iter().map(|row| (row.get(0),row.get(1))).collect();
                        // Deposits are liabilities. Keep them beside the aged balances,
                        // at the same cut-off, without changing any control total.
                        let deposits = service.open_prepayment_summary_on(client,scope,company,None,None,Some((as_of,report.through_entry_number))).await?;
                        let mut held = BTreeMap::new();
                        for deposit in deposits.parties {
                            *held.entry(deposit.customer_id).or_insert(rust_decimal::Decimal::ZERO) += deposit.functional_remaining_amount.amount();
                        }
                        let mut value = json!(report);
                        value["deposits_held"] = json!(held);
                        if let Some(customers) = value["customers"].as_array_mut() {
                            for customer in customers { if let Some(status) = customer["customer_id"].as_i64().and_then(|id| statuses.get(&id)) { customer["statement_status"] = json!(status); } }
                        }
                        value
                    }
                    Self::Customer => {
                        let row = store::find(client, CUSTOMERS, tenant, company, Some(id(input,"customer_id")?))
                            .await?.ok_or(ReceivableError::CustomerNotFound)?;
                        json!(service.customer(client, scope, row).await?)
                    },
                    Self::CustomersByContact => {
                        let search = input["search"].as_str().unwrap_or_default();
                        json!({"customer_ids":service.customers_by_contact(client, scope, company, search).await?})
                    }
                    Self::Document => {
                        let mut result = if pinned_document {
                            let document = id(input,"document_id")?;
                            service.document_at_on(client.transaction().ok_or(bilibi_database::Error::Internal)?, scope, company, document, input).await?
                        } else {
                            let mut document = documents::read(client,tenant,company,id(input,"document_id")?).await?;
                            let asked = [(document.id, document.kind.as_str(), document.status.as_str(), document.opening.is_some())];
                            document.fiscal = service.fiscal_on(client, scope, company, &asked).await?.0.pop().unwrap_or_default();
                            document.part_of = documents::parts::of_document(client, tenant, company, &document).await?;
                            let mut result = json!(document);
                            result["mail_status"] = client.query_opt("SELECT status FROM finance_receivables_mail WHERE tenant_id=$1 AND company_id=$2 AND document_id=$3 ORDER BY id DESC LIMIT 1", &[&tenant, &company, &document.id]).await?.map_or(Value::Null, |r| json!(r.get::<_, String>(0)));
                            result
                        };
                        result["prepayment_allocations"] = crate::prepayments::operations::applied(client,scope,company,id(input,"document_id")?,&result["balance_pins"]).await?;
                        result
                    },
                    Self::Payments => {
                        let found = service.page_payments_on(client, scope, company, &PaymentQuery {
                            list: ListRequest::read(input),
                            customer_id: input["customer_id"].as_i64(),
                            status: input["status"].as_str().map(str::to_owned),
                            document_id: input["document_id"].as_i64(),
                        }).await?;
                        let named = input["names"] != json!(false);
                        let ids: Vec<i64> = found.records.iter().filter(|_| named).map(|p| p.customer_id).collect();
                        let names = service.customer_names(client, scope, company, &ids).await?;
                        let mut value = json!(found);
                        if let Some(records) = value["records"].as_array_mut() {
                            for record in records {
                                if let Some((code, name)) = record["customer_id"].as_i64().and_then(|id| names.get(&id)) {
                                    record["customer_code"] = json!(code);
                                    record["customer_name"] = json!(name);
                                }
                            }
                        }
                        value
                    }
                    Self::DocumentPage => crate::document_page::page(client, service, scope, company, input).await?,
                    Self::DocumentSummary => crate::document_page::summary(client, scope, company, input).await?,
                    Self::Payment => {
                        let mut payment = posting::read_payment(client,tenant,company,id(input,"payment_id")?).await?;
                        service.payment_fiscal_on(client, scope, company, &mut payment).await?;
                        json!(payment)
                    },
                    Self::History | Self::Documents => {
                        let customer = input["customer_id"].as_i64();
                        let kind = input["kind"].as_str();
                        let status = input["status"].as_str();
                        let source = input["source"].as_str();
                        let (sql,params): (String,Vec<&(dyn tokio_postgres::types::ToSql+Sync)>) = match self {
                            Self::History => (format!("SELECT to_jsonb(r) FROM {} r WHERE tenant_id=$1 AND company_id=$2 AND id>$3 ORDER BY id LIMIT $4",HISTORY.name),vec![&tenant,&company,&after,&(limit)]),
                            _ => (format!("{} AND d.id>$3 AND ($4::bigint IS NULL OR d.customer_id=$4) AND ($5::text IS NULL OR d.kind=$5) AND ($6::text IS NULL OR d.status=$6) AND ($8::text IS NULL OR finance_receivables_document_source($1,$2,d.id)=$8) ORDER BY d.id LIMIT $7",documents::READ),vec![&tenant,&company,&after,&customer,&kind,&status,&limit,&source]),
                        };
                        let records:Vec<Value> = client.query(&sql,&params).await?.iter().map(|r| {
                            if matches!(self,Self::History) {store::decode::<SetupChange>(r.get(0)).map(|r|json!(r))}
                            else {store::decode::<Document>(r.get(0)).map(|r|json!(r))}
                        }).collect::<std::result::Result<_,_>>()?;
                        json!({"next_after":records.last().map(|r|r["id"].clone()),"records":records})
                    }
                })
            }.await;
            Ok(result.map_err(|e| failure(e, "lines"))?.into())
        })
    }
}

inventory::submit! { Contribution::new(DEFINITIONS,"finance/receivables.operations",Provenance {module:MODULE,source:file!(),line:line!()},&Definitions {
    operations:&[
        Operation {key:"finance.receivables.write_off.accounts",title:"Read bad-debt journal accounts",summary:"Active allowance assets and expense accounts, excluding every current or historical receivables control and every account receipts are paid into.",keywords:&[],capability:VIEW,input:target,output,handler:Handler::Read(&Read::WriteOffAccounts),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.write_off.submit",title:"Propose a bad-debt journal",summary:"Propose a dated invoice write-off against the book's allowance or expense account, with reason and evidence. No posting until approval.",keywords:&[],capability:SUBMIT_WRITE_OFFS,input:write_off_submit,output,handler:Handler::SafeWrite(&Write::BadDebt("submit")),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.write_off.approve",title:"Approve a bad-debt journal",summary:"Require a different reviewer, then post the owned journal and reduce the invoice balance atomically. No tax relief or filing.",keywords:&[],capability:APPROVE_WRITE_OFFS,input:write_off_decide,output,handler:Handler::SafeWrite(&Write::BadDebt("approve")),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.write_off.reject",title:"Reject a bad-debt journal",summary:"Keep the proposed journal and rejection reason without posting.",keywords:&[],capability:APPROVE_WRITE_OFFS,input:write_off_decide,output,handler:Handler::SafeWrite(&Write::BadDebt("reject")),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.write_off.reverse",title:"Reverse a bad-debt journal",summary:"Restore the invoice balance with an owned mirror journal before recording any recovery receipt. Also requires a different reviewer.",keywords:&[],capability:APPROVE_WRITE_OFFS,input:write_off_reverse,output,handler:Handler::SafeWrite(&Write::BadDebt("reverse")),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.book_figures.get",title:"Read how amounts are written",summary:"Read the company's currency code and decimal places so amounts display correctly. Needs only receivables view, not ledger view; nothing else of the book is returned.",keywords:&[],capability:VIEW,input:target,output,handler:Handler::Read(&Read::BookFigures),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.invoicing.readiness",title:"Check first-invoice setup readiness",summary:"Check every prerequisite required to draft and issue an invoice for the company in one read: company book, chart of accounts, open accounting period, default receivables accounts, invoice numbering series, active customer, and optional tax codes, each with its in-app link and MCP operation key.",keywords:&["readiness","checklist","setup","first invoice","prerequisites","onboarding"],capability:VIEW,input:invoicing_readiness,output:invoicing_readiness_output,handler:Handler::Read(&Read::InvoicingReadiness),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.setup.get",title:"Read receivables setup",summary:"Read default accounts, the invoice layout and the accounts receipts and deposits were paid into.",keywords:&[],capability:VIEW,input:target,output,handler:Handler::Read(&Read::Setup),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.setup.changes",title:"Read setup history",summary:"Read account-default changes in ascending identifier order.",keywords:&[],capability:VIEW,input:history,output,handler:Handler::Read(&Read::History),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.series.list",title:"List numbering series",summary:"Read active and inactive series in code order with a bounded cursor.",keywords:&[],capability:VIEW,input:codes,output,handler:Handler::Read(&Read::Codes(SERIES)),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.tax_code.list",title:"List tax codes",summary:"Read code, frozen rate, posting account and active flag in code order.",keywords:&[],capability:VIEW,input:codes,output,handler:Handler::Read(&Read::Codes(TAX)),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.customer.list",title:"List customers",summary:"Read customers by ID cursor, with Core code and name, contact facts, payment terms and availability.",keywords:&[],capability:VIEW,input:customers,output,handler:Handler::Read(&Read::Codes(CUSTOMERS)),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.customer.get",title:"Read a customer",summary:"Read one customer with its linked company (name, status, tax ID, registration number, email, phone as you may see them) and its own payment terms and availability.",keywords:&[],capability:VIEW,input:customer,output,handler:Handler::Read(&Read::Customer),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.customer.find_by_contact",title:"Find customers by email or phone",summary:"Answer the IDs of the customers whose Core company or person has an email or phone containing the words, as you may see it.",keywords:&["search"],capability:VIEW,input:contact_search,output,handler:Handler::Read(&Read::CustomersByContact),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.document.list",title:"List receivables documents",summary:"Read drafts, issued invoices and credit notes, or discarded drafts by identifier with optional filters.",keywords:&[],capability:VIEW,input:documents,output,handler:Handler::Read(&Read::Documents),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.document.page",title:"Read invoices page",summary:"Read a bounded invoices page after applying source, type, status, customer and search filters, stable sorting, count and offset in SQL. Each issued invoice says where its money is: payment_status (awaiting_payment, part_paid, paid) and days_overdue. party_code and party_name are frozen-at-issue snapshots (null on drafts; resolve live customer details via customer_id). Delivery-created invoices link via sales_delivery (with order_id and order_number).",keywords:&["opening","overdue","unpaid","paid", "find an invoice", "unpaid invoices"],capability:VIEW,input:document_page,output,handler:Handler::Read(&Read::DocumentPage),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.document.summary",title:"Read what customers owe in three figures",summary:"Read the count and amount of priced draft invoices, the separate count of foreign drafts not priced yet, issued invoices still owed, and those past their due date with the oldest days late.",keywords:&["overdue","unpaid","awaiting payment"],capability:VIEW,input:document_summary,output,handler:Handler::Read(&Read::DocumentSummary),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.document.get",title:"Read a receivables document",summary:"Read saved lines, tax and party snapshots, and either current or pinned outstanding and activity.",keywords:&[],capability:VIEW,input:dated_document,output,handler:Handler::Read(&Read::Document),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.payment.list",title:"List receipts",summary:"Find receipts by number, reference or customer, newest first, one page at a time.",keywords:&[],capability:VIEW,input:payments,output,handler:Handler::Read(&Read::Payments),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.payment.get",title:"Read a receipt",summary:"Read the original receipt, its allocations and optional dated reversal.",keywords:&[],capability:VIEW,input:payment,output,handler:Handler::Read(&Read::Payment),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.aging.get",title:"Read receivables aging",summary:"Read customer residuals at a date and posting pin. Invoices age from their due dates; unapplied credits age from their source dates. Also requires ledger view.",keywords:&["who owes us money", "overdue customers", "chase late payers"],capability:VIEW,input:aging,output,handler:Handler::Read(&Read::Aging),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.setup.configure",title:"Configure receivables",summary:"Choose default accounts or update invoice layout text. Also requires ledger view.",keywords:&[],capability:MANAGE_SETUP,input:configure,output,handler:Handler::SafeWrite(&Write::Configure),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.series.create",title:"Create a numbering series",summary:"Create an invoice, credit note or payment series with a unique code and prefix.",keywords:&[],capability:MANAGE_SETUP,input:series_create,output,handler:Handler::SafeWrite(&Write::Code(SERIES,None)),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.series.update",title:"Change a numbering series",summary:"Change name or active flag; never change its code, kind, prefix or width.",keywords:&[],capability:MANAGE_SETUP,input:series_update,output,handler:Handler::SafeWrite(&Write::Code(SERIES,Some("series_id"))),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.tax_code.create",title:"Create a tax code",summary:"Create a percentage tax code on an active liability account. Also requires ledger view.",keywords:&[],capability:MANAGE_SETUP,input:tax_create,output,handler:Handler::SafeWrite(&Write::Code(TAX,None)),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.tax_code.update",title:"Change a tax code",summary:"Change name, account or active flag, preserving code and rate. Also requires ledger view.",keywords:&[],capability:MANAGE_SETUP,input:tax_update,output,handler:Handler::SafeWrite(&Write::Code(TAX,Some("tax_code_id"))),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.customer.create",title:"Create a customer",summary:"Add a Core Company or Person as a customer with payment terms and availability. Supply record_kind and record_id, new_company, or new_person. Use the Core party code everywhere. Party creation, permanent Finance link and customer relationship commit atomically.",keywords:&["company","party", "start billing a customer"],capability:MANAGE_CUSTOMERS,input:customer_create,output,handler:Handler::SafeWrite(&Write::Code(CUSTOMERS,None)),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.customer.update",title:"Change a customer",summary:"Change payment terms or availability; The linked Core party's facts are refused. Code, link and issued-document snapshots never change.",keywords:&[],capability:MANAGE_CUSTOMERS,input:customer_update,output,handler:Handler::SafeWrite(&Write::Code(CUSTOMERS,Some("customer_id"))),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.draft.create",title:"Create a receivables draft",summary:"Save an unnumbered invoice or credit note with derived amounts. Also requires ledger view and configured setup. A Commerce source may send source_kind, source_id, the Core customer and tax code or rate; the default numbering series is used when series_id is omitted, and the new document id is returned.",keywords:&["quotation","sales order"],capability:MANAGE_DOCUMENTS,input:draft_create,output,handler:Handler::SafeWrite(&Write::Draft(false)),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.draft.update",title:"Change a receivables draft",summary:"Change header or atomically replace lines; omit lines to keep snapshots. Also requires ledger view.",keywords:&[],capability:MANAGE_DOCUMENTS,input:draft_update,output,handler:Handler::SafeWrite(&Write::Draft(true)),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.draft.discard",title:"Discard a receivables draft",summary:"Keep the draft and its lines permanently as discarded, without numbering or posting.",keywords:&[],capability:MANAGE_DOCUMENTS,input:document,output,handler:Handler::SafeWrite(&Write::Discard),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.document.send",title:"Send an invoice",summary:"Queue an email with the issued invoice PDF.",keywords:&[],capability:ISSUE,input:send_invoice,output,handler:Handler::SafeWrite(&Write::SendInvoice),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.document.issue",title:"Issue an invoice or credit note",summary:"Freeze the saved draft, number it and post its owned entry atomically. Also requires ledger view and entries.post.",keywords:&[],capability:ISSUE,input:document_issue,output,handler:Handler::SafeWrite(&Write::Issue),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.payment.record",title:"Record a receipt",summary:"Number and post a fully allocated payment using each invoice's original control. Also requires ledger view and entries.post.",keywords:&["customer paid", "money received from a customer"],capability:POST_PAYMENTS,input:payment_record,output,handler:Handler::SafeWrite(&Write::Payment),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.receivables.payment.reverse",title:"Reverse a receipt",summary:"Correct a payment once with a dated owned mirror entry and reason. Also requires ledger entries.post, not ledger view.",keywords:&[],capability:POST_PAYMENTS,input:payment_reverse,output,handler:Handler::SafeWrite(&Write::Reverse),channels:Channels::Every,step_up:&[]},
    ],
    guides:&[Guide {key:"finance.receivables",title:"Receivables drafts, issuance and receipts",summary:"Configure, draft, review and issue invoices or credit notes; settle and correct receipts without editing posted evidence.",keywords:&[],capability:VIEW,body:include_str!("../guide.md")}],
}) }
