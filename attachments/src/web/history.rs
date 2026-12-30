//! Which changes the History of each Source documents page shows, and to whom. The rules
//! are `bilibi_finance_ledger::history`'s.
use super::PAGES;
use crate::{MANAGE_RETENTION, VIEW};
use bilibi_authz::history::{HistoryOwner, Reader, Shows, Trail, TrailSet};
use bilibi_database::Db;
use bilibi_finance_ledger::history::{may_edit, rows, LATEST};
use bilibi_tenancy::{ProofFuture, Scope};
use std::collections::BTreeMap;

bilibi_authz::page_history!(
    "finance/attachments",
    PAGES,
    ["index"],
    Shows::Owner {
        owner: &RetentionYears,
        query: &[],
    }
);

/// How long the company keeps files, set on the list. Its audited values do
/// not name the company, so its rows do.
struct RetentionYears;
impl HistoryOwner for RetentionYears {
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
                && !may_edit(&**client, scope, company, VIEW, &[MANAGE_RETENTION]).await?
            {
                return Ok(None);
            }
            let sets = client
                .query(
                    "SELECT id FROM finance_attachments_retention_changes \
                     WHERE tenant_id=$1 AND company_id=$2 ORDER BY id DESC LIMIT $3",
                    &[&scope.tenant(), &company, &LATEST],
                )
                .await?
                .iter()
                .map(|row| {
                    TrailSet::new("finance.attachments.retention_change", "Retention", &[])
                        .of(row.get::<_, i64>(0))
                        .overriding()
                })
                .collect();
            Ok(rows("finance.attachments.retention_change", sets))
        })
    }
}
