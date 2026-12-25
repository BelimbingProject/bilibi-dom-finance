//! A stock purchase reaches the ledger once: Factory's receipt credits goods
//! received not invoiced (GRNI), and the supplier's bill for those goods
//! debits the same account, so the cost reaches profit only when the goods are
//! sold. Disposable proof on a fresh database:
//! - a bill coded to a purchases account, as one had to be before a bill line
//!   could use GRNI, expenses 1,000.00 of goods twice, and one journal
//!   (Dr GRNI, Cr purchases) corrects it while the bill's fiscal year is open
//!   (`payables/README.md` covers a closed year);
//! - a bill line on the GRNI account is accepted and clears the receipt;
//! - a liability that is not mapped as GRNI is still refused on a bill line.
//!
//! `-- --serve` (with `APP_ORIGIN` and `BIND_ADDR`) then serves the app for
//! browser proof of the Bills form and the journals.
use bilibi_authz::{grants::Grants, SystemScope};
use bilibi_base::events::{Event, Subscriber, SUBSCRIBERS};
use bilibi_finance_ledger::{
    AccountType, DimensionRequirement, InventoryAccountRole, InventoryCounterpartRole, Ledger,
    Money, NewAccount, NewDimension, NewDimensionRule, NewDimensionValue, NewEntry,
    NewInventoryMapping, NewLine, PostOptions,
};
use bilibi_finance_payables::{
    DocumentLineInput, NewDocument, Payables, PayablesError, Settings, SettingsInput,
};
use bilibi_finance_walkthrough_fixture::{
    install, payables::approve_then_post, sign_in, without_step_up, COMPANY,
};
use bilibi_tenancy::Scope;
use jiff::civil::{date, Date};
use serde_json::{json, Value};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

/// One Factory `cost_posted` receipt or issue of raw material, as Factory
/// publishes it (`factory/inventory` v1).
fn movement(id: i64, kind: &str, amount: &str, day: &str, counterpart: &str) -> Value {
    json!({
        "movement_id": format!("mov-stock-{id}"),
        "cost_entry_id": id,
        "company_id": COMPANY,
        "transaction_id": 20_000 + id,
        "transaction_entry_id": id,
        "movement_kind": kind,
        "transaction_kind": kind,
        "entry_kind": "original",
        "cost_source": if kind == "receipt" { "po_receipt" } else { "fifo" },
        "item_id": 700,
        "sku": "RM-RESIN-01",
        "lot_id": null,
        "lot_code": null,
        "lot_kind": null,
        "quantity": "100.000000000000",
        "native_unit_code": "KG",
        "unit_cost": "10.000000000000",
        "amount": amount,
        "currency_code": "MYR",
        "effective_date": day,
        "period": &day[..7],
        "closing_id": null,
        "closing_run_number": null,
        "account_role": "raw_material",
        "counterpart_role": counterpart,
        "cost_center": "WC-STORE",
        "reverses_transaction_id": null,
        "reverses_movement_id": null,
        "reversal_reason": null,
        "source_reference": {"module": "factory/inventory", "cost_entry_id": id},
        "analytical_dimensions": {"cost_center": "WC-STORE"}
    })
}

/// Hands one Factory event to Finance's inventory subscriber, as Events would.
async fn deliver(
    db: &mut bilibi_database::Db,
    subscriber: &Subscriber,
    system: &SystemScope,
    payload: Value,
) -> Outcome<()> {
    let id = payload["cost_entry_id"].as_i64().unwrap_or_default();
    let event = Event {
        id,
        tenant: 1,
        name: "factory/inventory.cost_posted".into(),
        version: 1,
        subject: format!("material:{COMPANY}:700"),
        key: format!("cost_entry:{id}"),
        payload,
        recorded_at: "2026-03-01T00:00:00.000000Z".into(),
        attempt: 1,
        cause: None,
    };
    let client = db.get_mut().await?;
    let sql = (**client).transaction().await?;
    subscriber.handler.handle(&sql, system, &event).await?;
    sql.commit().await?;
    Ok(())
}

/// A one-line bill of `amount` on `account`.
fn bill(vendor: i64, number: &str, day: Date, account: i64, amount: Money) -> NewDocument {
    NewDocument {
        vendor_id: Some(vendor),
        party_document_number: Some(number.into()),
        document_date: day,
        due_date: None,
        currency_code: None,
        exchange_rate: None,
        description: Some("Resin, 100 kg".into()),
        lines: vec![DocumentLineInput {
            description: "Resin RM-RESIN-01, 100 kg".into(),
            account_id: account,
            amount,
            tax_code_id: None,
            external_order_line_id: None,
            order_line_id: None,
            quantity: None,
            tariff_code: None,
            dimensions: Vec::new(),
        }],
        tax_lines: None,
    }
}

/// The balance of each named account on 31 March, debit positive.
async fn balances(
    db: &bilibi_database::Db,
    ledger: &Ledger,
    scope: &Scope,
    accounts: &[(&str, i64)],
) -> Outcome<Vec<String>> {
    let tb = ledger
        .trial_balance(db, scope, COMPANY, date(2026, 3, 31), None)
        .await?;
    let units = tb.minor_units;
    let mut shown = Vec::new();
    for (name, id) in accounts {
        let balance = tb
            .rows
            .iter()
            .find(|r| r.account.id == *id)
            .map_or(rust_decimal::Decimal::ZERO, |r| {
                r.debit_balance.amount() - r.credit_balance.amount()
            });
        shown.push(Money::display_decimal(balance, units));
        println!(
            "   {name:<32} {:>12}",
            Money::display_decimal(balance, units)
        );
    }
    Ok(shown)
}

#[tokio::main]
async fn main() -> Outcome<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let serve = std::env::args().any(|a| a == "--serve");
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://localhost:4317".into());
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    without_step_up(&app.services)?;
    let services = &app.services;
    let installed = install(db, services).await?;
    // Only identity fixtures use SQL: an independent reviewer approves bills.
    db.get().await?.batch_execute(
        "INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES(4,1,'person_4','Alex Admin','human','admin@example.test') ON CONFLICT DO NOTHING;
         INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title,work_email) VALUES(3,1,4,1,'Reviewer','admin@example.test') ON CONFLICT DO NOTHING;
         UPDATE users SET person_id=4 WHERE tenant_id=1 AND id=4 AND person_id IS NULL; INSERT INTO user_desks(tenant_id,person_id,company_id) SELECT tenant_id,person_id,1 FROM users WHERE tenant_id=1 AND id=4 AND person_id IS NOT NULL ON CONFLICT DO NOTHING;
         SELECT setval(pg_get_serial_sequence('persons','id'),(SELECT max(id) FROM persons));
         SELECT setval(pg_get_serial_sequence('person_affiliations','id'),(SELECT max(id) FROM person_affiliations))"
    ).await?;
    let manager = sign_in(db, services, 1, 1).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants
        .set_system(
            db,
            &admin,
            "domain-events",
            "events.delivery.deliver",
            Some(true),
        )
        .await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let payables = services.get::<Payables>(bilibi_finance_payables::SERVICE)?;
    let units = installed.book.minor_units;
    let money = |text: &str| Money::parse(text, units);
    let chart = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .map(|a| a.id)
            .expect("fixture account")
    };
    let (payable, tax, cost_of_sales) = (chart("2000"), chart("2100"), chart("5000"));

    println!("== 1. Chart, cost centre and inventory mappings");
    let stock = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1200", "Raw material inventory", AccountType::Asset),
        )
        .await?
        .id;
    let grni = ledger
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
    let purchases = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("5100", "Purchases", AccountType::Expense),
        )
        .await?
        .id;
    let centre = ledger
        .create_dimension(
            db,
            &manager,
            COMPANY,
            &NewDimension::new("cost_center", "Cost center"),
        )
        .await?;
    ledger
        .create_dimension_value(
            db,
            &manager,
            COMPANY,
            &NewDimensionValue::new(centre.id, "WC-STORE", "Stores"),
        )
        .await?;
    ledger
        .create_dimension_rule(
            db,
            &manager,
            COMPANY,
            &NewDimensionRule::for_code_range(
                centre.id,
                "2200",
                "2200",
                DimensionRequirement::Forbidden,
            ),
        )
        .await?;
    for (counterpart, account) in [
        (InventoryCounterpartRole::GoodsReceivedNotInvoiced, grni),
        (InventoryCounterpartRole::CostOfGoodsSold, cost_of_sales),
    ] {
        ledger
            .set_inventory_mapping(
                db,
                &manager,
                COMPANY,
                &NewInventoryMapping {
                    account_role: InventoryAccountRole::RawMaterial,
                    counterpart_role: counterpart,
                    inventory_account_id: stock,
                    counterpart_account_id: account,
                    reason: None,
                },
            )
            .await?;
    }
    payables
        .put_settings(
            db,
            &manager,
            COMPANY,
            &SettingsInput {
                settings: Settings {
                    payable_account_id: payable,
                    quantity_tolerance: None,
                    price_tolerance: None,
                    realized_fx_gain_account_id: None,
                    realized_fx_loss_account_id: None,
                    supplier_advance_account_id: None,
                },
                reason: None,
            },
        )
        .await?;
    let vendor = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "stock-resin",
        "Resin Supplies",
    )
    .await?;
    let subscriber = services
        .catalog()?
        .entries::<Subscriber>(SUBSCRIBERS)?
        .iter()
        .find(|e| e.id == "finance/ledger.inventory_costs")
        .map(|e| e.get::<Subscriber>().expect("inventory subscriber"))
        .expect("finance/ledger.inventory_costs subscriber");
    let system = {
        let client = db.get().await?;
        SystemScope::rehydrate(&**client, 1, Some("domain-events")).await?
    };
    let shown = [
        ("1200 Raw material inventory", stock),
        ("2000 Trade payables", payable),
        ("2200 Goods received not invoiced", grni),
        ("5000 Cost of sales", cost_of_sales),
        ("5100 Purchases", purchases),
    ];

    println!("== 2. Past bill: 1,000.00 of resin received, billed to Purchases, then sold");
    deliver(
        db,
        subscriber,
        &system,
        movement(
            301,
            "receipt",
            "1000.000000000000",
            "2026-03-05",
            "goods_received_not_invoiced",
        ),
    )
    .await?;
    deliver(
        db,
        subscriber,
        &system,
        movement(
            302,
            "delivery_issue",
            "-1000.000000000000",
            "2026-03-20",
            "cost_of_goods_sold",
        ),
    )
    .await?;
    let posted = ledger
        .post_inventory_events(db, &manager, COMPANY, Some("2026-03"))
        .await?;
    assert_eq!((posted.posted_events, posted.held_events), (2, 0));
    let past = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &bill(
                vendor,
                "RS-1001",
                date(2026, 3, 6),
                purchases,
                money("1,000.00")?,
            ),
        )
        .await?;
    approve_then_post(db, &payables, &admin, &manager, COMPANY, past.id).await?;
    let before = balances(db, &ledger, &manager, &shown).await?;
    assert_eq!(
        before,
        ["0.00", "-1,000.00", "-1,000.00", "1,000.00", "1,000.00"]
    );
    println!("   1,000.00 of goods are expensed 2,000.00, and GRNI keeps 1,000.00 for ever");

    println!("== 3. One journal corrects the past bill: Dr GRNI, Cr Purchases 1,000.00");
    ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 31),
                description: "Move supplier bill RS-1001 for received stock from Purchases to GRNI"
                    .into(),
                reference: Some("RS-1001".into()),
                lines: vec![
                    NewLine::debit(grni, money("1000.00")?),
                    NewLine::credit(purchases, money("1000.00")?),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let corrected = balances(db, &ledger, &manager, &shown).await?;
    assert_eq!(corrected, ["0.00", "-1,000.00", "0.00", "1,000.00", "0.00"]);

    println!("== 4. New bill: 500.00 of resin received, billed to GRNI");
    deliver(
        db,
        subscriber,
        &system,
        movement(
            303,
            "receipt",
            "500.000000000000",
            "2026-03-10",
            "goods_received_not_invoiced",
        ),
    )
    .await?;
    let posted = ledger
        .post_inventory_events(db, &manager, COMPANY, Some("2026-03"))
        .await?;
    assert_eq!((posted.posted_events, posted.held_events), (1, 0));
    let refused = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &bill(
                vendor,
                "RS-1002-TAX",
                date(2026, 3, 12),
                tax,
                money("500.00")?,
            ),
        )
        .await;
    match refused {
        Err(PayablesError::Invalid(errors)) => println!(
            "   a liability not mapped as GRNI is refused: {}",
            errors
                .iter()
                .map(|e| format!("{} {}", e.field, e.message))
                .collect::<Vec<_>>()
                .join("; ")
        ),
        other => panic!("expected the tax account to be refused on a bill line, got {other:?}"),
    }
    let new = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &bill(vendor, "RS-1002", date(2026, 3, 12), grni, money("500.00")?),
        )
        .await?;
    let new = approve_then_post(db, &payables, &admin, &manager, COMPANY, new.id).await?;
    let entry = ledger
        .get_entry(
            db,
            &manager,
            COMPANY,
            new.entry_id.expect("posted bill entry"),
        )
        .await?;
    for line in &entry.lines {
        println!(
            "   bill RS-1002 entry #{} line: account {} Dr {} Cr {}",
            entry.entry_number,
            line.account_id,
            line.debit.display(units),
            line.credit.display(units)
        );
    }
    let after = balances(db, &ledger, &manager, &shown).await?;
    assert_eq!(after, ["500.00", "-1,500.00", "0.00", "1,000.00", "0.00"]);
    println!("   500.00 stays in stock, GRNI is clear, and the sold resin costs 1,000.00 once");

    if serve {
        println!(
            "Fixture accounts: manager@example.test (recorder), admin@example.test (reviewer); the walkthrough fixture's password applies"
        );
        let listener = tokio::net::TcpListener::bind(
            std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:4317".into()),
        )
        .await?;
        println!(
            "Stock bill proof listening at {origin}; PID {}",
            std::process::id()
        );
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
