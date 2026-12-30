//! An imported SST or payroll status is what the old system reports, never
//! proof. It is verified only when an accountant (`finance.reports.sign-off`)
//! records that they checked the authority's acknowledgement attached to the
//! schedule, and someone who did not retain the schedule does it wherever the
//! company requires a second person. A reviewed write like the import.
use super::{authorise, capability, company, corrections, fence, kind};
use crate::{MODULE, SIGN_OFF, VIEW};
use bilibi_agent_api::{OperationClient, OperationFuture, WriteHandler};
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_finance_attachments::AttachmentError;
use bilibi_finance_ledger::{Approval, LedgerError, Preparer};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const ACKNOWLEDGE: &str = "finance.reports.source_period.acknowledge";

/// The review, and the approval the commit records against duty separation.
async fn review(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> bilibi_agent_api::Result<(Value, Approval)> {
    let owner = crate::agent_operations::OWNER
        .get()
        .ok_or(Error::Internal)?;
    let company = company(scope, input)?;
    let kind = kind(input)?;
    if kind != "sst" && kind != "payroll" {
        return Err(bilibi_agent_api::invalid(
            "kind",
            "Only an SST return or a payroll remittance has an acknowledgement to check.",
        ));
    }
    authorise(client, scope, company, SIGN_OFF).await?;
    authorise(client, scope, company, capability(kind, false)).await?;
    authorise(client, scope, company, VIEW).await?;
    let status: String = client
        .query_opt(
            "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE NOWAIT",
            &[&scope.tenant(), &company],
        )
        .await?
        .ok_or(Error::NotFound)?
        .get(0);
    if status == "archived" {
        return Err(bilibi_agent_api::invalid(
            "company_id",
            "This company is archived and read-only.",
        ));
    }
    let schedule =
        corrections::target(client, scope, company, kind, "id", input["id"].as_i64()).await?;
    let id = schedule["id"].as_i64().ok_or(Error::Internal)?;
    if client
        .query_opt(
            "SELECT id FROM finance_reports_source_period_acknowledgements WHERE tenant_id=$1 AND company_id=$2 AND schedule_id=$3",
            &[&scope.tenant(), &company, &id],
        )
        .await?
        .is_some()
    {
        return Err(bilibi_agent_api::invalid(
            "id",
            "This schedule's acknowledgement has already been checked.",
        ));
    }
    let attached = owner
        .sources
        .attachments
        .list_attachments_on(
            client.sql_client().await?,
            scope,
            company,
            &format!("finance/reports/source_{kind}"),
            id,
        )
        .await
        .map_err(|error| match error {
            AttachmentError::Unauthorized => bilibi_agent_api::invalid(
                "id",
                "You need access to source documents to check this.",
            ),
            _ => Error::Internal.into(),
        })?;
    if attached.is_empty() {
        return Err(bilibi_agent_api::invalid(
            "id",
            "Attach the authority's acknowledgement to this schedule first.",
        ));
    }
    let note = input["note"].as_str().unwrap_or("").trim();
    if note.is_empty() || note.chars().count() > 500 || note.contains('\0') {
        return Err(bilibi_agent_api::invalid(
            "note",
            "Say what you checked, in up to 500 characters.",
        ));
    }
    let retained = client
        .query_opt(
            "SELECT recorded_by_user_id,recorded_by_impersonator_id FROM finance_reports_source_periods WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&scope.tenant(), &company, &id],
        )
        .await?
        .ok_or(Error::NotFound)?;
    let approval = Approval {
        source: MODULE.into(),
        action: "source_acknowledgement".into(),
        subject_type: "source_period".into(),
        subject_id: id,
        subject: format!(
            "Acknowledgement check of {}",
            schedule["source_reference"].as_str().unwrap_or("")
        ),
        prepared_by: vec![Preparer {
            user_id: retained.get(0),
            impersonator_id: retained.get(1),
        }],
        override_reason: None,
    };
    owner
        .ledger
        .preview_approval_on(client, scope, company, &approval)
        .await
        .map_err(refusal)?;
    Ok((
        json!({"company_id":company,"kind":kind,"schedule":schedule,"note":note,"documents":attached.iter().map(|a| a.file_name.clone()).collect::<Vec<_>>(),"notice":"The reported status will read as verified. This cannot be undone."}),
        approval,
    ))
}

fn refusal(error: LedgerError) -> bilibi_agent_api::Error {
    match error {
        LedgerError::SamePerson => bilibi_agent_api::invalid(
            "base",
            "You retained this schedule, so someone else must check its acknowledgement.",
        ),
        other => bilibi_agent_api::invalid("base", other.to_string()),
    }
}

pub(super) struct Acknowledge;
impl WriteHandler for Acknowledge {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let (result, _) = review(client, scope, input).await?;
            fence(client, &result, false).await?;
            Ok(json!({"changes":result}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let (result, approval) = review(tx.sql(), scope, input).await?;
            fence(tx.sql(), &result, true).await?;
            let owner = crate::agent_operations::OWNER
                .get()
                .ok_or(Error::Internal)?;
            let company = result["company_id"].as_i64().ok_or(Error::Internal)?;
            owner
                .ledger
                .check_approval(tx, scope, company, &approval)
                .await
                .map_err(refusal)?;
            let tenant = scope.tenant();
            let user = scope.user();
            let impersonator = scope.impersonator().map(|i| i.user());
            let schedule = approval.subject_id;
            let note = result["note"].as_str().ok_or(Error::Internal)?.to_owned();
            let id = tx
                .mutate(move |sql| {
                    Box::pin(async move {
                        let id: i64 = sql
                            .query_one(
                                "INSERT INTO finance_reports_source_period_acknowledgements(tenant_id,company_id,schedule_id,note,checked_by_user_id,checked_by_impersonator_id) VALUES($1,$2,$3,$4,$5,$6) RETURNING id",
                                &[&tenant, &company, &schedule, &note, &user, &impersonator],
                            )
                            .await?
                            .get(0);
                        let change = Change {
                            kind: "finance.reports.source_period_acknowledgement".into(),
                            id,
                            old: Value::Null,
                            new: json!({"schedule_id":schedule,"note":note}),
                        };
                        Ok((id, vec![change]))
                    })
                })
                .await?;
            Ok(json!({"id":id,"record":result}).into())
        })
    }
}

pub(super) fn schema() -> Value {
    let mut s = json!({"type":"object","required":["company_id","kind","id","note"],"properties":{"company_id":{"type":"integer","minimum":1},"kind":{"type":"string","enum":["sst","payroll"]},"id":{"type":"integer","minimum":1},"note":{"type":"string","maxLength":500}}});
    bilibi_finance_ledger::company_input::optional(&mut s);
    s
}

/// The acknowledgements dataset: one row per checked schedule, ID ordered,
/// with a frozen field list. `checked_by_user_id` is a reviewer, not a
/// preparer, so a conversion report may be signed by whoever checked.
pub(super) async fn evidence_page(
    client: &(impl tokio_postgres::GenericClient + Sync),
    tenant: i64,
    company: i64,
    limit: Option<i64>,
    after: Option<i64>,
) -> crate::Result<crate::EvidencePage> {
    let limit = limit.unwrap_or(500);
    let after = after.unwrap_or(0);
    if !(1..=500).contains(&limit) || after < 0 {
        return Err(crate::ReportsError::InvalidOption);
    }
    let row = client.query_one("SELECT COALESCE(json_agg(t ORDER BY t.id),'[]'::json) FROM (SELECT id,tenant_id,company_id,schedule_id,note,checked_by_user_id,checked_by_impersonator_id,to_char(checked_at,'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS checked_at FROM finance_reports_source_period_acknowledgements WHERE tenant_id=$1 AND company_id=$2 AND id>$3 ORDER BY id LIMIT $4) t", &[&tenant, &company, &after, &limit]).await.map_err(Error::from)?;
    let rows = row
        .get::<_, Value>(0)
        .as_array()
        .cloned()
        .ok_or(Error::Internal)?;
    let next = (rows.len() as i64 == limit)
        .then(|| rows.last().and_then(|r| r["id"].as_i64()))
        .flatten();
    Ok(crate::EvidencePage {
        fields: vec![
            "id",
            "tenant_id",
            "company_id",
            "schedule_id",
            "note",
            "checked_by_user_id",
            "checked_by_impersonator_id",
            "checked_at",
        ],
        rows,
        next,
    })
}
