//! The audited write every ledger change holds: capability, then company lock.
use crate::{agent_operations, authorize, refusal, Ledger, LedgerError, Result};
use bilibi_company::WriteError;
use bilibi_database::{Error, MutationTransaction};
use bilibi_tenancy::Scope;

impl Ledger {
    /// Opens a Finance record owner's audited write, holding the company's
    /// row lock and rechecking its capabilities inside the transaction.
    /// The owner records every changed row and owns commit/rollback; ledger
    /// posting and reversal independently check their own capabilities.
    pub async fn write<'c>(
        &self,
        client: &'c mut tokio_postgres::Client,
        scope: &Scope,
        company_id: i64,
        capabilities: &[&str],
        action: &str,
    ) -> Result<MutationTransaction<'c>> {
        for capability in capabilities {
            authorize(&*client, scope, company_id, capability).await?;
        }
        let tx = self
            .mutations
            .begin(client, scope.mutation_context(action))
            .await?;
        lock(&tx, scope, company_id).await?;
        for capability in capabilities {
            authorize(tx.sql(), scope, company_id, capability).await?;
        }
        Ok(tx)
    }
}

/// A write inside a caller's own transaction: the capability and company
/// reach now, then the company's write lock on that transaction, tried and
/// never waited for. It is the lock `require_writable` takes (NO KEY UPDATE):
/// a no-op inside a write that holds it, and compatible with the KEY SHARE
/// every authorizer takes, where FOR UPDATE would refuse at random. A
/// competing writer answers `Conflict` (retryable). SKIP LOCKED, not NOWAIT:
/// a raised lock error would abort the caller's whole transaction.
pub(crate) async fn preview_lock(
    client: &dyn bilibi_agent_api::OperationClient,
    scope: &Scope,
    company_id: i64,
    capability: &str,
) -> Result<()> {
    agent_operations::authorize_on(client, scope, company_id, capability).await?;
    let Some(row) = client.query_opt("SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR NO KEY UPDATE SKIP LOCKED", &[&scope.tenant(), &company_id]).await? else {
        let live = client.query_opt("SELECT 1 FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL", &[&scope.tenant(), &company_id]).await?.is_some();
        return Err(if live {
            LedgerError::Failed(Error::Conflict)
        } else {
            LedgerError::CompanyNotFound
        });
    };
    if row.get::<_, String>(0) == "archived" {
        return Err(LedgerError::CompanyArchived);
    }
    Ok(())
}

pub(crate) async fn join(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    capability: &str,
) -> Result<()> {
    authorize(tx.sql(), scope, company_id, capability).await?;
    lock(tx, scope, company_id).await
}

/// Holds the company's row lock for the transaction (Bilimbi
/// `lock_writable_company/2`): an archived company is refused.
pub(crate) async fn lock(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
) -> Result<()> {
    bilibi_company::require_writable(tx.sql(), scope, company_id, true)
        .await
        .map(|_| ())
        .map_err(|error| match error {
            WriteError::NotFound => LedgerError::CompanyNotFound,
            WriteError::Archived => LedgerError::CompanyArchived,
            WriteError::Access(error) => refusal(error),
            WriteError::InUse | WriteError::Stale | WriteError::Invalid(_) => {
                LedgerError::Failed(Error::Internal)
            }
        })
}
