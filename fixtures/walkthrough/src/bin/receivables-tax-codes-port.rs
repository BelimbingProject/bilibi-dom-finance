//! Live PostgreSQL 18 proof for `finance/receivables.tax_codes` contributed to
//! `base/ports.tax_codes` (BelimbingProject/bilibi-dom-commerce#41 Step 2).
//!
//! Runs on a 1-slot connection pool (`size: 1`) and proves:
//! 1. `Ports::tax_codes_available()` is `true` when Finance is mounted.
//! 2. A non-Finance user (zero Finance capabilities; refused by
//!    `Receivables::list_tax_codes`) reads active company tax codes via
//!    `Ports::tax_codes` in ascending `code` order with exact `(code, rate, name)`.
//! 3. Inactive/archived tax codes are excluded, including after live deactivation.
//! 4. Company isolation: Company 2 returns only Company 2's active tax codes
//!    (never Company 1's), and a company with none returns `Ok(Some(vec![]))`.
//! 5. Tenant isolation: another tenant's `Scope` with Company 1 or Company 2
//!    returns `Ok(Some(vec![]))`.
//! 6. Invalid company IDs (`<= 0`) return `Err(Error::Invalid)`.
//! 7. ADR 38: calling `Ports::tax_codes` inside an open `MutationTransaction`
//!    and a plain `Transaction` on a 1-slot pool succeeds without deadlocking.
use bilibi_database::{Error, MutationBoundary};
use bilibi_database_pool::{pool_with, PoolLimits};
use bilibi_finance_ledger::{AccountType, Ledger, NewAccount, NewBook};
use bilibi_finance_receivables::{ReceivableError, Receivables};
use bilibi_finance_walkthrough_fixture::{install, services, sign_in, CURRENCY, MINOR_UNITS};
use bilibi_ports::{Decimal, Ports, TaxCode, SERVICE as PORTS_SERVICE};
use serde_json::json;
use std::{str::FromStr, time::Duration};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

const COMPANY_1: i64 = 1;
const COMPANY_2: i64 = 2;
const COMPANY_3: i64 = 3;

#[tokio::main]
async fn main() -> Outcome<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();

    let url = std::env::var("DATABASE_URL")?;
    // Pool size 1 proves ADR 38: calling `Ports::tax_codes` inside an open
    // transaction on the single pool slot never requests a second connection.
    let pool = pool_with(
        &url,
        PoolLimits {
            size: 1,
            wait: Duration::from_secs(2),
            independent: 1,
        },
    )?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let services = services(&pool, &modules)?;
    let installed = install(db, &services).await?;

    let ports = services.get::<Ports>(PORTS_SERVICE)?;
    assert!(
        ports.tax_codes_available(),
        "finance/receivables must contribute base/ports.tax_codes"
    );
    println!("PASS boot: Ports::tax_codes_available() == true");

    // Add a tenant-1 user with ZERO Finance roles or capabilities.
    db.get()
        .await?
        .batch_execute(
            "INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES \
               (60,1,'person_60','Sales Only','human','sales-only@example.test') \
             ON CONFLICT DO NOTHING; \
             INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title) VALUES \
               (60,1,60,1,'Sales') ON CONFLICT DO NOTHING; \
             INSERT INTO user_identities(kind,email,password_hash,last_tenant_id) \
               SELECT 'staff','sales-only@example.test',i.password_hash,1 \
               FROM users u JOIN user_identities i ON i.id=u.identity_id WHERE u.id=1 \
               ON CONFLICT DO NOTHING; \
             INSERT INTO users(id,tenant_id,name,identity_id,person_id) \
               SELECT 60,1,'Sales Only',id,60 FROM user_identities \
               WHERE kind='staff' AND lower(email)='sales-only@example.test' \
               ON CONFLICT DO NOTHING; \
             INSERT INTO user_desks(tenant_id,user_id,company_id) \
               VALUES (1,60,1) ON CONFLICT DO NOTHING; \
             SELECT setval(pg_get_serial_sequence('persons','id'),(SELECT max(id) FROM persons)); \
             SELECT setval(pg_get_serial_sequence('person_affiliations','id'),(SELECT max(id) FROM person_affiliations)); \
             SELECT setval(pg_get_serial_sequence('users','id'),(SELECT max(id) FROM users));",
        )
        .await?;

    let manager = sign_in(db, &services, 1, 1).await?;
    let non_finance = sign_in(db, &services, 1, 60).await?;
    let other_tenant = sign_in(db, &services, 2, 5).await?;

    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let ar = services.get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;

    // Confirm `non_finance` holds zero Finance capabilities.
    assert!(
        matches!(
            ar.list_tax_codes(db, &non_finance, COMPANY_1).await,
            Err(ReceivableError::Unauthorized)
        ),
        "non-Finance user must be refused by Receivables::list_tax_codes"
    );

    // Company 1 has no tax codes yet: mounted provider returns Some(vec![]).
    {
        let client = db.get().await?;
        assert_eq!(
            ports.tax_codes(&**client, &non_finance, COMPANY_1).await?,
            Some(vec![])
        );
    }
    println!("PASS empty: mounted provider returns Ok(Some([])) before codes exist");

    // Set up Company 1 tax codes (active + inactive) via Receivables facade.
    let c1_tax_account = installed
        .accounts
        .iter()
        .find(|a| a.code == "2100")
        .expect("Company 1 tax liability account 2100")
        .id;
    ar.create_tax_code(
        db,
        &manager,
        COMPANY_1,
        &json!({
            "code": "ZR",
            "name": "Zero Rated",
            "rate": "0",
            "account_id": c1_tax_account,
        }),
    )
    .await?;
    let sr = ar
        .create_tax_code(
            db,
            &manager,
            COMPANY_1,
            &json!({
                "code": "SR",
                "name": "Standard Rated",
                "rate": "6",
                "account_id": c1_tax_account,
            }),
        )
        .await?;
    ar.create_tax_code(
        db,
        &manager,
        COMPANY_1,
        &json!({
            "code": "SST8",
            "name": "Service Tax 8.5%",
            "rate": "8.5",
            "account_id": c1_tax_account,
        }),
    )
    .await?;
    let old = ar
        .create_tax_code(
            db,
            &manager,
            COMPANY_1,
            &json!({
                "code": "OLD",
                "name": "Retired Tax",
                "rate": "10",
                "account_id": c1_tax_account,
            }),
        )
        .await?;
    ar.update_tax_code(db, &manager, COMPANY_1, old.id, &json!({"active": false}))
        .await?;

    // Open Company 2's book + tax liability account and add its own tax codes.
    bilibi_finance_walkthrough_fixture::open_book_alone(&ledger, db,
            &manager,
            COMPANY_2,
            &NewBook {
                currency_code: CURRENCY.into(),
                minor_units: MINOR_UNITS,
            },
        )
        .await?;
    let c2_tax_account = ledger
        .create_account(
            db,
            &manager,
            COMPANY_2,
            &NewAccount::new("2100", "Tax payable", AccountType::Liability),
        )
        .await?
        .id;
    ar.create_tax_code(
        db,
        &manager,
        COMPANY_2,
        &json!({
            "code": "SST10",
            "name": "Sales Tax 10%",
            "rate": "10",
            "account_id": c2_tax_account,
        }),
    )
    .await?;
    ar.create_tax_code(
        db,
        &manager,
        COMPANY_2,
        &json!({
            "code": "EXEMPT",
            "name": "Exempt Supply",
            "rate": "0",
            "account_id": c2_tax_account,
        }),
    )
    .await?;
    let disc = ar
        .create_tax_code(
            db,
            &manager,
            COMPANY_2,
            &json!({
                "code": "DISC",
                "name": "Discontinued Tax",
                "rate": "5",
                "account_id": c2_tax_account,
            }),
        )
        .await?;
    ar.update_tax_code(db, &manager, COMPANY_2, disc.id, &json!({"active": false}))
        .await?;

    let expected_c1 = vec![
        TaxCode {
            code: "SR".into(),
            rate: Decimal::from(6),
            name: "Standard Rated".into(),
        },
        TaxCode {
            code: "SST8".into(),
            rate: Decimal::from_str("8.5")?,
            name: "Service Tax 8.5%".into(),
        },
        TaxCode {
            code: "ZR".into(),
            rate: Decimal::ZERO,
            name: "Zero Rated".into(),
        },
    ];
    let expected_c2 = vec![
        TaxCode {
            code: "EXEMPT".into(),
            rate: Decimal::ZERO,
            name: "Exempt Supply".into(),
        },
        TaxCode {
            code: "SST10".into(),
            rate: Decimal::from(10),
            name: "Sales Tax 10%".into(),
        },
    ];

    // (a) Non-Finance user reads active Company 1 tax codes in ascending code order,
    //     and (b) inactive codes are excluded.
    {
        let client = db.get().await?;
        let c1_codes = ports
            .tax_codes(&**client, &non_finance, COMPANY_1)
            .await?
            .expect("provider is mounted");
        assert_eq!(c1_codes, expected_c1);
        assert!(
            !c1_codes.iter().any(|c| c.code == "OLD"),
            "inactive tax code must be excluded"
        );
    }
    println!("PASS non-Finance & ordering: active Company 1 codes returned in ascending code order; inactive excluded");

    // Prove live deactivation/reactivation is reflected immediately.
    ar.update_tax_code(db, &manager, COMPANY_1, sr.id, &json!({"active": false}))
        .await?;
    {
        let client = db.get().await?;
        let after_deactivate = ports
            .tax_codes(&**client, &non_finance, COMPANY_1)
            .await?
            .expect("provider is mounted");
        let codes: Vec<&str> = after_deactivate.iter().map(|c| c.code.as_str()).collect();
        assert_eq!(codes, vec!["SST8", "ZR"]);
    }
    ar.update_tax_code(db, &manager, COMPANY_1, sr.id, &json!({"active": true}))
        .await?;
    println!("PASS inactive exclusion: live deactivation and reactivation reflected immediately");

    // (c) Company isolation: Company 2 returns only Company 2's active codes; Company 3 is empty.
    {
        let client = db.get().await?;
        let c2_codes = ports
            .tax_codes(&**client, &non_finance, COMPANY_2)
            .await?
            .expect("provider is mounted");
        assert_eq!(c2_codes, expected_c2);
        assert_eq!(
            ports.tax_codes(&**client, &non_finance, COMPANY_3).await?,
            Some(vec![])
        );
    }
    println!("PASS company isolation: Company 2 returns only its own active codes");

    // (d) Tenant isolation: tenant 2 with Company 1 or Company 2 sees empty vec.
    {
        let client = db.get().await?;
        assert_eq!(
            ports.tax_codes(&**client, &other_tenant, COMPANY_1).await?,
            Some(vec![])
        );
        assert_eq!(
            ports.tax_codes(&**client, &other_tenant, COMPANY_2).await?,
            Some(vec![])
        );
        assert!(matches!(
            ports.tax_codes(&**client, &non_finance, 0).await,
            Err(Error::Invalid)
        ));
        assert!(matches!(
            ports.tax_codes(&**client, &non_finance, -1).await,
            Err(Error::Invalid)
        ));
    }
    println!(
        "PASS tenant isolation & validation: cross-tenant sees empty; company_id <= 0 refused"
    );

    // (e) ADR 38 proof on 1-slot pool: calling inside MutationTransaction and
    //     plain Transaction succeeds without acquiring a second pool slot.
    {
        let client = db.get_mut().await?;
        let tx = boundary
            .begin(
                client,
                non_finance.mutation_context("walkthrough.tax_codes.tx"),
            )
            .await?;
        let via_mut_tx = ports
            .tax_codes(&tx, &non_finance, COMPANY_1)
            .await?
            .expect("provider is mounted");
        let via_sql_tx = ports
            .tax_codes(tx.sql(), &non_finance, COMPANY_1)
            .await?
            .expect("provider is mounted");
        assert_eq!(via_mut_tx, expected_c1);
        assert_eq!(via_sql_tx, expected_c1);
        tx.rollback().await?;

        let raw_tx = client.transaction().await?;
        let via_raw_tx = ports
            .tax_codes(&raw_tx, &non_finance, COMPANY_2)
            .await?
            .expect("provider is mounted");
        assert_eq!(via_raw_tx, expected_c2);
        raw_tx.rollback().await?;
    }
    println!("PASS ADR 38 transaction client: 1-slot pool succeeds inside MutationTransaction and Transaction without deadlock");

    Ok(())
}
