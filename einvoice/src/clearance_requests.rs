//! Reviewed authority requests. Queue owns delivery and retries. Finance keeps
//! the exact submission and reason, and exposes job facts only on its document.
use crate::agent_operations::{failure, fence, get, id, invalid, owner, string};
use crate::clearance::{job_args, Writer};
use crate::workers::{CANCEL_WORKER, REFRESH_WORKER};
use crate::{
    authorize, company_write, refusal, Change, Db, Einvoice, EinvoiceError as E, Error,
    MutationTransaction, Result, Scope, CANCEL, MODULE, SUBMIT, VIEW,
};
use bilibi_agent_api::{OperationClient, OperationFuture, WriteHandler};
use bilibi_finance_ledger::company_input;
use bilibi_queue::{Execution, Outcome, State};
use serde_json::{json, Value};

pub(crate) fn cancel_input() -> Value {
    let mut schema = get();
    schema["properties"]["reason"] = string(300);
    schema["required"] = json!(["document_id", "reason"]);
    schema
}

#[derive(Clone, Copy)]
pub(crate) enum Request {
    Refresh,
    Cancel,
}

impl Request {
    fn key(self) -> &'static str {
        match self {
            Self::Refresh => "finance.einvoice.document.refresh",
            Self::Cancel => "finance.einvoice.document.cancel",
        }
    }

    fn capability(self) -> &'static str {
        match self {
            Self::Refresh => SUBMIT,
            Self::Cancel => CANCEL,
        }
    }

    fn reason(self, input: &Value) -> Option<&str> {
        match self {
            Self::Refresh => None,
            Self::Cancel => Some(input["reason"].as_str().unwrap_or_default()),
        }
    }

    async fn review(
        self,
        service: &Einvoice,
        client: &dyn OperationClient,
        scope: &Scope,
        input: &Value,
    ) -> Result<(Value, i32)> {
        let company = id(input, "company_id")?;
        let document = id(input, "document_id")?;
        let target = service
            .operation_company(client, scope, company, self.capability())
            .await?;
        if target.archived {
            return Err(E::CompanyArchived);
        }
        let reason = self.reason(input);
        let sql = client.sql_client().await?;
        let recorded = Einvoice::check_request(sql, scope, company, document, reason)
            .await
            .map_err(|e| match e {
                E::InvalidReason => invalid("reason", "Give a reason of 1 to 300 characters."),
                E::NotSubmitted => invalid("document_id", "Submit the document first."),
                E::NotCancellable => invalid(
                    "document_id",
                    "Choose a valid e-invoice or one with a rejection request.",
                ),
                E::ActiveReferencingDocuments => invalid(
                    "document_id",
                    "Cancel the note that refers to this e-invoice first.",
                ),
                E::CancellationPeriodOver => invalid(
                    "document_id",
                    "The cancellation deadline passed. Issue a correction note instead.",
                ),
                other => other,
            })?;
        service
            .require_credentials(sql, scope, company, &recorded.document.environment)
            .await
            .map_err(|e| match e {
                E::MissingCredentials => invalid(
                    "base",
                    "Set the client ID and secret in e-invoice settings first.",
                ),
                other => other,
            })?;
        let sequence = recorded.submission_sequence().ok_or(E::NotSubmitted)?;
        let tenant = scope.tenant();
        if let Some(row) = sql
            .query_opt(
                "SELECT job_id FROM finance_einvoice_clearance_requests \
             WHERE tenant_id=$1 AND company_id=$2 AND document_id=$3 AND (reason IS NULL)=$4 \
             ORDER BY job_id DESC LIMIT 1",
                &[&tenant, &company, &document, &reason.is_none()],
            )
            .await
            .map_err(Error::from)?
        {
            let job: i64 = row.get(0);
            if bilibi_queue::states(sql, tenant, &[job])
                .await?
                .iter()
                .any(|j| !j.state.terminal())
            {
                return Err(invalid(
                    "document_id",
                    format!("Check pending request {job} on this e-invoice."),
                ));
            }
        }
        let d = &recorded.document;
        let summary = match self {
            Self::Refresh => "Check this e-invoice with the tax authority.",
            Self::Cancel => "Ask the tax authority to cancel this e-invoice.",
        };
        Ok((
            json!({
                "company_id":company,"company":target.name,"summary":summary,"authority":recorded.authority,
                "changes":{"document_id":document,"code_number":d.code_number,"environment":d.environment,
                    "document_uuid":recorded.document_uuid(),"submission_sequence":sequence,"status":recorded.status(),
                    "payable_amount":d.payable_amount,"currency_code":d.currency_code,
                    "cancellable_until":recorded.cancellable_until(&Einvoice::authority()),"reason":reason}
            }),
            sequence,
        ))
    }
}

impl WriteHandler for Request {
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
            let input = &company_input::resolved(scope, input)?;
            let (review, _) = self
                .review(owner()?, client, scope, input)
                .await
                .map_err(failure)?;
            fence(client, self.key(), input, &review, false).await?;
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
            let input = &company_input::resolved(scope, input)?;
            let company = id(input, "company_id").map_err(failure)?;
            let document = id(input, "document_id").map_err(failure)?;
            authorize(tx.sql(), scope, company, self.capability())
                .await
                .map_err(failure)?;
            bilibi_company::require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(company_write)
                .map_err(failure)?;
            let (review, sequence) = self
                .review(owner()?, tx.sql(), scope, input)
                .await
                .map_err(failure)?;
            fence(tx.sql(), self.key(), input, &review, true).await?;
            let worker = match self {
                Self::Refresh => REFRESH_WORKER,
                Self::Cancel => CANCEL_WORKER,
            };
            let job = owner()?
                .queue
                .enqueue_for(tx, scope, worker, job_args(company, document))
                .await
                .map_err(refusal)
                .map_err(failure)?
                .id();
            let reason = self.reason(input).map(str::to_owned);
            let tenant = scope.tenant();
            tx.mutate(move |sql| {
                Box::pin(async move {
                    sql.execute(
                        "INSERT INTO finance_einvoice_clearance_requests \
                     (tenant_id, company_id, document_id, job_id, submission_sequence, reason) \
                     VALUES ($1,$2,$3,$4,$5,$6)",
                        &[&tenant, &company, &document, &job, &sequence, &reason],
                    )
                    .await?;
                    let change = Change {
                        kind: "finance.einvoice.clearance_request".into(),
                        id: job,
                        old: Value::Null,
                        new: json!({"company_id":company,"document_id":document,
                        "submission_sequence":sequence,"reason":reason}),
                    };
                    Ok(((), vec![change]))
                })
            })
            .await?;
            let can_read = match authorize(tx.sql(), scope, company, VIEW).await {
                Ok(()) => true,
                Err(E::Unauthorized) => false,
                Err(error) => return Err(failure(error)),
            };
            Ok(json!({"record":{"company_id":company,"document_id":document,"job_id":job,"state":"queued"},
                "path":can_read.then(|| format!("/finance/einvoice/documents/{document}"))}).into())
        })
    }
}

impl Request {
    async fn perform(
        self,
        service: &Einvoice,
        db: &mut Db,
        scope: &Scope,
        execution: &Execution,
        company: i64,
        document: i64,
    ) -> Result<()> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company, self.capability()).await?;
        let row = client
            .query_opt(
                "SELECT submission_sequence, reason FROM finance_einvoice_clearance_requests \
                 WHERE tenant_id=$1 AND company_id=$2 AND document_id=$3 AND job_id=$4",
                &[&scope.tenant(), &company, &document, &execution.job_id],
            )
            .await
            .map_err(Error::from)?
            .ok_or(E::DocumentNotFound)?;
        let reason: Option<String> = row.get(1);
        if reason.is_some() != matches!(self, Self::Cancel) {
            return Err(E::InvalidReason);
        }
        service
            .clear_document(
                db,
                scope,
                company,
                document,
                (reason.as_deref(), Some(row.get(0))),
                Writer::Job(execution),
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn run(
        self,
        service: &Einvoice,
        db: &mut Db,
        scope: &Scope,
        execution: &Execution,
        company: i64,
        document: i64,
    ) -> Outcome {
        match self
            .perform(service, db, scope, execution, company, document)
            .await
        {
            Ok(()) => Outcome::Completed,
            Err(E::RateLimited | E::Authority("rate_limited")) => Outcome::Retry("rate_limited"),
            Err(
                E::AuthorityUnavailable
                | E::Authority("authority_unavailable" | "not_yet_available"),
            ) => Outcome::Retry("authority_unavailable"),
            Err(E::Failed(_)) => Outcome::Retry("database_unavailable"),
            Err(E::Unauthorized) => Outcome::Cancel("unauthorized"),
            Err(E::CompanyArchived) => Outcome::Cancel("company_archived"),
            Err(E::CancellationPeriodOver) => Outcome::Cancel("deadline_passed"),
            Err(E::ActiveReferencingDocuments) => Outcome::Cancel("active_notes"),
            Err(E::CancellationRefused { .. }) => Outcome::Cancel("cancellation_refused"),
            Err(E::Authority(_)) => Outcome::Cancel("status_unreadable"),
            Err(_) => Outcome::Cancel("document_changed"),
        }
    }
}

/// The caller has proved VIEW on the company. Bind the job to this document before reading Queue.
pub(crate) async fn request_status(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    document: i64,
    job: i64,
) -> Result<Value> {
    let sql = client.sql_client().await?;
    let row = sql
        .query_opt(
            "SELECT reason IS NOT NULL FROM finance_einvoice_clearance_requests \
         WHERE tenant_id=$1 AND company_id=$2 AND document_id=$3 AND job_id=$4",
            &[&tenant, &company, &document, &job],
        )
        .await
        .map_err(Error::from)?
        .ok_or(E::DocumentNotFound)?;
    let action = if row.get::<_, bool>(0) {
        "cancel"
    } else {
        "refresh"
    };
    let status = bilibi_queue::states(sql, tenant, &[job]).await?.pop();
    let state = match status.as_ref().map(|s| s.state) {
        None => "history_expired",
        Some(State::Completed) => "completed",
        Some(State::Discarded | State::Cancelled) => "failed",
        Some(State::Retryable) => "retrying",
        Some(State::Executing) => "running",
        Some(State::Held) => "held",
        Some(State::Available | State::Scheduled) => "queued",
    };
    Ok(json!({"job_id":job,"action":action,"state":state,
        "failure_code":status.and_then(|s|s.failure_code)}))
}
