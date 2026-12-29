//! Exercise the registered writes on the plan's transaction and the real queue.
use super::{jobs_settle, Db, Error, MutationBoundary, Outcome, Scope, Services, StandIn, COMPANY};
use bilibi_agent_api::{Handler, Registry};
use serde_json::json;

const CANCEL: &str = "finance.einvoice.document.cancel";
const REFRESH: &str = "finance.einvoice.document.refresh";
const GET: &str = "finance.einvoice.document.get";

pub(super) async fn run(
    db: &mut Db,
    services: &Services,
    manager: &Scope,
    viewer: &Scope,
    standin: &StandIn,
    document: i64,
    late: i64,
) -> Outcome<()> {
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    let mut input = json!({"company_id": COMPANY, "document_id":document, "reason":"Wrong buyer"});
    let Handler::SafeWrite(cancel) = registry.operations[CANCEL].definition.handler else {
        return Err(Error::Internal.into());
    };
    standin.drain();
    {
        let client = db.get_mut().await?;
        assert!(cancel.preview(&**client, viewer, &input).await.is_err());
        let mut invalid = input.clone();
        invalid["reason"] = json!("  ");
        assert!(cancel.preview(&**client, manager, &invalid).await.is_err());
        let mut tx = boundary
            .begin(client, manager.mutation_context(CANCEL))
            .await?;
        cancel.preview(tx.sql(), manager, &input).await?;
        cancel.commit(&mut tx, manager, &input).await?;
        assert!(cancel.preview(tx.sql(), manager, &input).await.is_err());
        tx.rollback().await?;
    }
    assert!(standin.drain().is_empty());

    // The preflight read of the second document reveals an earlier validation.
    standin.set("NE3-LATE-1", |held| {
        held.received = "2020-01-01T00:00:00Z".into()
    });
    standin.set("NE3-REQUEST-1", |held| held.rejection_requested = true);
    for (key, target, expected, state) in [
        (REFRESH, document, "rejected", "completed"),
        (CANCEL, document, "cancelled", "completed"),
        (CANCEL, late, "valid", "failed"),
    ] {
        input = json!({"company_id":COMPANY, "document_id":target});
        if key == CANCEL {
            input["reason"] = json!("Wrong buyer");
        }
        let Handler::SafeWrite(write) = registry.operations[key].definition.handler else {
            return Err(Error::Internal.into());
        };
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(client, manager.mutation_context(key))
            .await?;
        let review = write
            .preview(tx.sql(), manager, &input)
            .await?
            .envelope(key);
        let changes = &review["result"]["changes"];
        assert_eq!(changes["document_id"], target);
        assert!(changes["document_uuid"].is_string());
        if key == CANCEL {
            assert_eq!(changes["reason"], "Wrong buyer");
            assert!(changes["cancellable_until"].is_string());
        }
        let queued = write.commit(&mut tx, manager, &input).await?.envelope(key);
        assert!(standin.drain().is_empty());
        let job = &queued["result"]["record"]["job_id"];
        assert!(job.is_i64());
        tx.commit().await?;
        jobs_settle(&**db.get().await?).await?;
        let result = registry
            .read(
                db,
                manager,
                GET,
                &json!({
                    "company_id":COMPANY,"document_id":target,"job_id":job
                }),
            )
            .await?;
        let result = &result["result"];
        assert_eq!(result["status"], expected);
        assert_eq!(result["request"]["state"], state);
        if target == late {
            assert_eq!(result["request"]["failure_code"], "deadline_passed");
        }
        let calls = standin.drain();
        let sent: Vec<_> = calls
            .iter()
            .filter(|call| call.starts_with("cancel "))
            .collect();
        if expected == "cancelled" {
            assert_eq!(sent.len(), 1);
            assert!(sent[0].contains("Wrong buyer"));
        } else {
            assert!(sent.is_empty());
        }
        println!("{key} job {job}: {state}, document {expected}");
    }
    Ok(())
}
