//! The consolidation facade: reads, and audited writes that lock the row they
//! change. A group is the tenant's record, so no company lock applies; every
//! member company is proved to be a company of the same tenant.
use crate::store::{self, MemberRow};
use crate::{
    date_text, invalid, CompanyChoice, Consolidation, ConsolidationError, Groups, Member,
    MemberChange, MemberMethod, NewGroup, NewMember, Result,
};
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_finance_ledger::FieldError;
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use tokio_postgres::GenericClient;

async fn authorize(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    capability: &str,
) -> Result<()> {
    bilibi_authz::authorize_key(client, scope, capability)
        .await
        .map_err(crate::access)
}

fn actor(scope: &Scope) -> (i64, Option<i64>) {
    (
        scope.user(),
        scope.impersonator().map(|person| person.user()),
    )
}

/// A trimmed group name or parent label, or the field's refusal.
fn label(field: &'static str, text: &str, noun: &str) -> std::result::Result<String, FieldError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(FieldError::new(field, format!("Enter the {noun}.")));
    }
    if text.chars().count() > 120 {
        return Err(FieldError::new(
            field,
            format!("Use 120 characters or fewer for the {noun}."),
        ));
    }
    Ok(text.to_owned())
}

/// A share the database accepts: above 0, at most 100, four decimals at most.
fn share(value: Decimal) -> std::result::Result<Decimal, FieldError> {
    if value <= Decimal::ZERO || value > Decimal::ONE_HUNDRED || value.scale() > 4 {
        return Err(FieldError::new(
            "share",
            "Enter an ownership share above 0 and at most 100, with up to 4 decimal places.",
        ));
    }
    Ok(value)
}

/// A group input with both labels trimmed and checked.
pub(crate) fn clean_group(input: &NewGroup) -> Result<NewGroup> {
    Ok(NewGroup {
        name: label("name", &input.name, "group name")
            .map_err(|error| ConsolidationError::Invalid(vec![error]))?,
        parent_label: label("parent_label", &input.parent_label, "parent label")
            .map_err(|error| ConsolidationError::Invalid(vec![error]))?,
    })
}

/// The share of member terms the database accepts, or the field's refusal.
pub(crate) fn clean_terms(
    method: MemberMethod,
    value: Decimal,
    adjustment: bool,
) -> Result<Decimal> {
    let value = share(value).map_err(|error| ConsolidationError::Invalid(vec![error]))?;
    if method == MemberMethod::Full && value != Decimal::ONE_HUNDRED {
        return Err(invalid(
            "share",
            "Full consolidation needs a share of 100. Enter 100 as the share, or choose equity accounting.",
        ));
    }
    if adjustment && method != MemberMethod::Full {
        return Err(invalid(
            "adjustment",
            "The adjustment company must be fully consolidated. Choose full consolidation, or turn Adjustment company off.",
        ));
    }
    Ok(value)
}

impl Consolidation {
    /// Every consolidation group of the tenant, with the companies a member
    /// may choose when `include_companies` is set.
    pub async fn list_groups(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        include_companies: bool,
    ) -> Result<Groups> {
        let client = db.get().await.map_err(Error::from)?;
        self.list_groups_on(&**client, scope, include_companies)
            .await
    }

    pub(crate) async fn list_groups_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        include_companies: bool,
    ) -> Result<Groups> {
        authorize(client, scope, crate::VIEW).await?;
        let groups = store::groups(client, scope.tenant(), None).await?;
        let companies = if include_companies {
            self.companies_on(client, scope).await?
        } else {
            Vec::new()
        };
        Ok(Groups { groups, companies })
    }

    /// One group with its members.
    pub async fn get_group(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        group_id: i64,
    ) -> Result<crate::Group> {
        let client = db.get().await.map_err(Error::from)?;
        self.get_group_on(&**client, scope, group_id).await
    }

    pub(crate) async fn get_group_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        group_id: i64,
    ) -> Result<crate::Group> {
        authorize(client, scope, crate::VIEW).await?;
        store::group(client, scope.tenant(), group_id)
            .await?
            .ok_or(ConsolidationError::NotFound)
    }

    /// Every live company of the tenant, for a member chooser.
    pub(crate) async fn companies_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
    ) -> Result<Vec<CompanyChoice>> {
        Ok(self
            .parties
            .organisations_in_scope(client, scope)
            .await?
            .into_iter()
            .map(|company| CompanyChoice {
                id: company.id.get(),
                name: company.name,
                archived: company.archived,
            })
            .collect())
    }

    /// Record a new consolidation group.
    pub async fn create_group(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        input: &NewGroup,
    ) -> Result<crate::Group> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(client, scope, "Create a consolidation group")
            .await?;
        let group = self.create_group_on(&mut tx, scope, input).await?;
        tx.commit().await?;
        Ok(group)
    }

    pub(crate) async fn create_group_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        input: &NewGroup,
    ) -> Result<crate::Group> {
        authorize(tx.sql(), scope, crate::MANAGE).await?;
        let group = clean_group(input)?;
        let name = group.name.clone();
        if store::group_name_taken(tx.sql(), scope.tenant(), &name).await? {
            return Err(invalid(
                "name",
                "A consolidation group with this name already exists.",
            ));
        }
        let (user, impersonator) = actor(scope);
        let tenant = scope.tenant();
        let id = tx
            .mutate(|sql| {
                Box::pin(async move {
                    let id = store::insert_group(sql, tenant, &group, user, impersonator).await?;
                    let change = Change {
                        kind: "finance.consolidation.group".into(),
                        id,
                        old: Value::Null,
                        new: json!({"id": id, "name": group.name, "parent_label": group.parent_label}),
                    };
                    Ok((id, vec![change]))
                })
            })
            .await?;
        store::group(tx.sql(), tenant, id)
            .await?
            .ok_or(ConsolidationError::NotFound)
    }

    /// Add a member company to a group.
    pub async fn add_member(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        input: &NewMember,
    ) -> Result<Member> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(client, scope, "Add a consolidation group member")
            .await?;
        let member = self.add_member_on(&mut tx, scope, input).await?;
        tx.commit().await?;
        Ok(member)
    }

    pub(crate) async fn add_member_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        input: &NewMember,
    ) -> Result<Member> {
        authorize(tx.sql(), scope, crate::MANAGE).await?;
        let tenant = scope.tenant();
        if !store::lock_group(tx.sql(), tenant, input.group_id).await? {
            return Err(ConsolidationError::NotFound);
        }
        if store::company(tx.sql(), tenant, input.company_id)
            .await?
            .is_none()
        {
            return Err(invalid("company_id", "Choose a company of this tenant."));
        }
        let share = clean_terms(input.method, input.share, input.adjustment)?;
        if store::member_company_taken(tx.sql(), input.group_id, input.company_id, None).await? {
            return Err(invalid(
                "company_id",
                "This company is already a member of the group.",
            ));
        }
        if input.adjustment {
            if let Some(company) = store::adjustment_company(tx.sql(), input.group_id, None).await?
            {
                return Err(invalid(
                    "adjustment",
                    format!("Company {company} is already the adjustment company. Clear it first."),
                ));
            }
        }
        let (user, impersonator) = actor(scope);
        let effective_from = date_text(input.effective_from);
        let method = input.method;
        let adjustment = input.adjustment;
        let group = input.group_id;
        let company = input.company_id;
        let id = tx
            .mutate(|sql| {
                Box::pin(async move {
                    let id = store::insert_member(
                        sql,
                        tenant,
                        group,
                        company,
                        method,
                        share,
                        &effective_from,
                        adjustment,
                        user,
                        impersonator,
                    )
                    .await?;
                    let change = Change {
                        kind: "finance.consolidation.member".into(),
                        id,
                        old: Value::Null,
                        new: json!({
                            "id": id, "group_id": group, "company_id": company,
                            "method": method.as_str(), "share": store::share_text(share),
                            "effective_from": effective_from, "adjustment": adjustment,
                        }),
                    };
                    Ok((id, vec![change]))
                })
            })
            .await?;
        store::lock_member(tx.sql(), tenant, id)
            .await?
            .map(|row| row.member())
            .ok_or(ConsolidationError::NotFound)
    }

    /// Change a member's method, share, effective date or adjustment flag.
    pub async fn change_member(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        member_id: i64,
        change: &MemberChange,
    ) -> Result<Member> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(client, scope, "Change a consolidation group member")
            .await?;
        let member = self
            .change_member_on(&mut tx, scope, member_id, change)
            .await?;
        tx.commit().await?;
        Ok(member)
    }

    pub(crate) async fn change_member_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        member_id: i64,
        change: &MemberChange,
    ) -> Result<Member> {
        authorize(tx.sql(), scope, crate::MANAGE).await?;
        if change.method.is_none()
            && change.share.is_none()
            && change.effective_from.is_none()
            && change.adjustment.is_none()
        {
            return Err(invalid("base", "Choose what to change."));
        }
        let tenant = scope.tenant();
        let old = store::lock_member(tx.sql(), tenant, member_id)
            .await?
            .ok_or(ConsolidationError::NotFound)?;
        // Serialize changes to one group, so two people cannot both make a
        // member the adjustment company.
        store::lock_group(tx.sql(), tenant, old.group_id).await?;
        let method = change.method.unwrap_or(old.method);
        let adjustment = change.adjustment.unwrap_or(old.adjustment);
        let share = clean_terms(method, change.share.unwrap_or(old.share), adjustment)?;
        let effective_from = change
            .effective_from
            .map(date_text)
            .unwrap_or_else(|| old.effective_from.clone());
        if adjustment && !old.adjustment {
            if let Some(company) =
                store::adjustment_company(tx.sql(), old.group_id, Some(member_id)).await?
            {
                return Err(invalid(
                    "adjustment",
                    format!("Company {company} is already the adjustment company. Clear it first."),
                ));
            }
        }
        let (user, impersonator) = actor(scope);
        let new = MemberRow {
            method,
            share,
            effective_from: effective_from.clone(),
            adjustment,
            ..old.clone()
        };
        let before = old.snapshot();
        let after = new.snapshot();
        tx.mutate(|sql| {
            Box::pin(async move {
                store::update_member(
                    sql,
                    tenant,
                    member_id,
                    method,
                    share,
                    &effective_from,
                    adjustment,
                    user,
                    impersonator,
                )
                .await?;
                let change = Change {
                    kind: "finance.consolidation.member".into(),
                    id: member_id,
                    old: before,
                    new: after,
                };
                Ok(((), vec![change]))
            })
        })
        .await?;
        store::lock_member(tx.sql(), tenant, member_id)
            .await?
            .map(|row| row.member())
            .ok_or(ConsolidationError::NotFound)
    }

    /// Remove a member from its group.
    pub async fn remove_member(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        member_id: i64,
    ) -> Result<Member> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(client, scope, "Remove a consolidation group member")
            .await?;
        let member = self.remove_member_on(&mut tx, scope, member_id).await?;
        tx.commit().await?;
        Ok(member)
    }

    pub(crate) async fn remove_member_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        member_id: i64,
    ) -> Result<Member> {
        authorize(tx.sql(), scope, crate::MANAGE).await?;
        let tenant = scope.tenant();
        let old = store::lock_member(tx.sql(), tenant, member_id)
            .await?
            .ok_or(ConsolidationError::NotFound)?;
        let removed = old.member();
        let before = old.snapshot();
        tx.mutate(|sql| {
            Box::pin(async move {
                store::delete_member(sql, tenant, member_id).await?;
                let change = Change {
                    kind: "finance.consolidation.member".into(),
                    id: member_id,
                    old: before,
                    new: Value::Null,
                };
                Ok(((), vec![change]))
            })
        })
        .await?;
        Ok(removed)
    }

    /// Open an audited write: the capability before and inside the transaction.
    async fn write<'c>(
        &self,
        client: &'c mut tokio_postgres::Client,
        scope: &Scope,
        action: &str,
    ) -> Result<MutationTransaction<'c>> {
        authorize(&*client, scope, crate::MANAGE).await?;
        let tx = self
            .mutations
            .begin(client, scope.mutation_context(action))
            .await?;
        authorize(tx.sql(), scope, crate::MANAGE).await?;
        Ok(tx)
    }
}
