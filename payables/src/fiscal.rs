use crate::{document_label, MODULE, VIEW};
use bilibi_agent_api::OperationClient;
use bilibi_database::Error;
use bilibi_finance_ledger::{
    FiscalChoice, FiscalFuture, FiscalReference, FiscalSource, FiscalSources,
    FiscalSourcesDefinition, FiscalTax, FISCAL_SOURCES,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;

struct Posted;

async fn may_view(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
) -> Result<bool, Error> {
    match bilibi_company::authorize_work_target(client, scope, company_id, VIEW).await {
        Ok(_) => Ok(true),
        Err(Error::Forbidden | Error::Unauthorized | Error::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

inventory::submit! {
    Contribution::new(FISCAL_SOURCES, "finance/payables/fiscal_sources",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &FiscalSourcesDefinition { sources: &Posted })
}

impl FiscalSources for Posted {
    fn read<'a>(
        &'a self,
        _client: &'a dyn OperationClient,
        _scope: &'a Scope,
        _company_id: i64,
        _record: &'a str,
    ) -> FiscalFuture<'a, Option<FiscalSource>> {
        Box::pin(async { Ok(None) })
    }

    fn charged<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        record: &'a str,
    ) -> FiscalFuture<'a, Option<Vec<FiscalTax>>> {
        Box::pin(async move {
            let Some(id) = record
                .strip_prefix("document:")
                .and_then(|id| id.parse::<i64>().ok())
            else {
                return Ok(None);
            };
            if !may_view(client, scope, company_id).await? {
                return Ok(None);
            }
            let rows = client
                .query(
                    "SELECT t.rate,t.tariff_code,t.taxable_amount,t.tax_amount,t.functional_tax_amount
                     FROM finance_payables_documents d
                     LEFT JOIN finance_payables_document_tax_lines t
                       ON t.document_id=d.id AND t.tenant_id=$1 AND t.company_id=$2
                     WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$3 AND d.status='posted'
                       AND d.document_type IN ('bill','debit_note') AND d.opening_batch_id IS NULL
                       AND d.entry_id IS NOT NULL",
                    &[&scope.tenant(), &company_id, &id],
                )
                .await?;
            if rows.is_empty() {
                return Ok(None);
            }
            Ok(Some(
                rows.iter()
                    .filter_map(|row| {
                        Some(FiscalTax {
                            tax_rate: row.get::<_, Option<_>>(0)?,
                            tariff_code: row.get(1),
                            taxable_amount: row.get(2),
                            tax_amount: row.get(3),
                            functional_tax_amount: row.get(4),
                        })
                    })
                    .collect(),
            ))
        })
    }

    fn references<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        records: &'a [String],
    ) -> FiscalFuture<'a, Vec<FiscalReference>> {
        Box::pin(async move {
            if !may_view(client, scope, company_id).await? {
                return Ok(Vec::new());
            }
            let ids: Vec<i64> = records
                .iter()
                .filter_map(|record| record.strip_prefix("document:")?.parse().ok())
                .collect();
            let rows = client
                .query(
                    "SELECT id, document_type, document_number FROM finance_payables_documents
                     WHERE tenant_id=$1 AND company_id=$2 AND id=ANY($3) AND status='posted'
                       AND document_type IN ('bill','debit_note') AND opening_batch_id IS NULL
                       AND entry_id IS NOT NULL AND document_number IS NOT NULL",
                    &[&scope.tenant(), &company_id, &ids],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| {
                    let id: i64 = row.get(0);
                    FiscalReference {
                        record: format!("document:{id}"),
                        label: document_label(row.get(1), Some(row.get(2))),
                        href: format!("/finance/payables/bills/{id}"),
                    }
                })
                .collect())
        })
    }

    fn recent<'a>(
        &'a self,
        _client: &'a dyn OperationClient,
        _scope: &'a Scope,
        _company_id: i64,
        _limit: i64,
    ) -> FiscalFuture<'a, Vec<FiscalChoice>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}
