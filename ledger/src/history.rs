//! Who sees the History of a Finance page, for every Finance module.
//!
//! **A person who may change a company's records on a page sees its History.**
//! Each module declares its pages in its own `history.rs` with
//! `bilibi_authz::page_history!` (Bilibi `apps/base/authz/README.md`, "History
//! of a page") and answers with one of these owners. A Finance write is
//! decided for one company, so a plain list of permissions (`Shows::Sets`,
//! `Editors::AnyOf`) would open one company's changes to somebody who may only
//! work in another:
//!
//! - [`CompanyRecord`]: the page of one record.
//! - [`CompanySets`]: a page that edits a company's settings or lists in place.
//! - [`may_edit`], for an owner that has to read titles of its own.
//!
//! The address is request input. An owner takes the company from the session
//! or, on a page that shows several companies, from the address, and proves it
//! the way the page's own write does.
use bilibi_authz::history::{HistoryOwner, HistorySet, Reader, Trail, TrailSet};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::{ProofFuture, ReadClient, Scope};
use std::collections::BTreeMap;

/// The most changes an owner titles one by one: what a History panel lists,
/// and one more so that it can say there are older ones.
pub const LATEST: i64 = 51;

/// The audit kind of every saved setting.
const SETTINGS: &str = "base/settings";

/// Where a page's address says which company it shows.
#[derive(Clone, Copy, Debug)]
pub enum At {
    /// The session's current company.
    Current,
    /// The route parameter of this name.
    Param(&'static str),
    /// The query value of this name, else the current company. The page's
    /// declaration names it in `query`.
    Query(&'static str),
}

impl At {
    fn company(self, scope: &Scope, address: &BTreeMap<String, String>) -> Option<i64> {
        let current = || scope.current_company().map(|company| company.get());
        match self {
            Self::Current => current(),
            Self::Param(name) => number(address.get(name)),
            Self::Query(name) => match address.get(name) {
                Some(value) => number(Some(value)),
                None => current(),
            },
        }
    }
}

fn number(value: Option<&String>) -> Option<i64> {
    value?.parse().ok().filter(|id| *id > 0)
}

/// Whether the reader may change `company`'s records with one of `keys` now,
/// as the page's writes decide it: they open the page (`view`), hold a
/// permission for this company and work there, and the company is not archived.
/// Unlogged, because a refusal only leaves the History control out.
pub async fn may_edit(
    client: &dyn ReadClient,
    scope: &Scope,
    company: i64,
    view: &str,
    keys: &[&str],
) -> Result<bool> {
    if !(reaches(client, scope, company, &[view]).await?
        && reaches(client, scope, company, keys).await?)
    {
        return Ok(false);
    }
    writable(client, scope, company).await
}

async fn reaches(
    client: &dyn ReadClient,
    scope: &Scope,
    company: i64,
    keys: &[&str],
) -> Result<bool> {
    Ok(bilibi_company::work_companies(client, scope, keys)
        .await?
        .iter()
        .any(|desk| desk.id.get() == company))
}

async fn writable(client: &dyn ReadClient, scope: &Scope, company: i64) -> Result<bool> {
    use bilibi_company::WriteError;
    match bilibi_company::require_writable(client, scope, company, false).await {
        Ok(_) => Ok(true),
        Err(
            WriteError::NotFound
            | WriteError::Archived
            | WriteError::Access(Error::Forbidden | Error::NotFound),
        ) => Ok(false),
        Err(WriteError::Access(error)) => Err(error),
        Err(_) => Ok(false),
    }
}

/// The History of one record's page: a row of `table` in the company the page
/// opens for, whose id is the route parameter `id`.
pub struct CompanyRecord {
    /// The owner's own table; a constant, never input. It has `id`,
    /// `tenant_id` and `company_id`.
    pub table: &'static str,
    pub at: At,
    pub view: &'static str,
    pub editors: &'static [&'static str],
    pub changes: Changes,
}

/// Which changes a record's page lists.
pub enum Changes {
    /// The changes to the record's own row, by the audit's record index. Use
    /// it for a record a company has many of.
    Own(&'static [&'static str]),
    /// The record's row and the rows kept under it. The audit reads every
    /// change of these kinds in the tenant, so name only kinds that stay few.
    Parts(&'static [Part]),
}

/// One kind of row a record's page changes.
pub struct Part {
    pub kind: &'static str,
    pub title: &'static str,
    /// The audited values that name the row beside `title`.
    pub name: &'static [&'static str],
    /// The audited value that holds the record's id, or none for the record's
    /// own row.
    pub under: Option<&'static str>,
    /// Rows are only ever added, so each one is a change and not a new record.
    pub appended: bool,
}

impl HistoryOwner for CompanyRecord {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            let (Some(company), Some(id)) =
                (self.at.company(scope, address), number(address.get("id")))
            else {
                return Ok(None);
            };
            let client = db.get().await?;
            let kept = client
                .query_opt(
                    &format!(
                        "SELECT 1 FROM {} WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        self.table
                    ),
                    &[&scope.tenant(), &company, &id],
                )
                .await?
                .is_some();
            if !kept
                || (reader == Reader::Editor
                    && !may_edit(&**client, scope, company, self.view, self.editors).await?)
            {
                return Ok(None);
            }
            Ok(match self.changes {
                Changes::Own(kinds) => Some(Trail::record(kinds, id.to_string())),
                Changes::Parts(parts) => {
                    Trail::sets(parts.iter().map(|part| part.of(id)).collect())
                }
            })
        })
    }
}

impl Part {
    fn of(&self, id: i64) -> TrailSet {
        let set = TrailSet::new(self.kind, self.title, self.name);
        let set = match self.under {
            Some(field) => set.holding(field, id),
            None => set.of(id),
        };
        if self.appended {
            set.overriding()
        } else {
            set
        }
    }
}

/// The History of a page that edits a company's settings or lists in place:
/// each set to whoever may change it in that company.
///
/// A set's audited values name the company in `company_id`. A set of saved
/// settings (`base/settings`) names its setting in the filter's `key`.
pub struct CompanySets {
    pub at: At,
    pub view: &'static str,
    pub sets: &'static [HistorySet],
}

impl HistoryOwner for CompanySets {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            let Some(company) = self.at.company(scope, address) else {
                return Ok(None);
            };
            let client = db.get().await?;
            let mut seen = Vec::with_capacity(self.sets.len());
            // Neighbouring sets usually share their permission, asked once.
            let mut asked: Option<(&[&str], bool)> = None;
            for set in self.sets {
                let admitted = match asked {
                    _ if reader == Reader::Auditor => true,
                    Some((keys, answer)) if keys == set.editors => answer,
                    _ => may_edit(&**client, scope, company, self.view, set.editors).await?,
                };
                asked = Some((set.editors, admitted));
                if admitted {
                    seen.push(of_company(set, company));
                }
            }
            Ok(Trail::sets(seen))
        })
    }
}

fn of_company(set: &HistorySet, company: i64) -> TrailSet {
    let named = set.filter.iter().fold(
        TrailSet::new(set.kind, set.title, set.name),
        |set, (field, value)| set.holding(field, *value),
    );
    let mut owned = if set.kind == SETTINGS {
        named
            .holding("scope", "company")
            .holding("scope_id", company)
    } else {
        named.holding("company_id", company)
    };
    owned.overrides = set.overrides;
    owned
}

/// The History of the rows an owner titled one by one. With no row yet it
/// looks for record 0 of the kind `none`: the panel stays mounted and its
/// control appears with the first change, without a reload.
pub fn rows(none: &str, mut sets: Vec<TrailSet>) -> Option<Trail> {
    if sets.is_empty() {
        sets.push(TrailSet::new(none, "", &[]).of(0));
    }
    Trail::sets(sets)
}

/// The names of these accounts of a company ("Cash · 1000"), to title the
/// changes of a sibling's rows that only hold an account id. Call it once
/// [`may_edit`] has admitted the reader.
pub async fn account_names(
    client: &dyn ReadClient,
    scope: &Scope,
    company: i64,
    ids: &[i64],
) -> Result<BTreeMap<i64, String>> {
    Ok(client
        .query(
            "SELECT id,name,code FROM finance_ledger_accounts \
             WHERE tenant_id=$1 AND company_id=$2 AND id=ANY($3)",
            &[&scope.tenant(), &company, &ids],
        )
        .await?
        .iter()
        .map(|row| {
            let (name, code): (String, String) = (row.get(1), row.get(2));
            (row.get(0), format!("{name} · {code}"))
        })
        .collect())
}

/// The fiscal years of a company by their months ("January to December 2026"),
/// under the same rule as [`account_names`].
pub async fn year_names(
    client: &dyn ReadClient,
    scope: &Scope,
    company: i64,
) -> Result<BTreeMap<i64, String>> {
    Ok(client
        .query(
            "SELECT id,start_date::text,end_date::text FROM finance_ledger_fiscal_years \
             WHERE tenant_id=$1 AND company_id=$2",
            &[&scope.tenant(), &company],
        )
        .await?
        .iter()
        .map(|row| {
            (
                row.get(0),
                crate::dates::months_text(row.get(1), row.get(2)),
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_is_held_to_one_company() {
        const RATIOS: HistorySet = HistorySet::new(SETTINGS, "Ratios", &[], &["finance.x"])
            .holding(&[("key", "finance.reports.ratio_rows")]);
        const CODES: HistorySet =
            HistorySet::new("finance.x.code", "Tax code", &["code"], &["finance.x"]).overriding();

        let ratios = of_company(&RATIOS, 7);
        assert_eq!(ratios.filter["scope"], "company");
        assert_eq!(ratios.filter["scope_id"], 7);
        assert_eq!(ratios.filter["key"], "finance.reports.ratio_rows");
        assert!(!ratios.filter.contains_key("company_id"));

        let codes = of_company(&CODES, 7);
        assert_eq!(codes.filter["company_id"], 7);
        assert!(codes.overrides);
    }
}
