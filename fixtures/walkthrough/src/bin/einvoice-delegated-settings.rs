//! A company administrator who holds `finance.einvoice.settings.manage` and a
//! desk, and who is not a platform operator, can view and edit that company's
//! e-invoice settings. Credentials and the certificate are included. The
//! authority's API and portal URLs stay with `base.settings.global.manage`.
//!
//! Uses a fresh disposable database. Set `DATABASE_URL` and
//! `BILIBI_SETTINGS_KEY` (64 hex characters). Tenant 2's manager is the
//! company administrator; the operator tenant's viewer is refused.

use bilibi_agent_api::Registry;
use bilibi_database::Error;
use bilibi_ui::{
    page::{LiveInput, LiveRequest, PageRequest, PageService},
    StatusKind,
};
use serde_json::json;
use std::collections::HashMap;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_einvoice_roles!();

const MANAGE: &str = "finance.einvoice.settings.manage";
const CLIENT_ID: &str = "finance.einvoice.sandbox.client_id";
const CLIENT_SECRET: &str = "finance.einvoice.sandbox.client_secret";
const CERTIFICATE: &str = "finance.einvoice.certificate_pem";
const API_URL: &str = "finance.einvoice.sandbox.api_url";
const SECRET_VALUE: &str = "walkthrough-delegated-client-secret";

fn ensure(condition: bool, message: &str) -> Result<(), Box<dyn std::error::Error>> {
    condition
        .then_some(())
        .ok_or_else(|| message.to_owned().into())
}

async fn http_get(
    addr: &str,
    path: &str,
    cookie_token: &str,
) -> Result<(u16, String), Box<dyn std::error::Error>> {
    let mut stream = TcpStream::connect(addr).await?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nCookie: {}={cookie_token}\r\nConnection: close\r\n\r\n",
        bilibi_web::STAFF_COOKIE
    );
    stream.write_all(request.as_bytes()).await?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or("malformed HTTP response")?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or("missing HTTP status")?
        .parse()?;
    Ok((status, body.to_owned()))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _key = std::env::var("BILIBI_SETTINGS_KEY")?;
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    bilibi_walkthrough_fixture::set_instance_role(db, "development").await?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?.to_string();
    let origin = format!("http://{addr}");
    let app = bilibi_web::App::new(&pool, &origin)?;
    let router_app = app.clone();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            bilibi_web::staff_router(router_app)
                .into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });
    bilibi_finance_walkthrough_fixture::install(db, &app.services).await?;
    {
        let client = db.get().await?;
        client
            .execute(
                "INSERT INTO role_capabilities(tenant_id,role_id,capability) VALUES(2,5,$1) ON CONFLICT DO NOTHING",
                &[&MANAGE],
            )
            .await?;
    }

    let registry = app.services.get::<Registry>("base/agent_api.registry")?;
    let pages = app
        .services
        .get::<PageService<bilibi_tenancy::Scope, Error>>("base/settings_editor.pages")?;
    let delegated_login = app
        .user
        .login(
            db,
            "manager@other.example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await?;
    let viewer_login = app
        .user
        .login(
            db,
            "viewer@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await?;
    let delegated = app.security.guard(db, &delegated_login.token).await?;

    let (viewer_status, _) = http_get(&addr, "/system/settings", &viewer_login.token).await?;
    ensure(
        viewer_status == 403,
        "a viewer without the capability must be refused System settings",
    )?;
    println!("ok  viewer is refused System settings");

    let (status, html) = http_get(
        &addr,
        "/system/settings?company=100&module=finance/einvoice",
        &delegated_login.token,
    )
    .await?;
    ensure(
        status == 200,
        "the company administrator must open System settings",
    )?;
    ensure(
        html.contains("Sandbox client ID")
            && html.contains("Sandbox client secret")
            && html.contains("Signing certificate (PEM)"),
        "company e-invoice credentials and the certificate must be on the page",
    )?;
    ensure(
        !html.contains("E-invoice sandbox API URL")
            && !html.contains("E-invoice production API URL")
            && !html.contains("This tenant"),
        "platform URL settings and tenant scope must stay with the operator",
    )?;
    println!("ok  company administrator sees company e-invoice settings only");

    let listed = registry
        .read(
            db,
            &delegated,
            "base.settings_editor.company.list",
            &json!({"company_id": 100}),
        )
        .await?;
    let keys: Vec<&str> = listed["result"]["settings"]
        .as_array()
        .ok_or("missing company settings")?
        .iter()
        .filter_map(|row| row["key"].as_str())
        .collect();
    ensure(
        keys.contains(&CLIENT_ID) && keys.contains(&CLIENT_SECRET) && keys.contains(&CERTIFICATE),
        "the company list must include credentials and the certificate",
    )?;
    ensure(
        !keys.contains(&API_URL),
        "the company list must not include the operator API URL",
    )?;
    println!("ok  company list delegates credentials and the certificate");

    let empty_path = HashMap::new();
    let query = HashMap::from([
        ("company".to_owned(), "100".to_owned()),
        ("module".to_owned(), "finance/einvoice".to_owned()),
    ]);
    let mut live = pages
        .0
        .mount(PageRequest {
            db,
            operation: "global",
            scope: Some(&delegated),
            path: &empty_path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or("expected System settings")?;
    live.update(LiveRequest {
        db,
        scope: &delegated,
        credential: &delegated_login.token,
        input: LiveInput::Event(&json!({"type": "edit_setting", "key": CLIENT_ID})),
    })
    .await?;
    let saved_id = live
        .update(LiveRequest {
            db,
            scope: &delegated,
            credential: &delegated_login.token,
            input: LiveInput::Event(&json!({
                "type": "save_settings",
                format!("settings[{CLIENT_ID}]"): "walkthrough-client"
            })),
        })
        .await?;
    ensure(
        saved_id.notice == Some((StatusKind::Success, "1 setting updated.".into())),
        "saving the client ID must succeed",
    )?;
    live.update(LiveRequest {
        db,
        scope: &delegated,
        credential: &delegated_login.token,
        input: LiveInput::Event(&json!({"type": "clear-flash"})),
    })
    .await?;
    live.update(LiveRequest {
        db,
        scope: &delegated,
        credential: &delegated_login.token,
        input: LiveInput::Event(&json!({"type": "edit_setting", "key": CLIENT_SECRET})),
    })
    .await?;
    let saved_secret = live
        .update(LiveRequest {
            db,
            scope: &delegated,
            credential: &delegated_login.token,
            input: LiveInput::Event(&json!({
                "type": "save_secret_setting",
                format!("settings[{CLIENT_SECRET}]"): SECRET_VALUE
            })),
        })
        .await?;
    ensure(
        saved_secret.notice == Some((StatusKind::Success, "1 setting updated.".into()))
            && !saved_secret.html.contains(SECRET_VALUE)
            && !saved_secret.html.contains("Show stored value"),
        "the client secret must save masked, with no reveal",
    )?;
    {
        let client = db.get().await?;
        let row = client
            .query_one(
                "SELECT is_encrypted, value::text FROM base_settings WHERE tenant_id=2 AND scope_type='company' AND scope_id=100 AND key=$1",
                &[&CLIENT_SECRET],
            )
            .await?;
        let stored: String = row.get(1);
        ensure(
            row.get::<_, bool>(0) && !stored.contains(SECRET_VALUE),
            "the client secret must be stored encrypted",
        )?;
    }
    println!("ok  client ID and client secret saved without platform operator access");
    println!("delegated e-invoice settings proof passed");
    if std::env::args().any(|arg| arg == "serve") {
        println!("serving {origin}");
        std::future::pending::<()>().await;
    }
    Ok(())
}
