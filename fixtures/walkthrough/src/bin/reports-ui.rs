//! NT2 executable page proof on a disposable PostgreSQL database. No mocks.
//! `cargo run -p bilibi-finance-walkthrough-fixture --bin reports-ui` prepares
//! the browser fixture and exercises real Page/LiveState contracts. `post`
//! later records a real entry for the two-browser live/pinned demonstration.
use bilibi_authz::grants::Grants;
use bilibi_database::{Db, Error, MutationBoundary};
use bilibi_finance_ledger::{
    AccountType, Ledger, MinorUnits, Money, NewAccount, NewEntry, NewLine, PostOptions,
};
use bilibi_finance_reports::{Reports, SECTIONS, SERVICE as REPORTS};
use bilibi_finance_walkthrough_fixture::{install, sign_in};
use bilibi_module_registry::Services;
use bilibi_party_ids::OrganisationId;
use bilibi_settings::{Settings, Target};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveBody, LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use jiff::civil::{date, Date};
use serde_json::json;
use std::{collections::HashMap, time::Duration};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reports_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;
type State = Box<dyn LiveState<Scope, Error>>;
static CREDENTIALS: std::sync::OnceLock<HashMap<i64, String>> = std::sync::OnceLock::new();

async fn update(
    db: &mut bilibi_database::Db,
    state: &mut State,
    scope: &Scope,
    input: LiveInput<'_>,
) -> Outcome<LiveBody> {
    Ok(state
        .update(LiveRequest {
            db,
            scope,
            credential: CREDENTIALS
                .get()
                .and_then(|tokens| tokens.get(&scope.user()))
                .map(String::as_str)
                .unwrap_or(""),
            input,
        })
        .await?)
}
async fn mount(
    db: &mut bilibi_database::Db,
    services: &Services,
    scope: &Scope,
    account: Option<i64>,
    query: &HashMap<String, String>,
) -> Outcome<State> {
    let pages = services.get::<PageService<Scope, Error>>("finance/reports.pages")?;
    let path = account
        .map(|id| HashMap::from([("account_id".into(), id.to_string())]))
        .unwrap_or_default();
    Ok(pages
        .0
        .mount(PageRequest {
            db,
            operation: if account.is_some() {
                "activity"
            } else {
                "reports"
            },
            scope: Some(scope),
            path: &path,
            query,
            body: &[],
            framed: false,
        })
        .await?
        .unwrap())
}
async fn post(
    db: &mut bilibi_database::Db,
    ledger: &Ledger,
    scope: &Scope,
    debit: i64,
    credit: i64,
    value: &str,
    day: Date,
    description: &str,
) -> Outcome<i64> {
    let amount = Money::parse(value, MinorUnits::new(2).unwrap())?;
    Ok(ledger
        .post_entry(
            db,
            scope,
            1,
            &NewEntry {
                entry_date: day,
                description: description.into(),
                reference: Some("report <evidence> & history".into()),
                lines: vec![
                    NewLine::debit(debit, amount),
                    NewLine::credit(credit, amount),
                ],
            },
            &PostOptions::default(),
        )
        .await?
        .entry_number)
}
fn has(body: &LiveBody, expected: &str) {
    assert!(body.html.contains(expected), "page missing {expected}");
}
fn cell<'a>(html: &'a str, id: &str) -> &'a str {
    let start = html
        .find(&format!("id=\"{id}\""))
        .unwrap_or_else(|| panic!("missing {id}"));
    let rest = &html[start..];
    &rest[..rest.find("</tr>").unwrap_or(rest.len())]
}
fn href(html: &str, id: &str) -> String {
    let start = html.find(&format!("id=\"{id}\"")).unwrap();
    // Button's shared link writes href before id.
    let anchor = html[..start].rfind("<a ").unwrap();
    let link = &html[anchor..];
    let h = link.find("href=\"").unwrap() + 6;
    link[h..]
        .split('"')
        .next()
        .unwrap()
        .replace("&amp;", "&")
        .replace("&#38;", "&")
}
fn query(url: &str) -> HashMap<String, String> {
    url.split_once('?')
        .unwrap()
        .1
        .split('&')
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap();
            (k.into(), v.replace("%3A", ":"))
        })
        .collect()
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
    let modules = bilibi_module_registry::discover()?;
    bilibi_web::verify_composition(db).await?;
    bilibi_database::migrate(db, &modules).await?;
    let services = bilibi_finance_walkthrough_fixture::services(&pool, &modules)?;
    let installed = install(db, &services).await?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let login = users
        .login(
            db,
            "manager@example.test",
            bilibi_finance_walkthrough_fixture::PASSWORD,
        )
        .await?;
    let _ = CREDENTIALS.set(HashMap::from([(1, login.token)]));
    let manager = sign_in(db, &services, 1, 1).await?;
    let admin = sign_in(db, &services, 1, 4).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let find = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .unwrap()
            .id
    };
    let (cash, sales, expense, capital) = (find("1000"), find("4000"), find("5000"), find("3000"));
    if std::env::args().nth(1).as_deref() == Some("post") {
        let through = post(
            db,
            &ledger,
            &manager,
            cash,
            sales,
            "17.25",
            date(2026, 10, 17),
            "Later browser posting",
        )
        .await?;
        println!("NT2 real posting committed: through entry {through}; income increases by 17.25");
        return Ok(());
    }
    configure(db, &services, &manager).await?;
    post(
        db,
        &ledger,
        &manager,
        cash,
        capital,
        "1000",
        date(2026, 9, 1),
        "Opening capital",
    )
    .await?;
    post(
        db,
        &ledger,
        &manager,
        cash,
        sales,
        "250",
        date(2026, 9, 17),
        "Previous income",
    )
    .await?;
    post(
        db,
        &ledger,
        &manager,
        cash,
        sales,
        "1300.50",
        date(2026, 10, 17),
        "Current income <escaped>",
    )
    .await?;
    post(
        db,
        &ledger,
        &manager,
        expense,
        cash,
        "200",
        date(2026, 10, 17),
        "Current expense",
    )
    .await?;

    let q = HashMap::from([
        ("view".into(), "profit-and-loss".into()),
        ("period".into(), "custom".into()),
        ("from".into(), "2026-10-01".into()),
        ("to".into(), "2026-10-31".into()),
    ]);
    let mut latest = mount(db, &services, &manager, None, &q).await?;
    let mut wakes = latest.subscriptions();
    // A commit after LISTEN but before the first mounted read must be counted.
    let through = post(
        db,
        &ledger,
        &manager,
        cash,
        sales,
        "0.50",
        date(2026, 10, 17),
        "Mount race",
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(3), wakes[0].receiver.recv()).await??;
    let first = update(db, &mut latest, &manager, LiveInput::Refresh).await?;
    assert!(cell(&first.html, "profit-and-loss-net-income").contains("1,101.00"));
    assert!(first
        .html
        .replace("&#38;", "&")
        .replace("&amp;", "&")
        .contains(&format!(
            "closing=excluded&from=2026-10-01&through={through}&to=2026-10-31"
        )));
    // The exported sheet uses the same current and comparison figures at the
    // clicked cutoff, including real numeric amounts rather than UI markup.
    let downloads = services.get::<bilibi_ui::download::DownloadService<Scope, Error>>(
        "finance/reports.export-downloads",
    )?;
    let mut export_query = q.clone();
    export_query.insert("through".into(), through.to_string());
    export_query.insert("format".into(), "csv".into());
    let path = HashMap::new();
    let csv = downloads
        .0
        .serve(bilibi_ui::download::DownloadRequest {
            db,
            operation: "export",
            scope: &manager,
            path: &path,
            query: &export_query,
        })
        .await?;
    let csv = String::from_utf8(csv.bytes)?;
    assert!(csv.contains("1101.00"));
    assert!(csv.contains("Net income"));
    assert_eq!(
        csv.lines().next(),
        Some("\"Account\",\"Oct 2026\",\"Oct 2025\"")
    );
    for (view, from, to, expected) in [
        (
            "profit-and-loss",
            "2026-11-01",
            "2026-11-30",
            "\"Account\",\"Nov 2026\",\"Nov 2025\"",
        ),
        (
            "profit-and-loss",
            "2026-10-02",
            "2026-10-31",
            "\"Account\",\"2 Oct 2026 to 31 Oct 2026\",\"2 Oct 2025 to 31 Oct 2025\"",
        ),
        (
            "balance-sheet",
            "2026-10-01",
            "2026-10-31",
            "\"Account\",\"As of 31 Oct 2026\",\"As of 31 Oct 2025\"",
        ),
    ] {
        let mut heading_query = export_query.clone();
        heading_query.insert("view".into(), view.into());
        heading_query.insert("from".into(), from.into());
        heading_query.insert("to".into(), to.into());
        let sheet = downloads
            .0
            .serve(bilibi_ui::download::DownloadRequest {
                db,
                operation: "export",
                scope: &manager,
                path: &path,
                query: &heading_query,
            })
            .await?;
        let sheet = String::from_utf8(sheet.bytes)?;
        assert_eq!(sheet.lines().next(), Some(expected));
    }
    has(&first, "<select id=\"report-period-period\"");
    assert!(first.html.contains("from=2025-10-01"));
    has(&first, "id=\"report-save\"");
    has(
        &first,
        "The report sections name account codes the chart does not have: MISSING.",
    );

    // Advance state before clicking the old control: it must pin the old value.
    let after = post(
        db,
        &ledger,
        &manager,
        cash,
        sales,
        "17.25",
        date(2026, 10, 17),
        "Pin click race",
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(3), wakes[0].receiver.recv()).await??;
    let new = update(db, &mut latest, &manager, LiveInput::Refresh).await?;
    assert!(new.html.contains(&format!("through={after}")));
    let pinned = update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(&json!({"type":"pin","through":through.to_string()})),
    )
    .await?;
    assert_eq!(pinned.query["through"], through.to_string());
    assert!(cell(&pinned.html, "profit-and-loss-net-income").contains("1,101.00"));
    // A pinned Refresh and a customization event must not reread latest figures.
    let _ = post(
        db,
        &ledger,
        &manager,
        cash,
        sales,
        "2",
        date(2026, 10, 17),
        "Pinned commit",
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(3), wakes[0].receiver.recv()).await??;
    let unchanged = update(db, &mut latest, &manager, LiveInput::Refresh).await?;
    assert_eq!(pinned.html, unchanged.html);
    let compact = update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(
            &json!({"type":"grid:profit-and-loss","op":"zoom_preset","preset":"compact"}),
        ),
    )
    .await?;
    has(&compact, "data-mode=\"compact\"");
    update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(
            &json!({"type":"period_select:report-period","period_filter[period]":"custom"}),
        ),
    )
    .await?;
    let invalid = update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(
            &json!({"type":"period_apply:report-period","range[from]":"2026-11-01","range[to]":"2026-10-01"}),
        ),
    )
    .await?;
    has(&invalid, "Start date must be on or before end date.");
    assert_eq!(invalid.query["from"], "2026-10-01");
    let _ = post(
        db,
        &ledger,
        &manager,
        cash,
        sales,
        "1",
        date(2026, 10, 17),
        "Draft remains open",
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(3), wakes[0].receiver.recv()).await??;
    has(
        &update(db, &mut latest, &manager, LiveInput::Refresh).await?,
        "report-period-range-error",
    );
    update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(&json!({"type":"period_cancel:report-period"})),
    )
    .await?;
    let unpinned = update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(&json!({"type":"unpin"})),
    )
    .await?;
    assert!(!unpinned.query.contains_key("through"));
    assert!(cell(&unpinned.html, "profit-and-loss-net-income").contains("1,121.25"));
    println!("NT2: mounted read hears commit; stale pin freezes clicked cutoff; pinned notices ignored; unpin latest; range draft/error and compact survive");

    for view in [
        "overview",
        "balance-sheet",
        "cash-position",
        "cash-flow",
        "changes-in-equity",
    ] {
        let mut params = q.clone();
        params.insert("view".into(), view.into());
        let page = update(db, &mut latest, &manager, LiveInput::Params(&params)).await?;
        has(
            &page,
            match view {
                "overview" => "overview-figure-net-income",
                "balance-sheet" => "balance-sheet-earnings",
                "cash-position" => "cash-position-cash-total",
                "cash-flow" => "cash-flow-closing-cash",
                _ => "changes-in-equity-closing-total",
            },
        );
        if view == "overview" {
            assert!(cell(&page.html, "overview-figure-net-income").contains("1,121.25"));
        }
        if view == "cash-flow" {
            assert!(cell(&page.html, "cash-flow-net-change").contains("1,121.25"));
            assert!(!page.html.contains("id=\"cash-flow-unexplained-alert\""));
            has(&page, "id=\"issue-snapshot\"");
            let opened = update(
                db,
                &mut latest,
                &manager,
                LiveInput::Event(&json!({"type":"open_issue_snapshot"})),
            )
            .await?;
            has(&opened, "id=\"issue-snapshot-modal\"");
            let confirmed = update(
                db,
                &mut latest,
                &manager,
                LiveInput::Event(&json!({"type":"confirm_issue_snapshot"})),
            )
            .await?;
            has(&confirmed, "Issued snapshot #");
        }
        if view == "changes-in-equity" {
            assert!(cell(&page.html, "changes-in-equity-closing-total").contains("2,371.25"));
        }
    }
    // Finding 2 & 4 + Re-review Probe 4: post a loan draw and repayment in the same
    // period -> separate receipts/payments rows in cash flow, and verify that any
    // classification commit (either before opening or while the confirmation is open)
    // refuses stale issuance, leaves issued snapshots untouched, and reloads to match
    // what any subsequent snapshot stores.
    let loan = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount::new("2300", "Bank loan", AccountType::Liability),
        )
        .await?
        .id;
    post(
        db,
        &ledger,
        &manager,
        cash,
        loan,
        "1000",
        date(2026, 10, 17),
        "Loan draw",
    )
    .await?;
    post(
        db,
        &ledger,
        &manager,
        loan,
        cash,
        "400",
        date(2026, 10, 17),
        "Loan repayment",
    )
    .await?;
    let reports_facade = services.get::<Reports>(REPORTS)?;
    let registry = services.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?;
    let mut cf_params = q.clone();
    cf_params.insert("view".into(), "cash-flow".into());
    let cf_gross = update(db, &mut latest, &manager, LiveInput::Params(&cf_params)).await?;
    let receipt_row = cell(
        &cf_gross.html,
        &format!("cash-flow-financing-account-{loan}-receipt"),
    );
    let payment_row = cell(
        &cf_gross.html,
        &format!("cash-flow-financing-account-{loan}-payment"),
    );
    assert!(receipt_row.contains("— receipts") && receipt_row.contains("1,000.00"));
    assert!(payment_row.contains("— payments") && payment_row.contains("400.00"));

    let before_count = {
        let client = db.get().await?;
        registry
            .call_on(
                &**client,
                &manager,
                "finance.reports.issued.list",
                &json!({"company_id": 1, "kind": "cash_flow"}),
            )
            .await?["result"]["records"]
            .as_array()
            .unwrap()
            .len()
    };
    let sec_pages = services.get::<PageService<Scope, Error>>("finance/reports.section-pages")?;
    let cf_tab_q = HashMap::from([("tab".into(), "cash-flow".into())]);
    let mut stale_sec = sec_pages
        .0
        .mount(PageRequest {
            db,
            operation: "sections",
            scope: Some(&manager),
            path: &HashMap::new(),
            query: &cf_tab_q,
            body: &[],
            framed: false,
        })
        .await?
        .unwrap();
    let _ = update(db, &mut stale_sec, &manager, LiveInput::Refresh).await?;

    // Save 2300 -> operating_working_capital BEFORE opening confirmation on displayed financing page:
    // the single-read fingerprint must still reject confirmation and reload.
    update(
        db,
        &mut stale_sec,
        &manager,
        LiveInput::Event(
            &json!({"type":"save_classification","id":"2300","value":"operating_working_capital"}),
        ),
    )
    .await?;
    let opened_stale = update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(&json!({"type":"open_issue_snapshot"})),
    )
    .await?;
    has(&opened_stale, "id=\"issue-snapshot-modal\"");
    let conflicted = update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(&json!({"type":"confirm_issue_snapshot"})),
    )
    .await?;
    has(&conflicted, "changed while the dialog was open");
    assert!(!conflicted.html.contains("Issued snapshot #"));
    assert!(
        !conflicted
            .html
            .contains(&format!("cash-flow-financing-account-{loan}-receipt")),
        "reloaded page must move 2300 out of financing"
    );
    {
        let client = db.get().await?;
        let mid_count = registry
            .call_on(
                &**client,
                &manager,
                "finance.reports.issued.list",
                &json!({"company_id": 1, "kind": "cash_flow"}),
            )
            .await?["result"]["records"]
            .as_array()
            .unwrap()
            .len();
        assert_eq!(
            mid_count, before_count,
            "refused confirm must not store a snapshot"
        );
    }

    // Issue from the reloaded page (showing 0 financing) -> stored snapshot has 0 financing.
    let reopened_wc = update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(&json!({"type":"open_issue_snapshot"})),
    )
    .await?;
    has(&reopened_wc, "id=\"issue-snapshot-modal\"");
    let issued_wc = update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(&json!({"type":"confirm_issue_snapshot"})),
    )
    .await?;
    has(&issued_wc, "Issued snapshot #");
    let wc_snap_id = {
        let client = db.get().await?;
        registry
            .call_on(
                &**client,
                &manager,
                "finance.reports.issued.list",
                &json!({"company_id": 1, "kind": "cash_flow"}),
            )
            .await?["result"]["records"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["id"].as_i64())
            .max()
            .unwrap()
    };
    let wc_stored = reports_facade
        .get_issued_report(db, &manager, 1, wc_snap_id)
        .await?;
    assert_eq!(wc_stored.content["financing_activities"], json!([]));

    // Restore 2300 -> default while confirmation is open (second conflict path), then reload & issue gross financing.
    let opened_while_wc = update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(&json!({"type":"open_issue_snapshot"})),
    )
    .await?;
    has(&opened_while_wc, "id=\"issue-snapshot-modal\"");
    update(
        db,
        &mut stale_sec,
        &manager,
        LiveInput::Event(&json!({"type":"save_classification","id":"2300","value":"default"})),
    )
    .await?;
    let conflicted_restore = update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(&json!({"type":"confirm_issue_snapshot"})),
    )
    .await?;
    has(&conflicted_restore, "changed while the dialog was open");
    assert!(conflicted_restore
        .html
        .contains(&format!("cash-flow-financing-account-{loan}-receipt")));
    let reopened = update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(&json!({"type":"open_issue_snapshot"})),
    )
    .await?;
    has(&reopened, "id=\"issue-snapshot-modal\"");
    let issued_fresh = update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(&json!({"type":"confirm_issue_snapshot"})),
    )
    .await?;
    has(&issued_fresh, "Issued snapshot #");
    let fresh_snap_id = {
        let client = db.get().await?;
        registry
            .call_on(
                &**client,
                &manager,
                "finance.reports.issued.list",
                &json!({"company_id": 1, "kind": "cash_flow"}),
            )
            .await?["result"]["records"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["id"].as_i64())
            .max()
            .unwrap()
    };
    let fresh_stored = reports_facade
        .get_issued_report(db, &manager, 1, fresh_snap_id)
        .await?;
    let fresh_fin = fresh_stored.content["financing_activities"]
        .as_array()
        .unwrap();
    assert!(fresh_fin
        .iter()
        .any(|r| r["code"] == "2300" && r["direction"] == "receipt"));
    assert!(fresh_fin
        .iter()
        .any(|r| r["code"] == "2300" && r["direction"] == "payment"));
    for (view, expected_text) in [
        ("cash-flow", "Net cash from operating activities"),
        ("changes-in-equity", "Total closing equity"),
    ] {
        let mut cf_export = export_query.clone();
        cf_export.insert("view".into(), view.into());
        cf_export.remove("through");
        let csv = downloads
            .0
            .serve(bilibi_ui::download::DownloadRequest {
                db,
                operation: "export",
                scope: &manager,
                path: &path,
                query: &cf_export,
            })
            .await?;
        let csv = String::from_utf8(csv.bytes)?;
        assert!(csv.contains(expected_text));
        if view == "cash-flow" {
            assert!(csv.contains("Bank loan · 2300 — receipts"));
            assert!(csv.contains("Bank loan · 2300 — payments"));
        }
    }
    // Exercise Findings 5 & 6 on /finance/reports/sections: concurrent single-account
    // updates preserve unrelated overrides, and unopened books load cleanly.
    let pages = services.get::<PageService<Scope, Error>>("finance/reports.section-pages")?;
    let cf_tab = HashMap::from([("tab".into(), "cash-flow".into())]);
    let mut sec = pages
        .0
        .mount(PageRequest {
            db,
            operation: "sections",
            scope: Some(&manager),
            path: &HashMap::new(),
            query: &cf_tab,
            body: &[],
            framed: false,
        })
        .await?
        .unwrap();
    let mut sec2 = pages
        .0
        .mount(PageRequest {
            db,
            operation: "sections",
            scope: Some(&manager),
            path: &HashMap::new(),
            query: &cf_tab,
            body: &[],
            framed: false,
        })
        .await?
        .unwrap();
    let sec_view = update(db, &mut sec, &manager, LiveInput::Refresh).await?;
    let _ = update(db, &mut sec2, &manager, LiveInput::Refresh).await?;
    has(&sec_view, "id=\"cash-flow-classifications\"");
    let saved = update(
        db,
        &mut sec,
        &manager,
        LiveInput::Event(
            &json!({"type":"save_classification","id":"4000","value":"operating_working_capital"}),
        ),
    )
    .await?;
    has(&saved, "Saved");
    let saved2 = update(
        db,
        &mut sec2,
        &manager,
        LiveInput::Event(&json!({"type":"save_classification","id":"5000","value":"financing"})),
    )
    .await?;
    has(&saved2, "Saved");
    let registry = services.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?;
    {
        let client = db.get().await?;
        let cls = registry
            .call_on(
                &**client,
                &manager,
                "finance.reports.cash_flow_classifications.get",
                &json!({"company_id": 1}),
            )
            .await?;
        let accounts = cls["result"]["accounts"].as_array().unwrap();
        assert_eq!(
            accounts.iter().find(|a| a["code"] == "4000").unwrap()["classification"],
            "operating_working_capital"
        );
        assert_eq!(
            accounts.iter().find(|a| a["code"] == "5000").unwrap()["classification"],
            "financing"
        );
    }
    for code in ["4000", "5000"] {
        update(
            db,
            &mut sec,
            &manager,
            LiveInput::Event(&json!({"type":"save_classification","id":code,"value":"default"})),
        )
        .await?;
    }

    // Company 2 has no open book yet; both Sections tabs must load cleanly.
    let auth = services.get::<bilibi_tenancy::Authentication>("base/tenancy.authentication")?;
    let admin_co2 = {
        let client = db.get().await?;
        auth.authenticate_session(&**client, 1, 4, None, Some(2), String::new())
            .await?
    };
    let mut co2_default = pages
        .0
        .mount(PageRequest {
            db,
            operation: "sections",
            scope: Some(&admin_co2),
            path: &HashMap::new(),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .unwrap();
    let mut co2_cf = pages
        .0
        .mount(PageRequest {
            db,
            operation: "sections",
            scope: Some(&admin_co2),
            path: &HashMap::new(),
            query: &cf_tab,
            body: &[],
            framed: false,
        })
        .await?
        .unwrap();
    let co2_default_view = update(db, &mut co2_default, &admin_co2, LiveInput::Refresh).await?;
    has(&co2_default_view, "Report sections");
    let co2_cf_view = update(db, &mut co2_cf, &admin_co2, LiveInput::Refresh).await?;
    has(&co2_cf_view, "No chart of accounts yet");
    update(db, &mut latest, &manager, LiveInput::Params(&q)).await?;
    let single = update(
        db,
        &mut latest,
        &manager,
        LiveInput::Event(&json!({"type":"compare","filters[compare]":"none"})),
    )
    .await?;
    assert_eq!(single.query["compare"], "none");
    assert!(!single.html.contains("id=\"profit-and-loss-head-v1\""));
    let contractor = sign_in(db, &services, 1, 7).await?;
    let mut forbidden = mount(db, &services, &contractor, None, &q).await?;
    let refusal = update(db, &mut forbidden, &contractor, LiveInput::Refresh).await?;
    has(&refusal, "The ledger is not open");
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants
        .set_direct(
            db,
            &admin,
            1,
            bilibi_finance_reports::VIEW,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let revoked = update(db, &mut latest, &manager, LiveInput::Params(&q)).await?;
    has(&revoked, "You do not have permission to view the ledger.");
    assert!(!revoked.html.contains("id=\"profit-and-loss-card\""));
    grants
        .set_direct(db, &admin, 1, bilibi_finance_reports::VIEW, None)
        .await?;
    println!("NT2: all four views, comparisons, scoped empty/refusal and grant revocation clear old figures");

    pagination(db, &services, &manager, &ledger, cash, capital).await?;
    println!("NT2: all executable page proofs passed; disposable browser fixture ready (manager@example.test)");
    Ok(())
}

async fn configure(db: &mut Db, services: &Services, scope: &Scope) -> Outcome<()> {
    let settings = services.get::<Settings>("base/settings.store")?;
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    let client = db.get_mut().await?;
    let mut tx = boundary
        .begin(
            client,
            scope.mutation_context("walkthrough.reports.sections"),
        )
        .await?;
    settings.put(&mut tx,scope,Target::Company(OrganisationId::new(1)?),SECTIONS,json!([
        {"report":"profit_and_loss","name":"Operations","accounts":["4000","5000","MISSING"]},
        {"report":"balance_sheet","name":"Non-current liabilities","accounts":["2300"]},
        {"report":"cash_position","name":"Cash and bank","accounts":["1000"]}
    ])).await?;
    tx.commit().await?;
    Ok(())
}
async fn pagination(
    db: &mut bilibi_database::Db,
    services: &Services,
    scope: &Scope,
    ledger: &Ledger,
    cash: i64,
    capital: i64,
) -> Outcome<()> {
    let account = ledger
        .create_account(
            db,
            scope,
            1,
            &NewAccount::new("1010", "Activity boundary", AccountType::Asset),
        )
        .await?;
    let q = HashMap::from([
        ("from".into(), "2026-10-01".into()),
        ("to".into(), "2026-10-31".into()),
        ("closing".into(), "excluded".into()),
    ]);
    for _ in 0..99 {
        post(
            db,
            ledger,
            scope,
            account.id,
            capital,
            "0.01",
            date(2026, 10, 17),
            "Cursor boundary",
        )
        .await?;
    }
    let mut state = mount(db, services, scope, Some(account.id), &q).await?;
    assert!(state.subscriptions().is_empty());
    let ninety_nine = update(db, &mut state, scope, LiveInput::Refresh).await?;
    assert!(!ninety_nine.html.contains("id=\"activity-next\""));
    assert_eq!(
        ninety_nine.html.matches("<tr id=\"activity-entry-").count(),
        99
    );
    post(
        db,
        ledger,
        scope,
        account.id,
        capital,
        "0.01",
        date(2026, 10, 17),
        "Hundredth",
    )
    .await?;
    // Timed Refresh does not turn activity into a moving window.
    assert_eq!(
        ninety_nine.html,
        update(db, &mut state, scope, LiveInput::Refresh)
            .await?
            .html
    );
    let hundred = update(db, &mut state, scope, LiveInput::Params(&q)).await?;
    has(&hundred, "id=\"activity-next\"");
    let old_next = query(&href(&hundred.html, "activity-next"));
    post(
        db,
        ledger,
        scope,
        account.id,
        capital,
        "0.01",
        date(2026, 10, 17),
        "Hundred and first",
    )
    .await?;
    let old = update(db, &mut state, scope, LiveInput::Params(&old_next)).await?;
    assert_eq!(old.html.matches("<tr id=\"activity-entry-").count(), 0);
    assert!(old.html.contains("1.00"));
    let first = update(db, &mut state, scope, LiveInput::Params(&q)).await?;
    assert_eq!(first.html.matches("<tr id=\"activity-entry-").count(), 100);
    assert!(first.html.contains("1.01"));
    let next = query(&href(&first.html, "activity-next"));
    assert_eq!(next["closing"], "excluded");
    let second = update(db, &mut state, scope, LiveInput::Params(&next)).await?;
    assert_eq!(second.html.matches("<tr id=\"activity-entry-").count(), 1);
    assert!(second.html.contains("1.01"));
    assert!(!second.html.contains("id=\"activity-next\""));
    // Who posted each entry is named, not numbered.
    assert!(first.html.contains("by Ada Manager"));
    assert!(!first.html.contains("by user 1"));
    // Exercise escaping through the shared activity cells as well.
    let mut own = mount(db, services, scope, Some(cash), &q).await?;
    let html = update(db, &mut own, scope, LiveInput::Refresh).await?.html;
    assert!(html.contains("Current income &#60;escaped&#62;"));
    assert!(html.contains("report &lt;evidence&gt; &amp; history"));
    println!("NT2: activity 99/100/101 boundary, empty final page, stable 1.01 whole-window total, pinned cursor, no timed reread, escaped labels");
    Ok(())
}
