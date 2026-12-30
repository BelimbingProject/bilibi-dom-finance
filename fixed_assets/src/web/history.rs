//! Which changes the History of each Fixed assets page shows, and to whom. The rules
//! are `bilibi_finance_ledger::history`'s.
use super::PAGES;
use crate::{CONFIGURE, DISPOSE, REVERSE, VIEW, VOID};
use bilibi_authz::history::{HistorySet, Shows};
use bilibi_finance_ledger::history::{At, Changes, CompanyRecord, CompanySets, Part};

bilibi_authz::page_history!(
    "finance/fixed_assets",
    PAGES,
    ["register"],
    Shows::None("Each row opens a page that has a History.")
);
bilibi_authz::page_history!(
    "finance/fixed_assets",
    PAGES,
    ["runs"],
    Shows::None("A posted run never changes; the list shows each run and who reversed it.")
);
bilibi_authz::page_history!(
    "finance/fixed_assets",
    PAGES,
    ["categories"],
    Shows::Owner {
        owner: &CompanySets {
            at: At::Current,
            view: VIEW,
            sets: &[HistorySet::new(
                "finance.fixed-assets.category_revision",
                "Category",
                &["name"],
                &[CONFIGURE]
            )
            .overriding()]
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/fixed_assets",
    PAGES,
    ["asset"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_fixed_assets_assets",
            at: At::Current,
            view: VIEW,
            editors: &[DISPOSE, REVERSE, VOID],
            changes: Changes::Parts(&[Part {
                kind: "finance.fixed-assets.event",
                title: "Asset",
                name: &["action"],
                under: Some("asset_id"),
                appended: true
            }])
        },
        query: &[],
    }
);
