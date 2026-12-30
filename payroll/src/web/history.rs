//! Which changes the History of each Payroll posting page shows, and to whom. The rules
//! are `bilibi_finance_ledger::history`'s.
use crate::{MANAGE_SETTINGS, VIEW};
use bilibi_authz::history::{HistorySet, Shows};
use bilibi_finance_ledger::history::{At, CompanySets};

const PAGES: &str = "finance/payroll.pages";

bilibi_authz::page_history!(
    "finance/payroll",
    PAGES,
    ["postings"],
    Shows::None("A posting never changes; each row shows who posted or reversed it and when.")
);
bilibi_authz::page_history!(
    "finance/payroll",
    PAGES,
    ["setup"],
    Shows::Owner {
        owner: &CompanySets {
            at: At::Current,
            view: VIEW,
            sets: &[
                HistorySet::new(
                    "finance.payroll.settings",
                    "Payroll accounts",
                    &[],
                    &[MANAGE_SETTINGS]
                ),
                HistorySet::new(
                    "finance.payroll.mapping",
                    "Mapping",
                    &["code"],
                    &[MANAGE_SETTINGS]
                )
            ]
        },
        query: &[],
    }
);
