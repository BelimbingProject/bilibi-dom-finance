//! Which changes the History of each Reports page shows, and to whom. The
//! rules are `bilibi_finance_ledger::history`'s.
use crate::configuration::{
    CASH_FLOW_CLASSIFICATIONS, COMPARATIVE_LAYOUTS, RATIO_ROWS, SECTIONS, SHARE_COUNTS,
};
use crate::{conversion_page, setup_page, source_period_web, VIEW};
use bilibi_authz::history::{HistoryOwner, HistorySet, Reader, Shows, Trail, TrailSet};
use bilibi_database::Db;
use bilibi_finance_ledger::{
    history::{account_names, may_edit, year_names, At, CompanySets, LATEST},
    MANAGE_ACCOUNTS,
};
use bilibi_tenancy::{ProofFuture, Scope};
use std::collections::BTreeMap;

const PAGES: &str = "finance/reports.pages";
const BUDGET_LINE: &str = "finance.reports.budget_line";

const fn setting(title: &'static str, key: &'static [(&'static str, &'static str)]) -> HistorySet {
    HistorySet::new("base/settings", title, &[], &[MANAGE_ACCOUNTS]).holding(key)
}

bilibi_authz::page_history!(
    "finance/reports",
    PAGES,
    ["reports"],
    Shows::Owner {
        // The saved column layouts. An issued report never changes.
        owner: &CompanySets {
            at: At::Current,
            view: VIEW,
            sets: &[setting("Column layouts", &[("key", COMPARATIVE_LAYOUTS)])],
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/reports",
    PAGES,
    ["activity"],
    Shows::None("A report: nothing is edited on this page.")
);
bilibi_authz::page_history!(
    "finance/reports",
    PAGES,
    ["budgets"],
    Shows::Owner {
        owner: &Budgets,
        query: &[]
    }
);
bilibi_authz::page_history!(
    "finance/reports",
    "finance/reports.control-pages",
    ["approval-exceptions"],
    Shows::None("A review never changes; each row shows who reviewed it, when and why.")
);
bilibi_authz::page_history!(
    "finance/reports",
    "finance/reports.section-pages",
    ["sections"],
    Shows::Owner {
        owner: &CompanySets {
            at: At::Current,
            view: VIEW,
            sets: &[
                setting("Report sections", &[("key", SECTIONS)]),
                setting("Cash flow", &[("key", CASH_FLOW_CLASSIFICATIONS)]),
                setting("Ratios", &[("key", RATIO_ROWS)]),
                setting("Share counts", &[("key", SHARE_COUNTS)]),
            ],
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/reports",
    setup_page::PAGES,
    ["setup", "details"],
    Shows::None("Each area links to the page that edits it, where the History is.")
);
bilibi_authz::page_history!(
    "finance/reports",
    conversion_page::SERVICE,
    ["conversions", "conversion"],
    Shows::None("An issued report never changes; the page shows who issued and signed it.")
);
bilibi_authz::page_history!(
    "finance/reports",
    source_period_web::PAGES,
    ["list", "detail"],
    Shows::None("A kept schedule never changes; a correction is kept beside it with its reason.")
);

/// The current company's budget lines, each headed by its account and year.
struct Budgets;
impl HistoryOwner for Budgets {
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
                && !may_edit(&**client, scope, company, VIEW, &[MANAGE_ACCOUNTS]).await?
            {
                return Ok(None);
            }
            // The panel lists the latest changes, and each change moves its
            // line's `updated_at`, so these lines hold every one it can list.
            let lines: Vec<(i64, i64, i64)> = client
                .query(
                    "SELECT id,account_id,fiscal_year_id FROM finance_reports_budget_lines \
                     WHERE tenant_id=$1 AND company_id=$2 ORDER BY updated_at DESC,id DESC LIMIT $3",
                    &[&scope.tenant(), &company, &LATEST],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect();
            let accounts: Vec<i64> = lines.iter().map(|line| line.1).collect();
            let names = account_names(&**client, scope, company, &accounts).await?;
            let years = year_names(&**client, scope, company).await?;
            let mut sets: Vec<TrailSet> = lines
                .iter()
                .map(|(id, account, year)| {
                    let title = [names.get(account), years.get(year)]
                        .into_iter()
                        .flatten()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ");
                    TrailSet::new(BUDGET_LINE, title, &[]).of(id)
                })
                .collect();
            // A removed line has no row left to take a name from.
            sets.push(
                TrailSet::new(BUDGET_LINE, "Budget line", &[]).holding("company_id", company),
            );
            Ok(Trail::sets(sets))
        })
    }
}
