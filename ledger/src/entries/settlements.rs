//! Matching and checking manual settlements without exposing the ledger tables.
use super::{hydrate, ENTRY_COLUMNS};
use crate::{agent_operations::authorize_on, Entry, Ledger, Money, Result, VIEW};
use bilibi_agent_api::OperationClient;
use bilibi_tenancy::Scope;
use std::collections::BTreeSet;

impl Ledger {
    /// Live, unowned, two-line journals debiting exactly this account and amount.
    /// The caller checks the other side against its own payment account rules.
    pub async fn manual_settlements_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        account: i64,
        amount: Money,
    ) -> Result<Vec<Entry>> {
        authorize_on(client, scope, company, VIEW).await?;
        let tenant = scope.tenant();
        let rows = client.query(&format!(
            "SELECT {ENTRY_COLUMNS} FROM finance_ledger_entries e
             WHERE e.tenant_id=$1 AND e.company_id=$2 AND e.owner_module IS NULL
               AND e.reverses_entry_id IS NULL AND NOT EXISTS (
                 SELECT 1 FROM finance_ledger_entries r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.reverses_entry_id=e.id)
               AND e.id IN (SELECT entry_id FROM finance_ledger_entry_lines
                            WHERE tenant_id=$1 AND company_id=$2 AND account_id=$3 AND debit=$4)
               AND (SELECT count(*) FROM finance_ledger_entry_lines
                    WHERE tenant_id=$1 AND company_id=$2 AND entry_id=e.id)=2
             ORDER BY entry_date DESC,id DESC"),
             &[&tenant,&company,&account,&amount.amount()]).await?;
        Ok(hydrate(client, tenant, company, rows).await?)
    }

    /// Check a list of previously linked journals in one read.
    pub async fn reversed_entry_ids_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        ids: &[i64],
    ) -> Result<BTreeSet<i64>> {
        authorize_on(client, scope, company, VIEW).await?;
        Ok(client
            .query(
                "SELECT reverses_entry_id FROM finance_ledger_entries
             WHERE tenant_id=$1 AND company_id=$2 AND reverses_entry_id=ANY($3)",
                &[&scope.tenant(), &company, &ids],
            )
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect())
    }
}
