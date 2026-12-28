//! The accounts the bill dialog offers on a line.
use super::Pages;
use crate::Document;
use bilibi_database::Db;
use bilibi_finance_ledger::{Account, AccountType};
use bilibi_tenancy::Scope;

#[derive(Default)]
pub(super) struct Offered {
    pub(super) choices: Vec<Account>,
    received: Vec<i64>,
}

impl Offered {
    /// An order line carries no inventory mapping key. Never guess between
    /// different receipt accounts or use a previous bill's unmapped account.
    pub(super) fn receipt_default(&self) -> Option<&Account> {
        let [id] = self.received.as_slice() else {
            return None;
        };
        self.choices.iter().find(|a| a.id == *id)
    }

    pub(super) fn expense_warning(&self, selected: &str) -> String {
        let Ok(id) = selected.parse::<i64>() else {
            return String::new();
        };
        if self.received.contains(&id)
            || !self
                .choices
                .iter()
                .any(|a| a.id == id && a.account_type == AccountType::Expense)
        {
            return String::new();
        }
        match self.receipt_default() {
            Some(a) => format!("Choose {} to avoid counting the cost twice.", a.name),
            None => "Check the goods receipt account to avoid counting the cost twice.".into(),
        }
    }
}

/// The postable accounts `settings::bill_line_account` allows. `source`, the
/// bill being corrected or noted, keeps the accounts it already uses.
pub(super) async fn offered(
    pages: &Pages,
    db: &mut Db,
    scope: &Scope,
    company: i64,
    source: Option<&Document>,
) -> Offered {
    let received = pages
        .ledger
        .goods_received_accounts(db, scope, company)
        .await
        .unwrap_or_default();
    let mut allowed = received.clone();
    allowed.extend(
        source
            .iter()
            .flat_map(|d| d.lines.iter().map(|l| l.account_id)),
    );
    let choices = pages
        .ledger
        .list_accounts(db, scope, company)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|a| {
            a.postable() && crate::settings::bill_line_account(a.id, a.account_type, &allowed)
        })
        .collect();
    Offered { choices, received }
}
