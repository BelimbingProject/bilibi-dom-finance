//! Which changes the History of each SST page shows, and to whom. The rules
//! are `bilibi_finance_ledger::history`'s.
use super::PAGES;
use crate::{AMEND_RETURNS, FINALISE_RETURNS, MANAGE_SETTINGS, PREPARE_RETURNS, VIEW};
use bilibi_authz::history::{HistorySet, Shows};
use bilibi_finance_ledger::history::{At, Changes, CompanyRecord, CompanySets, Part};

bilibi_authz::page_history!(
    "finance/sst",
    PAGES,
    ["returns"],
    Shows::None("Each row opens a page that has a History.")
);
bilibi_authz::page_history!(
    "finance/sst",
    PAGES,
    ["setup"],
    Shows::Owner {
        owner: &CompanySets {
            at: At::Current,
            view: VIEW,
            sets: &[
                HistorySet::new(
                    "finance.sst.registration",
                    "Registration",
                    &[],
                    &[MANAGE_SETTINGS]
                )
                .overriding(),
                HistorySet::new(
                    "finance.sst.mapping",
                    "Tax code",
                    &["tax_code"],
                    &[MANAGE_SETTINGS]
                )
                .overriding()
            ]
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/sst",
    PAGES,
    ["return"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_sst_returns",
            at: At::Current,
            view: VIEW,
            editors: &[PREPARE_RETURNS, FINALISE_RETURNS, AMEND_RETURNS],
            changes: Changes::Parts(&[
                Part {
                    kind: "finance.sst.return_event",
                    title: "Return",
                    name: &["action"],
                    under: Some("return_id"),
                    appended: true
                },
                Part {
                    kind: "finance.sst.return_filing",
                    title: "Filing",
                    name: &["filed_as"],
                    under: Some("return_id"),
                    appended: true
                },
                Part {
                    kind: "finance.sst.adjustment",
                    title: "Adjustment",
                    name: &["description"],
                    under: Some("return_id"),
                    appended: true
                }
            ])
        },
        query: &[],
    }
);
