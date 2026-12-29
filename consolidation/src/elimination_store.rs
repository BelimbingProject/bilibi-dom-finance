//! SQL for elimination books, templates and entries. Every read and write is
//! bounded by the tenant; an entry line's counterpart is a member of the same
//! group, checked in the transaction that writes it.
use crate::{EntryFilter, LineSide, Result};
use rust_decimal::Decimal;
use tokio_postgres::GenericClient;

#[derive(Clone, Debug)]
pub(crate) struct BookRow {
    pub id: i64,
    pub group_id: i64,
    pub group_name: String,
    pub company_id: i64,
    pub company_name: String,
    pub name: String,
    pub currency_code: String,
    pub minor_units: i64,
}

#[derive(Clone, Debug)]
pub(crate) struct TemplateLineRow {
    pub id: i64,
    pub position: i32,
    pub account_code: String,
    pub side: LineSide,
    pub role: crate::LineRole,
}

#[derive(Clone, Debug)]
pub(crate) struct TemplateRow {
    pub id: i64,
    pub book_id: i64,
    pub code: String,
    pub name: String,
    pub active: bool,
    pub lines: Vec<TemplateLineRow>,
}

#[derive(Clone, Debug)]
pub(crate) struct EntryLineRow {
    pub id: i64,
    pub position: i32,
    pub account_code: String,
    pub side: LineSide,
    pub amount: Decimal,
    pub template_line_id: Option<i64>,
    pub counterpart_member_id: i64,
    pub counterpart_company_id: i64,
    pub counterpart_company_name: String,
}

#[derive(Clone, Debug)]
pub(crate) struct EntryRow {
    pub id: i64,
    pub book_id: i64,
    pub group_id: i64,
    pub template_id: Option<i64>,
    pub template_name: Option<String>,
    pub period: jiff::civil::Date,
    pub description: String,
    pub status: String,
    pub reversal_of_entry_id: Option<i64>,
    pub reversed_by_entry_id: Option<i64>,
    pub prepared_by: i64,
    pub prepared_by_impersonator: Option<i64>,
    pub posted_by: Option<i64>,
    pub posted_by_impersonator: Option<i64>,
    pub reject_reason: Option<String>,
    pub rejected_by: Option<i64>,
    pub rejected_by_impersonator: Option<i64>,
    pub currency_code: String,
    pub minor_units: i64,
    pub lines: Vec<EntryLineRow>,
}

fn internal() -> crate::ConsolidationError {
    crate::ConsolidationError::Failed(bilibi_database::Error::Internal)
}

pub(crate) async fn book(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    group_id: i64,
) -> Result<Option<BookRow>> {
    book_where(client, tenant, "b.group_id = $2", group_id).await
}

pub(crate) async fn book_by_id(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
) -> Result<Option<BookRow>> {
    book_where(client, tenant, "b.id = $2", id).await
}

async fn book_where(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    condition: &str,
    id: i64,
) -> Result<Option<BookRow>> {
    Ok(client
        .query_opt(
            &format!(
                "SELECT b.id, b.group_id, g.name, b.company_id, \
                   COALESCE(c.name, 'Company unavailable'), b.name, b.currency_code, b.minor_units \
                 FROM finance_consolidation_books b \
                 JOIN finance_consolidation_groups g \
                   ON g.tenant_id = b.tenant_id AND g.id = b.group_id \
                 LEFT JOIN companies c ON c.tenant_id = b.tenant_id AND c.id = b.company_id \
                 WHERE b.tenant_id = $1 AND {condition}"
            ),
            &[&tenant, &id],
        )
        .await?
        .map(|row| BookRow {
            id: row.get(0),
            group_id: row.get(1),
            group_name: row.get(2),
            company_id: row.get(3),
            company_name: row.get(4),
            name: row.get(5),
            currency_code: row.get(6),
            minor_units: i64::from(row.get::<_, i16>(7)),
        }))
}

/// Lock the group's book for a change of its templates or entries.
pub(crate) async fn lock_book(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    group_id: i64,
) -> Result<Option<BookRow>> {
    if !lock(
        client,
        tenant,
        "finance_consolidation_books",
        "group_id",
        group_id,
    )
    .await?
    {
        return Ok(None);
    }
    book(client, tenant, group_id).await
}

pub(crate) async fn lock_book_by_id(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
) -> Result<Option<BookRow>> {
    if !lock(client, tenant, "finance_consolidation_books", "id", id).await? {
        return Ok(None);
    }
    book_by_id(client, tenant, id).await
}

async fn lock(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    table: &str,
    column: &str,
    id: i64,
) -> Result<bool> {
    Ok(client
        .query_opt(
            &format!("SELECT 1 FROM {table} WHERE tenant_id = $1 AND {column} = $2 FOR UPDATE"),
            &[&tenant, &id],
        )
        .await?
        .is_some())
}

pub(crate) async fn templates(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    book_id: i64,
) -> Result<Vec<TemplateRow>> {
    let rows = client
        .query(
            "SELECT t.id, t.book_id, t.code, t.name, t.active, \
               l.id, l.position, l.account_code, l.side, l.role \
             FROM finance_consolidation_templates t \
             LEFT JOIN finance_consolidation_template_lines l \
               ON l.tenant_id = t.tenant_id AND l.template_id = t.id \
             WHERE t.tenant_id = $1 AND t.book_id = $2 \
             ORDER BY t.id, l.position",
            &[&tenant, &book_id],
        )
        .await?;
    let mut templates: Vec<TemplateRow> = Vec::new();
    for row in &rows {
        let id: i64 = row.get(0);
        if templates.last().map(|template| template.id) != Some(id) {
            templates.push(TemplateRow {
                id,
                book_id: row.get(1),
                code: row.get(2),
                name: row.get(3),
                active: row.get(4),
                lines: Vec::new(),
            });
        }
        let Some(line_id) = row.get::<_, Option<i64>>(5) else {
            continue;
        };
        let side: String = row.get(8);
        let template = templates
            .last_mut()
            .expect("the template row was just pushed");
        template.lines.push(TemplateLineRow {
            id: line_id,
            position: row.get(6),
            account_code: row.get(7),
            side: side.parse().map_err(|_| internal())?,
            role: crate::LineRole::parse(&row.get::<_, String>(9))
                .unwrap_or(crate::LineRole::Other),
        });
    }
    Ok(templates)
}

pub(crate) async fn template(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
) -> Result<Option<TemplateRow>> {
    let book_id = client
        .query_opt(
            "SELECT book_id FROM finance_consolidation_templates \
             WHERE tenant_id = $1 AND id = $2",
            &[&tenant, &id],
        )
        .await?
        .map(|row| row.get::<_, i64>(0));
    let Some(book_id) = book_id else {
        return Ok(None);
    };
    Ok(templates(client, tenant, book_id)
        .await?
        .into_iter()
        .find(|template| template.id == id))
}

pub(crate) async fn lock_template(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
) -> Result<Option<TemplateRow>> {
    if !lock(client, tenant, "finance_consolidation_templates", "id", id).await? {
        return Ok(None);
    }
    template(client, tenant, id).await
}

pub(crate) async fn members(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    group_id: i64,
) -> Result<Vec<MemberRow>> {
    Ok(client
        .query(
            "SELECT m.id, m.group_id, m.company_id, \
               COALESCE(c.name, 'Company unavailable'), m.adjustment \
             FROM finance_consolidation_members m \
             LEFT JOIN companies c ON c.tenant_id = m.tenant_id AND c.id = m.company_id \
             WHERE m.tenant_id = $1 AND m.group_id = $2 \
             ORDER BY lower(COALESCE(c.name, '')), m.id",
            &[&tenant, &group_id],
        )
        .await?
        .into_iter()
        .map(|row| MemberRow {
            id: row.get(0),
            group_id: row.get(1),
            company_id: row.get(2),
            company_name: row.get(3),
            adjustment: row.get(4),
        })
        .collect())
}

/// A member of the group, as a counterpart or the adjustment company.
#[derive(Clone, Debug)]
pub(crate) struct MemberRow {
    pub id: i64,
    pub group_id: i64,
    pub company_id: i64,
    pub company_name: String,
    pub adjustment: bool,
}

pub(crate) async fn member(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
) -> Result<Option<MemberRow>> {
    Ok(client
        .query_opt(
            "SELECT m.id, m.group_id, m.company_id, \
               COALESCE(c.name, 'Company unavailable'), m.adjustment \
             FROM finance_consolidation_members m \
             LEFT JOIN companies c ON c.tenant_id = m.tenant_id AND c.id = m.company_id \
             WHERE m.tenant_id = $1 AND m.id = $2",
            &[&tenant, &id],
        )
        .await?
        .map(|row| MemberRow {
            id: row.get(0),
            group_id: row.get(1),
            company_id: row.get(2),
            company_name: row.get(3),
            adjustment: row.get(4),
        }))
}

/// Whether a member keeps elimination lines, so it cannot leave the group.
pub(crate) async fn member_used(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    member_id: i64,
) -> Result<bool> {
    Ok(client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM finance_consolidation_entry_lines \
             WHERE tenant_id = $1 AND counterpart_member_id = $2)",
            &[&tenant, &member_id],
        )
        .await?
        .get(0))
}

const ENTRY_COLUMNS: &str = "e.id, e.book_id, b.group_id, e.template_id, t.name, e.period, \
    e.description, e.status, e.reversal_of_entry_id, e.reversed_by_entry_id, \
    to_char(e.period, 'YYYY-MM-DD'), \
    e.prepared_by_user_id, e.prepared_by_impersonator_id, \
    e.posted_by_user_id, e.posted_by_impersonator_id, \
    e.reject_reason, e.rejected_by_user_id, e.rejected_by_impersonator_id, \
    l.id, l.position, l.account_code, l.side, l.amount, l.template_line_id, \
    l.counterpart_member_id, m.company_id, COALESCE(c.name, 'Company unavailable'), \
    b.currency_code, b.minor_units";

const ENTRY_FROM: &str = "finance_consolidation_entries e \
    JOIN finance_consolidation_books b ON b.tenant_id = e.tenant_id AND b.id = e.book_id \
    LEFT JOIN finance_consolidation_templates t \
      ON t.tenant_id = e.tenant_id AND t.id = e.template_id \
    LEFT JOIN finance_consolidation_entry_lines l \
      ON l.tenant_id = e.tenant_id AND l.entry_id = e.id \
    LEFT JOIN finance_consolidation_members m \
      ON m.tenant_id = l.tenant_id AND m.id = l.counterpart_member_id \
    LEFT JOIN companies c ON c.tenant_id = m.tenant_id AND c.id = m.company_id";

fn entry_of(row: &tokio_postgres::Row) -> Result<EntryRow> {
    let status: String = row.get(7);
    Ok(EntryRow {
        id: row.get(0),
        book_id: row.get(1),
        group_id: row.get(2),
        template_id: row.get(3),
        template_name: row.get(4),
        period: row.get::<_, String>(10).parse().map_err(|_| internal())?,
        description: row.get(6),
        status,
        reversal_of_entry_id: row.get(8),
        reversed_by_entry_id: row.get(9),
        prepared_by: row.get(11),
        prepared_by_impersonator: row.get(12),
        posted_by: row.get(13),
        posted_by_impersonator: row.get(14),
        reject_reason: row.get(15),
        rejected_by: row.get(16),
        rejected_by_impersonator: row.get(17),
        currency_code: row.get(27),
        minor_units: i64::from(row.get::<_, i16>(28)),
        lines: Vec::new(),
    })
}

/// Entries of a group, newest period first, narrowed by the filter.
pub(crate) async fn entries(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    filter: &EntryFilter,
) -> Result<Vec<EntryRow>> {
    let from = filter.from.map(|date| date.to_string());
    let to = filter.to.map(|date| date.to_string());
    let status = filter.status.map(|status| status.as_str().to_owned());
    let rows = client
        .query(
            &format!(
                "SELECT {ENTRY_COLUMNS} FROM {ENTRY_FROM} \
                 WHERE e.tenant_id = $1 AND b.group_id = $2 \
                   AND ($3::text IS NULL OR e.period >= $3::text::date) \
                   AND ($4::text IS NULL OR e.period <= $4::text::date) \
                   AND ($5::bigint IS NULL OR EXISTS ( \
                     SELECT 1 FROM finance_consolidation_entry_lines x \
                     JOIN finance_consolidation_members y \
                       ON y.tenant_id = x.tenant_id AND y.id = x.counterpart_member_id \
                     WHERE x.tenant_id = e.tenant_id AND x.entry_id = e.id \
                       AND y.company_id = $5)) \
                   AND ($6::text IS NULL OR e.status = $6) \
                 ORDER BY e.period DESC, e.id DESC, l.position"
            ),
            &[
                &tenant,
                &filter.group_id,
                &from,
                &to,
                &filter.counterpart_company_id,
                &status,
            ],
        )
        .await?;
    collect_entries(rows)
}

fn collect_entries(rows: Vec<tokio_postgres::Row>) -> Result<Vec<EntryRow>> {
    let mut entries: Vec<EntryRow> = Vec::new();
    for row in &rows {
        let id: i64 = row.get(0);
        if entries.last().map(|entry| entry.id) != Some(id) {
            entries.push(entry_of(row)?);
        }
        let Some(line_id) = row.get::<_, Option<i64>>(18) else {
            continue;
        };
        let side: String = row.get(21);
        let entry = entries.last_mut().expect("the entry row was just pushed");
        entry.lines.push(EntryLineRow {
            id: line_id,
            position: row.get(19),
            account_code: row.get(20),
            side: side.parse().map_err(|_| internal())?,
            amount: row.get(22),
            template_line_id: row.get(23),
            counterpart_member_id: row.get(24),
            counterpart_company_id: row.get(25),
            counterpart_company_name: row.get(26),
        });
    }
    Ok(entries)
}

pub(crate) async fn entry(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
) -> Result<Option<EntryRow>> {
    let rows = client
        .query(
            &format!(
                "SELECT {ENTRY_COLUMNS} FROM {ENTRY_FROM} \
                 WHERE e.tenant_id = $1 AND e.id = $2 ORDER BY l.position"
            ),
            &[&tenant, &id],
        )
        .await?;
    Ok(collect_entries(rows)?.pop())
}

pub(crate) async fn lock_entry(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    id: i64,
) -> Result<Option<EntryRow>> {
    if !lock(client, tenant, "finance_consolidation_entries", "id", id).await? {
        return Ok(None);
    }
    entry(client, tenant, id).await
}

/// The entry a template already made for a month, if any: a discarded or
/// reversed original no longer occupies it.
pub(crate) async fn entry_of_month(
    client: &(impl GenericClient + Sync),
    book_id: i64,
    template_id: i64,
    period: jiff::civil::Date,
) -> Result<Option<i64>> {
    Ok(client
        .query_opt(
            "SELECT id FROM finance_consolidation_entries \
             WHERE book_id = $1 AND template_id = $2 AND period = $3::text::date \
               AND reversal_of_entry_id IS NULL AND status NOT IN ('reversed', 'discarded')",
            &[&book_id, &template_id, &period.to_string()],
        )
        .await?
        .map(|row| row.get(0)))
}

/// The latest month before `period` that has original entries to repeat.
pub(crate) async fn latest_period_before(
    client: &(impl GenericClient + Sync),
    book_id: i64,
    period: jiff::civil::Date,
) -> Result<Option<jiff::civil::Date>> {
    Ok(client
        .query_opt(
            "SELECT to_char(max(period), 'YYYY-MM-DD') FROM finance_consolidation_entries \
             WHERE book_id = $1 AND period < $2::text::date \
               AND reversal_of_entry_id IS NULL AND status NOT IN ('reversed', 'discarded')",
            &[&book_id, &period.to_string()],
        )
        .await?
        .and_then(|row| row.get::<_, Option<String>>(0))
        .and_then(|text| text.parse().ok()))
}

/// Every original entry of one month that a repeat may copy.
pub(crate) async fn entries_of_month(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    book_id: i64,
    period: jiff::civil::Date,
) -> Result<Vec<EntryRow>> {
    let rows = client
        .query(
            &format!(
                "SELECT {ENTRY_COLUMNS} FROM {ENTRY_FROM} \
                 WHERE e.tenant_id = $1 AND e.book_id = $2 AND e.period = $3::text::date \
                   AND e.reversal_of_entry_id IS NULL AND e.status NOT IN ('reversed', 'discarded') \
                 ORDER BY e.id, l.position"
            ),
            &[&tenant, &book_id, &period.to_string()],
        )
        .await?;
    collect_entries(rows)
}

/// A reversal of this entry already prepared or posted, if any.
pub(crate) async fn open_reversal(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    entry_id: i64,
) -> Result<Option<i64>> {
    Ok(client
        .query_opt(
            "SELECT id FROM finance_consolidation_entries \
             WHERE tenant_id = $1 AND reversal_of_entry_id = $2 \
               AND status IN ('prepared', 'posted') ORDER BY id LIMIT 1",
            &[&tenant, &entry_id],
        )
        .await?
        .map(|row| row.get(0)))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_book(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    group_id: i64,
    company_id: i64,
    name: &str,
    currency_code: &str,
    minor_units: i64,
    user: i64,
    impersonator: Option<i64>,
) -> bilibi_database::Result<i64> {
    Ok(client
        .query_one(
            "INSERT INTO finance_consolidation_books \
               (tenant_id, group_id, company_id, name, currency_code, minor_units, \
                created_by_user_id, created_by_impersonator_id, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, clock_timestamp()) \
             RETURNING id",
            &[
                &tenant,
                &group_id,
                &company_id,
                &name,
                &currency_code,
                &(minor_units as i16),
                &user,
                &impersonator,
            ],
        )
        .await?
        .get(0))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_template(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    book_id: i64,
    code: &str,
    name: &str,
    user: i64,
    impersonator: Option<i64>,
) -> bilibi_database::Result<i64> {
    Ok(client
        .query_one(
            "INSERT INTO finance_consolidation_templates \
               (tenant_id, book_id, code, name, \
                created_by_user_id, created_by_impersonator_id, created_at, \
                updated_by_user_id, updated_by_impersonator_id, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp(), $5, $6, clock_timestamp()) \
             RETURNING id",
            &[&tenant, &book_id, &code, &name, &user, &impersonator],
        )
        .await?
        .get(0))
}

pub(crate) async fn insert_template_line(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    template_id: i64,
    position: i32,
    account_code: &str,
    side: LineSide,
    role: crate::LineRole,
) -> bilibi_database::Result<i64> {
    Ok(client
        .query_one(
            "INSERT INTO finance_consolidation_template_lines \
               (tenant_id, template_id, position, account_code, side, role) \
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
            &[
                &tenant,
                &template_id,
                &position,
                &account_code,
                &side.as_str(),
                &role.as_str(),
            ],
        )
        .await?
        .get(0))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn update_template(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    id: i64,
    name: &str,
    active: bool,
    user: i64,
    impersonator: Option<i64>,
) -> bilibi_database::Result<()> {
    client
        .execute(
            "UPDATE finance_consolidation_templates \
             SET name = $3, active = $4, \
               updated_by_user_id = $5, updated_by_impersonator_id = $6, \
               updated_at = clock_timestamp() \
             WHERE tenant_id = $1 AND id = $2",
            &[&tenant, &id, &name, &active, &user, &impersonator],
        )
        .await?;
    Ok(())
}

pub(crate) async fn update_template_line(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    id: i64,
    position: i32,
    account_code: &str,
    side: LineSide,
    role: crate::LineRole,
) -> bilibi_database::Result<()> {
    client
        .execute(
            "UPDATE finance_consolidation_template_lines \
             SET position = $3, account_code = $4, side = $5, role = $6 \
             WHERE tenant_id = $1 AND id = $2",
            &[
                &tenant,
                &id,
                &position,
                &account_code,
                &side.as_str(),
                &role.as_str(),
            ],
        )
        .await?;
    Ok(())
}

pub(crate) async fn delete_template_line(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    id: i64,
) -> bilibi_database::Result<()> {
    client
        .execute(
            "DELETE FROM finance_consolidation_template_lines \
             WHERE tenant_id = $1 AND id = $2",
            &[&tenant, &id],
        )
        .await?;
    Ok(())
}

/// Move existing lines out of the way of new positions.
pub(crate) async fn shift_template_lines(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    template_id: i64,
) -> bilibi_database::Result<()> {
    client
        .execute(
            "UPDATE finance_consolidation_template_lines \
             SET position = position + 1000 WHERE tenant_id = $1 AND template_id = $2",
            &[&tenant, &template_id],
        )
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_entry(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    book_id: i64,
    template_id: Option<i64>,
    period: jiff::civil::Date,
    description: &str,
    status: &str,
    reversal_of: Option<i64>,
    prepared_by: i64,
    prepared_by_impersonator: Option<i64>,
    posted_by: Option<i64>,
    posted_by_impersonator: Option<i64>,
) -> bilibi_database::Result<i64> {
    Ok(client
        .query_one(
            "INSERT INTO finance_consolidation_entries \
               (tenant_id, book_id, template_id, period, description, status, \
                reversal_of_entry_id, prepared_by_user_id, prepared_by_impersonator_id, \
                prepared_at, posted_by_user_id, posted_by_impersonator_id, posted_at) \
             VALUES ($1, $2, $3, $4::text::date, $5, $6, $7, $8, $9, clock_timestamp(), \
                $10::bigint, $11::bigint, \
                CASE WHEN $10::bigint IS NULL THEN NULL ELSE clock_timestamp() END) \
             RETURNING id",
            &[
                &tenant,
                &book_id,
                &template_id,
                &period.to_string(),
                &description,
                &status,
                &reversal_of,
                &prepared_by,
                &prepared_by_impersonator,
                &posted_by,
                &posted_by_impersonator,
            ],
        )
        .await?
        .get(0))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_entry_line(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    entry_id: i64,
    position: i32,
    account_code: &str,
    side: LineSide,
    amount: Decimal,
    template_line_id: Option<i64>,
    counterpart_member_id: i64,
) -> bilibi_database::Result<i64> {
    Ok(client
        .query_one(
            "INSERT INTO finance_consolidation_entry_lines \
               (tenant_id, entry_id, position, account_code, side, amount, \
                template_line_id, counterpart_member_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id",
            &[
                &tenant,
                &entry_id,
                &position,
                &account_code,
                &side.as_str(),
                &amount,
                &template_line_id,
                &counterpart_member_id,
            ],
        )
        .await?
        .get(0))
}

pub(crate) async fn mark_posted(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    id: i64,
    user: i64,
    impersonator: Option<i64>,
) -> bilibi_database::Result<()> {
    client
        .execute(
            "UPDATE finance_consolidation_entries \
             SET status = 'posted', posted_by_user_id = $3, \
               posted_by_impersonator_id = $4, posted_at = clock_timestamp() \
             WHERE tenant_id = $1 AND id = $2",
            &[&tenant, &id, &user, &impersonator],
        )
        .await?;
    Ok(())
}

pub(crate) async fn mark_reversed(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    id: i64,
    reversal: i64,
) -> bilibi_database::Result<()> {
    client
        .execute(
            "UPDATE finance_consolidation_entries \
             SET status = 'reversed', reversed_by_entry_id = $3 \
             WHERE tenant_id = $1 AND id = $2",
            &[&tenant, &id, &reversal],
        )
        .await?;
    Ok(())
}

pub(crate) async fn mark_discarded(
    client: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    id: i64,
    reason: &str,
    user: i64,
    impersonator: Option<i64>,
) -> bilibi_database::Result<()> {
    client
        .execute(
            "UPDATE finance_consolidation_entries \
             SET status = 'discarded', reject_reason = $3, rejected_by_user_id = $4, \
               rejected_by_impersonator_id = $5, rejected_at = clock_timestamp() \
             WHERE tenant_id = $1 AND id = $2",
            &[&tenant, &id, &reason, &user, &impersonator],
        )
        .await?;
    Ok(())
}

/// One elimination line whose counterpart company is not readable: the member
/// row is missing, so no pair can be built from it. The check lists it as
/// unassigned instead of guessing a company from the entry's text.
#[derive(Clone, Debug)]
pub(crate) struct UnassignedLine {
    pub entry_id: i64,
    pub period: String,
    pub description: String,
    pub template_name: String,
    pub account_code: String,
    pub side: String,
    pub amount: Decimal,
    pub counterpart_member_id: i64,
    pub counterpart_company_id: Option<i64>,
    pub counterpart_company_name: Option<String>,
}

/// Lines in the month pair that no pair could be built from, bounded by the book.
pub(crate) async fn unassigned_lines(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    book_id: i64,
    from: jiff::civil::Date,
    to: jiff::civil::Date,
) -> Result<Vec<UnassignedLine>> {
    let from = from.to_string();
    let to = to.to_string();
    Ok(client
        .query(
            "SELECT e.id, to_char(e.period, 'YYYY-MM'), e.description, \
               COALESCE(t.name, ''), l.account_code, l.side, l.amount, \
               l.counterpart_member_id, m.company_id, c.name \
             FROM finance_consolidation_entries e \
             JOIN finance_consolidation_books b \
               ON b.tenant_id = e.tenant_id AND b.id = e.book_id \
             JOIN finance_consolidation_entry_lines l \
               ON l.tenant_id = e.tenant_id AND l.entry_id = e.id \
             LEFT JOIN finance_consolidation_templates t \
               ON t.tenant_id = e.tenant_id AND t.id = e.template_id \
             LEFT JOIN finance_consolidation_members m \
               ON m.tenant_id = l.tenant_id AND m.id = l.counterpart_member_id \
             LEFT JOIN companies c ON c.tenant_id = m.tenant_id AND c.id = m.company_id \
             WHERE e.tenant_id = $1 AND b.id = $2 AND e.status <> 'discarded' \
               AND e.period >= $3::text::date AND e.period <= $4::text::date \
               AND m.id IS NULL \
             ORDER BY e.id, l.position",
            &[&tenant, &book_id, &from, &to],
        )
        .await?
        .into_iter()
        .map(|row| UnassignedLine {
            entry_id: row.get(0),
            period: row.get(1),
            description: row.get(2),
            template_name: row.get(3),
            account_code: row.get(4),
            side: row.get(5),
            amount: row.get(6),
            counterpart_member_id: row.get(7),
            counterpart_company_id: row.get(8),
            counterpart_company_name: row.get(9),
        })
        .collect())
}
