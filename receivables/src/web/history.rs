//! Which changes the History of each Receivables page shows, and to whom. The rules
//! are `bilibi_finance_ledger::history`'s.
use super::PAGES;
use crate::{
    APPROVE_WRITE_OFFS, ISSUE, MANAGE_CUSTOMERS, MANAGE_DOCUMENTS, MANAGE_SETUP, POST_PAYMENTS,
    SUBMIT_WRITE_OFFS, VIEW,
};
use bilibi_authz::history::{HistorySet, Shows};
use bilibi_finance_ledger::history::{At, Changes, CompanyRecord, CompanySets, Part};

bilibi_authz::page_history!(
    "finance/receivables",
    PAGES,
    ["customers", "invoices", "receipts"],
    Shows::None("Each row opens a page that has a History.")
);
bilibi_authz::page_history!(
    "finance/receivables",
    PAGES,
    ["aging"],
    Shows::None("A report: sending a statement changes no saved record here.")
);
bilibi_authz::page_history!(
    "finance/receivables",
    PAGES,
    ["customer"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_receivables_customers",
            at: At::Current,
            view: VIEW,
            editors: &[MANAGE_CUSTOMERS],
            changes: Changes::Own(&["finance.receivables.customer"])
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/receivables",
    PAGES,
    ["invoice"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_receivables_documents",
            at: At::Current,
            view: VIEW,
            editors: &[
                MANAGE_DOCUMENTS,
                ISSUE,
                SUBMIT_WRITE_OFFS,
                APPROVE_WRITE_OFFS
            ],
            changes: Changes::Own(&["finance.receivables.document"])
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/receivables",
    PAGES,
    ["receipt"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_receivables_payments",
            at: At::Current,
            view: VIEW,
            editors: &[POST_PAYMENTS],
            changes: Changes::Parts(&[Part {
                kind: "finance.receivables.payment_reversal",
                title: "Reversal",
                name: &[],
                under: Some("payment_id"),
                appended: true
            }])
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/receivables",
    PAGES,
    ["deposit"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_receivables_prepayments",
            at: At::Current,
            view: VIEW,
            editors: &[POST_PAYMENTS],
            changes: Changes::Parts(&[
                Part {
                    kind: "finance.receivables.prepayment_allocation",
                    title: "Applied to invoices",
                    name: &[],
                    under: Some("prepayment_id"),
                    appended: true
                },
                Part {
                    kind: "finance.receivables.prepayment_reversal",
                    title: "Reversal",
                    name: &[],
                    under: Some("prepayment_id"),
                    appended: true
                }
            ])
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/receivables",
    PAGES,
    ["settings"],
    Shows::Owner {
        owner: &CompanySets {
            at: At::Current,
            view: VIEW,
            sets: &[
                HistorySet::new(
                    "finance.receivables.setup",
                    "Receivables settings",
                    &[],
                    &[MANAGE_SETUP]
                ),
                HistorySet::new(
                    "finance.receivables.series",
                    "Number series",
                    &["name"],
                    &[MANAGE_SETUP]
                ),
                HistorySet::new(
                    "finance.receivables.tax_code",
                    "Tax code",
                    &["name"],
                    &[MANAGE_SETUP]
                ),
                HistorySet::new(
                    "finance.receivables.cash_discount_term",
                    "Cash discount",
                    &["name"],
                    &[MANAGE_SETUP]
                )
            ]
        },
        query: &[],
    }
);
