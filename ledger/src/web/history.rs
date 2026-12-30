//! Which changes the History of each ledger page shows, and to whom. The rules
//! are `crate::history`'s.
use super::PAGES;
use crate::history::{may_edit, rows, At, Changes, CompanyRecord, CompanySets, Part, LATEST};
use crate::{
    dates, ClosingAction, APPROVE_JOURNALS, LOCK_PERIODS, MANAGE_ACCOUNTS,
    MANAGE_CONTROLLED_BOOKKEEPING, MANAGE_DIMENSIONS, MANAGE_DUTY_SEPARATION,
    MANAGE_EXCHANGE_RATES, MANAGE_PERIODS, POST_ENTRIES, REOPEN_PERIODS, SUBMIT_JOURNALS, VIEW,
};
use bilibi_authz::history::{HistoryOwner, HistorySet, Reader, Shows, Trail, TrailSet};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::{ProofFuture, ReadClient, Scope};
use std::collections::BTreeMap;

bilibi_authz::page_history!(
    "finance/ledger",
    PAGES,
    ["books", "accounts", "journals", "dimensions", "contras"],
    Shows::None("Each row opens a page that has a History.")
);
bilibi_authz::page_history!(
    "finance/ledger",
    PAGES,
    ["opening"],
    Shows::None("The balances are saved as a journal, whose page has the History.")
);
bilibi_authz::page_history!(
    "finance/ledger",
    PAGES,
    ["trial"],
    Shows::None("A report: nothing is edited on this page.")
);
bilibi_authz::page_history!(
    "finance/ledger",
    PAGES,
    ["inventory_batch"],
    Shows::None("A posted batch never changes; the page links the journal entry it posted.")
);
bilibi_authz::page_history!(
    "finance/ledger",
    PAGES,
    ["book"],
    Shows::Owner {
        owner: &CompanySets {
            // The page is addressed by its company.
            at: At::Param("id"),
            view: VIEW,
            sets: &[
                HistorySet::new(
                    "finance.ledger.bookkeeping_change",
                    "Controlled bookkeeping",
                    &[],
                    &[MANAGE_CONTROLLED_BOOKKEEPING],
                )
                .overriding(),
                HistorySet::new(
                    "finance.ledger.duty_separation_change",
                    "Separation of duties",
                    &[],
                    &[MANAGE_DUTY_SEPARATION],
                )
                .overriding(),
            ],
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/ledger",
    PAGES,
    ["account", "group"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_ledger_accounts",
            at: At::Query("company"),
            view: VIEW,
            editors: &[MANAGE_ACCOUNTS],
            changes: Changes::Own(&["finance.ledger.account"]),
        },
        query: &["company"],
    }
);
bilibi_authz::page_history!(
    "finance/ledger",
    PAGES,
    ["journal"],
    Shows::Owner {
        // A posted entry (`/journals/entry-12`) has no number here and no
        // History: it never changes.
        owner: &CompanyRecord {
            table: "finance_ledger_journals",
            at: At::Current,
            view: VIEW,
            editors: &[SUBMIT_JOURNALS, APPROVE_JOURNALS],
            changes: Changes::Parts(&[Part {
                kind: "finance.ledger.journal_event",
                title: "Journal",
                name: &["event"],
                under: Some("journal_id"),
                appended: true,
            }]),
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/ledger",
    PAGES,
    ["dimension"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_ledger_dimensions",
            at: At::Current,
            view: VIEW,
            editors: &[MANAGE_DIMENSIONS],
            changes: Changes::Parts(&[
                Part {
                    kind: "finance.ledger.dimension",
                    title: "Dimension",
                    name: &["name"],
                    under: None,
                    appended: false,
                },
                Part {
                    kind: "finance.ledger.dimension_value",
                    title: "Value",
                    name: &["name"],
                    under: Some("dimension_id"),
                    appended: false,
                },
                Part {
                    kind: "finance.ledger.dimension_rule",
                    title: "Account rule",
                    name: &[],
                    under: Some("dimension_id"),
                    appended: false,
                },
            ]),
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/ledger",
    PAGES,
    ["inventory"],
    Shows::Owner {
        owner: &CompanySets {
            at: At::Current,
            view: VIEW,
            sets: &[HistorySet::new(
                "finance.ledger.inventory_mapping_change",
                "Account mapping",
                &["account_role", "counterpart_role"],
                &[MANAGE_ACCOUNTS],
            )
            .overriding()],
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/ledger",
    PAGES,
    ["contra"],
    Shows::Owner {
        owner: &CompanyRecord {
            table: "finance_ledger_contras",
            at: At::Current,
            view: VIEW,
            editors: &[POST_ENTRIES],
            changes: Changes::Parts(&[Part {
                kind: "finance.ledger.contra_reversal",
                title: "Reversal",
                name: &[],
                under: Some("contra_id"),
                appended: true,
            }]),
        },
        query: &[],
    }
);
bilibi_authz::page_history!(
    "finance/ledger",
    PAGES,
    ["exchange_rates"],
    Shows::Owner {
        owner: &RateTypes,
        query: &[]
    }
);
bilibi_authz::page_history!(
    "finance/ledger",
    PAGES,
    ["years"],
    Shows::Owner {
        owner: &Closings,
        query: &["company"]
    }
);

/// The rate types edited in place. A rate itself never changes: a newer one
/// supersedes it, and each rate's row opens that list.
struct RateTypes;
impl HistoryOwner for RateTypes {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        _address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            let Some(company) = super::Pages::company(scope) else {
                return Ok(None);
            };
            let client = db.get().await?;
            if reader == Reader::Editor
                && !may_edit(&**client, scope, company, VIEW, &[MANAGE_EXCHANGE_RATES]).await?
            {
                return Ok(None);
            }
            // The audited values do not name the company, so its rows do.
            let sets = client
                .query(
                    "SELECT id,name FROM finance_ledger_exchange_rate_types \
                     WHERE tenant_id=$1 AND company_id=$2",
                    &[&scope.tenant(), &company],
                )
                .await?
                .iter()
                .map(|row| {
                    TrailSet::new(
                        "finance.ledger.exchange_rate_type",
                        row.get::<_, String>(1),
                        &[],
                    )
                    .of(row.get::<_, i64>(0))
                })
                .collect();
            Ok(rows("finance.ledger.exchange_rate_type", sets))
        })
    }
}

const PERIOD_KEYS: &[&str] = &[MANAGE_PERIODS, REOPEN_PERIODS, LOCK_PERIODS];

/// What closed, reopened or locked a month or a year, in every company the
/// page lists where the reader may do it.
struct Closings;
impl HistoryOwner for Closings {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            let client = db.get().await?;
            let mut companies = Vec::new();
            for (id, name) in listed(&**client, scope, address).await? {
                if reader == Reader::Auditor
                    || may_edit(&**client, scope, id, VIEW, PERIOD_KEYS).await?
                {
                    companies.push((id, name));
                }
            }
            if companies.is_empty() {
                return Ok(None);
            }
            let ids: Vec<i64> = companies.iter().map(|(id, _)| *id).collect();
            let sets = client
                .query(
                    "SELECT e.id,e.company_id,e.action,p.start_date::text,\
                     y.start_date::text,y.end_date::text \
                     FROM finance_ledger_closing_events e \
                     JOIN finance_ledger_fiscal_years y ON y.id=e.fiscal_year_id \
                     LEFT JOIN finance_ledger_periods p ON p.id=e.period_id \
                     WHERE e.tenant_id=$1 AND e.company_id=ANY($2) ORDER BY e.id DESC LIMIT $3",
                    &[&scope.tenant(), &ids, &LATEST],
                )
                .await?
                .iter()
                .map(|row| {
                    let company: i64 = row.get(1);
                    let of = companies
                        .iter()
                        .find(|(id, _)| companies.len() > 1 && *id == company)
                        .map(|(_, name)| name.as_str());
                    let title = closing_title(row, of)?;
                    Ok(TrailSet::new("finance.ledger.closing_event", title, &[])
                        .of(row.get::<_, i64>(0))
                        .overriding())
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(rows("finance.ledger.closing_event", sets))
        })
    }
}

/// "January 2026 closed", after the company's name when the page lists more
/// than one.
fn closing_title(row: &tokio_postgres::Row, company: Option<&str>) -> Result<String> {
    let action = match ClosingAction::parse(row.get(2)).ok_or(Error::Internal)? {
        ClosingAction::Close => "closed",
        ClosingAction::Reopen => "reopened",
        ClosingAction::Lock => "locked",
    };
    let months = match row.get::<_, Option<String>>(3) {
        Some(start) => dates::month(
            start
                .parse::<jiff::civil::Date>()
                .map_err(|_| Error::Internal)?,
        ),
        None => dates::months_text(row.get(4), row.get(5)),
    };
    Ok(match company {
        Some(company) => format!("{company} · {months} {action}"),
        None => format!("{months} {action}"),
    })
}

/// The companies the fiscal years page lists at this address (`Years::listed`).
async fn listed(
    client: &dyn ReadClient,
    scope: &Scope,
    address: &BTreeMap<String, String>,
) -> Result<Vec<(i64, String)>> {
    let mut companies: Vec<(i64, String)> = bilibi_company::work_companies(client, scope, &[VIEW])
        .await?
        .into_iter()
        .map(|company| (company.id.get(), company.name))
        .collect();
    let picked = address.get("company").map(String::as_str);
    if picked == Some("all") {
        return Ok(companies);
    }
    match picked.and_then(|id| id.parse::<i64>().ok()) {
        Some(id) => companies.retain(|company| company.0 == id),
        None => {
            let current = super::Pages::company(scope);
            if companies.iter().any(|company| Some(company.0) == current) {
                companies.retain(|company| Some(company.0) == current);
            }
        }
    }
    Ok(companies)
}
