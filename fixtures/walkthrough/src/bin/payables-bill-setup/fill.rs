//! Exercise the real upload, local PDF reader, AI gateway and page. Only
//! the model endpoint is a stand-in, bound to an ephemeral loopback port.
use super::*;
use axum::{extract::State, routing::post, Json, Router};
use bilibi_agent_api::page::PageContracts;
use bilibi_base::artifacts::pdf::{render, Block, Document};
use bilibi_database::MutationBoundary;
use bilibi_finance_walkthrough_fixture::{attachments::configure_storage, session_token};
use bilibi_module_registry::Services;
use bilibi_settings::{Settings, Target};
use bilibi_ui::{page::LiveState, ClientEntry, UploadBudget};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::time::{sleep, timeout};

const KEY: &str = "finance.payables.bill.suggest";
const SELLER: &str = "North Paper (setup-party)";
type Calls = Arc<AtomicUsize>;
type Bills = dyn LiveState<Scope, Error>;

async fn answer(State(calls): State<Calls>, Json(body): Json<Value>) -> Json<Value> {
    calls.fetch_add(1, Ordering::SeqCst);
    assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    let text = body["messages"][1]["content"].as_str().unwrap();
    assert!(!text.contains("Office supplies"));
    let slow = text.contains("Timeout");
    sleep(if slow {
        Duration::from_secs(9)
    } else {
        Duration::from_millis(500)
    })
    .await;
    let details = json!({"one_invoice":true,"supplier":SELLER,"number":"00034",
        "date":if text.contains("03/04/2026"){"03/04/2026"}else{"2026-03-14"},
        "due":"2026-04-14","currency":"USD","total":"108.00"});
    Json(json!({"choices":[{"message":{"role":"assistant","content":details.to_string()}}]}))
}

async fn configure(
    db: &mut Db,
    services: &Services,
    admin: &Scope,
    manager: &Scope,
    calls: Calls,
) -> Outcome<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let app = Router::new()
        .route("/v1/chat/completions", post(answer))
        .with_state(calls);
    tokio::spawn(async move { axum::serve(listener, app).await });
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    let settings = services.get::<Settings>("base/settings.store")?;
    for (target, key, value) in [
        (
            Target::Global,
            "ai.providers",
            json!([{"name":"paper","model":"fixture","base_url":url,"local":true}]),
        ),
        (Target::Global, "ai.timeout_seconds", json!(5)),
        (Target::Global, "ai.enabled", json!(true)),
        (
            Target::Company(manager.current_company().unwrap()),
            "ai.company_enabled",
            json!(true),
        ),
    ] {
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(
                client,
                admin.mutation_context("payables.walkthrough.configure"),
            )
            .await?;
        settings.put(&mut tx, admin, target, key, value).await?;
        tx.commit().await?;
    }
    Ok(())
}

fn invoice(title: &str) -> Vec<u8> {
    render(&Document {
        title: title.into(),
        metadata: Default::default(),
        blocks: vec![
            Block::Text(SELLER.into()),
            Block::Text("Invoice 00034".into()),
            Block::Text("Due 2026-04-14".into()),
            Block::Text("Net 100.00 Tax 8.00 Total USD 108.00".into()),
        ],
    })
    .unwrap()
}

async fn open(
    db: &mut Db,
    pages: &PageService<Scope, Error>,
    scope: &Scope,
) -> Outcome<Box<Bills>> {
    let empty = HashMap::new();
    let mut bills = pages
        .0
        .mount(PageRequest {
            db,
            operation: "bills",
            scope: Some(scope),
            path: &empty,
            query: &empty,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    event(db, &mut *bills, scope, json!({"type":"show_record"})).await?;
    Ok(bills)
}

async fn event(db: &mut Db, bills: &mut Bills, scope: &Scope, event: Value) -> Outcome<String> {
    let input = if event.is_null() {
        LiveInput::Refresh
    } else {
        LiveInput::Event(&event)
    };
    let body = bills
        .update(LiveRequest {
            db,
            scope,
            credential: &session_token(scope),
            input,
        })
        .await?;
    Ok(body.redirect.unwrap_or_else(|| body.html.to_string()))
}

async fn choose(
    db: &mut Db,
    bills: &mut Bills,
    scope: &Scope,
    next: &mut u64,
    bytes: &[u8],
) -> Outcome<String> {
    let files = bills.uploads().ok_or("missing file input")?;
    let size = bytes.len() as u64;
    files
        .register(
            "invoice_file",
            vec![ClientEntry {
                client_ref: format!("doc{next}"),
                name: "paper.pdf".into(),
                content_type: "application/pdf".into(),
                size,
            }],
            next,
        )
        .unwrap();
    files
        .append(*next, 0, bytes, &UploadBudget::default(), 8 << 20)
        .unwrap();
    event(db, bills, scope, Value::Null).await
}

async fn start(db: &mut Db, bills: &mut Bills, scope: &Scope, html: &str) -> Outcome<()> {
    let key = html
        .split_once("id=\"payables-fill\"")
        .ok_or("fill button missing")?
        .1
        .split_once("data-value-key=\"")
        .ok_or("missing key")?
        .1
        .split('"')
        .next()
        .unwrap();
    let click = json!({"type":"fill_file","key":key});
    let reading = event(db, bills, scope, click.clone()).await?;
    says(&reading, "Reading invoice");
    event(db, bills, scope, click).await?;
    Ok(())
}

async fn counts(db: &Db) -> Outcome<(i64, i64, i64)> {
    let c = db.get().await?;
    let row=c.query_one("SELECT (SELECT count(*) FROM finance_payables_documents),(SELECT count(*) FROM finance_attachments),(SELECT count(*) FROM finance_ledger_entries)",&[]).await?;
    Ok((row.get(0), row.get(1), row.get(2)))
}

pub(super) async fn run(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    viewer: &Scope,
    admin: &Scope,
    expense: i64,
) -> Outcome<()> {
    db.get().await?.execute("INSERT INTO platform_operator(singleton,tenant_id) VALUES(true,1) ON CONFLICT DO NOTHING",&[]).await?;
    configure_storage(
        db,
        services,
        admin,
        &std::env::var("BILIBI_ATTACHMENTS_DEMO_ROOT")?,
    )
    .await?;
    let calls = Calls::default();
    let pages = services.get::<PageService<Scope, Error>>("finance/payables.pages")?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let file = invoice("Date 2026-03-14");
    let mut next = 0;
    let mut page = open(db, &pages, scope).await?;
    let mut wake = page.subscriptions().pop().unwrap().receiver;
    let bills = &mut *page;
    let before = counts(db).await?;
    let off = choose(db, bills, scope, &mut next, &file).await?;
    not_says(&off, "Fill from file");
    configure(db, services, admin, scope, calls.clone()).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants
        .set_direct(
            db,
            admin,
            viewer.user(),
            bilibi_finance_attachments::CREATE,
            Some(Direct::Deny),
        )
        .await?;
    not_says(&dialog(db, &pages, viewer).await?, "payables-record-file");
    assert!(contracts.read(db, viewer, KEY, &json!({})).await.is_err());
    let ready = event(db, bills, scope, Value::Null).await?;
    says(&ready, "Fill from file with paper");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    println!("PASS: AI off, missing attachment grant and file selection send no text");

    start(db, bills, scope, &ready).await?;
    event(
        db,
        bills,
        scope,
        json!({"type":"edit","bill[number]":"MY-OWN"}),
    )
    .await?;
    timeout(Duration::from_secs(15), wake.recv()).await??;
    let filled = event(db, bills, scope, Value::Null).await?;
    for expected in [
        "MY-OWN",
        "2026-03-14",
        "2026-04-14",
        "Printed total: USD 108.00",
        "Undo fill",
        "Supplier · From file",
    ] {
        says(&filled, expected);
    }
    not_says(&filled, "value=\"108.00\"");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    event(
        db,
        bills,
        scope,
        json!({"type":"edit","bill[due]":"2026-05-14"}),
    )
    .await?;
    let undone = event(db, bills, scope, json!({"type":"undo_fill"})).await?;
    for expected in ["MY-OWN", "2026-05-14"] {
        says(&undone, expected);
    }
    not_says(&undone, "Printed total");
    not_says(&undone, "From file");
    println!("PASS: one call, foreign tax-inclusive total for comparison only, typing during and after fill survives Undo");

    start(db, bills, scope, &undone).await?;
    let damaged = choose(db, bills, scope, &mut next, b"%PDF-1.7\nbroken\n%%EOF").await?;
    start(db, bills, scope, &damaged).await?;
    timeout(Duration::from_secs(10), wake.recv()).await??;
    sleep(Duration::from_millis(650)).await;
    let refused = event(db, bills, scope, Value::Null).await?;
    says(&refused, "selectable text");
    not_says(&refused, "Printed total");
    says(&refused, "MY-OWN");
    let slow = choose(db, bills, scope, &mut next, &invoice("Timeout")).await?;
    start(db, bills, scope, &slow).await?;
    timeout(Duration::from_secs(15), wake.recv()).await??;
    let timed = event(db, bills, scope, Value::Null).await?;
    says(&timed, "Reading took too long");
    assert_eq!(before, counts(db).await?);
    println!(
        "PASS: replacement discards late results, damaged file and timeout leave the form usable"
    );

    // A caller with its own text uses the same registered read. A stale
    // destination may never send the document to a newly selected provider.
    let destination = contracts.read(db, scope, KEY, &json!({})).await?;
    let source =
        "North Paper (setup-party) Invoice 00034 Date 03/04/2026 Due 2026-04-14 Total USD 108.00";
    let sent = calls.load(Ordering::SeqCst);
    let stale = contracts
        .read(db, scope, KEY, &json!({"text":source,"revision":"old"}))
        .await?;
    assert_eq!(stale["result"]["status"], "unavailable");
    assert_eq!(calls.load(Ordering::SeqCst), sent);
    let read = contracts
        .read(
            db,
            scope,
            KEY,
            &json!({"text":source,"revision":destination["result"]["revision"]}),
        )
        .await?;
    assert_eq!(read["result"]["number"], "00034");
    assert!(read["result"]["date"].is_null());
    assert_eq!(calls.load(Ordering::SeqCst), sent + 1);
    println!("PASS: a text-only caller must address the current provider");

    let mut other = open(db, &pages, scope).await?;
    let mut wake = other.subscriptions().pop().unwrap().receiver;
    let bills = &mut *other;
    let ready = choose(db, bills, scope, &mut next, &file).await?;
    start(db, bills, scope, &ready).await?;
    timeout(Duration::from_secs(10), wake.recv()).await??;
    let filled = event(db, bills, scope, Value::Null).await?;
    says(&filled, "00034");
    assert_eq!(before, counts(db).await?);
    let saved=event(db,bills,scope,json!({"type":"save","bill[exchange_rate]":"4.00","bill[line_1_account]":expense.to_string(),"bill[line_1_description]":"Paper","bill[line_1_amount]":"100.00"})).await?;
    assert!(
        saved.starts_with("/finance/payables/"),
        "save refused: {}",
        saved.chars().take(240).collect::<String>()
    );
    assert_eq!(counts(db).await?, (before.0 + 1, before.1 + 1, before.2));
    let row = db
        .get()
        .await?
        .query_one(
            "SELECT sha256=encode(sha256($1),'hex') FROM finance_attachments WHERE file_name='paper.pdf'",
            &[&file],
        )
        .await?;
    assert!(row.get::<_, bool>(0));
    println!("PASS: Save draft alone kept one bill with the original file, no posting");

    let other_id = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        scope,
        COMPANY,
        "other-paper",
        "Other Paper",
    )
    .await?;
    let p = services.get::<Payables>(bilibi_finance_payables::SERVICE)?;
    let duplicate = p.get_vendor(db, scope, COMPANY, other_id).await?;
    db.get()
        .await?
        .execute(
            "UPDATE companies SET name='North  Paper (setup-party)' WHERE id=$1",
            &[&duplicate.party.id],
        )
        .await?;
    let mut duplicate = open(db, &pages, scope).await?;
    let mut wake = duplicate.subscriptions().pop().unwrap().receiver;
    let bills = &mut *duplicate;
    let ready = choose(db, bills, scope, &mut next, &invoice("Date 03/04/2026")).await?;
    start(db, bills, scope, &ready).await?;
    timeout(Duration::from_secs(10), wake.recv()).await??;
    let ambiguous = event(db, bills, scope, Value::Null).await?;
    says(&ambiguous, "Several suppliers");
    says(&ambiguous, "Check the invoice date.");
    not_says(&ambiguous, "Supplier · From file");
    println!("PASS: duplicate supplier names and an unclear date require a choice");
    Ok(())
}
