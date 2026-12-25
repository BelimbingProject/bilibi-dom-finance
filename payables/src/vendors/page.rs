//! The Suppliers list's read: one page of the company's suppliers, searched and
//! sorted by the code and name Core keeps, with everything a row shows. The
//! number of reads is the same for ten suppliers and for ten thousand: every
//! supplier's name comes in one read, and facts, addresses and relationships
//! only for the suppliers on the page.
use crate::party_sync::{shared, LinkedParty};
use crate::{invalid, vendors, Payables, Result, Vendor};
use bilibi_agent_api::OperationClient;
use bilibi_database::Error;
use bilibi_finance_ledger::{
    party_billing_lines, related_parties, ListPage, ListRequest, PartyLinks, PartyRef,
};
use bilibi_party::{CalendarDate, PartyId};
use bilibi_tenancy::Scope;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;

/// One supplier, holding only what the Suppliers list shows the same reader: a
/// payables vendor, or a party that is a supplier in Companies and has no
/// payables record yet, with its code, name and link (kind and id) alone.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Supplier {
    pub vendor: Option<Vendor>,
    pub linked_party: Option<LinkedParty>,
    /// The vendor's billing address as of the day asked, one line per entry;
    /// `None` when the reader may not see addresses, and always `None` for a
    /// `linked_party`.
    pub billing_address: Option<Vec<String>>,
    /// Whether Companies records the party as this company's supplier;
    /// `None` when the reader may not see company relationships, and always
    /// `None` for a `linked_party`.
    pub recorded_in_companies: Option<bool>,
}

enum Found {
    Vendor(i64),
    Linked(LinkedParty),
}

impl Payables {
    pub(crate) async fn page_vendors_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        list: &ListRequest,
        as_of: &CalendarDate,
    ) -> Result<ListPage<Supplier>> {
        let links = PartyLinks::new(&self.parties);
        let mut refs: Vec<(i64, PartyRef)> = Vec::new();
        for row in c
            .query(
                "SELECT id, record_kind, record_id FROM finance_payables_vendors WHERE tenant_id=$1 AND company_id=$2",
                &[&s.tenant(), &company],
            )
            .await?
        {
            refs.push((row.get(0), vendors::party(row.get(1), row.get(2))?));
        }
        let parties: Vec<PartyRef> = refs.iter().map(|(_, party)| party.clone()).collect();
        let names = links.identities(c, s, &parties).await?;
        let needle = list.search.to_lowercase();
        let mut found: Vec<(String, String, Found)> = refs
            .into_iter()
            .map(|(id, party)| {
                let named = names.get(&party).ok_or_else(|| {
                    invalid("record_id", "the linked Core party is not available")
                })?;
                Ok((named.code.clone(), named.name.clone(), Found::Vendor(id)))
            })
            .collect::<Result<_>>()?;
        found.extend(
            shared(c, s.tenant(), company)
                .await?
                .into_iter()
                .map(|party| (party.code.clone(), party.name.clone(), Found::Linked(party))),
        );
        found.retain(|(code, name, _)| {
            code.to_lowercase().contains(&needle) || name.to_lowercase().contains(&needle)
        });
        found.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));

        let total = found.len() as i64;
        let (page, skip) = list.window(total);
        let shown: Vec<Found> = found
            .into_iter()
            .skip(skip as usize)
            .take(list.page_size as usize)
            .map(|(_, _, found)| found)
            .collect();
        let ids: Vec<i64> = shown
            .iter()
            .filter_map(|found| match found {
                Found::Vendor(id) => Some(*id),
                Found::Linked(_) => None,
            })
            .collect();
        let vendors = self.vendors_by_id(c, s, company, &ids).await?;
        let parties: Vec<PartyRef> = vendors
            .iter()
            .map(|vendor| (vendor.party.kind.clone(), vendor.party.id))
            .collect();
        let related = related_parties(c, s, company, &parties, "vendor").await?;
        let addresses = Addresses::read(c, s, &vendors, as_of).await?;
        let mut vendors: HashMap<i64, Vendor> = vendors
            .into_iter()
            .map(|vendor| (vendor.id, vendor))
            .collect();
        let records = shown
            .into_iter()
            .filter_map(|found| match found {
                Found::Linked(party) => Some(Supplier {
                    vendor: None,
                    linked_party: Some(party),
                    billing_address: None,
                    recorded_in_companies: None,
                }),
                Found::Vendor(id) => {
                    let vendor = vendors.remove(&id)?;
                    let party = (vendor.party.kind.clone(), vendor.party.id);
                    Some(Supplier {
                        billing_address: addresses.of(&party),
                        recorded_in_companies: related
                            .as_ref()
                            .map(|related| related.contains_key(&party)),
                        linked_party: None,
                        vendor: Some(vendor),
                    })
                }
            })
            .collect();
        Ok(ListPage {
            records,
            total,
            page,
            page_size: list.page_size,
        })
    }
}

/// The billing addresses of a page's parties. Companies and people are read
/// apart: a reader may see the addresses of one kind and not the other.
struct Addresses {
    lines: HashMap<PartyRef, Vec<String>>,
    hidden: Vec<&'static str>,
}

impl Addresses {
    async fn read(
        c: &dyn OperationClient,
        s: &Scope,
        vendors: &[Vendor],
        as_of: &CalendarDate,
    ) -> Result<Self> {
        let mut read = Self {
            lines: HashMap::new(),
            hidden: Vec::new(),
        };
        for kind in ["company", "person"] {
            let owners = vendors
                .iter()
                .filter(|vendor| vendor.party.kind == kind)
                .map(|vendor| vendor.party.party_id())
                .collect::<bilibi_finance_ledger::Result<Vec<PartyId>>>()?;
            if owners.is_empty() {
                continue;
            }
            match bilibi_address::billing_addresses(c, s, &owners, as_of).await {
                Ok(found) => {
                    for address in found {
                        let id = match address.attachment.owner {
                            PartyId::Organisation(id) => id.get(),
                            PartyId::Person(id) => id.get(),
                        };
                        read.lines.insert(
                            (kind.to_owned(), id),
                            party_billing_lines(&json!([address]), as_of.as_str()),
                        );
                    }
                }
                Err(Error::Forbidden | Error::Unauthorized) => read.hidden.push(kind),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(read)
    }

    fn of(&self, party: &PartyRef) -> Option<Vec<String>> {
        (!self.hidden.contains(&party.0.as_str()))
            .then(|| self.lines.get(party).cloned().unwrap_or_default())
    }
}
