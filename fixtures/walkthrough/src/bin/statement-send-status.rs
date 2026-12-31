//! Proof of customer statement send status, concurrent posting + statement sending,
//! keeping the typed message on failure, retrying only definite failures, and
//! protecting unknown delivery outcomes on the Receivables Aging page.
use bilibi_agent_api::{
    page::{Call, PageContracts},
    Registry,
};
use bilibi_base::queue;
use bilibi_database::{page_write, Error as DbError};
use bilibi_finance_ledger::Ledger;
use bilibi_finance_receivables::Receivables;
use bilibi_finance_walkthrough_fixture::{
    install, preview_write_operation, session_token, sign_in,
};
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::json;
use std::{collections::HashMap, time::Duration};

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;
bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
inventory::submit! { bilibi_module_registry::Contribution::new(bilibi_authz::VOCABULARY,"walkthrough.fixture.statement-send-status",bilibi_module_registry::Provenance { module:"finance/receivables", source:file!(), line:line!() }, &bilibi_authz::VocabularyContribution {
    domains:&[],verbs:&[],capabilities:&[],system_principals:&[],roles:&[
        bilibi_authz::RoleDefinition {code:"manager",name:"manager",description:"Walkthrough fixture role",grant_all:false,capabilities:&bilibi_finance_receivables::CAPABILITIES},
    ],
}) }

async fn create_customer_with_invoice(
    db: &mut bilibi_database::Db,
    services: &bilibi_module_registry::Services,
    ar: &Receivables,
    manager: &bilibi_tenancy::Scope,
    series_id: i64,
    income_account_id: i64,
    name: &str,
    email: &str,
    amount: &str,
) -> Outcome<i64> {
    let created = bilibi_finance_walkthrough_fixture::commit_write_operation(
        db,
        services,
        manager,
        "finance.receivables.customer.create",
        &json!({
            "company_id": 1,
            "new_company": {"name": name, "email": email},
            "payment_terms_days": 30
        }),
    )
    .await?;
    let customer_id = created["result"]["record"]["id"].as_i64().unwrap();
    let draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": series_id,
                "customer_id": customer_id,
                "issue_date": "2026-10-01",
                "due_date": "2026-10-31",
                "lines": [{"description": "Service", "quantity": "1", "unit_price": amount, "account_id": income_account_id}]
            }),
        )
        .await?;
    ar.issue_document(db, manager, 1, draft.id).await?;
    Ok(customer_id)
}

#[tokio::main]
async fn main() -> Outcome<()> {
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:43997".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    let installed = install(db, &app.services).await?;
    let manager = sign_in(db, &app.services, 1, 1).await?;
    let admin = sign_in(db, &app.services, 1, 4).await?;

    let grants = app
        .services
        .get::<bilibi_authz::grants::Grants>("base/authz.grants")?;
    for capability in [
        bilibi_finance_receivables::VIEW,
        bilibi_finance_receivables::MANAGE_DOCUMENTS,
    ] {
        grants
            .set_system(
                db,
                &admin,
                "finance-receivables-send-invoice",
                capability,
                Some(true),
            )
            .await?;
    }

    let ar = app
        .services
        .get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let ledger = app.services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let contracts = app
        .services
        .get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let registry = app.services.get::<Registry>("base/agent_api.registry")?;
    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .unwrap()
            .id
    };
    ar.configure(
        db,
        &manager,
        1,
        &json!({"receivable_account_id":account("1100"),"income_account_id":account("4000")}),
    )
    .await?;
    let series = ar
        .create_series(
            db,
            &manager,
            1,
            &json!({"code":"INV","name":"Invoices","kind":"invoice","prefix":"INV-","number_width":4}),
        )
        .await?;

    let c_fail = create_customer_with_invoice(
        db,
        &app.services,
        &ar,
        &manager,
        series.id,
        account("4000"),
        "Northwind Goods",
        "accounts@northwind.example.test",
        "320.00",
    )
    .await?;
    let c_unknown = create_customer_with_invoice(
        db,
        &app.services,
        &ar,
        &manager,
        series.id,
        account("4000"),
        "Harbour Works",
        "billing@harbour.example.test",
        "540.00",
    )
    .await?;
    let c_sent = create_customer_with_invoice(
        db,
        &app.services,
        &ar,
        &manager,
        series.id,
        account("4000"),
        "Cedar Studio",
        "ap@cedar.example.test",
        "190.00",
    )
    .await?;
    db.release();

    let custom_body = "Hello,\n\nPlease settle the overdue invoice by Friday.\nThank you.";
    let send_input = json!({
        "company_id": 1,
        "customer_id": c_fail,
        "as_of": "2026-11-15",
        "recipient": "accounts@northwind.example.test",
        "subject": "Overdue statement",
        "body": custom_body
    });

    // 1. Concurrent posting + statement send:
    //    - dry-run preview returns clean Conflict (not Database 55P03)
    //    - submit waits cleanly for the posting transaction and queues mail_id
    let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let post_pool = pool.clone();
    let post_ledger = ledger.clone();
    let post_scope = manager.clone();
    let poster = tokio::spawn(async move {
        let mut post_db = post_pool.open();
        let client = post_db.get_mut().await.unwrap();
        let tx = post_ledger
            .write(
                client,
                &post_scope,
                1,
                &[bilibi_finance_ledger::POST_ENTRIES],
                "walkthrough.concurrent_post",
            )
            .await
            .unwrap();
        let _ = locked_tx.send(());
        let _ = release_rx.await;
        tx.rollback().await.unwrap();
    });
    locked_rx.await?;

    let dry_run = preview_write_operation(
        db,
        &app.services,
        &manager,
        "finance.receivables.statement.send",
        &send_input,
    )
    .await?;
    assert_eq!(dry_run["valid"], false);
    assert_eq!(
        dry_run["results"][0]["error"]["reason"], "record_changed",
        "dry-run preview during lock must report conflict cleanly, got: {dry_run}"
    );
    println!("PASS: dry-run statement preview during concurrent posting reports clean conflict (not 55P03)");

    // Release the posting lock after 250ms while submit waits cleanly.
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let _ = release_tx.send(());
    });
    let token = session_token(&manager);
    let call = Call {
        scope: &manager,
        credential: &token,
        service: "finance/receivables.pages",
        event: "send_statement",
        contract: "finance.receivables.statement.send",
    };
    let queued = contracts.submit(db, &call, send_input.clone()).await?;
    poster.await?;
    let failed_mail_id = queued["result"]["record"]["id"].as_i64().unwrap();
    assert_eq!(queued["result"]["record"]["status"], "queued");
    println!(
        "PASS: statement submit waited cleanly for concurrent posting and queued mail_id={failed_mail_id}"
    );

    // 2. Retry refused while status is queued
    let retry_queued = registry
        .read(
            db,
            &manager,
            "finance.receivables.statement.draft",
            &json!({"company_id": 1, "customer_id": c_fail, "as_of": "2026-11-15", "retry_mail_id": failed_mail_id}),
        )
        .await;
    assert!(
        matches!(
            retry_queued,
            Err(bilibi_agent_api::Error::Backend(DbError::Refused(_)))
        ),
        "retry must be refused while queued, got {retry_queued:?}"
    );
    println!("PASS: retry_mail_id is refused while statement is still queued");
    db.release();

    // 3. Concurrent posting while worker hits definite pre-send failure (Production without MAIL_HOST):
    //    worker waits cleanly for posting lock (attempt=1, zero 55P03 retries) and records status=failed + failure_reason.
    bilibi_walkthrough_fixture::set_instance_role(db, "production").await?;
    db.release();
    let (locked2_tx, locked2_rx) = tokio::sync::oneshot::channel();
    let post_pool2 = pool.clone();
    let post_ledger2 = ledger.clone();
    let post_scope2 = manager.clone();
    let poster2 = tokio::spawn(async move {
        let mut post_db = post_pool2.open();
        let client = post_db.get_mut().await.unwrap();
        let tx = post_ledger2
            .write(
                client,
                &post_scope2,
                1,
                &[bilibi_finance_ledger::POST_ENTRIES],
                "walkthrough.concurrent_post_worker",
            )
            .await
            .unwrap();
        let _ = locked2_tx.send(());
        tokio::time::sleep(Duration::from_millis(250)).await;
        tx.rollback().await.unwrap();
    });
    locked2_rx.await?;

    let executor = queue::Executor::from_services(
        &app.services,
        &pool,
        queue::Config {
            concurrency: 1,
            poll_interval: Duration::from_millis(50),
            ..queue::Config::default()
        },
    )?;
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(executor.run(stopped));
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status: String = db
                .get()
                .await
                .unwrap()
                .query_one(
                    "SELECT status FROM finance_receivables_mail WHERE id=$1",
                    &[&failed_mail_id],
                )
                .await
                .unwrap()
                .get(0);
            if status != "queued" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    let _ = stop.send(true);
    worker.await??;
    poster2.await?;

    let mail_row = db
        .get()
        .await?
        .query_one(
            "SELECT status, failure_reason FROM finance_receivables_mail WHERE id=$1",
            &[&failed_mail_id],
        )
        .await?;
    assert_eq!(mail_row.get::<_, String>(0), "failed");
    assert_eq!(
        mail_row.get::<_, Option<String>>(1).as_deref(),
        Some("Email is not configured for this server.")
    );
    let job_row = db
        .get()
        .await?
        .query_one(
            "SELECT state, attempt, failure_code FROM base_queue_jobs WHERE args->>'mail_id'=$1::text",
            &[&failed_mail_id.to_string()],
        )
        .await?;
    assert_eq!(job_row.get::<_, String>(0), "completed");
    assert_eq!(job_row.get::<_, i32>(1), 1);
    assert_eq!(job_row.get::<_, Option<String>>(2), None);
    println!(
        "PASS: worker waited cleanly for concurrent posting (attempt=1, no 55P03) and saved definite failure reason"
    );

    // 4. Retry draft succeeds ONLY for definite failure and restores saved typed message
    let retry_draft = registry
        .read(
            db,
            &manager,
            "finance.receivables.statement.draft",
            &json!({"company_id": 1, "customer_id": c_fail, "as_of": "2026-11-15", "retry_mail_id": failed_mail_id}),
        )
        .await?;
    assert_eq!(
        retry_draft["result"]["recipient"],
        "accounts@northwind.example.test"
    );
    assert_eq!(
        retry_draft["result"]["slots"]["subject"],
        "Overdue statement"
    );
    assert_eq!(retry_draft["result"]["slots"]["body"], custom_body);
    assert_eq!(
        retry_draft["result"]["failure_reason"],
        "Email is not configured for this server."
    );
    println!(
        "PASS: retry draft restores saved recipient, subject, multi-line body and failure reason"
    );

    // 5. Unknown outcome ("sending"): never offered retry, refused without confirm_resend_unknown
    let unknown_queued = contracts
        .submit(
            db,
            &call,
            json!({
                "company_id": 1,
                "customer_id": c_unknown,
                "as_of": "2026-11-15",
                "recipient": "billing@harbour.example.test",
                "subject": "Your statement",
                "body": "Statement attached."
            }),
        )
        .await?;
    let unknown_mail_id = unknown_queued["result"]["record"]["id"].as_i64().unwrap();
    db.get()
        .await?
        .execute(
            "UPDATE finance_receivables_mail SET status='sending', failure_reason=NULL WHERE id=$1",
            &[&unknown_mail_id],
        )
        .await?;
    db.release();
    let executor2 = queue::Executor::from_services(
        &app.services,
        &pool,
        queue::Config {
            concurrency: 1,
            poll_interval: Duration::from_millis(50),
            ..queue::Config::default()
        },
    )?;
    let (stop2, stopped2) = tokio::sync::watch::channel(false);
    let worker2 = tokio::spawn(executor2.run(stopped2));
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let state: String = db
                .get()
                .await
                .unwrap()
                .query_one(
                    "SELECT state FROM base_queue_jobs WHERE args->>'mail_id'=$1::text",
                    &[&unknown_mail_id.to_string()],
                )
                .await
                .unwrap()
                .get(0);
            if state == "completed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    let _ = stop2.send(true);
    worker2.await??;
    let unknown_row = db
        .get()
        .await?
        .query_one(
            "SELECT status, failure_reason FROM finance_receivables_mail WHERE id=$1",
            &[&unknown_mail_id],
        )
        .await?;
    assert_eq!(unknown_row.get::<_, String>(0), "sending");
    assert_eq!(
        unknown_row.get::<_, Option<String>>(1).as_deref(),
        Some("Delivery could not be confirmed. Check with the recipient before sending again.")
    );

    let retry_unknown = registry
        .read(
            db,
            &manager,
            "finance.receivables.statement.draft",
            &json!({"company_id": 1, "customer_id": c_unknown, "as_of": "2026-11-15", "retry_mail_id": unknown_mail_id}),
        )
        .await;
    assert!(
        matches!(
            retry_unknown,
            Err(bilibi_agent_api::Error::Backend(DbError::Refused(_)))
        ),
        "retry must be refused for unknown sending outcome, got {retry_unknown:?}"
    );

    let resend_unconfirmed = contracts
        .submit(
            db,
            &call,
            json!({
                "company_id": 1,
                "customer_id": c_unknown,
                "as_of": "2026-11-15",
                "recipient": "billing@harbour.example.test",
                "subject": "Your statement",
                "body": "Checking in again."
            }),
        )
        .await;
    assert!(
        matches!(
            resend_unconfirmed,
            Err(bilibi_agent_api::Error::InvalidInput(ref fields)) if fields.contains_key("confirm_resend_unknown")
        ),
        "resend without confirmation must be refused, got {resend_unconfirmed:?}"
    );
    println!("PASS: unknown outcome refuses retry and refuses resending without confirmation");

    // Seed a sent statement on c_sent so Aging displays all statuses together
    let sent_queued = contracts
        .submit(
            db,
            &call,
            json!({
                "company_id": 1,
                "customer_id": c_sent,
                "as_of": "2026-11-15",
                "recipient": "ap@cedar.example.test",
                "subject": "Your statement",
                "body": "Statement attached."
            }),
        )
        .await?;
    let sent_mail_id = sent_queued["result"]["record"]["id"].as_i64().unwrap();
    db.get()
        .await?
        .execute(
            "UPDATE finance_receivables_mail SET status='sent', failure_reason=NULL WHERE id=$1",
            &[&sent_mail_id],
        )
        .await?;

    // 6. Aging contract returns saved last_statement per customer
    let aging = registry
        .read(
            db,
            &manager,
            "finance.receivables.aging.get",
            &json!({"company_id": 1, "as_of": "2026-11-15"}),
        )
        .await?;
    let customers = aging["result"]["customers"].as_array().unwrap();
    let find_cust = |id: i64| customers.iter().find(|c| c["customer_id"] == id).unwrap();
    assert_eq!(find_cust(c_fail)["last_statement"]["status"], "failed");
    assert_eq!(
        find_cust(c_fail)["last_statement"]["failure_reason"],
        "Email is not configured for this server."
    );
    assert_eq!(find_cust(c_unknown)["last_statement"]["status"], "sending");
    assert_eq!(find_cust(c_sent)["last_statement"]["status"], "sent");
    println!("PASS: aging.get returns saved last_statement status and failure_reason per customer");

    // 7. Live Aging page proof: statuses, keeping typed message on failure, retry only on failed, unknown confirmation
    let pages = app
        .services
        .get::<PageService<bilibi_tenancy::Scope, DbError>>("finance/receivables.pages")?;
    let query = HashMap::from([("as_of".into(), "2026-11-15".into())]);
    let req = PageRequest {
        db,
        scope: Some(&manager),
        operation: "aging",
        path: &HashMap::new(),
        query: &query,
        body: &[],
        framed: false,
    };
    let mut live = pages.0.mount(req).await?.expect("aging live state");
    let first_html = live
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &token,
            input: LiveInput::Refresh,
        })
        .await?
        .html;
    assert!(first_html.contains("Could not send"));
    assert!(first_html.contains("data-precision=\"minute\""));
    assert!(first_html.contains(&format!("receivables-aging-retry-{c_fail}")));
    assert!(first_html.contains("Outcome unknown"));
    assert!(!first_html.contains(&format!("receivables-aging-retry-{c_unknown}")));
    assert!(first_html.contains("Sent"));
    assert!(!first_html.contains(&format!("receivables-aging-retry-{c_sent}")));
    println!("PASS: Aging page renders saved statuses and offers Retry only on definite failure");

    let send_event = || page_write::Event {
        service: "finance/receivables.pages",
        name: "send_statement".into(),
        permit: contracts.permit("finance/receivables.pages", "send_statement"),
    };

    // Open Send dialog on c_sent, type a custom message + invalid email, submit -> dialog stays open with typed message & error!
    let _ = live
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type": "ask_statement",
                "customer_id": c_sent.to_string(),
            })),
        })
        .await?;
    let kept_message = "Keep this exact typed note\nSecond line preserved.";
    let failed_submit = page_write::during(
        send_event(),
        live.update(LiveRequest {
            db,
            scope: &manager,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type": "send_statement",
                "statement[recipient]": "not-an-email",
                "statement[subject]": "Custom subject kept",
                "statement[body]": kept_message,
            })),
        }),
    )
    .await?;
    assert!(failed_submit.html.contains("statement-mail-modal"));
    assert!(failed_submit.html.contains("1 thing to fix before sending"));
    assert!(!failed_submit.html.contains("before saving"));
    assert!(failed_submit.html.contains("not-an-email"));
    assert!(failed_submit.html.contains("Custom subject kept"));
    assert!(failed_submit.html.contains(kept_message));
    assert!(failed_submit.html.contains("Enter a valid email address."));
    println!(
        "PASS: failed statement send keeps dialog open, preserves typed message and shows error"
    );

    // Open Send dialog on c_unknown -> shows warning alert + confirmation checkbox; unconfirmed submit keeps message & refuses
    let _ = live
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &token,
            input: LiveInput::Event(&json!({"type": "cancel_statement"})),
        })
        .await?;
    let unknown_open = live
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type": "ask_statement",
                "customer_id": c_unknown.to_string(),
            })),
        })
        .await?;
    assert!(unknown_open.html.contains("statement-mail-unknown-alert"));
    assert!(unknown_open.html.contains("may have arrived"));
    assert!(unknown_open.html.contains("confirm_resend_unknown"));

    let unknown_refused = page_write::during(
        send_event(),
        live.update(LiveRequest {
            db,
            scope: &manager,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type": "send_statement",
                "statement[recipient]": "billing@harbour.example.test",
                "statement[subject]": "Follow up",
                "statement[body]": "Did the first copy arrive?",
                "statement[confirm_resend_unknown]": "false",
            })),
        }),
    )
    .await?;
    assert!(unknown_refused.html.contains("statement-mail-modal"));
    assert!(unknown_refused.html.contains("Did the first copy arrive?"));
    assert!(unknown_refused
        .html
        .contains("Confirm before sending another."));

    // Confirming unknown outcome succeeds and queues a new statement
    let unknown_confirmed = page_write::during(
        send_event(),
        live.update(LiveRequest {
            db,
            scope: &manager,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type": "send_statement",
                "statement[recipient]": "billing@harbour.example.test",
                "statement[subject]": "Follow up",
                "statement[body]": "Did the first copy arrive?",
                "statement[confirm_resend_unknown]": "true",
            })),
        }),
    )
    .await?;
    assert!(!unknown_confirmed.html.contains("statement-mail-modal"));
    assert!(unknown_confirmed.html.contains("Queued"));
    println!("PASS: unknown outcome warns, refuses without confirmation, keeps typed message, and sends once confirmed");

    // Click Retry on c_fail -> restores saved message and error, then submits retry
    let retry_open = live
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type": "retry_statement",
                "customer_id": c_fail.to_string(),
                "key": failed_mail_id.to_string(),
            })),
        })
        .await?;
    assert!(retry_open.html.contains("Retry statement"));
    assert!(retry_open
        .html
        .contains("Email is not configured for this server."));
    assert!(retry_open.html.contains(custom_body));

    let retry_sent = page_write::during(
        send_event(),
        live.update(LiveRequest {
            db,
            scope: &manager,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type": "send_statement",
                "statement[recipient]": "accounts@northwind.example.test",
                "statement[subject]": "Overdue statement",
                "statement[body]": custom_body,
            })),
        }),
    )
    .await?;
    assert!(!retry_sent.html.contains("statement-mail-modal"));
    assert!(!retry_sent
        .html
        .contains(&format!("receivables-aging-retry-{c_fail}")));
    println!("PASS: Retry restores saved failed message, queues new send and clears Retry button");

    Ok(())
}
