//! Disposable walkthrough proof for custom-job Work in Progress cost relief in
//! `finance/ledger`:
//! - Distinct `finance/ledger.wip_costs` subscriber for
//!   `factory/production_execution.wip_cost_posted` version 1
//! - Standalone custom job: raw-material draw into WIP + `order_ended` relief
//!   to COGS, unmapped hold guard, period-close refusal until mapped, and exact
//!   zero remaining WIP balance
//! - Deduplication by `(tenant_id, company_id, movement_id)` across identical
//!   and distinct event keys, company scoping, conflict refusal, and SQL
//!   immutability triggers
//! - Sales-linked custom job: proportional partial delivery, positive-delta
//!   sales return reversal, short-delivered `order_ended` close, and later
//!   upward and downward `cost_adjustment` revaluations
//! - Per-job and per-currency reconciliation against Factory's append-only
//!   relief history (`preview_wip_relief_reconciliation`, `reconcile_wip_reliefs`,
//!   and `finance.ledger.inventory.wip_relief.reconcile`), including entries
//!   beyond `base/events` retention, partial/conflicting history refusals,
//!   unreversed manual GL workaround detection, and idempotent post-reconcile
//!   event replay
//! - Combined `/finance/ledger/inventory` and batch drill-down UI rendering and
//!   `wip_relief_event` Auditor Pack evidence export
use bilibi_agent_api::page::PageContracts;
use bilibi_authz::SystemScope;
use bilibi_base::events::{Event, Subscriber, SUBSCRIBERS};
use bilibi_database::Error;
use bilibi_finance_ledger::{
    AccountType, FactoryWipReliefInput, InventoryAccountRole, InventoryCounterpartRole, Ledger,
    LedgerError, Money, NewAccount, NewEntry, NewInventoryMapping, NewLine, PostOptions, Reversal,
    WipReliefEventQuery, WipReliefReconciliationOptions, WIP_COST_POSTED_EVENT,
    WIP_COST_SUBSCRIBER,
};
use bilibi_finance_walkthrough_fixture::{
    commit_write_operation, install, preview_write_operation, sign_in, without_step_up, COMPANY,
    PASSWORD,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, str::FromStr};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reports_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;
const COMPANY_TWO: i64 = 2;

#[allow(clippy::too_many_arguments)]
fn inv_cost_payload(
    cost_entry_id: i64,
    movement_id: &str,
    movement_kind: &str,
    sku: &str,
    amount: &str,
    effective_date: &str,
    period: &str,
    account_role: &str,
    counterpart_role: &str,
) -> Value {
    json!({
        "movement_id": movement_id,
        "cost_entry_id": cost_entry_id,
        "company_id": COMPANY,
        "transaction_id": 10_000 + cost_entry_id,
        "transaction_entry_id": cost_entry_id,
        "movement_kind": movement_kind,
        "transaction_kind": movement_kind,
        "entry_kind": "original",
        "cost_source": "wacd",
        "item_id": 500 + (cost_entry_id % 10),
        "sku": sku,
        "lot_id": Value::Null,
        "lot_code": Value::Null,
        "lot_kind": Value::Null,
        "quantity": "10.000000000000",
        "native_unit_code": "KG",
        "unit_cost": "40.000000000000",
        "amount": amount,
        "currency_code": "MYR",
        "effective_date": effective_date,
        "period": period,
        "closing_id": Value::Null,
        "closing_run_number": Value::Null,
        "account_role": account_role,
        "counterpart_role": counterpart_role,
        "cost_center": Value::Null,
        "reverses_transaction_id": Value::Null,
        "reverses_movement_id": Value::Null,
        "reversal_reason": Value::Null,
        "source_reference": {"module": "factory/inventory", "cost_entry_id": cost_entry_id},
        "analytical_dimensions": {}
    })
}

#[allow(clippy::too_many_arguments)]
fn wip_relief_payload(
    company_id: i64,
    wip_relief_id: i64,
    order_id: i64,
    order_code: &str,
    reason: &str,
    amount: &str,
    relieved_amount: &str,
    currency_code: &str,
    effective_date: &str,
    period: &str,
    sales_order_id: Option<i64>,
    sales_order_line_number: Option<i32>,
    delivery_id: Option<i64>,
    return_id: Option<i64>,
) -> Value {
    let movement_id = format!("wip_relief:{wip_relief_id}");
    json!({
        "movement_id": movement_id,
        "wip_relief_id": wip_relief_id,
        "company_id": company_id,
        "order_id": order_id,
        "order_code": order_code,
        "sales_order_id": sales_order_id,
        "sales_order_number": sales_order_id.map(|id| format!("SO-{id}")),
        "sales_order_line_number": sales_order_line_number,
        "delivery_id": delivery_id,
        "return_id": return_id,
        "movement_kind": "wip_relief",
        "reason": reason,
        "amount": amount,
        "relieved_amount": relieved_amount,
        "currency_code": currency_code,
        "effective_date": effective_date,
        "period": period,
        "account_role": "work_in_progress",
        "counterpart_role": "cost_of_goods_sold",
        "cost_center": Value::Null,
        "source_reference": {
            "request_id": movement_id,
            "reason": reason,
            "posting_authority": "factory/production_execution",
            "order_or_batch_ref": order_code,
            "sales_order_id": sales_order_id,
            "sales_order_line_number": sales_order_line_number,
            "delivery_id": delivery_id,
            "return_id": return_id,
        },
        "analytical_dimensions": {
            "order_or_batch_ref": order_code,
            "sales_order_id": sales_order_id,
            "sales_order_line_number": sales_order_line_number,
        }
    })
}

async fn deliver_event(
    db: &mut bilibi_database::Db,
    subscriber: &'static Subscriber,
    sys_scope: &SystemScope,
    seq: i64,
    event_name: &str,
    subject: &str,
    key: &str,
    payload: Value,
) -> std::result::Result<usize, Error> {
    let client = db.get_mut().await.map_err(Error::from)?;
    let event = Event {
        id: seq,
        tenant: 1,
        name: event_name.to_owned(),
        version: 1,
        subject: subject.to_owned(),
        key: key.to_owned(),
        payload,
        recorded_at: "2026-02-15T10:00:00.000000Z".to_owned(),
        attempt: 1,
        cause: None,
    };
    let sql = (**client).transaction().await.map_err(Error::from)?;
    let changes = subscriber.handler.handle(&sql, sys_scope, &event).await?;
    let count = changes.len();
    sql.commit().await.map_err(Error::from)?;
    Ok(count)
}

async fn account_debit_minus_credit(
    ledger: &Ledger,
    db: &bilibi_database::Db,
    scope: &Scope,
    account_id: i64,
) -> Outcome<Decimal> {
    let tb = ledger
        .trial_balance(db, scope, COMPANY, date(2026, 12, 31), None)
        .await?;
    Ok(tb
        .rows
        .iter()
        .find(|r| r.account.id == account_id)
        .map_or(Decimal::ZERO, |r| {
            r.debit_balance.amount() - r.credit_balance.amount()
        }))
}

#[tokio::main]
async fn main() -> Outcome<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();

    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4389".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    without_step_up(&app.services)?;
    let services = &app.services;
    let installed = install(db, services).await?;

    let manager = sign_in(db, services, 1, 1).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;

    println!("== 1. Distinct subscribers & inventory role accounts");
    let catalog = services.catalog()?;
    let subs = catalog.entries::<Subscriber>(SUBSCRIBERS)?;
    let inv_sub = subs
        .iter()
        .find(|e| e.id == "finance/ledger.inventory_costs")
        .map(|e| e.get::<Subscriber>().expect("inventory subscriber"))
        .expect("finance/ledger.inventory_costs");
    let wip_sub = subs
        .iter()
        .find(|e| e.id == WIP_COST_SUBSCRIBER)
        .map(|e| e.get::<Subscriber>().expect("wip subscriber"))
        .expect("finance/ledger.wip_costs");
    assert_eq!(wip_sub.events.len(), 1);
    assert_eq!(wip_sub.events[0].event, WIP_COST_POSTED_EVENT);
    assert_eq!(wip_sub.events[0].versions, &[1]);

    let sys_scope = {
        let client = db.get().await?;
        SystemScope::rehydrate(&**client, 1, Some("domain-events")).await?
    };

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

    for (ar, cr, ia, ca) in [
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
    ] {
        ledger
            .set_inventory_mapping(
                db,
                &manager,
                COMPANY,
                &NewInventoryMapping {
                    account_role: ar,
                    counterpart_role: cr,
                    inventory_account_id: ia,
                    counterpart_account_id: ca,
                    reason: Some("Initial raw material and WIP draw setup".into()),
                },
            )
            .await?;
    }

    let years = ledger.list_fiscal_years(db, &manager, COMPANY).await?;
    let jan_period = years[0].periods[0].clone();
    let feb_period = years[0].periods[1].clone();
    ledger
        .close_period(db, &manager, COMPANY, jan_period.id, None)
        .await?;

    println!("== 2. Standalone custom job: draw 400 into WIP, unmapped hold guard, then relieve 400 to COGS");
    deliver_event(
        db,
        inv_sub,
        &sys_scope,
        1,
        "factory/inventory.cost_posted",
        &format!("material:{COMPANY}:501"),
        "cost_entry:1",
        inv_cost_payload(
            1,
            "mov-rcpt-1",
            "receipt",
            "RM-ALLOY-01",
            "1000.000000000000",
            "2026-02-05",
            "2026-02",
            "raw_material",
            "goods_received_not_invoiced",
        ),
    )
    .await?;
    deliver_event(
        db,
        inv_sub,
        &sys_scope,
        2,
        "factory/inventory.cost_posted",
        &format!("material:{COMPANY}:501"),
        "cost_entry:2",
        inv_cost_payload(
            2,
            "mov-draw-standalone",
            "production_consumption",
            "RM-ALLOY-01",
            "-400.000000000000",
            "2026-02-06",
            "2026-02",
            "raw_material",
            "work_in_progress",
        ),
    )
    .await?;
    let c1 = deliver_event(
        db,
        wip_sub,
        &sys_scope,
        3,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:101"),
        "wip_relief:1",
        wip_relief_payload(
            COMPANY,
            1,
            101,
            "JOB-STANDALONE-01",
            "order_ended",
            "-400.00",
            "400.00",
            "MYR",
            "2026-02-06",
            "2026-02",
            None,
            None,
            None,
            None,
        ),
    )
    .await?;
    assert_eq!(c1, 1);

    // Before mapping (work_in_progress, cost_of_goods_sold), physical events post while WIP relief holds.
    let first_post = ledger
        .post_inventory_events(db, &manager, COMPANY, Some("2026-02"))
        .await?;
    assert_eq!(first_post.posted_events, 2);
    assert_eq!(first_post.held_events, 1);
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_wip).await?,
        Decimal::from_str("400.00")?
    );
    let close_refused = ledger
        .close_period(db, &manager, COMPANY, feb_period.id, None)
        .await;
    assert!(matches!(
        close_refused,
        Err(LedgerError::UnpostedInventoryEvents { count: 1, .. })
    ));

    // Map (work_in_progress, cost_of_goods_sold) and post: WIP clears to 0.00 and COGS becomes 400.00!
    ledger
        .set_inventory_mapping(
            db,
            &manager,
            COMPANY,
            &NewInventoryMapping {
                account_role: InventoryAccountRole::WorkInProgress,
                counterpart_role: InventoryCounterpartRole::CostOfGoodsSold,
                inventory_account_id: acc_wip,
                counterpart_account_id: acc_cogs,
                reason: Some("Map custom-job WIP relief to COGS".into()),
            },
        )
        .await?;
    let second_post = ledger
        .post_inventory_events(db, &manager, COMPANY, Some("2026-02"))
        .await?;
    assert_eq!(second_post.posted_events, 1);
    assert_eq!(second_post.held_events, 0);
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_wip).await?,
        Decimal::ZERO
    );
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_cogs).await?,
        Decimal::from_str("400.00")?
    );

    println!("== 3. Deduplication by (tenant, company, movement_id), conflict refusal & SQL immutability");
    // Same event key redelivery -> idempotent 0 changes.
    let dup_same_key = deliver_event(
        db,
        wip_sub,
        &sys_scope,
        4,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:101"),
        "wip_relief:1",
        wip_relief_payload(
            COMPANY,
            1,
            101,
            "JOB-STANDALONE-01",
            "order_ended",
            "-400.00",
            "400.00",
            "MYR",
            "2026-02-06",
            "2026-02",
            None,
            None,
            None,
            None,
        ),
    )
    .await?;
    assert_eq!(dup_same_key, 0);

    // Distinct event key carrying the same (tenant, company, movement_id) -> deduplicated 0 changes.
    let dup_diff_key = deliver_event(
        db,
        wip_sub,
        &sys_scope,
        5,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:101"),
        "wip_relief:1:replay-alias",
        wip_relief_payload(
            COMPANY,
            1,
            101,
            "JOB-STANDALONE-01",
            "order_ended",
            "-400.000000000000",
            "400.000000000000",
            "MYR",
            "2026-02-06",
            "2026-02",
            None,
            None,
            None,
            None,
        ),
    )
    .await?;
    assert_eq!(dup_diff_key, 0);

    // Conflicting amount under same movement_id -> Error::Conflict.
    let conflict = deliver_event(
        db,
        wip_sub,
        &sys_scope,
        6,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:101"),
        "wip_relief:1:conflict",
        wip_relief_payload(
            COMPANY,
            1,
            101,
            "JOB-STANDALONE-01",
            "order_ended",
            "-450.00",
            "450.00",
            "MYR",
            "2026-02-06",
            "2026-02",
            None,
            None,
            None,
            None,
        ),
    )
    .await;
    assert!(matches!(conflict, Err(Error::Conflict)));

    // Different company in same tenant with its own movement wip_relief:1 and distinct event_key -> stages cleanly.
    let other_company_stage = deliver_event(
        db,
        wip_sub,
        &sys_scope,
        7,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY_TWO}:101"),
        &format!("company:{COMPANY_TWO}:wip_relief:1"),
        wip_relief_payload(
            COMPANY_TWO,
            1,
            101,
            "JOB-C2-01",
            "order_ended",
            "-90.00",
            "90.00",
            "MYR",
            "2026-02-06",
            "2026-02",
            None,
            None,
            None,
            None,
        ),
    )
    .await?;
    assert_eq!(other_company_stage, 1);

    // PostgreSQL freeze trigger refuses UPDATE and DELETE on posted WIP relief rows.
    {
        let staged = ledger
            .list_wip_relief_events(db, &viewer, COMPANY, &WipReliefEventQuery::default())
            .await?;
        assert_eq!(staged.len(), 1);
        let posted_id = staged[0].id;
        let client = db.get().await?;
        assert!(client
            .execute(
                "UPDATE finance_ledger_wip_relief_events SET amount = -1 WHERE id = $1",
                &[&posted_id],
            )
            .await
            .is_err());
        assert!(client
            .execute(
                "DELETE FROM finance_ledger_wip_relief_events WHERE id = $1",
                &[&posted_id],
            )
            .await
            .is_err());
    }

    println!("== 4. Sales-linked custom job: partial delivery, return, close & later revaluation");
    // Draw 250.00 of raw material into WIP for JOB-SALES-02 (order_id 202, sales_order 5001 line 1).
    deliver_event(
        db,
        inv_sub,
        &sys_scope,
        10,
        "factory/inventory.cost_posted",
        &format!("material:{COMPANY}:501"),
        "cost_entry:10",
        inv_cost_payload(
            10,
            "mov-draw-sales",
            "production_consumption",
            "RM-ALLOY-01",
            "-250.000000000000",
            "2026-02-10",
            "2026-02",
            "raw_material",
            "work_in_progress",
        ),
    )
    .await?;
    // Partial delivery (5 of 12 units -> 104.17 relieved).
    deliver_event(
        db,
        wip_sub,
        &sys_scope,
        11,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:202"),
        "wip_relief:2",
        wip_relief_payload(
            COMPANY,
            2,
            202,
            "JOB-SALES-02",
            "delivery",
            "-104.17",
            "104.17",
            "MYR",
            "2026-02-11",
            "2026-02",
            Some(5001),
            Some(1),
            Some(701),
            None,
        ),
    )
    .await?;
    ledger
        .post_inventory_events(db, &manager, COMPANY, Some("2026-02"))
        .await?;
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_wip).await?,
        Decimal::from_str("145.83")?
    );
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_cogs).await?,
        Decimal::from_str("504.17")?
    );

    // Sales return (2 of 5 units returned -> +41.67 restored to WIP, -41.67 relieved).
    deliver_event(
        db,
        wip_sub,
        &sys_scope,
        12,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:202"),
        "wip_relief:3",
        wip_relief_payload(
            COMPANY,
            3,
            202,
            "JOB-SALES-02",
            "return",
            "41.67",
            "-41.67",
            "MYR",
            "2026-02-12",
            "2026-02",
            Some(5001),
            Some(1),
            None,
            Some(801),
        ),
    )
    .await?;
    ledger
        .post_inventory_events(db, &manager, COMPANY, Some("2026-02"))
        .await?;
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_wip).await?,
        Decimal::from_str("187.50")?
    );
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_cogs).await?,
        Decimal::from_str("462.50")?
    );

    // Close custom order short of full delivery -> remaining 187.50 relieved on order_ended.
    deliver_event(
        db,
        wip_sub,
        &sys_scope,
        13,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:202"),
        "wip_relief:4",
        wip_relief_payload(
            COMPANY,
            4,
            202,
            "JOB-SALES-02",
            "order_ended",
            "-187.50",
            "187.50",
            "MYR",
            "2026-02-14",
            "2026-02",
            Some(5001),
            Some(1),
            None,
            None,
        ),
    )
    .await?;
    ledger
        .post_inventory_events(db, &manager, COMPANY, Some("2026-02"))
        .await?;
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_wip).await?,
        Decimal::ZERO
    );
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_cogs).await?,
        Decimal::from_str("650.00")?
    );

    // Later revaluation / cost adjustments: +25.00 upward draw cost revision, then -5.00 downward revision.
    deliver_event(
        db,
        inv_sub,
        &sys_scope,
        14,
        "factory/inventory.cost_posted",
        &format!("material:{COMPANY}:501"),
        "cost_entry:14",
        inv_cost_payload(
            14,
            "mov-reval-up",
            "cost_basis_adjustment",
            "RM-ALLOY-01",
            "-25.000000000000",
            "2026-02-18",
            "2026-02",
            "raw_material",
            "work_in_progress",
        ),
    )
    .await?;
    deliver_event(
        db,
        wip_sub,
        &sys_scope,
        15,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:202"),
        "wip_relief:5",
        wip_relief_payload(
            COMPANY,
            5,
            202,
            "JOB-SALES-02",
            "cost_adjustment",
            "-25.00",
            "25.00",
            "MYR",
            "2026-02-18",
            "2026-02",
            Some(5001),
            Some(1),
            None,
            None,
        ),
    )
    .await?;
    deliver_event(
        db,
        inv_sub,
        &sys_scope,
        16,
        "factory/inventory.cost_posted",
        &format!("material:{COMPANY}:501"),
        "cost_entry:16",
        inv_cost_payload(
            16,
            "mov-reval-down",
            "cost_basis_adjustment",
            "RM-ALLOY-01",
            "5.000000000000",
            "2026-02-19",
            "2026-02",
            "raw_material",
            "work_in_progress",
        ),
    )
    .await?;
    deliver_event(
        db,
        wip_sub,
        &sys_scope,
        17,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:202"),
        "wip_relief:6",
        wip_relief_payload(
            COMPANY,
            6,
            202,
            "JOB-SALES-02",
            "cost_adjustment",
            "5.00",
            "-5.00",
            "MYR",
            "2026-02-19",
            "2026-02",
            Some(5001),
            Some(1),
            None,
            None,
        ),
    )
    .await?;
    ledger
        .post_inventory_events(db, &manager, COMPANY, Some("2026-02"))
        .await?;
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_wip).await?,
        Decimal::ZERO
    );
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_cogs).await?,
        Decimal::from_str("670.00")?
    );

    println!("== 5. Beyond-retention job & currency reconciliation (partial refusal, manual GL guard, gap post, replay)");
    // JOB-LEGACY-03 (order_id 303): 300.00 drawn into WIP; wip_relief:10 (120.00) arrived & posted,
    // while wip_relief:11 (180.00) was pruned beyond event retention before finance/ledger.wip_costs existed.
    deliver_event(
        db,
        inv_sub,
        &sys_scope,
        20,
        "factory/inventory.cost_posted",
        &format!("material:{COMPANY}:501"),
        "cost_entry:20",
        inv_cost_payload(
            20,
            "mov-draw-legacy",
            "production_consumption",
            "RM-ALLOY-01",
            "-300.000000000000",
            "2026-03-02",
            "2026-03",
            "raw_material",
            "work_in_progress",
        ),
    )
    .await?;
    deliver_event(
        db,
        wip_sub,
        &sys_scope,
        21,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:303"),
        "wip_relief:10",
        wip_relief_payload(
            COMPANY,
            10,
            303,
            "JOB-LEGACY-03",
            "delivery",
            "-120.00",
            "120.00",
            "MYR",
            "2026-03-03",
            "2026-03",
            Some(6001),
            Some(1),
            Some(901),
            None,
        ),
    )
    .await?;
    ledger
        .post_inventory_events(db, &manager, COMPANY, Some("2026-03"))
        .await?;
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_wip).await?,
        Decimal::from_str("180.00")?
    );

    let entry_10 = FactoryWipReliefInput {
        wip_relief_id: 10,
        movement_id: None,
        order_id: 303,
        order_code: "JOB-LEGACY-03".into(),
        sales_order_id: Some(6001),
        sales_order_number: None,
        sales_order_line_number: Some(1),
        delivery_id: None,
        return_id: None,
        reason: "delivery".into(),
        currency_code: "MYR".into(),
        relieved_amount: "120.00".into(),
        amount: None,
        effective_date: "2026-03-03".into(),
        period: "2026-03".into(),
        cost_center: None,
    };
    let entry_11 = FactoryWipReliefInput {
        wip_relief_id: 11,
        movement_id: Some("wip_relief:11".into()),
        order_id: 303,
        order_code: "JOB-LEGACY-03".into(),
        sales_order_id: Some(6001),
        sales_order_number: Some("SO-6001".into()),
        sales_order_line_number: Some(1),
        delivery_id: None,
        return_id: None,
        reason: "order_ended".into(),
        currency_code: "MYR".into(),
        relieved_amount: "180.00".into(),
        amount: Some("-180.00".into()),
        effective_date: "2026-03-04".into(),
        period: "2026-03".into(),
        cost_center: None,
    };

    // Refusal 1: partial history omitting existing wip_relief:10 for (303, MYR).
    let partial_err = ledger
        .preview_wip_relief_reconciliation(
            db,
            &viewer,
            COMPANY,
            std::slice::from_ref(&entry_11),
            WipReliefReconciliationOptions::default(),
        )
        .await;
    assert!(matches!(partial_err, Err(LedgerError::Invalid(_))));

    // Refusal 2: conflicting relieved_amount for existing wip_relief:10.
    let mut bad_10 = entry_10.clone();
    bad_10.relieved_amount = "125.00".into();
    let conflict_err = ledger
        .preview_wip_relief_reconciliation(
            db,
            &viewer,
            COMPANY,
            &[bad_10, entry_11.clone()],
            WipReliefReconciliationOptions::default(),
        )
        .await;
    assert!(matches!(conflict_err, Err(LedgerError::Invalid(_))));

    // Refusal 3: unreversed manual workaround GL entry touching mapped WIP/COGS accounts for JOB-LEGACY-03.
    let manual_amount = Money::parse("180.00", installed.book.minor_units)?;
    let manual_entry = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 4),
                description: "Manual WIP relief workaround for JOB-LEGACY-03".into(),
                reference: Some("JOB-LEGACY-03".into()),
                lines: vec![
                    NewLine::debit(acc_cogs, manual_amount),
                    NewLine::credit(acc_wip, manual_amount),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let manual_overlap_err = ledger
        .reconcile_wip_reliefs(
            db,
            &manager,
            COMPANY,
            &[entry_10.clone(), entry_11.clone()],
            WipReliefReconciliationOptions::default(),
        )
        .await;
    assert!(matches!(manual_overlap_err, Err(LedgerError::Invalid(_))));

    // Reverse the manual workaround entry; reconciliation now passes cleanly!
    ledger
        .reverse_entry(
            db,
            &manager,
            COMPANY,
            manual_entry.id,
            &Reversal {
                entry_date: date(2026, 3, 4),
                description: "Reverse manual workaround before WIP relief reconciliation".into(),
                reference: Some("REV-JOB-LEGACY-03".into()),
            },
        )
        .await?;

    // Include a USD entry on the same order to prove per-(order, currency) grouping & currency_mismatch hold.
    let entry_12_usd = FactoryWipReliefInput {
        wip_relief_id: 12,
        movement_id: None,
        order_id: 303,
        order_code: "JOB-LEGACY-03".into(),
        sales_order_id: None,
        sales_order_number: None,
        sales_order_line_number: None,
        delivery_id: None,
        return_id: None,
        reason: "order_ended".into(),
        currency_code: "USD".into(),
        relieved_amount: "90.00".into(),
        amount: None,
        effective_date: "2026-03-04".into(),
        period: "2026-03".into(),
        cost_center: None,
    };

    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let login = services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(db, "manager@example.test", PASSWORD)
        .await?;
    let reconcile_input = json!({
        "company_id": COMPANY,
        "post_ready": true,
        "entries": [entry_10, entry_11, entry_12_usd],
    });
    let plan = preview_write_operation(
        db,
        services,
        &manager,
        "finance.ledger.inventory.wip_relief.reconcile",
        &reconcile_input,
    )
    .await?;
    assert_eq!(plan["valid"], true, "reconcile preview failed: {plan}");
    let committed = commit_write_operation(
        db,
        services,
        &manager,
        "finance.ledger.inventory.wip_relief.reconcile",
        &reconcile_input,
    )
    .await?;
    let rec_res = &committed["result"]["record"];
    assert_eq!(
        rec_res["staged_event_ids"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(rec_res["post_result"]["posted_events"].as_i64(), Some(1));
    assert_eq!(rec_res["post_result"]["held_events"].as_i64(), Some(1));

    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_wip).await?,
        Decimal::ZERO
    );
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_cogs).await?,
        Decimal::from_str("970.00")?
    );

    // Late event replay of wip_relief:11 after reconciliation -> idempotent no-op!
    let replay_after_reconcile = deliver_event(
        db,
        wip_sub,
        &sys_scope,
        22,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:303"),
        "wip_relief:11",
        wip_relief_payload(
            COMPANY,
            11,
            303,
            "JOB-LEGACY-03",
            "order_ended",
            "-180.00",
            "180.00",
            "MYR",
            "2026-03-04",
            "2026-03",
            Some(6001),
            Some(1),
            None,
            None,
        ),
    )
    .await?;
    assert_eq!(replay_after_reconcile, 0);

    // February 2026 has 0 held events -> period close succeeds cleanly!
    ledger
        .close_period(db, &manager, COMPANY, feb_period.id, None)
        .await?;

    println!("== 6. Agent reads, Auditor Pack evidence dataset & live UI rendering");
    let wip_list = contracts
        .read(
            db,
            &viewer,
            "finance.ledger.inventory.wip_relief.list",
            &json!({"company_id": COMPANY, "order_id": 202}),
        )
        .await?;
    assert_eq!(
        wip_list["result"]["records"].as_array().map(Vec::len),
        Some(5)
    );

    let combined_list = contracts
        .read(
            db,
            &viewer,
            "finance.ledger.inventory.event.list",
            &json!({"company_id": COMPANY, "search": "JOB-SALES-02"}),
        )
        .await?;
    assert_eq!(
        combined_list["result"]["records"].as_array().map(Vec::len),
        Some(5)
    );

    assert!(Ledger::evidence_datasets().contains(&"wip_relief_event"));
    let ev_page = ledger
        .evidence_page(db, &viewer, COMPANY, "wip_relief_event", None, None)
        .await?;
    assert_eq!(ev_page.rows.len(), 9);
    assert!(ev_page.fields.contains(&"relieved_amount"));

    let batches = ledger
        .list_inventory_batches(db, &viewer, COMPANY, Some("2026-02"), None, None)
        .await?;
    assert!(!batches.is_empty());
    let batch_id = batches[0].id;

    let pages = services.get::<PageService<Scope, Error>>("finance/ledger.pages")?;
    for (op, path, query) in [
        ("inventory", HashMap::new(), HashMap::new()),
        (
            "inventory_batch",
            HashMap::from([("id".into(), batch_id.to_string())]),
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

    println!("Custom-job WIP cost relief walkthrough proof passed.");
    Ok(())
}
