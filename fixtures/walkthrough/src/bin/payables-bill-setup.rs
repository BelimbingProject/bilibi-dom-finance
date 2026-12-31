//! A new payables clerk opens "+ Bill" in a company that is not set up yet:
//! the dialog says what is missing, who can put it right and where, instead of
//! opening empty. `cargo run -p bilibi-finance-walkthrough-fixture --bin
//! payables-bill-setup` on a disposable database walks the company from nothing
//! to ready and asserts what the dialog says at each step, for a person who
//! can fix it, one who can read the books but not fix them, and one who cannot
//! read them at all. When `BILIBI_ATTACHMENTS_DEMO_ROOT` is set (as in
//! `scripts/run-walkthroughs.sh`), it also exercises filling a new bill from a
//! PDF (`payables-bill-setup/fill.rs`).
#[path = "payables-bill-setup/fill.rs"]
mod fill;
use bilibi_authz::grants::{Direct, Grants};
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::{AccountType, Ledger, Money, NewAccount, NewBook};
use bilibi_finance_payables::{
    DocumentLineInput, NewDocument, Payables, PayablesError, Settings, SettingsInput, VendorInput,
};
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
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::seeds::run(db, &modules, services.catalog()?, services).await?;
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

    // 1. No book: every missing step is listed up front, and three people get
    // three different answers, each with a way out.
    let html = dialog(db, &pages, &manager).await?;
    says(&html, "Set up before recording a bill");
    says(&html, "A few steps are left");
    not_says(&html, "One step is left");
    says(&html, "book is not open yet");
    says(&html, "Open it first.");
    says(&html, "href=\"/finance/ledger/books/1\"");
    says(&html, "Chart of accounts");
    says(&html, "href=\"/finance/ledger/accounts\"");
    says(&html, "There is no supplier yet.");
    says(&html, "href=\"/finance/payables/vendors\"");
    says(&html, "Payables is not set up yet");
    says(&html, "so a bill cannot be approved or posted");
    says(&html, "href=\"/finance/payables/setup\"");
    says(&html, "payables-record-close");
    not_says(&html, "Nothing to record here");
    not_says(&html, "Ask a person with the Finance role");
    println!(
        "PASS: with no book the dialog lists every missing step up front for a person who can fix it"
    );

    grants
        .set_direct(db, &admin, 2, "finance.ledger.view", Some(Direct::Deny))
        .await?;
    let html = dialog(db, &pages, &viewer).await?;
    says(&html, "You cannot read the books of this company");
    says(
        &html,
        "Ask an administrator for the Finance role, which lets you read those books.",
    );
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
    says(&html, "A few steps are left");
    not_says(&html, "One step is left");
    says(&html, "Ask a person with the Finance role to open it.");
    says(
        &html,
        "Ask a person with the Finance role to add an expense or asset account.",
    );
    says(
        &html,
        "Ask a person with the Finance role to add the supplier this bill is from.",
    );
    says(
        &html,
        "Ask a person with the Finance role to choose the account that holds what you owe suppliers.",
    );
    not_says(&html, "href=\"/finance/ledger/books/1\"");
    not_says(&html, "href=\"/finance/ledger/accounts\"");
    not_says(&html, "href=\"/finance/payables/vendors\"");
    not_says(&html, "href=\"/finance/payables/setup\"");
    says(&html, "payables-record-close");
    println!("PASS: a person who cannot fix it is told whom to ask, with no link to a page they cannot use");

    // 2. The book is open: the chart, the supplier and Payables setup remain.
    bilibi_finance_walkthrough_fixture::open_book_alone(&ledger, db,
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
    says(&html, "A few steps are left");
    says(&html, "Chart of accounts");
    says(&html, "href=\"/finance/ledger/accounts\"");
    says(&html, "There is no supplier yet.");
    says(&html, "href=\"/finance/payables/vendors\"");
    says(&html, "Payables is not set up yet");
    says(&html, "so a bill cannot be approved or posted");
    says(&html, "href=\"/finance/payables/setup\"");
    not_says(&html, "book is not open yet");
    println!(
        "PASS: with the book open the dialog lists the chart, the supplier and Payables setup"
    );

    // 3. Two accounts and supplier states: missing, inactive, unavailable
    // linked company, and active (leaving only the setup that blocks posting).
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
    let expense = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &account("5000", "Office supplies", AccountType::Expense),
        )
        .await?
        .id;
    let html = dialog(db, &pages, &manager).await?;
    not_says(&html, "Chart of accounts");
    says(&html, "There is no supplier yet.");

    let vendor_id = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "setup-party",
        "North Paper",
    )
    .await?;
    let vendor = payables
        .get_vendor(db, &manager, COMPANY, vendor_id)
        .await?;
    let vendor_input = |active| VendorInput {
        record_kind: Some("company".into()),
        record_id: Some(vendor.party.id),
        new_company: None,
        new_person: None,
        payment_terms_days: 0,
        payable_account_id: None,
        expense_account_id: None,
        tax_code_id: None,
        active,
        ..Default::default()
    };
    payables
        .update_vendor(db, &manager, COMPANY, vendor_id, &vendor_input(false))
        .await?;
    let html = dialog(db, &pages, &manager).await?;
    not_says(&html, "There is no supplier yet.");
    says(
        &html,
        "suppliers can be billed yet: each is inactive or linked to an unavailable company or contact.",
    );
    says(&html, "Activate one or add another supplier.");
    says(&html, "Open suppliers");
    println!("PASS: an inactive supplier is reported as unavailable to bill, not missing");

    payables
        .update_vendor(db, &manager, COMPANY, vendor_id, &vendor_input(true))
        .await?;
    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='pending' WHERE id=$1",
            &[&vendor.party.id],
        )
        .await?;
    let html = dialog(db, &pages, &viewer).await?;
    not_says(&html, "There is no supplier yet.");
    says(
        &html,
        "suppliers can be billed yet: each is inactive or linked to an unavailable company or contact.",
    );
    says(
        &html,
        "Ask a person with the Finance role to activate one or add another supplier.",
    );
    not_says(&html, "href=\"/finance/payables/vendors\"");
    println!(
        "PASS: a supplier linked to a pending company is reported as unavailable to bill, not missing"
    );

    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='active' WHERE id=$1",
            &[&vendor.party.id],
        )
        .await?;
    let html = dialog(db, &pages, &manager).await?;
    says(&html, "payables-record-vendor");
    says(&html, "payables-record-heads-up");
    says(&html, "so a bill cannot be approved or posted");
    not_says(&html, "Set up before recording a bill");
    println!(
        "PASS: only Payables setup left: the form opens with a note that approving and posting wait for it"
    );

    // 3b. A draft can be recorded, but approving it before Payables is set up
    // is refused before anything is saved; the bill page says what is missing
    // and where, and withholds Approve until setup is complete.
    for capability in [
        "finance.payables.documents.create",
        "finance.payables.documents.approve",
    ] {
        grants
            .set_direct(
                db,
                &admin,
                1,
                capability,
                Some(Direct::Allow(bilibi_authz::Reach::All)),
            )
            .await?;
    }
    let units = ledger.get_book(db, &manager, COMPANY).await?.minor_units;
    let draft = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &NewDocument {
                vendor_id: Some(vendor_id),
                party_document_number: Some("SETUP-001".into()),
                document_date: jiff::civil::date(2026, 12, 15),
                due_date: None,
                currency_code: None,
                exchange_rate: None,
                description: None,
                lines: vec![DocumentLineInput {
                    description: "Paper".into(),
                    account_id: expense,
                    amount: Money::parse("100.00", units)?,
                    tax_code_id: None,
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,
                    tariff_code: None,
                    dimensions: Vec::new(),
                }],
                tax_lines: None,
            },
        )
        .await?;
    assert_eq!(draft.status, "draft");
    let (path, query) = (
        HashMap::from([("id".into(), draft.id.to_string())]),
        HashMap::new(),
    );
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "bill",
            scope: Some(&manager),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let body = state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: "",
            input: LiveInput::Refresh,
        })
        .await?;
    let html = body.html.to_string();
    says(&html, "payables-bill-setup");
    says(&html, "Payables is not set up yet");
    says(&html, "href=\"/finance/payables/setup\"");
    says(&html, "Open Payables settings");
    not_says(&html, "payables-bill-approve");
    println!(
        "PASS: a draft bill page says Payables setup is missing, links to it, and withholds Approve"
    );

    match payables
        .approve_document(db, &manager, COMPANY, draft.id)
        .await
    {
        Err(PayablesError::Invalid(errors)) => assert!(
            errors
                .iter()
                .any(|e| e.message.contains("Payables is not set up yet")),
            "{errors:?}"
        ),
        other => panic!("approval before setup should be refused, got {other:?}"),
    }
    let kept = payables
        .get_document(db, &manager, COMPANY, draft.id)
        .await?;
    assert_eq!(
        kept.status, "draft",
        "the refused approval left the draft as it was"
    );
    assert!(kept.approved_by_user_id.is_none());
    println!("PASS: the facade refuses approving the draft before setup and leaves it unchanged");

    // `serve` keeps this company as it stands now (a draft bill, Payables not
    // set up) behind the real app, to inspect the bill page in a browser.
    // Accounts: manager@example.test, admin@example.test, viewer@example.test.
    if std::env::args().nth(1).as_deref() == Some("serve") {
        let listener = tokio::net::TcpListener::bind(
            std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:4316".into()),
        )
        .await?;
        println!("Bill setup UI listening at {origin}");
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
        return Ok(());
    }

    // 4. Set up: the dialog is the plain form; deactivating the only supplier
    // leaves one step left.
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
    let body = state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: "",
            input: LiveInput::Refresh,
        })
        .await?;
    let html = body.html.to_string();
    not_says(&html, "payables-bill-setup");
    says(&html, "payables-bill-approve");
    println!(
        "PASS: after Payables setup the draft bill page drops the setup note and offers Approve"
    );
    let html = dialog(db, &pages, &manager).await?;
    says(&html, "payables-record-vendor");
    not_says(&html, "payables-record-heads-up");
    not_says(&html, "Set up before recording a bill");
    println!("PASS: a second visit after setup opens the form with nothing in the way");

    payables
        .update_vendor(db, &manager, COMPANY, vendor_id, &vendor_input(false))
        .await?;
    let html = dialog(db, &pages, &manager).await?;
    says(&html, "One step is left before a bill can be recorded");
    says(
        &html,
        "suppliers can be billed yet: each is inactive or linked to an unavailable company or contact.",
    );
    println!("PASS: when only one step is left, the checklist says so");
    if std::env::var_os("BILIBI_ATTACHMENTS_DEMO_ROOT").is_some() {
        payables
            .update_vendor(db, &manager, COMPANY, vendor_id, &vendor_input(true))
            .await?;
        fill::run(db, services, &manager, &viewer, &admin, expense).await?;
    }
    Ok(())
}
