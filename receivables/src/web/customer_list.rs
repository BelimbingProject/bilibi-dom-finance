//! Every customer of the current company as a page holds them, for choices and
//! search. Core names one party per read, and its contacts cost several more,
//! so a page reads each customer's name once, a reload asks only for those
//! recorded since, and contacts are read only for the customers that need them.
use super::Pages;
use crate::Customer;
use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::HashSet;

const CONTRACT: &str = "finance.receivables.customer.list";

#[derive(Default)]
pub(super) struct CustomerList {
    company: Option<i64>,
    /// In identifier order, so the last one is where a reload continues.
    all: Vec<Customer>,
    /// Customers whose contacts are read; the others have code and name only.
    detailed: HashSet<i64>,
}

impl std::ops::Deref for CustomerList {
    type Target = [Customer];
    fn deref(&self) -> &[Customer] {
        &self.all
    }
}

impl CustomerList {
    /// Reads the customers recorded since the last call: all of them at first,
    /// and again after the current company changes.
    pub(super) async fn update(&mut self, pages: &Pages, db: &mut Db, scope: &Scope) -> Result<()> {
        let company = Pages::company(scope);
        if self.company != company {
            *self = Self {
                company,
                ..Self::default()
            };
        }
        let mut input = json!({"contacts": false});
        if let Some(last) = self.all.last() {
            input["after"] = json!(last.id);
        }
        let added = self.read(pages, db, scope, input).await?;
        self.all.extend(added);
        Ok(())
    }

    /// Has these customers read again the next time their facts are asked for.
    pub(super) fn forget(&mut self, ids: &[i64]) {
        for id in ids {
            self.detailed.remove(id);
        }
    }

    /// Reads one customer as it is now, for a form that picks them: the list
    /// is not read again while the page is open.
    pub(super) async fn reread(
        &mut self,
        pages: &Pages,
        db: &mut Db,
        scope: &Scope,
        id: i64,
    ) -> Result<()> {
        self.forget(&[id]);
        self.detail(pages, db, scope, &[id]).await
    }

    /// Reads the current terms, status and contacts of those not read yet.
    pub(super) async fn detail(
        &mut self,
        pages: &Pages,
        db: &mut Db,
        scope: &Scope,
        ids: &[i64],
    ) -> Result<()> {
        let missing: Vec<i64> = ids
            .iter()
            .copied()
            .filter(|id| !self.detailed.contains(id))
            .collect();
        for chunk in missing.chunks(100) {
            for customer in self
                .read(pages, db, scope, json!({"customer_ids": chunk}))
                .await?
            {
                if let Ok(at) = self.all.binary_search_by_key(&customer.id, |c| c.id) {
                    self.detailed.insert(customer.id);
                    self.all[at] = customer;
                }
            }
        }
        Ok(())
    }

    async fn read(
        &self,
        pages: &Pages,
        db: &mut Db,
        scope: &Scope,
        input: Value,
    ) -> Result<Vec<Customer>> {
        pages
            .read_all(db, scope, CONTRACT, input, ("after", "next_after_id"))
            .await
    }
}
