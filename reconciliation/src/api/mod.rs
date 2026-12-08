//! The Reconciliation facade's methods, split by concern: bank accounts,
//! statement import and matching, the reconciliation period, and posting a
//! statement line.
use crate::*;

mod bank_accounts;
mod posting;
mod reconciliations;
mod statements;

impl Reconciliation {
    pub(crate) async fn write<'c>(
        &self,
        client: &'c mut tokio_postgres::Client,
        scope: &Scope,
        company_id: i64,
        capabilities: &[&str],
        action: &str,
    ) -> Result<MutationTransaction<'c>> {
        Ok(self
            .ledger
            .write(client, scope, company_id, capabilities, action)
            .await?)
    }
}
