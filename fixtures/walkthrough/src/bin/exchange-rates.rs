//! Disposable walkthrough proof for company exchange-rate management in
//! `finance/ledger`: rate types, dated rates, Core Currency checks, refusals,
//! append-only superseding, effective-date lookup, reproducible pinned lookup,
//! PostgreSQL immutability guards, auditor evidence export, reviewed contracts
//! and the `/finance/ledger/exchange-rates` live page.
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::Error;
use bilibi_finance_ledger::{
    ExchangeRateQuery, ExchangeRateTypeChange, Ledger, LedgerError, NewExchangeRate,
    NewExchangeRateType, SupersedeExchangeRate,
};
use bilibi_finance_walkthrough_fixture::{install, sign_in, without_step_up, COMPANY};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::json;
use std::{collections::HashMap, str::FromStr};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

fn dec(text: &str) -> Decimal {
    Decimal::from_str(text).expect("valid decimal literal")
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4378".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    without_step_up(&app.services)?;
    let services = &app.services;
    install(db, services).await?;

    let manager = sign_in(db, services, 1, 1).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;

    println!("== 1. Exchange rate types");
    let spot = ledger
        .create_exchange_rate_type(
            db,
            &manager,
            COMPANY,
            &NewExchangeRateType::new("spot", "Spot").described("Daily transaction rate"),
        )
        .await?;
    assert_eq!(spot.code, "spot");
    assert_eq!(spot.name, "Spot");
    assert!(spot.active);

    let closing = ledger
        .create_exchange_rate_type(
            db,
            &manager,
            COMPANY,
            &NewExchangeRateType::new("closing", "Closing")
                .described("Period-end revaluation rate"),
        )
        .await?;
    assert_eq!(closing.code, "closing");

    let average = ledger
        .create_exchange_rate_type(
            db,
            &manager,
            COMPANY,
            &NewExchangeRateType::new("average", "Average"),
        )
        .await?;

    // Duplicate code, invalid code and blank name refusals.
    assert!(matches!(
        ledger
            .create_exchange_rate_type(
                db,
                &manager,
                COMPANY,
                &NewExchangeRateType::new("SPOT", "Duplicate"),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "code")
    ));
    assert!(matches!(
        ledger
            .create_exchange_rate_type(
                db,
                &manager,
                COMPANY,
                &NewExchangeRateType::new("bad code!", "Bad"),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "code")
    ));
    assert!(matches!(
        ledger
            .create_exchange_rate_type(
                db,
                &manager,
                COMPANY,
                &NewExchangeRateType::new("custom", "   "),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "name")
    ));
    // Viewer cannot create rate types.
    assert!(matches!(
        ledger
            .create_exchange_rate_type(
                db,
                &viewer,
                COMPANY,
                &NewExchangeRateType::new("budget", "Budget"),
            )
            .await,
        Err(LedgerError::Unauthorized)
    ));

    // Deactivate `average` and verify recording against an inactive rate type is refused.
    let average = ledger
        .update_exchange_rate_type(
            db,
            &manager,
            COMPANY,
            average.id,
            &ExchangeRateTypeChange {
                name: Some("Monthly average".into()),
                description: Some(Some("Weighted monthly average".into())),
                active: Some(false),
            },
        )
        .await?;
    assert!(!average.active);
    assert_eq!(average.name, "Monthly average");

    assert!(matches!(
        ledger
            .record_exchange_rate(
                db,
                &manager,
                COMPANY,
                &NewExchangeRate {
                    rate_type: "average".into(),
                    from_currency: "USD".into(),
                    to_currency: "MYR".into(),
                    effective_date: date(2026, 3, 1),
                    rate: dec("4.41"),
                    source: None,
                    note: None,
                },
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "rate_type" && f.message == "is inactive")
    ));

    println!("== 2. Recording exchange rates & refusals");
    let usd_mar1 = ledger
        .record_exchange_rate(
            db,
            &manager,
            COMPANY,
            &NewExchangeRate {
                rate_type: "spot".into(),
                from_currency: "usd".into(),
                to_currency: "myr".into(),
                effective_date: date(2026, 3, 1),
                rate: dec("4.4200"),
                source: Some("Central bank reference".into()),
                note: Some("Morning print".into()),
            },
        )
        .await?;
    assert_eq!(usd_mar1.from_currency, "USD");
    assert_eq!(usd_mar1.to_currency, "MYR");
    assert_eq!(usd_mar1.rate, dec("4.42"));
    assert!(usd_mar1.is_current());

    let usd_mar15 = ledger
        .record_exchange_rate(
            db,
            &manager,
            COMPANY,
            &NewExchangeRate {
                rate_type: "spot".into(),
                from_currency: "USD".into(),
                to_currency: "MYR".into(),
                effective_date: date(2026, 3, 15),
                rate: dec("4.4550"),
                source: Some("Central bank reference".into()),
                note: None,
            },
        )
        .await?;
    assert_eq!(usd_mar15.rate, dec("4.455"));

    let usd_closing = ledger
        .record_exchange_rate(
            db,
            &manager,
            COMPANY,
            &NewExchangeRate {
                rate_type: "closing".into(),
                from_currency: "USD".into(),
                to_currency: "MYR".into(),
                effective_date: date(2026, 3, 31),
                rate: dec("4.4625"),
                source: Some("Month-end closing".into()),
                note: None,
            },
        )
        .await?;
    assert_eq!(usd_closing.rate_type_code, "closing");

    let sgd_mar10 = ledger
        .record_exchange_rate(
            db,
            &manager,
            COMPANY,
            &NewExchangeRate {
                rate_type: "spot".into(),
                from_currency: "SGD".into(),
                to_currency: "MYR".into(),
                effective_date: date(2026, 3, 10),
                rate: dec("3.310000123456"),
                source: Some("Treasury desk".into()),
                note: None,
            },
        )
        .await?;
    assert_eq!(sgd_mar10.rate, dec("3.310000123456"));

    // Duplicate slot refusal.
    assert!(matches!(
        ledger
            .record_exchange_rate(
                db,
                &manager,
                COMPANY,
                &NewExchangeRate {
                    rate_type: "spot".into(),
                    from_currency: "USD".into(),
                    to_currency: "MYR".into(),
                    effective_date: date(2026, 3, 1),
                    rate: dec("4.43"),
                    source: None,
                    note: None,
                },
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "effective_date")
    ));

    // Invalid currency (if ISO 4217 catalog is seeded), same currency, non-positive rate, too fine.
    let seeded_catalog = db
        .get()
        .await?
        .query_opt("SELECT 1 FROM currencies LIMIT 1", &[])
        .await?
        .is_some();
    if seeded_catalog {
        assert!(matches!(
            ledger
                .record_exchange_rate(
                    db,
                    &manager,
                    COMPANY,
                    &NewExchangeRate {
                        rate_type: "spot".into(),
                        from_currency: "ZZZ".into(),
                        to_currency: "MYR".into(),
                        effective_date: date(2026, 3, 2),
                        rate: dec("1.5"),
                        source: None,
                        note: None,
                    },
                )
                .await,
            Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "from_currency")
        ));
        let used: Vec<String> = db
            .get()
            .await?
            .query(
                "SELECT code FROM currency_tenant_used WHERE tenant_id=1 ORDER BY code",
                &[],
            )
            .await?
            .into_iter()
            .map(|r| r.get(0))
            .collect();
        assert!(used.contains(&"USD".to_owned()) && used.contains(&"SGD".to_owned()));
    }
    assert!(matches!(
        ledger
            .record_exchange_rate(
                db,
                &manager,
                COMPANY,
                &NewExchangeRate {
                    rate_type: "spot".into(),
                    from_currency: "MYR".into(),
                    to_currency: "MYR".into(),
                    effective_date: date(2026, 3, 2),
                    rate: dec("1"),
                    source: None,
                    note: None,
                },
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "to_currency")
    ));
    assert!(matches!(
        ledger
            .record_exchange_rate(
                db,
                &manager,
                COMPANY,
                &NewExchangeRate {
                    rate_type: "spot".into(),
                    from_currency: "USD".into(),
                    to_currency: "MYR".into(),
                    effective_date: date(2026, 3, 2),
                    rate: dec("0"),
                    source: None,
                    note: None,
                },
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "rate")
    ));
    assert!(matches!(
        ledger
            .record_exchange_rate(
                db,
                &manager,
                COMPANY,
                &NewExchangeRate {
                    rate_type: "spot".into(),
                    from_currency: "USD".into(),
                    to_currency: "MYR".into(),
                    effective_date: date(2026, 3, 2),
                    rate: dec("-4.4"),
                    source: None,
                    note: None,
                },
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "rate")
    ));
    assert!(matches!(
        ledger
            .record_exchange_rate(
                db,
                &manager,
                COMPANY,
                &NewExchangeRate {
                    rate_type: "spot".into(),
                    from_currency: "USD".into(),
                    to_currency: "MYR".into(),
                    effective_date: date(2026, 3, 2),
                    rate: dec("4.1234567890123"),
                    source: None,
                    note: None,
                },
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "rate")
    ));
    // Cross-tenant isolation.
    assert!(matches!(
        ledger
            .list_exchange_rates(db, &manager, 100, &ExchangeRateQuery::default())
            .await,
        Err(LedgerError::CompanyNotFound)
    ));

    println!("== 3. Superseding & append-only audit history");
    // Blank reason and no-op refused.
    assert!(matches!(
        ledger
            .supersede_exchange_rate(
                db,
                &manager,
                COMPANY,
                usd_mar1.id,
                &SupersedeExchangeRate {
                    rate: dec("4.4250"),
                    source: usd_mar1.source.clone(),
                    note: usd_mar1.note.clone(),
                    reason: "   ".into(),
                },
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "reason")
    ));
    assert!(matches!(
        ledger
            .supersede_exchange_rate(
                db,
                &manager,
                COMPANY,
                usd_mar1.id,
                &SupersedeExchangeRate {
                    rate: dec("4.42"),
                    source: usd_mar1.source.clone(),
                    note: usd_mar1.note.clone(),
                    reason: "No change".into(),
                },
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "rate")
    ));

    let usd_mar1_v2 = ledger
        .supersede_exchange_rate(
            db,
            &manager,
            COMPANY,
            usd_mar1.id,
            &SupersedeExchangeRate {
                rate: dec("4.4250"),
                source: Some("Central bank closing".into()),
                note: Some("Corrected after official print".into()),
                reason: "Corrected against official closing print".into(),
            },
        )
        .await?;
    assert_eq!(usd_mar1_v2.supersedes_rate_id, Some(usd_mar1.id));
    assert_eq!(usd_mar1_v2.rate, dec("4.425"));
    assert!(usd_mar1_v2.is_current());

    // Superseding an already-superseded row is refused.
    assert!(matches!(
        ledger
            .supersede_exchange_rate(
                db,
                &manager,
                COMPANY,
                usd_mar1.id,
                &SupersedeExchangeRate {
                    rate: dec("4.43"),
                    source: None,
                    note: None,
                    reason: "Second attempt".into(),
                },
            )
            .await,
        Err(LedgerError::ExchangeRateSuperseded)
    ));

    let original_after = ledger
        .get_exchange_rate(db, &viewer, COMPANY, usd_mar1.id)
        .await?;
    assert_eq!(original_after.superseded_by_rate_id, Some(usd_mar1_v2.id));
    assert!(!original_after.is_current());

    let current_only = ledger
        .list_exchange_rates(db, &viewer, COMPANY, &ExchangeRateQuery::default())
        .await?;
    assert_eq!(current_only.len(), 4);
    let with_history = ledger
        .list_exchange_rates(
            db,
            &viewer,
            COMPANY,
            &ExchangeRateQuery {
                include_superseded: true,
                ..ExchangeRateQuery::default()
            },
        )
        .await?;
    assert_eq!(with_history.len(), 5);

    println!("== 4. Effective-date lookup & historical pin");
    let same = ledger
        .lookup_exchange_rate(
            db,
            &viewer,
            COMPANY,
            "MYR",
            "MYR",
            "spot",
            date(2026, 3, 5),
            None,
        )
        .await?;
    assert!(same.identity);
    assert_eq!(same.rate, Decimal::ONE);
    assert_eq!(same.rate_id, None);

    assert!(matches!(
        ledger
            .lookup_exchange_rate(
                db,
                &viewer,
                COMPANY,
                "USD",
                "MYR",
                "spot",
                date(2026, 2, 28),
                None
            )
            .await,
        Err(LedgerError::ExchangeRateNotFound)
    ));
    let eff_mar5 = ledger
        .lookup_exchange_rate(
            db,
            &viewer,
            COMPANY,
            "USD",
            "MYR",
            "spot",
            date(2026, 3, 5),
            None,
        )
        .await?;
    assert!(!eff_mar5.identity);
    assert_eq!(eff_mar5.effective_date, date(2026, 3, 1));
    assert_eq!(eff_mar5.rate, dec("4.425"));
    assert_eq!(eff_mar5.rate_id, Some(usd_mar1_v2.id));

    // Reproducing the earlier lookup pinned before v2 returns the original 4.42.
    let eff_mar5_pinned = ledger
        .lookup_exchange_rate(
            db,
            &viewer,
            COMPANY,
            "USD",
            "MYR",
            "spot",
            date(2026, 3, 5),
            Some(usd_mar1.id),
        )
        .await?;
    assert_eq!(eff_mar5_pinned.rate, dec("4.42"));
    assert_eq!(eff_mar5_pinned.rate_id, Some(usd_mar1.id));

    let eff_mar20 = ledger
        .lookup_exchange_rate(
            db,
            &viewer,
            COMPANY,
            "USD",
            "MYR",
            "spot",
            date(2026, 3, 20),
            None,
        )
        .await?;
    assert_eq!(eff_mar20.effective_date, date(2026, 3, 15));
    assert_eq!(eff_mar20.rate, dec("4.455"));

    let eff_closing = ledger
        .lookup_exchange_rate(
            db,
            &viewer,
            COMPANY,
            "USD",
            "MYR",
            "closing",
            date(2026, 3, 31),
            None,
        )
        .await?;
    assert_eq!(eff_closing.rate, dec("4.4625"));

    println!("== 5. Archived company refusal");
    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='archived' WHERE id=2 AND tenant_id=1",
            &[],
        )
        .await?;
    assert!(matches!(
        ledger
            .create_exchange_rate_type(db, &admin, 2, &NewExchangeRateType::new("spot", "Spot"),)
            .await,
        Err(LedgerError::CompanyArchived)
    ));
    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='active' WHERE id=2 AND tenant_id=1",
            &[],
        )
        .await?;

    println!("== 6. PostgreSQL immutability & integrity guards");
    {
        let client = db.get().await?;
        assert!(client
            .execute(
                "UPDATE finance_ledger_exchange_rates SET rate=9.99 WHERE id=$1",
                &[&usd_mar1.id],
            )
            .await
            .is_err());
        assert!(client
            .execute(
                "DELETE FROM finance_ledger_exchange_rates WHERE id=$1",
                &[&usd_mar1.id],
            )
            .await
            .is_err());
        assert!(client
            .execute(
                "DELETE FROM finance_ledger_exchange_rate_types WHERE id=$1",
                &[&spot.id],
            )
            .await
            .is_err());
        assert!(client
            .execute(
                "UPDATE finance_ledger_exchange_rate_types SET code='mutated' WHERE id=$1",
                &[&spot.id],
            )
            .await
            .is_err());
    }

    println!("== 7. Evidence export");
    let datasets = Ledger::evidence_datasets();
    assert!(datasets.contains(&"exchange_rate"));
    assert!(datasets.contains(&"exchange_rate_type"));
    let ev_types = ledger
        .evidence_page(db, &viewer, COMPANY, "exchange_rate_type", None, None)
        .await?;
    assert_eq!(ev_types.rows.len(), 3);
    let ev_rates = ledger
        .evidence_page(db, &viewer, COMPANY, "exchange_rate", None, None)
        .await?;
    assert_eq!(ev_rates.rows.len(), 5);
    assert!(ev_rates
        .rows
        .iter()
        .any(|r| r["supersede_reason"] == "Corrected against official closing print"));

    println!("== 8. Reviewed agent operations & live page proof");
    let login = services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(
            db,
            "manager@example.test",
            bilibi_finance_walkthrough_fixture::PASSWORD,
        )
        .await?;
    assert!(!login.pending);
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let created = contracts
        .submit(
            db,
            &Call {
                scope: &manager,
                credential: &login.token,
                service: "finance/ledger.pages",
                event: "create_rate_type",
                contract: "finance.ledger.exchange_rate.type.create",
            },
            json!({
                "company_id": COMPANY,
                "code": "budget",
                "name": "Budget",
                "description": "Annual budget planning rate"
            }),
        )
        .await?;
    assert_eq!(created["result"]["record"]["code"], "budget");

    let pages = services.get::<PageService<Scope, Error>>("finance/ledger.pages")?;
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&manager),
            operation: "exchange_rates",
            path: &HashMap::new(),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .expect("exchange_rates live state");
    let initial = state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(initial.html.contains("USD → MYR"));
    assert!(initial.html.contains("4.425"));
    assert!(initial.html.contains("Effective rate check"));

    let history_open = state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: LiveInput::Event(&json!({
                "type": "open_history",
                "id": usd_mar1_v2.id.to_string()
            })),
        })
        .await?;
    assert!(history_open.html.contains("Rate history"));
    assert!(history_open
        .html
        .contains("Corrected against official closing print"));

    let types_tab = state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: LiveInput::Params(&HashMap::from([("tab".into(), "types".into())])),
        })
        .await?;
    assert!(types_tab.html.contains("ledger-exchange-rate-types-table"));
    assert!(types_tab.html.contains("Spot"));
    assert!(types_tab.html.contains("Closing"));
    assert!(types_tab.html.contains("Budget"));

    println!("Exchange rates walkthrough proof passed.");

    if std::env::args().any(|arg| arg == "--serve") {
        let bind = std::env::var("BIND_ADDR").map_err(|_| Error::Invalid)?;
        let listener = tokio::net::TcpListener::bind(&bind).await?;
        println!(
            "Serving exchange rates proof at {origin}; PID {}",
            std::process::id()
        );
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
