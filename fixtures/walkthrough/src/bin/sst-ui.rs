//! NS3 running-app proof on a disposable database, never a product seed.
//! Run `cargo run -p bilibi-finance-walkthrough-fixture --bin sst` first: it
//! records the registrations, mappings, documents and returns through the
//! real facades. `--bin sst-ui` then proves the mounted SST page states and
//! downloads against those records and serves the composed app.
//! `deny <capability>` / `restore <capability>` withdraw or restore one of the
//! manager's grants, so a revoked grant can be shown mid-page, and
//! `post <date>` posts a manual sales tax entry that an open page follows.
use bilibi_authz::{grants::Grants, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_database::Error;
use bilibi_finance_ledger::{Ledger, Money, NewEntry, NewLine, PostOptions};
use bilibi_finance_sst::{ReturnStatus, Sst};
use bilibi_finance_walkthrough_fixture::{install, sign_in, COMPANY};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    download::{DownloadRequest, DownloadService, FileBody},
    page::{LiveInput, LiveRequest, LiveState, PageRequest, PageService},
};
use std::collections::HashMap;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();
// The manager holds every SST capability, as in the NS1/NS2 proof.
inventory::submit! { Contribution::new(VOCABULARY,"walkthrough.fixture.finance.sst",Provenance {module:"finance/sst",source:file!(),line:line!()},&VocabularyContribution {
    domains:&[],verbs:&[],capabilities:&[],system_principals:&[],
    roles:&[
        RoleDefinition {code:"manager",name:"manager",description:"Walkthrough fixture role",grant_all:false,capabilities:&bilibi_finance_sst::CAPABILITIES},
    ],
}) }

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

/// What a reader needs to see every SST figure, and nothing more.
const VIEWER_GRANTS: [&str; 4] = [
    bilibi_finance_sst::VIEW,
    "finance.ledger.view",
    "finance.receivables.view",
    "finance.payables.view",
];

async fn event(
    db: &mut bilibi_database::Db,
    state: &mut Box<dyn LiveState<Scope, Error>>,
    scope: &Scope,
    value: serde_json::Value,
) -> Outcome<bilibi_ui::page::LiveBody> {
    let token = bilibi_finance_walkthrough_fixture::session_token(scope);
    Ok(state
        .update(LiveRequest {
            db,
            scope,
            credential: &token,
            input: LiveInput::Event(&value),
        })
        .await?)
}

async fn mount(
    db: &mut bilibi_database::Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
    operation: &'static str,
    path: &HashMap<String, String>,
) -> Outcome<Box<dyn LiveState<Scope, Error>>> {
    let query = HashMap::new();
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let token = bilibi_finance_walkthrough_fixture::session_token(scope);
    state
        .update(LiveRequest {
            db,
            scope,
            credential: &token,
            input: LiveInput::Refresh,
        })
        .await?;
    Ok(state)
}

async fn download(
    db: &mut bilibi_database::Db,
    files: &DownloadService<Scope, Error>,
    scope: &Scope,
    operation: &'static str,
    id: i64,
) -> Result<FileBody, Error> {
    let path = HashMap::from([("id".into(), id.to_string())]);
    let query = HashMap::new();
    files
        .0
        .serve(DownloadRequest {
            db,
            operation,
            scope,
            path: &path,
            query: &query,
        })
        .await
}

async fn render(
    db: &mut bilibi_database::Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
    operation: &'static str,
    path: &HashMap<String, String>,
) -> Outcome<String> {
    let query = HashMap::new();
    Ok(pages
        .0
        .render(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .html)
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://localhost:4316".into());
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    let services = &app.services;
    install(db, services).await?;
    // Only identity fixtures use SQL; every Finance record comes from facades.
    db.get().await?.batch_execute(
        "INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES(4,1,'person_4','Alex Admin','human','admin@example.test'),(5,1,'person_5','Lee Viewer','human','viewer@example.test') ON CONFLICT DO NOTHING;
         INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title,work_email) VALUES(3,1,4,1,'Reviewer','admin@example.test'),(4,1,5,1,'Reader','viewer@example.test') ON CONFLICT DO NOTHING;
         UPDATE users SET person_id=4 WHERE tenant_id=1 AND id=4 AND person_id IS NULL; INSERT INTO user_desks(tenant_id,user_id,company_id) SELECT tenant_id,id,1 FROM users WHERE tenant_id=1 AND id=4 ON CONFLICT DO NOTHING;
         UPDATE users SET person_id=5 WHERE tenant_id=1 AND id=2 AND person_id IS NULL; INSERT INTO user_desks(tenant_id,user_id,company_id) SELECT tenant_id,id,1 FROM users WHERE tenant_id=1 AND id=2 ON CONFLICT DO NOTHING;
         SELECT setval(pg_get_serial_sequence('persons','id'),(SELECT max(id) FROM persons));
         SELECT setval(pg_get_serial_sequence('person_affiliations','id'),(SELECT max(id) FROM person_affiliations))"
    ).await?;
    let manager = sign_in(db, services, 1, 1).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    for key in VIEWER_GRANTS {
        grants
            .set_direct(
                db,
                &admin,
                2,
                key,
                Some(bilibi_authz::grants::Direct::Allow(
                    bilibi_authz::Reach::All,
                )),
            )
            .await?;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("deny") | Some("restore") => {
            let key = args.get(1).ok_or(Error::Invalid)?;
            grants
                .set_direct(
                    db,
                    &admin,
                    1,
                    key,
                    (args[0] == "deny").then_some(bilibi_authz::grants::Direct::Deny),
                )
                .await?;
            println!("{} {key}", args[0]);
            return Ok(());
        }
        // A manual sales tax entry from another session: an open return's
        // page reads its figures again on the posting notice.
        Some("post") => {
            let entry_date = args.get(1).ok_or(Error::Invalid)?.parse()?;
            let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
            let units = ledger.get_book(db, &manager, COMPANY).await?.minor_units;
            let accounts = ledger.list_accounts(db, &manager, COMPANY).await?;
            let account = |code: &str| {
                accounts
                    .iter()
                    .find(|a| a.code == code)
                    .map(|a| a.id)
                    .ok_or(Error::NotFound)
            };
            let entry = ledger
                .post_entry(
                    db,
                    &manager,
                    COMPANY,
                    &NewEntry {
                        entry_date,
                        description: "Sales tax correction without a document".into(),
                        reference: None,
                        lines: vec![
                            NewLine::debit(account("2110")?, Money::parse("5", units)?),
                            NewLine::credit(account("1000")?, Money::parse("5", units)?),
                        ],
                    },
                    &PostOptions::default(),
                )
                .await?;
            println!("posted entry {}", entry.entry_number);
            return Ok(());
        }
        None | Some("--check") => (),
        _ => return Err(Error::Invalid.into()),
    }
    let sst = services.get::<Sst>(bilibi_finance_sst::SERVICE)?;
    let returns = sst
        .list_returns(db, &manager, COMPANY, None, Some(500), None)
        .await?;
    let finalised = returns
        .iter()
        .rev()
        .find(|r| {
            // The latest version, with no amendment of its period open yet.
            r.status == ReturnStatus::Finalised
                && r.superseded_by_return_id.is_none()
                && !returns.iter().any(|o| {
                    o.status == ReturnStatus::Open
                        && o.tax_type == r.tax_type
                        && o.period_start == r.period_start
                })
        })
        .ok_or("run `--bin sst` on this database first")?;
    let discarded = returns
        .iter()
        .find(|r| r.status == ReturnStatus::Discarded)
        .ok_or("run `--bin sst` on this database first")?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let staff = sign_in(db, services, 1, 3).await?;
    let pages = services.get::<PageService<Scope, Error>>("finance/sst.pages")?;
    let none = HashMap::new();

    // Returns page: the manager prepares; a reader sees the withheld sentence,
    // and a forged prepare from the reader's page is refused and opens nothing.
    let html = render(db, &pages, &manager, "returns", &none).await?;
    assert!(html.contains("id=\"sst-periods-table\"") && html.contains("id=\"sst-return-new\""));
    assert!(html.contains(&format!("id=\"return-{}\"", finalised.return_number)));
    let html = render(db, &pages, &viewer, "returns", &none).await?;
    assert!(html.contains("sst-prepare-forbidden") && !html.contains("sst-return-new"));
    let mut state = mount(db, &pages, &viewer, "returns", &none).await?;
    let start = sst
        .taxable_periods(db, &viewer, COMPANY, None, Some(1))
        .await?
        .remove(0)
        .period_start;
    let body = event(
        db,
        &mut state,
        &viewer,
        serde_json::json!({"type": "prepare", "period": format!("sales_tax|{start}")}),
    )
    .await?;
    assert!(body.html.contains("You do not have permission to do that."));
    let after = sst
        .list_returns(db, &manager, COMPANY, None, Some(500), None)
        .await?;
    assert_eq!(after.len(), returns.len());
    println!("returns page: reader sees no prepare control; a forged prepare is refused and opens nothing");

    // Return page: the finalised version shows its snapshot and Amend; the
    // reader sees it without Amend; a reason dialog refuses a blank reason.
    let path = HashMap::from([("id".into(), finalised.id.to_string())]);
    let html = render(db, &pages, &manager, "return", &path).await?;
    assert!(html.contains("sst-return-items-table") && html.contains("id=\"sst-return-amend\""));
    let html = render(db, &pages, &viewer, "return", &path).await?;
    assert!(html.contains("sst-return-items-table") && !html.contains("id=\"sst-return-amend\""));
    let mut state = mount(db, &pages, &manager, "return", &path).await?;
    event(
        db,
        &mut state,
        &manager,
        serde_json::json!({"type": "open_modal", "modal": "amend"}),
    )
    .await?;
    let body = event(
        db,
        &mut state,
        &manager,
        serde_json::json!({"type": "submit_reason", "reason[reason]": ""}),
    )
    .await?;
    assert!(body.html.contains("Refused: reason") && body.html.contains("sst-reason-modal"));
    let still = sst.get_return(db, &manager, COMPANY, finalised.id).await?;
    assert_eq!(still.tax_return.superseded_by_return_id, None);
    println!(
        "return page: snapshot shown; amend refused without a reason, dialog kept, nothing opened"
    );

    // Filing on the page: the dialog keeps a refusal beside its field, the
    // record then shows on the page, and the agent operation reads the same way.
    assert!(!render(db, &pages, &viewer, "return", &path)
        .await?
        .contains("id=\"sst-filing-new\""));
    let mut state = mount(db, &pages, &manager, "return", &path).await?;
    event(
        db,
        &mut state,
        &manager,
        serde_json::json!({"type": "new_filing"}),
    )
    .await?;
    let filed_as = if finalised.amends_return_id.is_some() {
        "amendment"
    } else {
        "original"
    };
    let body = event(
        db,
        &mut state,
        &manager,
        serde_json::json!({"type": "record_filing", "filing[filed_as]": filed_as, "filing[filed_on]": "", "filing[acknowledgement]": "ACK-PAGE-1"}),
    )
    .await?;
    assert!(body.html.contains("sst-filing-modal") && body.html.contains("is required"));
    let body = event(
        db,
        &mut state,
        &manager,
        serde_json::json!({"type": "record_filing", "filing[filed_as]": filed_as, "filing[filed_on]": "2026-04-02", "filing[acknowledgement]": "ACK-PAGE-1"}),
    )
    .await?;
    assert!(!body.html.contains("sst-filing-modal"));
    assert!(body.html.contains("Filing recorded for version") && body.html.contains("ACK-PAGE-1"));
    let filed = bilibi_finance_walkthrough_fixture::commit_write_operation(
        db,
        services,
        &manager,
        "finance.sst.filing.record",
        &serde_json::json!({
            "company_id": COMPANY,
            "return_id": finalised.id,
            "filed_as": filed_as,
            "filed_on": "2026-04-03",
            "acknowledgement": "ACK-AGENT-1",
        }),
    )
    .await?;
    assert!(filed["result"]["record"]
        .get("recorded_by_user_id")
        .is_none());
    let html = render(db, &pages, &viewer, "return", &path).await?;
    assert!(html.contains("ACK-AGENT-1") && html.contains("ACK-PAGE-1"));
    println!("filing: recorded from the page and from the agent operation; a reader sees both and no add control");

    // Downloads: every request asks the facade again.
    let files = services.get::<DownloadService<Scope, Error>>("finance/sst.files")?;
    let csv = download(db, &files, &manager, "csv", finalised.id).await?;
    let headers = csv.headers();
    println!("csv: {} bytes, {:?}", csv.bytes.len(), headers);
    assert!(String::from_utf8(csv.bytes)?.contains("Finalised, version"));
    let print = download(db, &files, &viewer, "print", finalised.id).await?;
    assert!(print
        .headers()
        .iter()
        .any(|(k, v)| *k == "content-disposition" && v.starts_with("inline;")));
    assert!(matches!(
        download(db, &files, &staff, "csv", finalised.id).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        download(db, &files, &manager, "csv", discarded.id).await,
        Err(Error::NotFound)
    ));
    println!("downloads: CSV attachment and inline print page; unaffiliated account refused; discarded return not exported");

    // #254 shared SST WriteHandlers: exercise registration, mapping, adjustment add/withdraw,
    // amend, discard, redacted outputs, and NotFound when sst.view is absent on refused state transitions.
    let reg = sst
        .get_registration(db, &manager, COMPANY)
        .await?
        .ok_or("expected SST registration")?;
    let reg_json = bilibi_finance_walkthrough_fixture::commit_write_operation(
        db,
        services,
        &manager,
        "finance.sst.registration.set",
        &serde_json::json!({
            "company_id": COMPANY,
            "sales_tax_number": reg.sales_tax_number,
            "service_tax_number": reg.service_tax_number,
            "period_months": reg.period_months,
            "period_start": reg.period_start.to_string(),
            "service_tax_basis": reg.service_tax_basis,
            "reason": "Agent operation check",
        }),
    )
    .await?;
    for hidden in ["recorded_by_user_id", "recorded_by_impersonator_id"] {
        assert!(reg_json["result"]["record"].get(hidden).is_none());
    }
    if let Some(mapping) = sst
        .list_mappings(db, &manager, COMPANY, None, None)
        .await?
        .into_iter()
        .next()
    {
        let map_json = bilibi_finance_walkthrough_fixture::commit_write_operation(
            db,
            services,
            &manager,
            "finance.sst.mapping.set",
            &serde_json::json!({
                "company_id": COMPANY,
                "source": match mapping.source {
                    bilibi_finance_sst::TaxSource::Receivables => "receivables",
                    bilibi_finance_sst::TaxSource::Payables => "payables",
                },
                "tax_code_id": mapping.tax_code_id,
                "box": mapping.box_key,
                "reason": "Mapping redaction check",
            }),
        )
        .await?;
        for hidden in ["recorded_by_user_id", "recorded_by_impersonator_id"] {
            assert!(map_json["result"]["record"].get(hidden).is_none());
        }
    }
    let amended = bilibi_finance_walkthrough_fixture::commit_write_operation(
        db,
        services,
        &manager,
        "finance.sst.return.amend",
        &serde_json::json!({
            "company_id": COMPANY,
            "return_id": finalised.id,
            "reason": "Walkthrough amendment check",
        }),
    )
    .await?;
    let amend_id = amended["result"]["record"]["id"]
        .as_i64()
        .ok_or("missing amended return id")?;
    for hidden in [
        "prepared_by_user_id",
        "finalised_by_user_id",
        "discarded_by_user_id",
    ] {
        assert!(amended["result"]["record"].get(hidden).is_none());
    }
    let added_adj = bilibi_finance_walkthrough_fixture::commit_write_operation(
        db,
        services,
        &manager,
        "finance.sst.adjustment.add",
        &serde_json::json!({
            "company_id": COMPANY,
            "return_id": amend_id,
            "box": "13a",
            "tax_amount": "12.50",
            "description": "Walkthrough adjustment check",
        }),
    )
    .await?;
    let adj_id = added_adj["result"]["record"]["id"]
        .as_i64()
        .ok_or("missing adjustment id")?;
    for hidden in ["created_by_user_id", "withdrawn_by_user_id"] {
        assert!(added_adj["result"]["record"].get(hidden).is_none());
    }
    let withdrawn_adj = bilibi_finance_walkthrough_fixture::commit_write_operation(
        db,
        services,
        &manager,
        "finance.sst.adjustment.withdraw",
        &serde_json::json!({
            "company_id": COMPANY,
            "adjustment_id": adj_id,
            "reason": "Remove check adjustment",
        }),
    )
    .await?;
    assert!(withdrawn_adj["result"]["record"]
        .get("withdrawn_by_user_id")
        .is_none());
    let admin = sign_in(db, services, 1, 4).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants
        .set_direct(
            db,
            &admin,
            1,
            bilibi_finance_sst::VIEW,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let no_view_discard = bilibi_finance_walkthrough_fixture::commit_write_operation(
        db,
        services,
        &manager,
        "finance.sst.return.discard",
        &serde_json::json!({
            "company_id": COMPANY,
            "return_id": discarded.id,
            "reason": "Missing view must return NotFound",
        }),
    )
    .await;
    grants
        .set_direct(db, &admin, 1, bilibi_finance_sst::VIEW, None)
        .await?;
    assert!(
        matches!(
            no_view_discard
                .as_ref()
                .err()
                .and_then(|e| e.downcast_ref::<bilibi_agent_api::Error>()),
            Some(bilibi_agent_api::Error::NotFound)
        ),
        "expected NotFound without sst.view on already-discarded return, got {no_view_discard:?}"
    );
    let discarded_amend = bilibi_finance_walkthrough_fixture::commit_write_operation(
        db,
        services,
        &manager,
        "finance.sst.return.discard",
        &serde_json::json!({
            "company_id": COMPANY,
            "return_id": amend_id,
            "reason": "Clean up walkthrough amendment",
        }),
    )
    .await?;
    assert_eq!(discarded_amend["result"]["record"]["status"], "discarded");
    println!("SST shared write operations, redaction, and NotFound view-gate passed");

    println!("Fixture accounts: manager@example.test (every SST capability), viewer@example.test (view only); the walkthrough fixture's password applies");
    println!(
        "Finalised return: {origin}/finance/sst/returns/{}",
        finalised.id
    );
    if std::env::args().any(|a| a == "--check") {
        return Ok(());
    }
    let listener = tokio::net::TcpListener::bind(
        std::env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:4316".into()),
    )
    .await?;
    println!("SST UI listening at {origin}");
    axum::serve(listener, bilibi_web::staff_router(app)).await?;
    Ok(())
}
