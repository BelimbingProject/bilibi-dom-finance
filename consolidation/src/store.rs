//! SQL for consolidation groups and members. Every read and write is bounded by
//! the tenant; member companies are companies of that same tenant.
use crate::{ConsolidationError, Group, Member, MemberMethod, NewGroup, Result};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use tokio_postgres::GenericClient;

/// A member row as the database holds it, with its company's name.
#[derive(Clone, Debug)]
pub(crate) struct MemberRow {
    pub id: i64,
    pub group_id: i64,
    pub company_id: i64,
    pub company_name: String,
    pub company_archived: bool,
    pub method: MemberMethod,
    pub share: Decimal,
    pub adjustment: bool,
}

impl MemberRow {
    pub(crate) fn member(&self) -> Member {
        Member {
            id: self.id,
            company_id: self.company_id,
            company_name: self.company_name.clone(),
            company_archived: self.company_archived,
            method: self.method,
            share: share_text(self.share),
            adjustment: self.adjustment,
        }
    }

    pub(crate) fn snapshot(&self) -> Value {
        json!({
            "id": self.id,
            "group_id": self.group_id,
            "company_id": self.company_id,
            "method": self.method.as_str(),
            "share": share_text(self.share),
            "adjustment": self.adjustment,
        })
    }
}

/// A percentage with no trailing zeros: 100, 37.5, 12.3456.
pub(crate) fn share_text(share: Decimal) -> String {
    share.normalize().to_string()
}

const GROUP_COLUMNS: &str = "g.id, g.name, g.parent_label, m.id, m.company_id, \
    COALESCE(c.name, 'Company unavailable'), COALESCE(c.status = 'archived', false), \
    m.method, m.share, m.adjustment";

const GROUP_FROM: &str = "finance_consolidation_groups g \
    LEFT JOIN finance_consolidation_members m \
      ON m.tenant_id = g.tenant_id AND m.group_id = g.id \
    LEFT JOIN companies c ON c.tenant_id = m.tenant_id AND c.id = m.company_id";

fn member_of(row: &tokio_postgres::Row) -> Result<MemberRow> {
    let method: String = row.get(7);
    Ok(MemberRow {
        id: row.get(3),
        group_id: row.get(0),
        company_id: row.get(4),
        company_name: row.get(5),
        company_archived: row.get(6),
        method: MemberMethod::parse(&method)
            .ok_or(ConsolidationError::Failed(bilibi_database::Error::Internal))?,
        share: row.get(8),
        adjustment: row.get(9),
    })
}

/// Every group of the tenant, or one of them, with its members ordered by
/// company name.
pub(crate) async fn groups(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    only: Option<i64>,
) -> Result<Vec<Group>> {
    let rows = client
        .query(
            &format!(
                "SELECT {GROUP_COLUMNS} FROM {GROUP_FROM} \
                 WHERE g.tenant_id = $1 AND ($2::bigint IS NULL OR g.id = $2) \
                 ORDER BY lower(g.name), g.id, lower(COALESCE(c.name, '')), m.id"
            ),
            &[&tenant, &only],
        )
        .await?;
    let mut groups: Vec<Group> = Vec::new();
    for row in &rows {
        let id: i64 = row.get(0);
        if groups.last().map(|group| group.id) != Some(id) {
            groups.push(Group {
                id,
                name: row.get(1),
                parent_label: row.get(2),
                adjustment_company_id: None,
                members: Vec::new(),
            });
        }
        if row.get::<_, Option<i64>>(3).is_none() {
            continue;
        }
        let member = member_of(row)?;
        let group = groups.last_mut().expect("the group row was just pushed");
        if member.adjustment {
            group.adjustment_company_id = Some(member.company_id);
        }
        group.members.push(member.member());
    }
    Ok(groups)
}

pub(crate) async fn group(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
) -> Result<Option<Group>> {
    Ok(groups(client, tenant, Some(id)).await?.pop())
}

/// Whether the group exists, locked for a change of it or its members.
pub(crate) async fn lock_group(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
) -> Result<bool> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM finance_consolidation_groups \
             WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
            &[&tenant, &id],
        )
        .await?
        .is_some())
}

/// A member row, read alone.
pub(crate) async fn member(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
) -> Result<Option<MemberRow>> {
    member_row(client, tenant, id, false).await
}

/// A member row, locked for a change.
pub(crate) async fn lock_member(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
) -> Result<Option<MemberRow>> {
    member_row(client, tenant, id, true).await
}

async fn member_row(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
    lock: bool,
) -> Result<Option<MemberRow>> {
    let sql = format!(
        "SELECT m.id, m.group_id, m.company_id, COALESCE(c.name, 'Company unavailable'), \
           COALESCE(c.status = 'archived', false), m.method, m.share, m.adjustment \
         FROM finance_consolidation_members m \
         LEFT JOIN companies c ON c.tenant_id = m.tenant_id AND c.id = m.company_id \
         WHERE m.tenant_id = $1 AND m.id = $2{}",
        if lock { " FOR UPDATE OF m" } else { "" }
    );
    let row = client.query_opt(&sql, &[&tenant, &id]).await?;
    row.map(|row| {
        let method: String = row.get(5);
        Ok(MemberRow {
            id: row.get(0),
            group_id: row.get(1),
            company_id: row.get(2),
            company_name: row.get(3),
            company_archived: row.get(4),
            method: MemberMethod::parse(&method)
                .ok_or(ConsolidationError::Failed(bilibi_database::Error::Internal))?,
            share: row.get(6),
            adjustment: row.get(7),
        })
    })
    .transpose()
}

/// A company of this tenant that is not deleted.
pub(crate) async fn company(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
) -> Result<Option<(String, bool)>> {
    Ok(client
        .query_opt(
            "SELECT name, status = 'archived' FROM companies \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
            &[&tenant, &id],
        )
        .await?
        .map(|row| (row.get(0), row.get(1))))
}

pub(crate) async fn group_name_taken(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    name: &str,
) -> Result<bool> {
    Ok(client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM finance_consolidation_groups \
             WHERE tenant_id = $1 AND lower(btrim(name)) = lower(btrim($2)))",
            &[&tenant, &name],
        )
        .await?
        .get(0))
}

pub(crate) async fn member_company_taken(
    client: &(impl GenericClient + Sync),
    group: i64,
    company: i64,
    except: Option<i64>,
) -> Result<bool> {
    Ok(client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM finance_consolidation_members \
             WHERE group_id = $1 AND company_id = $2 AND ($3::bigint IS NULL OR id <> $3))",
            &[&group, &company, &except],
        )
        .await?
        .get(0))
}

/// The company already flagged adjustment in this group, if one is, named as
/// the page shows it.
pub(crate) async fn adjustment_company(
    client: &(impl GenericClient + Sync),
    group: i64,
    except: Option<i64>,
) -> Result<Option<(i64, String)>> {
    Ok(client
        .query_opt(
            "SELECT m.company_id, COALESCE(c.name, 'Company ' || m.company_id) \
             FROM finance_consolidation_members m \
             LEFT JOIN companies c ON c.tenant_id = m.tenant_id AND c.id = m.company_id \
             WHERE m.group_id = $1 AND m.adjustment AND ($2::bigint IS NULL OR m.id <> $2)",
            &[&group, &except],
        )
        .await?
        .map(|row| (row.get(0), row.get(1))))
}

pub(crate) async fn insert_group(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    group: &NewGroup,
    user: i64,
    impersonator: Option<i64>,
) -> bilibi_database::Result<i64> {
    Ok(client
        .query_one(
            "INSERT INTO finance_consolidation_groups \
               (tenant_id, name, parent_label, created_by_user_id, \
                created_by_impersonator_id, created_at) \
             VALUES ($1, $2, $3, $4, $5, clock_timestamp()) \
             RETURNING id",
            &[
                &tenant,
                &group.name.trim(),
                &group.parent_label.trim(),
                &user,
                &impersonator,
            ],
        )
        .await?
        .get(0))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_member(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    group: i64,
    company: i64,
    method: MemberMethod,
    share: Decimal,
    adjustment: bool,
    user: i64,
    impersonator: Option<i64>,
) -> bilibi_database::Result<i64> {
    Ok(client
        .query_one(
            "INSERT INTO finance_consolidation_members \
               (tenant_id, group_id, company_id, method, share, adjustment, \
                created_by_user_id, created_by_impersonator_id, created_at, \
                updated_by_user_id, updated_by_impersonator_id, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, \
                clock_timestamp(), $7, $8, clock_timestamp()) \
             RETURNING id",
            &[
                &tenant,
                &group,
                &company,
                &method.as_str(),
                &share,
                &adjustment,
                &user,
                &impersonator,
            ],
        )
        .await?
        .get(0))
}

pub(crate) async fn update_member(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    id: i64,
    method: MemberMethod,
    share: Decimal,
    adjustment: bool,
    user: i64,
    impersonator: Option<i64>,
) -> bilibi_database::Result<()> {
    client
        .execute(
            "UPDATE finance_consolidation_members \
             SET method = $3, share = $4, adjustment = $5, \
               updated_by_user_id = $6, updated_by_impersonator_id = $7, \
               updated_at = clock_timestamp() \
             WHERE tenant_id = $1 AND id = $2",
            &[
                &tenant,
                &id,
                &method.as_str(),
                &share,
                &adjustment,
                &user,
                &impersonator,
            ],
        )
        .await?;
    Ok(())
}

pub(crate) async fn delete_member(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    id: i64,
) -> bilibi_database::Result<()> {
    client
        .execute(
            "DELETE FROM finance_consolidation_members WHERE tenant_id = $1 AND id = $2",
            &[&tenant, &id],
        )
        .await?;
    Ok(())
}

/// The members changed last, newest first: each id with its group's and its
/// company's name, to title their changes.
pub(crate) async fn members_changed_last(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    limit: i64,
) -> bilibi_database::Result<Vec<(i64, String, String)>> {
    Ok(client
        .query(
            "SELECT m.id, g.name, COALESCE(c.name, 'Company unavailable') \
             FROM finance_consolidation_members m \
             JOIN finance_consolidation_groups g ON g.tenant_id = m.tenant_id AND g.id = m.group_id \
             LEFT JOIN companies c ON c.tenant_id = m.tenant_id AND c.id = m.company_id \
             WHERE m.tenant_id = $1 ORDER BY m.updated_at DESC, m.id DESC LIMIT $2",
            &[&tenant, &limit],
        )
        .await?
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect())
}
