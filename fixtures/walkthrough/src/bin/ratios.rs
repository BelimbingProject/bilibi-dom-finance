//! Disposable walkthrough proof for the report ratio block in
//! `finance/reports`: SBG's starting ratio set, dated share counts, calculated
//! columns, a zero divisor and the settings page, read as a first-time Finance
//! person.
use bilibi_database::{Error, MutationBoundary};
use bilibi_finance_ledger::{
    AccountType, Ledger, MinorUnits, Money, NewAccount, NewEntry, NewFiscalYear, NewLine,
    PostOptions, SERVICE as LEDGER,
};
use bilibi_finance_walkthrough_fixture::{
    commit_write_operation, give_desk, install, session_token,
};
use bilibi_tenancy::{Authentication, Scope};
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::civil::{date, Date};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

const COMPANY: i64 = 1;
const COMPARATIVES: &str = "finance.reports.comparatives.get";
const RATIOS_GET: &str = "finance.reports.ratios.get";
const RATIOS_SET: &str = "finance.reports.ratios.set";
const SHARES_SET: &str = "finance.reports.share_counts.set";

fn units() -> MinorUnits {
    MinorUnits::new(2).expect("two decimal places")
}

fn money(amount: i64) -> Outcome<Money> {
    Ok(Money::new(Decimal::from(amount), units())?)
}

async fn post(
    db: &mut bilibi_database::Db,
    ledger: &Ledger,
    scope: &Scope,
    day: Date,
    description: &str,
    lines: Vec<NewLine>,
) -> Outcome<()> {
    ledger
        .post_entry(
            db,
            scope,
            COMPANY,
            &NewEntry {
                entry_date: day,
                description: description.into(),
                reference: None,
                lines,
            },
            &PostOptions::default(),
        )
        .await?;
    Ok(())
}

async fn read_op(
    db: &mut bilibi_database::Db,
    services: &bilibi_module_registry::Services,
    scope: &Scope,
    key: &str,
    input: &Value,
) -> Outcome<Value> {
    let contracts =
        services.get::<bilibi_agent_api::page::PageContracts>(bilibi_agent_api::page::SERVICE)?;
    Ok(contracts.read(db, scope, key, input).await?)
}

/// One ratio row's cells, in column order, as the report shows them.
fn ratio(statement: &Value, name: &str) -> Vec<Option<String>> {
    statement["ratios"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("no ratio {name} in {statement}"))["values"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|value| match value {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
        .collect()
}

fn same(actual: &Option<String>, expected: &str) {
    let actual = actual.as_deref().unwrap_or("n/a");
    assert_eq!(
        Decimal::from_str_exact(actual.trim_end_matches('%'))
            .unwrap_or_else(|error| panic!("{actual:?}: {error}")),
        Decimal::from_str_exact(expected).expect("an expected amount"),
        "{actual} is not {expected}"
    );
}

fn plain(actual: &Option<String>) -> &str {
    actual.as_deref().unwrap_or("n/a")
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4385".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    let services = &app.services;
    install(db, services).await?;
    give_desk(db, 1, bilibi_finance_walkthrough_fixture::MANAGER, COMPANY).await?;
    let person = {
        let authentication = services.get::<Authentication>("base/tenancy.authentication")?;
        let client = db.get().await?;
        authentication
            .authenticate_session(
                &**client,
                1,
                bilibi_finance_walkthrough_fixture::MANAGER,
                None,
                Some(COMPANY),
                String::new(),
            )
            .await?
    };
    let token = session_token(&person);
    let ledger = services.get::<Ledger>(LEDGER)?;

    println!("== 1. A company whose chart carries the accounts SBG's ratios name");
    let mut accounts = HashMap::new();
    for (code, name, kind) in [
        ("15101000", "Inventory", AccountType::Asset),
        ("15201000", "Trade receivables", AccountType::Asset),
        ("15501000", "Cash at bank", AccountType::Asset),
        ("20101000", "Share capital", AccountType::Equity),
        ("30101000", "Trade payables", AccountType::Liability),
        ("30301000", "Borrowings", AccountType::Liability),
        ("35101000", "Long-term loans", AccountType::Liability),
        ("40101000", "Sales", AccountType::Income),
        ("40501000", "Cost of sales", AccountType::Expense),
        ("60101000", "Administrative expenses", AccountType::Expense),
        ("76101000", "Depreciation", AccountType::Expense),
    ] {
        let account = ledger
            .create_account(db, &person, COMPANY, &NewAccount::new(code, name, kind))
            .await?;
        accounts.insert(code, account.id);
    }
    if ledger
        .list_fiscal_years(db, &person, COMPANY)
        .await?
        .is_empty()
    {
        ledger
            .open_fiscal_year(
                db,
                &person,
                COMPANY,
                &NewFiscalYear {
                    start_date: Some(date(2026, 1, 1)),
                    end_date: None,
                },
            )
            .await?;
    }
    let id = |code: &str| accounts[code];

    println!("== 2. Two months of postings with known figures");
    for (day, description, debit, credit, amount) in [
        (
            date(2026, 1, 1),
            "Opening capital",
            "15501000",
            "20101000",
            100_000,
        ),
        (
            date(2026, 1, 5),
            "Inventory",
            "15101000",
            "15501000",
            50_000,
        ),
        (
            date(2026, 1, 10),
            "Sale January",
            "15201000",
            "40101000",
            40_000,
        ),
        (
            date(2026, 1, 12),
            "Cost of sales January",
            "40501000",
            "15101000",
            25_000,
        ),
        (
            date(2026, 1, 15),
            "Expenses January",
            "60101000",
            "15501000",
            5_000,
        ),
        (
            date(2026, 1, 20),
            "Depreciation January",
            "76101000",
            "30101000",
            2_000,
        ),
        (
            date(2026, 1, 25),
            "Borrowing",
            "15501000",
            "30301000",
            10_000,
        ),
        (
            date(2026, 2, 10),
            "Sale February",
            "15201000",
            "40101000",
            20_000,
        ),
        (
            date(2026, 2, 12),
            "Cost of sales February",
            "40501000",
            "15101000",
            10_000,
        ),
        (
            date(2026, 2, 15),
            "Expenses February",
            "60101000",
            "15501000",
            3_000,
        ),
        (
            date(2026, 2, 20),
            "Depreciation February",
            "76101000",
            "30101000",
            1_000,
        ),
        (date(2026, 2, 25), "Receipt", "15501000", "15201000", 15_000),
    ] {
        let amount = money(amount)?;
        post(
            db,
            &ledger,
            &person,
            day,
            description,
            vec![
                NewLine::debit(id(debit), amount),
                NewLine::credit(id(credit), amount),
            ],
        )
        .await?;
    }

    println!("== 3. SBG's starting set and two dated share counts");
    let starting = read_op(
        db,
        services,
        &person,
        RATIOS_GET,
        &json!({"company_id": COMPANY}),
    )
    .await?;
    let set = starting["result"]["starting_set"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(set.len(), 9, "{starting}");
    for expected in [
        "GP %",
        "Opex %",
        "EBITDA %",
        "EPS",
        "Current ratio",
        "Debtor days",
        "Creditor days",
        "Inventory days",
        "Gearing",
    ] {
        assert!(
            set.iter().any(|row| row["name"] == expected),
            "missing {expected}"
        );
    }
    let shares = json!([
        {"from": "2026-01-01", "shares": "1,000"},
        {"from": "2026-02-15", "shares": "2000"}
    ]);
    commit_write_operation(
        db,
        services,
        &person,
        SHARES_SET,
        &json!({"company_id": COMPANY, "share_counts": shares}),
    )
    .await?;
    commit_write_operation(
        db,
        services,
        &person,
        RATIOS_SET,
        &json!({"company_id": COMPANY, "ratios": set}),
    )
    .await?;

    // A small layout the mounted page can show: two months and the year to date.
    commit_write_operation(
        db,
        services,
        &person,
        "finance.reports.comparative_layout.save",
        &json!({
            "company_id": COMPANY,
            "name": "Two months",
            "report": "profit_and_loss",
            "columns": [
                {"kind":"actual","fiscal_offset":0,"period":"1","mode":"periodic"},
                {"kind":"actual","fiscal_offset":0,"period":"2","mode":"periodic"},
                {"kind":"actual","fiscal_offset":0,"period":"ytd","mode":"ytd"}
            ]
        }),
    )
    .await?;

    println!("== 4. Every shipped ratio in each column of a P&L layout");
    // January, February, year to date and a March with no revenue.
    let read = read_op(
        db,
        services,
        &person,
        COMPARATIVES,
        &json!({
            "company_id": COMPANY,
            "report": "profit_and_loss",
            "anchor": "2026-02-28",
            "columns": [
                {"kind":"actual","fiscal_offset":0,"period":"1","mode":"periodic"},
                {"kind":"actual","fiscal_offset":0,"period":"2","mode":"periodic"},
                {"kind":"actual","fiscal_offset":0,"period":"ytd","mode":"ytd"},
                {"kind":"actual","fiscal_offset":0,"period":"3","mode":"periodic"},
                {"kind":"difference","left":2,"right":1},
                {"kind":"percent","left":2,"right":1},
                {"kind":"average","source":3},
                {"kind":"actual","fiscal_offset":0,"period":"2","mode":"periodic"}
            ]
        }),
    )
    .await?;
    let statement = &read["result"]["statement"];
    let gp = ratio(statement, "GP %");
    // January: 15,000 / 40,000. February: 10,000 / 20,000. YTD: 25,000 / 60,000.
    same(&gp[0], "37.50");
    same(&gp[1], "50.00");
    same(&gp[2], "41.67");
    // March has no revenue: the divisor is zero, so the cell is the blank marker.
    assert_eq!(plain(&gp[3]), "n/a", "{gp:?}");
    // Difference and percent columns subtract the ratio's own figures.
    same(&gp[4], "12.50"); // 50.00 - 37.50
    same(&gp[5], "12.50");
    same(&gp[6], "41.67"); // an average month keeps the ratio
    same(&gp[7], "50.00"); // an actual column after calculated ones reads its own month
    let opex = ratio(statement, "Opex %");
    same(&opex[0], "17.50");
    same(&opex[1], "20.00");
    same(&opex[2], "18.33");
    let ebitda = ratio(statement, "EBITDA %");
    same(&ebitda[0], "25.00");
    same(&ebitda[1], "35.00");
    same(&ebitda[2], "28.33");
    let eps = ratio(statement, "EPS");
    same(&eps[0], "8.00"); // 8,000 / 1,000 shares
    same(&eps[1], "3.00"); // 6,000 / 2,000 shares from 15 February
    same(&eps[2], "7.00"); // 14,000 / 2,000
    same(&eps[6], "7.00"); // an average keeps the ratio

    println!("== 5. The balance-sheet ratios, from calendar days in the period");
    let read = read_op(
        db,
        services,
        &person,
        COMPARATIVES,
        &json!({
            "company_id": COMPANY,
            "report": "balance_sheet",
            "anchor": "2026-02-28",
            "columns": [
                {"kind":"actual","fiscal_offset":0,"period":"ytd","mode":"ytd"},
                {"kind":"actual","fiscal_offset":0,"period":"2","mode":"ytd"}
            ]
        }),
    )
    .await?;
    let sheet = &read["result"]["statement"];
    // 59 calendar days from 1 January to 28 February 2026.
    same(&ratio(sheet, "Current ratio")[0], "9.77"); // 127,000 / 13,000
    same(&ratio(sheet, "Debtor days")[0], "44"); // 45,000 / 60,000 × 59
    same(&ratio(sheet, "Creditor days")[0], "5"); // 3,000 / 35,000 × 59
    same(&ratio(sheet, "Inventory days")[0], "25"); // 15,000 / 35,000 × 59
    same(&ratio(sheet, "Gearing")[0], "0.09"); // 10,000 / 114,000
    same(&ratio(sheet, "Debtor days")[1], "63"); // 45,000 / February's 20,000 × 28

    println!("== 6. Finance edits the set: add, change and remove a row");
    let mut edited = set.clone();
    edited.retain(|row| row["name"] != "Gearing");
    let gp_row = edited
        .iter_mut()
        .find(|row| row["name"] == "GP %")
        .expect("GP");
    gp_row["name"] = json!("Gross margin %");
    edited.push(json!({
        "name": "Expense cover",
        "report": "profit_and_loss",
        "format": "ratio",
        "numerator": "net_income",
        "denominator": "60101000..79997000"
    }));
    commit_write_operation(
        db,
        services,
        &person,
        RATIOS_SET,
        &json!({"company_id": COMPANY, "ratios": edited}),
    )
    .await?;
    let kept = read_op(
        db,
        services,
        &person,
        RATIOS_GET,
        &json!({"company_id": COMPANY}),
    )
    .await?;
    let rows = kept["result"]["ratios"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(rows.len(), 9, "{kept}");
    assert!(rows.iter().all(|row| row["name"] != "Gearing"));
    assert!(rows.iter().any(|row| row["name"] == "Gross margin %"));

    println!("== 7. A bad formula is refused at its field");
    let contracts =
        services.get::<bilibi_agent_api::page::PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let refused = contracts
        .read(
            db,
            &person,
            COMPARATIVES,
            &json!({"company_id": COMPANY, "report": "profit_and_loss", "anchor": "2026-02-28",
                "columns": [{"kind":"actual","fiscal_offset":0,"period":"ytd","mode":"ytd"}]}),
        )
        .await;
    assert!(refused.is_ok(), "{refused:?}");
    // The setting's own validator refuses a malformed formula.
    let bad = json!([{"name":"Broken","report":"profit_and_loss","format":"percent",
        "numerator":"40101000..40301000 +","denominator":"40101000..40301000"}]);
    let answer = commit_write_operation(
        db,
        services,
        &person,
        RATIOS_SET,
        &json!({"company_id": COMPANY, "ratios": bad}),
    )
    .await;
    assert!(answer.is_err(), "a trailing sign must be refused");
    for formula in [
        "40101000..40301000 -40501000..59991000",
        "40101000..40301000- 40501000..59991000",
        "40101000..40301000-40501000..59991000",
    ] {
        let bad = json!([{"name":"Broken","report":"profit_and_loss","format":"percent",
            "numerator":formula,"denominator":"40101000..40301000"}]);
        let answer = commit_write_operation(
            db,
            services,
            &person,
            RATIOS_SET,
            &json!({"company_id": COMPANY, "ratios": bad}),
        )
        .await;
        assert!(answer.is_err(), "{formula} must be refused");
    }

    for (term, numerator) in [
        ("net_incme", "net_incme"),
        ("90000000..99999999", "net_income + 90000000..99999999"),
    ] {
        let bad = json!([{"name":"Broken","report":"profit_and_loss","format":"ratio",
            "numerator":numerator,"denominator":"shares"}]);
        let answer = commit_write_operation(
            db,
            services,
            &person,
            RATIOS_SET,
            &json!({"company_id": COMPANY, "ratios": bad}),
        )
        .await;
        let refusal = format!(
            "{:?}",
            answer.expect_err("an unmatched term must be refused")
        );
        assert!(refusal.contains(term), "{refusal}");
    }
    commit_write_operation(
        db,
        services,
        &person,
        SHARES_SET,
        &json!({"company_id": COMPANY, "share_counts": [{"from": "2026-02-15", "shares": "2000"}]}),
    )
    .await?;
    let read = read_op(
        db,
        services,
        &person,
        COMPARATIVES,
        &json!({"company_id": COMPANY, "report": "profit_and_loss", "anchor": "2026-02-28",
            "columns": [{"kind":"actual","fiscal_offset":0,"period":"1","mode":"periodic"}]}),
    )
    .await?;
    let statement = &read["result"]["statement"];
    assert_eq!(plain(&ratio(statement, "EPS")[0]), "n/a", "{statement}");
    assert!(
        statement["ratios"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|row| row["name"] == "EPS" && row["reasons"][0] == "no share count"),
        "{statement}"
    );

    // A tenant default or an older stored row can name accounts this chart lacks.
    let mut stored = edited.clone();
    stored.push(
        json!({"name":"Elsewhere","report":"profit_and_loss","format":"ratio",
        "numerator":"net_income + 99999999","denominator":"40101000"}),
    );
    {
        let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
        let settings = services.get::<bilibi_settings::Settings>("base/settings.store")?;
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(
                client,
                person.mutation_context("finance.walkthrough.ratios.stored"),
            )
            .await?;
        settings
            .put(
                &mut tx,
                &person,
                bilibi_settings::Target::Company(bilibi_party_ids::OrganisationId::new(COMPANY)?),
                "finance.reports.ratio_rows",
                json!(stored),
            )
            .await?;
        tx.commit().await?;
    }
    let read = read_op(
        db,
        services,
        &person,
        COMPARATIVES,
        &json!({"company_id": COMPANY, "report": "profit_and_loss", "anchor": "2026-02-28",
            "columns": [{"kind":"actual","fiscal_offset":0,"period":"2","mode":"periodic"}]}),
    )
    .await?;
    let statement = &read["result"]["statement"];
    assert_eq!(
        plain(&ratio(statement, "Elsewhere")[0]),
        "n/a",
        "{statement}"
    );
    assert!(
        statement["ratios"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|row| row["name"] == "Elsewhere" && row["reasons"][0] == "no account 99999999"),
        "{statement}"
    );
    commit_write_operation(
        db,
        services,
        &person,
        RATIOS_SET,
        &json!({"company_id": COMPANY, "ratios": edited}),
    )
    .await?;

    println!("== 8. The mounted settings page shows the rows for mouse and touch");
    let pages = services.get::<PageService<Scope, Error>>("finance/reports.section-pages")?;
    let query = HashMap::from([("tab".into(), "ratios".into())]);
    let mut page = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&person),
            operation: "sections",
            path: &HashMap::new(),
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .expect("the sections page is live");
    let html = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Refresh,
        })
        .await?;
    for expected in [
        "Ratio rows",
        "Gross margin %",
        "Shares outstanding",
        "Save ratios",
        "Save share counts",
        "Add SBG&#x27;s starting ratios",
    ] {
        assert!(
            html.html.contains(expected),
            "missing {expected}: {}",
            html.html
        );
    }
    // Add a row on the page, then save it through the declared contract.
    let added = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Event(&json!({"type": "ratio_add"})),
        })
        .await?;
    assert!(added.html.contains("report-ratios-form"), "{}", added.html);
    page.update(LiveRequest {
        db,
        scope: &person,
        credential: &token,
        input: LiveInput::Event(&json!({"type": "share_add"})),
    })
    .await?;
    page.update(LiveRequest {
        db,
        scope: &person,
        credential: &token,
        input: LiveInput::Event(&json!({"type": "ratio_remove", "index": "9"})),
    })
    .await?;
    let saved = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Event(&json!({"type": "save_ratios"})),
        })
        .await?;
    assert!(saved.html.contains("Ratio rows saved."), "{}", saved.html);
    assert!(
        saved.html.contains("report-share-1-from"),
        "saving ratios keeps the unsaved share count: {}",
        saved.html
    );

    println!("Ratio walkthrough proof passed.");
    if std::env::args().any(|arg| arg == "serve") {
        let address = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:4392".into());
        println!(
            "Serving {address}; sign in as manager@example.test with the walkthrough password"
        );
        let listener = tokio::net::TcpListener::bind(&address).await?;
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
