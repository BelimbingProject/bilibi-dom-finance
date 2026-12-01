//! Download routes for payment batch export and bank confirmation files.
//! Every download re-authorizes through the `Payables` facade and reads
//! hash-verified bytes from `base/artifacts` (`FileBody::attachment`).
use crate::{Payables, PayablesError, MODULE, VIEW};
use bilibi_database::Error;
use bilibi_finance_ledger::LedgerError;
use bilibi_module_registry::{
    contributions::{Access, Download as DownloadContribution, DOWNLOADS},
    Contribution, Provenance,
};
use bilibi_tenancy::Scope;
use bilibi_ui::download::{Download, DownloadFuture, DownloadRequest, FileBody};
use std::sync::Arc;

pub(crate) const FILES: &str = "finance/payables.files";

inventory::submit! {
    Contribution::new(
        DOWNLOADS,
        "finance/payables.batch-export",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &DownloadContribution {
            path: "/finance/payables/payment-batches/{id}/export",
            service: FILES,
            operation: "batch_export",
            access: Access::Capability(VIEW),
        },
    )
}

inventory::submit! {
    Contribution::new(
        DOWNLOADS,
        "finance/payables.batch-confirmation",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &DownloadContribution {
            path: "/finance/payables/payment-batches/{id}/confirmation",
            service: FILES,
            operation: "batch_confirmation",
            access: Access::Capability(VIEW),
        },
    )
}

pub(crate) struct Downloads {
    pub payables: Arc<Payables>,
}

impl Download<Scope, Error> for Downloads {
    fn serve<'a>(&'a self, request: DownloadRequest<'a, Scope>) -> DownloadFuture<'a, Error> {
        Box::pin(async move {
            let id: i64 = request
                .path
                .get("id")
                .and_then(|raw| raw.parse().ok())
                .filter(|id| *id > 0)
                .ok_or(Error::NotFound)?;
            let company_id = request
                .scope
                .current_company()
                .map(|c| c.get())
                .ok_or(Error::NotFound)?;
            let result = match request.operation {
                "batch_export" => {
                    self.payables
                        .read_payment_batch_export(request.db, request.scope, company_id, id)
                        .await
                }
                "batch_confirmation" => {
                    self.payables
                        .read_payment_batch_confirmation(request.db, request.scope, company_id, id)
                        .await
                }
                _ => return Err(Error::NotFound),
            };
            match result {
                Ok(file) => Ok(FileBody::attachment(
                    file.bytes,
                    &file.content_type,
                    &file.file_name,
                )),
                Err(
                    PayablesError::Unauthorized | PayablesError::Ledger(LedgerError::Unauthorized),
                ) => Err(Error::Forbidden),
                Err(
                    PayablesError::Failed(error)
                    | PayablesError::Ledger(LedgerError::Failed(error)),
                ) => Err(error),
                Err(_) => Err(Error::NotFound),
            }
        })
    }
}
