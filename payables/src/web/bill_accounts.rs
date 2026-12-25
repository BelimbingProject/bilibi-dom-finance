//! The accounts the bill dialog offers on a line.
use super::Pages;
use crate::Document;
use bilibi_database::Db;
use bilibi_finance_ledger::Account;
use bilibi_tenancy::Scope;

/// The postable accounts `settings::bill_line_account` allows. `source`, the
/// bill being corrected or noted, keeps the accounts it already uses.
pub(super) async fn offered(
    pages: &Pages,
    db: &mut Db,
    scope: &Scope,
    company: i64,
    source: Option<&Document>,
) -> Vec<Account> {
    let mut received = pages
        .ledger
        .goods_received_accounts(db, scope, company)
        .await
        .unwrap_or_default();
    received.extend(
        source
            .iter()
            .flat_map(|d| d.lines.iter().map(|l| l.account_id)),
    );
    pages
        .ledger
        .list_accounts(db, scope, company)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|a| {
            a.postable() && crate::settings::bill_line_account(a.id, a.account_type, &received)
        })
        .collect()
}
