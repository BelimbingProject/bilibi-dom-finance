//! Disposable walkthrough proof for Factory inventory-to-ledger accounting:
//! - Idempotent subscription handling of `factory/inventory.cost_posted` v1 and
//!   `factory/inventory.cost_reversed` v1 across movement/entry kinds
//! - Unmapped `(account_role, counterpart_role)`, missing `cost_center` value,
//!   and currency-mismatch holds (never silent suspense)
//! - Account mapping setup/update/removal with change audit & Forbidden
//!   dimension-tag omission per account
//! - Period-close auto-post + refusal with held count until cleared
//! - Daily summarised journal posting (reversals and period adjustments net
//!   before rounding), line-level drill-down, Auditor Pack CSVs
//! - Daily scheduled job sweep (`finance/ledger/inventory-posting`)
//! - 100,000-event single-day set-based posting benchmark + `--serve` UI mode
use bilibi_agent_api::page::PageContracts;
use bilibi_authz::{grants::Grants, SystemScope};
use bilibi_base::events::{Event, Subscriber, SUBSCRIBERS};
use bilibi_database::Error;
use bilibi_finance_ledger::{
    AccountType, DimensionRequirement, EntryQuery, InventoryAccountRole, InventoryCounterpartRole,
    InventoryEventQuery, Ledger, LedgerError, NewAccount, NewDimension, NewDimensionRule,
    NewDimensionValue, NewInventoryMapping, INVENTORY_PRINCIPAL,
};
use bilibi_finance_reports::Reports;
use bilibi_finance_walkthrough_fixture::{
    attachments::configure_storage, install, sign_in, without_step_up, COMPANY, PASSWORD,
};
use bilibi_queue::Executor;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{Cursor, Read},
    os::unix::fs::PermissionsExt,
    str::FromStr,
    time::{Duration, Instant},
};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reports_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

#[allow(clippy::too_many_arguments)]
fn cost_payload(
    cost_entry_id: i64,
    movement_id: &str,
    movement_kind: &str,
    entry_kind: &str,
    cost_source: &str,
    sku: &str,
    amount: &str,
    currency_code: &str,
    effective_date: &str,
    period: &str,
    account_role: &str,
    counterpart_role: &str,
    cost_center: Option<&str>,
    reversal_reason: Option<&str>,
) -> Value {
    json!({
        "movement_id": movement_id,
        "cost_entry_id": cost_entry_id,
        "company_id": COMPANY,
        "transaction_id": 10_000 + cost_entry_id,
        "transaction_entry_id": cost_entry_id,
        "movement_kind": movement_kind,
        "transaction_kind": if reversal_reason.is_some() { "reversal" } else { movement_kind },
        "entry_kind": entry_kind,
        "cost_source": cost_source,
        "item_id": 500 + (cost_entry_id % 10),
        "sku": sku,
        "lot_id": 900 + (cost_entry_id % 5),
        "lot_code": format!("LOT-{:03}", cost_entry_id % 5 + 1),
        "lot_kind": "standard",
        "quantity": "10.000000000000",
        "native_unit_code": "PCS",
        "unit_cost": "12.500000000000",
        "amount": amount,
        "currency_code": currency_code,
        "effective_date": effective_date,
        "period": period,
        "closing_id": if entry_kind == "period_adjustment" { Some(1_i64) } else { None },
        "closing_run_number": if entry_kind == "period_adjustment" { Some(1_i32) } else { None },
        "account_role": account_role,
        "counterpart_role": counterpart_role,
        "cost_center": cost_center,
        "reverses_transaction_id": if reversal_reason.is_some() { Some(9001_i64) } else { None },
        "reverses_movement_id": if reversal_reason.is_some() { Some("mov-orig") } else { None },
        "reversal_reason": reversal_reason,
        "source_reference": {"module": "factory/inventory", "cost_entry_id": cost_entry_id},
        "analytical_dimensions": {"cost_center": cost_center}
    })
}

async fn deliver_subscriber_event(
    db: &mut bilibi_database::Db,
    subscriber: &'static Subscriber,
    sys_scope: &SystemScope,
    seq: i64,
    event_name: &str,
    payload: Value,
) -> Outcome<usize> {
    let client = db.get_mut().await?;
    let key = format!(
        "cost_entry:{}",
        payload["cost_entry_id"].as_i64().unwrap_or(seq)
    );
    let event = Event {
        id: seq,
        tenant: 1,
        name: event_name.to_owned(),
        version: 1,
        subject: format!(
            "material:{COMPANY}:{}",
            payload["item_id"].as_i64().unwrap_or(1)
        ),
        key,
        payload,
        recorded_at: "2026-02-15T10:00:00.000000Z".to_owned(),
        attempt: 1,
        cause: None,
    };
    let sql = (**client).transaction().await?;
    let changes = subscriber.handler.handle(&sql, sys_scope, &event).await?;
    let count = changes.len();
    sql.commit().await?;
    Ok(count)
}

#[tokio::main]
async fn main() -> Outcome<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let serve = std::env::args().any(|a| a == "--serve");
    let skip_bench = std::env::var("SKIP_BENCH").is_ok();

    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4388".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    without_step_up(&app.services)?;
    let services = &app.services;
    let installed = install(db, services).await?;

    let manager = sign_in(db, services, 1, 1).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let grants = services.get::<Grants>("base/authz.grants")?;

    println!("== 1. Chart of accounts and cost_center analytical dimension");
    let acc_rm = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1200", "Raw material inventory", AccountType::Asset),
        )
        .await?
        .id;
    let acc_wip = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1210", "Work in progress inventory", AccountType::Asset),
        )
        .await?
        .id;
    let acc_fg = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1220", "Finished goods inventory", AccountType::Asset),
        )
        .await?
        .id;
    let acc_xfer = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1290", "Inventory transfer clearing", AccountType::Asset),
        )
        .await?
        .id;
    let acc_grni = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new(
                "2200",
                "Goods received not invoiced",
                AccountType::Liability,
            ),
        )
        .await?
        .id;
    let acc_cogs = installed
        .accounts
        .iter()
        .find(|a| a.code == "5000")
        .expect("5000 COGS")
        .id;
    let acc_var = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("5100", "Inventory variance", AccountType::Expense),
        )
        .await?
        .id;

    let cc_dim = ledger
        .create_dimension(
            db,
            &manager,
            COMPANY,
            &NewDimension::new("cost_center", "Cost center"),
        )
        .await?;
    let val_assy = ledger
        .create_dimension_value(
            db,
            &manager,
            COMPANY,
            &NewDimensionValue::new(cc_dim.id, "WC-ASSY", "Assembly work centre"),
        )
        .await?;
    let val_pack = ledger
        .create_dimension_value(
            db,
            &manager,
            COMPANY,
            &NewDimensionValue::new(cc_dim.id, "WC-PACK", "Packing work centre"),
        )
        .await?;
    // GRNI does not take cost_center tags; Expense (COGS/Variance) requires them.
    ledger
        .create_dimension_rule(
            db,
            &manager,
            COMPANY,
            &NewDimensionRule::for_code_range(
                cc_dim.id,
                "2200",
                "2200",
                DimensionRequirement::Forbidden,
            )
            .with_priority(10),
        )
        .await?;
    ledger
        .create_dimension_rule(
            db,
            &manager,
            COMPANY,
            &NewDimensionRule::for_account_kind(
                cc_dim.id,
                AccountType::Expense,
                DimensionRequirement::Required,
            )
            .with_priority(20),
        )
        .await?;

    // Find the registered subscriber contribution directly via catalog.
    let subscriber = services
        .catalog()?
        .entries::<Subscriber>(SUBSCRIBERS)?
        .iter()
        .find(|e| e.id == "finance/ledger.inventory_costs")
        .map(|e| e.get::<Subscriber>().expect("inventory subscriber payload"))
        .expect("finance/ledger.inventory_costs subscriber");
    let sys_scope = {
        let client = db.get().await?;
        SystemScope::rehydrate(&**client, 1, Some("domain-events")).await?
    };

    println!(
        "== 2. Stage Factory events (all kinds, reversal, period adjustment, idempotent duplicate, holds)"
    );
    // Period 2026-01 has no inventory activity, close it cleanly first so closing 2026-02 works in order.
    let years = ledger.list_fiscal_years(db, &manager, COMPANY).await?;
    let jan_period = years[0].periods[0].clone();
    let feb_period = years[0].periods[1].clone();
    let mar_period = years[0].periods[2].clone();
    ledger
        .close_period(db, &manager, COMPANY, jan_period.id, None)
        .await?;

    let feb_events = vec![
        // 1: Receipt into Raw Material from GRNI (note GRNI is Forbidden for cost_center -> tag omitted on GRNI line only)
        (
            1,
            "factory/inventory.cost_posted",
            cost_payload(
                101,
                "mov-rcpt-1",
                "receipt",
                "original",
                "po_receipt",
                "RM-STEEL-01",
                "125.005000000000",
                "MYR",
                "2026-02-10",
                "2026-02",
                "raw_material",
                "goods_received_not_invoiced",
                Some("WC-ASSY"),
                None,
            ),
        ),
        // 2: Production consumption (RM -> WIP)
        (
            2,
            "factory/inventory.cost_posted",
            cost_payload(
                102,
                "mov-cons-1",
                "production_consumption",
                "original",
                "fifo",
                "RM-STEEL-01",
                "-40.000000000000",
                "MYR",
                "2026-02-10",
                "2026-02",
                "raw_material",
                "work_in_progress",
                Some("WC-ASSY"),
                None,
            ),
        ),
        // 3: Production output (WIP -> Finished Goods)
        (
            3,
            "factory/inventory.cost_posted",
            cost_payload(
                103,
                "mov-out-1",
                "production_output",
                "original",
                "mfg_cost",
                "FG-UNIT-01",
                "40.000000000000",
                "MYR",
                "2026-02-10",
                "2026-02",
                "finished_goods",
                "work_in_progress",
                Some("WC-ASSY"),
                None,
            ),
        ),
        // 4: Delivery issue (Finished Goods -> COGS) on 2026-02-10
        (
            4,
            "factory/inventory.cost_posted",
            cost_payload(
                104,
                "mov-del-1",
                "delivery_issue",
                "original",
                "fifo",
                "FG-UNIT-01",
                "-30.000000000000",
                "MYR",
                "2026-02-10",
                "2026-02",
                "finished_goods",
                "cost_of_goods_sold",
                Some("WC-PACK"),
                None,
            ),
        ),
        // 5: Partial reversal of delivery issue on 2026-02-10 -> nets within same key!
        (
            5,
            "factory/inventory.cost_reversed",
            cost_payload(
                105,
                "mov-del-rev-1",
                "delivery_issue",
                "reversal",
                "fifo",
                "FG-UNIT-01",
                "10.000000000000",
                "MYR",
                "2026-02-10",
                "2026-02",
                "finished_goods",
                "cost_of_goods_sold",
                Some("WC-PACK"),
                Some("Returned partial delivery"),
            ),
        ),
        // 6: Transfer on 2026-02-14
        (
            6,
            "factory/inventory.cost_posted",
            cost_payload(
                106,
                "mov-xfer-1",
                "transfer",
                "original",
                "transfer",
                "FG-UNIT-01",
                "15.000000000000",
                "MYR",
                "2026-02-14",
                "2026-02",
                "finished_goods",
                "inventory_transfer",
                Some("WC-PACK"),
                None,
            ),
        ),
        // 7: Transform input & output + count adjustment + cost basis adjustment + revaluation + period_adjustment on 2026-02-28
        (
            7,
            "factory/inventory.cost_posted",
            cost_payload(
                107,
                "mov-tin-1",
                "transform_input",
                "original",
                "fifo",
                "RM-STEEL-01",
                "-5.000000000000",
                "MYR",
                "2026-02-28",
                "2026-02",
                "raw_material",
                "work_in_progress",
                Some("WC-ASSY"),
                None,
            ),
        ),
        (
            8,
            "factory/inventory.cost_posted",
            cost_payload(
                108,
                "mov-tout-1",
                "transform_output",
                "original",
                "mfg_cost",
                "FG-UNIT-01",
                "5.000000000000",
                "MYR",
                "2026-02-28",
                "2026-02",
                "finished_goods",
                "work_in_progress",
                Some("WC-ASSY"),
                None,
            ),
        ),
        (
            9,
            "factory/inventory.cost_posted",
            cost_payload(
                109,
                "mov-cnt-1",
                "count_adjustment",
                "original",
                "cycle_count",
                "RM-STEEL-01",
                "-2.250000000000",
                "MYR",
                "2026-02-28",
                "2026-02",
                "raw_material",
                "variance",
                Some("WC-ASSY"),
                None,
            ),
        ),
        (
            10,
            "factory/inventory.cost_posted",
            cost_payload(
                110,
                "mov-cba-1",
                "cost_basis_adjustment",
                "adjustment",
                "landed_cost",
                "RM-STEEL-01",
                "3.100000000000",
                "MYR",
                "2026-02-28",
                "2026-02",
                "raw_material",
                "variance",
                Some("WC-ASSY"),
                None,
            ),
        ),
        (
            11,
            "factory/inventory.cost_posted",
            cost_payload(
                111,
                "mov-reval-1",
                "revaluation",
                "revaluation",
                "standard_cost",
                "FG-UNIT-01",
                "4.150000000000",
                "MYR",
                "2026-02-28",
                "2026-02",
                "finished_goods",
                "variance",
                Some("WC-PACK"),
                None,
            ),
        ),
        (
            12,
            "factory/inventory.cost_posted",
            cost_payload(
                112,
                "mov-padj-1",
                "delivery_issue",
                "period_adjustment",
                "period_close",
                "FG-UNIT-01",
                "-6.000000000000",
                "MYR",
                "2026-02-28",
                "2026-02",
                "finished_goods",
                "cost_of_goods_sold",
                Some("WC-PACK"),
                None,
            ),
        ),
        // 13: Event with unmapped cost center (initially held in Feb, later mapped via dimension value or left held if in March)
        (
            13,
            "factory/inventory.cost_posted",
            cost_payload(
                113,
                "mov-cc-fix",
                "receipt",
                "original",
                "po_receipt",
                "RM-STEEL-01",
                "10.000000000000",
                "MYR",
                "2026-02-15",
                "2026-02",
                "raw_material",
                "goods_received_not_invoiced",
                Some("WC-NEW"),
                None,
            ),
        ),
    ];
    for (seq, name, payload) in &feb_events {
        let n = deliver_subscriber_event(db, subscriber, &sys_scope, *seq, name, payload.clone())
            .await?;
        assert_eq!(n, 1);
    }
    // Idempotent redelivery of event #101:
    let dup_changes = deliver_subscriber_event(
        db,
        subscriber,
        &sys_scope,
        999,
        feb_events[0].1,
        feb_events[0].2.clone(),
    )
    .await?;
    assert_eq!(dup_changes, 0);
    // March events: one ready once mapped, plus a currency mismatch held event (and unmapped transfer if serve wants to show one!)
    deliver_subscriber_event(
        db,
        subscriber,
        &sys_scope,
        14,
        "factory/inventory.cost_posted",
        cost_payload(
            201,
            "mov-mar-fx",
            "receipt",
            "original",
            "po_receipt",
            "RM-IMPORT-01",
            "50.000000000000",
            "USD",
            "2026-03-05",
            "2026-03",
            "raw_material",
            "goods_received_not_invoiced",
            Some("WC-ASSY"),
            None,
        ),
    )
    .await?;

    let staged = ledger
        .list_inventory_events(db, &viewer, COMPANY, &InventoryEventQuery::default())
        .await?;
    assert_eq!(staged.len(), 14, "duplicate event_key must be idempotent");

    println!("== 3. Period close refusal while unposted / held inventory events exist");
    let refused_close = ledger
        .close_period(db, &manager, COMPANY, feb_period.id, None)
        .await;
    assert!(
        matches!(
            refused_close,
            Err(LedgerError::UnpostedInventoryEvents { ref period, count: 13, .. }) if period == "2026-02"
        ),
        "expected UnpostedInventoryEvents(count=13), got {refused_close:?}"
    );

    println!("== 4. Configure mappings (create, update, remove, re-create + audit history)");
    let pairs = [
        (
            InventoryAccountRole::RawMaterial,
            InventoryCounterpartRole::GoodsReceivedNotInvoiced,
            acc_rm,
            acc_grni,
        ),
        (
            InventoryAccountRole::RawMaterial,
            InventoryCounterpartRole::WorkInProgress,
            acc_rm,
            acc_wip,
        ),
        (
            InventoryAccountRole::FinishedGoods,
            InventoryCounterpartRole::WorkInProgress,
            acc_fg,
            acc_wip,
        ),
        (
            InventoryAccountRole::FinishedGoods,
            InventoryCounterpartRole::CostOfGoodsSold,
            acc_fg,
            acc_cogs,
        ),
        (
            InventoryAccountRole::FinishedGoods,
            InventoryCounterpartRole::InventoryTransfer,
            acc_fg,
            acc_xfer,
        ),
        (
            InventoryAccountRole::RawMaterial,
            InventoryCounterpartRole::Variance,
            acc_rm,
            acc_var,
        ),
        (
            InventoryAccountRole::FinishedGoods,
            InventoryCounterpartRole::Variance,
            acc_fg,
            acc_var,
        ),
    ];
    for (ar, cr, inv_a, cp_a) in pairs {
        ledger
            .set_inventory_mapping(
                db,
                &manager,
                COMPANY,
                &NewInventoryMapping {
                    account_role: ar,
                    counterpart_role: cr,
                    inventory_account_id: inv_a,
                    counterpart_account_id: cp_a,
                    reason: Some("Initial mapping".into()),
                },
            )
            .await?;
    }
    // Exercise remove + re-add of one mapping to verify mapping change history.
    ledger
        .remove_inventory_mapping(
            db,
            &manager,
            COMPANY,
            InventoryAccountRole::FinishedGoods,
            InventoryCounterpartRole::InventoryTransfer,
            Some("Verify remove audit"),
        )
        .await?;
    ledger
        .set_inventory_mapping(
            db,
            &manager,
            COMPANY,
            &NewInventoryMapping {
                account_role: InventoryAccountRole::FinishedGoods,
                counterpart_role: InventoryCounterpartRole::InventoryTransfer,
                inventory_account_id: acc_fg,
                counterpart_account_id: acc_xfer,
                reason: Some("Restore transfer mapping".into()),
            },
        )
        .await?;
    let map_changes = ledger
        .list_inventory_mapping_changes(db, &viewer, COMPANY, None, None)
        .await?;
    assert!(map_changes.iter().any(|c| c.action == "removed"));
    assert!(map_changes.iter().any(|c| c.action == "created"));

    // Event #113 has WC-NEW -> closing Feb still refuses with count=1 while WC-NEW is unmapped,
    // AND closing posts the other 12 mapped Feb events only in a non-close post or rolls back atomically on close!
    let refused_close_one = ledger
        .close_period(db, &manager, COMPANY, feb_period.id, None)
        .await;
    assert!(
        matches!(
            refused_close_one,
            Err(LedgerError::UnpostedInventoryEvents { count: 1, .. })
        ),
        "expected UnpostedInventoryEvents(count=1) after mapping roles, got {refused_close_one:?}"
    );
    // Notice rollback kept all 12 Feb events still unposted because close_period aborted!
    assert_eq!(
        ledger
            .list_inventory_events(
                db,
                &viewer,
                COMPANY,
                &InventoryEventQuery {
                    period: Some("2026-02".into()),
                    status: Some("posted".into()),
                    ..InventoryEventQuery::default()
                }
            )
            .await?
            .len(),
        0
    );

    // Now create WC-NEW dimension value so event #113 clears!
    let _val_new = ledger
        .create_dimension_value(
            db,
            &manager,
            COMPANY,
            &NewDimensionValue::new(cc_dim.id, "WC-NEW", "New work centre"),
        )
        .await?;

    println!(
        "== 5. Period close auto-posts all 13 Feb events into summarised daily journals and closes 2026-02"
    );
    let closed_feb = ledger
        .close_period(db, &manager, COMPANY, feb_period.id, None)
        .await?;
    assert_eq!(
        closed_feb.status,
        bilibi_finance_ledger::PeriodStatus::Closed
    );

    let feb_batches = ledger
        .list_inventory_batches(db, &viewer, COMPANY, Some("2026-02"), None, None)
        .await?;
    // Distinct effective dates in Feb: 2026-02-10, 2026-02-14, 2026-02-15, 2026-02-28 => 4 batches!
    assert_eq!(feb_batches.len(), 4, "expected 4 daily batches in 2026-02");
    for batch in &feb_batches {
        let detail = ledger
            .get_inventory_batch(db, &viewer, COMPANY, batch.id)
            .await?;
        assert_eq!(detail.batch.total_debit, detail.batch.total_credit);
        let entry = ledger
            .get_entry(db, &viewer, COMPANY, batch.entry_id.expect("GL entry"))
            .await?;
        assert_eq!(
            entry
                .owner
                .as_ref()
                .map(|o| (o.module.as_str(), o.record.as_str())),
            Some((
                "finance/ledger",
                format!("inventory_batch:{}", batch.id).as_str()
            ))
        );
        // Verify GRNI line on receipt batch has NO cost_center tag (Forbidden rule respected!)
        for line in &entry.lines {
            if line.account_id == acc_grni {
                assert!(
                    line.dimensions.is_empty(),
                    "GRNI Forbidden rule must omit cost_center tag only on GRNI line"
                );
            } else if line.account_id == acc_rm
                || line.account_id == acc_fg
                || line.account_id == acc_cogs
            {
                assert!(
                    line.dimensions.iter().any(|d| d.value_id == val_assy.id
                        || d.value_id == val_pack.id
                        || d.dimension_code == "cost_center"),
                    "expected cost_center tag on inventory/COGS line"
                );
            }
        }
    }
    // Check Feb 28th period adjustment & count adjustment netted raw_material/variance:
    // -2.25 + 3.10 = +0.85 MYR! And total drill-down events on Feb 28 = 6 events.
    let feb28 = feb_batches
        .iter()
        .find(|b| b.entry_date == date(2026, 2, 28))
        .expect("Feb 28 batch");
    assert_eq!(feb28.event_count, 6);
    let feb28_detail = ledger
        .get_inventory_batch(db, &viewer, COMPANY, feb28.id)
        .await?;
    let rm_feb28_line = feb28_detail
        .lines
        .iter()
        .find(|l| l.account_id == acc_rm)
        .expect("Feb 28 RM line");
    assert_eq!(
        rm_feb28_line.credit,
        bilibi_finance_ledger::Money::new(
            Decimal::from_str("4.15").unwrap(),
            installed.book.minor_units
        )?
    );
    // Drill-down back to source events from line id:
    let rm_feb28_events = ledger
        .list_inventory_events(
            db,
            &viewer,
            COMPANY,
            &InventoryEventQuery {
                batch_line_id: Some(rm_feb28_line.id),
                ..InventoryEventQuery::default()
            },
        )
        .await?;
    assert_eq!(rm_feb28_events.len(), 3); // transform_input (-5), count_adjustment (-2.25), cost_basis_adjustment (+3.10) => -4.15!

    // Check GL reconciliation: GRNI credit total equals 125.01 + 10.00 = 135.01 (125.005 rounds half-away-from-zero to 125.01).
    let grni_entries = ledger
        .list_entries(
            db,
            &viewer,
            COMPANY,
            &EntryQuery {
                account_id: Some(acc_grni),
                ..EntryQuery::default()
            },
        )
        .await?;
    let grni_credit: Decimal = grni_entries
        .iter()
        .flat_map(|e| &e.lines)
        .filter(|l| l.account_id == acc_grni)
        .map(|l| l.credit.amount())
        .sum();
    assert_eq!(grni_credit, Decimal::from_str("135.01").unwrap());

    println!("== 6. Evidence datasets & Auditor Pack export");
    let datasets = Ledger::evidence_datasets();
    for ds in [
        "inventory_mapping",
        "inventory_mapping_change",
        "inventory_batch",
        "inventory_batch_line",
        "inventory_event",
    ] {
        assert!(datasets.contains(&ds), "missing dataset {ds}");
        let pg = ledger
            .evidence_page(db, &viewer, COMPANY, ds, None, None)
            .await?;
        assert!(!pg.rows.is_empty(), "empty evidence page for {ds}");
    }
    if let Ok(pack_dir) = std::env::var("AUDITOR_PACK_PROOF_DIR") {
        let storage = format!("{pack_dir}/artifacts");
        std::fs::create_dir_all(&storage)?;
        std::fs::set_permissions(&storage, std::fs::Permissions::from_mode(0o700))?;
        configure_storage(db, services, &admin, &storage).await?;
        let reports = services.get::<Reports>(bilibi_finance_reports::SERVICE)?;
        let pack = reports
            .export_auditor_pack(db, &manager, COMPANY, date(2026, 2, 28))
            .await?;
        let bytes = reports
            .read_auditor_pack(db, &manager, COMPANY, &pack.id)
            .await?;
        let mut zip = zip::ZipArchive::new(Cursor::new(&bytes.bytes))?;
        let mut names = Vec::new();
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            let name = entry.name()?.into_owned();
            if name.contains("inventory_batch_line") {
                let mut text = String::new();
                entry.read_to_string(&mut text)?;
                assert!(text.lines().count() >= 2);
            }
            names.push(name);
        }
        assert!(names
            .iter()
            .any(|n| n.ends_with("inventory_batch_line.csv")));
        assert!(names.iter().any(|n| n.ends_with("inventory_event.csv")));
    }

    println!(
        "== 7. Daily scheduled job sweep as principal {}",
        INVENTORY_PRINCIPAL
    );
    for cap in [bilibi_base::schedule::EXECUTE, "admin.tenancy.tenant.list"] {
        grants
            .set_system(db, &admin, "scheduler", cap, Some(true))
            .await?;
    }
    for cap in [
        bilibi_base::schedule::EXECUTE,
        bilibi_base::schedule::TENANT_WORK,
        bilibi_finance_ledger::VIEW,
        bilibi_finance_ledger::POST_ENTRIES,
    ] {
        grants
            .set_system(db, &admin, INVENTORY_PRINCIPAL, cap, Some(true))
            .await?;
    }
    // Deliver a valid March event and trigger the queue handler via Schedule/Queue!
    deliver_subscriber_event(
        db,
        subscriber,
        &sys_scope,
        15,
        "factory/inventory.cost_posted",
        cost_payload(
            202,
            "mov-mar-sched",
            "receipt",
            "original",
            "po_receipt",
            "RM-STEEL-01",
            "88.000000000000",
            "MYR",
            "2026-03-06",
            "2026-03",
            "raw_material",
            "goods_received_not_invoiced",
            Some("WC-ASSY"),
            None,
        ),
    )
    .await?;
    // Review & run the schedule task once via Queue executor.
    let sched = services.get::<bilibi_base::schedule::Schedule>("base/schedule.store")?;
    {
        let client = db.get_mut().await?;
        sched
            .review(client, &admin, "finance/ledger/inventory-posting", true)
            .await?;
        sched
            .run_now(
                client,
                &admin,
                "finance/ledger/inventory-posting",
                jiff::Timestamp::now(),
            )
            .await?
            .expect("manual run queued");
    }
    let executor = Executor::from_services(
        services,
        &pool,
        bilibi_queue::Config {
            concurrency: 2,
            poll_interval: Duration::from_millis(50),
            lease_seconds: 30,
            max_runtime: Duration::from_secs(30),
        },
    )?;
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(executor.run(shutdown));
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let posted = ledger
                .list_inventory_events(
                    db,
                    &viewer,
                    COMPANY,
                    &InventoryEventQuery {
                        period: Some("2026-03".into()),
                        status: Some("posted".into()),
                        ..InventoryEventQuery::default()
                    },
                )
                .await?;
            if !posted.is_empty() {
                return Ok::<_, bilibi_finance_ledger::LedgerError>(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await??;
    let _ = stop.send(true);
    worker.await??;
    // Period 2026-03 still has USD held event (201) -> close_period must still refuse with count=1!
    let refused_mar = ledger
        .close_period(db, &manager, COMPANY, mar_period.id, None)
        .await;
    assert!(matches!(
        refused_mar,
        Err(LedgerError::UnpostedInventoryEvents { count: 1, .. })
    ));

    println!("== 8. Agent operations & Live UI page verification");
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let summary_val = contracts
        .read(
            db,
            &manager,
            "finance.ledger.inventory.summary.get",
            &json!({"company_id": COMPANY}),
        )
        .await?;
    assert!(summary_val["result"]["held_count"].as_i64().unwrap_or(0) >= 1);

    let login = services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(db, "manager@example.test", PASSWORD)
        .await?;
    let pages = services.get::<PageService<Scope, Error>>("finance/ledger.pages")?;
    for (op, path, query) in [
        ("inventory", HashMap::new(), HashMap::new()),
        (
            "inventory",
            HashMap::new(),
            HashMap::from([("tab".into(), "batches".into())]),
        ),
        (
            "inventory",
            HashMap::new(),
            HashMap::from([("tab".into(), "mappings".into())]),
        ),
        (
            "inventory_batch",
            HashMap::from([("id".into(), feb28.id.to_string())]),
            HashMap::new(),
        ),
    ] {
        let mut state = pages
            .0
            .mount(PageRequest {
                db,
                scope: Some(&manager),
                operation: op,
                path: &path,
                query: &query,
                body: &[],
                framed: false,
            })
            .await?
            .expect("inventory page state");
        let body = state
            .update(LiveRequest {
                db,
                scope: &manager,
                credential: &login.token,
                input: LiveInput::Refresh,
            })
            .await?;
        assert!(!body.html.is_empty());
    }

    if serve {
        deliver_subscriber_event(
            db,
            subscriber,
            &sys_scope,
            16,
            "factory/inventory.cost_posted",
            cost_payload(
                203,
                "mov-mar-unmapped",
                "revaluation",
                "revaluation",
                "standard_cost",
                "WIP-FRAME-01",
                "12.500000000000",
                "MYR",
                "2026-03-07",
                "2026-03",
                "work_in_progress",
                "variance",
                Some("WC-ASSY"),
                None,
            ),
        )
        .await?;
        let _ = ledger
            .post_inventory_events(db, &manager, COMPANY, Some("2026-03"))
            .await?;
        let bind = std::env::var("BIND_ADDR").map_err(|_| bilibi_database::Error::Invalid)?;
        let listener = tokio::net::TcpListener::bind(&bind).await?;
        println!(
            "Serving inventory accounting UI proof at {origin}; PID {}",
            std::process::id()
        );
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
        return Ok(());
    }

    if !skip_bench {
        println!("== 9. 100,000-event single-day set-based benchmark (2026-04-15)");
        let t_seed = Instant::now();
        {
            let client = db.get_mut().await?;
            let tx = (**client).transaction().await?;
            tx.execute(
                "INSERT INTO finance_ledger_inventory_events (
                   tenant_id, company_id, base_event_id, event_key, event_name, event_version,
                   movement_id, cost_entry_id, transaction_id, transaction_entry_id,
                   movement_kind, transaction_kind, entry_kind, cost_source,
                   item_id, sku, lot_id, lot_code, lot_kind,
                   quantity, native_unit_code, unit_cost, amount, currency_code,
                   effective_date, period, account_role, counterpart_role, cost_center,
                   source_reference, analytical_dimensions, status
                 )
                 SELECT
                   1, $1, 100000 + g, format('bench:%s', g), 'factory/inventory.cost_posted', 1,
                   format('mov-bench-%s', g), 100000 + g, 200000 + g, 100000 + g,
                   CASE g % 3 WHEN 0 THEN 'receipt' WHEN 1 THEN 'production_consumption' ELSE 'delivery_issue' END,
                   'bench', 'original', 'fifo',
                   500 + (g % 20), format('SKU-%03s', g % 20), NULL, NULL, NULL,
                   1.0000, 'PCS', 10.0000,
                   CASE g % 3 WHEN 0 THEN 12.3456 WHEN 1 THEN -5.1234 ELSE -7.2222 END,
                   'MYR', DATE '2026-04-15', '2026-04',
                   CASE g % 3 WHEN 0 THEN 'raw_material' WHEN 1 THEN 'raw_material' ELSE 'finished_goods' END,
                   CASE g % 3 WHEN 0 THEN 'goods_received_not_invoiced' WHEN 1 THEN 'work_in_progress' ELSE 'cost_of_goods_sold' END,
                   CASE WHEN g % 2 = 0 THEN 'WC-ASSY' ELSE 'WC-PACK' END,
                   '{}'::jsonb, '{}'::jsonb, 'pending'
                 FROM generate_series(1, 100000) AS g",
                &[&COMPANY],
            )
            .await?;
            tx.commit().await?;
        }
        println!("Seeded 100,000 events in {:?}", t_seed.elapsed());
        let t_post = Instant::now();
        let bench_res = ledger
            .post_inventory_events(db, &manager, COMPANY, Some("2026-04"))
            .await?;
        let post_elapsed = t_post.elapsed();
        assert_eq!(bench_res.posted_events, 100_000);
        assert_eq!(bench_res.held_events, 0);
        assert_eq!(bench_res.posted_batches.len(), 1);
        assert_eq!(
            bench_res.posted_batches[0].total_debit,
            bench_res.posted_batches[0].total_credit
        );
        println!(
            "100,000-event day posted in {:.2} ms (batch id={}, entry={:?}, lines event_count={})",
            post_elapsed.as_secs_f64() * 1000.0,
            bench_res.posted_batches[0].id,
            bench_res.posted_batches[0].entry_number,
            bench_res.posted_batches[0].event_count,
        );
    }

    println!("Inventory accounting walkthrough proof passed.");
    Ok(())
}
