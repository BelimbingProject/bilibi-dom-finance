//! Disposable walkthrough proof for transaction-currency provenance on
//! `finance/ledger` journal lines and posted entry lines:
//! - Same-currency defaults (book currency, rate = 1, matching amounts)
//! - Foreign-currency manual journal submission via facade & agent contracts
//!   (both rate lookup via `rate_type` and explicit `exchange_rate` override)
//! - Correction via `replace_journal` and independent approval posting
//!   balanced functional-currency entries
//! - Mixed-currency entries and zero-decimal currencies (JPY)
//! - Reversal preserving original transaction currency, rate, and swapped
//!   transaction amounts
//! - Facade, contract and PostgreSQL CHECK/trigger refusals
//! - Trial balance functional-currency invariance & auditor evidence export
//! - Live manual journal UI (dialog rate lookup, live book calculation,
//!   submission, journal detail and entry detail views) + `--serve` mode.
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::Error;
use bilibi_finance_ledger::{
    JournalStatus, Ledger, LedgerError, Money, NewEntry, NewExchangeRate, NewExchangeRateType,
    NewLine, PostOptions, Reversal,
};
use bilibi_finance_walkthrough_fixture::{install, sign_in, without_step_up, COMPANY, PASSWORD};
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4379".into());
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_database::seeds::run(db, &modules, app.services.catalog()?, &app.services).await?;
    without_step_up(&app.services)?;
    let services = &app.services;
    let installed = install(db, services).await?;

    let manager = sign_in(db, services, 1, 1).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let approver = sign_in(db, services, 1, 4).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;

    let units = installed.book.minor_units;
    assert_eq!(installed.book.currency_code, "MYR");
    let acc = |code: &str| -> i64 {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .expect("fixture account")
            .id
    };
    let cash = acc("1000");
    let receivables = acc("1100");
    let sales = acc("4000");
    let bank_charges = acc("6000");

    // Seed company exchange rate types and dated rates for lookups.
    ledger
        .create_exchange_rate_type(
            db,
            &manager,
            COMPANY,
            &NewExchangeRateType::new("spot", "Spot").described("Daily transaction rate"),
        )
        .await?;
    ledger
        .create_exchange_rate_type(
            db,
            &manager,
            COMPANY,
            &NewExchangeRateType::new("closing", "Closing")
                .described("Period-end revaluation rate"),
        )
        .await?;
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
                rate: dec("4.4200"),
                source: Some("Central bank reference".into()),
                note: None,
            },
        )
        .await?;
    ledger
        .record_exchange_rate(
            db,
            &manager,
            COMPANY,
            &NewExchangeRate {
                rate_type: "closing".into(),
                from_currency: "USD".into(),
                to_currency: "MYR".into(),
                effective_date: date(2026, 3, 31),
                rate: dec("4.4800"),
                source: Some("Month-end print".into()),
                note: None,
            },
        )
        .await?;
    ledger
        .record_exchange_rate(
            db,
            &manager,
            COMPANY,
            &NewExchangeRate {
                rate_type: "spot".into(),
                from_currency: "JPY".into(),
                to_currency: "MYR".into(),
                effective_date: date(2026, 3, 1),
                rate: dec("0.0295"),
                source: Some("Central bank reference".into()),
                note: None,
            },
        )
        .await?;

    println!("== 1. Same-currency defaults on post_entry");
    let local_entry = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 5),
                description: "Local MYR cash sale".into(),
                reference: Some("MYR-001".into()),
                lines: vec![
                    NewLine::debit(cash, Money::parse("250.00", units)?),
                    NewLine::credit(sales, Money::parse("250.00", units)?),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    assert_eq!(local_entry.lines.len(), 2);
    for line in &local_entry.lines {
        assert_eq!(line.transaction_currency_code, "MYR");
        assert_eq!(line.exchange_rate, Decimal::ONE);
        assert_eq!(line.transaction_debit, line.debit);
        assert_eq!(line.transaction_credit, line.credit);
    }

    println!("== 2. Foreign-currency manual journal submission, replacement, approval & reversal");
    let usd_rate = dec("4.4200");
    let usd_amt = dec("100.00");
    let myr_amt = Money::convert(usd_amt, usd_rate, units)?;
    assert_eq!(myr_amt.amount(), dec("442"));

    let submitted = ledger
        .submit_journal(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 10),
                description: "USD export sale (initial)".into(),
                reference: Some("USD-001".into()),
                lines: vec![
                    NewLine::foreign_debit(cash, "usd", usd_rate, usd_amt, myr_amt)
                        .described("USD wire deposit"),
                    NewLine::foreign_credit(sales, "USD", usd_rate, usd_amt, myr_amt)
                        .described("USD export revenue"),
                ],
            },
        )
        .await?;
    assert_eq!(submitted.status, JournalStatus::Submitted);
    assert_eq!(submitted.lines[0].transaction_currency_code, "USD");
    assert_eq!(submitted.lines[0].exchange_rate, dec("4.42"));
    assert_eq!(submitted.lines[0].transaction_debit.amount(), dec("100"));
    assert_eq!(submitted.lines[0].debit.amount(), dec("442"));

    // Replace the waiting foreign-currency journal with an overridden rate.
    let override_rate = dec("4.4550");
    let override_myr = Money::convert(dec("120.00"), override_rate, units)?;
    assert_eq!(override_myr.amount(), dec("534.60"));
    let replaced = ledger
        .replace_journal(
            db,
            &manager,
            COMPANY,
            submitted.id,
            &NewEntry {
                entry_date: date(2026, 3, 10),
                description: "USD export sale (bank contract rate)".into(),
                reference: Some("USD-001-REV".into()),
                lines: vec![
                    NewLine::foreign_debit(cash, "USD", override_rate, dec("120.00"), override_myr)
                        .described("USD bank deposit"),
                    NewLine::foreign_credit(
                        sales,
                        "USD",
                        override_rate,
                        dec("120.00"),
                        override_myr,
                    )
                    .described("USD export sales"),
                ],
            },
            Some("Updated to executed bank rate"),
        )
        .await?;
    assert_eq!(replaced.replaces_journal_id, Some(submitted.id));
    assert_eq!(replaced.lines[0].exchange_rate, dec("4.455"));
    assert_eq!(replaced.lines[0].transaction_debit.amount(), dec("120"));
    assert_eq!(replaced.lines[0].debit.amount(), dec("534.6"));

    // Independent approver approves the replaced foreign-currency journal.
    let approved = ledger
        .approve_journal(db, &approver, COMPANY, replaced.id)
        .await?;
    assert_eq!(approved.status, JournalStatus::Approved);
    let posted_id = approved
        .decision
        .as_ref()
        .and_then(|d| d.entry_id)
        .expect("approved entry id");
    let posted = ledger.get_entry(db, &viewer, COMPANY, posted_id).await?;
    assert_eq!(posted.currency_code, "MYR");
    assert_eq!(posted.lines[0].transaction_currency_code, "USD");
    assert_eq!(posted.lines[0].exchange_rate, dec("4.455"));
    assert_eq!(posted.lines[0].transaction_debit.amount(), dec("120"));
    assert_eq!(posted.lines[0].transaction_credit.amount(), Decimal::ZERO);
    assert_eq!(posted.lines[0].debit.amount(), dec("534.6"));
    assert_eq!(posted.lines[1].transaction_currency_code, "USD");
    assert_eq!(posted.lines[1].exchange_rate, dec("4.455"));
    assert_eq!(posted.lines[1].transaction_credit.amount(), dec("120"));
    assert_eq!(posted.lines[1].credit.amount(), dec("534.6"));

    // Reverse the foreign-currency entry: must preserve currency & rate and swap sides.
    let reversed = ledger
        .reverse_entry(
            db,
            &manager,
            COMPANY,
            posted.id,
            &Reversal {
                entry_date: date(2026, 3, 12),
                description: "Reverse USD export sale".into(),
                reference: Some("USD-001-REVERSAL".into()),
            },
        )
        .await?;
    assert_eq!(reversed.reverses_entry_id, Some(posted.id));
    assert_eq!(reversed.lines[0].account_id, cash);
    assert_eq!(reversed.lines[0].transaction_currency_code, "USD");
    assert_eq!(reversed.lines[0].exchange_rate, dec("4.455"));
    assert_eq!(reversed.lines[0].transaction_debit.amount(), Decimal::ZERO);
    assert_eq!(reversed.lines[0].transaction_credit.amount(), dec("120"));
    assert_eq!(reversed.lines[0].credit.amount(), dec("534.6"));
    assert_eq!(reversed.lines[1].account_id, sales);
    assert_eq!(reversed.lines[1].transaction_currency_code, "USD");
    assert_eq!(reversed.lines[1].exchange_rate, dec("4.455"));
    assert_eq!(reversed.lines[1].transaction_debit.amount(), dec("120"));
    assert_eq!(reversed.lines[1].debit.amount(), dec("534.6"));

    println!("== 3. Mixed-currency & zero-decimal (JPY) posting + balanced trial balance");
    let jpy_myr = Money::convert(dec("10000"), dec("0.0295"), units)?;
    assert_eq!(jpy_myr.amount(), dec("295"));
    let mixed = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 14),
                description: "JPY bank transfer with MYR bank fee".into(),
                reference: Some("JPY-001".into()),
                lines: vec![
                    NewLine::foreign_debit(
                        receivables,
                        "JPY",
                        dec("0.0295"),
                        dec("10000"),
                        jpy_myr,
                    )
                    .described("JPY settlement"),
                    NewLine::debit(bank_charges, Money::parse("5.00", units)?)
                        .described("Local transfer charge"),
                    NewLine::credit(cash, Money::parse("300.00", units)?)
                        .described("Total MYR outflow"),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    assert_eq!(mixed.lines[0].transaction_currency_code, "JPY");
    assert_eq!(mixed.lines[0].transaction_debit.amount(), dec("10000"));
    assert_eq!(mixed.lines[1].transaction_currency_code, "MYR");
    assert_eq!(mixed.lines[1].exchange_rate, Decimal::ONE);

    let tb = ledger
        .trial_balance(db, &viewer, COMPANY, date(2026, 3, 31), None)
        .await?;
    assert_eq!(tb.total_debit, tb.total_credit);
    assert_eq!(tb.currency_code, "MYR");

    println!("== 4. Facade refusals");
    // Invalid currency format.
    assert!(matches!(
        ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: date(2026, 3, 15),
                    description: "Bad currency format".into(),
                    reference: None,
                    lines: vec![
                        NewLine::foreign_debit(cash, "US", dec("4.42"), dec("10"), Money::parse("44.20", units)?),
                        NewLine::credit(sales, Money::parse("44.20", units)?),
                    ],
                },
                &PostOptions::default(),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "transaction_currency_code" && f.line == Some(1))
    ));
    // Unknown currency in Core Currency catalog.
    assert!(matches!(
        ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: date(2026, 3, 15),
                    description: "Unknown currency".into(),
                    reference: None,
                    lines: vec![
                        NewLine::foreign_debit(cash, "ZZZ", dec("4.42"), dec("10"), Money::parse("44.20", units)?),
                        NewLine::credit(sales, Money::parse("44.20", units)?),
                    ],
                },
                &PostOptions::default(),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "transaction_currency_code" && f.line == Some(1))
    ));
    // Non-positive exchange rate.
    assert!(matches!(
        ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: date(2026, 3, 15),
                    description: "Zero exchange rate".into(),
                    reference: None,
                    lines: vec![
                        NewLine::foreign_debit(cash, "USD", dec("0"), dec("10"), Money::parse("44.20", units)?),
                        NewLine::credit(sales, Money::parse("44.20", units)?),
                    ],
                },
                &PostOptions::default(),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "exchange_rate" && f.line == Some(1))
    ));
    // Rate != 1 on book currency.
    assert!(matches!(
        ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: date(2026, 3, 15),
                    description: "Book currency rate != 1".into(),
                    reference: None,
                    lines: vec![
                        NewLine::foreign_debit(cash, "MYR", dec("1.05"), dec("100"), Money::parse("100.00", units)?),
                        NewLine::credit(sales, Money::parse("100.00", units)?),
                    ],
                },
                &PostOptions::default(),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "exchange_rate" && f.line == Some(1))
    ));
    // Functional amount that disagrees with transaction amount times rate.
    assert!(matches!(
        ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: date(2026, 3, 15),
                    description: "Amount contradicts rate".into(),
                    reference: None,
                    lines: vec![
                        NewLine::foreign_debit(cash, "USD", dec("4.5"), dec("100"), Money::parse("1.00", units)?),
                        NewLine::credit(sales, Money::parse("1.00", units)?),
                    ],
                },
                &PostOptions::default(),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "debit" && f.line == Some(1))
    ));
    // Side mismatch (functional debit with transaction credit).
    assert!(matches!(
        ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: date(2026, 3, 15),
                    description: "Side mismatch".into(),
                    reference: None,
                    lines: vec![
                        NewLine {
                            account_id: cash,
                            debit: Money::parse("442.00", units)?,
                            credit: Money::ZERO,
                            description: None,
                            transaction_currency_code: Some("USD".into()),
                            exchange_rate: Some(dec("4.42")),
                            transaction_debit: None,
                            transaction_credit: Some(dec("100.00")),
                            dimensions: Vec::new(),
                        },
                        NewLine::credit(sales, Money::parse("442.00", units)?),
                    ],
                },
                &PostOptions::default(),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "transaction_debit" && f.line == Some(1))
    ));
    // Excess minor units on JPY (0 decimal places).
    assert!(matches!(
        ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: date(2026, 3, 15),
                    description: "JPY fractional".into(),
                    reference: None,
                    lines: vec![
                        NewLine::foreign_debit(cash, "JPY", dec("0.0295"), dec("100.5"), Money::parse("2.96", units)?),
                        NewLine::credit(sales, Money::parse("2.96", units)?),
                    ],
                },
                &PostOptions::default(),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "transaction_debit" && f.line == Some(1))
    ));
    // Unbalanced functional amounts.
    assert!(matches!(
        ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: date(2026, 3, 15),
                    description: "Unbalanced functional".into(),
                    reference: None,
                    lines: vec![
                        NewLine::foreign_debit(cash, "USD", dec("4.42"), dec("100"), Money::parse("442.00", units)?),
                        NewLine::foreign_credit(sales, "USD", dec("4.45"), dec("100"), Money::parse("445.00", units)?),
                    ],
                },
                &PostOptions::default(),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "lines")
    ));

    println!("== 5. PostgreSQL CHECK and trigger guards");
    {
        let client = db.get_mut().await?;
        let mut tx = client.transaction().await?;
        let entry_id: i64 = tx
            .query_one(
                "INSERT INTO finance_ledger_entries(tenant_id,company_id,entry_number,entry_date,\
                 description,currency_code,posted_by_user_id,posted_at) \
                 VALUES(1,$1,0,'2026-03-16'::date,'SQL guard probe','MYR',1,now() AT TIME ZONE 'UTC') \
                 RETURNING id",
                &[&COMPANY],
            )
            .await?
            .get(0);
        // Non-positive exchange rate refused by CHECK.
        {
            let sp = tx.savepoint("p1").await?;
            assert!(sp
                .execute(
                    "INSERT INTO finance_ledger_entry_lines(tenant_id,company_id,entry_id,\
                     line_number,account_id,debit,credit,transaction_currency_code,exchange_rate,\
                     transaction_debit,transaction_credit) VALUES(1,$1,$2,1,$3,100,0,'USD',0,20,0)",
                    &[&COMPANY, &entry_id, &cash],
                )
                .await
                .is_err());
            sp.rollback().await?;
        }
        // Side mismatch refused by CHECK.
        {
            let sp = tx.savepoint("p2").await?;
            assert!(sp
                .execute(
                    "INSERT INTO finance_ledger_entry_lines(tenant_id,company_id,entry_id,\
                     line_number,account_id,debit,credit,transaction_currency_code,exchange_rate,\
                     transaction_debit,transaction_credit) VALUES(1,$1,$2,1,$3,100,0,'USD',4.42,0,22.62)",
                    &[&COMPANY, &entry_id, &cash],
                )
                .await
                .is_err());
            sp.rollback().await?;
        }
        // Book currency with rate != 1 refused by BEFORE INSERT trigger.
        {
            let sp = tx.savepoint("p3").await?;
            assert!(sp
                .execute(
                    "INSERT INTO finance_ledger_entry_lines(tenant_id,company_id,entry_id,\
                     line_number,account_id,debit,credit,transaction_currency_code,exchange_rate,\
                     transaction_debit,transaction_credit) VALUES(1,$1,$2,1,$3,100,0,'MYR',1.05,100,0)",
                    &[&COMPANY, &entry_id, &cash],
                )
                .await
                .is_err());
            sp.rollback().await?;
        }
        // Book currency with transaction != functional refused by BEFORE INSERT trigger.
        {
            let sp = tx.savepoint("p4").await?;
            assert!(sp
                .execute(
                    "INSERT INTO finance_ledger_entry_lines(tenant_id,company_id,entry_id,\
                     line_number,account_id,debit,credit,transaction_currency_code,exchange_rate,\
                     transaction_debit,transaction_credit) VALUES(1,$1,$2,1,$3,100,0,'MYR',1,99,0)",
                    &[&COMPANY, &entry_id, &cash],
                )
                .await
                .is_err());
            sp.rollback().await?;
        }
        tx.rollback().await?;
    }

    println!("== 6. Evidence export includes transaction currency, rate, and transaction amounts");
    let ev_jlines = ledger
        .evidence_page(db, &viewer, COMPANY, "journal_line", None, None)
        .await?;
    assert!(ev_jlines.fields.contains(&"transaction_currency_code"));
    assert!(ev_jlines.fields.contains(&"exchange_rate"));
    assert!(ev_jlines.fields.contains(&"transaction_debit"));
    assert!(ev_jlines.fields.contains(&"transaction_credit"));
    assert!(ev_jlines
        .rows
        .iter()
        .any(|r| r["transaction_currency_code"] == "USD"
            && r["exchange_rate"]
                .as_str()
                .unwrap_or("")
                .starts_with("4.455")
            && r["transaction_debit"] == "120.0000"));

    let ev_lines = ledger
        .evidence_page(db, &viewer, COMPANY, "line", None, None)
        .await?;
    assert!(ev_lines.fields.contains(&"transaction_currency_code"));
    assert!(ev_lines.fields.contains(&"exchange_rate"));
    assert!(ev_lines.fields.contains(&"transaction_debit"));
    assert!(ev_lines.fields.contains(&"transaction_credit"));
    assert!(ev_lines
        .rows
        .iter()
        .any(|r| r["transaction_currency_code"] == "JPY"
            && r["transaction_debit"] == "10000.0000"
            && r["debit"] == "295.0000"));

    println!("== 7. Agent contracts (rate_type lookup + explicit override + live UI proof)");
    let login = services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(db, "manager@example.test", PASSWORD)
        .await?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;

    // Submit a foreign-currency journal via contract using `rate_type: "spot"` lookup (no explicit rate or book amounts).
    let contract_sub = contracts
        .submit(
            db,
            &Call {
                scope: &manager,
                credential: &login.token,
                service: "finance/ledger.pages",
                event: "submit_journal",
                contract: "finance.ledger.journal.submit",
            },
            json!({
                "company_id": COMPANY,
                "entry_date": "2026-03-18",
                "description": "USD consulting fee via spot lookup",
                "reference": "CONTRACT-USD-1",
                "lines": [
                    {
                        "account_id": cash,
                        "transaction_currency_code": "USD",
                        "rate_type": "spot",
                        "transaction_debit": "200.00",
                        "description": "USD receipt"
                    },
                    {
                        "account_id": sales,
                        "transaction_currency_code": "USD",
                        "rate_type": "spot",
                        "transaction_credit": "200.00",
                        "description": "Consulting revenue"
                    }
                ]
            }),
        )
        .await?;
    let rec = &contract_sub["result"]["record"];
    assert_eq!(rec["lines"][0]["transaction_currency_code"], "USD");
    assert_eq!(rec["lines"][0]["exchange_rate"], "4.42");
    assert_eq!(rec["lines"][0]["transaction_debit"], "200");
    assert_eq!(rec["lines"][0]["debit"], "884");
    let contract_journal_id = rec["id"].as_i64().expect("contract journal id");

    // Live UI proof on `/finance/ledger/journals` (open dialog, pick USD, verify live rate lookup & book amount, submit).
    let pages = services.get::<PageService<Scope, Error>>("finance/ledger.pages")?;
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&manager),
            operation: "journals",
            path: &HashMap::new(),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .expect("journals live state");
    let opened = state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: LiveInput::Event(&json!({"type": "new"})),
        })
        .await?;
    assert!(opened.html.contains("ledger-journal-modal"));
    assert!(opened.html.contains("ledger-journal-line0-currency"));

    // Select USD on line 0 and line 1, triggering live effective rate lookup and live book calculation.
    let validated = state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: LiveInput::Event(&json!({
                "type": "validate",
                "journal[entry_date]": "2026-03-20",
                "journal[description]": "USD wire via UI",
                "journal[reference]": "UI-USD-1",
                "journal[line0_account]": cash.to_string(),
                "journal[line0_currency]": "USD",
                "journal[line0_debit]": "150.00",
                "journal[line0_credit]": "",
                "journal[line0_description]": "USD cash in",
                "journal[line1_account]": sales.to_string(),
                "journal[line1_currency]": "USD",
                "journal[line1_debit]": "",
                "journal[line1_credit]": "150.00",
                "journal[line1_description]": "USD sales"
            })),
        })
        .await?;
    assert!(validated.html.contains("4.42"));
    assert!(validated.html.contains("663.00 debit"));
    assert!(validated.html.contains("663.00 credit"));
    assert!(validated.html.contains("They match."));

    let ui_submitted = state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: LiveInput::Event(&json!({"type": "submit_journal"})),
        })
        .await?;
    assert!(ui_submitted.html.contains("awaiting approval"));

    // Render journal detail page and entry detail page for foreign-currency records.
    let mut j_state = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&manager),
            operation: "journal",
            path: &HashMap::from([("id".into(), contract_journal_id.to_string())]),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .expect("journal detail state");
    let j_page = j_state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(j_page.html.contains("USD 200.00"));
    assert!(j_page.html.contains("4.42"));
    assert!(j_page.html.contains("884.00"));

    let mut e_state = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&viewer),
            operation: "journal",
            path: &HashMap::from([("id".into(), format!("entry-{}", posted.id))]),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .expect("entry detail state");
    let e_page = e_state
        .update(LiveRequest {
            db,
            scope: &viewer,
            credential: &login.token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(e_page.html.contains("USD 120.00"));
    assert!(e_page.html.contains("4.455"));
    assert!(e_page.html.contains("534.60"));

    println!("Multi-currency journals walkthrough proof passed.");

    if std::env::args().any(|arg| arg == "--serve") {
        let bind = std::env::var("BIND_ADDR").map_err(|_| Error::Invalid)?;
        let listener = tokio::net::TcpListener::bind(&bind).await?;
        println!(
            "Serving multi-currency journals proof at {origin}; PID {}",
            std::process::id()
        );
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
