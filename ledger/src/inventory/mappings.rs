//! Inventory role-to-account mappings and append-only change history.
use super::{
    InventoryAccountRole, InventoryCounterpartRole, InventoryMapping, InventoryMappingChange,
    NewInventoryMapping,
};
use crate::{accounts, people, AccountType, FieldError, LedgerError, Result};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use jiff::Timestamp;
use serde_json::{json, Value};
use tokio_postgres::Row;

const REASON_LIMIT: usize = 500;
const ISO_TS: &str = "YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"";

fn parse_ts(raw: String) -> Result<Timestamp> {
    raw.parse()
        .map_err(|_| LedgerError::Failed(Error::Internal))
}

fn clean_reason(raw: Option<&str>) -> std::result::Result<Option<String>, FieldError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > REASON_LIMIT {
        return Err(FieldError::new(
            "reason",
            format!("should be at most {REASON_LIMIT} character(s)"),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

fn mapping_from_row(row: &Row) -> Result<InventoryMapping> {
    Ok(InventoryMapping {
        id: row.get("id"),
        account_role: InventoryAccountRole::parse(row.get("account_role"))
            .ok_or(LedgerError::Failed(Error::Internal))?,
        counterpart_role: InventoryCounterpartRole::parse(row.get("counterpart_role"))
            .ok_or(LedgerError::Failed(Error::Internal))?,
        inventory_account_id: row.get("inventory_account_id"),
        inventory_account_code: row.get("inventory_account_code"),
        inventory_account_name: row.get("inventory_account_name"),
        counterpart_account_id: row.get("counterpart_account_id"),
        counterpart_account_code: row.get("counterpart_account_code"),
        counterpart_account_name: row.get("counterpart_account_name"),
        created_at: parse_ts(row.get("created_at"))?,
        updated_at: parse_ts(row.get("updated_at"))?,
    })
}

pub(crate) async fn list(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
) -> Result<Vec<InventoryMapping>> {
    let rows = client
        .query(
            &format!(
                "SELECT m.id, m.account_role, m.counterpart_role,
                        m.inventory_account_id, ia.code AS inventory_account_code, ia.name AS inventory_account_name,
                        m.counterpart_account_id, ca.code AS counterpart_account_code, ca.name AS counterpart_account_name,
                        to_char(m.created_at AT TIME ZONE 'UTC', '{ISO_TS}') AS created_at,
                        to_char(m.updated_at AT TIME ZONE 'UTC', '{ISO_TS}') AS updated_at
                 FROM finance_ledger_inventory_mappings m
                 JOIN finance_ledger_accounts ia
                   ON ia.company_id = m.company_id AND ia.id = m.inventory_account_id
                 JOIN finance_ledger_accounts ca
                   ON ca.company_id = m.company_id AND ca.id = m.counterpart_account_id
                 WHERE m.tenant_id = $1 AND m.company_id = $2
                 ORDER BY m.account_role, m.counterpart_role"
            ),
            &[&tenant, &company_id],
        )
        .await?;
    rows.iter().map(mapping_from_row).collect()
}

/// The accounts mapped as a goods-received-not-invoiced counterpart.
pub(crate) async fn goods_received_accounts(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
) -> Result<Vec<i64>> {
    let rows = client
        .query(
            "SELECT DISTINCT counterpart_account_id FROM finance_ledger_inventory_mappings
             WHERE tenant_id = $1 AND company_id = $2
               AND counterpart_role = 'goods_received_not_invoiced'
             ORDER BY counterpart_account_id",
            &[&tenant, &company_id],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

pub(crate) async fn find_pair(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    account_role: InventoryAccountRole,
    counterpart_role: InventoryCounterpartRole,
) -> Result<Option<InventoryMapping>> {
    let row = client
        .query_opt(
            &format!(
                "SELECT m.id, m.account_role, m.counterpart_role,
                        m.inventory_account_id, ia.code AS inventory_account_code, ia.name AS inventory_account_name,
                        m.counterpart_account_id, ca.code AS counterpart_account_code, ca.name AS counterpart_account_name,
                        to_char(m.created_at AT TIME ZONE 'UTC', '{ISO_TS}') AS created_at,
                        to_char(m.updated_at AT TIME ZONE 'UTC', '{ISO_TS}') AS updated_at
                 FROM finance_ledger_inventory_mappings m
                 JOIN finance_ledger_accounts ia
                   ON ia.company_id = m.company_id AND ia.id = m.inventory_account_id
                 JOIN finance_ledger_accounts ca
                   ON ca.company_id = m.company_id AND ca.id = m.counterpart_account_id
                 WHERE m.tenant_id = $1 AND m.company_id = $2
                   AND m.account_role = $3 AND m.counterpart_role = $4"
            ),
            &[
                &tenant,
                &company_id,
                &account_role.as_str(),
                &counterpart_role.as_str(),
            ],
        )
        .await?;
    row.as_ref().map(mapping_from_row).transpose()
}

pub(crate) struct ValidatedMapping {
    pub account_role: InventoryAccountRole,
    pub counterpart_role: InventoryCounterpartRole,
    pub inventory_account: crate::Account,
    pub counterpart_account: crate::Account,
    pub reason: Option<String>,
    pub existing: Option<InventoryMapping>,
}

pub(crate) async fn validate_upsert(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    new: &NewInventoryMapping,
) -> Result<ValidatedMapping> {
    let mut errors = Vec::new();
    let reason = match clean_reason(new.reason.as_deref()) {
        Ok(r) => r,
        Err(err) => {
            errors.push(err);
            None
        }
    };
    let all = accounts::list(client, tenant, company_id).await?;
    let inv = all
        .iter()
        .find(|a| a.id == new.inventory_account_id)
        .cloned();
    let cp = all
        .iter()
        .find(|a| a.id == new.counterpart_account_id)
        .cloned();

    match &inv {
        None => errors.push(FieldError::new(
            "inventory_account_id",
            "is not an account of this company",
        )),
        Some(a) if a.is_group => errors.push(FieldError::new(
            "inventory_account_id",
            "is an account group and takes no postings",
        )),
        Some(a) if !a.active => errors.push(FieldError::new("inventory_account_id", "is inactive")),
        Some(a) if a.account_type != AccountType::Asset => errors.push(FieldError::new(
            "inventory_account_id",
            "must be an asset account",
        )),
        Some(_) => {}
    }

    match &cp {
        None => errors.push(FieldError::new(
            "counterpart_account_id",
            "is not an account of this company",
        )),
        Some(a) if a.is_group => errors.push(FieldError::new(
            "counterpart_account_id",
            "is an account group and takes no postings",
        )),
        Some(a) if !a.active => {
            errors.push(FieldError::new("counterpart_account_id", "is inactive"))
        }
        Some(_) => {}
    }

    if !errors.is_empty() {
        return Err(LedgerError::Invalid(errors));
    }

    let existing = find_pair(
        client,
        tenant,
        company_id,
        new.account_role,
        new.counterpart_role,
    )
    .await?;

    Ok(ValidatedMapping {
        account_role: new.account_role,
        counterpart_role: new.counterpart_role,
        inventory_account: inv.ok_or(LedgerError::AccountNotFound)?,
        counterpart_account: cp.ok_or(LedgerError::AccountNotFound)?,
        reason,
        existing,
    })
}

pub(crate) async fn upsert_on(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    new: &NewInventoryMapping,
) -> Result<InventoryMapping> {
    let tenant = scope.tenant();
    let valid = validate_upsert(tx.sql(), tenant, company_id, new).await?;
    if let Some(existing) = &valid.existing {
        if existing.inventory_account_id == valid.inventory_account.id
            && existing.counterpart_account_id == valid.counterpart_account.id
        {
            return Ok(existing.clone());
        }
    }
    let (actor, impersonator) = people(scope);
    let role_str = valid.account_role.as_str();
    let cp_str = valid.counterpart_role.as_str();
    let inv_id = valid.inventory_account.id;
    let cp_id = valid.counterpart_account.id;
    let reason = valid.reason.clone();
    let existing = valid.existing.clone();

    let id = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                let (mapping_id, action, old_inv, old_cp, old_json) = if let Some(prev) = &existing
                {
                    let row = sql
                        .query_one(
                            "UPDATE finance_ledger_inventory_mappings
                             SET inventory_account_id = $4,
                                 counterpart_account_id = $5,
                                 updated_by_user_id = $6,
                                 updated_by_impersonator_id = $7,
                                 updated_at = clock_timestamp()
                             WHERE tenant_id = $1 AND company_id = $2 AND id = $3
                             RETURNING id",
                            &[
                                &tenant,
                                &company_id,
                                &prev.id,
                                &inv_id,
                                &cp_id,
                                &actor,
                                &impersonator,
                            ],
                        )
                        .await?;
                    (
                        row.get::<_, i64>(0),
                        "updated",
                        Some(prev.inventory_account_id),
                        Some(prev.counterpart_account_id),
                        json!({
                            "account_role": role_str,
                            "counterpart_role": cp_str,
                            "inventory_account_id": prev.inventory_account_id,
                            "counterpart_account_id": prev.counterpart_account_id,
                        }),
                    )
                } else {
                    let row = sql
                        .query_one(
                            "INSERT INTO finance_ledger_inventory_mappings (
                               tenant_id, company_id, account_role, counterpart_role,
                               inventory_account_id, counterpart_account_id,
                               created_by_user_id, created_by_impersonator_id,
                               updated_by_user_id, updated_by_impersonator_id
                             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $7, $8)
                             RETURNING id",
                            &[
                                &tenant,
                                &company_id,
                                &role_str,
                                &cp_str,
                                &inv_id,
                                &cp_id,
                                &actor,
                                &impersonator,
                            ],
                        )
                        .await?;
                    (row.get::<_, i64>(0), "created", None, None, Value::Null)
                };

                changes.push(Change {
                    kind: "finance.ledger.inventory_mapping".into(),
                    id: mapping_id,
                    old: old_json,
                    new: json!({
                        "company_id": company_id,
                        "account_role": role_str,
                        "counterpart_role": cp_str,
                        "inventory_account_id": inv_id,
                        "counterpart_account_id": cp_id,
                    }),
                });

                let change_row = sql
                    .query_one(
                        "INSERT INTO finance_ledger_inventory_mapping_changes (
                           tenant_id, company_id, mapping_id, action,
                           account_role, counterpart_role,
                           old_inventory_account_id, new_inventory_account_id,
                           old_counterpart_account_id, new_counterpart_account_id,
                           reason, changed_by_user_id, changed_by_impersonator_id
                         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
                         RETURNING id",
                        &[
                            &tenant,
                            &company_id,
                            &mapping_id,
                            &action,
                            &role_str,
                            &cp_str,
                            &old_inv,
                            &inv_id,
                            &old_cp,
                            &cp_id,
                            &reason,
                            &actor,
                            &impersonator,
                        ],
                    )
                    .await?;
                changes.push(Change {
                    kind: "finance.ledger.inventory_mapping_change".into(),
                    id: change_row.get(0),
                    old: Value::Null,
                    new: json!({
                        "company_id": company_id,
                        "mapping_id": mapping_id,
                        "action": action,
                        "account_role": role_str,
                        "counterpart_role": cp_str,
                        "old_inventory_account_id": old_inv,
                        "new_inventory_account_id": inv_id,
                        "old_counterpart_account_id": old_cp,
                        "new_counterpart_account_id": cp_id,
                        "reason": reason,
                    }),
                });
                Ok((mapping_id, changes))
            })
        })
        .await?;

    let saved = find_pair(
        tx.sql(),
        tenant,
        company_id,
        valid.account_role,
        valid.counterpart_role,
    )
    .await?
    .filter(|m| m.id == id)
    .ok_or(LedgerError::InventoryMappingNotFound)?;
    Ok(saved)
}

pub(crate) async fn remove_on(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    account_role: InventoryAccountRole,
    counterpart_role: InventoryCounterpartRole,
    reason: Option<&str>,
) -> Result<()> {
    let tenant = scope.tenant();
    let reason = clean_reason(reason).map_err(|e| LedgerError::Invalid(vec![e]))?;
    let existing = find_pair(tx.sql(), tenant, company_id, account_role, counterpart_role)
        .await?
        .ok_or(LedgerError::InventoryMappingNotFound)?;
    let (actor, impersonator) = people(scope);
    let role_str = account_role.as_str();
    let cp_str = counterpart_role.as_str();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let deleted = sql
                .execute(
                    "DELETE FROM finance_ledger_inventory_mappings
                     WHERE tenant_id = $1 AND company_id = $2 AND id = $3",
                    &[&tenant, &company_id, &existing.id],
                )
                .await?;
            if deleted == 0 {
                return Err(Error::NotFound);
            }
            let change_row = sql
                .query_one(
                    "INSERT INTO finance_ledger_inventory_mapping_changes (
                       tenant_id, company_id, mapping_id, action,
                       account_role, counterpart_role,
                       old_inventory_account_id, new_inventory_account_id,
                       old_counterpart_account_id, new_counterpart_account_id,
                       reason, changed_by_user_id, changed_by_impersonator_id
                     ) VALUES ($1, $2, $3, 'removed', $4, $5, $6, NULL, $7, NULL, $8, $9, $10)
                     RETURNING id",
                    &[
                        &tenant,
                        &company_id,
                        &existing.id,
                        &role_str,
                        &cp_str,
                        &existing.inventory_account_id,
                        &existing.counterpart_account_id,
                        &reason,
                        &actor,
                        &impersonator,
                    ],
                )
                .await?;
            Ok((
                (),
                vec![
                    Change {
                        kind: "finance.ledger.inventory_mapping".into(),
                        id: existing.id,
                        old: json!({
                            "account_role": role_str,
                            "counterpart_role": cp_str,
                            "inventory_account_id": existing.inventory_account_id,
                            "counterpart_account_id": existing.counterpart_account_id,
                        }),
                        new: Value::Null,
                    },
                    Change {
                        kind: "finance.ledger.inventory_mapping_change".into(),
                        id: change_row.get(0),
                        old: Value::Null,
                        new: json!({
                            "company_id": company_id,
                            "mapping_id": existing.id,
                            "action": "removed",
                            "account_role": role_str,
                            "counterpart_role": cp_str,
                            "old_inventory_account_id": existing.inventory_account_id,
                            "old_counterpart_account_id": existing.counterpart_account_id,
                            "reason": reason,
                        }),
                    },
                ],
            ))
        })
    })
    .await?;
    Ok(())
}

pub(crate) async fn list_changes(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    after: Option<i64>,
    limit: Option<u32>,
) -> Result<Vec<InventoryMappingChange>> {
    let limit = limit.unwrap_or(100);
    if !(1..=500).contains(&limit) || after.is_some_and(|id| id < 0) {
        return Err(LedgerError::InvalidOption);
    }
    let after = after.unwrap_or(i64::MAX);
    let rows = client
        .query(
            &format!(
                "SELECT id, mapping_id, action, account_role, counterpart_role,
                        old_inventory_account_id, new_inventory_account_id,
                        old_counterpart_account_id, new_counterpart_account_id,
                        reason, changed_by_user_id, changed_by_impersonator_id,
                        to_char(changed_at AT TIME ZONE 'UTC', '{ISO_TS}') AS changed_at
                 FROM finance_ledger_inventory_mapping_changes
                 WHERE tenant_id = $1 AND company_id = $2 AND id < $3
                 ORDER BY id DESC
                 LIMIT $4"
            ),
            &[&tenant, &company_id, &after, &i64::from(limit)],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(InventoryMappingChange {
                id: row.get("id"),
                mapping_id: row.get("mapping_id"),
                action: row.get("action"),
                account_role: InventoryAccountRole::parse(row.get("account_role"))
                    .ok_or(LedgerError::Failed(Error::Internal))?,
                counterpart_role: InventoryCounterpartRole::parse(row.get("counterpart_role"))
                    .ok_or(LedgerError::Failed(Error::Internal))?,
                old_inventory_account_id: row.get("old_inventory_account_id"),
                new_inventory_account_id: row.get("new_inventory_account_id"),
                old_counterpart_account_id: row.get("old_counterpart_account_id"),
                new_counterpart_account_id: row.get("new_counterpart_account_id"),
                reason: row.get("reason"),
                changed_by_user_id: row.get("changed_by_user_id"),
                changed_by_impersonator_id: row.get("changed_by_impersonator_id"),
                changed_at: parse_ts(row.get("changed_at"))?,
            })
        })
        .collect()
}
