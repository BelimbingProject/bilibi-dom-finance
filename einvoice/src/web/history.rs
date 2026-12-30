//! Which changes the History of each e-invoice page shows, and to whom. The
//! rules are `bilibi_finance_ledger::history`'s.
use super::{control, PAGES};
use crate::SETTINGS;
use bilibi_authz::history::{HistorySet, Shows};
use bilibi_finance_ledger::history::{At, CompanySets};

bilibi_authz::page_history!(
    "finance/einvoice",
    PAGES,
    ["index"],
    Shows::None("Each row opens a document, which lists every step it went through.")
);
bilibi_authz::page_history!(
    "finance/einvoice",
    PAGES,
    ["detail"],
    Shows::None("A sent document never changes; the page lists every step, who took it and when.")
);
bilibi_authz::page_history!(
    "finance/einvoice",
    control::SERVICE,
    ["consolidation"],
    Shows::None("The document does not exist until it is issued; its page then lists every step.")
);

/// One posting account, by its label on the page (`PostingAccount::label`).
const fn posting(title: &'static str, key: &'static [(&'static str, &'static str)]) -> HistorySet {
    HistorySet::new("base/settings", title, &[], &[SETTINGS]).holding(key)
}
bilibi_authz::page_history!(
    "finance/einvoice",
    control::SERVICE,
    ["setup"],
    Shows::Owner {
        // The posting accounts chosen on the page. The settings page it links
        // for everything else has a History of its own.
        owner: &CompanySets {
            at: At::Current,
            view: SETTINGS,
            sets: &[
                posting(
                    "Receivable account",
                    &[("key", "finance.einvoice.posting.receivable_account")]
                ),
                posting(
                    "Income account",
                    &[("key", "finance.einvoice.posting.revenue_account")]
                ),
                posting(
                    "Tax account",
                    &[("key", "finance.einvoice.posting.tax_account")]
                ),
                posting(
                    "Settlement account",
                    &[("key", "finance.einvoice.posting.settlement_account")]
                ),
                posting(
                    "Payable account",
                    &[("key", "finance.einvoice.posting.payable_account")]
                ),
                posting(
                    "Expense account",
                    &[("key", "finance.einvoice.posting.expense_account")]
                ),
                posting(
                    "Purchase tax account",
                    &[("key", "finance.einvoice.posting.purchase_tax_account")]
                ),
            ],
        },
        query: &[],
    }
);
