//! A Commerce invoice request becomes a draft invoice, and Finance answers
//! with `invoice_draft_created` v1 (or `invoice_draft_failed` v1 on refusal).
//! No Commerce crate, descriptor edge or SQL.
use crate::{
    orders::PRINCIPAL, Document, ReceivableError as R, Receivables, Result, MANAGE_DOCUMENTS,
    MODULE,
};
use bilibi_agent_api::OperationClient;
use bilibi_authz::SystemScope;
use bilibi_database::{Change, Db, Error, MutationTransaction};
use bilibi_events::{
    Event, EventType, Handoff, NewEvent, On, Subscribe, Subscriber, SubscriberFuture, EVENTS,
    SUBSCRIBERS,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_queue::{
    Ended, Ending, EndingBinding, EndingFuture, Execution, Handler, HandlerBinding, HandlerFuture,
    Outcome, Worker, ENDINGS, HANDLERS, WORKERS,
};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio_postgres::Transaction;

pub(crate) const INVOICE_REQUESTED: &str = "commerce/sales.invoice_requested";
pub(crate) const INVOICE_DRAFT_CREATED: &str = "finance/receivables.invoice_draft_created";
pub(crate) const INVOICE_DRAFT_FAILED: &str = "finance/receivables.invoice_draft_failed";
pub(crate) const SUBSCRIBER: &str = "finance/receivables.invoice_requests";
/// Records a failed Commerce invoice job after the worker principal was refused.
/// Standing, so a revocation of the worker cannot hide the failure.
pub(crate) const FAILURE_PRINCIPAL: &str = "finance-receivables-invoice-failures";
pub(crate) const RECORD_FAILURE: &str = "finance.receivables.invoice.record-failure";
const WORKER: &str = "finance/receivables-commerce-invoice";
pub(crate) const JOB_SERVICE: &str = "finance/receivables.commerce_invoices";
pub(crate) const ENDING_SERVICE: &str = "finance/receivables.commerce_invoice_ended";

inventory::submit! {
    Contribution::new(
        EVENTS,
        INVOICE_DRAFT_CREATED,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &EventType { version: 1 }
    )
}
inventory::submit! {
    Contribution::new(
        EVENTS,
        INVOICE_DRAFT_FAILED,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &EventType { version: 1 }
    )
}
inventory::submit! {
    Contribution::new(
        SUBSCRIBERS,
        SUBSCRIBER,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Subscriber {
            events: &[On { event: INVOICE_REQUESTED, versions: &[1, 2] }],
            handler: &InvoiceRequests,
        },
    )
}

struct InvoiceRequests;

impl Subscribe for InvoiceRequests {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            if !matches!(event.version, 1 | 2) || event.tenant != scope.tenant() {
                return Err(Error::Invalid);
            }
            if event.payload["kind"] == "order" && !event.payload["quotation_id"].is_null() {
                let args = invoice_args(event.payload.clone())?;
                return crate::billing::conversion(
                    tx,
                    scope.tenant(),
                    args["company_id"].as_i64().ok_or(Error::Invalid)?,
                    args["id"].as_i64().ok_or(Error::Invalid)?,
                    &args["quotation_id"],
                )
                .await;
            }
            Ok(Vec::new())
        })
    }

    fn handoff(&self, event: &Event, _changes: &[Change]) -> Option<Handoff> {
        let mut payload = event.payload.clone();
        if event.version == 1 {
            strip_v2_fields(&mut payload);
        }
        invoice_args(payload).ok().map(|args| Handoff {
            worker: WORKER,
            principal: PRINCIPAL,
            args,
        })
    }
}
inventory::submit! {
    Contribution::new(
        WORKERS,
        WORKER,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Worker { max_attempts: 5, validate: invoice_args }
    )
}
inventory::submit! {
    Contribution::new(
        HANDLERS,
        WORKER,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &HandlerBinding { service: JOB_SERVICE, capability: MANAGE_DOCUMENTS }
    )
}
inventory::submit! {
    Contribution::new(
        ENDINGS,
        WORKER,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &EndingBinding { service: ENDING_SERVICE, principal: FAILURE_PRINCIPAL, capability: RECORD_FAILURE }
    )
}

pub(crate) struct CommerceInvoice {
    pub receivables: Arc<Receivables>,
}

pub(crate) struct CommerceInvoiceEnded {
    pub receivables: Arc<Receivables>,
}

impl Ending for CommerceInvoiceEnded {
    fn ended<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        _scope: &'a Scope,
        job: &'a Ended,
    ) -> EndingFuture<'a> {
        Box::pin(async move {
            let Some(company) = job.args["company_id"].as_i64() else {
                return Ok(());
            };
            let Some(source_id) = job.args["id"].as_i64() else {
                return Ok(());
            };
            let Some(kind) = source_kind(job.args["kind"].as_str().unwrap_or("")) else {
                return Ok(());
            };
            // TODO(copy): Commerce shows this code. actor_refused means the
            // invoice worker was not allowed; any other code means the draft
            // was not created.
            let reason = job
                .failure_code
                .clone()
                .filter(|code| !code.is_empty())
                .unwrap_or_else(|| "failed".to_owned());
            let subject = format!("source:{kind}:{source_id}");
            let key = format!(
                "company:{company}:source:{kind}:{source_id}:invoice_draft_failed:{}",
                job.job_id
            );
            self.receivables
                .events
                .record(
                    tx,
                    NewEvent {
                        name: INVOICE_DRAFT_FAILED,
                        subject: &subject,
                        key: &key,
                        payload: json!({
                            "company_id": company,
                            "source_kind": kind,
                            "source_id": source_id,
                            "reason": reason,
                        }),
                    },
                )
                .await?;
            Ok(())
        })
    }
}

impl Handler for CommerceInvoice {
    fn perform<'a>(
        &'a self,
        db: &'a mut Db,
        execution: &'a Execution,
        args: Value,
    ) -> HandlerFuture<'a> {
        Box::pin(async move {
            match self.run(db, execution, args).await {
                Ok(()) => Outcome::Completed,
                Err(R::Unauthorized) => Outcome::Cancel("actor_refused"),
                Err(R::CompanyArchived) => Outcome::Cancel("company_archived"),
                Err(R::CompanyNotFound) => Outcome::Cancel("company_not_found"),
                Err(R::Invalid(fields)) if fields.iter().any(|f| f.field == "deliveries") => {
                    Outcome::Cancel("partial_delivery")
                }
                Err(R::Ledger(bilibi_finance_ledger::LedgerError::BookNotOpen)) => {
                    Outcome::Cancel("book_missing")
                }
                Err(R::NotConfigured) => Outcome::Cancel("receivables_setup_missing"),
                Err(R::SeriesNotFound) => Outcome::Cancel("invoice_series_missing"),
                Err(R::CustomerNotFound) => Outcome::Cancel("customer_missing"),
                Err(R::TaxCodeNotFound) => Outcome::Cancel("tax_code_missing"),
                Err(R::Invalid(fields)) => {
                    Outcome::Cancel(match fields.first().map(|field| field.field.as_str()) {
                        Some("series_id") => "invoice_series_missing",
                        Some("customer_id" | "record_id" | "customer_record_id") => {
                            "customer_missing"
                        }
                        Some("account_id" | "income_account_id") => "receivables_setup_missing",
                        Some("tax_code" | "tax_code_id" | "tax_rate") => "tax_code_missing",
                        Some("exchange_rate" | "rate_type" | "currency_code") => "invoice_currency",
                        _ => "invoice_request_refused",
                    })
                }
                Err(R::InvalidOption) => Outcome::Cancel("invoice_request_refused"),
                Err(_) => Outcome::Retry("commerce_invoice_failed"),
            }
        })
    }
}

impl CommerceInvoice {
    async fn run(&self, db: &mut Db, execution: &Execution, args: Value) -> Result<()> {
        let scope = execution.scope().ok_or(R::Unauthorized)?;
        if scope.principal() != Some(PRINCIPAL) {
            return Err(R::Unauthorized);
        }
        let owner = &self.receivables;
        let company = args["company_id"].as_i64().ok_or(R::InvalidOption)?;
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = owner
            .write(
                &mut *client,
                scope,
                company,
                MANAGE_DOCUMENTS,
                "finance.receivables.create_draft",
            )
            .await?;
        execution.fence(tx.sql()).await?;
        let kind = source_kind(args["kind"].as_str().unwrap_or("")).ok_or(R::InvalidOption)?;
        let source = args["id"].as_i64().ok_or(R::InvalidOption)?;
        let document = if let Some(id) =
            crate::billing::existing(tx.sql(), scope.tenant(), company, kind, source).await?
        {
            crate::documents::read(tx.sql(), scope.tenant(), company, id).await?
        } else {
            let filled = json!({
                "kind": "invoice",
                "company_id": company,
                "source_kind": kind,
                "source_id": source,
                "customer_record_kind": args["customer_kind"],
                "customer_record_id": args["customer_id"],
                "currency_code": args["currency_code"],
                "lines": args["lines"],
            });
            owner
                .save_draft_on(&mut tx, scope, company, None, &filled)
                .await?
        };
        verify_invoice(
            tx.sql(),
            scope.tenant(),
            company,
            &args,
            &document,
            LineOrder::Positional,
        )
        .await?;
        owner
            .publish_source_invoice(&mut tx, company, kind, source, document.id)
            .await?;
        tx.commit().await.map_err(R::from)
    }
}

impl Receivables {
    pub(crate) async fn publish_invoice_draft(
        &self,
        tx: &mut MutationTransaction<'_>,
        company: i64,
        document: &Document,
    ) -> Result<()> {
        let (Some(kind), Some(source_id)) = (document.source_kind.as_deref(), document.source_id)
        else {
            return Ok(());
        };
        self.publish_source_invoice(tx, company, kind, source_id, document.id)
            .await
    }

    /// Announces `document_id` for a Commerce source. The source identity comes
    /// from the request when the invoice was recorded without `source_kind`,
    /// as a direct order invoice is. The document id is part of the key.
    /// Republishing this same draft repeats the key and the payload, so the
    /// event store keeps the one event. A discarded source drafted again is a
    /// new document and a new event.
    pub(crate) async fn publish_source_invoice(
        &self,
        tx: &mut MutationTransaction<'_>,
        company: i64,
        kind: &str,
        source_id: i64,
        document_id: i64,
    ) -> Result<()> {
        let subject = format!("source:{kind}:{source_id}");
        let key = format!(
            "company:{company}:source:{kind}:{source_id}:document:{document_id}:invoice_draft"
        );
        self.events
            .record(
                tx,
                NewEvent {
                    name: INVOICE_DRAFT_CREATED,
                    subject: &subject,
                    key: &key,
                    payload: json!({
                        "company_id": company,
                        "source_kind": kind,
                        "source_id": source_id,
                        "document_id": document_id,
                    }),
                },
            )
            .await?;
        Ok(())
    }
}

fn source_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "order" => Some("commerce/sales_order"),
        "quotation" => Some("commerce/quotation"),
        _ => None,
    }
}

fn strip_v2_fields(payload: &mut Value) {
    if let Some(obj) = payload.as_object_mut() {
        for key in ["prices_include_tax", "subtotal", "tax_total", "total"] {
            obj.remove(key);
        }
        if let Some(lines) = obj.get_mut("lines").and_then(Value::as_array_mut) {
            for line in lines {
                if let Some(line_obj) = line.as_object_mut() {
                    for key in ["price_includes_tax", "subtotal", "tax_total", "total"] {
                        line_obj.remove(key);
                    }
                }
            }
        }
    }
}

pub(super) async fn verify_invoice(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    args: &Value,
    document: &Document,
    order: LineOrder,
) -> Result<()> {
    let customer_kind = args["customer_kind"].as_str().ok_or(R::InvalidOption)?;
    let customer_id = args["customer_id"]
        .as_i64()
        .ok_or(R::InvalidOption)?
        .to_string();
    if document.kind != "invoice"
        || !matches!(document.status.as_str(), "draft" | "issued")
        || !args["currency_code"]
            .as_str()
            .is_some_and(|code| code.trim().eq_ignore_ascii_case(&document.currency_code))
        || client
            .query_opt(
                "SELECT 1 FROM finance_receivables_customers
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND record_kind=$4 AND record_id=$5",
                &[
                    &tenant,
                    &company,
                    &document.customer_id,
                    &customer_kind,
                    &customer_id,
                ],
            )
            .await?
            .is_none()
    {
        return Err(crate::invalid(
            "invoice",
            "Compare the invoice customer and currency with the sale.",
        ));
    }
    for (key, actual) in [
        ("subtotal", document.subtotal.amount()),
        ("tax_total", document.tax_total.amount()),
        ("total", document.total.amount()),
    ] {
        verify_amount(&args[key], actual, key)?;
    }
    verify_lines(&args["lines"], document, order)
}

fn source_decimal(value: &Value) -> Result<Option<Decimal>> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) if text.trim().is_empty() => Ok(None),
        Value::String(text) => bilibi_finance_ledger::Money::ungrouped(text.trim())
            .and_then(|plain| plain.parse().ok())
            .map(Some)
            .ok_or_else(|| crate::invalid("lines", "Check the amounts on the sale.")),
        Value::Number(number) => number
            .to_string()
            .parse()
            .map(Some)
            .map_err(|_| crate::invalid("lines", "Check the amounts on the sale.")),
        _ => Err(crate::invalid("lines", "Check the amounts on the sale.")),
    }
}

fn verify_amount(value: &Value, actual: Decimal, field: &str) -> Result<()> {
    if source_decimal(value)?.is_some_and(|expected| actual != expected) {
        return Err(crate::invalid(
            field,
            "The invoice amounts differ from the sale.",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum LineOrder {
    Positional,
    Unordered,
}

pub(super) fn verify_lines(source: &Value, document: &Document, order: LineOrder) -> Result<()> {
    let source = source.as_array().ok_or(R::InvalidOption)?;
    let mismatch = || {
        crate::invalid(
            "lines",
            "Compare the invoice lines and taxes with the sale.",
        )
    };
    if source.len() != document.lines.len() {
        return Err(mismatch());
    }
    let mut remaining: Vec<_> = document
        .lines
        .iter()
        .map(|line| {
            let tax = line.tax_code_id.and_then(|id| {
                document
                    .tax_lines
                    .iter()
                    .find(|row| row.tax_code_id == id && row.tariff_code == line.tariff_code)
            });
            (line, tax)
        })
        .collect();
    for index in 0..source.len() {
        let src = match order {
            LineOrder::Positional => &source[index],
            LineOrder::Unordered => &source[source.len() - 1 - index],
        };
        let description = src["description"].as_str().map(str::trim);
        let quantity = source_decimal(&src["quantity"])?;
        let price = source_decimal(&src["unit_price"])?;
        let code = src["tax_code"]
            .as_str()
            .map(str::trim)
            .filter(|code| !code.is_empty() && !code.eq_ignore_ascii_case("NONE"));
        let tax_rate = source_decimal(&src["tax_rate"])?;
        let inclusive = match src["price_includes_tax"] {
            Value::Bool(value) => value,
            Value::Null => false,
            Value::String(ref text) if text == "true" || text == "1" => true,
            Value::String(ref text) if text == "false" || text == "0" || text.trim().is_empty() => {
                false
            }
            _ => return Err(mismatch()),
        };
        let matches_line = |&(line, tax): &(&crate::DocumentLine, Option<&crate::TaxLine>)| {
            let code_matches = if let Some(id) = src["tax_code_id"].as_i64() {
                Some(id) == line.tax_code_id
                    && tax.is_some()
                    && code.is_none_or(|code| tax.is_some_and(|row| row.tax_code == code))
            } else {
                tax.map(|row| row.tax_code.as_str()) == code
                    && tax.is_some() == line.tax_code_id.is_some()
            };
            description == Some(line.description.as_str())
                && quantity == Some(line.quantity)
                && price == Some(line.unit_price)
                && inclusive == line.price_includes_tax
                && code_matches
                && tax_rate.is_none_or(|rate| rate == line.tax_rate.unwrap_or_default())
                && tax.is_none_or(|row| Some(row.tax_rate) == line.tax_rate)
                && src["tariff_code"]
                    .as_str()
                    .is_none_or(|code| code.trim() == line.tariff_code)
        };
        let matches_amounts = |line: &crate::DocumentLine| {
            verify_amount(&src["subtotal"], line.amount.amount(), "lines")?;
            verify_amount(&src["tax_total"], line.tax_amount.amount(), "lines")?;
            verify_amount(
                &src["total"],
                line.amount.amount() + line.tax_amount.amount(),
                "lines",
            )
        };
        match order {
            LineOrder::Positional => {
                let candidate = &remaining[index];
                if !matches_line(candidate) {
                    return Err(mismatch());
                }
                matches_amounts(candidate.0)?;
            }
            LineOrder::Unordered => {
                let subtotal = source_decimal(&src["subtotal"])?;
                let tax_total = source_decimal(&src["tax_total"])?;
                let total = source_decimal(&src["total"])?;
                let index = remaining
                    .iter()
                    .rposition(|candidate @ (line, _)| {
                        matches_line(candidate)
                            && subtotal.is_none_or(|n| n == line.amount.amount())
                            && tax_total.is_none_or(|n| n == line.tax_amount.amount())
                            && total.is_none_or(|n| {
                                n == line.amount.amount() + line.tax_amount.amount()
                            })
                    })
                    .ok_or_else(mismatch)?;
                remaining.swap_remove(index);
            }
        }
    }
    Ok(())
}

fn invoice_args(args: Value) -> bilibi_database::Result<Value> {
    if args.is_object()
        && args["company_id"].as_i64().is_some_and(|n| n > 0)
        && args["id"].as_i64().is_some_and(|n| n > 0)
        && matches!(args["kind"].as_str(), Some("quotation" | "order"))
    {
        Ok(args)
    } else {
        Err(Error::Invalid)
    }
}
