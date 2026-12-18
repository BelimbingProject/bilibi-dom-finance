//! Shared browser and AI Connect operations for e-invoice control pages:
//! posting accounts, monthly consolidation, and ledger posting/reversal retries.
use crate::agent_operations::{
    company, failure, fence, get, id, identifier, invalid, object, output, owner, string,
};
use crate::{
    authorize, company_write,
    consolidation::ConsolidationRequest,
    posting::{utc_date, Bridge, RetryOutcome},
    refusal, EinvoiceError, PostingAccount, WriteError, ISSUE, MODULE, SETTINGS, SUBMIT, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use jiff::{civil::Date, Timestamp};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn redact_ledger_preview(mut ledger: Value) -> Value {
    if let Some(bookkeeping) = ledger.get_mut("bookkeeping").and_then(Value::as_object_mut) {
        bookkeeping.remove("changed_by_user_id");
        bookkeeping.remove("changed_by_impersonator_id");
    }
    if let Some(original) = ledger.get_mut("original").and_then(Value::as_object_mut) {
        original.remove("posted_by_user_id");
        original.remove("posted_by_impersonator_id");
    }
    ledger
}

struct ChoosePostingAccount;

fn posting_account_of(input: &Value) -> crate::Result<PostingAccount> {
    let field = input["field"]
        .as_str()
        .ok_or_else(|| invalid("field", "is required"))?;
    PostingAccount::of_field(field).ok_or_else(|| invalid("field", "is invalid"))
}

impl WriteHandler for ChoosePostingAccount {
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
            let service = owner()?;
            let company = company(scope, input).map_err(failure)?;
            let target = service
                .operation_company(client, scope, company, SETTINGS)
                .await
                .map_err(failure)?;
            if target.archived {
                return Err(failure(EinvoiceError::CompanyArchived));
            }
            let account = posting_account_of(input).map_err(failure)?;
            let code = input["code"]
                .as_str()
                .ok_or_else(|| failure(invalid(account.field(), "must be chosen")))?;
            let code = service
                .validate_posting_account(client, scope, company, account, code)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "field": account.field(),
                "account_label": account.label(),
                "code": code,
            });
            fence(
                client,
                "finance.einvoice.posting_account.choose",
                input,
                &review,
                false,
            )
            .await?;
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
            let service = owner()?;
            let company = company(scope, input).map_err(failure)?;
            authorize(tx.sql(), scope, company, SETTINGS)
                .await
                .map_err(failure)?;
            bilibi_company::require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| {
                    failure(match e {
                        WriteError::Archived => EinvoiceError::CompanyArchived,
                        WriteError::NotFound => EinvoiceError::CompanyNotFound,
                        WriteError::Access(e) => refusal(e),
                        _ => EinvoiceError::Failed(Error::Internal),
                    })
                })?;
            let account = posting_account_of(input).map_err(failure)?;
            let code = input["code"]
                .as_str()
                .ok_or_else(|| failure(invalid(account.field(), "must be chosen")))?;
            let code = service
                .validate_posting_account(tx.sql(), scope, company, account, code)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "field": account.field(),
                "account_label": account.label(),
                "code": code,
            });
            fence(
                tx.sql(),
                "finance.einvoice.posting_account.choose",
                input,
                &review,
                true,
            )
            .await?;
            let code = service
                .choose_posting_account_on(tx, scope, company, account, &code)
                .await
                .map_err(failure)?;
            Ok(json!({"record": {"field": account.field(), "code": code}, "path": null}).into())
        })
    }
}

struct IssueConsolidated;

fn consolidation_request(input: &Value) -> crate::Result<ConsolidationRequest> {
    let raw = input["month"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("month", "is required"))?;
    let month = if raw.len() == 7 {
        format!("{raw}-01").parse::<Date>()
    } else {
        raw.parse::<Date>()
    }
    .map_err(|_| invalid("month", "must be YYYY-MM or YYYY-MM-DD"))?;
    let code_number = match input.get("code_number") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(invalid("code_number", "is invalid")),
    };
    let document_ids = match input.get("document_ids") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            let mut ids = Vec::with_capacity(items.len());
            for item in items {
                let doc_id = item
                    .as_i64()
                    .filter(|v| *v > 0)
                    .ok_or(EinvoiceError::InvalidOption)?;
                ids.push(doc_id);
            }
            Some(ids)
        }
        Some(_) => return Err(EinvoiceError::InvalidOption),
    };
    Ok(ConsolidationRequest {
        month: month.first_of_month(),
        code_number,
        document_ids,
    })
}

fn consolidation_failure(error: EinvoiceError) -> bilibi_agent_api::Error {
    match error {
        EinvoiceError::Unauthorized
        | EinvoiceError::CompanyNotFound
        | EinvoiceError::DocumentNotFound
        | EinvoiceError::Failed(_) => failure(error),
        EinvoiceError::Invalid(errors) => failure(EinvoiceError::Invalid(errors)),
        other => bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
            "base".into(),
            vec![crate::web::control::issue_error(&other)],
        )])),
    }
}

impl WriteHandler for IssueConsolidated {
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
            let service = owner()?;
            let company = company(scope, input).map_err(consolidation_failure)?;
            let target = service
                .operation_company(client, scope, company, ISSUE)
                .await
                .map_err(consolidation_failure)?;
            if target.archived {
                return Err(consolidation_failure(EinvoiceError::CompanyArchived));
            }
            let tx_sql = client
                .transaction()
                .ok_or_else(|| bilibi_agent_api::Error::from(Error::Internal))?;
            let can_read = match authorize(tx_sql, scope, company, VIEW).await {
                Ok(()) => true,
                Err(EinvoiceError::Unauthorized) => false,
                Err(error) => return Err(consolidation_failure(error)),
            };
            let request = consolidation_request(input).map_err(consolidation_failure)?;
            let prepared = service
                .prepare_consolidated_document(
                    tx_sql,
                    scope,
                    company,
                    &request,
                    Timestamp::now(),
                    can_read,
                )
                .await
                .map_err(consolidation_failure)?;
            let month_text = prepared.month_text.clone();
            let review = json!({
                "company_id": company,
                "month": month_text,
                "code_number": prepared.valid.code_number,
                "environment": prepared.environment,
                "document_count": prepared.document_count,
                "source_document_ids": prepared.source_ids,
                "currency_code": prepared.currency_code,
                "tax_amount": prepared.tax_amount,
                "payable_amount": prepared.payable_amount,
            });
            fence(
                client,
                "finance.einvoice.consolidation.issue",
                input,
                &review,
                false,
            )
            .await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company,
                    "month": month_text,
                })
            };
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
            let service = owner()?;
            let company = company(scope, input).map_err(consolidation_failure)?;
            authorize(tx.sql(), scope, company, ISSUE)
                .await
                .map_err(consolidation_failure)?;
            bilibi_company::require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| consolidation_failure(company_write(e)))?;
            let can_read = match authorize(tx.sql(), scope, company, VIEW).await {
                Ok(()) => true,
                Err(EinvoiceError::Unauthorized) => false,
                Err(error) => return Err(consolidation_failure(error)),
            };
            let request = consolidation_request(input).map_err(consolidation_failure)?;
            let prepared = service
                .prepare_consolidated_document(
                    tx.sql(),
                    scope,
                    company,
                    &request,
                    Timestamp::now(),
                    can_read,
                )
                .await
                .map_err(consolidation_failure)?;
            let review = json!({
                "company_id": company,
                "month": prepared.month_text,
                "code_number": prepared.valid.code_number,
                "environment": prepared.environment,
                "document_count": prepared.document_count,
                "source_document_ids": prepared.source_ids,
                "currency_code": prepared.currency_code,
                "tax_amount": prepared.tax_amount,
                "payable_amount": prepared.payable_amount,
            });
            fence(
                tx.sql(),
                "finance.einvoice.consolidation.issue",
                input,
                &review,
                true,
            )
            .await?;
            let code_number = prepared.valid.code_number.clone();
            let environment = prepared.environment.clone();
            let month = prepared.month_text.clone();
            let document_count = prepared.document_count;
            let document_id = service
                .record_consolidated_document_on(tx, scope, company, prepared)
                .await
                .map_err(consolidation_failure)?;
            let record = if can_read {
                json!({
                    "id": document_id,
                    "code_number": code_number,
                    "status": "issued",
                    "environment": environment,
                    "month": month,
                    "document_count": document_count,
                })
            } else {
                json!({"id": document_id, "outcome": "issued"})
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/einvoice/documents/{document_id}")),
            })
            .into())
        })
    }
}

#[derive(Clone, Copy)]
enum RetryPosting {
    Post,
    Reverse,
}

impl RetryPosting {
    fn key(self) -> &'static str {
        match self {
            Self::Post => "finance.einvoice.posting.retry",
            Self::Reverse => "finance.einvoice.reversal.retry",
        }
    }
    fn bridge(self) -> Bridge {
        match self {
            Self::Post => Bridge::Post,
            Self::Reverse => Bridge::Reverse,
        }
    }
}

fn retry_failure(error: EinvoiceError) -> bilibi_agent_api::Error {
    match error {
        EinvoiceError::Unauthorized
        | EinvoiceError::CompanyNotFound
        | EinvoiceError::DocumentNotFound
        | EinvoiceError::Failed(_) => failure(error),
        other => bilibi_agent_api::Error::InvalidInput(BTreeMap::from([(
            "base".into(),
            vec![crate::web::control::retry_error(&other)],
        )])),
    }
}

impl WriteHandler for RetryPosting {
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
            let service = owner()?;
            let company = company(scope, input).map_err(retry_failure)?;
            let document_id = id(input, "document_id").map_err(retry_failure)?;
            let tx_sql = client
                .transaction()
                .ok_or_else(|| bilibi_agent_api::Error::from(Error::Internal))?;
            let can_read = match authorize(tx_sql, scope, company, VIEW).await {
                Ok(()) => true,
                Err(EinvoiceError::Unauthorized) => false,
                Err(error) => return Err(retry_failure(error)),
            };
            let prepared = service
                .prepare_retry_on(
                    tx_sql,
                    scope,
                    company,
                    document_id,
                    self.bridge(),
                    utc_date(Timestamp::now()),
                    can_read,
                )
                .await
                .map_err(retry_failure)?;
            let review = match prepared {
                Some(p) if can_read => json!({
                    "company_id": company,
                    "document_id": document_id,
                    "code_number": p.code_number,
                    "status": p.status,
                    "unchanged": false,
                    "posting": p.ledger_preview,
                }),
                Some(p) => json!({
                    "company_id": company,
                    "document_id": document_id,
                    "unchanged": false,
                    "posting_hash": p.ledger_preview["entry"],
                }),
                None => json!({
                    "company_id": company,
                    "document_id": document_id,
                    "unchanged": true,
                }),
            };
            fence(client, self.key(), input, &review, false).await?;
            let review = if can_read {
                let mut out = review;
                if let Some(posting) = out.get_mut("posting") {
                    *posting = redact_ledger_preview(posting.take());
                }
                out
            } else {
                json!({
                    "company_id": company,
                    "document_id": document_id,
                    "unchanged": review["unchanged"],
                })
            };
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
            let service = owner()?;
            let company = company(scope, input).map_err(retry_failure)?;
            let document_id = id(input, "document_id").map_err(retry_failure)?;
            let can_read = match authorize(tx.sql(), scope, company, VIEW).await {
                Ok(()) => true,
                Err(EinvoiceError::Unauthorized) => false,
                Err(error) => return Err(retry_failure(error)),
            };
            let on = utc_date(Timestamp::now());
            let prepared = service
                .prepare_retry_on(
                    tx.sql(),
                    scope,
                    company,
                    document_id,
                    self.bridge(),
                    on,
                    can_read,
                )
                .await
                .map_err(retry_failure)?;
            let review = match prepared {
                Some(p) if can_read => json!({
                    "company_id": company,
                    "document_id": document_id,
                    "code_number": p.code_number,
                    "status": p.status,
                    "unchanged": false,
                    "posting": p.ledger_preview,
                }),
                Some(p) => json!({
                    "company_id": company,
                    "document_id": document_id,
                    "unchanged": false,
                    "posting_hash": p.ledger_preview["entry"],
                }),
                None => json!({
                    "company_id": company,
                    "document_id": document_id,
                    "unchanged": true,
                }),
            };
            fence(tx.sql(), self.key(), input, &review, true).await?;
            let outcome = service
                .retry_on(tx, scope, company, document_id, self.bridge(), on, can_read)
                .await
                .map_err(retry_failure)?;
            let record = match outcome {
                RetryOutcome::Unchanged {
                    code_number,
                    status,
                    ledger_entry_id,
                    reversal_entry_id,
                } => {
                    if can_read {
                        json!({
                            "document_id": document_id,
                            "code_number": code_number,
                            "status": status,
                            "ledger_entry_id": ledger_entry_id,
                            "reversal_entry_id": reversal_entry_id,
                            "unchanged": true,
                        })
                    } else {
                        json!({"document_id": document_id, "unchanged": true})
                    }
                }
                RetryOutcome::Applied {
                    code_number,
                    status,
                    entry_id,
                    ledger_entry_id,
                    reversal_entry_id,
                } => {
                    if can_read {
                        json!({
                            "document_id": document_id,
                            "code_number": code_number,
                            "status": status,
                            "entry_id": entry_id,
                            "ledger_entry_id": ledger_entry_id,
                            "reversal_entry_id": reversal_entry_id,
                            "unchanged": false,
                        })
                    } else {
                        json!({"document_id": document_id, "unchanged": false})
                    }
                }
            };
            Ok(json!({"record": record,
                "path": can_read.then(|| format!("/finance/einvoice/documents/{document_id}"))})
            .into())
        })
    }
}

fn posting_account_schema() -> Value {
    object(
        &["company_id", "field", "code"],
        json!({
            "company_id": identifier(),
            "field": {
                "type": "string",
                "enum": [
                    "receivable_account",
                    "revenue_account",
                    "tax_account",
                    "settlement_account",
                    "payable_account",
                    "expense_account",
                    "purchase_tax_account"
                ]
            },
            "code": string(100),
        }),
    )
}

fn consolidation_schema() -> Value {
    object(
        &["company_id", "month"],
        json!({
            "company_id": identifier(),
            "month": {"type": "string", "maxLength": 10, "description": "Month to consolidate, YYYY-MM (or any YYYY-MM-DD date in the month)."},
            "code_number": string(50),
            "document_ids": {"type": "array", "items": identifier()},
        }),
    )
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/einvoice.control_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation {
            key: "finance.einvoice.posting_account.choose",
            title: "Choose an e-invoice posting account",
            summary: "Assign an active postable ledger account code to one e-invoice posting setting.",
            keywords: &["posting", "account", "setting"],
            capability: SETTINGS,
            input: posting_account_schema,
            output,
            handler: Handler::SafeWrite(&ChoosePostingAccount),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.einvoice.consolidation.issue",
            title: "Issue a consolidated e-invoice",
            summary: "Record one consolidated e-invoice covering eligible issued documents of an ended month. Does not submit to the authority.",
            keywords: &["consolidation", "issue", "monthly"],
            capability: ISSUE,
            input: consolidation_schema,
            output,
            handler: Handler::SafeWrite(&IssueConsolidated),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.einvoice.posting.retry",
            title: "Retry e-invoice ledger posting",
            summary: "Post the ledger entry for a validated e-invoice whose automatic posting failed or was not attempted.",
            keywords: &["retry", "posting", "ledger"],
            capability: SUBMIT,
            input: get,
            output,
            handler: Handler::SafeWrite(&RetryPosting::Post),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.einvoice.reversal.retry",
            title: "Retry e-invoice ledger reversal",
            summary: "Reverse the ledger entry for a cancelled e-invoice whose automatic reversal failed or was not attempted.",
            keywords: &["retry", "reversal", "ledger"],
            capability: SUBMIT,
            input: get,
            output,
            handler: Handler::SafeWrite(&RetryPosting::Reverse),
            channels: Channels::Every,
            step_up: &[],
        },
    ],
    guides: &[],
}) }
