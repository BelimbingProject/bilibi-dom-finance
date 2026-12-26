//! Disposable walkthrough proof for custom-job Work in Progress cost relief in
//! `finance/ledger`:
//! - Distinct `finance/ledger.wip_costs` subscriber for
//!   `factory/production_execution.wip_cost_posted` version 1
//! - Standalone custom job: raw-material draw into WIP + `order_ended` relief
//!   to COGS, unmapped hold guard, period-close refusal until mapped, and exact
//!   zero remaining WIP balance
//! - Deduplication by `(tenant_id, company_id, movement_id)` across identical
//!   and distinct event keys, company scoping, conflict refusal (including
//!   source-link discrepancies), `effective_date` vs `period` mismatch refusal,
//!   sub-minor-unit posting at book precision, and SQL immutability
//!   triggers
//! - Sales-linked custom job: proportional partial delivery, positive-delta
//!   sales return reversal, short-delivered `order_ended` close, and later
//!   upward and downward `cost_adjustment` revaluations
//! - Normal `base/events` replay (`Events::replay` + `Executor` delivery) of
//!   retained pre-mount `wip_cost_posted` events, posting once and refusing to
//!   duplicate on a second replay
//! - Tagged `StagedCostEvent` read contract shape (without synthetic inventory
//!   fields), exact `wip_relief_event` Auditor Pack evidence rows, and live
//!   `/finance/ledger/inventory` and batch drill-down HTML assertions
use bilibi_agent_api::page::PageContracts;
use bilibi_authz::SystemScope;
use bilibi_base::events::{
    Event, Events, ReplayFrom, Subscriber, SERVICE as EVENTS_SERVICE, SUBSCRIBERS,
};
use bilibi_database::Error;
use bilibi_finance_ledger::{
    AccountType, InventoryAccountRole, InventoryCounterpartRole, Ledger, LedgerError, NewAccount,
    NewInventoryMapping, YearClose, WIP_COST_POSTED_EVENT, WIP_COST_SUBSCRIBER,
};
use bilibi_finance_walkthrough_fixture::{
    commit_write_operation, install, preview_write_operation, sign_in, without_step_up, COMPANY,
    PASSWORD,
};
use bilibi_queue::Executor;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, str::FromStr, time::Duration};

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
    let admin = sign_in(db, services, 1, 4).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let events = services.get::<Events>(EVENTS_SERVICE)?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;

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

    println!("== 3. Deduplication, source-link conflict checks, date/period & precision guards, and SQL immutability");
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

    // Distinct event key carrying identical (tenant, company, movement_id) and source links -> 0 changes.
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
    let conflict_amount = deliver_event(
        db,
        wip_sub,
        &sys_scope,
        6,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:101"),
        "wip_relief:1:conflict-amount",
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
    assert!(matches!(conflict_amount, Err(Error::Conflict)));

    // Conflicting source-link metadata (sales_order_id / delivery_id) with identical amount -> Error::Conflict.
    let conflict_links = deliver_event(
        db,
        wip_sub,
        &sys_scope,
        7,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:101"),
        "wip_relief:1:conflict-links",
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
            Some(9999),
            Some(1),
            Some(777),
            None,
        ),
    )
    .await;
    assert!(matches!(conflict_links, Err(Error::Conflict)));

    // effective_date year-month disagreeing with period -> Error::Invalid.
    let date_period_mismatch = deliver_event(
        db,
        wip_sub,
        &sys_scope,
        8,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:101"),
        "wip_relief:98:bad-period",
        wip_relief_payload(
            COMPANY,
            98,
            101,
            "JOB-STANDALONE-01",
            "order_ended",
            "-15.00",
            "15.00",
            "MYR",
            "2026-01-31",
            "2026-02",
            None,
            None,
            None,
            None,
        ),
    )
    .await;
    assert!(matches!(date_period_mismatch, Err(Error::Invalid)));

    // Different company in same tenant with its own movement wip_relief:1 and distinct event_key -> stages cleanly.
    let other_company_stage = deliver_event(
        db,
        wip_sub,
        &sys_scope,
        10,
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
        let staged = contracts
            .read(
                db,
                &viewer,
                "finance.ledger.inventory.cost_event.list",
                &json!({"company_id": COMPANY, "order_id": 101, "status": "posted"}),
            )
            .await?;
        let rows = staged["result"]["records"]
            .as_array()
            .expect("cost records");
        assert_eq!(rows.len(), 1);
        let posted_id = rows[0]["id"].as_i64().expect("posted relief ID");
        let client = db.get().await?;
        assert!(client
            .execute(
                "UPDATE finance_ledger_wip_relief_events SET amount = -1, relieved_amount = 1 WHERE id = $1",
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
        let unchanged = client
            .query_one(
                "SELECT amount::text, relieved_amount::text
                 FROM finance_ledger_wip_relief_events WHERE id = $1",
                &[&posted_id],
            )
            .await?;
        assert_eq!(unchanged.get::<_, String>(0), "-400.000000000000");
        assert_eq!(unchanged.get::<_, String>(1), "400.000000000000");
    }

    println!("== 4. Sales-linked custom job: partial delivery, return, close & later revaluation");
    // Draw 250.00 of raw material into WIP for JOB-SALES-02 (order_id 202, sales_order 5001 line 1).
    deliver_event(
        db,
        inv_sub,
        &sys_scope,
        11,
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
        12,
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
        13,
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
        14,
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
        15,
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
        16,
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
        17,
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
        18,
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

    // February 2026 has 0 held events -> period close succeeds cleanly!
    ledger
        .close_period(db, &manager, COMPANY, feb_period.id, None)
        .await?;

    println!("== 5. Normal base/events replay of retained pre-mount wip_cost_posted events");
    // Draw 300.00 of raw material into WIP in April 2026 for JOB-RETAINED-03 (order_id 303).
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
            "mov-draw-retained",
            "production_consumption",
            "RM-ALLOY-01",
            "-300.000000000000",
            "2026-04-02",
            "2026-04",
            "raw_material",
            "work_in_progress",
        ),
    )
    .await?;
    ledger
        .post_inventory_events(db, &manager, COMPANY, Some("2026-04"))
        .await?;
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_wip).await?,
        Decimal::from_str("300.00")?
    );

    // Simulate a retained domain event recorded in base_events before finance/ledger.wip_costs
    // was mounted (present in base_events with no delivery row for finance/ledger.wip_costs).
    let retained_payload = wip_relief_payload(
        COMPANY,
        10,
        303,
        "JOB-RETAINED-03",
        "delivery",
        "-300.00",
        "300.00",
        "MYR",
        "2026-04-03",
        "2026-04",
        Some(6001),
        Some(1),
        Some(901),
        None,
    );
    let late_payload = wip_relief_payload(
        COMPANY,
        11,
        303,
        "JOB-RETAINED-03",
        "cost_adjustment",
        "-1.00",
        "1.00",
        "MYR",
        "2026-02-28",
        "2026-02",
        None,
        None,
        None,
        None,
    );
    let [retained_event_id, late_event_id] = {
        let client = db.get().await?;
        let subject = format!("production_order:{COMPANY}:303");
        let mut ids = [0_i64; 2];
        for (index, (key, payload)) in [
            ("wip_relief:10", retained_payload),
            ("wip_relief:11", late_payload),
        ]
        .into_iter()
        .enumerate()
        {
            ids[index] = client
                .query_one(
                    "INSERT INTO base_events (
                       tenant_id, publisher, name, version, subject, event_key, payload, trace_id
                     ) VALUES (
                       1, 'factory/production_execution', $1, 1, $2, $3, $4, 'retained-pre-mount'
                     ) RETURNING id",
                    &[&WIP_COST_POSTED_EVENT, &subject, &key, &payload],
                )
                .await?
                .get(0);
        }
        ids
    };
    db.release();

    // Events::subscriber_states detects the gap for finance/ledger.wip_costs.
    {
        let client = db.get_mut().await?;
        let states = events.subscriber_states(&mut *client, &admin).await?;
        let wip_state = states
            .iter()
            .find(|s| s.subscriber == WIP_COST_SUBSCRIBER)
            .expect("wip_costs state");
        assert!(wip_state.mounted);
        assert_eq!(wip_state.missed, 2);
        assert_eq!(wip_state.first_missed, Some(retained_event_id));
    }
    db.release();

    // Replay retained events once through Events::replay and run Queue Executor to deliver.
    let first_replay = events
        .replay(
            db,
            &admin,
            WIP_COST_SUBSCRIBER,
            ReplayFrom::Event(retained_event_id),
            100,
        )
        .await?;
    assert_eq!(first_replay.created, 2);
    assert_eq!(first_replay.pending, 2);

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
            let staged = contracts
                .read(
                    db,
                    &viewer,
                    "finance.ledger.inventory.cost_event.list",
                    &json!({"company_id": COMPANY, "order_id": 303, "source_kind": "wip_relief"}),
                )
                .await?;
            let rows = staged["result"]["records"]
                .as_array()
                .expect("cost records");
            if rows.len() == 2 {
                let retained = rows
                    .iter()
                    .find(|r| r["base_event_id"] == retained_event_id)
                    .expect("retained April relief");
                assert_eq!(retained["order_code"], "JOB-RETAINED-03");
                assert_eq!(retained["delivery_id"], 901);
                assert_eq!(retained["status"], "pending");
                let late = rows
                    .iter()
                    .find(|r| r["base_event_id"] == late_event_id)
                    .expect("retained February relief");
                assert_eq!(late["period"], "2026-02");
                assert_eq!(late["status"], "pending");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await??;
    let _ = stop.send(true);
    let _ = worker.await;

    // Post April 2026 via the reviewed finance.ledger.inventory.post contract -> WIP = 0.00, COGS = 970.00.
    let post_input = json!({"company_id": COMPANY, "period": "2026-04"});
    let post_plan = preview_write_operation(
        db,
        services,
        &manager,
        "finance.ledger.inventory.post",
        &post_input,
    )
    .await?;
    assert_eq!(post_plan["valid"], true, "post preview failed: {post_plan}");
    let post_committed = commit_write_operation(
        db,
        services,
        &manager,
        "finance.ledger.inventory.post",
        &post_input,
    )
    .await?;
    assert_eq!(
        post_committed["result"]["record"]["posted_events"].as_i64(),
        Some(1)
    );
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_wip).await?,
        Decimal::ZERO
    );
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_cogs).await?,
        Decimal::from_str("970.00")?
    );

    // A second replay of the retained window creates 0 deliveries and leaves balances untouched.
    let second_replay = events
        .replay(
            db,
            &admin,
            WIP_COST_SUBSCRIBER,
            ReplayFrom::Event(retained_event_id),
            100,
        )
        .await?;
    assert_eq!(second_replay.created, 0);
    assert_eq!(second_replay.pending, 0);
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_wip).await?,
        Decimal::ZERO
    );
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_cogs).await?,
        Decimal::from_str("970.00")?
    );

    let close_input = json!({"company_id": COMPANY, "fiscal_year_id": years[0].id});
    let close_plan = preview_write_operation(
        db,
        services,
        &manager,
        "finance.ledger.fiscal_year.close",
        &close_input,
    )
    .await?;
    assert_eq!(close_plan["valid"], false);
    assert!(close_plan["results"][0]["error"]
        .to_string()
        .contains("February 2026 still has 1 unposted inventory event"));
    assert!(matches!(
        ledger
            .close_fiscal_year(db, &manager, COMPANY, years[0].id, &YearClose::default())
            .await,
        Err(LedgerError::UnpostedInventoryEvents { period, count: 1, .. }) if period == "2026-02"
    ));

    let sub_minor_staged = deliver_event(
        db,
        wip_sub,
        &sys_scope,
        9,
        WIP_COST_POSTED_EVENT,
        &format!("production_order:{COMPANY}:199"),
        "wip_relief:99",
        wip_relief_payload(
            COMPANY,
            99,
            199,
            "JOB-SUBMINOR-99",
            "cost_adjustment",
            "-10.005",
            "10.005",
            "MYR",
            "2026-03-10",
            "2026-03",
            None,
            None,
            None,
            None,
        ),
    )
    .await?;
    assert_eq!(sub_minor_staged, 1);
    let mar_post = ledger
        .post_inventory_events(db, &manager, COMPANY, Some("2026-03"))
        .await?;
    assert_eq!(mar_post.posted_events, 1);
    assert_eq!(mar_post.held_events, 0);
    assert_eq!(mar_post.posted_batches.len(), 1);
    let rounded = Decimal::from_str("10.01")?;
    assert_eq!(mar_post.posted_batches[0].total_credit.amount(), rounded);
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_wip).await?,
        -rounded
    );
    assert_eq!(
        account_debit_minus_credit(&ledger, db, &viewer, acc_cogs).await?,
        Decimal::from_str("980.01")?
    );

    println!("== 6. Agent reads, exact Auditor Pack evidence oracle & live UI HTML assertions");
    let login = services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(db, "manager@example.test", PASSWORD)
        .await?;

    let wip_list = contracts
        .read(
            db,
            &viewer,
            "finance.ledger.inventory.cost_event.list",
            &json!({"company_id": COMPANY, "order_id": 202}),
        )
        .await?;
    let wip_records = wip_list["result"]["records"]
        .as_array()
        .expect("cost_event.list records");
    assert_eq!(wip_records.len(), 5);
    assert!(wip_records
        .iter()
        .all(|r| r["order_code"] == "JOB-SALES-02" && r["status"] == "posted"));

    let physical_list = contracts
        .read(
            db,
            &viewer,
            "finance.ledger.inventory.event.list",
            &json!({"company_id": COMPANY, "status": "posted"}),
        )
        .await?;
    let physical_records = physical_list["result"]["records"]
        .as_array()
        .expect("event.list records");
    assert!(physical_records.iter().any(|r| r["cost_entry_id"] == 1));
    assert!(physical_records.iter().all(|r| {
        r["sku"].is_string()
            && r["quantity"].is_string()
            && r["cost_entry_id"].is_i64()
            && r.get("source_kind").is_none()
    }));

    let combined_list = contracts
        .read(
            db,
            &viewer,
            "finance.ledger.inventory.cost_event.list",
            &json!({"company_id": COMPANY, "search": "JOB-SALES-02"}),
        )
        .await?;
    let combined_records = combined_list["result"]["records"]
        .as_array()
        .expect("cost_event.list records");
    assert_eq!(combined_records.len(), 5);
    for rec in combined_records {
        assert_eq!(rec["source_kind"], "wip_relief");
        assert_eq!(rec["order_code"], "JOB-SALES-02");
        assert!(
            rec.get("sku").is_none()
                && rec.get("quantity").is_none()
                && rec.get("cost_entry_id").is_none(),
            "WIP relief record must not fabricate inventory fields: {rec}"
        );
    }

    assert!(Ledger::evidence_datasets().contains(&"wip_relief_event"));
    let ev_page = ledger
        .evidence_page(db, &viewer, COMPANY, "wip_relief_event", None, None)
        .await?;
    // COMPANY has 9 rows: wip_relief:1..6 (Feb), wip_relief:99 (Mar), wip_relief:10 (Apr), and late February relief.
    assert_eq!(ev_page.rows.len(), 9);
    assert!(ev_page.fields.contains(&"relieved_amount"));
    let ev_1 = ev_page
        .rows
        .iter()
        .find(|r| r["movement_id"] == "wip_relief:1")
        .expect("wip_relief:1 evidence row");
    assert_eq!(ev_1["order_code"], "JOB-STANDALONE-01");
    assert_eq!(ev_1["reason"], "order_ended");
    assert_eq!(ev_1["amount"], "-400.000000000000");
    assert_eq!(ev_1["relieved_amount"], "400.000000000000");
    assert_eq!(ev_1["status"], "posted");
    assert!(ev_1["batch_id"].as_i64().is_some());
    assert!(ev_1["inventory_batch_line_id"].as_i64().is_some());
    assert!(ev_1["counterpart_batch_line_id"].as_i64().is_some());

    let ev_3 = ev_page
        .rows
        .iter()
        .find(|r| r["movement_id"] == "wip_relief:3")
        .expect("wip_relief:3 evidence row");
    assert_eq!(ev_3["order_code"], "JOB-SALES-02");
    assert_eq!(ev_3["reason"], "return");
    assert_eq!(ev_3["return_id"], 801);
    assert_eq!(ev_3["amount"], "41.670000000000");
    assert_eq!(ev_3["relieved_amount"], "-41.670000000000");
    assert_eq!(ev_3["status"], "posted");
    let return_batch_id = ev_3["batch_id"].as_i64().expect("wip_relief:3 batch_id");
    let return_inv_line_id = ev_3["inventory_batch_line_id"]
        .as_i64()
        .expect("wip_relief:3 inventory_batch_line_id");

    let pages = services.get::<PageService<Scope, Error>>("finance/ledger.pages")?;

    // Render /finance/ledger/inventory (Events tab) and assert exact WIP relief rows & precision hold banner.
    let events_html = {
        let mut state = pages
            .0
            .mount(PageRequest {
                db,
                scope: Some(&manager),
                operation: "inventory",
                path: &HashMap::new(),
                query: &HashMap::new(),
                body: &[],
                framed: false,
            })
            .await?
            .expect("inventory page state");
        state
            .update(LiveRequest {
                db,
                scope: &manager,
                credential: &login.token,
                input: LiveInput::Refresh,
            })
            .await?
            .html
    };
    for needle in [
        "Order JOB-STANDALONE-01",
        "Order JOB-SALES-02",
        "Order JOB-RETAINED-03",
        "Order JOB-SUBMINOR-99",
        "wip_relief · order_ended",
        "wip_relief · return · SO-5001",
        "-400.00 MYR",
        "41.67 MYR",
    ] {
        assert!(
            events_html.contains(needle),
            "inventory Events tab HTML missing expected text {needle:?}"
        );
    }

    // Render /finance/ledger/inventory/batches/{return_batch_id}?line={return_inv_line_id}
    // and assert exact drill-down source row for wip_relief:3.
    let batch_html = {
        let mut state = pages
            .0
            .mount(PageRequest {
                db,
                scope: Some(&manager),
                operation: "inventory_batch",
                path: &HashMap::from([("id".into(), return_batch_id.to_string())]),
                query: &HashMap::from([("line".into(), return_inv_line_id.to_string())]),
                body: &[],
                framed: false,
            })
            .await?
            .expect("inventory_batch page state");
        state
            .update(LiveRequest {
                db,
                scope: &manager,
                credential: &login.token,
                input: LiveInput::Refresh,
            })
            .await?
            .html
    };
    for needle in [
        "wip_relief:3 (wip_relief · return)",
        "Order JOB-SALES-02",
        "41.67 MYR",
    ] {
        assert!(
            batch_html.contains(needle),
            "inventory batch detail HTML missing expected text {needle:?}"
        );
    }

    ledger
        .lock_period(db, &manager, COMPANY, jan_period.id, None)
        .await?;
    assert_eq!(
        deliver_event(
            db,
            wip_sub,
            &sys_scope,
            20,
            WIP_COST_POSTED_EVENT,
            &format!("production_order:{COMPANY}:404"),
            "wip_relief:12",
            wip_relief_payload(
                COMPANY,
                12,
                404,
                "JOB-LOCKED-04",
                "cost_adjustment",
                "-25.00",
                "25.00",
                "MYR",
                "2026-01-20",
                "2026-01",
                None,
                None,
                None,
                None,
            ),
        )
        .await?,
        1
    );
    let march_input = json!({"company_id": COMPANY, "period": "2026-03"});
    let march_review = preview_write_operation(
        db,
        services,
        &manager,
        "finance.ledger.inventory.post",
        &march_input,
    )
    .await?;
    assert_eq!(march_review["valid"], true, "{march_review}");
    let redirected = ledger
        .post_inventory_events(db, &manager, COMPANY, Some("2026-03"))
        .await?;
    assert_eq!(redirected.posted_events, 1);
    assert_eq!(redirected.held_events, 0);
    assert_eq!(redirected.posted_batches.len(), 1);
    let batch = &redirected.posted_batches[0];
    assert_eq!(batch.period, "2026-03");
    assert_eq!(batch.entry_date, date(2026, 3, 1));
    assert_eq!(batch.total_credit.amount(), Decimal::from(25));
    let entry = ledger
        .get_entry(db, &viewer, COMPANY, batch.entry_id.expect("posted entry"))
        .await?;
    assert_eq!(entry.entry_date, date(2026, 3, 1));

    let source = ledger
        .evidence_page(db, &viewer, COMPANY, "wip_relief_event", None, None)
        .await?;
    let movement = source
        .rows
        .iter()
        .find(|row| row["movement_id"] == "wip_relief:12")
        .expect("locked-month relief evidence");
    assert_eq!(movement["effective_date"], "2026-01-20");
    assert_eq!(movement["period"], "2026-01");
    assert_eq!(movement["status"], "posted");
    assert_eq!(movement["batch_id"], batch.id);

    println!("Custom-job WIP cost relief walkthrough proof passed.");
    Ok(())
}
