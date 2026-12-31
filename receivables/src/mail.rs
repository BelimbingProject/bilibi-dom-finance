//! Queued delivery of a reviewed invoice email.
use crate::{
    documents, invalid, store, ReceivableError, Receivables, Result, MANAGE_DOCUMENTS, MODULE,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::Db;
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_queue::{
    Ended, Ending, EndingBinding, EndingFuture, Execution, Handler, HandlerBinding, HandlerFuture,
    Outcome, Worker, ENDINGS, HANDLERS, WORKERS,
};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::sync::Arc;

pub(super) const WORKER: &str = "finance/receivables-send-invoice";
pub(crate) const PRINCIPAL: &str = "finance-receivables-send-invoice";
pub(crate) const MONITOR: &str = "finance-receivables-mail-monitor";
pub(crate) const MONITOR_CAPABILITY: &str = "finance.receivables.mail.record-failure";
pub(crate) const ENDING_SERVICE: &str = "finance/receivables.mail_ended";
pub(crate) const SERVICE: &str = "finance/receivables.send_invoice";
pub(super) const MAIL: store::Table = store::Table {
    name: "finance_receivables_mail",
    kind: "finance.receivables.mail",
    columns: &[
        "document_id",
        "customer_id",
        "statement",
        "recipient",
        "subject",
        "body",
        "status",
        "failure_reason",
    ],
    timestamps: true,
};
const NOT_CONFIGURED_REASON: &str = "Email is not configured for this server.";
const PREPARE_FAILED_REASON: &str = "The email could not be prepared. Check the message and size.";
const INVALID_RECIPIENT_REASON: &str = "Recipient email address is not valid.";
const UNKNOWN_OUTCOME_REASON: &str =
    "Delivery could not be confirmed. Check with the recipient before sending again.";

fn ending_reason(code: Option<&str>) -> &'static str {
    match code {
        Some("actor_refused") => "Email sending is not enabled for this workspace.",
        Some("worker_args_refused") => "The email request could not be processed.",
        _ => "The email could not be sent after several attempts.",
    }
}

fn is_stranded_sending(row: &Value) -> bool {
    row["status"] == "sending" && row["failure_reason"].as_str().is_none_or(str::is_empty)
}
fn args(value: Value) -> bilibi_database::Result<Value> {
    if value.as_object().is_some_and(|v| v.len() == 2)
        && value["company_id"].as_i64().is_some_and(|v| v > 0)
        && value["mail_id"].as_i64().is_some_and(|v| v > 0)
    {
        Ok(value)
    } else {
        Err(Error::Invalid)
    }
}
inventory::submit! { Contribution::new(WORKERS, WORKER, Provenance { module: MODULE, source: file!(), line: line!() }, &Worker { max_attempts: 5, validate: args }) }
inventory::submit! { Contribution::new(HANDLERS, WORKER, Provenance { module: MODULE, source: file!(), line: line!() }, &HandlerBinding { service: SERVICE, capability: MANAGE_DOCUMENTS }) }
inventory::submit! { Contribution::new(ENDINGS, WORKER, Provenance { module: MODULE, source: file!(), line: line!() }, &EndingBinding { service: ENDING_SERVICE, principal: MONITOR, capability: MONITOR_CAPABILITY }) }

pub(crate) struct MailEnded {
    pub receivables: Arc<Receivables>,
}
impl Ending for MailEnded {
    fn ended<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        job: &'a Ended,
    ) -> EndingFuture<'a> {
        Box::pin(async move {
            let Some(company) = job.args["company_id"].as_i64() else {
                return Ok(());
            };
            let Some(id) = job.args["mail_id"].as_i64() else {
                return Ok(());
            };
            match self
                .receivables
                .join_waiting(tx.sql(), scope, company, MONITOR_CAPABILITY)
                .await
            {
                Ok(()) => {}
                Err(ReceivableError::Unauthorized) => return Err(Error::Forbidden),
                Err(ReceivableError::CompanyNotFound | ReceivableError::CompanyArchived) => {
                    return Ok(());
                }
                Err(ReceivableError::Failed(error)) => return Err(error),
                Err(_) => return Err(Error::Internal),
            }
            let Some(old) = store::find(tx.sql(), MAIL, scope.tenant(), company, Some(id)).await?
            else {
                return Ok(());
            };
            let (next_status, reason) = if old["status"] == "queued" {
                bilibi_module_registry::server_log!(
                    Warning,
                    "receivables mail job ended before sending" =>
                    "warning: receivables mail job ended before sending: company_id={company} mail_id={id} job_id={job_id} code={code}",
                    company = company,
                    id = id,
                    job_id = job.job_id,
                    code = job.failure_code.as_deref().unwrap_or("unknown")
                );
                ("failed", ending_reason(job.failure_code.as_deref()))
            } else if is_stranded_sending(&old) {
                bilibi_module_registry::server_log!(
                    Warning,
                    "receivables mail job ended with unknown delivery outcome" =>
                    "warning: receivables mail job ended with unknown delivery outcome: company_id={company} mail_id={id} job_id={job_id} code={code}",
                    company = company,
                    id = id,
                    job_id = job.job_id,
                    code = job.failure_code.as_deref().unwrap_or("unknown")
                );
                ("sending", UNKNOWN_OUTCOME_REASON)
            } else {
                return Ok(());
            };
            let tenant = scope.tenant();
            tx.mutate(move |sql| {
                Box::pin(async move {
                    let mut data = old.clone();
                    data["status"] = json!(next_status);
                    data["failure_reason"] = json!(reason);
                    let mut changes = Vec::new();
                    store::save(sql, MAIL, tenant, company, Some(old), data, &mut changes).await?;
                    Ok(((), changes))
                })
            })
            .await
        })
    }
}

impl Receivables {
    pub(super) async fn review_mail(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        let id = input["document_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or(ReceivableError::InvalidOption)?;
        self.authorize_on(client, scope, company, crate::ISSUE)
            .await?;
        let document = documents::read(client, scope.tenant(), company, id).await?;
        if document.status != "issued" || document.kind != "invoice" || document.opening.is_some() {
            return Err(invalid("document_id", "Only issued invoices can be sent."));
        }
        let recipient = input["recipient"].as_str().unwrap_or("").trim();
        bilibi_mail::Address::new(None, recipient)
            .map_err(|_| invalid("recipient", "Enter a valid email address."))?;
        let subject = input["subject"].as_str().unwrap_or("").trim();
        if subject.is_empty() || subject.len() > 200 || subject.chars().any(char::is_control) {
            return Err(invalid(
                "subject",
                "Enter a subject of up to 200 characters.",
            ));
        }
        let body = input["body"].as_str().unwrap_or("").trim();
        if body.is_empty() || body.len() > 16000 {
            return Err(invalid(
                "body",
                "Enter a message of up to 16,000 characters.",
            ));
        }
        Ok(
            json!({"document_id":id,"reference":document.document_reference,"recipient":recipient,"subject":subject,"body":body,"attachment":"Invoice PDF"}),
        )
    }
    pub(super) async fn queue_mail_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        self.join(tx.sql(), scope, company, crate::ISSUE).await?;
        let review = self.review_mail(tx.sql(), scope, company, input).await?;
        let data = json!({"document_id":review["document_id"],"recipient":review["recipient"],"subject":review["subject"],"body":review["body"],"status":"queued"});
        self.queue_delivery_on(tx, scope, company, data).await
    }

    pub(super) async fn queue_delivery_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        data: Value,
    ) -> Result<Value> {
        let tenant = scope.tenant();
        let system =
            bilibi_authz::SystemScope::rehydrate(tx.sql(), tenant, Some(PRINCIPAL)).await?;
        for capability in [MANAGE_DOCUMENTS, crate::VIEW] {
            bilibi_authz::authorize_system(tx.sql(), &system, capability)
                .await
                .map_err(|_| {
                    invalid(
                        "base",
                        "Ask your administrator to enable receivables email.",
                    )
                })?;
        }
        let row = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let mut changes = Vec::new();
                    let row =
                        store::save(sql, MAIL, tenant, company, None, data, &mut changes).await?;
                    Ok((row, changes))
                })
            })
            .await?;
        self.queue
            .enqueue_system_within(
                tx,
                &system,
                WORKER,
                json!({"company_id":company,"mail_id":row["id"]}),
            )
            .await?;
        Ok(row)
    }
}

pub(crate) struct SendInvoice {
    pub receivables: Arc<Receivables>,
    pub mailer: Arc<bilibi_mail::Mailer>,
}
impl Handler for SendInvoice {
    fn perform<'a>(
        &'a self,
        db: &'a mut Db,
        execution: &'a Execution,
        args: Value,
    ) -> HandlerFuture<'a> {
        Box::pin(async move {
            match self.run(db, execution, args).await {
                Ok(()) => Outcome::Completed,
                Err(ReceivableError::Unauthorized) => Outcome::Cancel("actor_refused"),
                Err(_) => Outcome::Retry("invoice_mail_failed"),
            }
        })
    }
}
struct OutcomeTransition<'a> {
    action: &'a str,
    expected_status: &'a str,
    next_status: &'a str,
    failure_reason: Option<&'a str>,
}

impl SendInvoice {
    async fn record_outcome(
        &self,
        db: &mut Db,
        execution: &Execution,
        scope: &Scope,
        company: i64,
        id: i64,
        transition: OutcomeTransition<'_>,
    ) -> Result<bool> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = execution.begin(client, transition.action).await?;
        self.receivables
            .join_waiting(tx.sql(), scope, company, MANAGE_DOCUMENTS)
            .await?;
        let old = store::find(tx.sql(), MAIL, scope.tenant(), company, Some(id))
            .await?
            .ok_or(Error::NotFound)?;
        if old["status"] != transition.expected_status {
            tx.commit().await?;
            return Ok(false);
        }
        let tenant = scope.tenant();
        let next = transition.next_status.to_owned();
        let reason = transition.failure_reason.map(str::to_owned);
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut data = old.clone();
                data["status"] = json!(next);
                data["failure_reason"] = reason.map_or(Value::Null, Value::String);
                let mut changes = Vec::new();
                store::save(sql, MAIL, tenant, company, Some(old), data, &mut changes).await?;
                Ok(((), changes))
            })
        })
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn run(&self, db: &mut Db, execution: &Execution, args: Value) -> Result<()> {
        let scope = execution.scope().ok_or(ReceivableError::Unauthorized)?;
        if scope.principal() != Some(PRINCIPAL) {
            return Err(ReceivableError::Unauthorized);
        }
        let company = args["company_id"]
            .as_i64()
            .ok_or(ReceivableError::InvalidOption)?;
        let id = args["mail_id"]
            .as_i64()
            .ok_or(ReceivableError::InvalidOption)?;
        let client = db.get_mut().await.map_err(Error::from)?;
        let tx = execution
            .begin(client, "finance.receivables.send_invoice_check")
            .await?;
        self.receivables
            .join_waiting(tx.sql(), scope, company, MANAGE_DOCUMENTS)
            .await?;
        let row = store::find(tx.sql(), MAIL, scope.tenant(), company, Some(id))
            .await?
            .ok_or(Error::NotFound)?;
        if row["status"] != "queued" {
            let stranded = is_stranded_sending(&row);
            tx.commit().await?;
            if stranded {
                bilibi_module_registry::server_log!(
                    Warning,
                    "receivables mail stranded in sending state" =>
                    "warning: receivables mail stranded in sending state: company_id={company} mail_id={id} job_id={job_id} attempt={attempt}",
                    company = company,
                    id = id,
                    job_id = execution.job_id,
                    attempt = execution.attempt
                );
                self.record_outcome(
                    db,
                    execution,
                    scope,
                    company,
                    id,
                    OutcomeTransition {
                        action: "finance.receivables.invoice_sending_unknown",
                        expected_status: "sending",
                        next_status: "sending",
                        failure_reason: Some(UNKNOWN_OUTCOME_REASON),
                    },
                )
                .await?;
            }
            return Ok(());
        }
        tx.commit().await?;
        let Ok(address) = bilibi_mail::Address::new(None, row["recipient"].as_str().unwrap_or(""))
        else {
            self.record_outcome(
                db,
                execution,
                scope,
                company,
                id,
                OutcomeTransition {
                    action: "finance.receivables.invoice_failed",
                    expected_status: "queued",
                    next_status: "failed",
                    failure_reason: Some(INVALID_RECIPIENT_REASON),
                },
            )
            .await?;
            return Ok(());
        };
        match self.mailer.ready(db).await {
            Ok(_) => {}
            Err(bilibi_mail::Error::Config(_)) => {
                bilibi_module_registry::server_log!(
                    Warning,
                    "receivables mail refused before send: mail not configured" =>
                    "warning: receivables mail refused before send (not configured): company_id={company} mail_id={id} job_id={job_id} attempt={attempt}",
                    company = company,
                    id = id,
                    job_id = execution.job_id,
                    attempt = execution.attempt
                );
                self.record_outcome(
                    db,
                    execution,
                    scope,
                    company,
                    id,
                    OutcomeTransition {
                        action: "finance.receivables.invoice_failed",
                        expected_status: "queued",
                        next_status: "failed",
                        failure_reason: Some(NOT_CONFIGURED_REASON),
                    },
                )
                .await?;
                return Ok(());
            }
            Err(_) => return Err(Error::Internal.into()),
        }
        let pdf = if let Some(document_id) = row["document_id"].as_i64() {
            self.receivables
                .print_document(db, scope, company, document_id)
                .await?
        } else {
            self.receivables
                .print_statement(db, scope, company, id, &row["statement"])
                .await?
        };
        let mut message = bilibi_mail::Message::text(
            address,
            row["subject"].as_str().ok_or(Error::Invalid)?,
            row["body"].as_str().ok_or(Error::Invalid)?,
        );
        message.attachments.push(bilibi_mail::Attachment {
            filename: pdf.filename,
            content_type: "application/pdf".into(),
            bytes: pdf.bytes,
        });
        let rendered = match self.mailer.render(db, &message).await {
            Ok(rendered) => rendered,
            Err(error @ bilibi_mail::Error::Invalid) => {
                bilibi_module_registry::server_log!(
                    Warning,
                    "receivables mail refused before send: invalid message" =>
                    "warning: receivables mail refused before send ({error}): company_id={company} mail_id={id} job_id={job_id} attempt={attempt}",
                    error = error,
                    company = company,
                    id = id,
                    job_id = execution.job_id,
                    attempt = execution.attempt
                );
                self.record_outcome(
                    db,
                    execution,
                    scope,
                    company,
                    id,
                    OutcomeTransition {
                        action: "finance.receivables.invoice_failed",
                        expected_status: "queued",
                        next_status: "failed",
                        failure_reason: Some(PREPARE_FAILED_REASON),
                    },
                )
                .await?;
                return Ok(());
            }
            Err(bilibi_mail::Error::Config(_)) => {
                bilibi_module_registry::server_log!(
                    Warning,
                    "receivables mail refused before send: mail not configured" =>
                    "warning: receivables mail refused before send (not configured): company_id={company} mail_id={id} job_id={job_id} attempt={attempt}",
                    company = company,
                    id = id,
                    job_id = execution.job_id,
                    attempt = execution.attempt
                );
                self.record_outcome(
                    db,
                    execution,
                    scope,
                    company,
                    id,
                    OutcomeTransition {
                        action: "finance.receivables.invoice_failed",
                        expected_status: "queued",
                        next_status: "failed",
                        failure_reason: Some(NOT_CONFIGURED_REASON),
                    },
                )
                .await?;
                return Ok(());
            }
            Err(_) => return Err(Error::Internal.into()),
        };
        // Claim the external effect before SMTP: a crash after delivery must not
        // cause Queue to send the same message again. A stranded attempt is
        // shown as uncertain so a person can check before sending again.
        let claimed = self
            .record_outcome(
                db,
                execution,
                scope,
                company,
                id,
                OutcomeTransition {
                    action: "finance.receivables.invoice_sending",
                    expected_status: "queued",
                    next_status: "sending",
                    failure_reason: None,
                },
            )
            .await?;
        if !claimed {
            return Ok(());
        }
        let (status, reason) = match self.mailer.deliver_rendered(db, rendered).await {
            Ok(_) => ("sent", None),
            Err(bilibi_mail::Error::Invalid) => ("failed", Some(PREPARE_FAILED_REASON)),
            Err(bilibi_mail::Error::Config(_)) => ("failed", Some(NOT_CONFIGURED_REASON)),
            Err(_) => {
                bilibi_module_registry::server_log!(
                    Warning,
                    "receivables mail delivery outcome unknown" =>
                    "warning: receivables mail delivery outcome unknown: company_id={company} mail_id={id} job_id={job_id} attempt={attempt}",
                    company = company,
                    id = id,
                    job_id = execution.job_id,
                    attempt = execution.attempt
                );
                self.record_outcome(
                    db,
                    execution,
                    scope,
                    company,
                    id,
                    OutcomeTransition {
                        action: "finance.receivables.invoice_sending_unknown",
                        expected_status: "sending",
                        next_status: "sending",
                        failure_reason: Some(UNKNOWN_OUTCOME_REASON),
                    },
                )
                .await?;
                return Ok(());
            }
        };
        self.record_outcome(
            db,
            execution,
            scope,
            company,
            id,
            OutcomeTransition {
                action: "finance.receivables.invoice_sent",
                expected_status: "sending",
                next_status: status,
                failure_reason: reason,
            },
        )
        .await?;
        Ok(())
    }
}
