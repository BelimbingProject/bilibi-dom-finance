//! Bounded queries for staged inventory events, posting batches, batch lines,
//! and unmapped/held summaries.
use super::{
    valid_period_str, HeldSummary, InventoryAccountRole, InventoryBatch, InventoryBatchDetail,
    InventoryBatchLine, InventoryCounterpartRole, InventoryEventQuery, InventoryEventRecord,
    InventorySummary, PeriodInventoryStatus, UnmappedRolePair,
};
use crate::{books, LedgerError, Money, Result};
use bilibi_agent_api::OperationClient;
use bilibi_database::Error;
use jiff::{civil::Date, Timestamp};
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::{json, Value};
use tokio_postgres::Row;

const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 500;
const ISO_TS: &str = "YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"";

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

pub(crate) async fn list_combined_events_json(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    query: &InventoryEventQuery,
) -> Result<(Vec<Value>, Option<i64>)> {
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
                "WITH combined AS (
                   SELECT
                     'inventory'::text AS source_kind,
                     e.id, e.base_event_id, e.event_key, e.event_name, e.movement_id,
                     e.cost_entry_id, e.transaction_id, e.transaction_entry_id,
                     NULL::bigint AS wip_relief_id, NULL::bigint AS order_id, NULL::text AS order_code,
                     NULL::bigint AS sales_order_id, NULL::text AS sales_order_number,
                     NULL::integer AS sales_order_line_number, NULL::bigint AS delivery_id,
                     NULL::bigint AS return_id, NULL::text AS reason, NULL::text AS relieved_amount,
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
                   UNION ALL
                   SELECT
                     'wip_relief'::text AS source_kind,
                     w.id, w.base_event_id, w.event_key, w.event_name, w.movement_id,
                     0::bigint AS cost_entry_id, 0::bigint AS transaction_id, 0::bigint AS transaction_entry_id,
                     w.wip_relief_id, w.order_id, w.order_code,
                     w.sales_order_id, w.sales_order_number,
                     w.sales_order_line_number, w.delivery_id,
                     w.return_id, w.reason, w.relieved_amount::text AS relieved_amount,
                     w.movement_kind, w.movement_kind AS transaction_kind,
                     w.reason AS entry_kind, w.reason AS cost_source,
                     0::bigint AS item_id, w.order_code AS sku,
                     NULL::bigint AS lot_id, NULL::text AS lot_code, NULL::text AS lot_kind,
                     ''::text AS quantity, ''::text AS native_unit_code,
                     ''::text AS unit_cost, w.amount::text AS amount,
                     w.currency_code, w.effective_date::text AS effective_date, w.period,
                     NULL::bigint AS closing_id, NULL::integer AS closing_run_number,
                     w.account_role, w.counterpart_role,
                     w.cost_center, NULL::bigint AS reverses_transaction_id,
                     NULL::text AS reverses_movement_id, NULL::text AS reversal_reason,
                     w.status, w.hold_code, w.hold_message,
                     w.batch_id, w.inventory_batch_line_id, w.counterpart_batch_line_id,
                     to_char(w.received_at AT TIME ZONE 'UTC', '{ISO_TS}') AS received_at,
                     to_char(w.posted_at AT TIME ZONE 'UTC', '{ISO_TS}') AS posted_at
                   FROM finance_ledger_wip_relief_events w
                   WHERE w.tenant_id = $1 AND w.company_id = $2
                 )
                 SELECT *
                 FROM combined c
                 WHERE c.id < $3
                   AND ($4::text IS NULL OR c.period = $4)
                   AND ($5::text IS NULL OR c.status = $5)
                   AND ($6::text IS NULL OR c.hold_code = $6)
                   AND ($7::bigint IS NULL OR c.batch_id = $7)
                   AND ($8::bigint IS NULL OR c.inventory_batch_line_id = $8 OR c.counterpart_batch_line_id = $8)
                   AND ($9::bigint IS NULL OR c.batch_id IN (
                         SELECT b.id FROM finance_ledger_inventory_batches b
                         WHERE b.tenant_id = $1 AND b.company_id = $2 AND b.entry_id = $9
                       ))
                   AND ($10::bigint IS NULL OR c.inventory_batch_line_id IN (
                         SELECT bl.id FROM finance_ledger_inventory_batch_lines bl
                         WHERE bl.tenant_id = $1 AND bl.company_id = $2 AND bl.entry_line_id = $10
                       ) OR c.counterpart_batch_line_id IN (
                         SELECT bl.id FROM finance_ledger_inventory_batch_lines bl
                         WHERE bl.tenant_id = $1 AND bl.company_id = $2 AND bl.entry_line_id = $10
                       ))
                   AND ($11::text IS NULL
                        OR position(lower($11) in lower(c.sku)) > 0
                        OR position(lower($11) in lower(c.movement_id)) > 0
                        OR position(lower($11) in lower(COALESCE(c.cost_center, ''))) > 0
                        OR position(lower($11) in lower(COALESCE(c.hold_message, ''))) > 0
                        OR position(lower($11) in lower(c.movement_kind)) > 0
                        OR position(lower($11) in lower(c.cost_source)) > 0)
                 ORDER BY c.id DESC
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

    let mut out = Vec::with_capacity(rows.len());
    let mut last_id = None;
    for row in &rows {
        let id: i64 = row.get("id");
        last_id = Some(id);
        let source_kind: &str = row.get("source_kind");
        if source_kind == "inventory" {
            let mut val = serde_json::to_value(event_from_row(row)?)
                .map_err(|_| LedgerError::Failed(Error::Internal))?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert("source_kind".into(), json!("inventory"));
            }
            out.push(val);
        } else {
            #[derive(Serialize)]
            struct CombinedWipRow {
                id: i64,
                source_kind: &'static str,
                base_event_id: Option<i64>,
                event_key: String,
                event_name: String,
                movement_id: String,
                wip_relief_id: Option<i64>,
                order_id: Option<i64>,
                order_code: Option<String>,
                sales_order_id: Option<i64>,
                sales_order_number: Option<String>,
                sales_order_line_number: Option<i32>,
                delivery_id: Option<i64>,
                return_id: Option<i64>,
                movement_kind: String,
                reason: Option<String>,
                cost_source: String,
                sku: String,
                lot_id: Option<i64>,
                lot_code: Option<String>,
                lot_kind: Option<String>,
                quantity: &'static str,
                native_unit_code: &'static str,
                unit_cost: &'static str,
                amount: String,
                relieved_amount: Option<String>,
                currency_code: String,
                effective_date: String,
                period: String,
                account_role: String,
                counterpart_role: String,
                cost_center: Option<String>,
                reverses_transaction_id: Option<i64>,
                reverses_movement_id: Option<String>,
                reversal_reason: Option<String>,
                status: String,
                hold_code: Option<String>,
                hold_message: Option<String>,
                batch_id: Option<i64>,
                inventory_batch_line_id: Option<i64>,
                counterpart_batch_line_id: Option<i64>,
                received_at: String,
                posted_at: Option<String>,
            }
            let posted_at: Option<String> = row.get("posted_at");
            let posted_val = posted_at
                .map(|raw| Ok::<_, LedgerError>(parse_ts(raw)?.to_string()))
                .transpose()?;
            let received_val = parse_ts(row.get("received_at"))?.to_string();
            let eff_date = parse_date(row.get("effective_date"))?.to_string();
            let val = serde_json::to_value(CombinedWipRow {
                id,
                source_kind: "wip_relief",
                base_event_id: row.get("base_event_id"),
                event_key: row.get("event_key"),
                event_name: row.get("event_name"),
                movement_id: row.get("movement_id"),
                wip_relief_id: row.get("wip_relief_id"),
                order_id: row.get("order_id"),
                order_code: row.get("order_code"),
                sales_order_id: row.get("sales_order_id"),
                sales_order_number: row.get("sales_order_number"),
                sales_order_line_number: row.get("sales_order_line_number"),
                delivery_id: row.get("delivery_id"),
                return_id: row.get("return_id"),
                movement_kind: row.get("movement_kind"),
                reason: row.get("reason"),
                cost_source: row.get("cost_source"),
                sku: row.get("sku"),
                lot_id: None,
                lot_code: None,
                lot_kind: None,
                quantity: "",
                native_unit_code: "",
                unit_cost: "",
                amount: row.get("amount"),
                relieved_amount: row.get("relieved_amount"),
                currency_code: row.get("currency_code"),
                effective_date: eff_date,
                period: row.get("period"),
                account_role: row.get("account_role"),
                counterpart_role: row.get("counterpart_role"),
                cost_center: row.get("cost_center"),
                reverses_transaction_id: None,
                reverses_movement_id: None,
                reversal_reason: None,
                status: row.get("status"),
                hold_code: row.get("hold_code"),
                hold_message: row.get("hold_message"),
                batch_id: row.get("batch_id"),
                inventory_batch_line_id: row.get("inventory_batch_line_id"),
                counterpart_batch_line_id: row.get("counterpart_batch_line_id"),
                received_at: received_val,
                posted_at: posted_val,
            })
            .map_err(|_| LedgerError::Failed(Error::Internal))?;
            out.push(val);
        }
    }
    let next_after_id = (out.len() as u32 == limit).then_some(last_id).flatten();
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
