//! Disposable walkthrough proof for fiscal comparatives in `finance/reports`:
//! a July-June book over two fiscal years, read as a first-time Finance person
//! through the operation contracts and the mounted Reports page.
use bilibi_database::Error;
use bilibi_finance_ledger::{
    AccountType, Ledger, MinorUnits, Money, NewAccount, NewBook, NewEntry, NewFiscalYear, NewLine,
    PostOptions, SERVICE as LEDGER,
};
use bilibi_finance_walkthrough_fixture::{
    commit_write_operation, give_desk, install, session_token,
};
use bilibi_module_registry::Services;
use bilibi_tenancy::{Authentication, Scope};
use bilibi_ui::download::DownloadRequest;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::civil::{date, Date};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

const COMPANY: i64 = 2;
const COMPARATIVES: &str = "finance.reports.comparatives.get";
const LAYOUTS: &str = "finance.reports.comparative_layout.list";
const SAVE_LAYOUT: &str = "finance.reports.comparative_layout.save";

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
    services: &Services,
    scope: &Scope,
    key: &str,
    input: &Value,
) -> Outcome<Value> {
    let contracts =
        services.get::<bilibi_agent_api::page::PageContracts>(bilibi_agent_api::page::SERVICE)?;
    Ok(contracts.read(db, scope, key, input).await?)
}

fn column_labels(statement: &Value) -> Vec<String> {
    statement["comparative"]["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|label| label.as_str().map(str::to_owned))
        .collect()
}

/// One account row's amounts, by account code, from a statement.
fn amounts(statement: &Value, code: &str) -> Vec<String> {
    fn find(groups: &[Value], code: &str) -> Option<Vec<String>> {
        for group in groups {
            for section in group["sections"].as_array().into_iter().flatten() {
                for row in section["rows"].as_array().into_iter().flatten() {
                    if row["code"].as_str() == Some(code) {
                        return Some(
                            row["amounts"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|amount| match amount {
                                    Value::String(text) => text.clone(),
                                    other => other.to_string(),
                                })
                                .collect(),
                        );
                    }
                }
            }
        }
        None
    }
    find(
        statement["groups"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]),
        code,
    )
    .unwrap_or_else(|| panic!("no account {code} in {statement}"))
}

fn assert_text(amount: &str, expected: &str) {
    assert_eq!(
        Decimal::from_str_exact(amount).expect("an amount"),
        Decimal::from_str_exact(expected).expect("an expected amount"),
        "{amount} is not {expected}"
    );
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4384".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    let services = &app.services;
    install(db, services).await?;

    // The Finance person works in Company 002, whose book this proof opens.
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
    assert_eq!(
        person.current_company().map(|company| company.get()),
        Some(COMPANY)
    );
    let token = session_token(&person);
    let ledger = services.get::<Ledger>(LEDGER)?;

    println!("== 1. A July-June book over two fiscal years");
    bilibi_finance_walkthrough_fixture::open_book_alone(&ledger, db,
            &person,
            COMPANY,
            &NewBook {
                currency_code: "MYR".into(),
                minor_units: 2,
            },
        )
        .await?;
    let mut accounts = HashMap::new();
    for (code, name, kind) in [
        ("1000", "Cash at bank", AccountType::Asset),
        ("3000", "Share capital", AccountType::Equity),
        ("4000", "Sales", AccountType::Income),
        ("5000", "Cost of sales", AccountType::Expense),
    ] {
        let account = ledger
            .create_account(db, &person, COMPANY, &NewAccount::new(code, name, kind))
            .await?;
        accounts.insert(code, account.id);
    }
    for start in [Some(date(2025, 7, 1)), None] {
        ledger
            .open_fiscal_year(
                db,
                &person,
                COMPANY,
                &NewFiscalYear {
                    start_date: start,
                    end_date: None,
                },
            )
            .await?;
    }

    let attachments = services
        .get::<bilibi_finance_attachments::Attachments>(bilibi_finance_attachments::SERVICE)?;
    for (day, expected) in [
        (date(2026, 6, 30), "2033-06-30T23:59:59.999999Z"),
        (date(2026, 7, 1), "2034-06-30T23:59:59.999999Z"),
        (date(2024, 7, 1), "2031-12-31T23:59:59.999999Z"),
    ] {
        assert_eq!(
            attachments
                .retain_until(db, &person, COMPANY, day)
                .await?
                .to_string(),
            expected
        );
    }

    println!("== 2. Two years of entries");
    let cash = accounts["1000"];
    let capital = accounts["3000"];
    let sales = accounts["4000"];
    let cost = accounts["5000"];
    let postings = [
        (date(2025, 7, 1), "Opening capital", cash, capital, 100_000),
        (date(2025, 8, 15), "Sale August", cash, sales, 10_000),
        (date(2025, 12, 20), "Sale December", cash, sales, 30_000),
        (date(2026, 2, 10), "Cost February", cost, cash, 4_000),
        (date(2026, 7, 5), "Sale July", cash, sales, 20_000),
        (date(2026, 9, 9), "Sale September", cash, sales, 25_000),
        (date(2026, 12, 12), "Cost December", cost, cash, 5_000),
    ];
    for (day, description, debit, credit, amount) in postings {
        let amount = money(amount)?;
        post(
            db,
            &ledger,
            &person,
            day,
            description,
            vec![
                NewLine::debit(debit, amount),
                NewLine::credit(credit, amount),
            ],
        )
        .await?;
    }

    println!("== 3. The monthly P&L with prior year, BASE-1 and calculated columns");
    // The anchor is 31 Dec 2026: BASE is July 2026-June 2027, 6 months elapsed.
    let read = read_op(
        db,
        services,
        &person,
        COMPARATIVES,
        &json!({
            "company_id": COMPANY,
            "report": "profit_and_loss",
            "anchor": "2026-12-31",
            "columns": [
                {"kind":"actual","fiscal_offset":0,"period":"1","mode":"periodic"},
                {"kind":"actual","fiscal_offset":0,"period":"2","mode":"periodic"},
                {"kind":"actual","fiscal_offset":0,"period":"3","mode":"periodic"},
                {"kind":"actual","fiscal_offset":0,"period":"4","mode":"periodic"},
                {"kind":"actual","fiscal_offset":0,"period":"5","mode":"periodic"},
                {"kind":"actual","fiscal_offset":0,"period":"6","mode":"periodic"},
                {"kind":"actual","fiscal_offset":0,"period":"ytd","mode":"ytd"},
                {"kind":"actual","fiscal_offset":-1,"period":"full","mode":"periodic"},
                {"kind":"difference","left":7,"right":8},
                {"kind":"percent","left":7,"right":8},
                {"kind":"average","source":7}
            ]
        }),
    )
    .await?;
    assert_eq!(read["result"]["report"], "profit_and_loss", "READ={read}");
    let statement = &read["result"]["statement"];
    let labels = column_labels(statement);
    assert_eq!(labels.len(), 11, "{labels:?}");
    assert_eq!(labels[0], "July 2026");
    assert_eq!(labels[6], "YTD December 2026");
    assert_eq!(labels[7], "1 Jul 2025 – 30 Jun 2026 (BASE-1)");
    assert_eq!(labels[8], "G − H");
    assert_eq!(labels[9], "G ÷ H − 1");
    assert_eq!(labels[10], "G ÷ 6");
    let sales_rows = amounts(statement, "4000");
    assert_text(&sales_rows[0], "20000");
    assert_text(&sales_rows[5], "0");
    assert_text(&sales_rows[6], "45000"); // YTD: July + September
    assert_text(&sales_rows[7], "40000"); // Prior fiscal year total
    assert_text(&sales_rows[8], "5000"); // Difference
    assert_text(&sales_rows[10], "7500"); // 45,000 ÷ 6 elapsed months
    let cost_rows = amounts(statement, "5000");
    assert_text(&cost_rows[5], "5000");
    assert_text(&cost_rows[6], "5000");
    assert_text(&cost_rows[7], "4000");
    let percent = Decimal::from_str_exact(&sales_rows[9]).expect("percent");
    assert_eq!(
        percent.round_dp(2),
        Decimal::from_str_exact("12.50").expect("12.50")
    );

    println!("== 4. The monthly balance sheet with the prior year-end");
    let sheet = read_op(
        db,
        services,
        &person,
        COMPARATIVES,
        &json!({
            "company_id": COMPANY,
            "report": "balance_sheet",
            "anchor": "2026-12-31",
            "columns": [
                {"kind":"actual","fiscal_offset":0,"period":"6","mode":"ytd"},
                {"kind":"actual","fiscal_offset":-1,"period":"12","mode":"ytd"},
                {"kind":"difference","left":1,"right":2},
                {"kind":"percent","left":1,"right":2}
            ]
        }),
    )
    .await?;
    let balances = &sheet["result"]["statement"];
    assert_eq!(column_labels(balances)[0], "As of 31 Dec 2026");
    assert_eq!(column_labels(balances)[1], "As of 30 Jun 2026 (BASE-1)");
    let cash_rows = amounts(balances, "1000");
    assert_text(&cash_rows[0], "176000");
    assert_text(&cash_rows[1], "136000");
    assert_text(&cash_rows[2], "40000");
    let total = &balances["total_liabilities_and_equity"];
    assert_text(total[1].as_str().expect("a total"), "136000");
    assert_text(total[0].as_str().expect("a total"), "176000");
    // 2025-26 closed nothing: 36,000 of earlier earnings, none a year before.
    let earlier = &balances["earlier_years_earnings"];
    assert_text(earlier[0].as_str().expect("earlier earnings"), "36000");
    assert_text(earlier[1].as_str().expect("earlier earnings"), "0");
    assert_text(earlier[3].as_str().expect("earlier percent"), "0");

    println!("== 4b. Every built-in pattern reads");
    for (kind, report) in [
        (
            bilibi_finance_reports::ComparativeKind::ProfitAndLoss,
            "profit_and_loss",
        ),
        (
            bilibi_finance_reports::ComparativeKind::BalanceSheet,
            "balance_sheet",
        ),
    ] {
        for layout in bilibi_finance_reports::patterns(kind) {
            let answer = read_op(
                db,
                services,
                &person,
                COMPARATIVES,
                &json!({
                    "company_id": COMPANY,
                    "report": report,
                    "anchor": "2026-12-31",
                    "columns": layout.1.columns,
                }),
            )
            .await?;
            assert_eq!(
                column_labels(&answer["result"]["statement"]).len(),
                layout.1.columns.len(),
                "{}",
                layout.1.name
            );
        }
    }

    println!("== 5. A saved layout reruns the same report next month");
    let input = json!({
        "company_id": COMPANY,
        "name": "Monthly P&L with prior year",
        "report": "profit_and_loss",
        "columns": [
            {"kind":"actual","fiscal_offset":0,"period":"ytd","mode":"ytd"},
            {"kind":"actual","fiscal_offset":-1,"period":"ytd","mode":"ytd"},
            {"kind":"difference","left":1,"right":2},
            {"kind":"percent","left":1,"right":2}
        ]
    });
    let saved = commit_write_operation(db, services, &person, SAVE_LAYOUT, &input).await?;
    assert_eq!(
        saved["result"]["layout"]["name"],
        "Monthly P&L with prior year"
    );
    let listed = read_op(
        db,
        services,
        &person,
        LAYOUTS,
        &json!({"company_id": COMPANY}),
    )
    .await?;
    assert_eq!(
        listed["result"]["layouts"].as_array().map(Vec::len),
        Some(1)
    );
    // Saving the same name replaces it, never duplicates it.
    let replaced = commit_write_operation(
        db,
        services,
        &person,
        SAVE_LAYOUT,
        &json!({
            "company_id": COMPANY,
            "name": "Monthly P&L with prior year",
            "report": "profit_and_loss",
            "columns": [
                {"kind":"actual","fiscal_offset":0,"period":"ytd","mode":"ytd"},
                {"kind":"actual","fiscal_offset":-1,"period":"full","mode":"periodic"},
                {"kind":"difference","left":1,"right":2}
            ]
        }),
    )
    .await?;
    assert_eq!(
        replaced["result"]["layout"]["columns"]
            .as_array()
            .map(Vec::len),
        Some(3)
    );
    let rerun = read_op(
        db,
        services,
        &person,
        COMPARATIVES,
        &json!({
            "company_id": COMPANY,
            "report": "profit_and_loss",
            "anchor": "2027-01-31",
            "layout": "Monthly P&L with prior year"
        }),
    )
    .await?;
    // January 2027 is 7 months into BASE; YTD and prior total are both read.
    assert_eq!(column_labels(&rerun["result"]["statement"]).len(), 3);

    println!("== 6. The spreadsheet export keeps the columns");
    let downloads = services.get::<bilibi_ui::download::DownloadService<Scope, Error>>(
        "finance/reports.export-downloads",
    )?;
    let export_query = HashMap::from([
        ("view".into(), "comparatives".into()),
        ("report".into(), "profit_and_loss".into()),
        ("columns".into(), "saved:Monthly P&L with prior year".into()),
        ("from".into(), "2026-07-01".into()),
        ("to".into(), "2026-12-31".into()),
        ("format".into(), "csv".into()),
    ]);
    let file = downloads
        .0
        .serve(DownloadRequest {
            db,
            operation: "export",
            scope: &person,
            path: &HashMap::new(),
            query: &export_query,
        })
        .await?;
    let csv = String::from_utf8(file.bytes).expect("a UTF-8 CSV");
    assert!(csv.contains("YTD December 2026"), "{csv}");
    assert!(csv.contains("A − B"), "{csv}");
    assert!(csv.contains("45000.00"), "{csv}");
    println!("== 7. Refusals name the option that is wrong");
    for (input, field) in [
        (
            json!({"company_id":COMPANY,"report":"profit_and_loss","anchor":"2024-01-01","columns":[
                {"kind":"actual","fiscal_offset":0,"period":"ytd","mode":"ytd"}]}),
            "anchor",
        ),
        (
            json!({"company_id":COMPANY,"report":"profit_and_loss","anchor":"2026-12-31","columns":[
                {"kind":"actual","fiscal_offset":0,"period":"ytd","mode":"ytd"},
                {"kind":"difference","left":3,"right":1}]}),
            "columns",
        ),
        (
            json!({"company_id":COMPANY,"report":"profit_and_loss","anchor":"2026-12-31","columns":[
                {"kind":"actual","fiscal_offset":-5,"period":"full","mode":"periodic"}]}),
            "columns",
        ),
        (
            json!({"company_id":COMPANY,"report":"balance_sheet","anchor":"2026-12-31","columns":[
                {"kind":"actual","fiscal_offset":0,"period":"1","mode":"periodic"}]}),
            "columns",
        ),
        (
            json!({"company_id":COMPANY,"report":"profit_and_loss","anchor":"2026-12-31","columns":[
                {"kind":"actual","fiscal_offset":0,"period":"13","mode":"periodic"}]}),
            "columns",
        ),
        (
            json!({"company_id":COMPANY,"report":"balance_sheet","anchor":"2026-12-31","layout":"Monthly P&L with prior year"}),
            "layout",
        ),
        (
            json!({"company_id":COMPANY,"report":"profit_and_loss","anchor":"2026-12-31","layout":"no such layout"}),
            "layout",
        ),
    ] {
        let contracts = services
            .get::<bilibi_agent_api::page::PageContracts>(bilibi_agent_api::page::SERVICE)?;
        let refused = contracts
            .read(db, &person, COMPARATIVES, &input)
            .await
            .expect_err("the read must be refused");
        let text = format!("{refused:?}").to_lowercase();
        assert!(
            text.contains(field),
            "{input} refused without {field}: {refused:?}"
        );
    }

    println!("== 8. The mounted page shows the columns for mouse and touch");
    let pages = services.get::<PageService<Scope, Error>>("finance/reports.pages")?;
    let query = HashMap::from([
        ("view".into(), "comparatives".into()),
        ("report".into(), "profit_and_loss".into()),
        ("columns".into(), "saved:Monthly P&L with prior year".into()),
        ("from".into(), "2026-07-01".into()),
        ("to".into(), "2026-12-31".into()),
    ]);
    let mut page = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&person),
            operation: "reports",
            path: &HashMap::new(),
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .expect("reports live state");
    let html = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(
        html.html.contains("Monthly P") && html.html.contains("prior year"),
        "{}",
        html.html
    );
    assert!(html.html.contains("Column layout"), "{}", html.html);
    assert!(
        html.html.contains("45,000.00") || html.html.contains("45000.00"),
        "{}",
        html.html
    );
    assert!(html.html.contains("Comparatives"), "{}", html.html);
    let opened = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Event(&json!({"type": "open_save_layout"})),
        })
        .await?;
    assert!(
        opened.html.contains("Save column layout"),
        "{}",
        opened.html
    );
    assert!(opened.html.contains("Layout name"), "{}", opened.html);

    println!("Comparatives walkthrough proof passed.");
    if std::env::args().any(|arg| arg == "serve") {
        let address = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:4391".into());
        println!(
            "Serving {address}; sign in as manager@example.test with the walkthrough password and choose Company 2"
        );
        let listener = tokio::net::TcpListener::bind(&address).await?;
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
