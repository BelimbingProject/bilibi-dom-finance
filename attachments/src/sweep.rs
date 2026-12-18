//! Hourly scheduled sweep of expired unbound staged attachment artifacts.
use crate::{owner::ArtifactOwner, MODULE};
use bilibi_artifacts::Artifacts;
use bilibi_database::{Db, Error};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_queue::{Execution, Handler, HandlerFuture, Outcome};
use bilibi_schedule::{Definition, Misfire, Overlap, Reach, Schedule};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) const SERVICE: &str = "finance/attachments.staged-sweep";
const WORKER: &str = "finance/attachments-staged-sweep";

fn no_arguments(args: Value) -> bilibi_database::Result<Value> {
    match args.as_object() {
        Some(object) if object.is_empty() => Ok(args),
        _ => Err(Error::Invalid),
    }
}

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

inventory::submit! { Contribution::new(bilibi_queue::WORKERS, WORKER, provenance!(), &bilibi_queue::Worker {
    max_attempts: 3,
    validate: |args| bilibi_schedule::worker::validate(args, no_arguments),
}) }
inventory::submit! { Contribution::new(bilibi_queue::HANDLERS, WORKER, provenance!(), &bilibi_queue::HandlerBinding {
    service: SERVICE,
    capability: bilibi_schedule::EXECUTE,
}) }
inventory::submit! { Contribution::new(bilibi_schedule::DEFINITIONS, WORKER, provenance!(), &Definition {
    name: "Purge expired staged finance attachments",
    expression: "23 * * * *",
    timezone: "Etc/UTC",
    task_name: "Finance Attachments staged upload sweep",
    worker: WORKER,
    args: || json!({}),
    overlap: Overlap::Forbid,
    misfire: Misfire::Coalesce,
    reach: Reach::Installation,
    owner_route: None,
}) }

pub(crate) struct StagedSweep {
    pub(crate) schedule: Arc<Schedule>,
    pub(crate) artifacts: Arc<Artifacts>,
}

impl Handler for StagedSweep {
    fn perform<'a>(
        &'a self,
        db: &'a mut Db,
        execution: &'a Execution,
        args: Value,
    ) -> HandlerFuture<'a> {
        Box::pin(self.schedule.run(db, execution, args, async |db, _| {
            match self
                .artifacts
                .sweep_expired(db, &ArtifactOwner::user())
                .await
            {
                Ok(report) => {
                    for (_, error) in report.failed {
                        bilibi_module_registry::server_log!(
                            Warning,
                            "warning: expired staged finance attachment purge: {}",
                            error.code()
                        );
                    }
                    Outcome::Completed
                }
                Err(error) => {
                    bilibi_module_registry::server_log!(
                        Warning,
                        "warning: staged finance attachment sweep: {}",
                        error.code()
                    );
                    Outcome::Retry("files_unavailable")
                }
            }
        }))
    }
}
