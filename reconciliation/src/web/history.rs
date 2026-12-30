//! Which changes the History of each Bank reconciliation page shows, and to whom. The rules
//! are `bilibi_finance_ledger::history`'s.
use super::PAGES;
use crate::{FINALISE_RECONCILIATIONS, MANAGE_BANK_ACCOUNTS, MANAGE_RECONCILIATIONS, VIEW};
use bilibi_authz::history::{HistorySet, Shows};
use bilibi_finance_ledger::history::{At, Changes, CompanyRecord, CompanySets, Part};

bilibi_authz::page_history!(
    "finance/reconciliation",
    PAGES,
    ["matching"],
    Shows::None("The page lists every standing match; a match is added or removed, never edited.")
);
bilibi_authz::page_history!(
    "finance/reconciliation",
    PAGES,
    ["index"],
    Shows::Owner {
        owner: &CompanySets {
            at: At::Current,
            view: VIEW,
            sets: &[HistorySet::new(
                "finance.reconciliation.bank_account",
                "Bank account",
                &["name"],
                &[MANAGE_BANK_ACCOUNTS]
            )]
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/reconciliation",
    PAGES,
    ["account"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_reconciliation_bank_accounts",
            at: At::Current,
            view: VIEW,
            editors: &[MANAGE_BANK_ACCOUNTS],
            changes: Changes::Own(&["finance.reconciliation.bank_account"])
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/reconciliation",
    PAGES,
    ["reconciliation"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_reconciliation_reconciliations",
            at: At::Current,
            view: VIEW,
            editors: &[MANAGE_RECONCILIATIONS, FINALISE_RECONCILIATIONS],
            changes: Changes::Parts(&[Part {
                kind: "finance.reconciliation.reconciliation_event",
                title: "Reconciliation",
                name: &["action"],
                under: Some("reconciliation_id"),
                appended: true
            }])
        },
        query: &[],
    }
);
