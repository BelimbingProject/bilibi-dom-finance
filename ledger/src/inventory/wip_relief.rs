//! Durable subscriber and query helpers for Factory custom-job Work in Progress
//! relief events (`factory/production_execution.wip_cost_posted` version 1).
//!
//! Stages each relief movement idempotently in `finance_ledger_wip_relief_events`,
//! deduplicated by `(tenant_id, company_id, movement_id)` as well as
//! `(tenant_id, company_id, wip_relief_id)` and `(tenant_id, event_key)`,
//! preserving signed deltas for deliveries, sales returns, ended orders, and
//! later cost adjustments without coupling to Factory crates or tables.
use super::{valid_period_str, InventoryAccountRole, InventoryCounterpartRole};
use crate::{LedgerError, Result, MODULE};
use bilibi_agent_api::OperationClient;
use bilibi_authz::SystemScope;
use bilibi_database::{Change, Error, Result as DbResult};
use bilibi_events::{Event, On, Subscribe, Subscriber, SubscriberFuture, SUBSCRIBERS};
use bilibi_module_registry::{Contribution, Provenance};
use jiff::{civil::Date, Timestamp};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::str::FromStr;
use tokio_postgres::{Row, Transaction};

/// Event recorded by Factory when custom-job Work in Progress relieves to (or
/// reverses from) Cost of Goods Sold.
pub const WIP_COST_POSTED_EVENT: &str = "factory/production_execution.wip_cost_posted";

/// Durable subscriber key for custom-job Work in Progress relief intake.
pub const WIP_COST_SUBSCRIBER: &str = "finance/ledger.wip_costs";

const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 500;
const ISO_TS: &str = "YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"";

inventory::submit! {
    Contribution::new(
        SUBSCRIBERS,
        WIP_COST_SUBSCRIBER,
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
        &Subscriber {
            events: &[On {
                event: WIP_COST_POSTED_EVENT,
                versions: &[1],
            }],
            handler: &WipCostSubscriber,
        },
    )
}

/// One staged Factory custom-job Work in Progress relief movement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WipReliefEventRecord {
    pub id: i64,
    pub base_event_id: i64,
    pub event_key: String,
    pub event_name: String,
    pub movement_id: String,
    pub wip_relief_id: i64,
    pub order_id: i64,
    pub order_code: String,
    pub sales_order_id: Option<i64>,
    pub sales_order_number: Option<String>,
    pub sales_order_line_number: Option<i32>,
    pub delivery_id: Option<i64>,
    pub return_id: Option<i64>,
    pub movement_kind: String,
    pub reason: String,
    pub amount: String,
    pub relieved_amount: String,
    pub currency_code: String,
    #[serde(serialize_with = "crate::as_text")]
    pub effective_date: Date,
    pub period: String,
    pub account_role: InventoryAccountRole,
    pub counterpart_role: InventoryCounterpartRole,
    pub cost_center: Option<String>,
    pub status: String,
    pub hold_code: Option<String>,
    pub hold_message: Option<String>,
    pub batch_id: Option<i64>,
    pub inventory_batch_line_id: Option<i64>,
    pub counterpart_batch_line_id: Option<i64>,
    #[serde(serialize_with = "crate::as_text")]
    pub received_at: Timestamp,
    #[serde(serialize_with = "crate::as_optional_text")]
    pub posted_at: Option<Timestamp>,
}

/// Filter and pagination options for [`crate::Ledger::list_wip_relief_events`].
#[derive(Clone, Debug, Default)]
pub struct WipReliefEventQuery {
    pub order_id: Option<i64>,
    pub order_code: Option<String>,
    pub reason: Option<String>,
    pub period: Option<String>,
    pub status: Option<String>,
    pub hold_code: Option<String>,
    pub batch_id: Option<i64>,
    pub batch_line_id: Option<i64>,
    pub entry_id: Option<i64>,
    pub entry_line_id: Option<i64>,
    pub search: Option<String>,
    pub after_id: Option<i64>,
    pub limit: Option<u32>,
}

#[derive(Deserialize)]
struct WipCostPayload {
    movement_id: String,
    wip_relief_id: i64,
    company_id: i64,
    order_id: i64,
    order_code: String,
    #[serde(default)]
    sales_order_id: Option<i64>,
    #[serde(default)]
    sales_order_number: Option<String>,
    #[serde(default)]
    sales_order_line_number: Option<i32>,
    #[serde(default)]
    delivery_id: Option<i64>,
    #[serde(default)]
    return_id: Option<i64>,
    movement_kind: String,
    reason: String,
    amount: String,
    #[serde(default)]
    relieved_amount: Option<String>,
    currency_code: String,
    effective_date: String,
    period: String,
    account_role: String,
    counterpart_role: String,
    #[serde(default)]
    cost_center: Option<String>,
    source_reference: Value,
    analytical_dimensions: Value,
}

struct NormalizedWipRelief {
    company_id: i64,
    event_key: String,
    movement_id: String,
    wip_relief_id: i64,
    order_id: i64,
    order_code: String,
    sales_order_id: Option<i64>,
    sales_order_number: Option<String>,
    sales_order_line_number: Option<i32>,
    delivery_id: Option<i64>,
    return_id: Option<i64>,
    reason: String,
    amount_dec: Decimal,
    amount_text: String,
    relieved_text: String,
    currency_code: String,
    effective_date_str: String,
    period: String,
    cost_center: Option<String>,
    source_reference: Value,
    analytical_dimensions: Value,
}

struct WipCostSubscriber;

impl Subscribe for WipCostSubscriber {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            if event.name != WIP_COST_POSTED_EVENT || event.version != 1 {
                return Err(Error::Invalid);
            }
            let payload: WipCostPayload =
                serde_json::from_value(event.payload.clone()).map_err(|_| Error::Invalid)?;
            let norm = normalize_payload(event, &payload)?;

            let tenant = scope.tenant();
            if tx
                .query_opt(
                    "SELECT id FROM companies
                     WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL
                     FOR NO KEY UPDATE",
                    &[&tenant, &norm.company_id],
                )
                .await?
                .is_none()
            {
                return Err(Error::NotFound);
            }

            let existing = tx
                .query(
                    "SELECT company_id, movement_id, wip_relief_id, order_id, order_code,
                            sales_order_id, sales_order_number, sales_order_line_number,
                            delivery_id, return_id, reason, amount, currency_code,
                            effective_date::text AS effective_date, period,
                            account_role, counterpart_role, cost_center,
                            source_reference, analytical_dimensions
                     FROM finance_ledger_wip_relief_events
                     WHERE tenant_id = $1
                       AND (
                         (company_id = $2 AND (movement_id = $3 OR wip_relief_id = $4))
                         OR event_key = $5
                       )",
                    &[
                        &tenant,
                        &norm.company_id,
                        &norm.movement_id,
                        &norm.wip_relief_id,
                        &norm.event_key,
                    ],
                )
                .await?;
            if existing.len() > 1 {
                return Err(Error::Conflict);
            }
            if let Some(ex) = existing.first() {
                if rows_agree(ex, &norm) {
                    return Ok(Vec::new());
                }
                return Err(Error::Conflict);
            }

            let version_i32 = i32::from(event.version);
            let row = tx
                .query_one(
                    "INSERT INTO finance_ledger_wip_relief_events (
                       tenant_id, company_id, base_event_id, event_key, event_name, event_version,
                       movement_id, wip_relief_id, order_id, order_code,
                       sales_order_id, sales_order_number, sales_order_line_number,
                       delivery_id, return_id, movement_kind, reason,
                       amount, relieved_amount, currency_code, effective_date, period,
                       account_role, counterpart_role, cost_center,
                       source_reference, analytical_dimensions, status
                     ) VALUES (
                       $1, $2, $3, $4, $5, $6,
                       $7, $8, $9, $10,
                       $11, $12, $13,
                       $14, $15, 'wip_relief', $16,
                       $17::text::numeric, $18::text::numeric, $19, $20::text::date, $21,
                       'work_in_progress', 'cost_of_goods_sold', $22,
                       $23, $24, 'pending'
                     ) RETURNING id",
                    &[
                        &tenant,
                        &norm.company_id,
                        &event.id,
                        &norm.event_key,
                        &event.name,
                        &version_i32,
                        &norm.movement_id,
                        &norm.wip_relief_id,
                        &norm.order_id,
                        &norm.order_code,
                        &norm.sales_order_id,
                        &norm.sales_order_number,
                        &norm.sales_order_line_number,
                        &norm.delivery_id,
                        &norm.return_id,
                        &norm.reason,
                        &norm.amount_text,
                        &norm.relieved_text,
                        &norm.currency_code,
                        &norm.effective_date_str,
                        &norm.period,
                        &norm.cost_center,
                        &norm.source_reference,
                        &norm.analytical_dimensions,
                    ],
                )
                .await?;
            let id: i64 = row.get(0);
            Ok(vec![Change {
                kind: "finance.ledger.wip_relief_event".into(),
                id,
                old: Value::Null,
                new: json!({
                    "company_id": norm.company_id,
                    "event_key": norm.event_key,
                    "movement_id": norm.movement_id,
                    "wip_relief_id": norm.wip_relief_id,
                    "order_id": norm.order_id,
                    "order_code": norm.order_code,
                    "reason": norm.reason,
                    "period": norm.period,
                    "effective_date": norm.effective_date_str,
                    "account_role": "work_in_progress",
                    "counterpart_role": "cost_of_goods_sold",
                    "cost_center": norm.cost_center,
                    "amount": norm.amount_text,
                    "relieved_amount": norm.relieved_text,
                    "currency_code": norm.currency_code,
                }),
            }])
        })
    }
}

fn valid_wip_reason(raw: &str) -> bool {
    matches!(
        raw,
        "delivery" | "return" | "order_ended" | "cost_adjustment"
    )
}

fn parse_signed_decimal(text: &str) -> DbResult<(Decimal, String)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(Error::Invalid);
    }
    let unsigned = trimmed.strip_prefix(['-', '+']).unwrap_or(trimmed);
    if unsigned.is_empty() {
        return Err(Error::Invalid);
    }
    let mut parts = unsigned.split('.');
    let int_part = parts.next().unwrap_or("");
    let frac_part = parts.next();
    if parts.next().is_some()
        || int_part.is_empty()
        || int_part.len() > 36
        || int_part.trim_start_matches('0').len() > 24
        || !int_part.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(Error::Invalid);
    }
    if let Some(frac) = frac_part {
        if frac.is_empty() || frac.len() > 12 || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Invalid);
        }
    }
    let dec = Decimal::from_str(trimmed).map_err(|_| Error::Invalid)?;
    if dec.is_zero() {
        return Err(Error::Invalid);
    }
    let canon = trimmed.strip_prefix('+').unwrap_or(trimmed).to_owned();
    Ok((dec, canon))
}

fn negate_decimal_text(canon: &str) -> String {
    if let Some(rest) = canon.strip_prefix('-') {
        rest.to_owned()
    } else {
        format!("-{canon}")
    }
}

fn normalize_payload(event: &Event, p: &WipCostPayload) -> DbResult<NormalizedWipRelief> {
    let event_key = event.key.trim();
    let movement_id = p.movement_id.trim();
    let order_code = p.order_code.trim();
    if event_key.is_empty()
        || event_key.chars().count() > 255
        || movement_id.is_empty()
        || movement_id.chars().count() > 128
        || p.company_id <= 0
        || p.wip_relief_id <= 0
        || p.order_id <= 0
        || order_code.is_empty()
        || order_code.chars().count() > 255
        || p.sales_order_id.is_some_and(|id| id <= 0)
        || p.sales_order_line_number.is_some_and(|n| n <= 0)
        || p.delivery_id.is_some_and(|id| id <= 0)
        || p.return_id.is_some_and(|id| id <= 0)
        || p.movement_kind.trim() != "wip_relief"
        || !valid_wip_reason(p.reason.trim())
        || p.account_role.trim() != "work_in_progress"
        || p.counterpart_role.trim() != "cost_of_goods_sold"
    {
        return Err(Error::Invalid);
    }
    let sales_order_number = match p.sales_order_number.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(s) if s.chars().count() <= 128 => Some(s.to_owned()),
        Some(_) => return Err(Error::Invalid),
    };
    let cost_center = match p.cost_center.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(s) if s.chars().count() <= 64 => Some(s.to_owned()),
        Some(_) => return Err(Error::Invalid),
    };
    let curr_trim = p.currency_code.trim();
    if curr_trim.len() != 3 || !curr_trim.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(Error::Invalid);
    }
    let currency_code = curr_trim.to_ascii_uppercase();
    let effective_date: Date = p
        .effective_date
        .trim()
        .parse()
        .map_err(|_| Error::Invalid)?;
    let effective_date_str = effective_date.to_string();
    let period = valid_period_str(&p.period).ok_or(Error::Invalid)?;
    if !effective_date_str.starts_with(&period) {
        return Err(Error::Invalid);
    }
    let (amount_dec, amount_text) = parse_signed_decimal(&p.amount)?;
    let relieved_text = match p.relieved_amount.as_deref() {
        Some(raw) => {
            let (rel_dec, rel_canon) = parse_signed_decimal(raw)?;
            if rel_dec != -amount_dec {
                return Err(Error::Invalid);
            }
            rel_canon
        }
        None => negate_decimal_text(&amount_text),
    };
    if !p.source_reference.is_object() || !p.analytical_dimensions.is_object() {
        return Err(Error::Invalid);
    }

    Ok(NormalizedWipRelief {
        company_id: p.company_id,
        event_key: event_key.to_owned(),
        movement_id: movement_id.to_owned(),
        wip_relief_id: p.wip_relief_id,
        order_id: p.order_id,
        order_code: order_code.to_owned(),
        sales_order_id: p.sales_order_id,
        sales_order_number,
        sales_order_line_number: p.sales_order_line_number,
        delivery_id: p.delivery_id,
        return_id: p.return_id,
        reason: p.reason.trim().to_owned(),
        amount_dec,
        amount_text,
        relieved_text,
        currency_code,
        effective_date_str,
        period,
        cost_center,
        source_reference: p.source_reference.clone(),
        analytical_dimensions: p.analytical_dimensions.clone(),
    })
}

fn rows_agree(ex: &Row, incoming: &NormalizedWipRelief) -> bool {
    ex.get::<_, i64>("company_id") == incoming.company_id
        && ex.get::<_, &str>("movement_id") == incoming.movement_id
        && ex.get::<_, i64>("wip_relief_id") == incoming.wip_relief_id
        && ex.get::<_, i64>("order_id") == incoming.order_id
        && ex.get::<_, &str>("order_code") == incoming.order_code
        && ex.get::<_, Option<i64>>("sales_order_id") == incoming.sales_order_id
        && ex.get::<_, Option<String>>("sales_order_number") == incoming.sales_order_number
        && ex.get::<_, Option<i32>>("sales_order_line_number") == incoming.sales_order_line_number
        && ex.get::<_, Option<i64>>("delivery_id") == incoming.delivery_id
        && ex.get::<_, Option<i64>>("return_id") == incoming.return_id
        && ex.get::<_, &str>("reason") == incoming.reason
        && ex.get::<_, Decimal>("amount") == incoming.amount_dec
        && ex.get::<_, &str>("currency_code") == incoming.currency_code
        && ex.get::<_, &str>("effective_date") == incoming.effective_date_str
        && ex.get::<_, &str>("period") == incoming.period
        && ex.get::<_, &str>("account_role") == "work_in_progress"
        && ex.get::<_, &str>("counterpart_role") == "cost_of_goods_sold"
        && ex.get::<_, Option<String>>("cost_center") == incoming.cost_center
        && ex.get::<_, Value>("source_reference") == incoming.source_reference
        && ex.get::<_, Value>("analytical_dimensions") == incoming.analytical_dimensions
}

fn parse_ts(raw: String) -> Result<Timestamp> {
    raw.parse()
        .map_err(|_| LedgerError::Failed(Error::Internal))
}

fn parse_date(raw: String) -> Result<Date> {
    raw.parse()
        .map_err(|_| LedgerError::Failed(Error::Internal))
}

pub(crate) fn wip_event_from_row(row: &Row) -> Result<WipReliefEventRecord> {
    let posted_at: Option<String> = row.get("posted_at");
    Ok(WipReliefEventRecord {
        id: row.get("id"),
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
        amount: row.get("amount"),
        relieved_amount: row.get("relieved_amount"),
        currency_code: row.get("currency_code"),
        effective_date: parse_date(row.get("effective_date"))?,
        period: row.get("period"),
        account_role: InventoryAccountRole::parse(row.get("account_role"))
            .ok_or(LedgerError::Failed(Error::Internal))?,
        counterpart_role: InventoryCounterpartRole::parse(row.get("counterpart_role"))
            .ok_or(LedgerError::Failed(Error::Internal))?,
        cost_center: row.get("cost_center"),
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
    query: &WipReliefEventQuery,
) -> Result<Vec<WipReliefEventRecord>> {
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit)
        || query.after_id.is_some_and(|id| id < 0)
        || query.order_id.is_some_and(|id| id <= 0)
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
    let reason = query
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if valid_wip_reason(s) {
                Ok(s)
            } else {
                Err(LedgerError::InvalidOption)
            }
        })
        .transpose()?;
    let order_code = query
        .order_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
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
                 WHERE e.tenant_id = $1 AND e.company_id = $2
                   AND e.id < $3
                   AND ($4::bigint IS NULL OR e.order_id = $4)
                   AND ($5::text IS NULL OR e.order_code = $5)
                   AND ($6::text IS NULL OR e.reason = $6)
                   AND ($7::text IS NULL OR e.period = $7)
                   AND ($8::text IS NULL OR e.status = $8)
                   AND ($9::text IS NULL OR e.hold_code = $9)
                   AND ($10::bigint IS NULL OR e.batch_id = $10)
                   AND ($11::bigint IS NULL OR e.inventory_batch_line_id = $11 OR e.counterpart_batch_line_id = $11)
                   AND ($12::bigint IS NULL OR e.batch_id IN (
                         SELECT b.id FROM finance_ledger_inventory_batches b
                         WHERE b.tenant_id = $1 AND b.company_id = $2 AND b.entry_id = $12
                       ))
                   AND ($13::bigint IS NULL OR e.inventory_batch_line_id IN (
                         SELECT bl.id FROM finance_ledger_inventory_batch_lines bl
                         WHERE bl.tenant_id = $1 AND bl.company_id = $2 AND bl.entry_line_id = $13
                       ) OR e.counterpart_batch_line_id IN (
                         SELECT bl.id FROM finance_ledger_inventory_batch_lines bl
                         WHERE bl.tenant_id = $1 AND bl.company_id = $2 AND bl.entry_line_id = $13
                       ))
                   AND ($14::text IS NULL
                        OR position(lower($14) in lower(e.order_code)) > 0
                        OR position(lower($14) in lower(e.movement_id)) > 0
                        OR position(lower($14) in lower(e.reason)) > 0
                        OR position(lower($14) in lower(COALESCE(e.sales_order_number, ''))) > 0
                        OR position(lower($14) in lower(COALESCE(e.cost_center, ''))) > 0
                        OR position(lower($14) in lower(COALESCE(e.hold_message, ''))) > 0)
                 ORDER BY e.id DESC
                 LIMIT $15"
            ),
            &[
                &tenant,
                &company_id,
                &after,
                &query.order_id,
                &order_code,
                &reason,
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
    rows.iter().map(wip_event_from_row).collect()
}

pub(super) fn wip_list_schema() -> Value {
    json!({
        "type": "object",
        "required": [],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1, "nullable": true},
            "order_id": {"type": "integer", "minimum": 1, "nullable": true},
            "order_code": {"type": "string", "maxLength": 255, "nullable": true},
            "reason": {"type": "string", "enum": ["delivery", "return", "order_ended", "cost_adjustment"], "nullable": true},
            "period": {"type": "string", "maxLength": 7, "nullable": true},
            "status": {"type": "string", "enum": ["pending", "held", "posted"], "nullable": true},
            "hold_code": {"type": "string", "maxLength": 64, "nullable": true},
            "batch_id": {"type": "integer", "minimum": 1, "nullable": true},
            "batch_line_id": {"type": "integer", "minimum": 1, "nullable": true},
            "entry_id": {"type": "integer", "minimum": 1, "nullable": true},
            "entry_line_id": {"type": "integer", "minimum": 1, "nullable": true},
            "search": {"type": "string", "maxLength": 100, "nullable": true},
            "after_id": {"type": "integer", "minimum": 1, "nullable": true},
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100, "nullable": true}
        }
    })
}
