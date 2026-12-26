//! Bounded queries for staged inventory and custom-job WIP relief events,
//! posting batches, batch lines, and unmapped/held summaries.
use super::classify::RELIEF_REDIRECTS_CTE;
use super::{
    valid_period_str, wip_relief, HeldSummary, InventoryAccountRole, InventoryBatch,
    InventoryBatchDetail, InventoryBatchLine, InventoryCounterpartRole, InventoryEventQuery,
    InventoryEventRecord, InventorySummary, PeriodInventoryStatus, UnmappedRolePair,
};
use crate::{books, FiscalYear, LedgerError, Money, PeriodStatus, Result};
use bilibi_agent_api::OperationClient;
use bilibi_database::Error;
use jiff::{civil::Date, Timestamp};
use rust_decimal::Decimal;
use serde::Serialize;
use tokio_postgres::Row;
use wip_relief::WipReliefEventRecord;

const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 500;
const ISO_TS: &str = "YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"";

/// One staged cost movement returned by `finance.ledger.inventory.cost_event.list`:
/// either a physical inventory cost event or a custom-job WIP relief movement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "source_kind", rename_all = "snake_case")]
pub(super) enum StagedCostEvent {
    Inventory(InventoryEventRecord),
    WipRelief(WipReliefEventRecord),
}

impl StagedCostEvent {
    fn id(&self) -> i64 {
        match self {
            Self::Inventory(r) => r.id,
            Self::WipRelief(r) => r.id,
        }
    }
}

fn parse_ts(raw: String) -> Result<Timestamp> {
    raw.parse()
        .map_err(|_| LedgerError::Failed(Error::Internal))
}

fn parse_date(raw: String) -> Result<Date> {
    raw.parse()
        .map_err(|_| LedgerError::Failed(Error::Internal))
}

pub(crate) fn event_from_row(row: &Row) -> Result<InventoryEventRecord> {
    let posted_at: Option<String> = row.get("posted_at");
    Ok(InventoryEventRecord {
        id: row.get("id"),
        base_event_id: row.get("base_event_id"),
        event_key: row.get("event_key"),
        event_name: row.get("event_name"),
        movement_id: row.get("movement_id"),
        cost_entry_id: row.get("cost_entry_id"),
        transaction_id: row.get("transaction_id"),
        transaction_entry_id: row.get("transaction_entry_id"),
        movement_kind: row.get("movement_kind"),
        transaction_kind: row.get("transaction_kind"),
        entry_kind: row.get("entry_kind"),
        cost_source: row.get("cost_source"),
        item_id: row.get("item_id"),
        sku: row.get("sku"),
        lot_id: row.get("lot_id"),
        lot_code: row.get("lot_code"),
        lot_kind: row.get("lot_kind"),
        quantity: row.get("quantity"),
        native_unit_code: row.get("native_unit_code"),
        unit_cost: row.get("unit_cost"),
        amount: row.get("amount"),
        currency_code: row.get("currency_code"),
        effective_date: parse_date(row.get("effective_date"))?,
        period: row.get("period"),
        closing_id: row.get("closing_id"),
        closing_run_number: row.get("closing_run_number"),
        account_role: InventoryAccountRole::parse(row.get("account_role"))
            .ok_or(LedgerError::Failed(Error::Internal))?,
        counterpart_role: InventoryCounterpartRole::parse(row.get("counterpart_role"))
            .ok_or(LedgerError::Failed(Error::Internal))?,
        cost_center: row.get("cost_center"),
        reverses_transaction_id: row.get("reverses_transaction_id"),
        reverses_movement_id: row.get("reverses_movement_id"),
        reversal_reason: row.get("reversal_reason"),
        status: row.get("status"),
        hold_code: row.get("hold_code"),
        hold_message: row.get("hold_message"),
        batch_id: row.get("batch_id"),
        inventory_batch_line_id: row.get("inventory_batch_line_id"),
        counterpart_batch_line_id: row.get("counterpart_batch_line_id"),
        received_at: parse_ts(row.get("received_at"))?,
        posted_at: posted_at.map(parse_ts).transpose()?,
    })
}

pub(crate) async fn list_events(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    query: &InventoryEventQuery,
) -> Result<Vec<InventoryEventRecord>> {
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit)
        || query.after_id.is_some_and(|id| id < 0)
        || query.batch_id.is_some_and(|id| id <= 0)
        || query.batch_line_id.is_some_and(|id| id <= 0)
        || query.entry_id.is_some_and(|id| id <= 0)
        || query.entry_line_id.is_some_and(|id| id <= 0)
    {
        return Err(LedgerError::InvalidOption);
    }
    let period = query
        .period
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| valid_period_str(s).ok_or(LedgerError::InvalidOption))
        .transpose()?;
    let status = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s {
            "pending" | "held" | "posted" => Ok(s),
            _ => Err(LedgerError::InvalidOption),
        })
        .transpose()?;
    let hold_code = query
        .hold_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let search = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let after = query.after_id.unwrap_or(i64::MAX);

    let rows = client
        .query(
            &format!(
                "SELECT e.id, e.base_event_id, e.event_key, e.event_name, e.movement_id,
                        e.cost_entry_id, e.transaction_id, e.transaction_entry_id,
                        e.movement_kind, e.transaction_kind, e.entry_kind, e.cost_source,
                        e.item_id, e.sku, e.lot_id, e.lot_code, e.lot_kind,
                        e.quantity::text AS quantity, e.native_unit_code,
                        e.unit_cost::text AS unit_cost, e.amount::text AS amount,
                        e.currency_code, e.effective_date::text AS effective_date, e.period,
                        e.closing_id, e.closing_run_number, e.account_role, e.counterpart_role,
                        e.cost_center, e.reverses_transaction_id, e.reverses_movement_id,
                        e.reversal_reason, e.status, e.hold_code, e.hold_message,
                        e.batch_id, e.inventory_batch_line_id, e.counterpart_batch_line_id,
                        to_char(e.received_at AT TIME ZONE 'UTC', '{ISO_TS}') AS received_at,
                        to_char(e.posted_at AT TIME ZONE 'UTC', '{ISO_TS}') AS posted_at
                 FROM finance_ledger_inventory_events e
                 WHERE e.tenant_id = $1 AND e.company_id = $2
                   AND e.id < $3
                   AND ($4::text IS NULL OR e.period = $4)
                   AND ($5::text IS NULL OR e.status = $5)
                   AND ($6::text IS NULL OR e.hold_code = $6)
                   AND ($7::bigint IS NULL OR e.batch_id = $7)
                   AND ($8::bigint IS NULL OR e.inventory_batch_line_id = $8 OR e.counterpart_batch_line_id = $8)
                   AND ($9::bigint IS NULL OR e.batch_id IN (
                         SELECT b.id FROM finance_ledger_inventory_batches b
                         WHERE b.tenant_id = $1 AND b.company_id = $2 AND b.entry_id = $9
                       ))
                   AND ($10::bigint IS NULL OR e.inventory_batch_line_id IN (
                         SELECT bl.id FROM finance_ledger_inventory_batch_lines bl
                         WHERE bl.tenant_id = $1 AND bl.company_id = $2 AND bl.entry_line_id = $10
                       ) OR e.counterpart_batch_line_id IN (
                         SELECT bl.id FROM finance_ledger_inventory_batch_lines bl
                         WHERE bl.tenant_id = $1 AND bl.company_id = $2 AND bl.entry_line_id = $10
                       ))
                   AND ($11::text IS NULL
                        OR position(lower($11) in lower(e.sku)) > 0
                        OR position(lower($11) in lower(e.movement_id)) > 0
                        OR position(lower($11) in lower(COALESCE(e.cost_center, ''))) > 0
                        OR position(lower($11) in lower(COALESCE(e.hold_message, ''))) > 0
                        OR position(lower($11) in lower(e.movement_kind)) > 0)
                 ORDER BY e.id DESC
                 LIMIT $12"
            ),
            &[
                &tenant,
                &company_id,
                &after,
                &period,
                &status,
                &hold_code,
                &query.batch_id,
                &query.batch_line_id,
                &query.entry_id,
                &query.entry_line_id,
                &search,
                &i64::from(limit),
            ],
        )
        .await?;
    rows.iter().map(event_from_row).collect()
}

pub(super) struct CostEventFilters {
    pub source_kind: Option<String>,
    pub order_id: Option<i64>,
    pub order_code: Option<String>,
    pub reason: Option<String>,
}

pub(super) async fn list_combined_events(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    query: &InventoryEventQuery,
    filters: &CostEventFilters,
) -> Result<(Vec<StagedCostEvent>, Option<i64>)> {
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit)
        || query.after_id.is_some_and(|id| id < 0)
        || query.batch_id.is_some_and(|id| id <= 0)
        || query.batch_line_id.is_some_and(|id| id <= 0)
        || query.entry_id.is_some_and(|id| id <= 0)
        || query.entry_line_id.is_some_and(|id| id <= 0)
    {
        return Err(LedgerError::InvalidOption);
    }
    let period = query
        .period
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| valid_period_str(s).ok_or(LedgerError::InvalidOption))
        .transpose()?;
    let status = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s {
            "pending" | "held" | "posted" => Ok(s),
            _ => Err(LedgerError::InvalidOption),
        })
        .transpose()?;
    let hold_code = query
        .hold_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let search = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let after = query.after_id.unwrap_or(i64::MAX);

    let order_code = filters
        .order_code
        .as_deref()
        .map(str::trim)
        .filter(|code| !code.is_empty());
    let key_rows = client
        .query(
            "WITH matched AS (
               SELECT 'inventory'::text AS source_kind, e.id
               FROM finance_ledger_inventory_events e
               WHERE e.tenant_id = $1 AND e.company_id = $2
                 AND e.id < $3
                 AND ($13::text IS NULL OR $13 = 'inventory')
                 AND $14::bigint IS NULL AND $15::text IS NULL AND $16::text IS NULL
                 AND ($4::text IS NULL OR e.period = $4)
                 AND ($5::text IS NULL OR e.status = $5)
                 AND ($6::text IS NULL OR e.hold_code = $6)
                 AND ($7::bigint IS NULL OR e.batch_id = $7)
                 AND ($8::bigint IS NULL OR e.inventory_batch_line_id = $8 OR e.counterpart_batch_line_id = $8)
                 AND ($9::bigint IS NULL OR e.batch_id IN (
                       SELECT b.id FROM finance_ledger_inventory_batches b
                       WHERE b.tenant_id = $1 AND b.company_id = $2 AND b.entry_id = $9
                     ))
                 AND ($10::bigint IS NULL OR e.inventory_batch_line_id IN (
                       SELECT bl.id FROM finance_ledger_inventory_batch_lines bl
                       WHERE bl.tenant_id = $1 AND bl.company_id = $2 AND bl.entry_line_id = $10
                     ) OR e.counterpart_batch_line_id IN (
                       SELECT bl.id FROM finance_ledger_inventory_batch_lines bl
                       WHERE bl.tenant_id = $1 AND bl.company_id = $2 AND bl.entry_line_id = $10
                     ))
                 AND ($11::text IS NULL
                      OR position(lower($11) in lower(e.sku)) > 0
                      OR position(lower($11) in lower(e.event_key)) > 0
                      OR position(lower($11) in lower(e.movement_id)) > 0
                      OR position(lower($11) in lower(COALESCE(e.cost_center, ''))) > 0
                      OR position(lower($11) in lower(COALESCE(e.hold_message, ''))) > 0
                      OR position(lower($11) in lower(e.movement_kind)) > 0)
               UNION ALL
               SELECT 'wip_relief'::text AS source_kind, w.id
               FROM finance_ledger_wip_relief_events w
               WHERE w.tenant_id = $1 AND w.company_id = $2
                 AND w.id < $3
                 AND ($13::text IS NULL OR $13 = 'wip_relief')
                 AND ($14::bigint IS NULL OR w.order_id = $14)
                 AND ($15::text IS NULL OR w.order_code = $15)
                 AND ($16::text IS NULL OR w.reason = $16)
                 AND ($4::text IS NULL OR w.period = $4)
                 AND ($5::text IS NULL OR w.status = $5)
                 AND ($6::text IS NULL OR w.hold_code = $6)
                 AND ($7::bigint IS NULL OR w.batch_id = $7)
                 AND ($8::bigint IS NULL OR w.inventory_batch_line_id = $8 OR w.counterpart_batch_line_id = $8)
                 AND ($9::bigint IS NULL OR w.batch_id IN (
                       SELECT b.id FROM finance_ledger_inventory_batches b
                       WHERE b.tenant_id = $1 AND b.company_id = $2 AND b.entry_id = $9
                     ))
                 AND ($10::bigint IS NULL OR w.inventory_batch_line_id IN (
                       SELECT bl.id FROM finance_ledger_inventory_batch_lines bl
                       WHERE bl.tenant_id = $1 AND bl.company_id = $2 AND bl.entry_line_id = $10
                     ) OR w.counterpart_batch_line_id IN (
                       SELECT bl.id FROM finance_ledger_inventory_batch_lines bl
                       WHERE bl.tenant_id = $1 AND bl.company_id = $2 AND bl.entry_line_id = $10
                     ))
                 AND ($11::text IS NULL
                      OR position(lower($11) in lower(w.order_code)) > 0
                      OR position(lower($11) in lower(w.event_key)) > 0
                      OR position(lower($11) in lower(w.movement_id)) > 0
                      OR position(lower($11) in lower(w.reason)) > 0
                      OR position(lower($11) in lower(COALESCE(w.sales_order_number, ''))) > 0
                      OR position(lower($11) in lower(COALESCE(w.cost_center, ''))) > 0
                      OR position(lower($11) in lower(COALESCE(w.hold_message, ''))) > 0)
             )
             SELECT source_kind, id
             FROM matched
             ORDER BY id DESC
             LIMIT $12",
            &[
                &tenant,
                &company_id,
                &after,
                &period,
                &status,
                &hold_code,
                &query.batch_id,
                &query.batch_line_id,
                &query.entry_id,
                &query.entry_line_id,
                &search,
                &i64::from(limit),
                &filters.source_kind,
                &filters.order_id,
                &order_code,
                &filters.reason,
            ],
        )
        .await?;

    let mut inv_ids = Vec::new();
    let mut wip_ids = Vec::new();
    let mut order = Vec::with_capacity(key_rows.len());
    for row in key_rows {
        let kind: String = row.get("source_kind");
        let id: i64 = row.get("id");
        if kind == "inventory" {
            inv_ids.push(id);
        } else {
            wip_ids.push(id);
        }
        order.push((kind, id));
    }

    let mut inv_map = std::collections::BTreeMap::new();
    if !inv_ids.is_empty() {
        let rows = client
            .query(
                &format!(
                    "SELECT e.id, e.base_event_id, e.event_key, e.event_name, e.movement_id,
                            e.cost_entry_id, e.transaction_id, e.transaction_entry_id,
                            e.movement_kind, e.transaction_kind, e.entry_kind, e.cost_source,
                            e.item_id, e.sku, e.lot_id, e.lot_code, e.lot_kind,
                            e.quantity::text AS quantity, e.native_unit_code,
                            e.unit_cost::text AS unit_cost, e.amount::text AS amount,
                            e.currency_code, e.effective_date::text AS effective_date, e.period,
                            e.closing_id, e.closing_run_number, e.account_role, e.counterpart_role,
                            e.cost_center, e.reverses_transaction_id, e.reverses_movement_id,
                            e.reversal_reason, e.status, e.hold_code, e.hold_message,
                            e.batch_id, e.inventory_batch_line_id, e.counterpart_batch_line_id,
                            to_char(e.received_at AT TIME ZONE 'UTC', '{ISO_TS}') AS received_at,
                            to_char(e.posted_at AT TIME ZONE 'UTC', '{ISO_TS}') AS posted_at
                     FROM finance_ledger_inventory_events e
                     WHERE e.tenant_id = $1 AND e.company_id = $2 AND e.id = ANY($3::bigint[])"
                ),
                &[&tenant, &company_id, &inv_ids],
            )
            .await?;
        for r in &rows {
            let rec = event_from_row(r)?;
            inv_map.insert(rec.id, rec);
        }
    }

    let mut wip_map = std::collections::BTreeMap::new();
    if !wip_ids.is_empty() {
        let rows = client
            .query(
                &format!(
                    "SELECT e.id, e.base_event_id, e.event_key, e.event_name, e.movement_id,
                            e.wip_relief_id, e.order_id, e.order_code,
                            e.sales_order_id, e.sales_order_number, e.sales_order_line_number,
                            e.delivery_id, e.return_id, e.movement_kind, e.reason,
                            e.amount::text AS amount, e.relieved_amount::text AS relieved_amount,
                            e.currency_code, e.effective_date::text AS effective_date, e.period,
                            e.account_role, e.counterpart_role, e.cost_center,
                            e.status, e.hold_code, e.hold_message,
                            e.batch_id, e.inventory_batch_line_id, e.counterpart_batch_line_id,
                            to_char(e.received_at AT TIME ZONE 'UTC', '{ISO_TS}') AS received_at,
                            to_char(e.posted_at AT TIME ZONE 'UTC', '{ISO_TS}') AS posted_at
                     FROM finance_ledger_wip_relief_events e
                     WHERE e.tenant_id = $1 AND e.company_id = $2 AND e.id = ANY($3::bigint[])"
                ),
                &[&tenant, &company_id, &wip_ids],
            )
            .await?;
        for r in &rows {
            let rec = wip_relief::wip_event_from_row(r)?;
            wip_map.insert(rec.id, rec);
        }
    }

    let mut out = Vec::with_capacity(order.len());
    for (kind, id) in order {
        if kind == "inventory" {
            if let Some(rec) = inv_map.remove(&id) {
                out.push(StagedCostEvent::Inventory(rec));
            }
        } else if let Some(rec) = wip_map.remove(&id) {
            out.push(StagedCostEvent::WipRelief(rec));
        }
    }
    let next_after_id = (out.len() as u32 == limit)
        .then(|| out.last().map(StagedCostEvent::id))
        .flatten();
    Ok((out, next_after_id))
}

pub(crate) async fn summary(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    period: Option<&str>,
) -> Result<InventorySummary> {
    let period = period
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| valid_period_str(s).ok_or(LedgerError::InvalidOption))
        .transpose()?;
    let book = books::find(client, tenant, company_id).await?;

    const ALL_EVENTS_CTE: &str = "
        WITH all_events AS (
          SELECT tenant_id, company_id, period, status, account_role, counterpart_role, hold_code, hold_message
          FROM finance_ledger_inventory_events
          WHERE tenant_id = $1 AND company_id = $2
          UNION ALL
          SELECT tenant_id, company_id, period, status, account_role, counterpart_role, hold_code, hold_message
          FROM finance_ledger_wip_relief_events
          WHERE tenant_id = $1 AND company_id = $2
        )";

    let count_rows = client
        .query(
            &format!(
                "{ALL_EVENTS_CTE}
                 SELECT
                   count(*) FILTER (WHERE status = 'pending')::bigint AS pending_count,
                   count(*) FILTER (WHERE status = 'held')::bigint AS held_count,
                   count(*) FILTER (WHERE status = 'posted')::bigint AS posted_count
                 FROM all_events
                 WHERE ($3::text IS NULL OR period = $3)"
            ),
            &[&tenant, &company_id, &period],
        )
        .await?;
    let counts = count_rows
        .first()
        .ok_or(LedgerError::Failed(Error::Internal))?;

    let unmapped_rows = client
        .query(
            &format!(
                "{ALL_EVENTS_CTE}
                 SELECT e.account_role, e.counterpart_role, count(*)::bigint AS cnt
                 FROM all_events e
                 WHERE e.status IN ('pending', 'held')
                   AND ($3::text IS NULL OR e.period = $3)
                   AND NOT EXISTS (
                     SELECT 1 FROM finance_ledger_inventory_mappings m
                     WHERE m.tenant_id = e.tenant_id AND m.company_id = e.company_id
                       AND m.account_role = e.account_role
                       AND m.counterpart_role = e.counterpart_role
                   )
                 GROUP BY e.account_role, e.counterpart_role
                 ORDER BY e.account_role, e.counterpart_role"
            ),
            &[&tenant, &company_id, &period],
        )
        .await?;
    let mut unmapped_pairs = Vec::with_capacity(unmapped_rows.len());
    for r in unmapped_rows {
        unmapped_pairs.push(UnmappedRolePair {
            account_role: InventoryAccountRole::parse(r.get("account_role"))
                .ok_or(LedgerError::Failed(Error::Internal))?,
            counterpart_role: InventoryCounterpartRole::parse(r.get("counterpart_role"))
                .ok_or(LedgerError::Failed(Error::Internal))?,
            count: r.get("cnt"),
        });
    }

    let held_rows = client
        .query(
            &format!(
                "{ALL_EVENTS_CTE}
                 SELECT COALESCE(hold_code, 'unknown') AS hold_code,
                        COALESCE(min(hold_message), '') AS hold_message,
                        count(*)::bigint AS cnt
                 FROM all_events
                 WHERE status = 'held'
                   AND ($3::text IS NULL OR period = $3)
                 GROUP BY COALESCE(hold_code, 'unknown')
                 ORDER BY cnt DESC, hold_code ASC"
            ),
            &[&tenant, &company_id, &period],
        )
        .await?;
    let held_by_code = held_rows
        .into_iter()
        .map(|r| HeldSummary {
            hold_code: r.get("hold_code"),
            hold_message: r.get("hold_message"),
            count: r.get("cnt"),
        })
        .collect();

    let period_rows = client
        .query(
            &format!(
                "{ALL_EVENTS_CTE}
                 SELECT period,
                        count(*) FILTER (WHERE status = 'pending')::bigint AS pending_count,
                        count(*) FILTER (WHERE status = 'held')::bigint AS held_count,
                        count(*) FILTER (WHERE status = 'posted')::bigint AS posted_count
                 FROM all_events
                 GROUP BY period
                 ORDER BY period DESC
                 LIMIT 36"
            ),
            &[&tenant, &company_id],
        )
        .await?;
    let periods = period_rows
        .into_iter()
        .map(|r| PeriodInventoryStatus {
            period: r.get("period"),
            pending_count: r.get("pending_count"),
            held_count: r.get("held_count"),
            posted_count: r.get("posted_count"),
        })
        .collect();

    Ok(InventorySummary {
        book_open: book.is_some(),
        currency_code: book.as_ref().map(|b| b.currency_code.clone()),
        minor_units: book.as_ref().map(|b| i64::from(b.minor_units.get())),
        pending_count: counts.get("pending_count"),
        held_count: counts.get("held_count"),
        posted_count: counts.get("posted_count"),
        unmapped_pairs,
        held_by_code,
        periods,
    })
}

pub(crate) fn batch_from_row(row: &Row) -> Result<InventoryBatch> {
    Ok(InventoryBatch {
        id: row.get("id"),
        period: row.get("period"),
        entry_date: parse_date(row.get("entry_date"))?,
        currency_code: row.get("currency_code"),
        entry_id: row.get("entry_id"),
        entry_number: row.get("entry_number"),
        status: row.get("status"),
        event_count: row.get("event_count"),
        total_debit: Money::stored(row.get::<_, Decimal>("total_debit")),
        total_credit: Money::stored(row.get::<_, Decimal>("total_credit")),
        posted_by_user_id: row.get("posted_by_user_id"),
        posted_by_impersonator_id: row.get("posted_by_impersonator_id"),
        posted_at: parse_ts(row.get("posted_at"))?,
    })
}

pub(crate) async fn list_batches(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    period: Option<&str>,
    after_id: Option<i64>,
    limit: Option<u32>,
) -> Result<Vec<InventoryBatch>> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) || after_id.is_some_and(|id| id < 0) {
        return Err(LedgerError::InvalidOption);
    }
    let period = period
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| valid_period_str(s).ok_or(LedgerError::InvalidOption))
        .transpose()?;
    let after = after_id.unwrap_or(i64::MAX);
    let rows = client
        .query(
            &format!(
                "SELECT b.id, b.period, b.entry_date::text AS entry_date, b.currency_code,
                        b.entry_id, e.entry_number, b.status, b.event_count,
                        b.total_debit, b.total_credit,
                        b.posted_by_user_id, b.posted_by_impersonator_id,
                        to_char(b.posted_at AT TIME ZONE 'UTC', '{ISO_TS}') AS posted_at
                 FROM finance_ledger_inventory_batches b
                 LEFT JOIN finance_ledger_entries e
                   ON e.company_id = b.company_id AND e.id = b.entry_id
                 WHERE b.tenant_id = $1 AND b.company_id = $2
                   AND b.id < $3
                   AND ($4::text IS NULL OR b.period = $4)
                 ORDER BY b.id DESC
                 LIMIT $5"
            ),
            &[&tenant, &company_id, &after, &period, &i64::from(limit)],
        )
        .await?;
    rows.iter().map(batch_from_row).collect()
}

pub(crate) async fn get_batch(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    batch_id: i64,
) -> Result<Option<InventoryBatchDetail>> {
    if batch_id <= 0 {
        return Err(LedgerError::InvalidOption);
    }
    let Some(row) = client
        .query_opt(
            &format!(
                "SELECT b.id, b.period, b.entry_date::text AS entry_date, b.currency_code,
                        b.entry_id, e.entry_number, b.status, b.event_count,
                        b.total_debit, b.total_credit,
                        b.posted_by_user_id, b.posted_by_impersonator_id,
                        to_char(b.posted_at AT TIME ZONE 'UTC', '{ISO_TS}') AS posted_at
                 FROM finance_ledger_inventory_batches b
                 LEFT JOIN finance_ledger_entries e
                   ON e.company_id = b.company_id AND e.id = b.entry_id
                 WHERE b.tenant_id = $1 AND b.company_id = $2 AND b.id = $3"
            ),
            &[&tenant, &company_id, &batch_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let batch = batch_from_row(&row)?;
    let line_rows = client
        .query(
            "SELECT bl.id, bl.batch_id, bl.entry_id, bl.entry_line_id, bl.line_number,
                    bl.account_id, a.code AS account_code, a.name AS account_name,
                    bl.cost_center, bl.dimension_id, bl.dimension_value_id,
                    bl.debit, bl.credit, bl.raw_net_amount::text AS raw_net_amount,
                    bl.event_count
             FROM finance_ledger_inventory_batch_lines bl
             JOIN finance_ledger_accounts a
               ON a.company_id = bl.company_id AND a.id = bl.account_id
             WHERE bl.tenant_id = $1 AND bl.company_id = $2 AND bl.batch_id = $3
             ORDER BY COALESCE(bl.line_number, 2147483647), bl.id",
            &[&tenant, &company_id, &batch_id],
        )
        .await?;
    let lines = line_rows
        .into_iter()
        .map(|r| InventoryBatchLine {
            id: r.get("id"),
            batch_id: r.get("batch_id"),
            entry_id: r.get("entry_id"),
            entry_line_id: r.get("entry_line_id"),
            line_number: r.get("line_number"),
            account_id: r.get("account_id"),
            account_code: r.get("account_code"),
            account_name: r.get("account_name"),
            cost_center: r.get("cost_center"),
            dimension_id: r.get("dimension_id"),
            dimension_value_id: r.get("dimension_value_id"),
            debit: Money::stored(r.get::<_, Decimal>("debit")),
            credit: Money::stored(r.get::<_, Decimal>("credit")),
            raw_net_amount: r.get("raw_net_amount"),
            event_count: r.get("event_count"),
        })
        .collect();
    Ok(Some(InventoryBatchDetail { batch, lines }))
}

pub(crate) async fn require_closed_periods_posted(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    year: &FiscalYear,
) -> Result<()> {
    let closed: Vec<_> = year
        .periods
        .iter()
        .filter(|p| p.status != PeriodStatus::Open)
        .map(|p| format!("{:04}-{:02}", p.start_date.year(), p.start_date.month()))
        .collect();
    if let Some(row) = client
        .query_opt(
            &format!(
                "{RELIEF_REDIRECTS_CTE}
                 SELECT period, count(*) AS unposted
                 FROM (
                   SELECT period FROM finance_ledger_inventory_events
                   WHERE tenant_id = $1 AND company_id = $2 AND status <> 'posted'
                     AND period = ANY($3::text[])
                   UNION ALL
                   SELECT w.period FROM finance_ledger_wip_relief_events w
                   LEFT JOIN relief_redirects r ON w.effective_date BETWEEN r.start_date AND r.end_date
                   WHERE w.tenant_id = $1 AND w.company_id = $2 AND w.status <> 'posted'
                     AND w.period = ANY($3::text[])
                     AND (r.redirect_date IS NULL
                          OR r.redirect_date NOT BETWEEN $4::text::date AND $5::text::date)
                 ) events
                 GROUP BY period
                 ORDER BY period
                 LIMIT 1"
            ),
            &[
                &tenant,
                &company_id,
                &closed,
                &year.start_date.to_string(),
                &year.end_date.to_string(),
            ],
        )
        .await?
    {
        let period: String = row.get("period");
        let month_label = crate::dates::month(parse_date(format!("{period}-01"))?);
        return Err(LedgerError::UnpostedInventoryEvents {
            period,
            count: row.get("unposted"),
            month_label,
        });
    }
    Ok(())
}
