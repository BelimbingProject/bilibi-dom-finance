//! Durable Commerce handoff. The subscriber only copies facts. The fenced
//! worker takes the same company lock as manual invoices and settlements.
mod attention;
mod settlement;
pub(super) use attention::CounterTodos;
pub(super) use settlement::verify_credit;

use crate::{
    orders::{InvoiceOrders, PRINCIPAL},
    store::{self, Table},
    ReceivableError as R, Receivables, Result, MANAGE_DOCUMENTS, MODULE,
};
use bilibi_agent_api::OperationClient;
use bilibi_authz::SystemScope;
use bilibi_database::{Change, Db, Error, MutationTransaction};
use bilibi_events::{Event, Handoff, On, Subscribe, Subscriber, SubscriberFuture, SUBSCRIBERS};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_queue::{Execution, Handler, HandlerBinding, HandlerFuture, Outcome, HANDLERS, WORKERS};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio_postgres::Transaction;

const POSTED: &str = "commerce/sales.counter_sale_posted";
const UNDONE: &str = "commerce/sales.counter_sale_undone";
const WORKER: &str = "finance/receivables-counter-sale";
pub(super) const JOB_SERVICE: &str = "finance/receivables.counter_sale";
const SALES: Table = Table {
    name: "finance_receivables_counter_sales",
    kind: "finance.receivables.counter_sale",
    columns: &[
        "order_id",
        "delivery_id",
        "posted",
        "sale_date",
        "undone",
        "undo_date",
        "invoice_id",
        "payment_ids",
        "credit_id",
        "waiting_reason",
        "attempted_at",
        "job_id",
    ],
    timestamps: false,
};

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}
inventory::submit! {Contribution::new(SUBSCRIBERS,"finance/receivables.counter_sales",provenance!(),&Subscriber{
    events:&[On{event:POSTED,versions:&[1]},On{event:UNDONE,versions:&[1]}],handler:&Sales
})}
inventory::submit! {Contribution::new(WORKERS,WORKER,provenance!(),&bilibi_queue::Worker{
    max_attempts:5,validate:|args| {positive(&args,"company_id")?;positive(&args,"id")?;Ok(args)}
})}
inventory::submit! {Contribution::new(HANDLERS,WORKER,provenance!(),&HandlerBinding{
    service:JOB_SERVICE,capability:MANAGE_DOCUMENTS
})}

fn positive(row: &Value, key: &str) -> bilibi_database::Result<i64> {
    row[key].as_i64().filter(|n| *n > 0).ok_or(Error::Invalid)
}

// Only the return named by Undo can settle the original posting. The
// delivery may have issued it before the counter worker saved invoice_id.
pub(super) async fn undo_return(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    order: i64,
    returned: i64,
    invoice: i64,
) -> Result<bool> {
    let Some(row) = client
        .query_opt(
            "SELECT (c.invoice_id IS NULL OR c.invoice_id=$5) AND EXISTS (
            SELECT 1 FROM finance_receivables_sale_invoices i
            WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.order_id=$3
              AND i.document_id=$5 AND i.matches_order AND (NOT i.partial OR EXISTS (
                SELECT 1 FROM finance_receivables_sales_deliveries d
                WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.order_id=$3
                  AND d.delivery_id=c.delivery_id AND d.document_id=$5)))
         FROM finance_receivables_counter_sales c
         WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.order_id=$3
           AND c.undone->'return_id'=to_jsonb($4::bigint)",
            &[&tenant, &company, &order, &returned, &invoice],
        )
        .await?
    else {
        return Ok(false);
    };
    if !row.get::<_, bool>(0) {
        return Err(crate::invalid(
            "credited_document_id",
            "Choose the invoice for this counter sale.",
        ));
    }
    Ok(true)
}

pub(super) async fn has_document_link(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    document: &crate::Document,
) -> Result<bool> {
    Ok(client
        .query_opt(
            "SELECT EXISTS (
                SELECT 1 FROM finance_receivables_counter_sales c
                JOIN finance_receivables_sale_invoices i USING (tenant_id, company_id, order_id)
                WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.posted IS NOT NULL
                  AND i.document_id=COALESCE($4::bigint,$3::bigint) AND i.matches_order AND (
                    NOT i.partial OR EXISTS (
                        SELECT 1 FROM finance_receivables_sales_deliveries d
                        WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.order_id=c.order_id
                          AND d.delivery_id=c.delivery_id AND d.document_id=i.document_id))
                  AND (c.invoice_id IS NULL OR c.invoice_id=i.document_id)
                  AND ($4 IS NULL OR EXISTS (
                    SELECT 1 FROM finance_receivables_sales_returns r
                    WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.order_id=c.order_id
                      AND r.document_id=$3 AND c.undone->'return_id'=to_jsonb(r.return_id)))
            )",
            &[
                &tenant,
                &company,
                &document.id,
                &document.credited_document_id,
            ],
        )
        .await?
        .ok_or(Error::Internal)?
        .get(0))
}

struct Sales;
impl Subscribe for Sales {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            let tenant = scope.tenant();
            if event.tenant != tenant || event.version != 1 {
                return Err(Error::Invalid);
            }
            let mut facts = event.payload.clone();
            facts
                .as_object_mut()
                .ok_or(Error::Invalid)?
                .remove("customer_code");
            let company = positive(&facts, "company_id")?;
            let order = positive(&facts, "order_id")?;
            let delivery = positive(&facts, "delivery_id")?;
            positive(&facts, "customer_id")?;
            if !facts["tenders"].is_array() {
                return Err(Error::Invalid);
            }
            let (key, date) = match event.name.as_str() {
                POSTED => ("posted", "sale_date"),
                UNDONE => {
                    positive(&facts, "return_id")?;
                    ("undone", "undo_date")
                }
                _ => return Err(Error::Invalid),
            };
            tx.query_opt(
                "SELECT id FROM companies WHERE tenant_id=$1 AND id=$2 FOR NO KEY UPDATE",
                &[&tenant, &company],
            )
            .await?
            .ok_or(Error::NotFound)?;
            let old = tx
                .query_opt(
                    "SELECT to_jsonb(c) FROM finance_receivables_counter_sales c
                WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3",
                    &[&tenant, &company, &order],
                )
                .await?
                .map(|r| r.get::<_, Value>(0));
            let mut row = old
                .clone()
                .unwrap_or_else(|| json!({"order_id":order,"delivery_id":delivery}));
            if row["delivery_id"] != delivery || (!row[key].is_null() && row[key] != facts) {
                return Err(Error::Conflict);
            }
            if !row[key].is_null() {
                return Ok(vec![]);
            }
            row[key] = facts;
            row[date] = json!(crate::orders::event_day(tx, tenant, company, event).await?);
            row["waiting_reason"] = json!("Check the counter sale and its delivery in Events.");
            row["attempted_at"] = Value::Null;
            let mut changes = Vec::new();
            store::save(tx, SALES, tenant, company, old, row, &mut changes).await?;
            Ok(changes)
        })
    }
    fn handoff(&self, _event: &Event, changes: &[Change]) -> Option<Handoff> {
        let change = changes.first()?;
        Some(Handoff {
            worker: WORKER,
            principal: PRINCIPAL,
            args: json!({"company_id":change.new["company_id"],"id":change.id}),
        })
    }
}

async fn save(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    company: i64,
    old: Value,
    new: Value,
) -> Result<()> {
    tx.mutate(move |sql| {
        Box::pin(async move {
            let mut changes = vec![];
            store::save(sql, SALES, tenant, company, Some(old), new, &mut changes).await?;
            Ok(((), changes))
        })
    })
    .await?;
    Ok(())
}

pub(super) struct Worker {
    pub receivables: Arc<Receivables>,
}
impl Handler for Worker {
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
                Err(_) => Outcome::Retry("counter_sale_failed"),
            }
        })
    }
}

impl Worker {
    async fn run(&self, db: &mut Db, execution: &Execution, args: Value) -> Result<()> {
        let scope = execution
            .scope()
            .filter(|s| s.principal() == Some(PRINCIPAL))
            .ok_or(R::Unauthorized)?;
        let tenant = scope.tenant();
        let company = positive(&args, "company_id")?;
        let id = positive(&args, "id")?;
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .receivables
            .write(
                &mut *client,
                scope,
                company,
                MANAGE_DOCUMENTS,
                "finance.receivables.settle_counter_sale",
            )
            .await?;
        execution.fence(tx.sql()).await?;
        let old = store::find(tx.sql(), SALES, tenant, company, Some(id))
            .await?
            .ok_or(Error::NotFound)?;
        if old["waiting_reason"] == "" {
            return Ok(());
        }
        let mut next = old.clone();
        match self
            .receivables
            .settle_counter(&mut tx, scope, company, &mut next)
            .await
        {
            Ok(()) => {
                next["waiting_reason"] = json!("");
                save(&mut tx, tenant, company, old, next).await?;
                tx.commit().await?;
                Ok(())
            }
            Err(error) => {
                // Nothing from a half-completed split or Undo can survive.
                drop(tx);
                let reason = attention::reason(&error);
                let mut tx = self
                    .receivables
                    .write(
                        &mut *client,
                        scope,
                        company,
                        MANAGE_DOCUMENTS,
                        "finance.receivables.counter_waiting",
                    )
                    .await?;
                execution.fence(tx.sql()).await?;
                let current = store::find(tx.sql(), SALES, tenant, company, Some(id)).await?;
                if current.as_ref() == Some(&old) && old["waiting_reason"] != reason {
                    let mut next = old.clone();
                    next["waiting_reason"] = json!(reason);
                    save(&mut tx, tenant, company, old, next).await?;
                    tx.commit().await?;
                }
                // Retry short races with the delivery and return subscribers.
                // Configuration and reconciliation wait for the normal sweep.
                if matches!(
                    error,
                    R::Failed(_) | R::Ledger(bilibi_finance_ledger::LedgerError::Failed(_))
                ) {
                    return Err(error);
                }
                Ok(())
            }
        }
    }
}

impl InvoiceOrders {
    pub(super) async fn sweep_counter(
        &self,
        db: &mut Db,
        execution: &Execution,
        scope: &Scope,
        capability: &str,
    ) -> Result<()> {
        let tenant = scope.tenant();
        let client = db.get_mut().await.map_err(Error::from)?;
        let fence = execution
            .begin(&mut *client, "finance.receivables.counter_sweep")
            .await?;
        let rows=fence.sql().query("SELECT s.id,s.company_id FROM finance_receivables_counter_sales s
            JOIN companies c ON c.tenant_id=s.tenant_id AND c.id=s.company_id
            WHERE s.tenant_id=$1 AND s.waiting_reason<>'' AND c.deleted_at IS NULL AND c.status<>'archived'
            ORDER BY s.attempted_at NULLS FIRST,s.id LIMIT 100",&[&tenant]).await.map_err(Error::from)?;
        fence.commit().await?;
        for row in rows {
            let id: i64 = row.get(0);
            let company: i64 = row.get(1);
            let mut tx = match self
                .receivables
                .write(
                    &mut *client,
                    scope,
                    company,
                    capability,
                    "finance.receivables.queue_counter_sale",
                )
                .await
            {
                Ok(tx) => tx,
                Err(R::CompanyArchived | R::CompanyNotFound | R::Unauthorized) => continue,
                Err(e) => return Err(e),
            };
            execution.fence(tx.sql()).await?;
            let old = store::find(tx.sql(), SALES, tenant, company, Some(id))
                .await?
                .ok_or(Error::NotFound)?;
            if old["waiting_reason"] == "" {
                continue;
            }
            if let Some(job) = old["job_id"].as_i64() {
                match bilibi_queue::lookup(tx.sql(), tenant, job).await {
                    Ok(state) if !state.state.terminal() => continue,
                    Ok(_) | Err(Error::NotFound) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            let system = SystemScope::rehydrate(tx.sql(), tenant, Some(PRINCIPAL)).await?;
            let job = self
                .queue
                .enqueue_system_within(
                    &mut tx,
                    &system,
                    WORKER,
                    json!({"company_id":company,"id":id}),
                )
                .await?;
            let mut after = old.clone();
            after["job_id"] = json!(job.id());
            after["attempted_at"] = tx
                .sql()
                .query_one("SELECT to_jsonb(clock_timestamp())", &[])
                .await
                .map_err(Error::from)?
                .get(0);
            save(&mut tx, tenant, company, old, after).await?;
            tx.commit().await?;
        }
        Ok(())
    }
}
