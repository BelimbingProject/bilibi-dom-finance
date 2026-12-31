//! Disposable walkthrough proof for budget books in `finance/reports`: a
//! July-June book, a budget kept through the operation contracts, the budget
//! columns of a comparative P&L, a CSV import and the mounted Budgets page,
//! read as a first-time Finance person.
use bilibi_database::Error;
use bilibi_finance_ledger::{
    AccountType, Ledger, MinorUnits, Money, NewAccount, NewBook, NewEntry, NewFiscalYear, NewLine,
    PostOptions, SERVICE as LEDGER,
};
use bilibi_finance_walkthrough_fixture::{
    commit_write_operation, give_desk, install, session_token, sign_in,
};
use bilibi_module_registry::Services;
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

const COMPANY: i64 = 2;
const COMPARATIVES: &str = "finance.reports.comparatives.get";
const BUDGET: &str = "finance.reports.budget.get";
const SAVE_LINE: &str = "finance.reports.budget.line.save";
const IMPORT: &str = "finance.reports.budget.import";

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

    give_desk(db, 1, bilibi_finance_walkthrough_fixture::MANAGER, COMPANY).await?;
    // The real browser session the page's write events are authorized by;
    // the scope below keeps the current company for the page reads.
    let _session = sign_in(db, services, 1, bilibi_finance_walkthrough_fixture::MANAGER).await?;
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
    // The browser session the page's writes are authorized by remembers the
    // same company the reads use, so both scopes bind alike.
    db.get()
        .await?
        .execute(
            "UPDATE sessions SET company_id=$1 WHERE id=encode(sha256(convert_to($2,'UTF8')),'hex')",
            &[&COMPANY, &token],
        )
        .await?;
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
        ("6000", "Rent", AccountType::Expense),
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
    let years = ledger.list_fiscal_years(db, &person, COMPANY).await?;
    let base = years.last().expect("the current fiscal year").id;
    let cash = accounts["1000"];
    let capital = accounts["3000"];
    let sales = accounts["4000"];
    let cost = accounts["5000"];
    for (day, description, debit, credit, amount) in [
        (date(2025, 7, 1), "Opening capital", cash, capital, 100_000),
        (date(2025, 8, 15), "Sale August", cash, sales, 10_000),
        (date(2025, 12, 20), "Sale December", cash, sales, 30_000),
        (date(2026, 2, 10), "Cost February", cost, cash, 4_000),
        (date(2026, 7, 5), "Sale July", cash, sales, 20_000),
        (date(2026, 9, 9), "Sale September", cash, sales, 25_000),
        (date(2026, 12, 12), "Cost December", cost, cash, 5_000),
    ] {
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

    println!("== 2. The Budgets page starts empty");
    let pages = services.get::<PageService<Scope, Error>>("finance/reports.pages")?;
    let year_query = HashMap::from([("year".to_string(), base.to_string())]);
    let mut page = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&person),
            operation: "budgets",
            path: &HashMap::new(),
            query: &year_query,
            body: &[],
            framed: false,
        })
        .await?
        .expect("budgets live state");
    let empty = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(
        empty.html.contains("No budget for this year yet."),
        "{}",
        empty.html
    );
    assert!(empty.html.contains("Import CSV"), "{}", empty.html);
    assert!(empty.html.contains("Add budget line"), "{}", empty.html);

    println!("== 3. Keep an annual budget, phased evenly");
    for (account, annual) in [(sales, "120000"), (cost, "60000")] {
        let saved = commit_write_operation(
            db,
            services,
            &person,
            SAVE_LINE,
            &json!({"company_id":COMPANY,"fiscal_year_id":base,"account_id":account,"annual":annual}),
        )
        .await?;
        assert_eq!(saved["result"]["line"]["annual"].as_str(), Some(annual));
    }
    let book = read_op(
        db,
        services,
        &person,
        BUDGET,
        &json!({"company_id":COMPANY,"fiscal_year_id":base}),
    )
    .await?;
    let book = &book["result"]["book"];
    assert_eq!(book["months"].as_array().map(Vec::len), Some(12));
    assert_eq!(book["lines"].as_array().map(Vec::len), Some(2));
    let sales_line = book["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|line| line["code"].as_str() == Some("4000"))
        .expect("the sales line");
    assert_eq!(sales_line["phases"].as_array().map(Vec::len), Some(12));
    assert_text(sales_line["phases"][11].as_str().unwrap(), "10000");
    assert_text(book["income_annual"].as_str().unwrap(), "120000");
    assert_text(book["expense_annual"].as_str().unwrap(), "60000");
    assert_text(book["net_annual"].as_str().unwrap(), "60000");

    println!("== 4. Budget YTD and actual against budget");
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
                {"kind":"actual","fiscal_offset":0,"period":"ytd","mode":"ytd"},
                {"kind":"budget","fiscal_offset":0,"period":"ytd","mode":"ytd"},
                {"kind":"difference","left":1,"right":2},
                {"kind":"percent","left":1,"right":2},
                {"kind":"budget","fiscal_offset":0,"period":"6","mode":"periodic"},
                {"kind":"actual","fiscal_offset":0,"period":"6","mode":"periodic"}
            ]
        }),
    )
    .await?;
    let statement = &read["result"]["statement"];
    let labels = column_labels(statement);
    assert_eq!(labels[0], "YTD December 2026");
    assert_eq!(labels[1], "Budget YTD December 2026");
    assert_eq!(labels[2], "A − B");
    assert_eq!(labels[3], "A ÷ B − 1");
    let sales_rows = amounts(statement, "4000");
    assert_text(&sales_rows[0], "45000");
    assert_text(&sales_rows[1], "60000");
    assert_text(&sales_rows[2], "-15000");
    assert_text(&sales_rows[3], "-25.00");
    assert_text(&sales_rows[4], "10000");
    assert_text(&sales_rows[5], "0");
    let cost_rows = amounts(statement, "5000");
    assert_text(&cost_rows[0], "5000");
    assert_text(&cost_rows[1], "30000");
    assert_text(&cost_rows[2], "-25000");

    println!("== 5. Change one month; the annual amount stays the total");
    let mut phases: Vec<String> = (1..=12).map(|_| "10000".to_string()).collect();
    phases[5] = "20000".into();
    let saved = commit_write_operation(
        db,
        services,
        &person,
        SAVE_LINE,
        &json!({"company_id":COMPANY,"fiscal_year_id":base,"account_id":sales,"months":phases}),
    )
    .await?;
    assert_eq!(saved["result"]["line"]["annual"].as_str(), Some("130000"));
    let saved = commit_write_operation(
        db,
        services,
        &person,
        SAVE_LINE,
        &json!({"company_id":COMPANY,"fiscal_year_id":base,"account_id":sales,"annual":"65000"}),
    )
    .await?;
    let scaled = &saved["result"]["line"]["phases"];
    assert_text(scaled[0].as_str().unwrap(), "5000");
    assert_text(scaled[5].as_str().unwrap(), "10000");
    assert_text(scaled[11].as_str().unwrap(), "5000");

    println!("== 6. Import a budget table; one bad row keeps nothing");
    let rows = json!([
        {"account":"6000","months":["2000","2000","2000","2000","2000","2000","2000","2000","2000","2000","2000","2000"]},
        {"account":"Cost of sales","months":["1000","1000","1000","1000","1000","1000","1000","1000","1000","1000","1000","1000"]}
    ]);
    let kept = commit_write_operation(
        db,
        services,
        &person,
        IMPORT,
        &json!({"company_id":COMPANY,"fiscal_year_id":base,"rows":rows}),
    )
    .await?;
    assert_eq!(kept["result"]["rows"].as_i64(), Some(2));
    let book = read_op(
        db,
        services,
        &person,
        BUDGET,
        &json!({"company_id":COMPANY,"fiscal_year_id":base}),
    )
    .await?;
    let lines = book["result"]["book"]["lines"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(lines.len(), 3);
    let rent = lines
        .iter()
        .find(|line| line["code"].as_str() == Some("6000"))
        .unwrap();
    assert_text(rent["annual"].as_str().unwrap(), "24000");
    assert_text(rent["phases"][0].as_str().unwrap(), "2000");
    let refused = commit_write_operation(
        db,
        services,
        &person,
        IMPORT,
        &json!({"company_id":COMPANY,"fiscal_year_id":base,"rows":[
            {"account":"6000","months":["100","0","0","0","0","0","0","0","0","0","0","0"]},
            {"account":"no such account","months":["100","0","0","0","0","0","0","0","0","0","0","0"]}
        ]}),
    )
    .await;
    assert!(
        refused.is_err(),
        "an unknown account must refuse the whole import"
    );
    let book = read_op(
        db,
        services,
        &person,
        BUDGET,
        &json!({"company_id":COMPANY,"fiscal_year_id":base}),
    )
    .await?;
    let rent = book["result"]["book"]["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|line| line["code"].as_str() == Some("6000"))
        .unwrap();
    assert_text(rent["annual"].as_str().unwrap(), "24000");

    println!("== 7. The page shows the book, its dialogs and a checked import");
    let shown = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(
        shown.html.contains("Every month: 2,000.00"),
        "{}",
        shown.html
    );
    assert!(shown.html.contains("Cost of sales"), "{}", shown.html);
    let dialog = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Event(&json!({"type":"open_months","account":sales.to_string()})),
        })
        .await?;
    assert!(dialog.html.contains("Monthly phasing"), "{}", dialog.html);
    assert!(dialog.html.contains("July 2026"), "{}", dialog.html);
    let import = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Event(&json!({"type":"open_import"})),
        })
        .await?;
    assert!(import.html.contains("Import a budget"), "{}", import.html);
    let months = "2026-07,2026-08,2026-09,2026-10,2026-11,2026-12,2027-01,2027-02,2027-03,2027-04,2027-05,2027-06";
    let table = format!("account,{months}\n6000{}\n", ",2000".repeat(12));
    let refused = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type":"check_import",
                "import[csv]":"account,Annual\n6000,24000\n"
            })),
        })
        .await?;
    assert!(
        refused.html.contains("Unknown: Annual."),
        "{}",
        refused.html
    );
    let misread = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type":"check_import",
                "import[csv]":format!("{table}6000,abc{}\n", ",100".repeat(11))
            })),
        })
        .await?;
    assert!(
        misread.html.contains("Row 2: 6000 appears twice."),
        "{}",
        misread.html
    );
    let misread = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type":"check_import",
                "import[csv]":format!("account,{months}\n6000,abc{}\n", ",100".repeat(11))
            })),
        })
        .await?;
    assert!(misread.html.contains(">abc<"), "{}", misread.html);
    let checked = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type":"check_import",
                "import[csv]":table
            })),
        })
        .await?;
    assert!(checked.html.contains("ready to import"), "{}", checked.html);
    let table = table.replace(",2000", ",3000");
    let edited = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Event(&json!({"type":"edit_import","import[csv]":table})),
        })
        .await?;
    assert!(!edited.html.contains("ready to import"), "{}", edited.html);
    page.update(LiveRequest {
        db,
        scope: &person,
        credential: &token,
        input: LiveInput::Event(&json!({"type":"check_import","import[csv]":table})),
    })
    .await?;
    let imported = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &token,
            input: LiveInput::Event(&json!({"type":"import_budget"})),
        })
        .await?;
    assert!(
        imported.html.contains("budget lines imported"),
        "{}",
        imported.html
    );

    println!("== 8. Refusals name what is wrong");
    for kind in ["ask_remove", "confirm_remove"] {
        let removed = page
            .update(LiveRequest {
                db,
                scope: &person,
                credential: &token,
                input: LiveInput::Event(&json!({"type":kind,"account":cash.to_string()})),
            })
            .await?;
        if kind == "confirm_remove" {
            assert!(
                removed.html.contains("That account has no budget line.")
                    && !removed.html.contains("budget-remove-modal"),
                "{}",
                removed.html
            );
        }
    }
    for (key, input) in [
        (
            BUDGET,
            json!({"company_id":COMPANY,"fiscal_year_id":999999}),
        ),
        (
            SAVE_LINE,
            json!({"company_id":COMPANY,"fiscal_year_id":base,"account_id":sales,"annual":"1.001"}),
        ),
        (
            SAVE_LINE,
            json!({"company_id":COMPANY,"fiscal_year_id":base,"account_id":sales,
                "annual":"100","months":["100"]}),
        ),
        (
            SAVE_LINE,
            json!({"company_id":COMPANY,"fiscal_year_id":base,"account_id":sales,
                "months":["100","100","100","100","100","100","100","100","100","100","100","100"],
                "annual":"100"}),
        ),
    ] {
        let refused = if key == BUDGET {
            let contracts = services
                .get::<bilibi_agent_api::page::PageContracts>(bilibi_agent_api::page::SERVICE)?;
            contracts
                .read(db, &person, key, &input)
                .await
                .err()
                .map(|error| format!("{error:?}"))
        } else {
            commit_write_operation(db, services, &person, key, &input)
                .await
                .err()
                .map(|error| error.to_string())
        };
        assert!(refused.is_some(), "{input} was not refused");
    }

    println!("Budgets walkthrough proof passed.");
    if std::env::args().any(|arg| arg == "serve") {
        let address = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:4392".into());
        println!("Serving {address}; sign in as manager@example.test and choose Company 2");
        let listener = tokio::net::TcpListener::bind(&address).await?;
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
