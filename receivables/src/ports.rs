//! Read-only company tax-code catalog contributed to `base/ports.tax_codes`.
//!
//! Lets consumers in other Domains (such as Commerce Sales) list a company's
//! active tax codes `(code, rate, name)` without a Domain-to-Domain dependency
//! or requiring a Finance-only role. Never exposes ledger account IDs or other
//! accounting internals.
use crate::MODULE;
use bilibi_database::Result;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_ports::{
    on_client, PortClient, TaxCode, TaxCodeCatalog, TaxCodeFuture, TaxCodeProvider, TAX_CODES,
};
use bilibi_tenancy::Scope;
use tokio_postgres::GenericClient;

async fn list_active_tax_codes(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
) -> Result<Vec<TaxCode>> {
    let rows = client
        .query(
            "SELECT code, rate, name \
             FROM finance_receivables_tax_codes \
             WHERE tenant_id = $1 AND company_id = $2 AND active = true \
             ORDER BY code ASC",
            &[&scope.tenant(), &company_id],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| TaxCode {
            code: row.get(0),
            rate: row.get(1),
            name: row.get(2),
        })
        .collect())
}

struct FinanceTaxCodes;

impl TaxCodeProvider for FinanceTaxCodes {
    fn list<'a>(
        &'a self,
        client: PortClient<'a>,
        scope: &'a Scope,
        company_id: i64,
    ) -> TaxCodeFuture<'a> {
        Box::pin(async move {
            on_client!(client, |c| list_active_tax_codes(c, scope, company_id)
                .await)
        })
    }
}

inventory::submit! {
    Contribution::new(
        TAX_CODES,
        "finance/receivables.tax_codes",
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
        &TaxCodeCatalog {
            provider: &FinanceTaxCodes,
        },
    )
}
