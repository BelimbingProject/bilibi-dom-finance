//! A Commerce invoice request becomes a draft invoice, and Finance answers
//! with `invoice_draft_created` v1 (or `invoice_draft_failed` v1 on refusal).
//! No Commerce crate, descriptor edge or SQL.
use crate::{
    orders::PRINCIPAL, Document, ReceivableError as R, Receivables, Result, MANAGE_DOCUMENTS,
    MODULE,
};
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
        _tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            if !matches!(event.version, 1 | 2) || event.tenant != scope.tenant() {
                return Err(Error::Invalid);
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
                Err(R::Invalid(_) | R::InvalidOption) => Outcome::Cancel("invoice_request_refused"),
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
        let created = async {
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
            owner.create_requested_on(&mut tx, scope, &args).await?;
            tx.commit().await.map_err(R::from)
        }
        .await;
        match created {
            Ok(()) => Ok(()),
            Err(R::Invalid(fields))
                if fields
                    .iter()
                    .any(|f| f.field == "source_id" && f.message == "has already been taken") =>
            {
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
                let kind =
                    source_kind(args["kind"].as_str().unwrap_or("")).ok_or(R::InvalidOption)?;
                let source_id = args["id"].as_i64().ok_or(R::InvalidOption)?;
                let id = if kind == "commerce/sales_order" {
                    crate::orders::active_order_invoice_id(
                        tx.sql(),
                        scope.tenant(),
                        company,
                        source_id,
                    )
                    .await?
                } else {
                    tx.sql()
                        .query_opt(
                            "SELECT id FROM finance_receivables_documents WHERE tenant_id=$1 AND company_id=$2 AND source_kind=$3 AND source_id=$4 AND status <> 'discarded'",
                            &[&scope.tenant(), &company, &kind, &source_id],
                        )
                        .await
                        .map_err(Error::from)?
                        .map(|row| row.get(0))
                }
                .ok_or(R::InvalidOption)?;
                owner
                    .publish_source_invoice(&mut tx, company, kind, source_id, id)
                    .await?;
                tx.commit().await.map_err(R::from)
            }
            Err(e) => Err(e),
        }
    }
}

impl Receivables {
    /// The `draft.create` commit for a Commerce invoice request: customer,
    /// draft, then `invoice_draft_created`. A taken source is the caller's
    /// signal to publish the draft that is already there.
    pub(crate) async fn create_requested_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        args: &Value,
    ) -> Result<()> {
        let company = args["company_id"].as_i64().ok_or(R::InvalidOption)?;
        let filled = json!({
            "kind": "invoice",
            "company_id": company,
            "source_kind": source_kind(args["kind"].as_str().unwrap_or("")).ok_or(R::InvalidOption)?,
            "source_id": args["id"],
            "customer_record_kind": args["customer_kind"],
            "customer_record_id": args["customer_id"],
            "currency_code": args["currency_code"],
            "lines": args["lines"],
        });
        let document = self
            .save_draft_on(tx, scope, company, None, &filled)
            .await?;
        verify_requested_totals(args, &document)?;
        self.publish_invoice_draft(tx, company, &document).await
    }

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

fn verify_requested_totals(args: &Value, document: &Document) -> Result<()> {
    let parse_dec = |v: &Value| -> Result<Option<rust_decimal::Decimal>> {
        match v.as_str() {
            Some(s) if !s.trim().is_empty() => s
                .parse::<rust_decimal::Decimal>()
                .map(Some)
                .map_err(|_| crate::invalid("total", "is invalid")),
            _ => Ok(None),
        }
    };
    for (key, actual) in [
        ("subtotal", document.subtotal.amount()),
        ("tax_total", document.tax_total.amount()),
        ("total", document.total.amount()),
    ] {
        if let Some(expected) = parse_dec(&args[key])? {
            if actual != expected {
                return Err(crate::invalid(
                    key,
                    "the source totals differ from the invoice totals; review currency precision and tax codes",
                ));
            }
        }
    }
    if let Some(req_lines) = args["lines"].as_array() {
        for (doc_line, req_line) in document.lines.iter().zip(req_lines) {
            if let Some(expected) = parse_dec(&req_line["subtotal"])? {
                if doc_line.amount.amount() != expected {
                    return Err(crate::invalid(
                        "lines",
                        "a source line subtotal differs from the invoice line amount",
                    ));
                }
            }
            if let Some(expected) = parse_dec(&req_line["tax_total"])? {
                if doc_line.tax_amount.amount() != expected {
                    return Err(crate::invalid(
                        "lines",
                        "a source line tax total differs from the invoice line tax amount",
                    ));
                }
            }
            if let Some(expected) = parse_dec(&req_line["total"])? {
                if doc_line.amount.amount() + doc_line.tax_amount.amount() != expected {
                    return Err(crate::invalid(
                        "lines",
                        "a source line total differs from the invoice line total",
                    ));
                }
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
