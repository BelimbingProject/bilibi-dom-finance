//! Disposable walkthrough proof for `finance/consolidation`: a sample
//! group (nine full members, one adjustment company and one equity-accounted
//! associate) set up on the walkthrough fixture companies by a first-time
//! Finance person who has a role but no company desk, then its adjustment
//! book, templates, monthly entries, second-person approval and reversal,
//! read back through the operation contracts and the mounted page. Each member
//! company then keeps its own book with figures, so the proof also adds them:
//! the consolidated group total is the members' sum, the associate is never
//! added, a fiscal layout compares the group with its prior year, and a member
//! column drills to that member's entries.
use bilibi_authz::grants::{Direct, Grants};
use bilibi_authz::Reach;
use bilibi_database::Error;
use bilibi_finance_consolidation::{APPROVE, MANAGE, PAGES, VIEW};
use bilibi_finance_ledger::{
    AccountType, Ledger, MinorUnits, Money, NewAccount, NewBook, NewEntry, NewFiscalYear, NewLine,
    PostOptions, SERVICE as LEDGER,
};
use bilibi_finance_walkthrough_fixture::{
    commit_write_operation, give_desk, install, preview_write_operation, session_token, sign_in,
    without_step_up, MANAGER,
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

const CREATE_GROUP: &str = "finance.consolidation.group.create";
const ADD_MEMBER: &str = "finance.consolidation.member.add";
const CHANGE_MEMBER: &str = "finance.consolidation.member.update";
const REMOVE_MEMBER: &str = "finance.consolidation.member.remove";
const GET_GROUP: &str = "finance.consolidation.group.get";
const BOOK_GET: &str = "finance.consolidation.elimination.book.get";
const BOOK_OPEN: &str = "finance.consolidation.elimination.book.open";
const TEMPLATE_UPDATE: &str = "finance.consolidation.template.update";
const ENTRY_PREPARE: &str = "finance.consolidation.elimination.prepare";
const ENTRY_REPEAT: &str = "finance.consolidation.elimination.repeat";
const ENTRY_POST: &str = "finance.consolidation.elimination.post";
const ENTRY_REVERSE: &str = "finance.consolidation.elimination.reverse";
const ENTRY_REJECT: &str = "finance.consolidation.elimination.reject";
const ENTRY_LIST: &str = "finance.consolidation.elimination.list";
const INTERCOMPANY_CHECK: &str = "finance.consolidation.intercompany.check";
const CONSOLIDATED: &str = "finance.reports.consolidated.get";

/// The chart every company opens, so the group shares one set of accounts.
const CHART: [(&str, &str, AccountType); 4] = [
    ("1000", "Cash at bank", AccountType::Asset),
    ("3000", "Share capital", AccountType::Equity),
    ("4000", "Sales", AccountType::Income),
    ("5000", "Cost of sales", AccountType::Expense),
];

fn record(committed: &Value) -> &Value {
    let record = &committed["result"]["record"];
    assert!(record.get("id").is_some(), "committed record: {committed}");
    record
}

async fn add(
    db: &mut bilibi_database::Db,
    services: &bilibi_module_registry::Services,
    scope: &Scope,
    group: i64,
    company: i64,
    method: &str,
    share: &str,
    adjustment: bool,
) -> Outcome<Value> {
    let input = json!({
        "group_id": group,
        "company_id": company,
        "method": method,
        "share": share,
        "adjustment": adjustment,
    });
    let preview = preview_write_operation(db, services, scope, ADD_MEMBER, &input).await?;
    assert_eq!(preview["valid"], true, "member preview: {preview}");
    let committed = commit_write_operation(db, services, scope, ADD_MEMBER, &input).await?;
    Ok(record(&committed).clone())
}

async fn commit(
    db: &mut bilibi_database::Db,
    services: &bilibi_module_registry::Services,
    scope: &Scope,
    key: &'static str,
    input: &Value,
) -> Outcome<Value> {
    let preview = preview_write_operation(db, services, scope, key, input).await?;
    assert_eq!(preview["valid"], true, "{key} preview: {preview}");
    commit_write_operation(db, services, scope, key, input).await
}

fn member_id(book: &Value, company: i64) -> i64 {
    book["members"]
        .as_array()
        .expect("members")
        .iter()
        .find(|member| member["company_id"].as_i64() == Some(company))
        .and_then(|member| member["member_id"].as_i64())
        .expect("member of the group")
}

fn template<'a>(book: &'a Value, code: &str) -> &'a Value {
    book["templates"]
        .as_array()
        .expect("templates")
        .iter()
        .find(|template| template["code"] == code)
        .expect("template")
}

/// One amount as the book writes it.
fn money(amount: i64) -> Outcome<Money> {
    Ok(Money::new(
        Decimal::from(amount),
        MinorUnits::new(2).expect("two decimal places"),
    )?)
}

/// Opens (once) the company's book, its shared chart and its first fiscal
/// year, and answers the chart by code. Company 001 already has them from the
/// fixture install.
async fn set_up(
    db: &mut bilibi_database::Db,
    services: &Services,
    manager: &Scope,
    company: i64,
) -> Outcome<HashMap<String, i64>> {
    let ledger = services.get::<Ledger>(LEDGER)?;
    if ledger.get_book(db, manager, company).await.is_err() {
        bilibi_finance_walkthrough_fixture::open_book_alone(&ledger, db,
                manager,
                company,
                &NewBook {
                    currency_code: "MYR".into(),
                    minor_units: 2,
                },
            )
            .await?;
        ledger
            .open_fiscal_year(
                db,
                manager,
                company,
                &NewFiscalYear {
                    start_date: Some(date(2026, 1, 1)),
                    end_date: None,
                },
            )
            .await?;
    }
    let existing = ledger.list_accounts(db, manager, company).await?;
    let mut chart = HashMap::new();
    for (code, name, kind) in CHART {
        let id = match existing.iter().find(|account| account.code == code) {
            Some(account) => account.id,
            None => {
                ledger
                    .create_account(db, manager, company, &NewAccount::new(code, name, kind))
                    .await?
                    .id
            }
        };
        chart.insert(code.to_owned(), id);
    }
    Ok(chart)
}

async fn post(
    db: &mut bilibi_database::Db,
    services: &Services,
    manager: &Scope,
    company: i64,
    day: Date,
    description: &str,
    debit: i64,
    credit: i64,
    amount: i64,
) -> Outcome<()> {
    let ledger = services.get::<Ledger>(LEDGER)?;
    let amount = money(amount)?;
    ledger
        .post_entry(
            db,
            manager,
            company,
            &NewEntry {
                entry_date: day,
                description: description.into(),
                reference: None,
                lines: vec![
                    NewLine::debit(debit, amount),
                    NewLine::credit(credit, amount),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    Ok(())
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

fn decimal_of(text: &str) -> Decimal {
    Decimal::from_str_exact(text).expect("an amount")
}

fn amount_of(text: &str) -> i64 {
    decimal_of(text)
        .to_string()
        .parse()
        .expect("a whole amount")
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
    without_step_up(&app.services)?;
    let services = &app.services;
    install(db, services).await?;

    let admin = sign_in(db, services, 1, 4).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    // The first-time Finance person: a tenant role but no company desk. The
    // consolidation records are the tenant's, so the desk is not needed.
    for capability in [VIEW, MANAGE, APPROVE] {
        grants
            .set_direct(db, &admin, 3, capability, Some(Direct::Allow(Reach::All)))
            .await?;
    }
    let member = sign_in(db, services, 1, 3).await?;
    assert!(
        member.current_company().is_none(),
        "the proof's person must have no desk"
    );
    let token = session_token(&member);

    println!("== 1. A first-time Finance person creates the group with no desk");
    let group_input = json!({"name": "Orchard Group", "parent_label": "Orchard Holdings"});
    let preview =
        preview_write_operation(db, services, &member, CREATE_GROUP, &group_input).await?;
    assert_eq!(preview["valid"], true, "group preview: {preview}");
    let committed =
        commit_write_operation(db, services, &member, CREATE_GROUP, &group_input).await?;
    let group = record(&committed)["id"].as_i64().expect("group id");
    assert_eq!(record(&committed)["parent_label"], "Orchard Holdings");

    println!("== 2. Group tree: 9 full members, an adjustment company and an associate");
    for company in 1..=9 {
        add(db, services, &member, group, company, "full", "100", false).await?;
    }
    let adjustment = add(db, services, &member, group, 10, "full", "100", true).await?;
    assert_eq!(adjustment["adjustment"], true);
    let associate = add(db, services, &member, group, 11, "equity", "30", false).await?;
    assert_eq!(associate["method"], "equity");
    assert_eq!(associate["share"], "30");

    println!("== 3. The read API answers the group and its members");
    let contracts =
        services.get::<bilibi_agent_api::page::PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let read = contracts
        .read(db, &member, GET_GROUP, &json!({"group_id": group}))
        .await?;
    let read = &read["result"]["group"];
    assert_eq!(read["name"], "Orchard Group");
    assert_eq!(read["parent_label"], "Orchard Holdings");
    assert_eq!(read["adjustment_company_id"], 10);
    let members = read["members"].as_array().expect("members");
    assert_eq!(members.len(), 11);
    assert_eq!(
        members
            .iter()
            .filter(|member| member["method"] == "full")
            .count(),
        10
    );
    assert_eq!(
        members
            .iter()
            .filter(|member| member["method"] == "equity")
            .count(),
        1
    );
    let associate_member = members
        .iter()
        .find(|member| member["company_id"] == 11)
        .expect("associate member");
    assert_eq!(associate_member["method"], "equity");
    let adjustment_name = members
        .iter()
        .find(|member| member["company_id"] == 10)
        .and_then(|member| member["company_name"].as_str())
        .expect("adjustment company name")
        .to_owned();

    println!("== 4. A member changes in place, and a member is removed");
    let changed = commit_write_operation(
        db,
        services,
        &member,
        CHANGE_MEMBER,
        &json!({"member_id": associate["id"], "share": "35"}),
    )
    .await?;
    assert_eq!(record(&changed)["share"], "35");

    let extra = add(db, services, &member, group, 12, "full", "100", false).await?;
    let removed = commit_write_operation(
        db,
        services,
        &member,
        REMOVE_MEMBER,
        &json!({"member_id": extra["id"]}),
    )
    .await?;
    assert_eq!(removed["result"]["removed"]["id"], extra["id"]);

    println!(
        "== 5. Full below 100, an equity adjustment company and a second adjustment are refused"
    );
    let cleared = commit_write_operation(
        db,
        services,
        &member,
        CHANGE_MEMBER,
        &json!({"member_id": adjustment["id"], "adjustment": false}),
    )
    .await?;
    assert_eq!(record(&cleared)["adjustment"], false);
    for (key, input, expected) in [
        (
            ADD_MEMBER,
            json!({"group_id": group, "company_id": 12, "method": "full", "share": "60"}),
            "share",
        ),
        (
            ADD_MEMBER,
            json!({"group_id": group, "company_id": 12, "method": "equity", "share": "30",
                "adjustment": true}),
            "adjustment",
        ),
        (
            CHANGE_MEMBER,
            json!({"member_id": associate["id"], "method": "full"}),
            "share",
        ),
    ] {
        let refused = commit_write_operation(db, services, &member, key, &input)
            .await
            .expect_err("the write must be refused");
        let message = format!("{refused:?}").to_lowercase();
        assert!(
            message.contains(expected),
            "{key} {input} refused without {expected}: {refused:?}"
        );
    }
    commit_write_operation(
        db,
        services,
        &member,
        CHANGE_MEMBER,
        &json!({"member_id": adjustment["id"], "adjustment": true}),
    )
    .await?;
    let refused = commit_write_operation(
        db,
        services,
        &member,
        CHANGE_MEMBER,
        &json!({"member_id": adjustment["id"], "method": "equity"}),
    )
    .await
    .expect_err("an equity adjustment company must be refused");
    assert!(format!("{refused:?}").to_lowercase().contains("adjustment"));
    let refused = commit_write_operation(
        db,
        services,
        &member,
        ADD_MEMBER,
        &json!({"group_id": group, "company_id": 13, "method": "full", "share": "100",
            "adjustment": true}),
    )
    .await
    .expect_err("a second adjustment company must be refused");
    let message = format!("{refused:?}");
    assert!(message.contains(&adjustment_name), "{message}");

    println!("== 6. The adjustment book opens with the nine elimination templates");
    let opened = commit(
        db,
        services,
        &member,
        BOOK_OPEN,
        &json!({"group_id": group, "name": "Orchard Consolidation Adjustment",
            "currency_code": "MYR", "minor_units": 2}),
    )
    .await?;
    let book = record(&opened).clone();
    assert_eq!(book["company_id"], 10);
    assert_eq!(book["currency_code"], "MYR");
    assert_eq!(
        book["templates"].as_array().expect("templates").len(),
        9,
        "nine elimination categories"
    );
    let counterpart = member_id(&book, 1);

    println!("== 7. A month is prepared and repeated, never duplicated");
    let investment = template(&book, "investment_capital").clone();
    let investment_lines: Vec<Value> = investment["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .map(|line| {
            json!({
                "template_line_id": line["id"],
                "counterpart_member_id": counterpart,
                "amount": "100",
            })
        })
        .collect();
    let prepared = commit(
        db,
        services,
        &member,
        ENTRY_PREPARE,
        &json!({
            "group_id": group,
            "template_id": investment["id"],
            "period": "2026-11",
            "description": "Investment against share capital",
            "lines": investment_lines,
        }),
    )
    .await?;
    let investment_entry = record(&prepared)["id"].as_i64().expect("entry id");
    let repeated = commit(
        db,
        services,
        &member,
        ENTRY_REPEAT,
        &json!({"group_id": group, "period": "2026-12"}),
    )
    .await?;
    assert_eq!(
        repeated["result"]["records"]
            .as_array()
            .expect("records")
            .len(),
        1
    );
    let refused = commit_write_operation(
        db,
        services,
        &member,
        ENTRY_REPEAT,
        &json!({"group_id": group, "period": "2026-12"}),
    )
    .await
    .expect_err("a month is not repeated twice");
    assert!(format!("{refused:?}").to_lowercase().contains("already"));

    println!("== 8. The preparer cannot post; a second person posts, then prepares the reversal");
    let refused = commit_write_operation(
        db,
        services,
        &member,
        ENTRY_POST,
        &json!({"entry_id": investment_entry}),
    )
    .await
    .expect_err("the preparer must not post");
    assert!(format!("{refused:?}")
        .to_lowercase()
        .contains("second person"));
    for capability in [VIEW, APPROVE] {
        grants
            .set_direct(db, &admin, 4, capability, Some(Direct::Allow(Reach::All)))
            .await?;
    }
    let approver = sign_in(db, services, 1, 4).await?;
    let posted = commit(
        db,
        services,
        &approver,
        ENTRY_POST,
        &json!({"entry_id": investment_entry}),
    )
    .await?;
    assert_eq!(record(&posted)["status"], "posted");
    assert_eq!(record(&posted)["posted_by"], 4);
    let prepared_reversal = commit(
        db,
        services,
        &approver,
        ENTRY_REVERSE,
        &json!({"entry_id": investment_entry}),
    )
    .await?;
    let reversal = record(&prepared_reversal).clone();
    assert_eq!(reversal["reversal_of_entry_id"], investment_entry);
    assert_eq!(reversal["status"], "prepared");
    for line in reversal["lines"].as_array().expect("lines") {
        assert_eq!(line["amount_display"], "100.00", "reversal line: {line}");
    }
    let reversal_posted = commit(
        db,
        services,
        &member,
        ENTRY_POST,
        &json!({"entry_id": reversal["id"]}),
    )
    .await?;
    assert_eq!(record(&reversal_posted)["status"], "posted");
    let original = contracts
        .read(
            db,
            &member,
            ENTRY_LIST,
            &json!({"group_id": group, "from": "2026-11", "to": "2026-11"}),
        )
        .await?;
    let original = original["result"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["id"].as_i64() == Some(investment_entry))
        .expect("the original entry");
    assert_eq!(original["status"], "reversed");
    assert_eq!(
        original["reversed_by_entry_id"].as_i64(),
        reversal["id"].as_i64()
    );

    println!("== 9. Lines repeat, a side changes, and a template gains and loses a line");
    let book_read = contracts
        .read(db, &member, BOOK_GET, &json!({"group_id": group}))
        .await?;
    let book = book_read["result"]["book"].clone();
    let fee = template(&book, "accounting_fee").clone();
    let fee_lines = fee["lines"].as_array().expect("lines");
    let first = fee_lines[0]["id"].as_i64().expect("line id");
    let second = fee_lines[1]["id"].as_i64().expect("line id");
    commit(
        db,
        services,
        &member,
        TEMPLATE_UPDATE,
        &json!({
            "template_id": fee["id"],
            "name": fee["name"],
            "active": true,
            "lines": [
                {"line_id": first, "account_code": "4000", "side": "debit"},
                {"line_id": second, "account_code": "5000", "side": "credit"},
                {"account_code": "6000", "side": "credit"},
            ],
        }),
    )
    .await?;
    let split = commit(
        db,
        services,
        &member,
        ENTRY_PREPARE,
        &json!({
            "group_id": group,
            "template_id": fee["id"],
            "period": "2026-11",
            "description": "Split accounting fee",
            "lines": [
                {"template_line_id": first, "counterpart_member_id": counterpart, "amount": "100"},
                {"template_line_id": first, "counterpart_member_id": member_id(&book, 2), "side": "credit", "amount": "100"},
                {"template_line_id": second, "counterpart_member_id": counterpart, "amount": "100"},
                {"template_line_id": second, "counterpart_member_id": member_id(&book, 2), "side": "debit", "amount": "100"},
            ],
        }),
    )
    .await?;
    let split_entry = record(&split).clone();
    assert_eq!(
        split_entry["lines"].as_array().expect("lines").len(),
        4,
        "four lines from two template lines"
    );
    let split_posted = commit(
        db,
        services,
        &approver,
        ENTRY_POST,
        &json!({"entry_id": split_entry["id"]}),
    )
    .await?;
    assert_eq!(record(&split_posted)["status"], "posted");

    let land = template(&book, "land_rental").clone();
    let land_first = land["lines"][0]["id"].as_i64().expect("line id");
    commit(
        db,
        services,
        &member,
        TEMPLATE_UPDATE,
        &json!({
            "template_id": land["id"],
            "name": land["name"],
            "active": true,
            "lines": [
                {"line_id": land_first, "account_code": "6000", "side": "debit"},
                {"account_code": "1000", "side": "credit"},
            ],
        }),
    )
    .await?;
    let changed = contracts
        .read(db, &member, BOOK_GET, &json!({"group_id": group}))
        .await?;
    let land = template(&changed["result"]["book"], "land_rental").clone();
    assert_eq!(
        land["lines"].as_array().expect("lines").len(),
        2,
        "one line removed and one added"
    );
    let land_lines = land["lines"].as_array().expect("lines");
    let prepared = commit(
        db,
        services,
        &member,
        ENTRY_PREPARE,
        &json!({
            "group_id": group,
            "template_id": land["id"],
            "period": "2026-11",
            "description": "Land rental to discard",
            "lines": [
                {"template_line_id": land_lines[0]["id"], "counterpart_member_id": counterpart, "amount": "10"},
                {"template_line_id": land_lines[1]["id"], "counterpart_member_id": counterpart, "amount": "10"},
            ],
        }),
    )
    .await?;
    let discarded_id = record(&prepared)["id"].as_i64().expect("entry id");
    let discarded = commit(
        db,
        services,
        &approver,
        ENTRY_REJECT,
        &json!({"entry_id": discarded_id, "reason": "Wrong company"}),
    )
    .await?;
    assert_eq!(record(&discarded)["status"], "discarded");
    assert_eq!(record(&discarded)["reject_reason"], "Wrong company");
    let again = commit(
        db,
        services,
        &member,
        ENTRY_PREPARE,
        &json!({
            "group_id": group,
            "template_id": land["id"],
            "period": "2026-11",
            "description": "Land rental corrected",
            "lines": [
                {"template_line_id": land_lines[0]["id"], "counterpart_member_id": counterpart, "amount": "10"},
                {"template_line_id": land_lines[1]["id"], "counterpart_member_id": counterpart, "amount": "10"},
            ],
        }),
    )
    .await?;
    assert_eq!(record(&again)["status"], "prepared");

    println!("== 10. The read API lists entries by month and counterpart");
    let november = contracts
        .read(
            db,
            &member,
            ENTRY_LIST,
            &json!({"group_id": group, "from": "2026-11", "to": "2026-11",
                "counterpart_company_id": 1}),
        )
        .await?;
    let november = november["result"]["entries"].as_array().expect("entries");
    assert!(
        november
            .iter()
            .any(|entry| entry["id"].as_i64() == Some(investment_entry)
                && entry["status"] == "reversed"),
        "the reversed original: {november:?}"
    );
    assert!(
        november
            .iter()
            .any(|entry| entry["reversal_of_entry_id"].as_i64() == Some(investment_entry)),
        "the reversal: {november:?}"
    );
    assert!(november.iter().any(|entry| entry["id"].as_i64()
        == Some(split_entry["id"].as_i64().unwrap())
        && entry["status"] == "posted"));
    assert!(november
        .iter()
        .any(|entry| entry["id"].as_i64() == Some(discarded_id) && entry["status"] == "discarded"));
    let december = contracts
        .read(
            db,
            &member,
            ENTRY_LIST,
            &json!({"group_id": group, "from": "2026-12", "to": "2026-12"}),
        )
        .await?;
    assert_eq!(
        december["result"]["entries"]
            .as_array()
            .expect("entries")
            .len(),
        1,
        "the repeated month: {december}"
    );

    println!("== 11. The page renders and opens its dialogs for that person");
    let pages = services.get::<PageService<Scope, Error>>(PAGES)?;
    let path = HashMap::from([("id".to_string(), group.to_string())]);
    let mut page = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&member),
            operation: "eliminations",
            path: &path,
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .expect("elimination live state");
    let html = page
        .update(LiveRequest {
            db,
            scope: &member,
            credential: &token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(html.html.contains("Eliminations"), "{}", html.html);
    assert!(html.html.contains("Orchard Consolidation Adjustment"));
    assert!(html.html.contains("Templates"));
    assert!(
        html.html.contains("Intercompany accounting fee"),
        "{}",
        html.html
    );
    assert!(html.html.contains("Entries"));
    let opened = page
        .update(LiveRequest {
            db,
            scope: &member,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type": "prepare_entry",
                "template": fee["id"].to_string(),
            })),
        })
        .await?;
    assert!(
        opened.html.contains("Prepare an elimination entry"),
        "{}",
        opened.html
    );
    assert!(opened.html.contains("Counterpart company *"));
    let refused = page
        .update(LiveRequest {
            db,
            scope: &member,
            credential: &token,
            input: LiveInput::Event(&json!({"type": "submit_entry", "entry[period]": "2027-03"})),
        })
        .await?;
    assert!(
        refused
            .html
            .contains("Choose another member company of the group."),
        "{}",
        refused.html
    );

    println!("== 12. The page adds a line to a template");
    for event in [
        json!({"type": "edit_template", "template": fee["id"].to_string()}),
        json!({"type": "add_template_line"}),
    ] {
        page.update(LiveRequest {
            db,
            scope: &member,
            credential: &token,
            input: LiveInput::Event(&event),
        })
        .await?;
    }
    let saved = page
        .update(LiveRequest {
            db,
            scope: &member,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type": "save_template",
                "template[line.3.account_code]": "1000",
                "template[line.3.side]": "debit",
            })),
        })
        .await?;
    assert!(
        saved.html.contains("The template is changed."),
        "{}",
        saved.html
    );
    let after = contracts
        .read(db, &member, BOOK_GET, &json!({"group_id": group}))
        .await?;
    let lines = template(&after["result"]["book"], "accounting_fee")["lines"].clone();
    assert_eq!(lines.as_array().expect("lines").len(), 4, "{lines}");

    println!("== 13. The intercompany check matches one pair and shows another's difference");
    let book_read = contracts
        .read(db, &member, BOOK_GET, &json!({"group_id": group}))
        .await?;
    let book = book_read["result"]["book"].clone();
    let fee = template(&book, "accounting_fee").clone();
    let fee_line = |code: &str| -> i64 {
        fee["lines"]
            .as_array()
            .expect("lines")
            .iter()
            .find(|line| line["account_code"] == code)
            .and_then(|line| line["id"].as_i64())
            .unwrap_or_else(|| panic!("template line {code}"))
    };
    commit(
        db,
        services,
        &member,
        ENTRY_PREPARE,
        &json!({
            "group_id": group,
            "template_id": fee["id"],
            "period": "2026-12",
            "description": "Matched intercompany pair",
            "lines": [
                {"template_line_id": fee_line("4000"), "counterpart_member_id": member_id(&book, 1), "amount": "100"},
                {"template_line_id": fee_line("5000"), "counterpart_member_id": member_id(&book, 2), "amount": "100"},
            ],
        }),
    )
    .await?;

    let due = template(&book, "amount_due").clone();
    let mut due_lines: Vec<Value> = due["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .map(|line| {
            json!({"line_id": line["id"], "account_code": line["account_code"],
                "side": line["side"], "role": line["role"]})
        })
        .collect();
    due_lines.push(json!({"account_code": "1000", "side": "debit", "role": "other"}));
    commit(
        db,
        services,
        &member,
        TEMPLATE_UPDATE,
        &json!({
            "template_id": due["id"],
            "name": due["name"],
            "active": true,
            "lines": due_lines,
        }),
    )
    .await?;
    let book = contracts
        .read(db, &member, BOOK_GET, &json!({"group_id": group}))
        .await?["result"]["book"]
        .clone();
    let due = template(&book, "amount_due").clone();
    let due_line = |code: &str| -> i64 {
        due["lines"]
            .as_array()
            .expect("lines")
            .iter()
            .find(|line| line["account_code"] == code)
            .and_then(|line| line["id"].as_i64())
            .unwrap_or_else(|| panic!("template line {code}"))
    };
    commit(
        db,
        services,
        &member,
        ENTRY_PREPARE,
        &json!({
            "group_id": group,
            "template_id": due["id"],
            "period": "2026-12",
            "description": "Mismatched intercompany pair",
            "lines": [
                {"template_line_id": due_line("1131"), "counterpart_member_id": member_id(&book, 1), "amount": "120"},
                {"template_line_id": due_line("2111"), "counterpart_member_id": member_id(&book, 2), "amount": "100"},
                {"template_line_id": due_line("1000"), "counterpart_member_id": member_id(&book, 2), "amount": "20"},
            ],
        }),
    )
    .await?;

    let sales = template(&book, "sales_purchases").clone();
    commit(
        db,
        services,
        &member,
        ENTRY_PREPARE,
        &json!({
            "group_id": group,
            "template_id": sales["id"],
            "period": "2026-12",
            "description": "Three companies on one entry",
            "lines": [
                {"template_line_id": sales["lines"][0]["id"], "counterpart_member_id": member_id(&book, 1), "amount": "50"},
                {"template_line_id": sales["lines"][1]["id"], "counterpart_member_id": member_id(&book, 2), "amount": "25"},
                {"template_line_id": sales["lines"][2]["id"], "counterpart_member_id": member_id(&book, 3), "amount": "25"},
            ],
        }),
    )
    .await?;

    let dividend = template(&book, "dividend").clone();
    commit(
        db,
        services,
        &member,
        ENTRY_PREPARE,
        &json!({
            "group_id": group,
            "template_id": dividend["id"],
            "period": "2026-12",
            "description": "Dividend",
            "lines": [
                {"template_line_id": dividend["lines"][0]["id"], "counterpart_member_id": member_id(&book, 1), "amount": "100"},
                {"template_line_id": dividend["lines"][1]["id"], "counterpart_member_id": member_id(&book, 2), "amount": "100"},
                {"template_line_id": dividend["lines"][2]["id"], "counterpart_member_id": member_id(&book, 2), "amount": "50"},
                {"template_line_id": dividend["lines"][3]["id"], "counterpart_member_id": member_id(&book, 1), "amount": "50"},
            ],
        }),
    )
    .await?;

    let read = contracts
        .read(
            db,
            &member,
            INTERCOMPANY_CHECK,
            &json!({"group_id": group, "period": "2026-12"}),
        )
        .await?;
    let check = &read["result"]["check"];
    assert_eq!(check["period"], "2026-12");
    assert_eq!(check["currency_code"], "MYR");
    let pairs = check["pairs"].as_array().expect("pairs");
    let matched = pairs
        .iter()
        .find(|pair| {
            pair["template_id"] == fee["id"]
                && pair["kind"] == "income_expense"
                && pair["first_company_id"] == 1
                && pair["second_company_id"] == 2
        })
        .unwrap_or_else(|| panic!("matched pair: {pairs:?}"));
    assert_eq!(matched["first_role"], "Income");
    assert_eq!(matched["first_amount"], "100");
    assert_eq!(matched["second_role"], "Expense");
    assert_eq!(matched["second_amount"], "100");
    assert_eq!(matched["difference"], "0");
    assert_eq!(matched["matched"], true);
    let mismatched = pairs
        .iter()
        .find(|pair| {
            pair["template_id"] == due["id"]
                && pair["kind"] == "receivable_payable"
                && pair["first_company_id"] == 1
                && pair["second_company_id"] == 2
        })
        .unwrap_or_else(|| panic!("mismatched pair: {pairs:?}"));
    assert_eq!(mismatched["first_role"], "Receivable");
    assert_eq!(mismatched["first_amount"], "120");
    assert_eq!(mismatched["second_role"], "Payable");
    assert_eq!(mismatched["second_amount"], "100");
    assert_eq!(mismatched["difference"], "20");
    assert_eq!(mismatched["matched"], false);
    let grouped: Vec<&Value> = pairs
        .iter()
        .filter(|pair| pair["template_id"] == sales["id"])
        .collect();
    assert_eq!(grouped.len(), 1, "one group row: {pairs:?}");
    assert_eq!(grouped[0]["first_company_id"], 1);
    assert_eq!(grouped[0]["second_company_id"], 0);
    assert_eq!(grouped[0]["second_company_name"], "Company 002 + 1 more");
    assert_eq!(grouped[0]["first_amount"], "50");
    assert_eq!(grouped[0]["second_amount"], "50");
    assert_eq!(grouped[0]["matched"], true);
    let kinds: Vec<&Value> = pairs
        .iter()
        .filter(|pair| pair["template_id"] == dividend["id"])
        .map(|pair| &pair["kind"])
        .collect();
    assert_eq!(
        kinds,
        ["receivable_payable"],
        "no one-sided check: {pairs:?}"
    );
    assert_eq!(check["unassigned"].as_array().expect("unassigned").len(), 0);

    println!("== 14. The check page and its CSV show the same pair table");
    let path = HashMap::from([("id".to_string(), group.to_string())]);
    let query = HashMap::from([("period".to_string(), "2026-12".to_string())]);
    println!("== 15. Each company keeps its own book with figures (the fixture sets them up)");
    for company in 1..=11 {
        give_desk(db, 1, MANAGER, company).await?;
    }
    let manager = sign_in(db, services, 1, MANAGER).await?;
    let mut charts: HashMap<i64, HashMap<String, i64>> = HashMap::new();
    for company in 1..=11 {
        charts.insert(company, set_up(db, services, &manager, company).await?);
    }
    for company in 1..=9 {
        let chart = charts[&company].clone();
        post(
            db,
            services,
            &manager,
            company,
            date(2026, 3, 10),
            "Sales",
            chart["1000"],
            chart["4000"],
            10_000 + company * 1_000,
        )
        .await?;
    }
    // The adjustment company holds the eliminations as ordinary entries.
    let chart = charts[&10].clone();
    post(
        db,
        services,
        &manager,
        10,
        date(2026, 3, 10),
        "Eliminate intercompany sales",
        chart["4000"],
        chart["1000"],
        500,
    )
    .await?;
    // The associate is never summed line by line.
    let chart = charts[&11].clone();
    post(
        db,
        services,
        &manager,
        11,
        date(2026, 3, 10),
        "Associate sales",
        chart["1000"],
        chart["4000"],
        9_999,
    )
    .await?;
    // A second fiscal year in Company 001, so a comparative has a prior year.
    let ledger = services.get::<Ledger>(LEDGER)?;
    ledger
        .open_fiscal_year(
            db,
            &manager,
            1,
            &NewFiscalYear {
                start_date: None,
                end_date: None,
            },
        )
        .await?;
    let chart = charts[&1].clone();
    post(
        db,
        services,
        &manager,
        1,
        date(2027, 2, 1),
        "Sales 2027",
        chart["1000"],
        chart["4000"],
        7_000,
    )
    .await?;

    println!("== 16. The consolidated profit and loss: members, adjustment, group total");
    // The person reads every member: ledger view for all companies. User 2
    // (the walkthrough viewer) is the person here, because the group proof's
    // user 3 has no Person to hold a company desk.
    for capability in [bilibi_finance_ledger::VIEW, VIEW] {
        grants
            .set_direct(db, &admin, 2, capability, Some(Direct::Allow(Reach::All)))
            .await?;
    }
    for company in 1..=11 {
        give_desk(db, 1, 2, company).await?;
    }
    let reader = sign_in(db, services, 1, 2).await?;
    let contracts =
        services.get::<bilibi_agent_api::page::PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let read = contracts
        .read(
            db,
            &reader,
            CONSOLIDATED,
            &json!({
                "company_id": 1,
                "group_id": group,
                "report": "profit_and_loss",
                "anchor": "2026-12-31",
            }),
        )
        .await?;
    let statement = &read["result"]["statement"];
    let note = &statement["consolidation"];
    let listed = note["members"].as_array().expect("members");
    assert_eq!(listed.len(), 10, "{statement}");
    assert_eq!(note["associates"].as_array().map(Vec::len), Some(1));
    assert_eq!(note["group_total"], 10);
    assert_eq!(listed[9]["adjustment"], true);
    assert_eq!(
        note["member_window"],
        json!({"from": "2026-01-01", "to": "2026-12-31"})
    );
    let sales = amounts(statement, "4000");
    assert_eq!(sales.len(), 11);
    let mut expected = 0;
    for company in 1..=9 {
        let own = 10_000 + company * 1_000;
        assert_eq!(amount_of(&sales[(company - 1) as usize]), own);
        expected += own;
    }
    assert_eq!(amount_of(&sales[9]), -500, "the adjustment column");
    expected -= 500;
    assert_eq!(amount_of(&sales[10]), expected, "the group total");
    assert_ne!(
        amount_of(&sales[10]),
        expected + 9_999,
        "the associate is never summed"
    );

    println!("== 17. The consolidated balance sheet ties out");
    let read = contracts
        .read(
            db,
            &reader,
            CONSOLIDATED,
            &json!({
                "company_id": 1,
                "group_id": group,
                "report": "balance_sheet",
                "anchor": "2026-12-31",
            }),
        )
        .await?;
    let statement = &read["result"]["statement"];
    let cash = amounts(statement, "1000");
    assert_eq!(amount_of(&cash[10]), expected);
    assert_eq!(
        amount_of(statement["earnings"][10].as_str().expect("earnings")),
        expected
    );
    assert_eq!(
        amount_of(statement["total_assets"][10].as_str().expect("assets")),
        expected
    );
    assert_eq!(
        amount_of(
            statement["total_liabilities_and_equity"][10]
                .as_str()
                .expect("liabilities and equity")
        ),
        expected
    );

    println!("== 18. A fiscal comparative layout over the group total");
    let read = contracts
        .read(
            db,
            &reader,
            CONSOLIDATED,
            &json!({
                "company_id": 1,
                "group_id": group,
                "report": "profit_and_loss",
                "anchor": "2027-06-30",
                "columns": [
                    {"kind":"actual","fiscal_offset":0,"period":"ytd","mode":"ytd"},
                    {"kind":"actual","fiscal_offset":-1,"period":"ytd","mode":"ytd"},
                    {"kind":"difference","left":1,"right":2},
                    {"kind":"percent","left":1,"right":2}
                ],
            }),
        )
        .await?;
    let statement = &read["result"]["statement"];
    let labels = statement["comparative"]["labels"]
        .as_array()
        .expect("labels")
        .len();
    assert_eq!(labels, 4);
    let sales = amounts(statement, "4000");
    let current = amount_of(&sales[0]);
    let prior = amount_of(&sales[1]);
    assert_eq!(current, 7_000, "BASE year to date");
    assert_eq!(prior, expected, "BASE-1 year to date is every member");
    assert_eq!(amount_of(&sales[2]), current - prior);
    let percent = (Decimal::from(current - prior) / Decimal::from(prior) * Decimal::ONE_HUNDRED)
        .round_dp_with_strategy(2, rust_decimal::RoundingStrategy::MidpointAwayFromZero);
    assert_eq!(decimal_of(&sales[3]).round_dp(2), percent);

    println!("== 19. A member column drilled to its window, and to its entries");
    let read = contracts
        .read(
            db,
            &reader,
            CONSOLIDATED,
            &json!({
                "company_id": 1,
                "group_id": group,
                "report": "profit_and_loss",
                "anchor": "2026-12-31",
                "members": true,
                "member_from": "2026-01-01",
                "member_to": "2026-06-30",
            }),
        )
        .await?;
    let statement = &read["result"]["statement"];
    assert_eq!(
        statement["consolidation"]["member_window"],
        json!({"from": "2026-01-01", "to": "2026-06-30"})
    );
    let sales = amounts(statement, "4000");
    assert_eq!(amount_of(&sales[0]), 11_000);
    let reports =
        services.get::<bilibi_finance_reports::Reports>(bilibi_finance_reports::SERVICE)?;
    let activity = reports
        .account_activity(
            db,
            &reader,
            1,
            charts[&1]["4000"],
            &bilibi_finance_reports::ActivityQuery {
                from: Some(date(2026, 1, 1)),
                to: Some(date(2026, 6, 30)),
                through_entry_number: None,
                exclude_closing: true,
                dimensions: Vec::new(),
                limit: Some(100),
                after: None,
            },
        )
        .await?;
    assert_eq!(
        (activity.credits - activity.debits).amount(),
        Decimal::from(11_000)
    );

    println!("== 20. The Consolidated view renders for the person");
    let authentication = services.get::<Authentication>("base/tenancy.authentication")?;
    let client = db.get().await?;
    let person = authentication
        .authenticate_session(&**client, 1, 2, None, Some(1), String::new())
        .await?;
    let person_token = session_token(&person);
    let report_pages = services.get::<PageService<Scope, Error>>("finance/reports.pages")?;
    let report_query = HashMap::from([
        ("view".to_owned(), "consolidated".to_owned()),
        ("group".to_owned(), group.to_string()),
        ("report".to_owned(), "profit_and_loss".to_owned()),
    ]);
    let mut page = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&member),
            operation: "intercompany",
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .expect("intercompany live state");
    let html = page
        .update(LiveRequest {
            db,
            scope: &member,
            credential: &token,
            input: LiveInput::Refresh,
        })
        .await?;
    for expected in [
        "Intercompany check",
        "Company pairs",
        "Download CSV",
        "20.00",
        "Intercompany accounting fee",
        "Company 001 ↔ Company 002",
        "Company 002 + 1 more",
    ] {
        assert!(html.html.contains(expected), "{expected}: {}", html.html);
    }
    let downloads = services.get::<bilibi_ui::download::DownloadService<Scope, Error>>(
        "finance/consolidation.intercompany-downloads",
    )?;
    let file = downloads
        .0
        .serve(bilibi_ui::download::DownloadRequest {
            operation: "intercompany",
            scope: &member,
            path: &path,
            query: &query,
            db,
        })
        .await?;
    assert_eq!(file.content_type, "text/csv");
    let csv = String::from_utf8(file.bytes).expect("UTF-8 CSV");
    assert!(csv.starts_with("Row,Template,Kind"), "{csv}");
    assert!(csv.contains("Intercompany amount due from/(to)"), "{csv}");
    assert!(csv.contains(",20,no"), "{csv}");

    let mut page = report_pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&person),
            operation: "reports",
            path: &HashMap::new(),
            query: &report_query,
            body: &[],
            framed: false,
        })
        .await?
        .expect("reports live state");
    let html = page
        .update(LiveRequest {
            db,
            scope: &person,
            credential: &person_token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(html.html.contains("Orchard Group"), "{}", html.html);
    assert!(html.html.contains("Group total"), "{}", html.html);
    assert!(html.html.contains("Consolidated"), "{}", html.html);
    assert!(
        html.html.contains("Members and group total"),
        "{}",
        html.html
    );
    assert!(html.html.contains("company=1"), "{}", html.html);

    println!("Consolidation walkthrough proof passed.");
    if std::env::args().any(|arg| arg == "serve") {
        println!(
            "Consolidation browser fixture: {origin}; staff@example.test; password bilibi-dev"
        );
        axum::serve(
            tokio::net::TcpListener::bind(std::env::var("BIND_ADDR")?).await?,
            bilibi_web::staff_router(app),
        )
        .await?;
    }
    Ok(())
}
