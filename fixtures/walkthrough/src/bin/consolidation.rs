//! Disposable walkthrough proof for `finance/consolidation`: the SBG-shaped
//! group (nine full members, one adjustment company and one equity-accounted
//! associate) set up on the walkthrough fixture companies by a first-time
//! Finance person who has a role but no company desk, then read back through
//! the operation contracts and the mounted page.
use bilibi_authz::grants::{Direct, Grants};
use bilibi_authz::Reach;
use bilibi_database::Error;
use bilibi_finance_consolidation::{MANAGE, PAGES, VIEW};
use bilibi_finance_walkthrough_fixture::{
    commit_write_operation, install, preview_write_operation, session_token, sign_in,
    without_step_up,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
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
    for capability in [VIEW, MANAGE] {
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
    let group_input = json!({"name": "SBG Group", "parent_label": "SBG CONSO"});
    let preview =
        preview_write_operation(db, services, &member, CREATE_GROUP, &group_input).await?;
    assert_eq!(preview["valid"], true, "group preview: {preview}");
    let committed =
        commit_write_operation(db, services, &member, CREATE_GROUP, &group_input).await?;
    let group = record(&committed)["id"].as_i64().expect("group id");
    assert_eq!(record(&committed)["parent_label"], "SBG CONSO");

    println!("== 2. The SBG-shaped tree: 9 full members, SBCA-style adjustment, LISB associate");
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
    assert_eq!(read["name"], "SBG Group");
    assert_eq!(read["parent_label"], "SBG CONSO");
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
    let lisb = members
        .iter()
        .find(|member| member["company_id"] == 11)
        .expect("associate member");
    assert_eq!(lisb["method"], "equity");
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

    println!("== 6. The page renders and opens its dialogs for that person");
    let pages = services.get::<PageService<Scope, Error>>(PAGES)?;
    let mut page = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&member),
            operation: "groups",
            path: &HashMap::new(),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .expect("consolidation live state");
    let html = page
        .update(LiveRequest {
            db,
            scope: &member,
            credential: &token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(html.html.contains("SBG Group"), "{}", html.html);
    assert!(html.html.contains("SBG CONSO"));
    assert!(html.html.contains("Add member"));
    let opened = page
        .update(LiveRequest {
            db,
            scope: &member,
            credential: &token,
            input: LiveInput::Event(&json!({"type": "add_member", "group": group.to_string()})),
        })
        .await?;
    assert!(
        opened.html.contains("Add a group member"),
        "{}",
        opened.html
    );
    assert!(opened.html.contains("Company *"));
    let removing = page
        .update(LiveRequest {
            db,
            scope: &member,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type": "ask_remove_member",
                "member": associate["id"].to_string(),
            })),
        })
        .await?;
    assert!(
        removing
            .html
            .contains("Remove this company from the group?"),
        "{}",
        removing.html
    );

    println!("Consolidation walkthrough proof passed.");
    Ok(())
}
