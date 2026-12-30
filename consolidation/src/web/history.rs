//! Which changes the History of each Consolidation page shows, and to whom.
//!
//! A group belongs to the tenant, not to one company, so its permissions open
//! every group and no company decides (unlike `bilibi_finance_ledger::history`).
use super::PAGES;
use crate::{APPROVE, MANAGE, VIEW};
use bilibi_authz::history::{holds_any, HistoryOwner, Reader, Shows, Trail, TrailSet};
use bilibi_database::{Db, Result};
use bilibi_finance_ledger::history::LATEST;
use bilibi_tenancy::{ProofFuture, Scope};
use std::collections::BTreeMap;

const GROUP: &str = "finance.consolidation.group";
const MEMBER: &str = "finance.consolidation.member";
const TEMPLATE: &str = "finance.consolidation.template";
const ENTRY: &str = "finance.consolidation.entry";

bilibi_authz::page_history!(
    "finance/consolidation",
    PAGES,
    ["groups"],
    Shows::Owner {
        owner: &Groups,
        query: &[]
    }
);
bilibi_authz::page_history!(
    "finance/consolidation",
    PAGES,
    ["eliminations"],
    Shows::Owner {
        owner: &Eliminations,
        query: &[]
    }
);
bilibi_authz::page_history!(
    "finance/consolidation",
    PAGES,
    ["intercompany"],
    Shows::None("A report: nothing is edited on this page.")
);

/// Whether the reader opens the page and may do what `key` allows on it.
async fn may(db: &Db, scope: &Scope, reader: Reader, key: &str) -> Result<bool> {
    Ok(reader == Reader::Auditor
        || (holds_any(db, scope, &[VIEW]).await? && holds_any(db, scope, &[key]).await?))
}

/// The groups and their members, each member headed by its company.
struct Groups;
impl HistoryOwner for Groups {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        _address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            if !may(db, scope, reader, MANAGE).await? {
                return Ok(None);
            }
            let client = db.get().await?;
            let mut sets: Vec<TrailSet> =
                crate::store::members_changed_last(&**client, scope.tenant(), LATEST)
                    .await?
                    .into_iter()
                    .map(|(id, group, company)| {
                        TrailSet::new(MEMBER, format!("{group} · {company}"), &[]).of(id)
                    })
                    .collect();
            // A removed member has no row left to take a name from.
            sets.push(TrailSet::new(MEMBER, "Member company", &[]));
            sets.push(TrailSet::new(GROUP, "Group", &["name"]));
            Ok(Trail::sets(sets))
        })
    }
}

/// One group's elimination templates and entries.
struct Eliminations;
impl HistoryOwner for Eliminations {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            let Some(group) = address.get("id").and_then(|id| id.parse::<i64>().ok()) else {
                return Ok(None);
            };
            let templates = may(db, scope, reader, MANAGE).await?;
            let entries = templates || may(db, scope, reader, APPROVE).await?;
            let client = db.get().await?;
            // Book 0 until one is opened: nothing to list yet.
            let book = client
                .query_opt(
                    "SELECT g.id,b.id FROM finance_consolidation_groups g \
                     LEFT JOIN finance_consolidation_books b \
                       ON b.tenant_id=g.tenant_id AND b.group_id=g.id \
                     WHERE g.tenant_id=$1 AND g.id=$2",
                    &[&scope.tenant(), &group],
                )
                .await?;
            let Some(book) = book.map(|row| row.get::<_, Option<i64>>(1).unwrap_or(0)) else {
                return Ok(None);
            };
            let mut sets = Vec::new();
            if templates {
                sets.push(TrailSet::new(TEMPLATE, "Template", &["name"]).holding("book_id", book));
            }
            if entries {
                sets.push(
                    TrailSet::new(ENTRY, "Entry", &["period", "description"])
                        .holding("book_id", book),
                );
            }
            Ok(Trail::sets(sets))
        })
    }
}
