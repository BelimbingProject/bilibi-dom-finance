//! Core party facts and creation shared by Finance customers and suppliers.
//! Mirrors Bilimbi Finance's party seam, with Core Company/Person as owners.
use crate::{FieldError, LedgerError, PartnerRight, Result};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Error, MutationTransaction};
use bilibi_party::PersonInput;
use bilibi_party_ids::{OrganisationId, PersonId};
use bilibi_records::Records;
use bilibi_tenancy::{PartyIdentity, PartyProofs, Scope};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyFacts {
    pub kind: String,
    pub id: i64,
    /// The saved Core code, never a Finance-owned code or a current-name slug.
    pub code: String,
    pub name: String,
    pub status: String,
    pub path: String,
    pub tax_id: Option<String>,
    pub registration_number: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub restricted: Vec<String>,
}
/// A party's record kind (`company` or `person`) and its Core id.
pub type PartyRef = (String, i64);

/// Which of these parties the company `source` has a current `role_code`
/// relationship with, and since when, in one read for the whole list.
/// `None` when the reader may not see company relationships.
pub async fn related_parties(
    client: &dyn OperationClient,
    scope: &Scope,
    source: i64,
    parties: &[PartyRef],
    role_code: &str,
) -> bilibi_database::Result<Option<HashMap<PartyRef, Option<String>>>> {
    let read = async {
        let Some(role) =
            bilibi_company::relationship_role_by_code(client, scope, role_code).await?
        else {
            return Ok(HashMap::new());
        };
        let targets = parties
            .iter()
            .map(|(kind, id)| party_id(kind, *id).map_err(|_| Error::Invalid))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let source = OrganisationId::new(source).map_err(|_| Error::Invalid)?;
        let links =
            bilibi_company::current_relationships(client, scope, source, &targets, role.id).await?;
        Ok(links
            .into_iter()
            .map(|link| {
                let since = link.dates.from().map(|day| day.as_str().to_owned());
                let party = match link.target {
                    bilibi_party::PartyId::Organisation(id) => ("company".to_owned(), id.get()),
                    bilibi_party::PartyId::Person(id) => ("person".to_owned(), id.get()),
                };
                (party, since)
            })
            .collect())
    };
    match read.await {
        Ok(related) => Ok(Some(related)),
        Err(Error::Forbidden | Error::Unauthorized) => Ok(None),
        Err(error) => Err(error),
    }
}

impl PartyFacts {
    fn named(identity: PartyIdentity) -> Self {
        let (kind, id) = (identity.record_kind(), identity.record_id());
        let page = if kind == "person" {
            "contacts"
        } else {
            "companies"
        };
        Self {
            kind: kind.into(),
            id,
            path: format!("/{page}/{id}"),
            code: identity.code,
            name: identity.name,
            status: identity.status,
            tax_id: None,
            registration_number: None,
            email: None,
            phone: None,
            restricted: Vec::new(),
        }
    }
    /// Every fact the reader has not been shown, until `show_*` shows it.
    fn withhold(&mut self) {
        self.restricted = if self.kind == "company" {
            ["tax_id", "registration_number", "email", "phone"]
                .map(String::from)
                .into()
        } else {
            ["email", "phone"].map(String::from).into()
        };
    }
    fn show_company(&mut self, company: bilibi_company::Company, masked: &HashSet<String>) {
        self.restricted.clear();
        for (key, value) in [
            ("tax_id", Some(company.tax_id)),
            ("registration_number", company.registration_number),
            ("email", Some(company.email)),
            ("phone", Some(company.phone)),
        ] {
            if masked.contains(key) {
                self.restricted.push(key.into());
                continue;
            }
            let value = value.and_then(|value| bilibi_ui::params::blank_to_none(Some(&value)));
            match key {
                "tax_id" => self.tax_id = value,
                "registration_number" => self.registration_number = value,
                "email" => self.email = value,
                _ => self.phone = value,
            }
        }
    }
    fn show_person(&mut self, person: bilibi_person::Person) {
        self.email = person.email;
        self.phone = person.phone;
        self.restricted = person.restricted;
        // A partial personal value is not an authentic document fact. Finance
        // treats it as withheld, including in summaries.
        for field in person.masked {
            match field.as_str() {
                "email" => self.email = None,
                "phone" => self.phone = None,
                _ => {}
            }
            self.restricted.push(field);
        }
    }
    pub fn active(&self) -> bool {
        self.status == "active"
    }
    pub fn reference(&self) -> String {
        format!("{}:{}", self.kind, self.id)
    }
    pub fn party_id(&self) -> Result<bilibi_party::PartyId> {
        party_id(&self.kind, self.id)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PartyTarget {
    pub kind: String,
    pub id: Option<i64>,
    pub party: Option<PartyFacts>,
    pub creation: Option<Value>,
}

pub struct PartyLinks<'a> {
    parties: &'a PartyProofs,
}
fn invalid(field: &'static str, message: impl Into<String>) -> LedgerError {
    LedgerError::Invalid(vec![FieldError::new(field, message)])
}
fn party_id(kind: &str, id: i64) -> Result<bilibi_party::PartyId> {
    match kind {
        "company" => Ok(bilibi_party::PartyId::Organisation(
            OrganisationId::new(id).map_err(|_| invalid("record_id", "is invalid"))?,
        )),
        "person" => Ok(bilibi_party::PartyId::Person(
            PersonId::new(id).map_err(|_| invalid("record_id", "is invalid"))?,
        )),
        _ => Err(invalid("record_kind", "must be company or person")),
    }
}
fn prefixed(prefix: &'static str, field: &str) -> &'static str {
    match (prefix, field) {
        ("new_person", "name") => "new_person.name",
        ("new_person", "kind") => "new_person.kind",
        ("new_person", "email") => "new_person.email",
        ("new_person", "phone") => "new_person.phone",
        ("new_company", "name") => "new_company.name",
        ("new_company", "code") => "new_company.code",
        ("new_company", "legal_name") => "new_company.legal_name",
        ("new_company", "status") => "new_company.status",
        ("new_company", "registration_number") => "new_company.registration_number",
        ("new_company", "tax_id") => "new_company.tax_id",
        ("new_company", "email") => "new_company.email",
        ("new_company", "phone") => "new_company.phone",
        ("new_company", "website") => "new_company.website",
        ("new_company", "jurisdiction") => "new_company.jurisdiction",
        ("new_company", "create_anyway") => "new_company.create_anyway",
        _ => prefix,
    }
}

fn person_error(error: bilibi_person::WriteError) -> LedgerError {
    match error {
        bilibi_person::WriteError::Validation(fields) => LedgerError::Invalid(
            fields
                .into_iter()
                .map(|f| FieldError::new(prefixed("new_person", f.field), f.message))
                .collect(),
        ),
        bilibi_person::WriteError::Backend(Error::Forbidden) => {
            invalid("new_person", "needs People create permission")
        }
        bilibi_person::WriteError::Backend(error) => error.into(),
        other => invalid("new_person", other.to_string()),
    }
}
fn company_fields(
    fields: Vec<bilibi_agent_api::FieldError<std::borrow::Cow<'static, str>>>,
) -> LedgerError {
    LedgerError::Invalid(
        fields
            .into_iter()
            .map(|f| FieldError::new(prefixed("new_company", &f.field), f.message))
            .collect(),
    )
}
impl<'a> PartyLinks<'a> {
    pub fn new(parties: &'a PartyProofs) -> Self {
        Self { parties }
    }

    pub async fn summary(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        kind: &str,
        id: i64,
    ) -> Result<PartyFacts> {
        Ok(self.read(client, scope, kind, id).await?.0)
    }

    /// The saved code, name and status of each of these `(kind, id)` parties,
    /// in one read for the whole list: enough to name or search records the
    /// reader may already see. A party Core no longer has is left out.
    pub async fn identities(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        parties: &[PartyRef],
    ) -> Result<HashMap<PartyRef, PartyIdentity>> {
        let ids = parties
            .iter()
            .map(|(kind, id)| party_id(kind, *id))
            .collect::<Result<Vec<_>>>()?;
        Ok(self
            .parties
            .party_identities(client, scope, &ids)
            .await?
            .into_iter()
            .map(|party| ((party.record_kind().to_owned(), party.record_id()), party))
            .collect())
    }

    /// [`Self::summary`] for a list, or with `contacts` false only the code,
    /// name and status, in a fixed number of reads however long the list is.
    /// Use it for the rows of a page, never `summary` in a loop.
    pub async fn summaries(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        parties: &[PartyRef],
        contacts: bool,
    ) -> Result<HashMap<PartyRef, PartyFacts>> {
        let mut facts: HashMap<PartyRef, PartyFacts> = self
            .identities(client, scope, parties)
            .await?
            .into_iter()
            .map(|(party, identity)| (party, PartyFacts::named(identity)))
            .collect();
        if !contacts {
            return Ok(facts);
        }
        let of = |kind: &str| -> Vec<i64> {
            facts
                .keys()
                .filter(|(own, _)| own == kind)
                .map(|(_, id)| *id)
                .collect()
        };
        let (companies, people) = (of("company"), of("person"));
        for party in facts.values_mut() {
            party.withhold();
        }
        if !companies.is_empty() {
            match bilibi_company::details(client, scope, &companies).await {
                Ok((found, masked)) => {
                    for company in found {
                        if let Some(party) = facts.get_mut(&("company".to_owned(), company.id)) {
                            party.show_company(company, &masked);
                        }
                    }
                }
                Err(Error::Forbidden) => {}
                Err(error) => return Err(error.into()),
            }
        }
        if !people.is_empty() {
            let ids = people
                .into_iter()
                .map(|id| PersonId::new(id).map_err(|_| Error::Invalid))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            match bilibi_person::read_persons(client, scope, &ids).await {
                Ok(found) => {
                    for person in found {
                        if let Some(party) = facts.get_mut(&("person".to_owned(), person.id.get()))
                        {
                            party.show_person(person);
                        }
                    }
                }
                Err(Error::Forbidden) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(facts)
    }

    /// The party's saved code, name and status in one read, with no contact or
    /// registration facts: enough for a choice or a search.
    pub async fn named(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        kind: &str,
        id: i64,
    ) -> Result<PartyFacts> {
        let identity = self
            .parties
            .party_identity(client, scope, party_id(kind, id)?)
            .await
            .map_err(|e| match e {
                Error::NotFound => invalid("record_id", "the linked Core party is not available"),
                other => other.into(),
            })?;
        Ok(PartyFacts::named(identity))
    }

    /// Which of these `(kind, id)` parties have an email or phone containing
    /// the words, as the reader may see it. Reads Core's lists in pages; a
    /// reader without a list permission has that kind's own records read instead.
    pub async fn contact_matches(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        parties: &[PartyRef],
        search: &str,
    ) -> Result<HashSet<PartyRef>> {
        let needle = search.trim().to_lowercase();
        let mut found = HashSet::new();
        // No saved email or phone is this long, and Core refuses the search.
        if needle.is_empty() || needle.chars().count() > 254 || needle.contains('\0') {
            return Ok(found);
        }
        let hit = |value: Option<&str>| value.is_some_and(|v| v.to_lowercase().contains(&needle));
        let mut unlistable = Vec::new();
        if parties.iter().any(|(kind, _)| kind == "person") {
            let mut query = bilibi_person::Search {
                search: needle.clone(),
                include_retired: true,
                page_size: 300,
                ..Default::default()
            };
            loop {
                let page =
                    match bilibi_person::search_persons(client.sql_client().await?, scope, &query)
                        .await
                    {
                        Ok(page) => page,
                        Err(Error::Forbidden) => {
                            unlistable.push("person");
                            break;
                        }
                        Err(error) => return Err(error.into()),
                    };
                for person in &page.entries {
                    let own = [("email", &person.email), ("phone", &person.phone)]
                        .into_iter()
                        .any(|(field, value)| {
                            !person
                                .masked
                                .iter()
                                .chain(&person.restricted)
                                .any(|hidden| hidden == field)
                                && hit(value.as_deref())
                        });
                    if own {
                        found.insert(("person".to_owned(), person.id.get()));
                    }
                }
                if page.entries.is_empty() || query.page * query.page_size >= page.total {
                    break;
                }
                query.page += 1;
            }
        }
        if parties.iter().any(|(kind, _)| kind == "company") {
            let mut query = bilibi_company::SearchQuery {
                page_size: 300,
                ..Default::default()
            };
            loop {
                let page =
                    match bilibi_company::search(client.sql_client().await?, scope, &query).await {
                        Ok(page) => page,
                        Err(Error::Forbidden) => {
                            unlistable.push("company");
                            break;
                        }
                        Err(error) => return Err(error.into()),
                    };
                for entry in &page.entries {
                    let hidden = entry.company.masked_fields();
                    let own = [
                        ("email", &entry.company.email),
                        ("phone", &entry.company.phone),
                    ]
                    .into_iter()
                    .any(|(field, value)| !hidden.contains(field) && hit(Some(value)));
                    if own {
                        found.insert(("company".to_owned(), entry.company.id));
                    }
                }
                if page.entries.is_empty() || query.page * query.page_size >= page.total {
                    break;
                }
                query.page += 1;
            }
        }
        let unlisted: Vec<PartyRef> = parties
            .iter()
            .filter(|(kind, _)| unlistable.contains(&kind.as_str()))
            .cloned()
            .collect();
        if !unlisted.is_empty() {
            for (party, facts) in self.summaries(client, scope, &unlisted, true).await? {
                if hit(facts.email.as_deref()) || hit(facts.phone.as_deref()) {
                    found.insert(party);
                }
            }
        }
        Ok(found)
    }

    /// The summary, and whether the reader may see the party's record at all:
    /// without that view every fact is withheld, which a freeze names as the
    /// missing permission rather than as a restricted fact.
    async fn read(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        kind: &str,
        id: i64,
    ) -> Result<(PartyFacts, bool)> {
        let mut seen = true;
        let mut facts = self.named(client, scope, kind, id).await?;
        facts.withhold();
        if kind == "company" {
            match bilibi_company::detail(client, scope, id).await {
                Ok((company, masked)) => facts.show_company(company, &masked),
                Err(Error::Forbidden) => seen = false,
                Err(Error::NotFound) => {}
                Err(error) => return Err(error.into()),
            }
        } else {
            let id = PersonId::new(id).map_err(|_| Error::Invalid)?;
            match bilibi_person::read_person(client, scope, id).await {
                Ok(person) => facts.show_person(person),
                Err(Error::Forbidden) => seen = false,
                Err(Error::NotFound) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok((facts, seen))
    }

    /// Core identities for exact stored codes, in one call for the whole set.
    /// A blank or unusable code matches nothing; the caller keeps each result's
    /// kind and id together and reports an unmatched code against its own row.
    pub async fn by_codes(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        codes: &HashSet<String>,
    ) -> Result<Vec<PartyIdentity>> {
        let codes: Vec<String> = codes
            .iter()
            .filter(|c| !c.is_empty() && c.chars().count() <= 255 && !c.contains('\0'))
            .cloned()
            .collect();
        Ok(self.parties.parties_by_codes(client, scope, &codes).await?)
    }

    /// Exactly one permanent party reference or one requested Core creation.
    /// Base Records proves the reference on the caller's connection.
    pub async fn prepare_target(
        &self,
        records: &Records,
        client: &dyn OperationClient,
        scope: &Scope,
        source: i64,
        attrs: &Value,
    ) -> Result<PartyTarget> {
        let company = !attrs["new_company"].is_null();
        let person = !attrs["new_person"].is_null();
        let existing = !attrs["record_id"].is_null() || !attrs["record_kind"].is_null();
        if usize::from(company) + usize::from(person) + usize::from(existing) != 1 {
            return Err(invalid(
                "record_id",
                "choose one existing company or person, or create one",
            ));
        }
        if company {
            let new: bilibi_company::NewCompany =
                serde_json::from_value(attrs["new_company"].clone())
                    .map_err(|_| invalid("new_company", "is invalid"))?;
            let preview = bilibi_company::preview_create(client, scope, &new)
                .await
                .map_err(|error| match error {
                    Error::Forbidden => invalid("new_company", "needs Companies create permission"),
                    other => other.into(),
                })?
                .map_err(company_fields)?;
            return Ok(PartyTarget {
                kind: "company".into(),
                id: None,
                party: None,
                creation: Some(
                    json!({"name":preview.company.name,"code":preview.company.code,"status":preview.company.status,"duplicate_candidates":preview.matches.candidates,"duplicates_likely":preview.matches.likely}),
                ),
            });
        }
        if person {
            let new: PersonInput = serde_json::from_value(attrs["new_person"].clone())
                .map_err(|_| invalid("new_person", "is invalid"))?;
            let preview = bilibi_person::preview_person(client, scope, &new)
                .await
                .map_err(person_error)?;
            return Ok(PartyTarget {
                kind: "person".into(),
                id: None,
                party: None,
                creation: Some(
                    json!({"name":preview.identity.name,"code":preview.code,"status":"active"}),
                ),
            });
        }
        let kind = attrs["record_kind"]
            .as_str()
            .ok_or_else(|| invalid("record_kind", "must be company or person"))?;
        let id = attrs["record_id"]
            .as_i64()
            .or_else(|| attrs["record_id"].as_str().and_then(|s| s.parse().ok()))
            .filter(|id| *id > 0)
            .ok_or_else(|| invalid("record_id", "is invalid"))?;
        party_id(kind, id)?;
        if kind == "company" && id == source {
            return Err(invalid("record_id", "cannot be the current company itself"));
        }
        records
            .check(client, scope, kind, &id.to_string())
            .await?
            .map_err(|e| invalid("record_id", e.message()))?;
        let facts = self.summary(client, scope, kind, id).await?;
        if matches!(facts.status.as_str(), "archived" | "retired") {
            return Err(invalid(
                "record_id",
                format!(
                    "is {} {}",
                    if facts.status == "archived" {
                        "an archived"
                    } else {
                        "a retired"
                    },
                    if kind == "company" {
                        "company"
                    } else {
                        "person"
                    }
                ),
            ));
        }
        Ok(PartyTarget {
            kind: kind.into(),
            id: Some(id),
            party: Some(facts),
            creation: None,
        })
    }

    /// Whether this person may record `source`'s new customer or supplier. A
    /// party that already has the relationship needs none of this.
    pub async fn authorize_new_relationship(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        source: i64,
        role_code: &str,
    ) -> Result<()> {
        if let Some(right) = PartnerRight::for_role(role_code) {
            if !right.held(client, scope).await? {
                return Err(invalid("base", right.refusal()));
            }
        }
        self.parties
            .organisation_target(
                client,
                scope,
                OrganisationId::new(source).map_err(|_| Error::Invalid)?,
                bilibi_company::UPDATE,
            )
            .await
            .map(|_| ())
            .map_err(|e| match e {
                // The right is held, so only the workplace can be wrong.
                Error::Forbidden => invalid(
                    "base",
                    "Switch to this company in the top bar, then record the relationship.",
                ),
                other => other.into(),
            })
    }

    /// Core creation and the Finance record share the audited transaction.
    pub async fn compose_target(
        &self,
        records: &Records,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        source: i64,
        attrs: &Value,
    ) -> Result<PartyFacts> {
        let target = self
            .prepare_target(records, tx.sql(), scope, source, attrs)
            .await?;
        let id = if let Some(id) = target.id {
            id
        } else if target.kind == "person" {
            let input: PersonInput = serde_json::from_value(attrs["new_person"].clone())
                .map_err(|_| invalid("new_person", "is invalid"))?;
            bilibi_person::create_person(tx, scope, &input)
                .await
                .map_err(person_error)?
                .id
                .get()
        } else {
            let input: bilibi_company::NewCompany =
                serde_json::from_value(attrs["new_company"].clone())
                    .map_err(|_| invalid("new_company", "is invalid"))?;
            match bilibi_company::create(tx, scope, &input).await? {
                bilibi_company::CreateOutcome::Created(company) => company.id,
                bilibi_company::CreateOutcome::Refused(fields) => {
                    return Err(company_fields(fields));
                }
            }
        };
        records
            .check(tx.sql(), scope, &target.kind, &id.to_string())
            .await?
            .map_err(|e| invalid("record_id", e.message()))?;
        self.summary(tx.sql(), scope, &target.kind, id).await
    }

    /// Core's business role is recorded in the same Finance creation transaction.
    pub async fn relationship(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        source: i64,
        kind: &str,
        id: Option<i64>,
        role_code: &'static str,
    ) -> Result<Value> {
        let role = bilibi_company::relationship_role_by_code(client, scope, role_code)
            .await
            .map_err(|e| match e {
                Error::Forbidden => invalid(
                    "base",
                    "needs Companies view permission to read relationship roles",
                ),
                other => other.into(),
            })?
            .ok_or_else(|| {
                invalid(
                    "base",
                    format!("add the {role_code} relationship role in Companies first"),
                )
            })?;
        let current = match id {
            Some(id) => {
                bilibi_company::current_relationship(
                    client,
                    scope,
                    OrganisationId::new(source).map_err(|_| Error::Invalid)?,
                    party_id(kind, id)?,
                    role.id,
                )
                .await?
            }
            None => None,
        };
        if current.is_none() {
            if role.retired() {
                return Err(invalid("base", "the relationship role is retired"));
            }
            self.authorize_new_relationship(client, scope, source, role_code)
                .await?;
        }
        Ok(json!({"role":role,"current":current,"will_assign":current.is_none()}))
    }
    pub async fn assign_relationship(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        source: i64,
        party: &PartyFacts,
        role_code: &'static str,
    ) -> Result<()> {
        let review = self
            .relationship(
                tx.sql(),
                scope,
                source,
                &party.kind,
                Some(party.id),
                role_code,
            )
            .await?;
        if review["will_assign"] == true {
            let input = bilibi_party::RelationshipInput {
                source_organisation_id: OrganisationId::new(source).map_err(|_| Error::Invalid)?,
                target: party.party_id()?,
                role_id: bilibi_party_ids::RelationshipRoleId::new(
                    review["role"]["id"].as_i64().ok_or(Error::Invalid)?,
                )
                .map_err(|_| Error::Invalid)?,
                dates: bilibi_party::EffectiveDates::new(None, None).map_err(|_| Error::Invalid)?,
            };
            match bilibi_company::assign_relationship(tx, scope, self.parties, &input)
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
        Ok(())
    }

    /// Facts frozen on a document, with the saved Core code, read under the
    /// issuer's own Core permissions. A fact the issuer may not see is refused,
    /// naming the missing view or the hidden fact, instead of being written as
    /// an absent or masked fact.
    pub async fn frozen_party(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        kind: &str,
        id: i64,
        field: &'static str,
        include_contacts: bool,
    ) -> Result<Value> {
        let (facts, seen) = self.read(client, scope, kind, id).await?;
        let required = if include_contacts {
            &["tax_id", "registration_number", "email", "phone"][..]
        } else {
            &["tax_id", "registration_number"][..]
        };
        if let Some((_, label)) = [
            ("tax_id", "tax ID"),
            ("registration_number", "registration number"),
            ("email", "email"),
            ("phone", "phone"),
        ]
        .iter()
        .find(|(key, _)| required.contains(key) && facts.restricted.iter().any(|f| f == key))
        {
            let (who, view) = if kind == "company" {
                ("company", "Companies")
            } else {
                ("person", "People")
            };
            return Err(invalid(
                field,
                if seen {
                    format!("the {who}'s {label} is restricted for you, so it cannot be copied onto the document; ask your administrator to lift the restriction")
                } else {
                    format!("needs {view} view permission to copy the {who}'s {label} onto the document")
                },
            ));
        }
        let name = if kind == "company" {
            let (company, masked) = bilibi_company::detail(client, scope, id).await?;
            if masked.contains("legal_name") || masked.contains("name") {
                return Err(invalid(field, "the party's name is restricted"));
            }
            company.display_name().to_owned()
        } else {
            facts.name
        };
        Ok(
            json!({"party_code":facts.code,"party_name":name,"party_tax_identifier":facts.tax_id,"party_registration_identifier":facts.registration_number,"party_email":if include_contacts {facts.email} else {None},"party_phone":if include_contacts {facts.phone} else {None}}),
        )
    }
}
