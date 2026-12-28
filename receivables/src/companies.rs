//! Permanent Core party links and issue-time facts for Receivables, mirroring
//! Bilimbi's customer seam without a second source of party identity or code.
use crate::{invalid, store, Customer, Receivables, Result};
use bilibi_agent_api::OperationClient;
use bilibi_company::RelationshipRole;
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::{PartyFacts, PartyLinks};
use bilibi_party::{
    CalendarDate, EffectiveDates, OrganisationId, PartyId, PersonId, RelationshipInput,
};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) fn reference(row: &Value) -> Result<(&str, i64)> {
    Ok((
        row["record_kind"].as_str().ok_or(Error::Invalid)?,
        row["record_id"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or(Error::Invalid)?,
    ))
}
fn target_id(kind: &str, id: i64) -> Result<PartyId> {
    match kind {
        "company" => Ok(PartyId::Organisation(
            OrganisationId::new(id).map_err(|_| Error::Invalid)?,
        )),
        "person" => Ok(PartyId::Person(
            PersonId::new(id).map_err(|_| Error::Invalid)?,
        )),
        _ => Err(invalid("record_kind", "must be company or person")),
    }
}
fn organisation(id: i64) -> Result<OrganisationId> {
    OrganisationId::new(id).map_err(|_| Error::Invalid.into())
}
fn with_party(mut row: Value, party: PartyFacts) -> Result<Customer> {
    row["code"] = json!(party.code);
    row["name"] = json!(party.name);
    row["party"] = json!(party);
    Ok(store::decode(row)?)
}
#[derive(serde::Serialize)]
pub(super) struct Target {
    pub kind: String,
    pub id: Option<i64>,
    pub party: Option<PartyFacts>,
    pub creation: Option<Value>,
    pub relationship: Value,
}
impl Receivables {
    pub(crate) async fn customer(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        row: Value,
    ) -> Result<Customer> {
        let (kind, id) = reference(&row)?;
        let party = PartyLinks::new(&self.parties)
            .summary(client, scope, kind, id)
            .await?;
        with_party(row, party)
    }
    /// Customer rows with their Core parties, in a fixed number of reads.
    /// Without `contacts` a party has its code, name and status only.
    pub(crate) async fn customers(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        rows: Vec<Value>,
        contacts: bool,
    ) -> Result<Vec<Customer>> {
        let parties = rows
            .iter()
            .map(|row| reference(row).map(|(kind, id)| (kind.to_owned(), id)))
            .collect::<Result<Vec<_>>>()?;
        let facts = PartyLinks::new(&self.parties)
            .summaries(client, scope, &parties, contacts)
            .await?;
        rows.into_iter()
            .zip(&parties)
            .map(|(row, party)| {
                let party = facts.get(party).cloned().ok_or_else(|| {
                    invalid("record_id", "the linked Core party is not available")
                })?;
                with_party(row, party)
            })
            .collect()
    }
    /// The saved Core code and name of each of these customers, by customer
    /// ID. A customer whose Core record is gone is left out.
    pub(crate) async fn customer_names(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        ids: &[i64],
    ) -> Result<HashMap<i64, (String, String)>> {
        let rows = client
            .query(
                "SELECT id,record_kind,record_id FROM finance_receivables_customers WHERE tenant_id=$1 AND company_id=$2 AND id=ANY($3)",
                &[&scope.tenant(), &company, &ids],
            )
            .await?;
        let mut customers = Vec::with_capacity(rows.len());
        for row in rows {
            let record: String = row.get(2);
            let record: i64 = record.parse().map_err(|_| Error::Invalid)?;
            customers.push((row.get(0), (row.get(1), record)));
        }
        let parties: Vec<_> = customers.iter().map(|(_, party)| party.clone()).collect();
        let named = PartyLinks::new(&self.parties)
            .identities(client, scope, &parties)
            .await?;
        Ok(customers
            .into_iter()
            .filter_map(|(id, party)| {
                let party = named.get(&party)?;
                Some((id, (party.code.clone(), party.name.clone())))
            })
            .collect())
    }
    /// The customers with a record in `table` whose code or name contains
    /// `search`, for a list searched in the database: code and name are
    /// Core's, so SQL cannot match them itself.
    pub(crate) async fn customers_named(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        table: &'static str,
        search: &str,
    ) -> Result<Vec<i64>> {
        let needle = search.to_lowercase();
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = client
            .query(
                &format!("SELECT c.id FROM finance_receivables_customers c WHERE c.tenant_id=$1 AND c.company_id=$2 AND EXISTS(SELECT 1 FROM {table} r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.customer_id=c.id)"),
                &[&scope.tenant(), &company],
            )
            .await?
            .iter()
            .map(|row| row.get(0))
            .collect();
        Ok(self
            .customer_names(client, scope, company, &ids)
            .await?
            .into_iter()
            .filter(|(_, (code, name))| {
                code.to_lowercase().contains(&needle) || name.to_lowercase().contains(&needle)
            })
            .map(|(id, _)| id)
            .collect())
    }
    /// The customers whose Core email or phone contains `search`, in ID order.
    pub(crate) async fn customers_by_contact(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        search: &str,
    ) -> Result<Vec<i64>> {
        let rows = client
            .query(
                "SELECT id,record_kind,record_id FROM finance_receivables_customers WHERE tenant_id=$1 AND company_id=$2 ORDER BY id",
                &[&scope.tenant(), &company],
            )
            .await?;
        let mut customers = Vec::with_capacity(rows.len());
        for row in rows {
            let record: String = row.get(2);
            let record: i64 = record.parse().map_err(|_| Error::Invalid)?;
            customers.push((row.get::<_, i64>(0), (row.get::<_, String>(1), record)));
        }
        let parties: Vec<_> = customers.iter().map(|(_, party)| party.clone()).collect();
        let found = PartyLinks::new(&self.parties)
            .contact_matches(client, scope, &parties, search)
            .await?;
        Ok(customers
            .into_iter()
            .filter(|(_, party)| found.contains(party))
            .map(|(id, _)| id)
            .collect())
    }
    pub(crate) async fn frozen_party(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        party: &PartyFacts,
        date: &CalendarDate,
    ) -> Result<Value> {
        let mut frozen = PartyLinks::new(&self.parties)
            .frozen_party(client, scope, &party.kind, party.id, "customer_id", true)
            .await?;
        let address = bilibi_address::billing_address(client, scope, party.party_id()?, date)
            .await
            .map_err(|e| match e {
                Error::Forbidden => invalid(
                    "customer_id",
                    "needs Addresses view permission to copy the billing address onto the document",
                ),
                other => other.into(),
            })?
            .map(|a| a.address.address);
        for (field, value) in [
            ("line1", address.as_ref().and_then(|a| a.line1.clone())),
            ("line2", address.as_ref().and_then(|a| a.line2.clone())),
            ("line3", address.as_ref().and_then(|a| a.line3.clone())),
            (
                "locality",
                address.as_ref().and_then(|a| a.locality.clone()),
            ),
            (
                "postcode",
                address.as_ref().and_then(|a| a.postcode.clone()),
            ),
            (
                "admin1_code",
                address.as_ref().and_then(|a| a.admin1_code.clone()),
            ),
            (
                "country_iso",
                address.as_ref().and_then(|a| a.country_iso.clone()),
            ),
        ] {
            frozen[format!("party_{field}")] = json!(value);
        }
        Ok(frozen)
    }
    /// A new invoice goes only to a customer that is active in Finance and
    /// whose Core company or person is active; every other status is refused
    /// by name. Credit notes, receipts and reversals do not ask.
    pub(crate) fn invoiceable(customer: &Customer) -> Result<()> {
        let (what, status) = if !customer.active {
            ("customer", "inactive")
        } else if !customer.party.active() {
            (
                match customer.party.kind.as_str() {
                    "person" => "person",
                    _ => "company",
                },
                customer.party.status.as_str(),
            )
        } else {
            return Ok(());
        };
        Err(invalid(
            "customer_id",
            format!("This {what} is {status}, so it cannot be invoiced"),
        ))
    }
    /// Without Companies view the role read is refused as a raw `Forbidden`,
    /// which the live transport treats as fatal; name it instead.
    async fn customer_role(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
    ) -> Result<RelationshipRole> {
        bilibi_company::relationship_role_by_code(client, scope, "customer")
            .await
            .map_err(|e| match e {
                Error::Forbidden => invalid(
                    "base",
                    "needs Companies view permission to check the customer relationship",
                ),
                other => other.into(),
            })?
            .ok_or_else(|| {
                invalid(
                    "base",
                    "add the customer relationship role in Companies before adding a customer",
                )
            })
    }
    async fn current_customer_relationship(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        source: i64,
        kind: &str,
        target: i64,
        role: &RelationshipRole,
    ) -> Result<Option<bilibi_company::Relationship>> {
        Ok(bilibi_company::current_relationship(
            client,
            scope,
            organisation(source)?,
            target_id(kind, target)?,
            role.id,
        )
        .await?)
    }
    pub(super) async fn prepare_target(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        source: i64,
        attrs: &Value,
    ) -> Result<Target> {
        // A new company or person has no relationship yet, so name the role to
        // ask for before Core reviews the creation.
        if !attrs["new_company"].is_null() || !attrs["new_person"].is_null() {
            PartyLinks::new(&self.parties)
                .authorize_new_relationship(client, scope, source, "customer")
                .await?;
        }
        let target = PartyLinks::new(&self.parties)
            .prepare_target(&self.records, client, scope, source, attrs)
            .await?;
        if let Some(id) = target.id {
            if client.query_opt("SELECT id FROM finance_receivables_customers WHERE tenant_id=$1 AND company_id=$2 AND record_kind=$3 AND record_id=$4",&[&scope.tenant(),&source,&target.kind,&id.to_string()]).await?.is_some(){return Err(invalid("record_id","is already a customer of the current company"));}
        }
        let role = self.customer_role(client, scope).await?;
        let current = match target.id {
            Some(id) => {
                self.current_customer_relationship(client, scope, source, &target.kind, id, &role)
                    .await?
            }
            None => None,
        };
        if current.is_none() {
            if role.retired() {
                return Err(invalid("base", "the customer relationship role is retired"));
            }
            PartyLinks::new(&self.parties)
                .authorize_new_relationship(client, scope, source, "customer")
                .await?;
        }
        Ok(Target {
            kind: target.kind,
            id: target.id,
            party: target.party,
            creation: target.creation,
            relationship: json!({"source_company_id":source,"role":role,"current":current,"will_assign":current.is_none()}),
        })
    }
    pub(super) async fn compose_target(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        source: i64,
        attrs: &Value,
        data: &mut Value,
    ) -> Result<()> {
        let party = PartyLinks::new(&self.parties)
            .compose_target(&self.records, tx, scope, source, attrs)
            .await?;
        let role = self.customer_role(tx.sql(), scope).await?;
        if self
            .current_customer_relationship(tx.sql(), scope, source, &party.kind, party.id, &role)
            .await?
            .is_none()
        {
            let input = RelationshipInput {
                source_organisation_id: organisation(source)?,
                target: party.party_id()?,
                role_id: role.id,
                dates: EffectiveDates::new(None, None).map_err(|_| Error::Internal)?,
            };
            match bilibi_company::assign_relationship(tx, scope, &self.parties, &input)
                .await
                .map_err(|e| invalid("base", e.to_string()))?
            {
                bilibi_company::TypeOutcome::Saved(_) => {}
                bilibi_company::TypeOutcome::Refused(fields) => {
                    return Err(invalid(
                        "base",
                        fields
                            .into_iter()
                            .map(|f| f.message)
                            .collect::<Vec<_>>()
                            .join("; "),
                    ));
                }
            }
        }
        data["record_kind"] = json!(party.kind);
        data["record_id"] = json!(party.id.to_string());
        Ok(())
    }
}
