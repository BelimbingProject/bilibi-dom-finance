//! Commerce `sales.invoice_requested` v1 becomes a draft invoice, and Finance
//! answers with `invoice_draft_created` v1. No Commerce crate, descriptor edge
//! or SQL: the subscriber is skipped when that publisher is not mounted.
use crate::{
    documents, orders::PRINCIPAL, Document, ReceivableError as R, Receivables, Result,
    MANAGE_DOCUMENTS, MODULE,
};
use bilibi_database::{Db, Error, MutationTransaction};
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

pub(crate) const INVOICE_DRAFT_CREATED: &str = "finance/receivables.invoice_draft_created";
pub(crate) const INVOICE_DRAFT_FAILED: &str = "finance/receivables.invoice_draft_failed";
/// Records a failed Commerce invoice job after the worker principal was refused.
/// Standing, so a revocation of the worker cannot hide the failure.
pub(crate) const FAILURE_PRINCIPAL: &str = "finance-receivables-invoice-failures";
pub(crate) const RECORD_FAILURE: &str = "finance.receivables.invoice.record-failure";
const REQUESTED: &str = "commerce/sales.invoice_requested";
const SUBSCRIBER: &str = "finance/receivables.invoice_requested";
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
        &Subscriber { events: &[On { event: REQUESTED, versions: &[1] }], handler: &Requested }
    )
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
inventory::submit! {
    Contribution::new(
        bilibi_authz::STANDING_GRANTS,
        FAILURE_PRINCIPAL,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &bilibi_authz::StandingGrant { principal: FAILURE_PRINCIPAL, capabilities: &[RECORD_FAILURE] }
    )
}

struct Requested;

impl Subscribe for Requested {
    fn handle<'a>(
        &'a self,
        _tx: &'a Transaction<'_>,
        scope: &'a bilibi_authz::SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            if event.version != 1 || event.tenant != scope.tenant() {
                return Ok(Vec::new());
            }
            // A payload the worker will refuse is still accepted here. Returning
            // an error would retry this delivery forever and hold later events
            // for the same subject. The worker cancels, and its ending records
            // invoice_draft_failed.
            Ok(Vec::new())
        })
    }

    fn handoff(&self, event: &Event, _changes: &[bilibi_database::Change]) -> Option<Handoff> {
        if event.version != 1 {
            return None;
        }
        Some(Handoff {
            worker: WORKER,
            principal: PRINCIPAL,
            args: event.payload.clone(),
        })
    }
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
            Err(R::CompanyArchived | R::CompanyNotFound) => Ok(()),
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
                let document = documents::read(tx.sql(), scope.tenant(), company, id).await?;
                owner
                    .publish_invoice_draft(&mut tx, company, &document)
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
        let mut filled = json!({
            "kind": "invoice",
            "company_id": company,
            "source_kind": source_kind(args["kind"].as_str().unwrap_or("")).ok_or(R::InvalidOption)?,
            "source_id": args["id"],
            "customer_record_kind": args["customer_kind"],
            "customer_record_id": args["customer_id"],
            "currency_code": args["currency_code"],
            "lines": args["lines"],
        });
        if filled.get("customer_id").and_then(Value::as_i64).is_none() {
            if let (Some(kind), Some(record_id)) = (
                filled.get("customer_record_kind").and_then(Value::as_str),
                filled.get("customer_record_id").and_then(Value::as_i64),
            ) {
                let existing = tx
                    .sql()
                    .query_opt(
                        "SELECT id FROM finance_receivables_customers WHERE tenant_id=$1 AND company_id=$2 AND record_kind=$3 AND record_id=$4",
                        &[&scope.tenant(), &company, &kind, &record_id.to_string()],
                    )
                    .await
                    .map_err(Error::from)?;
                let customer_id = if let Some(row) = existing {
                    row.get(0)
                } else {
                    self.save_customer_on(
                        tx,
                        scope,
                        company,
                        None,
                        &json!({"record_kind": kind, "record_id": record_id}),
                    )
                    .await?
                    .id
                };
                filled["customer_id"] = json!(customer_id);
            }
        }
        let document = self
            .save_draft_on(tx, scope, company, None, &filled)
            .await?;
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
        let subject = format!("source:{kind}:{source_id}");
        let key = format!("company:{company}:source:{kind}:{source_id}:invoice_draft");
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
                        "document_id": document.id,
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

fn invoice_args(args: Value) -> bilibi_database::Result<Value> {
    let kind = args["kind"].as_str();
    let lines = args["lines"].as_array();
    if args["company_id"].as_i64().is_some_and(|n| n > 0)
        && args["id"].as_i64().is_some_and(|n| n > 0)
        && matches!(kind, Some("quotation" | "order"))
        && matches!(args["customer_kind"].as_str(), Some("company" | "person"))
        && args["customer_id"].as_i64().is_some_and(|n| n > 0)
        && args["currency_code"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
        && lines.is_some_and(|rows| !rows.is_empty())
    {
        Ok(args)
    } else {
        Err(Error::Invalid)
    }
}
