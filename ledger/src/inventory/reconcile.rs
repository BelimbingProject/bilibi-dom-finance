//! Per-job and per-currency reconciliation of custom-job Work in Progress
//! relief against Factory's append-only relief history (including entries
//! beyond `base/events` retention) and existing ledger entries before staging
//! and posting gaps.
#[path = "reconcile_input.rs"]
mod input;

pub(super) use input::{parse_operation_input, reconcile_schema, wip_list_schema};

use super::{
    mappings, posting,
    wip_relief::{rows_agree, NormalizedWipRelief, WIP_COST_POSTED_EVENT},
    InventoryAccountRole, InventoryCounterpartRole, InventoryPostResult,
};
use crate::{books, FieldError, LedgerError, Result};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use input::{clone_norm, contains_token, validate_input_row};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const MAX_RECONCILE_ENTRIES: usize = 5_000;

/// One row from Factory's append-only custom-job Work in Progress relief
/// history (`factory_production_wip_reliefs`) supplied for reconciliation.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FactoryWipReliefInput {
    pub wip_relief_id: i64,
    #[serde(default)]
    pub movement_id: Option<String>,
    pub order_id: i64,
    pub order_code: String,
    #[serde(default)]
    pub sales_order_id: Option<i64>,
    #[serde(default)]
    pub sales_order_number: Option<String>,
    #[serde(default)]
    pub sales_order_line_number: Option<i32>,
    #[serde(default)]
    pub delivery_id: Option<i64>,
    #[serde(default)]
    pub return_id: Option<i64>,
    pub reason: String,
    pub currency_code: String,
    /// Signed Factory relief delta (`+` relieves WIP to COGS, `-` restores WIP on a return).
    pub relieved_amount: String,
    /// Optional signed ledger delta (`-relieved_amount`); verified when supplied.
    #[serde(default)]
    pub amount: Option<String>,
    pub effective_date: String,
    pub period: String,
    #[serde(default)]
    pub cost_center: Option<String>,
}

/// Options controlling WIP relief reconciliation and gap posting.
#[derive(Clone, Copy, Debug)]
pub struct WipReliefReconciliationOptions {
    /// Post ready staged events in the same transaction after staging gaps.
    pub post_ready: bool,
    /// Allow staging gaps when unreversed non-batch manual GL entries mention the order.
    pub allow_manual_overlap: bool,
}

impl Default for WipReliefReconciliationOptions {
    fn default() -> Self {
        Self {
            post_ready: true,
            allow_manual_overlap: false,
        }
    }
}

/// An unreversed non-batch ledger entry on the mapped WIP/COGS accounts that
/// references a reconciled order code or movement identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ManualWipLedgerEntry {
    pub entry_id: i64,
    pub entry_number: i64,
    #[serde(serialize_with = "crate::as_text")]
    pub entry_date: Date,
    pub currency_code: String,
    pub description: String,
    pub reference: Option<String>,
    /// Net debit minus credit on the mapped Work in Progress account (exact decimal text).
    pub wip_net_amount: String,
}

/// Per-`(order_id, currency_code)` reconciliation between Factory's
/// append-only relief history, Finance's staged/posted relief events, and
/// manual ledger entries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WipReliefOrderReconciliation {
    pub order_id: i64,
    pub order_code: String,
    pub currency_code: String,
    pub factory_entry_count: usize,
    pub factory_relieved_total: String,
    pub posted_count: usize,
    pub posted_relieved_total: String,
    pub unposted_count: usize,
    pub unposted_relieved_total: String,
    pub missing_count: usize,
    pub missing_relieved_total: String,
    /// Signed ledger delta to stage (`-missing_relieved_total`).
    pub missing_ledger_amount: String,
    pub missing_movement_ids: Vec<String>,
    pub manual_ledger_entries: Vec<ManualWipLedgerEntry>,
}

/// Dry-run reconciliation preview across all supplied custom jobs and currencies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WipReliefReconciliationPreview {
    pub orders: Vec<WipReliefOrderReconciliation>,
    pub total_factory_entries: usize,
    pub already_recorded_entries: usize,
    pub missing_entries_to_stage: usize,
    pub post_ready: bool,
}

/// Committed outcome of staging missing WIP relief gaps and optionally posting ready batches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WipReliefReconciliationResult {
    pub reconciliation: WipReliefReconciliationPreview,
    pub staged_event_ids: Vec<i64>,
    pub post_result: Option<InventoryPostResult>,
}

struct PreparedReconciliation {
    preview: WipReliefReconciliationPreview,
    missing: Vec<NormalizedWipRelief>,
}

struct CheckedEntry {
    line: usize,
    relieved_dec: Decimal,
    norm: NormalizedWipRelief,
}

pub(crate) async fn preview_on(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    entries: &[FactoryWipReliefInput],
    options: WipReliefReconciliationOptions,
) -> Result<WipReliefReconciliationPreview> {
    let prepared = prepare_on(client, tenant, company_id, entries, options).await?;
    Ok(prepared.preview)
}

pub(crate) async fn reconcile_on(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    entries: &[FactoryWipReliefInput],
    options: WipReliefReconciliationOptions,
) -> Result<WipReliefReconciliationResult> {
    let tenant = scope.tenant();
    let prepared = prepare_on(tx.sql(), tenant, company_id, entries, options).await?;
    if options.post_ready && books::find(tx.sql(), tenant, company_id).await?.is_none() {
        return Err(LedgerError::BookNotOpen);
    }

    let mut staged_event_ids = Vec::with_capacity(prepared.missing.len());
    if !prepared.missing.is_empty() {
        let missing = prepared.missing;
        staged_event_ids = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let mut ids = Vec::with_capacity(missing.len());
                    let mut changes = Vec::with_capacity(missing.len());
                    for item in missing {
                        let row = sql
                            .query_one(
                                "INSERT INTO finance_ledger_wip_relief_events (
                                   tenant_id, company_id, base_event_id, event_key, event_name,
                                   event_version, movement_id, wip_relief_id, order_id, order_code,
                                   sales_order_id, sales_order_number, sales_order_line_number,
                                   delivery_id, return_id, movement_kind, reason,
                                   amount, relieved_amount, currency_code, effective_date, period,
                                   account_role, counterpart_role, cost_center,
                                   source_reference, analytical_dimensions, status
                                 ) VALUES (
                                   $1, $2, NULL, $3, $4,
                                   1, $5, $6, $7, $8,
                                   $9, $10, $11,
                                   $12, $13, 'wip_relief', $14,
                                   $15::text::numeric, $16::text::numeric, $17, $18::text::date, $19,
                                   'work_in_progress', 'cost_of_goods_sold', $20,
                                   $21, $22, 'pending'
                                 ) RETURNING id",
                                &[
                                    &tenant,
                                    &company_id,
                                    &item.event_key,
                                    &WIP_COST_POSTED_EVENT,
                                    &item.movement_id,
                                    &item.wip_relief_id,
                                    &item.order_id,
                                    &item.order_code,
                                    &item.sales_order_id,
                                    &item.sales_order_number,
                                    &item.sales_order_line_number,
                                    &item.delivery_id,
                                    &item.return_id,
                                    &item.reason,
                                    &item.amount_text,
                                    &item.relieved_text,
                                    &item.currency_code,
                                    &item.effective_date_str,
                                    &item.period,
                                    &item.cost_center,
                                    &item.source_reference,
                                    &item.analytical_dimensions,
                                ],
                            )
                            .await?;
                        let id: i64 = row.get(0);
                        ids.push(id);
                        changes.push(Change {
                            kind: "finance.ledger.wip_relief_event".into(),
                            id,
                            old: Value::Null,
                            new: json!({
                                "company_id": company_id,
                                "source": "history_reconciliation",
                                "event_key": item.event_key,
                                "movement_id": item.movement_id,
                                "wip_relief_id": item.wip_relief_id,
                                "order_id": item.order_id,
                                "order_code": item.order_code,
                                "reason": item.reason,
                                "period": item.period,
                                "effective_date": item.effective_date_str,
                                "account_role": "work_in_progress",
                                "counterpart_role": "cost_of_goods_sold",
                                "cost_center": item.cost_center,
                                "amount": item.amount_text,
                                "relieved_amount": item.relieved_text,
                                "currency_code": item.currency_code,
                            }),
                        });
                    }
                    Ok((ids, changes))
                })
            })
            .await?;
    }

    let post_result = if options.post_ready {
        Some(posting::post_company_on(tx, scope, company_id, None).await?)
    } else {
        None
    };

    Ok(WipReliefReconciliationResult {
        reconciliation: prepared.preview,
        staged_event_ids,
        post_result,
    })
}

async fn prepare_on(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    entries: &[FactoryWipReliefInput],
    options: WipReliefReconciliationOptions,
) -> Result<PreparedReconciliation> {
    if entries.is_empty() {
        return Err(LedgerError::Invalid(vec![FieldError::new(
            "entries",
            "can't be empty",
        )]));
    }
    if entries.len() > MAX_RECONCILE_ENTRIES {
        return Err(LedgerError::Invalid(vec![FieldError::new(
            "entries",
            "must contain at most 5000 entries per call",
        )]));
    }

    let mut errors = Vec::new();
    let mut seen_relief_ids = BTreeSet::new();
    let mut order_codes_by_id: BTreeMap<i64, String> = BTreeMap::new();
    let mut checked = Vec::with_capacity(entries.len());

    for (idx, item) in entries.iter().enumerate() {
        let line = idx + 1;
        match validate_input_row(company_id, line, item) {
            Ok((relieved_dec, norm)) => {
                if !seen_relief_ids.insert(norm.wip_relief_id) {
                    errors.push(
                        FieldError::new("wip_relief_id", "has already been listed in entries")
                            .on_line(line),
                    );
                    continue;
                }
                if let Some(prev_code) = order_codes_by_id.get(&norm.order_id) {
                    if prev_code != &norm.order_code {
                        errors.push(
                            FieldError::new(
                                "order_code",
                                "must match earlier entries for this order_id",
                            )
                            .on_line(line),
                        );
                        continue;
                    }
                } else {
                    order_codes_by_id.insert(norm.order_id, norm.order_code.clone());
                }
                checked.push(CheckedEntry {
                    line,
                    relieved_dec,
                    norm,
                });
            }
            Err(mut row_errs) => errors.append(&mut row_errs),
        }
    }
    if !errors.is_empty() {
        return Err(LedgerError::Invalid(errors));
    }

    let order_ids: Vec<i64> = order_codes_by_id.keys().copied().collect();
    let relief_ids: Vec<i64> = checked.iter().map(|c| c.norm.wip_relief_id).collect();
    let movement_ids: Vec<String> = checked.iter().map(|c| c.norm.movement_id.clone()).collect();

    let cross_company = client
        .query_opt(
            "SELECT event_key FROM finance_ledger_wip_relief_events
             WHERE tenant_id = $1 AND company_id <> $2 AND event_key = ANY($3::text[])
             LIMIT 1",
            &[&tenant, &company_id, &movement_ids],
        )
        .await?;
    if let Some(row) = cross_company {
        let key: String = row.get("event_key");
        return Err(LedgerError::Invalid(vec![FieldError::new(
            "entries",
            format!("event key {key} is already recorded under another company"),
        )]));
    }

    let existing_rows = client
        .query(
            "SELECT id, company_id, event_key, movement_id, wip_relief_id, order_id, order_code,
                    sales_order_id, sales_order_line_number, delivery_id, return_id,
                    reason, amount, relieved_amount, currency_code,
                    effective_date::text AS effective_date, period,
                    account_role, counterpart_role, cost_center, status
             FROM finance_ledger_wip_relief_events
             WHERE tenant_id = $1 AND company_id = $2
               AND (
                 order_id = ANY($3::bigint[])
                 OR wip_relief_id = ANY($4::bigint[])
                 OR movement_id = ANY($5::text[])
                 OR event_key = ANY($5::text[])
               )
             ORDER BY id ASC",
            &[&tenant, &company_id, &order_ids, &relief_ids, &movement_ids],
        )
        .await?;

    let mut matched_existing_ids = BTreeSet::new();
    let mut existing_status_by_relief: BTreeMap<i64, String> = BTreeMap::new();

    for entry in &checked {
        let matches: Vec<&tokio_postgres::Row> = existing_rows
            .iter()
            .filter(|r| {
                r.get::<_, i64>("wip_relief_id") == entry.norm.wip_relief_id
                    || r.get::<_, &str>("movement_id") == entry.norm.movement_id
                    || r.get::<_, &str>("event_key") == entry.norm.event_key
            })
            .collect();
        if matches.len() > 1 {
            errors.push(
                FieldError::new(
                    "entries",
                    format!(
                        "{} collides with multiple existing Finance WIP relief rows",
                        entry.norm.movement_id
                    ),
                )
                .on_line(entry.line),
            );
            continue;
        }
        if let Some(ex) = matches.first() {
            if !rows_agree(ex, &entry.norm) {
                errors.push(
                    FieldError::new(
                        "entries",
                        format!(
                            "{} conflicts with existing Finance WIP relief record",
                            entry.norm.movement_id
                        ),
                    )
                    .on_line(entry.line),
                );
                continue;
            }
            matched_existing_ids.insert(ex.get::<_, i64>("id"));
            existing_status_by_relief
                .insert(entry.norm.wip_relief_id, ex.get::<_, String>("status"));
        }
    }
    if !errors.is_empty() {
        return Err(LedgerError::Invalid(errors));
    }

    let touched_pairs: BTreeSet<(i64, String)> = checked
        .iter()
        .map(|c| (c.norm.order_id, c.norm.currency_code.clone()))
        .collect();
    for ex in &existing_rows {
        let ex_id: i64 = ex.get("id");
        let pair = (
            ex.get::<_, i64>("order_id"),
            ex.get::<_, String>("currency_code"),
        );
        if touched_pairs.contains(&pair) && !matched_existing_ids.contains(&ex_id) {
            let ex_mov: &str = ex.get("movement_id");
            let ex_code: &str = ex.get("order_code");
            errors.push(FieldError::new(
                "entries",
                format!(
                    "incomplete Factory relief history for order {ex_code} ({}): existing Finance movement {ex_mov} is missing from supplied entries",
                    pair.1
                ),
            ));
        }
    }
    if !errors.is_empty() {
        return Err(LedgerError::Invalid(errors));
    }

    let manual_by_pair =
        find_manual_wip_entries(client, tenant, company_id, &checked, &order_codes_by_id).await?;

    let mut grouped: BTreeMap<(i64, String), Vec<&CheckedEntry>> = BTreeMap::new();
    for c in &checked {
        grouped
            .entry((c.norm.order_id, c.norm.currency_code.clone()))
            .or_default()
            .push(c);
    }

    let mut order_summaries = Vec::with_capacity(grouped.len());
    let mut missing_to_insert = Vec::new();
    let mut already_recorded = 0_usize;

    for ((order_id, currency_code), rows) in grouped {
        let order_code = order_codes_by_id
            .get(&order_id)
            .cloned()
            .unwrap_or_default();
        let mut factory_total = Decimal::ZERO;
        let mut posted_count = 0_usize;
        let mut posted_total = Decimal::ZERO;
        let mut unposted_count = 0_usize;
        let mut unposted_total = Decimal::ZERO;
        let mut missing_count = 0_usize;
        let mut missing_total = Decimal::ZERO;
        let mut missing_movement_ids = Vec::new();

        for row in rows {
            factory_total += row.relieved_dec;
            match existing_status_by_relief
                .get(&row.norm.wip_relief_id)
                .map(String::as_str)
            {
                Some("posted") => {
                    already_recorded += 1;
                    posted_count += 1;
                    posted_total += row.relieved_dec;
                }
                Some(_) => {
                    already_recorded += 1;
                    unposted_count += 1;
                    unposted_total += row.relieved_dec;
                }
                None => {
                    missing_count += 1;
                    missing_total += row.relieved_dec;
                    missing_movement_ids.push(row.norm.movement_id.clone());
                    missing_to_insert.push(clone_norm(&row.norm));
                }
            }
        }

        if posted_total + unposted_total + missing_total != factory_total {
            return Err(LedgerError::Failed(Error::Internal));
        }

        let manual_entries = manual_by_pair
            .get(&(order_id, currency_code.clone()))
            .cloned()
            .unwrap_or_default();
        if missing_count > 0 && !options.allow_manual_overlap && !manual_entries.is_empty() {
            let nums: Vec<String> = manual_entries
                .iter()
                .map(|m| format!("#{}", m.entry_number))
                .collect();
            errors.push(FieldError::new(
                "entries",
                format!(
                    "order {order_code} ({currency_code}) has unreversed manual ledger {} ({}) on mapped WIP/COGS accounts; reverse first or set allow_manual_overlap",
                    if nums.len() == 1 { "entry" } else { "entries" },
                    nums.join(", ")
                ),
            ));
        }

        let missing_ledger = -missing_total;
        order_summaries.push(WipReliefOrderReconciliation {
            order_id,
            order_code,
            currency_code,
            factory_entry_count: posted_count + unposted_count + missing_count,
            factory_relieved_total: factory_total.to_string(),
            posted_count,
            posted_relieved_total: posted_total.to_string(),
            unposted_count,
            unposted_relieved_total: unposted_total.to_string(),
            missing_count,
            missing_relieved_total: missing_total.to_string(),
            missing_ledger_amount: missing_ledger.to_string(),
            missing_movement_ids,
            manual_ledger_entries: manual_entries,
        });
    }

    if !errors.is_empty() {
        return Err(LedgerError::Invalid(errors));
    }

    let preview = WipReliefReconciliationPreview {
        orders: order_summaries,
        total_factory_entries: entries.len(),
        already_recorded_entries: already_recorded,
        missing_entries_to_stage: missing_to_insert.len(),
        post_ready: options.post_ready,
    };
    Ok(PreparedReconciliation {
        preview,
        missing: missing_to_insert,
    })
}

async fn find_manual_wip_entries(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    checked: &[CheckedEntry],
    order_codes_by_id: &BTreeMap<i64, String>,
) -> Result<BTreeMap<(i64, String), Vec<ManualWipLedgerEntry>>> {
    let mut out: BTreeMap<(i64, String), Vec<ManualWipLedgerEntry>> = BTreeMap::new();
    let current_mapping = mappings::find_pair(
        client,
        tenant,
        company_id,
        InventoryAccountRole::WorkInProgress,
        InventoryCounterpartRole::CostOfGoodsSold,
    )
    .await?;
    let acc_rows = client
        .query(
            "SELECT inventory_account_id AS acc_id
             FROM finance_ledger_inventory_mappings
             WHERE tenant_id = $1 AND company_id = $2
               AND account_role = 'work_in_progress' AND counterpart_role = 'cost_of_goods_sold'
             UNION
             SELECT counterpart_account_id AS acc_id
             FROM finance_ledger_inventory_mappings
             WHERE tenant_id = $1 AND company_id = $2
               AND account_role = 'work_in_progress' AND counterpart_role = 'cost_of_goods_sold'
             UNION
             SELECT old_inventory_account_id AS acc_id
             FROM finance_ledger_inventory_mapping_changes
             WHERE tenant_id = $1 AND company_id = $2
               AND account_role = 'work_in_progress' AND counterpart_role = 'cost_of_goods_sold'
               AND old_inventory_account_id IS NOT NULL
             UNION
             SELECT new_inventory_account_id AS acc_id
             FROM finance_ledger_inventory_mapping_changes
             WHERE tenant_id = $1 AND company_id = $2
               AND account_role = 'work_in_progress' AND counterpart_role = 'cost_of_goods_sold'
               AND new_inventory_account_id IS NOT NULL
             UNION
             SELECT old_counterpart_account_id AS acc_id
             FROM finance_ledger_inventory_mapping_changes
             WHERE tenant_id = $1 AND company_id = $2
               AND account_role = 'work_in_progress' AND counterpart_role = 'cost_of_goods_sold'
               AND old_counterpart_account_id IS NOT NULL
             UNION
             SELECT new_counterpart_account_id AS acc_id
             FROM finance_ledger_inventory_mapping_changes
             WHERE tenant_id = $1 AND company_id = $2
               AND account_role = 'work_in_progress' AND counterpart_role = 'cost_of_goods_sold'
               AND new_counterpart_account_id IS NOT NULL",
            &[&tenant, &company_id],
        )
        .await?;
    let mapped_accounts: Vec<i64> = acc_rows.into_iter().map(|r| r.get("acc_id")).collect();
    let wip_acc = current_mapping.as_ref().map(|m| m.inventory_account_id);

    let candidate_rows = client
        .query(
            "SELECT
               e.id AS entry_id,
               e.entry_number,
               e.entry_date::text AS entry_date,
               e.currency_code,
               e.description,
               e.reference,
               COALESCE(
                 sum(l.debit - l.credit) FILTER (WHERE $3::bigint IS NOT NULL AND l.account_id = $3),
                 0::numeric
               )::text AS wip_net,
               string_agg(COALESCE(l.description, ''), ' ') AS line_descriptions,
               bool_or(l.account_id = ANY($4::bigint[])) AS touches_mapped
             FROM finance_ledger_entries e
             JOIN finance_ledger_entry_lines l
               ON l.company_id = e.company_id AND l.entry_id = e.id
             WHERE e.tenant_id = $1 AND e.company_id = $2
               AND e.reverses_entry_id IS NULL
               AND NOT EXISTS (
                 SELECT 1 FROM finance_ledger_entries rev
                 WHERE rev.company_id = e.company_id AND rev.reverses_entry_id = e.id
               )
               AND COALESCE(e.owner_record, '') NOT LIKE 'inventory_batch:%'
             GROUP BY e.id, e.entry_number, e.entry_date, e.currency_code, e.description, e.reference
             ORDER BY e.entry_number ASC",
            &[&tenant, &company_id, &wip_acc, &mapped_accounts],
        )
        .await?;

    if candidate_rows.is_empty() {
        return Ok(out);
    }

    let mut movements_by_pair: BTreeMap<(i64, String), Vec<String>> = BTreeMap::new();
    for c in checked {
        movements_by_pair
            .entry((c.norm.order_id, c.norm.currency_code.clone()))
            .or_default()
            .push(c.norm.movement_id.to_ascii_lowercase());
    }

    for row in candidate_rows {
        let entry_date: Date = row
            .get::<_, String>("entry_date")
            .parse()
            .map_err(|_| LedgerError::Failed(Error::Internal))?;
        let currency_code: String = row.get("currency_code");
        let description: String = row.get("description");
        let reference: Option<String> = row.get("reference");
        let line_descs: String = row.get("line_descriptions");
        let touches_mapped: bool = row.get("touches_mapped");
        let haystack = format!(
            "{} {} {}",
            description,
            reference.as_deref().unwrap_or(""),
            line_descs
        )
        .to_ascii_lowercase();

        for ((order_id, pair_curr), movs) in &movements_by_pair {
            if pair_curr != &currency_code {
                continue;
            }
            let code_lower = order_codes_by_id
                .get(order_id)
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            let mentions_mov = movs.iter().any(|m| haystack.contains(m));
            let mentions_order =
                touches_mapped && !code_lower.is_empty() && contains_token(&haystack, &code_lower);
            if mentions_mov || mentions_order {
                out.entry((*order_id, pair_curr.clone()))
                    .or_default()
                    .push(ManualWipLedgerEntry {
                        entry_id: row.get("entry_id"),
                        entry_number: row.get("entry_number"),
                        entry_date,
                        currency_code: currency_code.clone(),
                        description: description.clone(),
                        reference: reference.clone(),
                        wip_net_amount: row.get("wip_net"),
                    });
            }
        }
    }
    Ok(out)
}
