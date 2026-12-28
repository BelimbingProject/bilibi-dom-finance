//! A new payables clerk opens "+ Bill" in a company that is not set up yet:
//! the dialog says what is missing, who can put it right and where, instead of
//! opening empty. `cargo run -p bilibi-finance-walkthrough-fixture --bin
//! payables-bill-setup` on a disposable database walks the company from nothing
//! to ready and asserts what the dialog says at each step, for a person who
//! can fix it, one who can read the books but not fix them, and one who cannot
//! read them at all.
use bilibi_authz::grants::{Direct, Grants};
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::{AccountType, Ledger, NewAccount, NewBook};
use bilibi_finance_payables::{Payables, Settings, SettingsInput};
use bilibi_finance_walkthrough_fixture::{install_platform, install_staff, sign_in};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use std::collections::HashMap;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

const COMPANY: i64 = 1;

/// Opens the Bills page as `scope`, presses "+ Bill" and returns the page.
async fn dialog(db: &mut Db, pages: &PageService<Scope, Error>, scope: &Scope) -> Outcome<String> {
    let none = HashMap::new();
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "bills",
            scope: Some(scope),
            path: &none,
            query: &none,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let event = serde_json::json!({"type":"show_record"});
    let body = state
        .update(LiveRequest {
            db,
            scope,
            credential: "",
            input: LiveInput::Event(&event),
        })
        .await?;
    Ok(body.html.to_string())
}

fn says(html: &str, what: &str) {
    assert!(
        html.contains(what),
        "the dialog should say {what:?}: {html}"
    );
}

fn not_says(html: &str, what: &str) {
    assert!(!html.contains(what), "the dialog should not say {what:?}");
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:43999".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    let services = &app.services;
    bilibi_finance_walkthrough_fixture::without_step_up(services)?;
    install_platform(db).await?;
    install_staff(db).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(db).await?;

    // Company 001 has no book, no chart, no supplier and no Payables setup.
    // The manager can fix all of it. The viewer (user 2) records bills, first
    // with no ledger access and then with read access only; the administrator
    // (user 4) grants it.
    let manager = sign_in(db, services, 1, 1).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    for capability in ["finance.payables.view", "finance.payables.documents.create"] {
        grants
            .set_direct(
                db,
                &admin,
                2,
                capability,
                Some(Direct::Allow(bilibi_authz::Reach::All)),
            )
            .await?;
    }

    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let payables = services.get::<Payables>(bilibi_finance_payables::SERVICE)?;
    let pages = services.get::<PageService<Scope, Error>>("finance/payables.pages")?;

    // 1. No book: three people, three different answers, each with a way out.
    let html = dialog(db, &pages, &manager).await?;
    says(&html, "Set up before recording a bill");
    says(&html, "book is not open yet");
    says(&html, "Open it first.");
    says(&html, "href=\"/finance/ledger/books/1\"");
    says(&html, "payables-record-close");
    not_says(&html, "Nothing to record here");
    not_says(&html, "Ask a person with the Finance role");
    println!("PASS: a person who can open the book is told it is not open and sent to it");

    grants
        .set_direct(db, &admin, 2, "finance.ledger.view", Some(Direct::Deny))
        .await?;
    let html = dialog(db, &pages, &viewer).await?;
    says(&html, "You cannot read this company");
    says(&html, "Ask an administrator to check your access");
    not_says(&html, "Set up before recording a bill");
    says(&html, "payables-record-close");
    println!("PASS: a person who cannot read the books is told that, not that the book is missing");

    grants
        .set_direct(
            db,
            &admin,
            2,
            "finance.ledger.view",
            Some(Direct::Allow(bilibi_authz::Reach::All)),
        )
        .await?;
    let html = dialog(db, &pages, &viewer).await?;
    says(&html, "Set up before recording a bill");
    says(&html, "Ask a person with the Finance role to open it.");
    not_says(&html, "href=\"/finance/ledger/books/1\"");
    says(&html, "payables-record-close");
    println!("PASS: a person who cannot fix it is told whom to ask, with no link to a page they cannot use");

    // 2. The book is open: the chart, the supplier and Payables setup remain.
    ledger
        .open_book(
            db,
            &manager,
            COMPANY,
            &NewBook {
                currency_code: "MYR".into(),
                minor_units: 2,
            },
        )
        .await?;
    let html = dialog(db, &pages, &manager).await?;
    says(&html, "Set up before recording a bill");
    says(&html, "Chart of accounts");
    says(&html, "href=\"/finance/ledger/accounts\"");
    says(&html, "There is no supplier yet.");
    says(&html, "href=\"/finance/payables/vendors\"");
    says(&html, "Payables is not set up yet");
    says(&html, "href=\"/finance/payables/setup\"");
    not_says(&html, "book is not open yet");
    println!(
        "PASS: with the book open the dialog lists the chart, the supplier and Payables setup"
    );

    // 3. Two accounts and a supplier leave only the setup that blocks approval.
    // (A starter chart would also set Payables up from its account roles.)
    let account = |code: &str, name: &str, account_type| NewAccount {
        code: code.into(),
        name: name.into(),
        account_type,
        parent_id: None,
        active: true,
        retained_earnings: false,
    };
    let payable = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &account("2000", "Trade payables", AccountType::Liability),
        )
        .await?
        .id;
    ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &account("5000", "Office supplies", AccountType::Expense),
        )
        .await?;
    let html = dialog(db, &pages, &manager).await?;
    not_says(&html, "Chart of accounts");
    says(&html, "There is no supplier yet.");
    bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "setup-party",
        "North Paper",
    )
    .await?;
    let html = dialog(db, &pages, &manager).await?;
    says(&html, "payables-record-vendor");
    says(&html, "payables-record-heads-up");
    says(&html, "so a bill cannot be approved");
    not_says(&html, "Set up before recording a bill");
    println!(
        "PASS: only Payables setup left: the form opens with a note that approval waits for it"
    );

    // 4. Set up: the dialog is the plain form.
    payables
        .put_settings(
            db,
            &manager,
            COMPANY,
            &SettingsInput {
                settings: Settings {
                    payable_account_id: payable,
                    quantity_tolerance: None,
                    price_tolerance: None,
                    realized_fx_gain_account_id: None,
                    realized_fx_loss_account_id: None,
                    supplier_advance_account_id: None,
                },
                reason: None,
            },
        )
        .await?;
    let html = dialog(db, &pages, &manager).await?;
    says(&html, "payables-record-vendor");
    not_says(&html, "payables-record-heads-up");
    not_says(&html, "Set up before recording a bill");
    println!("PASS: a second visit after setup opens the form with nothing in the way");
    Ok(())
}
