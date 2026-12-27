//! PageContracts submit and ledger retry actions shared by the E-invoices list
//! and record pages (`finance.einvoice.document.submit`,
//! `finance.einvoice.posting.retry`, and `finance.einvoice.reversal.retry`).
use super::{company, new_document, Pages, PAGES};
use crate::{EinvoiceError, SUBMIT};
use bilibi_agent_api::page::Call;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::POST_ENTRIES;
use bilibi_tenancy::Scope;
use bilibi_ui::StatusKind;
use serde_json::json;

/// Submit to authority through the same operation an agent plan calls.
pub(super) async fn queue_submission(
    pages: &Pages,
    db: &mut bilibi_database::Db,
    scope: &Scope,
    credential: &str,
    company: i64,
    document_id: i64,
) -> Result<(StatusKind, String)> {
    let call = Call {
        scope,
        credential,
        service: PAGES,
        event: "submit",
        contract: new_document::SUBMIT,
    };
    match pages
        .contracts
        .submit(
            db,
            &call,
            json!({"company_id": company, "document_id": document_id}),
        )
        .await
    {
        Ok(_) => Ok((
            StatusKind::Success,
            "Submission queued. The status updates as the authority answers.".into(),
        )),
        Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
            let text = fields.into_values().flatten().collect::<Vec<_>>().join(" ");
            Ok((
                StatusKind::Error,
                if text.is_empty() {
                    "The submission could not be queued.".into()
                } else {
                    text
                },
            ))
        }
        Err(
            bilibi_agent_api::Error::Forbidden | bilibi_agent_api::Error::Backend(Error::Forbidden),
        ) => Ok((StatusKind::Error, bilibi_ui::forbidden("submit documents"))),
        Err(bilibi_agent_api::Error::Backend(
            error @ (Error::Unauthorized | Error::StepUpRequired { .. } | Error::Internal),
        )) => Err(error),
        Err(_) => Ok((
            StatusKind::Error,
            "The submission could not be queued. Please try again.".into(),
        )),
    }
}

pub(super) async fn run_retry(
    pages: &Pages,
    db: &mut bilibi_database::Db,
    scope: &Scope,
    credential: &str,
    event: &str,
    id: i64,
) -> Result<(StatusKind, String)> {
    let posting = event == "retry_posting";
    if !pages.allowed(db, scope, SUBMIT).await? || !pages.allowed(db, scope, POST_ENTRIES).await? {
        return Ok((StatusKind::Error, retry_error(&EinvoiceError::Unauthorized)));
    }
    if id == 0 {
        return Ok((
            StatusKind::Error,
            retry_error(&EinvoiceError::DocumentNotFound),
        ));
    }
    let call = Call {
        scope,
        credential,
        service: PAGES,
        event,
        contract: if posting {
            "finance.einvoice.posting.retry"
        } else {
            "finance.einvoice.reversal.retry"
        },
    };
    Ok(
        match pages
            .contracts
            .submit(
                db,
                &call,
                json!({
                    "company_id": company(scope)?,
                    "document_id": id,
                }),
            )
            .await
        {
            Ok(_) => (
                StatusKind::Success,
                if posting {
                    "The entry was posted."
                } else {
                    "The entry was reversed."
                }
                .into(),
            ),
            Err(error) => (StatusKind::Error, retry_contract_error(error)?),
        },
    )
}

pub(crate) fn retry_error(error: &EinvoiceError) -> String {
    match error {
        EinvoiceError::LedgerFollowUpFailed(reason) => format!("It failed again: {reason}."),
        EinvoiceError::Unauthorized => bilibi_ui::forbidden("post to the ledger"),
        EinvoiceError::NotPostable => "Only a valid document can be posted.".into(),
        EinvoiceError::NotReversible => {
            "Cancel the production e-invoice before reversing its entry.".into()
        }
        EinvoiceError::CompanyArchived => "The company is archived.".into(),
        EinvoiceError::DocumentNotFound => "The document no longer exists.".into(),
        _ => "Nothing was changed. Reload the page and try again.".into(),
    }
}

fn retry_contract_error(error: bilibi_agent_api::Error) -> Result<String> {
    use bilibi_agent_api::Error as E;
    match error {
        E::Backend(e @ (Error::Unauthorized | Error::StepUpRequired { .. } | Error::Internal)) => {
            Err(e)
        }
        E::Forbidden | E::Backend(Error::Forbidden) => {
            Ok(retry_error(&EinvoiceError::Unauthorized))
        }
        E::NotFound => Ok(retry_error(&EinvoiceError::DocumentNotFound)),
        E::Backend(Error::Conflict) => Ok(bilibi_ui::stale_record().into()),
        E::Backend(e) => Err(e),
        E::InvalidInput(fields) => Ok(fields
            .get("base")
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_else(|| retry_error(&EinvoiceError::InvalidOption))),
        _ => Ok(retry_error(&EinvoiceError::InvalidOption)),
    }
}
