//! Durable subscriber for Factory Inventory accounting events:
//! `factory/inventory.cost_posted` v1 and `factory/inventory.cost_reversed` v1.
//! Stages each event idempotently in `finance_ledger_inventory_events` without
//! depending on Factory crates or calling back into Factory.
use super::{valid_period_str, InventoryAccountRole, InventoryCounterpartRole};
use crate::MODULE;
use bilibi_authz::SystemScope;
use bilibi_database::{Change, Error, Result as DbResult};
use bilibi_events::{Event, On, Subscribe, Subscriber, SubscriberFuture, SUBSCRIBERS};
use bilibi_module_registry::{Contribution, Provenance};
use jiff::civil::Date;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_postgres::Transaction;

pub(crate) const COST_POSTED_EVENT: &str = "factory/inventory.cost_posted";
pub(crate) const COST_REVERSED_EVENT: &str = "factory/inventory.cost_reversed";

inventory::submit! {
    Contribution::new(
        SUBSCRIBERS,
        "finance/ledger.inventory_costs",
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
        &Subscriber {
            events: &[
                On {
                    event: COST_POSTED_EVENT,
                    versions: &[1],
                },
                On {
                    event: COST_REVERSED_EVENT,
                    versions: &[1],
                },
            ],
            handler: &InventoryCostSubscriber,
        },
    )
}

#[derive(Deserialize)]
struct InventoryCostPayload {
    movement_id: String,
    cost_entry_id: i64,
    company_id: i64,
    transaction_id: i64,
    transaction_entry_id: i64,
    movement_kind: String,
    transaction_kind: String,
    entry_kind: String,
    cost_source: String,
    item_id: i64,
    sku: String,
    lot_id: Option<i64>,
    lot_code: Option<String>,
    lot_kind: Option<String>,
    quantity: String,
    native_unit_code: String,
    unit_cost: String,
    amount: String,
    currency_code: String,
    effective_date: String,
    period: String,
    closing_id: Option<i64>,
    closing_run_number: Option<i32>,
    account_role: String,
    counterpart_role: String,
    cost_center: Option<String>,
    #[serde(default)]
    reverses_transaction_id: Option<i64>,
    #[serde(default)]
    reverses_movement_id: Option<String>,
    #[serde(default)]
    reversal_reason: Option<String>,
    #[serde(default)]
    source_reference: Value,
    #[serde(default)]
    analytical_dimensions: Value,
}

struct InventoryCostSubscriber;

impl Subscribe for InventoryCostSubscriber {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            let payload: InventoryCostPayload =
                serde_json::from_value(event.payload.clone()).map_err(|_| Error::Invalid)?;
            validate_payload(event, &payload)?;

            let tenant = scope.tenant();
            if tx
                .query_opt(
                    "SELECT id FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR NO KEY UPDATE",
                    &[&tenant, &payload.company_id],
                )
                .await?
                .is_none()
            {
                return Err(Error::NotFound);
            }

            // Idempotent on `(tenant_id, event_key)`: a redelivery writes nothing.
            if tx
                .query_opt(
                    "SELECT 1 FROM finance_ledger_inventory_events WHERE tenant_id=$1 AND event_key=$2",
                    &[&tenant, &event.key],
                )
                .await?
                .is_some()
            {
                return Ok(Vec::new());
            }

            let cost_center = payload
                .cost_center
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let currency = payload.currency_code.trim().to_ascii_uppercase();
            let period = valid_period_str(&payload.period).ok_or(Error::Invalid)?;
            let source_ref = if payload.source_reference.is_object() {
                payload.source_reference
            } else {
                json!({})
            };
            let dimensions = if payload.analytical_dimensions.is_object() {
                payload.analytical_dimensions
            } else {
                json!({})
            };

            let row = tx
                .query_one(
                    "INSERT INTO finance_ledger_inventory_events (
                       tenant_id, company_id, base_event_id, event_key, event_name, event_version,
                       movement_id, cost_entry_id, transaction_id, transaction_entry_id,
                       movement_kind, transaction_kind, entry_kind, cost_source,
                       item_id, sku, lot_id, lot_code, lot_kind,
                       quantity, native_unit_code, unit_cost, amount, currency_code,
                       effective_date, period, closing_id, closing_run_number,
                       account_role, counterpart_role, cost_center,
                       reverses_transaction_id, reverses_movement_id, reversal_reason,
                       source_reference, analytical_dimensions, status
                     ) VALUES (
                       $1, $2, $3, $4, $5, $6,
                       $7, $8, $9, $10,
                       $11, $12, $13, $14,
                       $15, $16, $17, $18, $19,
                       $20::text::numeric, $21, $22::text::numeric, $23::text::numeric, $24,
                       $25::text::date, $26, $27, $28,
                       $29, $30, $31,
                       $32, $33, $34,
                       $35, $36, 'pending'
                     ) RETURNING id",
                    &[
                        &tenant,
                        &payload.company_id,
                        &event.id,
                        &event.key,
                        &event.name,
                        &i32::from(event.version),
                        &payload.movement_id,
                        &payload.cost_entry_id,
                        &payload.transaction_id,
                        &payload.transaction_entry_id,
                        &payload.movement_kind,
                        &payload.transaction_kind,
                        &payload.entry_kind,
                        &payload.cost_source,
                        &payload.item_id,
                        &payload.sku,
                        &payload.lot_id,
                        &payload.lot_code,
                        &payload.lot_kind,
                        &payload.quantity,
                        &payload.native_unit_code,
                        &payload.unit_cost,
                        &payload.amount,
                        &currency,
                        &payload.effective_date,
                        &period,
                        &payload.closing_id,
                        &payload.closing_run_number,
                        &payload.account_role,
                        &payload.counterpart_role,
                        &cost_center,
                        &payload.reverses_transaction_id,
                        &payload.reverses_movement_id,
                        &payload.reversal_reason,
                        &source_ref,
                        &dimensions,
                    ],
                )
                .await?;
            let id: i64 = row.get(0);
            Ok(vec![Change {
                kind: "finance.ledger.inventory_event".into(),
                id,
                old: Value::Null,
                new: json!({
                    "company_id": payload.company_id,
                    "event_key": event.key,
                    "movement_id": payload.movement_id,
                    "period": period,
                    "effective_date": payload.effective_date,
                    "account_role": payload.account_role,
                    "counterpart_role": payload.counterpart_role,
                    "cost_center": cost_center,
                    "amount": payload.amount,
                    "currency_code": currency,
                }),
            }])
        })
    }
}

fn validate_payload(event: &Event, p: &InventoryCostPayload) -> DbResult<()> {
    if event.key.trim().is_empty()
        || p.movement_id.trim().is_empty()
        || p.company_id <= 0
        || p.cost_entry_id <= 0
        || p.transaction_id <= 0
        || p.transaction_entry_id <= 0
        || p.item_id <= 0
        || p.sku.trim().is_empty()
        || p.native_unit_code.trim().is_empty()
        || p.movement_kind.trim().is_empty()
        || p.transaction_kind.trim().is_empty()
        || p.entry_kind.trim().is_empty()
        || p.cost_source.trim().is_empty()
    {
        return Err(Error::Invalid);
    }
    if p.currency_code.trim().len() != 3
        || !p
            .currency_code
            .trim()
            .bytes()
            .all(|b| b.is_ascii_alphabetic())
    {
        return Err(Error::Invalid);
    }
    p.effective_date
        .parse::<Date>()
        .map_err(|_| Error::Invalid)?;
    valid_period_str(&p.period).ok_or(Error::Invalid)?;
    InventoryAccountRole::parse(&p.account_role).ok_or(Error::Invalid)?;
    InventoryCounterpartRole::parse(&p.counterpart_role).ok_or(Error::Invalid)?;
    valid_decimal_text(&p.quantity)?;
    valid_decimal_text(&p.unit_cost)?;
    valid_decimal_text(&p.amount)?;
    if let Some(cc) = &p.cost_center {
        if cc.trim().chars().count() > 64 {
            return Err(Error::Invalid);
        }
    }
    if event.name == COST_REVERSED_EVENT && p.reverses_transaction_id.is_none() {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn valid_decimal_text(text: &str) -> DbResult<()> {
    let s = text.trim();
    if s.is_empty() {
        return Err(Error::Invalid);
    }
    let s = s.strip_prefix(['-', '+']).unwrap_or(s);
    if s.is_empty() {
        return Err(Error::Invalid);
    }
    let mut parts = s.split('.');
    let int_part = parts.next().unwrap_or("");
    let frac_part = parts.next();
    if parts.next().is_some()
        || int_part.is_empty()
        || !int_part.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(Error::Invalid);
    }
    if let Some(frac) = frac_part {
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}
