//! Daily each-tenant scheduled sweep posting staged inventory events.
use super::{posting, INVENTORY_PRINCIPAL};
use crate::{Ledger, LedgerError, MODULE, POST_ENTRIES};
use bilibi_database::{Db, Error};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_queue::{
    Execution, Handler, HandlerBinding, HandlerFuture, Outcome, Worker, CAPABILITY_POLICIES,
    HANDLERS, WORKERS,
};
use bilibi_schedule::{
    Definition, ExecutionPrincipal, Misfire, Overlap, Reach, Schedule, DEFINITIONS, EXECUTE,
    EXECUTION_PRINCIPALS,
};
use serde_json::{json, Value};
use std::sync::Arc;

const WORKER_ID: &str = "finance/ledger/inventory-posting";
const SCHEDULE_KEY: &str = "finance/ledger/inventory-posting";
pub(crate) const SWEEP_SERVICE: &str = "finance/ledger.inventory_posting_sweep";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

fn no_args(args: Value) -> bilibi_database::Result<Value> {
    if args.as_object().is_some_and(|o| o.is_empty()) {
        Ok(args)
    } else {
        Err(Error::Invalid)
    }
}

inventory::submit! {
    Contribution::new(
        WORKERS,
        WORKER_ID,
        provenance!(),
        &Worker {
            max_attempts: 5,
            validate: |args| bilibi_schedule::worker::validate(args, no_args),
        },
    )
}
inventory::submit! {
    Contribution::new(
        HANDLERS,
        WORKER_ID,
        provenance!(),
        &HandlerBinding {
            service: SWEEP_SERVICE,
            capability: EXECUTE,
        },
    )
}
inventory::submit! {
    Contribution::new(
        CAPABILITY_POLICIES,
        WORKER_ID,
        provenance!(),
        &bilibi_schedule::TENANT_POLICY,
    )
}
inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        SCHEDULE_KEY,
        provenance!(),
        &Definition {
            name: "Post inventory journals",
            expression: "0 2 * * *",
            timezone: "Etc/UTC",
            task_name: "Post staged inventory cost events to the general ledger",
            worker: WORKER_ID,
            args: || json!({}),
            overlap: Overlap::Forbid,
            misfire: Misfire::Coalesce,
            reach: Reach::EachTenant,
            owner_route: Some("/finance/ledger/inventory"),
        },
    )
}
inventory::submit! {
    Contribution::new(
        EXECUTION_PRINCIPALS,
        SCHEDULE_KEY,
        provenance!(),
        &ExecutionPrincipal {
            principal: INVENTORY_PRINCIPAL,
        },
    )
}

pub(crate) struct InventoryPostingSweep {
    pub ledger: Arc<Ledger>,
    pub schedule: Arc<Schedule>,
}

impl Handler for InventoryPostingSweep {
    fn perform<'a>(
        &'a self,
        db: &'a mut Db,
        execution: &'a Execution,
        args: Value,
    ) -> HandlerFuture<'a> {
        Box::pin(self.schedule.run(db, execution, args, async |db, _| {
            match self.run(db, execution).await {
                Ok(()) => Outcome::Completed,
                Err(LedgerError::Unauthorized) => Outcome::Cancel("owner_refused"),
                Err(_) => Outcome::Retry("inventory_posting_sweep_failed"),
            }
        }))
    }
}

impl InventoryPostingSweep {
    async fn run(&self, db: &mut Db, execution: &Execution) -> crate::Result<()> {
        let scope = execution.scope().ok_or(LedgerError::Unauthorized)?;
        let tenant = scope.tenant();
        let client = db.get_mut().await.map_err(Error::from)?;
        let company_ids: Vec<i64> = {
            let fence = execution
                .begin(&mut *client, "finance.ledger.inventory_posting_sweep")
                .await?;
            let rows = fence
                .sql()
                .query(
                    "SELECT DISTINCT s.company_id
                     FROM (
                       SELECT tenant_id, company_id
                       FROM finance_ledger_inventory_events
                       WHERE tenant_id = $1 AND status IN ('pending', 'held')
                       UNION
                       SELECT tenant_id, company_id
                       FROM finance_ledger_wip_relief_events
                       WHERE tenant_id = $1 AND status IN ('pending', 'held')
                     ) s
                     JOIN companies c
                       ON c.tenant_id = s.tenant_id
                      AND c.id = s.company_id
                      AND c.deleted_at IS NULL
                      AND c.status <> 'archived'
                     ORDER BY s.company_id",
                    &[&tenant],
                )
                .await
                .map_err(Error::from)?;
            fence.commit().await?;
            rows.into_iter().map(|r| r.get(0)).collect()
        };

        for company_id in company_ids {
            let mut tx = match self
                .ledger
                .write(
                    &mut *client,
                    scope,
                    company_id,
                    &[POST_ENTRIES],
                    "finance.ledger.inventory_daily_post",
                )
                .await
            {
                Ok(tx) => tx,
                Err(LedgerError::CompanyArchived | LedgerError::CompanyNotFound) => continue,
                Err(err) => return Err(err),
            };
            execution.fence(tx.sql()).await?;
            match posting::post_company_on(&mut tx, scope, company_id, None).await {
                Ok(_) => tx.commit().await?,
                Err(LedgerError::BookNotOpen) => {
                    tx.rollback().await?;
                }
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }
}
