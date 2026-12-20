//! Disposable walkthrough proof for scheduled and on-demand public
//! exchange-rate feeds into `finance_ledger_exchange_rates`:
//! - Exact BNM (`unit: 1` and `unit: 100` for JPY/IDR/VND, `middle_rate`) and
//!   ECB/Frankfurter payload parsing without `f64`
//! - Daily each-tenant schedule (`finance/ledger/exchange-rate-feed`,
//!   `Reach::EachTenant`, principal `ledger-exchange-rate-feed`)
//! - On-demand `finance.ledger.exchange_rate.feed.sync` (`Queue::enqueue_for`)
//! - Idempotent re-run & manual-rate protection (existing slots never overwritten)
//! - Sanity bounds & >50% deviation guard (outliers & invalid/future quotes skipped)
//! - Currency allow-list filtering (`finance.ledger.exchange_rate_feed.currencies`)
//! - Audit attribution (`MutationBoundary`, `source`, system principal & user)
//! - Live `/finance/ledger/exchange-rates` UI "Sync rates now" button + `--serve`
use bilibi_agent_api::{
    page::{Call, PageContracts},
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
};
use bilibi_authz::grants::Grants;
use bilibi_database::Error;
use bilibi_finance_ledger::{
    parse_bnm_payload, parse_ecb_payload, ExchangeRateQuery, FeedError, FeedFuture, Ledger,
    NewExchangeRate, NewExchangeRateType, RateFeed, RateFeedEntry, RateQuote,
    EXCHANGE_RATE_FEED_PRINCIPAL, EXCHANGE_RATE_FEED_SCHEDULE_KEY, MODULE, RATE_FEEDS,
};
use bilibi_finance_walkthrough_fixture::{install, sign_in, without_step_up, COMPANY, PASSWORD};
use bilibi_integration::{Integration, Origin};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_party_ids::OrganisationId;
use bilibi_queue::Executor;
use bilibi_settings::{Settings, Target};
use bilibi_tenancy::{ProofFuture, Scope};
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::{civil::Date, tz::TimeZone, Timestamp};
use rust_decimal::Decimal;
use serde_json::json;
use std::{
    collections::HashMap,
    str::FromStr,
    sync::atomic::{AtomicU8, AtomicUsize, Ordering},
    time::Duration,
};
use tokio_postgres::Transaction;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

/// A signed-in person's browser session, as the settings plan authority.
struct Browser<'a> {
    app: &'a bilibi_web::App,
    token: &'a str,
}

impl PlanAuthority for Browser<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            let scope = self.app.security.sessions.hold(tx, self.token).await?;
            Ok(PlanIdentity {
                scope,
                credential_binding: format!("browser:{}", self.token),
            })
        })
    }
}

static PHASE: AtomicU8 = AtomicU8::new(1);
static FETCHES: AtomicUsize = AtomicUsize::new(0);

struct WalkthroughBnmFeed;

static WALKTHROUGH_FEED: WalkthroughBnmFeed = WalkthroughBnmFeed;

inventory::submit! {
    Contribution::new(
        RATE_FEEDS,
        "finance/ledger/walkthrough-bnm",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &RateFeedEntry { feed: &WALKTHROUGH_FEED },
    )
}

impl RateFeed for WalkthroughBnmFeed {
    fn code(&self) -> &'static str {
        "walkthrough-bnm"
    }

    fn label(&self) -> &'static str {
        "BNM"
    }

    fn supports_book_currency(&self, book_currency: &str) -> bool {
        book_currency.eq_ignore_ascii_case("MYR")
    }

    fn fetch<'a>(
        &'a self,
        _integration: &'a Integration,
        _origin: Origin<'a>,
        _company_id: i64,
        _book_currency: &'a str,
        today_utc: Date,
    ) -> FeedFuture<'a> {
        Box::pin(async move {
            FETCHES.fetch_add(1, Ordering::SeqCst);
            let phase = PHASE.load(Ordering::SeqCst);
            let today_s = today_utc.to_string();
            let future_s = today_utc
                .tomorrow()
                .and_then(|d| d.tomorrow())
                .unwrap_or(today_utc)
                .to_string();
            let payload = if phase == 1 {
                json!({
                    "data": [
                        {"currency_code": "USD", "unit": 1, "rate": {"date": today_s, "buying_rate": 4.1780, "selling_rate": 4.1820, "middle_rate": 4.1800}},
                        {"currency_code": "JPY", "unit": 100, "rate": {"date": today_s, "buying_rate": 2.5886, "selling_rate": 2.5919, "middle_rate": 2.5902}},
                        {"currency_code": "IDR", "unit": 100, "rate": {"date": today_s, "buying_rate": 0.0227, "selling_rate": 0.0227, "middle_rate": 0.0227}},
                        {"currency_code": "EUR", "unit": 1, "rate": {"date": today_s, "buying_rate": 4.4776, "selling_rate": 4.4823, "middle_rate": 4.4799}},
                        {"currency_code": "SGD", "unit": 1, "rate": {"date": today_s, "buying_rate": 5.4900, "selling_rate": 5.5100, "middle_rate": 5.5000}},
                        {"currency_code": "CHF", "unit": 1, "rate": {"date": future_s, "middle_rate": 4.9000}},
                        {"currency_code": "BAD1", "unit": 1, "rate": {"date": today_s, "middle_rate": 1.2345}},
                        {"currency_code": "CAD", "unit": 1, "rate": {"date": today_s, "middle_rate": -2.5}},
                        {"currency_code": "NZD", "unit": 1, "rate": {"date": today_s, "middle_rate": null}}
                    ]
                })
            } else {
                json!({
                    "data": [
                        {"currency_code": "USD", "unit": 1, "rate": {"date": today_s, "middle_rate": 4.1900}},
                        {"currency_code": "AUD", "unit": 1, "rate": {"date": today_s, "middle_rate": 2.7043}},
                        {"currency_code": "GBP", "unit": 1, "rate": {"date": today_s, "middle_rate": 5.3422}}
                    ]
                })
            };
            let bytes = serde_json::to_vec(&payload).map_err(|_| FeedError::Malformed("encode"))?;
            let mut quotes = parse_bnm_payload(&bytes, today_utc)?;
            // Inject raw bad quotes directly into phase 1 to prove transaction-layer guardrails too.
            if phase == 1 {
                let future_date = today_utc
                    .tomorrow()
                    .and_then(|d| d.tomorrow())
                    .unwrap_or(today_utc);
                quotes.push(RateQuote {
                    from_currency: "THB".into(),
                    to_currency: "MYR".into(),
                    effective_date: today_utc,
                    rate: Decimal::ZERO,
                    source: "feed:bnm (invalid)".into(),
                });
                quotes.push(RateQuote {
                    from_currency: "HKD".into(),
                    to_currency: "MYR".into(),
                    effective_date: future_date,
                    rate: Decimal::from_str_exact("0.5335").unwrap(),
                    source: "feed:bnm (future)".into(),
                });
            }
            Ok(quotes)
        })
    }
}

fn dec(text: &str) -> Decimal {
    Decimal::from_str(text).expect("valid decimal literal")
}

async fn wait_for_queue_idle(db: &bilibi_database::Db) -> Outcome<()> {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let pending: i64 = db
                .get()
                .await?
                .query_one(
                    "SELECT count(*) FROM base_queue_jobs WHERE state IN ('available','executing','retryable','scheduled')",
                    &[],
                )
                .await?
                .get(0);
            if pending == 0 {
                return Ok::<_, Box<dyn std::error::Error>>(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await??;
    Ok(())
}

#[tokio::main]
async fn main() -> Outcome<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let serve = std::env::args().any(|a| a == "--serve");

    let today = Timestamp::now().to_zoned(TimeZone::UTC).date();
    let yesterday = today.yesterday().unwrap_or(today);

    println!("== 1. Exact BNM & ECB payload parsing (unit: 1 / unit: 100, Decimal without f64)");
    let future_date = today.tomorrow().and_then(|d| d.tomorrow()).unwrap_or(today);
    let bnm_sample = format!(
        r#"{{
          "data": [
            {{"currency_code":"USD","unit":1,"rate":{{"date":"{today}","buying_rate":4.1780,"selling_rate":4.1820,"middle_rate":4.1800}}}},
            {{"currency_code":"JPY","unit":100,"rate":{{"date":"{today}","buying_rate":2.5886,"selling_rate":2.5919,"middle_rate":2.5902}}}},
            {{"currency_code":"IDR","unit":100,"rate":{{"date":"{today}","buying_rate":0.0227,"selling_rate":0.0227,"middle_rate":0.0227}}}},
            {{"currency_code":"VND","unit":100,"rate":{{"date":"{today}","middle_rate":0.016}}}},
            {{"currency_code":"GBP","unit":1,"rate":{{"date":"{today}","middle_rate":null}}}},
            {{"currency_code":"BAD1","unit":1,"rate":{{"date":"{today}","middle_rate":1.5}}}},
            {{"currency_code":"AUD","unit":1,"rate":{{"date":"{today}","middle_rate":0}}}},
            {{"currency_code":"CAD","unit":1,"rate":{{"date":"{today}","middle_rate":-2.89}}}},
            {{"currency_code":"CHF","unit":1,"rate":{{"date":"{future_date}","middle_rate":4.9}}}}
          ]
        }}"#
    );
    let parsed_bnm = parse_bnm_payload(bnm_sample.as_bytes(), today)?;
    assert_eq!(parsed_bnm.len(), 4);
    assert_eq!(parsed_bnm[0].from_currency, "USD");
    assert_eq!(parsed_bnm[0].to_currency, "MYR");
    assert_eq!(parsed_bnm[0].rate, dec("4.18"));
    assert_eq!(parsed_bnm[0].effective_date, today);
    assert_eq!(parsed_bnm[0].source, format!("feed:bnm ({today})"));
    assert_eq!(parsed_bnm[1].from_currency, "JPY");
    assert_eq!(parsed_bnm[1].rate, dec("0.025902"));
    assert_eq!(parsed_bnm[2].from_currency, "IDR");
    assert_eq!(parsed_bnm[2].rate, dec("0.000227"));
    assert_eq!(parsed_bnm[3].from_currency, "VND");
    assert_eq!(parsed_bnm[3].rate, dec("0.00016"));

    let ecb_sample = format!(
        r#"{{"amount":1.0,"base":"USD","date":"{today}","rates":{{"EUR":0.8,"MYR":4.0,"BAD1":1.2,"ZERO":0}}}}"#
    );
    let parsed_ecb = parse_ecb_payload(ecb_sample.as_bytes(), "USD", today)?;
    assert_eq!(parsed_ecb.len(), 2);
    let eur_usd = parsed_ecb
        .iter()
        .find(|q| q.from_currency == "EUR")
        .expect("EUR->USD quote");
    assert_eq!(eur_usd.to_currency, "USD");
    assert_eq!(eur_usd.rate, dec("1.25"));
    assert_eq!(eur_usd.source, format!("feed:ecb ({today})"));
    let myr_usd = parsed_ecb
        .iter()
        .find(|q| q.from_currency == "MYR")
        .expect("MYR->USD quote");
    assert_eq!(myr_usd.rate, dec("0.25"));

    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4379".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    without_step_up(&app.services)?;
    let services = &app.services;
    install(db, services).await?;

    let manager = sign_in(db, services, 1, 1).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let settings = services.get::<Settings>("base/settings.store")?;
    let sched = services.get::<bilibi_base::schedule::Schedule>("base/schedule.store")?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let mutations = services.get::<bilibi_database::MutationBoundary>("base/database.mutations")?;

    println!(
        "== 2. Seed spot rate type, manual rate, and prior SGD rate (for >50% deviation guard)"
    );
    ledger
        .create_exchange_rate_type(
            db,
            &manager,
            COMPANY,
            &NewExchangeRateType::new("spot", "Spot").described("Daily transaction rate"),
        )
        .await?;
    let manual_eur = ledger
        .record_exchange_rate(
            db,
            &manager,
            COMPANY,
            &NewExchangeRate {
                rate_type: "spot".into(),
                from_currency: "EUR".into(),
                to_currency: "MYR".into(),
                effective_date: today,
                rate: dec("4.5555"),
                source: Some("Manual treasury desk".into()),
                note: Some("Locked forward quote".into()),
            },
        )
        .await?;
    let prior_sgd = ledger
        .record_exchange_rate(
            db,
            &manager,
            COMPANY,
            &NewExchangeRate {
                rate_type: "spot".into(),
                from_currency: "SGD".into(),
                to_currency: "MYR".into(),
                effective_date: yesterday,
                rate: dec("3.20"),
                source: Some("Prior day print".into()),
                note: None,
            },
        )
        .await?;

    // Configure tenant feed source to our deterministic walkthrough BNM feed.
    {
        let client = db.get_mut().await?;
        let mut tx = mutations
            .begin(
                &mut *client,
                bilibi_database::Context::user(
                    admin.tenant(),
                    admin.user(),
                    "walkthrough.feed_source",
                ),
            )
            .await?;
        settings
            .put(
                &mut tx,
                &admin,
                Target::Tenant,
                "finance.ledger.exchange_rate_feed.source",
                json!("walkthrough-bnm"),
            )
            .await?;
        tx.commit().await?;
    }

    println!(
        "== 3. Daily scheduled run (Reach::EachTenant) as principal {EXCHANGE_RATE_FEED_PRINCIPAL}"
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
        bilibi_finance_ledger::MANAGE_EXCHANGE_RATES,
    ] {
        grants
            .set_system(db, &admin, EXCHANGE_RATE_FEED_PRINCIPAL, cap, Some(true))
            .await?;
    }
    let status_before = contracts
        .read(
            db,
            &viewer,
            "finance.ledger.exchange_rate.feed.status",
            &json!({"company_id": COMPANY}),
        )
        .await?;
    assert_eq!(status_before["result"]["schedule_active"], json!(true));
    assert_eq!(
        status_before["result"]["provider"],
        json!("walkthrough-bnm")
    );
    assert_eq!(status_before["result"]["rate_type"], json!("spot"));

    {
        let client = db.get_mut().await?;
        sched
            .run_now(
                client,
                &admin,
                EXCHANGE_RATE_FEED_SCHEDULE_KEY,
                Timestamp::now(),
            )
            .await?
            .expect("scheduled run queued");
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

    wait_for_queue_idle(db).await?;

    let rates_after_sched = ledger
        .list_exchange_rates(db, &viewer, COMPANY, &ExchangeRateQuery::default())
        .await?;
    // 2 pre-seeded (EUR manual, SGD prior) + 3 new (USD, JPY, IDR) = 5.
    assert_eq!(rates_after_sched.len(), 5);
    let usd = rates_after_sched
        .iter()
        .find(|r| r.from_currency == "USD")
        .expect("USD recorded");
    assert_eq!(usd.rate, dec("4.18"));
    assert_eq!(
        usd.source.as_deref(),
        Some(format!("feed:bnm ({today})").as_str())
    );
    assert_eq!(usd.recorded_by_user_id, 0);
    let jpy = rates_after_sched
        .iter()
        .find(|r| r.from_currency == "JPY")
        .expect("JPY recorded");
    assert_eq!(jpy.rate, dec("0.025902"));
    let idr = rates_after_sched
        .iter()
        .find(|r| r.from_currency == "IDR")
        .expect("IDR recorded");
    assert_eq!(idr.rate, dec("0.000227"));
    // Manual EUR rate untouched!
    let eur = rates_after_sched
        .iter()
        .find(|r| r.from_currency == "EUR")
        .expect("EUR preserved");
    assert_eq!(eur.id, manual_eur.id);
    assert_eq!(eur.rate, dec("4.5555"));
    assert_eq!(eur.source.as_deref(), Some("Manual treasury desk"));
    // Outlier SGD (>50% jump from 3.20 to 5.50) skipped cleanly!
    let sgd_rows: Vec<_> = rates_after_sched
        .iter()
        .filter(|r| r.from_currency == "SGD")
        .collect();
    assert_eq!(sgd_rows.len(), 1);
    assert_eq!(sgd_rows[0].id, prior_sgd.id);
    assert_eq!(sgd_rows[0].rate, dec("3.2"));
    // Invalid THB (zero) and future HKD skipped cleanly!
    assert!(!rates_after_sched
        .iter()
        .any(|r| r.from_currency == "THB" || r.from_currency == "HKD"));

    // Verify audit attribution to system principal `ledger-exchange-rate-feed`.
    let sys_audit_count: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_audit_mutations
             WHERE tenant_id = 1
               AND actor_type = 'system'
               AND actor_id = 0
               AND system_principal = $1
               AND auditable_type = 'finance.ledger.exchange_rate'",
            &[&EXCHANGE_RATE_FEED_PRINCIPAL],
        )
        .await?
        .get(0);
    assert_eq!(sys_audit_count, 3);

    println!(
        "== 4. On-demand finance.ledger.exchange_rate.feed.sync (idempotent re-run + allow-list)"
    );
    let login = services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(db, "manager@example.test", PASSWORD)
        .await?;
    assert!(!login.pending);

    // First on-demand sync re-runs phase 1 -> must be 100% idempotent (0 new rows!).
    let sync_1 = contracts
        .submit(
            db,
            &Call {
                scope: &manager,
                credential: &login.token,
                service: "finance/ledger.pages",
                event: "sync_rates",
                contract: "finance.ledger.exchange_rate.feed.sync",
            },
            json!({"company_id": COMPANY}),
        )
        .await?;
    assert_eq!(sync_1["result"]["queued"], json!(true));
    assert!(sync_1["result"]["job_id"].as_i64().unwrap_or(0) > 0);
    wait_for_queue_idle(db).await?;
    let rates_after_idempotent = ledger
        .list_exchange_rates(db, &viewer, COMPANY, &ExchangeRateQuery::default())
        .await?;
    assert_eq!(rates_after_idempotent.len(), 5);

    // Phase 2 with company currency allow-list "AUD": feed quotes USD (already exists), AUD, GBP.
    // Only AUD should be recorded, attributed to manager!
    PHASE.store(2, Ordering::SeqCst);
    {
        let client = db.get_mut().await?;
        let mut tx = mutations
            .begin(
                &mut *client,
                bilibi_database::Context::user(
                    admin.tenant(),
                    admin.user(),
                    "walkthrough.feed_currencies",
                ),
            )
            .await?;
        settings
            .put(
                &mut tx,
                &admin,
                Target::Company(OrganisationId::new(COMPANY).unwrap()),
                "finance.ledger.exchange_rate_feed.currencies",
                json!("AUD"),
            )
            .await?;
        tx.commit().await?;
    }
    let sync_2 = contracts
        .submit(
            db,
            &Call {
                scope: &manager,
                credential: &login.token,
                service: "finance/ledger.pages",
                event: "sync_rates",
                contract: "finance.ledger.exchange_rate.feed.sync",
            },
            json!({"company_id": COMPANY}),
        )
        .await?;
    assert_eq!(sync_2["result"]["queued"], json!(true));
    wait_for_queue_idle(db).await?;

    let rates_after_allow = ledger
        .list_exchange_rates(db, &viewer, COMPANY, &ExchangeRateQuery::default())
        .await?;
    assert_eq!(rates_after_allow.len(), 6);
    let aud = rates_after_allow
        .iter()
        .find(|r| r.from_currency == "AUD")
        .expect("AUD recorded via allow-list");
    assert_eq!(aud.rate, dec("2.7043"));
    assert_eq!(aud.recorded_by_user_id, manager.user());
    assert!(!rates_after_allow.iter().any(|r| r.from_currency == "GBP"));
    let aud_audit_count: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_audit_mutations
             WHERE tenant_id = 1
               AND actor_type = 'user'
               AND actor_id = $1
               AND auditable_type = 'finance.ledger.exchange_rate'
               AND auditable_id = $2",
            &[&manager.user(), &aud.id.to_string()],
        )
        .await?
        .get(0);
    assert_eq!(aud_audit_count, 1);

    println!(
        "== 5. Switched-off source (daily run never fetches, on-demand sync refuses, rates kept)"
    );
    // Switching the public feed off stops both doors: the daily run never fetches
    // and the on-demand sync refuses, while recorded rates are left alone. The
    // company setting is written through the real delegated settings editor, as a
    // company manager holding MANAGE_EXCHANGE_RATES would write it.
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let browser = Browser {
        app: &app,
        token: &login.token,
    };
    let off_ops = [PlannedOperation {
        key: "base.settings_editor.company.set".into(),
        input: json!({
            "company_id": COMPANY,
            "key": "finance.ledger.exchange_rate_feed.source",
            "value": "off",
        }),
    }];
    let off_review = plans.preview(db, &browser, &off_ops).await?;
    assert_eq!(
        off_review["valid"],
        json!(true),
        "a company manager may switch the feed off: {off_review}"
    );
    plans.commit(db, &manager, &browser, &off_ops).await?;
    let status_off = contracts
        .read(
            db,
            &viewer,
            "finance.ledger.exchange_rate.feed.status",
            &json!({"company_id": COMPANY}),
        )
        .await?;
    assert_eq!(status_off["result"]["source_setting"], json!("off"));
    assert_eq!(status_off["result"]["switched_off"], json!(true));
    assert_eq!(status_off["result"]["provider"], json!(null));

    let sync_off = contracts
        .submit(
            db,
            &Call {
                scope: &manager,
                credential: &login.token,
                service: "finance/ledger.pages",
                event: "sync_rates",
                contract: "finance.ledger.exchange_rate.feed.sync",
            },
            json!({"company_id": COMPANY}),
        )
        .await;
    assert!(
        sync_off.is_err(),
        "on-demand sync is refused while the feed is off"
    );

    let fetches_before = FETCHES.load(Ordering::SeqCst);
    {
        let client = db.get_mut().await?;
        sched
            .run_now(
                client,
                &admin,
                EXCHANGE_RATE_FEED_SCHEDULE_KEY,
                Timestamp::now(),
            )
            .await?
            .expect("scheduled run queued");
    }
    wait_for_queue_idle(db).await?;
    assert_eq!(
        FETCHES.load(Ordering::SeqCst),
        fetches_before,
        "a switched-off feed is never fetched"
    );
    let rates_after_off = ledger
        .list_exchange_rates(db, &viewer, COMPANY, &ExchangeRateQuery::default())
        .await?;
    assert_eq!(rates_after_off.len(), 6);

    let off_pages = services.get::<PageService<Scope, Error>>("finance/ledger.pages")?;
    let mut off_state = off_pages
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
        .expect("exchange_rates live state while the feed is off");
    let off_body = off_state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(off_body.html.contains("Rate feed off"));
    assert!(!off_body.html.contains("Sync rates now"));

    // Drop the company override so the tenant feed applies again for the live UI proof.
    let restore_ops = [PlannedOperation {
        key: "base.settings_editor.company.restore".into(),
        input: json!({
            "company_id": COMPANY,
            "key": "finance.ledger.exchange_rate_feed.source",
        }),
    }];
    let restore_review = plans.preview(db, &browser, &restore_ops).await?;
    assert_eq!(
        restore_review["valid"],
        json!(true),
        "a company manager may drop the company override: {restore_review}"
    );
    plans.commit(db, &manager, &browser, &restore_ops).await?;

    // Stop executor cleanly before live UI check (so we can assert queued job directly).
    let _ = stop.send(true);
    worker.await??;

    println!("== 6. Live /finance/ledger/exchange-rates UI proof (Sync rates now + viewer gate)");
    let pages = services.get::<PageService<Scope, Error>>("finance/ledger.pages")?;
    let mut manager_state = pages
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
    let initial = manager_state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(initial.html.contains("Sync rates now"));
    assert!(initial.html.contains("Daily BNM feed on"));
    assert!(initial.html.contains("USD → MYR"));
    assert!(initial.html.contains("0.025902"));
    assert!(initial.html.contains("System"));

    let jobs_before: i64 = db
        .get()
        .await?
        .query_one("SELECT count(*) FROM base_queue_jobs", &[])
        .await?
        .get(0);
    let after_click = manager_state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: LiveInput::Event(&json!({"type": "sync_rates"})),
        })
        .await?;
    assert!(after_click.html.contains("Queued BNM exchange-rate sync"));
    let jobs_after: i64 = db
        .get()
        .await?
        .query_one("SELECT count(*) FROM base_queue_jobs", &[])
        .await?
        .get(0);
    assert_eq!(jobs_after, jobs_before + 1);

    let viewer_login = services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(db, "viewer@example.test", PASSWORD)
        .await?;
    let mut viewer_state = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&viewer),
            operation: "exchange_rates",
            path: &HashMap::new(),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .expect("viewer exchange_rates live state");
    let viewer_body = viewer_state
        .update(LiveRequest {
            db,
            scope: &viewer,
            credential: &viewer_login.token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(!viewer_body.html.contains("Sync rates now"));

    println!("Exchange-rate feed walkthrough proof passed.");

    if serve {
        let bind = std::env::var("BIND_ADDR").map_err(|_| Error::Invalid)?;
        let listener = tokio::net::TcpListener::bind(&bind).await?;
        println!(
            "Serving exchange-rate feed proof at {origin}; PID {}",
            std::process::id()
        );
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
