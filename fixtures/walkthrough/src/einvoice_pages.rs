//! NE6 running proof: real pages, facades, audited settings, ledger and HTTP
//! client. Sandbox uses the local authority. Production uses recorded responses.
use crate::clearance::{
    certificate, draft, production_status, save, serve, StandIn, CLIENT_ID, CLIENT_SECRET,
};
use crate::{install, sign_in, COMPANY};
use bilibi_authz::grants::Grants;
use bilibi_database::{Db, Error};
use bilibi_finance_einvoice::{
    Authority, ConsolidationRequest, Einvoice, SERVICE, SETTINGS, SUBMIT,
};
use bilibi_finance_ledger::{Ledger, PeriodStatus, YearClose, POST_ENTRIES};
use bilibi_module_registry::Services;
use bilibi_party_ids::OrganisationId;
use bilibi_settings::Target;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveBody, LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use jiff::{civil::Date, Timestamp};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;
type State = Box<dyn LiveState<Scope, Error>>;

async fn mount(
    db: &mut bilibi_database::Db,
    services: &Services,
    scope: &Scope,
    operation: &'static str,
    month: Date,
) -> Outcome<State> {
    let pages = services.get::<PageService<Scope, Error>>("finance/einvoice.control_pages")?;
    Ok(pages
        .0
        .mount(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path: &HashMap::new(),
            query: &HashMap::from([("month".into(), month.strftime("%Y-%m").to_string())]),
            body: &[],
            framed: false,
        })
        .await?
        .unwrap())
}
async fn mount_documents(
    db: &mut bilibi_database::Db,
    services: &Services,
    scope: &Scope,
    attention: &str,
) -> Outcome<State> {
    let pages = services.get::<PageService<Scope, Error>>("finance/einvoice.pages")?;
    let mut query = HashMap::new();
    if !attention.is_empty() {
        query.insert("attention".into(), attention.into());
    }
    Ok(pages
        .0
        .mount(PageRequest {
            db,
            operation: "index",
            scope: Some(scope),
            path: &HashMap::new(),
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .unwrap())
}
async fn update(
    db: &mut bilibi_database::Db,
    state: &mut State,
    scope: &Scope,
    input: LiveInput<'_>,
) -> Outcome<LiveBody> {
    let token = crate::session_token(scope);
    Ok(state
        .update(LiveRequest {
            db,
            scope,
            credential: &token,
            input,
        })
        .await?)
}
async fn event(
    db: &mut bilibi_database::Db,
    state: &mut State,
    scope: &Scope,
    value: Value,
) -> Outcome<LiveBody> {
    update(db, state, scope, LiveInput::Event(&value)).await
}
fn has(body: &LiveBody, text: &str) {
    assert!(body.html.contains(text), "missing {text}");
}

fn assert_no_keys(value: &Value, forbidden: &[&str]) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                assert!(
                    !forbidden.contains(&k.as_str()),
                    "unexpected sensitive key {k} in {value}"
                );
                assert_no_keys(v, forbidden);
            }
        }
        Value::Array(items) => {
            for item in items {
                assert_no_keys(item, forbidden);
            }
        }
        _ => {}
    }
}

async fn setting(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    target: Target,
    key: &str,
    value: Value,
) -> Outcome<()> {
    assert_eq!(
        save(db, services, scope, target, key, value).await?,
        "stored",
        "setting {key}"
    );
    Ok(())
}

async fn issue(
    db: &mut bilibi_database::Db,
    einvoice: &Einvoice,
    scope: &Scope,
    code: &str,
    at: Option<Timestamp>,
    large: bool,
) -> Outcome<i64> {
    let mut draft = draft(code, None);
    draft.issued_at = at;
    if large {
        draft.lines[0].quantity = Some(crate::clearance::d("1000"));
    }
    Ok(einvoice
        .issue_document(db, scope, COMPANY, &draft)
        .await?
        .document
        .id)
}
async fn clear(
    db: &mut bilibi_database::Db,
    einvoice: &Einvoice,
    scope: &Scope,
    id: i64,
) -> Outcome<()> {
    production_status(db, id, "valid").await?;
    assert!(matches!(
        einvoice.retry_posting(db, scope, COMPANY, id).await,
        Err(bilibi_finance_einvoice::EinvoiceError::LedgerFollowUpFailed(_))
    ));
    assert_eq!(
        einvoice.get_document(db, scope, COMPANY, id).await?.status,
        "valid"
    );
    Ok(())
}

/// Installs and proves this slice; `--serve` leaves the composed app and local
/// authority running for browser checks. FAKETIME is an external process clock,
/// never a product switch: use 2026-10-03 to exercise an open monthly window.
pub async fn run() -> Outcome<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4396".into());
    let app = bilibi_web::App::new(&pool, &origin)?;
    crate::without_step_up(&app.services)?;
    let services = &app.services;
    install(db, services).await?;
    let manager = sign_in(db, services, 1, 1).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let einvoice = services.get::<Einvoice>(SERVICE)?;
    let target = Target::Company(OrganisationId::new(COMPANY)?);
    if std::env::args().any(|a| a == "--serve-existing") {
        let url = serve(Arc::new(StandIn::default())).await?;
        setting(
            db,
            services,
            &admin,
            Target::Global,
            "finance.einvoice.sandbox.api_url",
            json!(url),
        )
        .await?;
        let bind = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:4396".into());
        axum::serve(
            tokio::net::TcpListener::bind(bind).await?,
            bilibi_web::staff_router(app),
        )
        .await?;
        return Ok(());
    }
    let now = Timestamp::now();
    let month = now
        .to_zoned(crate::zone())
        .date()
        .first_of_month()
        .yesterday()?
        .first_of_month();
    let window = Einvoice::authority().consolidation_window(month);
    let mut setup = mount(db, services, &manager, "setup", month).await?;
    let initial = update(db, &mut setup, &manager, LiveInput::Refresh).await?;
    has(&initial, "einvoice-certificate-missing");
    has(&initial, "Supplier profile incomplete");
    has(
        &event(db, &mut setup, &manager, json!({"type":"test_connection"})).await?,
        "set the client ID and client secret",
    );
    let url = serve(Arc::new(StandIn::default())).await?;
    setting(
        db,
        services,
        &admin,
        Target::Global,
        "finance.einvoice.sandbox.api_url",
        json!(url),
    )
    .await?;
    for (key, value) in [
        ("supplier.tax_id", json!("C2584563222")),
        ("supplier.registration_number", json!("201901234567")),
        ("supplier.industry_code", json!("47111")),
        ("supplier.business_activity", json!("Retail")),
        ("supplier.phone", json!("+60123456789")),
        ("supplier.address_line1", json!("2 Jalan Contoh")),
        ("supplier.city", json!("Kuala Lumpur")),
        ("supplier.state_code", json!("14")),
        ("supplier.country_code", json!("MYS")),
        ("sandbox.client_id", json!(CLIENT_ID)),
        ("sandbox.client_secret", json!("wrong-for-proof")),
        (
            "sandbox.secret_expires_on",
            json!(now.to_zoned(crate::zone()).date().to_string()),
        ),
    ] {
        setting(
            db,
            services,
            &manager,
            target,
            &format!("finance.einvoice.{key}"),
            value,
        )
        .await?;
    }
    has(
        &event(db, &mut setup, &manager, json!({"type":"test_connection"})).await?,
        "MyInvois did not accept the client ID and secret.",
    );
    setting(
        db,
        services,
        &manager,
        target,
        "finance.einvoice.sandbox.client_secret",
        json!(CLIENT_SECRET),
    )
    .await?;
    has(
        &event(db, &mut setup, &manager, json!({"type":"test_connection"})).await?,
        "Connected: the authority accepted the sandbox credentials.",
    );
    // HTTP 429 with Retry-After, through Base Integration, not a mocked facade.
    let rate = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let rate_url = format!("http://{}", rate.local_addr()?);
    tokio::spawn(async move {
        let router = axum::Router::new().route(
            "/connect/token",
            axum::routing::post(|| async {
                (
                    axum::http::StatusCode::TOO_MANY_REQUESTS,
                    [("Retry-After", "37")],
                    "not displayed",
                )
            }),
        );
        let _ = axum::serve(rate, router).await;
    });
    setting(
        db,
        services,
        &admin,
        Target::Global,
        "finance.einvoice.sandbox.api_url",
        json!(rate_url),
    )
    .await?;
    has(
        &event(db, &mut setup, &manager, json!({"type":"test_connection"})).await?,
        "The authority is limiting logins. Try again in 37 seconds.",
    );
    setting(
        db,
        services,
        &admin,
        Target::Global,
        "finance.einvoice.sandbox.api_url",
        json!(url),
    )
    .await?;
    let (cert, key) = certificate()?;
    setting(
        db,
        services,
        &manager,
        target,
        "finance.einvoice.certificate_pem",
        json!(cert),
    )
    .await?;
    let missing_key = update(db, &mut setup, &manager, LiveInput::Refresh).await?;
    has(&missing_key, "Missing or does not match the certificate");
    setting(
        db,
        services,
        &manager,
        target,
        "finance.einvoice.private_key_pem",
        json!(key),
    )
    .await?;
    let configured = update(db, &mut setup, &manager, LiveInput::Refresh).await?;
    has(&configured, "Matches the certificate");
    has(&configured, "Renew soon");
    has(&configured, "Every field a document needs is set.");
    assert!(!configured.html.contains(CLIENT_SECRET));
    assert!(!configured.html.contains("PRIVATE KEY"));
    setting(
        db,
        services,
        &manager,
        target,
        "finance.einvoice.supplier.tax_id",
        json!("C2584563223"),
    )
    .await?;
    has(
        &update(db, &mut setup, &manager, LiveInput::Refresh).await?,
        "Differs from the certificate",
    );
    setting(
        db,
        services,
        &manager,
        target,
        "finance.einvoice.supplier.tax_id",
        json!("C2584563222"),
    )
    .await?;
    println!(
        "NE6 setup: missing/complete profile; missing/matching key; TIN mismatch; expiry; no secrets; missing/400/success/429 login feedback passed"
    );

    let source = issue(
        db,
        &einvoice,
        &manager,
        "NE6-SALE-A",
        Some(
            window
                .from
                .checked_add(jiff::SignedDuration::from_hours(24))?,
        ),
        false,
    )
    .await?;
    issue(
        db,
        &einvoice,
        &manager,
        "NE6-INDIVIDUAL",
        Some(
            window
                .from
                .checked_add(jiff::SignedDuration::from_hours(48))?,
        ),
        true,
    )
    .await?;
    let mut eur_sale = draft("NE6-FOREIGN-EUR", None);
    eur_sale.issued_at = Some(
        window
            .from
            .checked_add(jiff::SignedDuration::from_hours(50))?,
    );
    eur_sale.currency_code = crate::clearance::text("EUR");
    eur_sale.exchange_rate = Some(crate::clearance::d("4.95"));
    einvoice
        .issue_document(db, &manager, COMPANY, &eur_sale)
        .await?;
    let mut consolidation = mount(db, services, &manager, "consolidation", month).await?;
    let loaded = update(db, &mut consolidation, &manager, LiveInput::Refresh).await?;
    has(&loaded, "NE6-SALE-A");
    has(&loaded, "NE6-INDIVIDUAL");
    has(&loaded, "NE6-FOREIGN-EUR");
    has(&loaded, "is not in MYR");
    has(&loaded, "Documents that need an individual e-invoice");
    if window.until <= now && now < window.closes_at {
        has(&loaded, "einvoice-consolidation-issue");
        let invalid = event(
            db,
            &mut consolidation,
            &manager,
            json!({"type":"issue", "issue[code_number]":"   "}),
        )
        .await?;
        has(
            &invalid,
            "The consolidated document was refused: code_number can&#39;t be blank.",
        );
        // A later arrival must not enter the page's already displayed snapshot.
        let late = issue(
            db,
            &einvoice,
            &manager,
            "NE6-SALE-LATER",
            Some(
                window
                    .from
                    .checked_add(jiff::SignedDuration::from_hours(72))?,
            ),
            false,
        )
        .await?;
        let issued = event(
            db,
            &mut consolidation,
            &manager,
            json!({"type":"issue", "issue[code_number]":"NE6-CONS-A"}),
        )
        .await?;
        assert!(issued
            .redirect
            .as_ref()
            .unwrap()
            .starts_with("/finance/einvoice/documents/"));
        assert_eq!(
            issued.flash.as_ref().unwrap().1,
            "Consolidated document NE6-CONS-A issued."
        );
        let consolidated_id: i64 = issued
            .redirect
            .unwrap()
            .rsplit('/')
            .next()
            .unwrap()
            .parse()?;
        let view = einvoice
            .get_document(db, &manager, COMPANY, consolidated_id)
            .await?;
        assert_eq!(
            view.sources
                .iter()
                .map(|s| s.document.id)
                .collect::<Vec<_>>(),
            vec![source]
        );
        let mut stale = mount(db, services, &manager, "consolidation", month).await?;
        einvoice
            .issue_consolidated_document(
                db,
                &manager,
                COMPANY,
                &ConsolidationRequest {
                    month,
                    code_number: Some("NE6-CONS-OTHER".into()),
                    document_ids: Some(vec![late]),
                },
                now,
            )
            .await?;
        let refused = event(
            db,
            &mut stale,
            &manager,
            json!({"type":"issue", "issue[code_number]":"NE6-STALE"}),
        )
        .await?;
        has(&refused, "can no longer be consolidated; reload the page.");
        assert!(!refused.html.contains("NE6-SALE-LATER"));
        println!(
            "NE6 consolidation: exact displayed snapshot excludes later arrivals; competing consolidation refused and refreshed; success redirect/flash passed"
        );
    } else {
        assert!(!loaded.html.contains("id=\"einvoice-consolidation-issue\""));
        println!("NE6 consolidation: closed window withheld; run at 2026-10-03 for issuance proof");
    }
    issue(
        db,
        &einvoice,
        &manager,
        "NE6-DRAFT-SALE",
        Some(
            window
                .from
                .checked_add(jiff::SignedDuration::from_hours(80))?,
        ),
        false,
    )
    .await?;
    update(db, &mut consolidation, &manager, LiveInput::Refresh).await?;
    event(
        db,
        &mut consolidation,
        &manager,
        json!({"type":"issue_change", "issue[code_number]":"Retained <draft>"}),
    )
    .await?;
    let changed = event(
        db,
        &mut consolidation,
        &manager,
        json!({"type":"month", "month":"2026-10"}),
    )
    .await?;
    assert_eq!(changed.query.get("month").unwrap(), "2026-10");
    let back = update(
        db,
        &mut consolidation,
        &manager,
        LiveInput::Params(&HashMap::from([(
            "month".into(),
            month.strftime("%Y-%m").to_string(),
        )])),
    )
    .await?;
    assert_eq!(
        back.query.get("month").unwrap(),
        &month.strftime("%Y-%m").to_string()
    );
    if window.until <= now && now < window.closes_at {
        has(&back, "value=\"Retained &#60;draft&#62;\"");
        has(&back, "einvoice-consolidation-issue");
    }
    setting(
        db,
        services,
        &manager,
        target,
        "finance.einvoice.environment",
        json!("production"),
    )
    .await?;
    let mut reconciliation = mount_documents(db, services, &manager, "not_in_books").await?;
    let id = issue(db, &einvoice, &manager, "NE6-RETRY-POST", None, false).await?;
    clear(db, &einvoice, &manager, id).await?;
    let failure = event(
        db,
        &mut reconciliation,
        &manager,
        json!({"type":"retry_posting", "id":id.to_string()}),
    )
    .await?;
    has(&failure, "It failed again:");
    for (field, account) in [
        ("receivable_account", "1100"),
        ("revenue_account", "4000"),
        ("tax_account", "2100"),
    ] {
        setting(
            db,
            services,
            &manager,
            target,
            &format!("finance.einvoice.posting.{field}"),
            json!(account),
        )
        .await?;
    }
    for capability in [SUBMIT, POST_ENTRIES] {
        grants
            .set_direct(
                db,
                &admin,
                1,
                capability,
                Some(bilibi_authz::grants::Direct::Deny),
            )
            .await?;
        let refused = event(
            db,
            &mut reconciliation,
            &manager,
            json!({"type":"retry_posting", "id":id.to_string()}),
        )
        .await?;
        has(
            &refused,
            "You do not have permission to post to the ledger.",
        );
        assert!(einvoice
            .get_document(db, &manager, COMPANY, id)
            .await?
            .ledger_entry_id
            .is_none());
        grants.set_direct(db, &admin, 1, capability, None).await?;
    }
    has(
        &event(
            db,
            &mut reconciliation,
            &manager,
            json!({"type":"retry_posting", "id":id.to_string()}),
        )
        .await?,
        "The entry was posted.",
    );
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let years = ledger.list_fiscal_years(db, &manager, COMPANY).await?;
    let current = now.to_zoned(crate::zone()).date();
    // Close every open period up to `current` in chronological order; a year's
    // final period closes with its fiscal year.
    enum ClosedStep {
        Period(i64),
        Year(i64),
    }
    let mut closed_steps = Vec::new();
    for year in &years {
        for period in year
            .periods
            .iter()
            .filter(|p| p.start_date <= current && p.status == PeriodStatus::Open)
        {
            if period.end_date == year.end_date {
                ledger
                    .close_fiscal_year(db, &manager, COMPANY, year.id, &YearClose::default())
                    .await?;
                closed_steps.push(ClosedStep::Year(year.id));
            } else {
                ledger
                    .close_period(
                        db,
                        &manager,
                        COMPANY,
                        period.id,
                        Some("NE6 closed-period reversal proof"),
                    )
                    .await?;
                closed_steps.push(ClosedStep::Period(period.id));
            }
        }
    }
    production_status(db, id, "cancelled").await?;
    assert!(matches!(
        einvoice.retry_reversal(db, &manager, COMPANY, id).await,
        Err(bilibi_finance_einvoice::EinvoiceError::LedgerFollowUpFailed(_))
    ));
    let cancelled = einvoice.get_document(db, &manager, COMPANY, id).await?;
    assert!(cancelled.reversal_entry_id.is_none());
    has(
        &event(
            db,
            &mut reconciliation,
            &manager,
            json!({"type":"retry_reversal", "id":id.to_string()}),
        )
        .await?,
        "It failed again:",
    );
    match closed_steps.last() {
        Some(ClosedStep::Year(year_id)) => {
            ledger
                .reopen_fiscal_year(
                    db,
                    &manager,
                    COMPANY,
                    *year_id,
                    "NE6 restore writable period",
                )
                .await?;
        }
        Some(ClosedStep::Period(period_id)) => {
            ledger
                .reopen_period(
                    db,
                    &manager,
                    COMPANY,
                    *period_id,
                    "NE6 restore writable period",
                )
                .await?;
        }
        None => panic!("expected an open period covering current date"),
    }
    has(
        &event(
            db,
            &mut reconciliation,
            &manager,
            json!({"type":"retry_reversal", "id":id.to_string()}),
        )
        .await?,
        "The entry was reversed.",
    );
    println!(
        "NE6 reconciliation: actual failed posting, grant revocation, successful posting, closed-period reversal failure and successful retry passed"
    );
    // Exercise #254 posting retry preview/commit redaction before leaving browser_retry unposted.
    setting(
        db,
        services,
        &manager,
        target,
        "finance.einvoice.posting.revenue_account",
        Value::Null,
    )
    .await?;
    let agent_retry = issue(db, &einvoice, &manager, "NE6-AGENT-RETRY", None, false).await?;
    clear(db, &einvoice, &manager, agent_retry).await?;
    setting(
        db,
        services,
        &manager,
        target,
        "finance.einvoice.posting.revenue_account",
        json!("4000"),
    )
    .await?;
    let actor_keys = [
        "changed_by_user_id",
        "changed_by_impersonator_id",
        "posted_by_user_id",
        "posted_by_impersonator_id",
    ];
    let retry_preview = crate::preview_write_operation(
        db,
        services,
        &manager,
        "finance.einvoice.posting.retry",
        &json!({"company_id": COMPANY, "document_id": agent_retry}),
    )
    .await?;
    assert_no_keys(&retry_preview, &actor_keys);
    let retry_commit = crate::commit_write_operation(
        db,
        services,
        &manager,
        "finance.einvoice.posting.retry",
        &json!({"company_id": COMPANY, "document_id": agent_retry}),
    )
    .await?;
    assert_eq!(retry_commit["result"]["record"]["unchanged"], false);
    assert_no_keys(&retry_commit, &actor_keys);
    // Leave one actual failed posting and candidates for browser review.
    setting(
        db,
        services,
        &manager,
        target,
        "finance.einvoice.posting.revenue_account",
        Value::Null,
    )
    .await?;
    let browser_retry = issue(db, &einvoice, &manager, "NE6-BROWSER-RETRY", None, false).await?;
    clear(db, &einvoice, &manager, browser_retry).await?;
    issue(
        db,
        &einvoice,
        &manager,
        "NE6-BROWSER-SALE",
        Some(
            window
                .from
                .checked_add(jiff::SignedDuration::from_hours(96))?,
        ),
        false,
    )
    .await?;
    // The viewer joins the company in disposable fixture data, never product seeds.
    db.get().await?.batch_execute("INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES(4,1,'person_4','Lee Viewer','human','lee@example.test') ON CONFLICT DO NOTHING; INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title,work_email) VALUES(3,1,4,1,'Reviewer','viewer@example.test') ON CONFLICT DO NOTHING; UPDATE users SET person_id=4 WHERE tenant_id=1 AND id=2 AND person_id IS NULL; INSERT INTO user_desks(tenant_id,person_id,company_id) SELECT tenant_id,person_id,1 FROM users WHERE tenant_id=1 AND id=2 AND person_id IS NOT NULL ON CONFLICT DO NOTHING").await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let mut read_only = mount_documents(db, services, &viewer, "not_in_books").await?;
    let body = update(db, &mut read_only, &viewer, LiveInput::Refresh).await?;
    assert!(!body.html.contains("data-event=\"retry_posting\""));
    let mut no_setup = mount(db, services, &viewer, "setup", month).await?;
    has(
        &update(db, &mut no_setup, &viewer, LiveInput::Refresh).await?,
        "Setup unavailable",
    );
    // A posting account is chosen in place from the chart; a code that names
    // no account taking postings is refused beside its field and nothing is
    // kept; someone whose grant was withdrawn changes nothing.
    let choose = |value: &str| json!({"type":"save_posting_account","field":"settlement_account","id":"","value":value});
    let chosen = event(db, &mut setup, &manager, choose("1100")).await?;
    has(&chosen, "einvoice-posting-settlement-account");
    let settlement =
        |setup: bilibi_finance_einvoice::Setup| setup.posting_accounts.settlement_account;
    assert_eq!(
        settlement(einvoice.setup(db, &manager, COMPANY).await?).as_deref(),
        Some("1100")
    );
    has(
        &event(db, &mut setup, &manager, choose("NO-SUCH")).await?,
        "was not saved: Settlement account must be an active account of the chart that takes postings.",
    );
    grants
        .set_direct(
            db,
            &admin,
            1,
            SETTINGS,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    has(
        &event(db, &mut setup, &manager, choose("4000")).await?,
        &bilibi_ui::forbidden("manage e-invoice settings"),
    );
    let test_payload = json!({"type":"test_connection"});
    let token = crate::session_token(&manager);
    let (test_answer, test_contracts) =
        bilibi_agent_api::page::watching(setup.update(LiveRequest {
            db,
            scope: &manager,
            credential: &token,
            input: LiveInput::Event(&test_payload),
        }))
        .await;
    bilibi_agent_api::page::record(
        db,
        &manager,
        "finance/einvoice.control_pages",
        "test_connection",
        &test_answer,
        test_contracts,
    )
    .await;
    let test_body = test_answer?;
    has(
        &test_body,
        &bilibi_ui::forbidden("manage e-invoice settings"),
    );
    let Some((bilibi_ui::StatusKind::Error, test_reason)) = &test_body.notice else {
        return Err("expected Error LiveBody.notice on refused test_connection".into());
    };
    let control_refused: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_audit_actions WHERE tenant_id = $1 AND event = 'page.refused' AND payload->>'page' = 'finance/einvoice.control_pages' AND payload->>'event' = 'test_connection' AND payload->>'reason' = $2",
            &[&manager.tenant(), test_reason],
        )
        .await?
        .get(0);
    assert_eq!(
        control_refused, 1,
        "expected host to record page.refused for finance/einvoice.control_pages test_connection"
    );
    let cleared = event(
        db,
        &mut setup,
        &manager,
        json!({"type":"clear-flash","key":"error"}),
    )
    .await?;
    assert!(
        cleared.notice.is_none(),
        "clear-flash must not emit a notice: {:?}",
        cleared.notice
    );
    grants.set_direct(db, &admin, 1, SETTINGS, None).await?;
    assert_eq!(
        settlement(einvoice.setup(db, &manager, COMPANY).await?).as_deref(),
        Some("1100")
    );
    // Shared #254 E-invoice control WriteHandlers: verify agent output redacts internal actor IDs
    // and consolidation/retry handlers validate inputs and hide unreadable/missing records cleanly.
    let agent_choose = crate::commit_write_operation(
        db,
        services,
        &manager,
        "finance.einvoice.posting_account.choose",
        &json!({
            "company_id": COMPANY,
            "field": "settlement_account",
            "code": "1100",
        }),
    )
    .await?;
    assert_eq!(agent_choose["result"]["record"]["code"], "1100");
    assert_no_keys(&agent_choose, &actor_keys);
    grants
        .set_direct(
            db,
            &admin,
            1,
            bilibi_finance_einvoice::VIEW,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let no_view_post_retry = crate::commit_write_operation(
        db,
        services,
        &manager,
        "finance.einvoice.posting.retry",
        &json!({"company_id": COMPANY, "document_id": agent_retry}),
    )
    .await;
    let no_view_rev_retry = crate::commit_write_operation(
        db,
        services,
        &manager,
        "finance.einvoice.reversal.retry",
        &json!({"company_id": COMPANY, "document_id": id}),
    )
    .await;
    let no_view_consolidate = if window.until <= now && now < window.closes_at {
        Some(
            crate::commit_write_operation(
                db,
                services,
                &manager,
                "finance.einvoice.consolidation.issue",
                &json!({
                    "company_id": COMPANY,
                    "month": month.strftime("%Y-%m").to_string(),
                    "code_number": "NE6-NO-VIEW",
                    "document_ids": [agent_retry],
                }),
            )
            .await,
        )
    } else {
        None
    };
    grants
        .set_direct(db, &admin, 1, bilibi_finance_einvoice::VIEW, None)
        .await?;
    for attempt in [
        Some(no_view_post_retry),
        Some(no_view_rev_retry),
        no_view_consolidate,
    ]
    .into_iter()
    .flatten()
    {
        assert!(
            matches!(
                attempt
                    .as_ref()
                    .err()
                    .and_then(|e| e.downcast_ref::<bilibi_agent_api::Error>()),
                Some(bilibi_agent_api::Error::NotFound)
            ),
            "expected NotFound without einvoice.view, got {attempt:?}"
        );
    }
    for (op, payload) in [
        (
            "finance.einvoice.posting.retry",
            json!({"company_id": COMPANY, "document_id": 999_999}),
        ),
        (
            "finance.einvoice.reversal.retry",
            json!({"company_id": COMPANY, "document_id": 999_999}),
        ),
        (
            "finance.einvoice.consolidation.issue",
            json!({"company_id": COMPANY, "month": "2026-09", "code_number": "NE6-NONE", "document_ids": [999_999]}),
        ),
    ] {
        let missing = crate::commit_write_operation(db, services, &manager, op, &payload).await;
        assert!(
            matches!(
                missing
                    .as_ref()
                    .err()
                    .and_then(|e| e.downcast_ref::<bilibi_agent_api::Error>()),
                Some(bilibi_agent_api::Error::NotFound | bilibi_agent_api::Error::InvalidInput(_))
            ),
            "expected clean refusal for {op}, got {missing:?}"
        );
    }
    println!("NE6: a posting account is chosen in place; an unknown code and a withdrawn grant change nothing");
    println!("NE6: read-only controls withheld; setup refusal and stale manage grant passed");
    if std::env::args().any(|a| a == "--serve") {
        let bind = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:4396".into());
        println!("NE6 browser app ready; authority remains local; manager/viewer fixture accounts");
        axum::serve(
            tokio::net::TcpListener::bind(bind).await?,
            bilibi_web::staff_router(app),
        )
        .await?;
    }
    Ok(())
}
