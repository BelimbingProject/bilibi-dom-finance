//! Which changes the History of each Revaluation page shows, and to whom. The rules
//! are `bilibi_finance_ledger::history`'s.
use super::PAGES;
use crate::{MANAGE_SETTINGS, VIEW};
use bilibi_authz::history::{HistoryOwner, Reader, Shows, Trail};
use bilibi_database::Db;
use bilibi_finance_ledger::history::may_edit;
use bilibi_tenancy::{ProofFuture, Scope};
use std::collections::BTreeMap;

bilibi_authz::page_history!(
    "finance/revaluation",
    PAGES,
    ["run"],
    Shows::None("A posted run never changes; the page shows who posted it and when.")
);
bilibi_authz::page_history!(
    "finance/revaluation",
    PAGES,
    ["revaluations"],
    Shows::Owner {
        owner: &Accounts,
        query: &[],
    }
);

/// The gain and loss accounts chosen on the list. Their audited values do not
/// name the company, so its row does.
struct Accounts;
impl HistoryOwner for Accounts {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        _address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            let Some(company) = scope.current_company().map(|company| company.get()) else {
                return Ok(None);
            };
            let client = db.get().await?;
            if reader == Reader::Editor
                && !may_edit(&**client, scope, company, VIEW, &[MANAGE_SETTINGS]).await?
            {
                return Ok(None);
            }
            let saved = client
                .query_opt(
                    "SELECT id FROM finance_revaluation_settings WHERE tenant_id=$1 AND company_id=$2",
                    &[&scope.tenant(), &company],
                )
                .await?;
            // Record 0 when nothing is chosen yet: a History with no changes.
            let id = saved.map_or(0, |row| row.get::<_, i64>(0));
            Ok(Some(Trail::record(
                &["finance.revaluation.settings"],
                id.to_string(),
            )))
        })
    }
}
