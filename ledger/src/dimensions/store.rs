//! PostgreSQL queries and row mapping for `finance_ledger_dimensions`,
//! `finance_ledger_dimension_values`, and `finance_ledger_dimension_rules`.
use super::{
    Dimension, DimensionRequirement, DimensionRule, DimensionSummary, DimensionValue,
    ValidDimension, ValidDimensionChange, ValidDimensionRule, ValidDimensionRuleChange,
    ValidDimensionValue, ValidDimensionValueChange,
};
use crate::{AccountType, LedgerError, Result};
use bilibi_agent_api::OperationClient;
use bilibi_database::Error;
use jiff::Timestamp;
use tokio_postgres::{GenericClient, Row};

const ISO_TS: &str = "YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"";

fn parse_ts(text: String) -> Result<Timestamp> {
    text.parse()
        .map_err(|_| LedgerError::Failed(Error::Internal))
}

fn parse_account_type(text: &str) -> Result<AccountType> {
    AccountType::parse(text).ok_or(LedgerError::Failed(Error::Internal))
}

fn parse_requirement(text: &str) -> Result<DimensionRequirement> {
    DimensionRequirement::parse(text).ok_or(LedgerError::Failed(Error::Internal))
}

fn dimension_select() -> String {
    format!(
        "id,code,name,description,is_active,created_by_user_id,created_by_impersonator_id,\
         to_char(created_at AT TIME ZONE 'UTC','{ISO_TS}') AS created_at,\
         to_char(updated_at AT TIME ZONE 'UTC','{ISO_TS}') AS updated_at"
    )
}

fn dimension_from_row(row: &Row) -> Result<Dimension> {
    Ok(Dimension {
        id: row.get("id"),
        code: row.get("code"),
        name: row.get("name"),
        description: row.get("description"),
        is_active: row.get("is_active"),
        created_by_user_id: row.get("created_by_user_id"),
        created_by_impersonator_id: row.get("created_by_impersonator_id"),
        created_at: parse_ts(row.get("created_at"))?,
        updated_at: parse_ts(row.get("updated_at"))?,
    })
}

fn value_select() -> String {
    format!(
        "id,dimension_id,code,name,description,is_active,created_by_user_id,\
         created_by_impersonator_id,\
         to_char(created_at AT TIME ZONE 'UTC','{ISO_TS}') AS created_at,\
         to_char(updated_at AT TIME ZONE 'UTC','{ISO_TS}') AS updated_at"
    )
}

fn value_from_row(row: &Row) -> Result<DimensionValue> {
    Ok(DimensionValue {
        id: row.get("id"),
        dimension_id: row.get("dimension_id"),
        code: row.get("code"),
        name: row.get("name"),
        description: row.get("description"),
        is_active: row.get("is_active"),
        created_by_user_id: row.get("created_by_user_id"),
        created_by_impersonator_id: row.get("created_by_impersonator_id"),
        created_at: parse_ts(row.get("created_at"))?,
        updated_at: parse_ts(row.get("updated_at"))?,
    })
}

fn rule_select() -> String {
    format!(
        "r.id,r.dimension_id,d.code AS dimension_code,d.name AS dimension_name,\
         r.account_kind,r.account_code_from,r.account_code_to,r.requirement,r.priority,\
         r.created_by_user_id,r.created_by_impersonator_id,\
         to_char(r.created_at AT TIME ZONE 'UTC','{ISO_TS}') AS created_at,\
         to_char(r.updated_at AT TIME ZONE 'UTC','{ISO_TS}') AS updated_at"
    )
}

fn rule_from_row(row: &Row) -> Result<DimensionRule> {
    let account_kind = row
        .get::<_, Option<String>>("account_kind")
        .as_deref()
        .map(parse_account_type)
        .transpose()?;
    Ok(DimensionRule {
        id: row.get("id"),
        dimension_id: row.get("dimension_id"),
        dimension_code: row.get("dimension_code"),
        dimension_name: row.get("dimension_name"),
        account_kind,
        account_code_from: row.get("account_code_from"),
        account_code_to: row.get("account_code_to"),
        requirement: parse_requirement(row.get("requirement"))?,
        priority: row.get("priority"),
        created_by_user_id: row.get("created_by_user_id"),
        created_by_impersonator_id: row.get("created_by_impersonator_id"),
        created_at: parse_ts(row.get("created_at"))?,
        updated_at: parse_ts(row.get("updated_at"))?,
    })
}

pub(crate) async fn list_dimensions(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    active_only: bool,
) -> Result<Vec<Dimension>> {
    let rows = client
        .query(
            &format!(
                "SELECT {} FROM finance_ledger_dimensions \
                 WHERE tenant_id=$1 AND company_id=$2 AND (NOT $3 OR is_active) \
                 ORDER BY code ASC",
                dimension_select()
            ),
            &[&tenant, &company_id, &active_only],
        )
        .await?;
    rows.iter().map(dimension_from_row).collect()
}

pub(crate) async fn list_dimension_summaries(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    active_only: bool,
) -> Result<Vec<DimensionSummary>> {
    let rows = client
        .query(
            &format!(
                "SELECT d.id,d.code,d.name,d.description,d.is_active,\
                        d.created_by_user_id,d.created_by_impersonator_id,\
                        to_char(d.created_at AT TIME ZONE 'UTC','{ISO_TS}') AS created_at,\
                        to_char(d.updated_at AT TIME ZONE 'UTC','{ISO_TS}') AS updated_at,\
                        COALESCE(v.value_count, 0)::bigint AS value_count,\
                        COALESCE(v.active_value_count, 0)::bigint AS active_value_count,\
                        COALESCE(r.rule_count, 0)::bigint AS rule_count \
                 FROM finance_ledger_dimensions d \
                 LEFT JOIN ( \
                   SELECT dimension_id, count(*) AS value_count, \
                          count(*) FILTER (WHERE is_active) AS active_value_count \
                   FROM finance_ledger_dimension_values \
                   WHERE tenant_id=$1 AND company_id=$2 \
                   GROUP BY dimension_id \
                 ) v ON v.dimension_id = d.id \
                 LEFT JOIN ( \
                   SELECT dimension_id, count(*) AS rule_count \
                   FROM finance_ledger_dimension_rules \
                   WHERE tenant_id=$1 AND company_id=$2 \
                   GROUP BY dimension_id \
                 ) r ON r.dimension_id = d.id \
                 WHERE d.tenant_id=$1 AND d.company_id=$2 AND (NOT $3 OR d.is_active) \
                 ORDER BY d.code ASC"
            ),
            &[&tenant, &company_id, &active_only],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(DimensionSummary {
                dimension: dimension_from_row(row)?,
                value_count: row.get("value_count"),
                active_value_count: row.get("active_value_count"),
                rule_count: row.get("rule_count"),
            })
        })
        .collect()
}

pub(crate) async fn find_dimension(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    dimension_id: i64,
) -> Result<Option<Dimension>> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {} FROM finance_ledger_dimensions \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                dimension_select()
            ),
            &[&tenant, &company_id, &dimension_id],
        )
        .await?;
    row.as_ref().map(dimension_from_row).transpose()
}

pub(crate) async fn find_dimension_by_code(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    code: &str,
) -> Result<Option<Dimension>> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {} FROM finance_ledger_dimensions \
                 WHERE tenant_id=$1 AND company_id=$2 AND code=$3",
                dimension_select()
            ),
            &[&tenant, &company_id, &code],
        )
        .await?;
    row.as_ref().map(dimension_from_row).transpose()
}

pub(crate) async fn insert_dimension(
    sql: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    actor: i64,
    impersonator: Option<i64>,
    valid: &ValidDimension,
) -> std::result::Result<Dimension, Error> {
    let row = sql
        .query_one(
            &format!(
                "INSERT INTO finance_ledger_dimensions \
                 (tenant_id,company_id,code,name,description,is_active,\
                  created_by_user_id,created_by_impersonator_id) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8) RETURNING {}",
                dimension_select()
            ),
            &[
                &tenant,
                &company_id,
                &valid.code,
                &valid.name,
                &valid.description,
                &valid.is_active,
                &actor,
                &impersonator,
            ],
        )
        .await?;
    dimension_from_row(&row).map_err(|_| Error::Internal)
}

pub(crate) async fn update_dimension(
    sql: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    dimension_id: i64,
    valid: &ValidDimensionChange,
) -> std::result::Result<Dimension, Error> {
    let row = sql
        .query_one(
            &format!(
                "UPDATE finance_ledger_dimensions \
                 SET name=$4, description=$5, is_active=$6 \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 \
                 RETURNING {}",
                dimension_select()
            ),
            &[
                &tenant,
                &company_id,
                &dimension_id,
                &valid.name,
                &valid.description,
                &valid.is_active,
            ],
        )
        .await?;
    dimension_from_row(&row).map_err(|_| Error::Internal)
}

pub(crate) async fn list_values(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    dimension_id: i64,
    active_only: bool,
) -> Result<Vec<DimensionValue>> {
    let rows = client
        .query(
            &format!(
                "SELECT {} FROM finance_ledger_dimension_values \
                 WHERE tenant_id=$1 AND company_id=$2 AND dimension_id=$3 \
                   AND (NOT $4 OR is_active) \
                 ORDER BY code ASC",
                value_select()
            ),
            &[&tenant, &company_id, &dimension_id, &active_only],
        )
        .await?;
    rows.iter().map(value_from_row).collect()
}

pub(crate) async fn list_values_by_ids(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    value_ids: &[i64],
) -> Result<Vec<DimensionValue>> {
    let mut value_ids = value_ids.to_vec();
    value_ids.sort_unstable();
    value_ids.dedup();
    if value_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = client
        .query(
            &format!(
                "SELECT {} FROM finance_ledger_dimension_values \
                 WHERE tenant_id=$1 AND company_id=$2 AND id = ANY($3) \
                 ORDER BY dimension_id ASC, code ASC",
                value_select()
            ),
            &[&tenant, &company_id, &value_ids],
        )
        .await?;
    rows.iter().map(value_from_row).collect()
}

pub(crate) async fn find_value(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    value_id: i64,
) -> Result<Option<DimensionValue>> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {} FROM finance_ledger_dimension_values \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                value_select()
            ),
            &[&tenant, &company_id, &value_id],
        )
        .await?;
    row.as_ref().map(value_from_row).transpose()
}

pub(crate) async fn find_value_by_code_ci(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    dimension_id: i64,
    code: &str,
) -> Result<Option<DimensionValue>> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {} FROM finance_ledger_dimension_values \
                 WHERE tenant_id=$1 AND company_id=$2 AND dimension_id=$3 \
                   AND lower(code)=lower($4)",
                value_select()
            ),
            &[&tenant, &company_id, &dimension_id, &code],
        )
        .await?;
    row.as_ref().map(value_from_row).transpose()
}

pub(crate) async fn insert_value(
    sql: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    actor: i64,
    impersonator: Option<i64>,
    valid: &ValidDimensionValue,
) -> std::result::Result<DimensionValue, Error> {
    let row = sql
        .query_one(
            &format!(
                "INSERT INTO finance_ledger_dimension_values \
                 (tenant_id,company_id,dimension_id,code,name,description,is_active,\
                  created_by_user_id,created_by_impersonator_id) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) RETURNING {}",
                value_select()
            ),
            &[
                &tenant,
                &company_id,
                &valid.dimension_id,
                &valid.code,
                &valid.name,
                &valid.description,
                &valid.is_active,
                &actor,
                &impersonator,
            ],
        )
        .await?;
    value_from_row(&row).map_err(|_| Error::Internal)
}

pub(crate) async fn update_value(
    sql: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    value_id: i64,
    valid: &ValidDimensionValueChange,
) -> std::result::Result<DimensionValue, Error> {
    let row = sql
        .query_one(
            &format!(
                "UPDATE finance_ledger_dimension_values \
                 SET name=$4, description=$5, is_active=$6 \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 \
                 RETURNING {}",
                value_select()
            ),
            &[
                &tenant,
                &company_id,
                &value_id,
                &valid.name,
                &valid.description,
                &valid.is_active,
            ],
        )
        .await?;
    value_from_row(&row).map_err(|_| Error::Internal)
}

pub(crate) async fn list_rules(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    dimension_id: Option<i64>,
) -> Result<Vec<DimensionRule>> {
    let rows = client
        .query(
            &format!(
                "SELECT {} FROM finance_ledger_dimension_rules r \
                 JOIN finance_ledger_dimensions d \
                   ON d.id = r.dimension_id AND d.company_id = r.company_id \
                 WHERE r.tenant_id=$1 AND r.company_id=$2 \
                   AND ($3::bigint IS NULL OR r.dimension_id=$3) \
                 ORDER BY d.code ASC, r.priority DESC, \
                          (r.account_kind IS NOT NULL) ASC, \
                          r.account_code_from COLLATE \"C\" ASC NULLS LAST, \
                          r.account_kind ASC NULLS LAST, r.id ASC",
                rule_select()
            ),
            &[&tenant, &company_id, &dimension_id],
        )
        .await?;
    rows.iter().map(rule_from_row).collect()
}

pub(crate) async fn find_rule(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    rule_id: i64,
) -> Result<Option<DimensionRule>> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {} FROM finance_ledger_dimension_rules r \
                 JOIN finance_ledger_dimensions d \
                   ON d.id = r.dimension_id AND d.company_id = r.company_id \
                 WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id=$3",
                rule_select()
            ),
            &[&tenant, &company_id, &rule_id],
        )
        .await?;
    row.as_ref().map(rule_from_row).transpose()
}

pub(crate) async fn insert_rule(
    sql: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    actor: i64,
    impersonator: Option<i64>,
    valid: &ValidDimensionRule,
) -> std::result::Result<DimensionRule, Error> {
    let kind = valid.account_kind.map(AccountType::as_str);
    let requirement = valid.requirement.as_str();
    let row = sql
        .query_one(
            &format!(
                "WITH inserted AS ( \
                   INSERT INTO finance_ledger_dimension_rules \
                   (tenant_id,company_id,dimension_id,account_kind,\
                    account_code_from,account_code_to,requirement,priority,\
                    created_by_user_id,created_by_impersonator_id) \
                   VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING * \
                 ) \
                 SELECT {} FROM inserted r \
                 JOIN finance_ledger_dimensions d \
                   ON d.id = r.dimension_id AND d.company_id = r.company_id",
                rule_select()
            ),
            &[
                &tenant,
                &company_id,
                &valid.dimension_id,
                &kind,
                &valid.account_code_from,
                &valid.account_code_to,
                &requirement,
                &valid.priority,
                &actor,
                &impersonator,
            ],
        )
        .await?;
    rule_from_row(&row).map_err(|_| Error::Internal)
}

pub(crate) async fn update_rule(
    sql: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    rule_id: i64,
    valid: &ValidDimensionRuleChange,
) -> std::result::Result<DimensionRule, Error> {
    let kind = valid.account_kind.map(AccountType::as_str);
    let requirement = valid.requirement.as_str();
    let row = sql
        .query_one(
            &format!(
                "WITH updated AS ( \
                   UPDATE finance_ledger_dimension_rules \
                   SET account_kind=$4, account_code_from=$5, account_code_to=$6, \
                       requirement=$7, priority=$8 \
                   WHERE tenant_id=$1 AND company_id=$2 AND id=$3 \
                   RETURNING * \
                 ) \
                 SELECT {} FROM updated r \
                 JOIN finance_ledger_dimensions d \
                   ON d.id = r.dimension_id AND d.company_id = r.company_id",
                rule_select()
            ),
            &[
                &tenant,
                &company_id,
                &rule_id,
                &kind,
                &valid.account_code_from,
                &valid.account_code_to,
                &requirement,
                &valid.priority,
            ],
        )
        .await?;
    rule_from_row(&row).map_err(|_| Error::Internal)
}

pub(crate) async fn delete_rule(
    sql: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    rule_id: i64,
) -> std::result::Result<(), Error> {
    let deleted = sql
        .execute(
            "DELETE FROM finance_ledger_dimension_rules \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&tenant, &company_id, &rule_id],
        )
        .await?;
    if deleted != 1 {
        return Err(Error::NotFound);
    }
    Ok(())
}
