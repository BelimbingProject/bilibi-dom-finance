//! The income account unrealized gains post to, and the expense account
//! unrealized losses post to. Both are chosen before a run can be posted.
use crate::{invalid, store, Result, Revaluation, RevaluationError};
use bilibi_company::WriteError;
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::{Account, AccountType, FieldError};
use bilibi_tenancy::Scope;

pub(crate) fn account_errors(accounts: &[Account], gain: i64, loss: i64) -> Vec<FieldError> {
    let mut errors = Vec::new();
    let gain_account = accounts.iter().find(|account| account.id == gain);
    let loss_account = accounts.iter().find(|account| account.id == loss);
    if !gain_account
        .is_some_and(|account| account.postable() && account.account_type == AccountType::Income)
    {
        errors.push(FieldError::new(
            "gain_account_id",
            "Choose an income account for unrealized gains.",
        ));
    }
    if !loss_account
        .is_some_and(|account| account.postable() && account.account_type == AccountType::Expense)
    {
        errors.push(FieldError::new(
            "loss_account_id",
            "Choose an expense account for unrealized losses.",
        ));
    }
    if gain == loss {
        errors.push(FieldError::new(
            "loss_account_id",
            "Choose a different expense account for unrealized losses.",
        ));
    }
    errors
}

pub(crate) async fn save(
    revaluation: &Revaluation,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    gain_account_id: i64,
    loss_account_id: i64,
) -> Result<store::Settings> {
    company_lock(tx.sql(), scope, company_id).await?;
    let accounts = revaluation
        .ledger
        .list_accounts_on(tx.sql(), scope, company_id)
        .await?;
    let errors = account_errors(&accounts, gain_account_id, loss_account_id);
    if !errors.is_empty() {
        return Err(RevaluationError::Invalid(errors));
    }
    let previous = store::settings(tx.sql(), scope.tenant(), company_id).await?;
    let (saved, change) = store::save_settings(
        tx.sql(),
        scope.tenant(),
        company_id,
        gain_account_id,
        loss_account_id,
        scope.user(),
        scope.impersonator().map(|actor| actor.user()),
        previous,
    )
    .await?;
    tx.record(change).await?;
    Ok(saved)
}

pub(crate) async fn company_lock(
    client: &impl bilibi_tenancy::ProofClient,
    scope: &Scope,
    company_id: i64,
) -> Result<()> {
    bilibi_company::require_writable(client, scope, company_id, true)
        .await
        .map(|_| ())
        .map_err(|error| match error {
            WriteError::NotFound => RevaluationError::CompanyNotFound,
            WriteError::Archived => RevaluationError::CompanyArchived,
            WriteError::Access(error) => match error {
                Error::Forbidden | Error::Unauthorized => RevaluationError::Unauthorized,
                other => RevaluationError::Failed(other),
            },
            WriteError::InUse | WriteError::Stale | WriteError::Invalid(_) => invalid(
                "base",
                "Nothing was changed. Reload the page and try again.",
            ),
        })
}
