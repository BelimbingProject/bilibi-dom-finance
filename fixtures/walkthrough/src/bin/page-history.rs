//! Disposable walkthrough proof for the History on the title row of every
//! Finance page that edits: a person who may edit a page reads its changes
//! without the audit permission, a person who may only view it is refused, and
//! nobody reads another company's or another tenant's changes.
//!
//! `page-history` makes its own changes through the contracts the pages call.
//! `page-history scan` opens every such page over the records another
//! walkthrough left in DATABASE_URL and prints how many changes each showed;
//! it changes nothing but desks and roles.
use bilibi_authz::grants::Grants;
use bilibi_database::{Db, Error};
use bilibi_finance_walkthrough_fixture::{
    commit_write_operation, install, limit_contractor_to_company,
    page_history::{changes, every_page, panel, reader, PAGES},
    sign_in, vendors,
};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_einvoice_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payroll_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reports_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_fixed_assets_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reconciliation_roles!();
macro_rules! roles {
    ($module:literal, $manager:expr, $viewer:expr) => {
        inventory::submit! { bilibi_module_registry::Contribution::new(bilibi_authz::VOCABULARY, concat!("walkthrough.fixture.page-history.", $module), bilibi_module_registry::Provenance { module: $module, source: file!(), line: line!() }, &bilibi_authz::VocabularyContribution {
            domains: &[], verbs: &[], capabilities: &[], system_principals: &[],
            roles: &[
                bilibi_authz::RoleDefinition { code: "manager", name: "manager", description: "Walkthrough manager", grant_all: false, capabilities: $manager },
                bilibi_authz::RoleDefinition { code: "viewer", name: "viewer", description: "Walkthrough viewer", grant_all: false, capabilities: &[$viewer] },
            ],
        }) }
    };
}
roles!(
    "finance/sst",
    &bilibi_finance_sst::CAPABILITIES,
    bilibi_finance_sst::VIEW
);
roles!(
    "finance/receivables",
    &bilibi_finance_receivables::CAPABILITIES,
    bilibi_finance_receivables::VIEW
);
roles!(
    "finance/consolidation",
    &bilibi_finance_consolidation::CAPABILITIES,
    bilibi_finance_consolidation::VIEW
);

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;
type Shown = Result<String, Error>;

const MANAGER: i64 = 1;
const VIEWER: i64 = 2;
const AUDITOR: i64 = 3;
const CONTRACTOR: i64 = 7;
const LEDGER: &str = "finance/ledger.pages";

#[derive(Default)]
struct Proof {
    failed: usize,
}
impl Proof {
    fn check(&mut self, label: &str, ok: bool) {
        println!("{} {label}", if ok { "PASS:" } else { "FAIL:" });
        self.failed += usize::from(!ok);
    }
}

fn shows(panel: &Shown, text: &str) -> bool {
    panel.as_ref().is_ok_and(|html| html.contains(text))
}
fn refused(panel: &Shown) -> bool {
    matches!(
        panel,
        Err(Error::Forbidden | Error::NotFound | Error::Invalid)
    )
}

/// Whether the reader sees no change at all, a refusal included. A panel
/// without changes draws no control.
fn empty(panel: &Shown) -> bool {
    panel.as_ref().map_or(true, |html| changes(html) == 0)
}

/// Saves one change through the contract its page calls and answers the
/// record's id.
async fn save(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    key: &'static str,
    input: Value,
) -> Outcome<i64> {
    let saved = commit_write_operation(db, services, scope, key, &input).await?;
    if saved.get("result").is_none() {
        return Err(format!("{key} was not saved: {saved}").into());
    }
    Ok(saved["result"]["record"]["id"]
        .as_i64()
        .or(saved["result"]["id"].as_i64())
        .unwrap_or_default())
}

async fn account(db: &Db, company: i64, code: &str) -> Outcome<i64> {
    Ok(db
        .get()
        .await?
        .query_one(
            "SELECT id FROM finance_ledger_accounts WHERE tenant_id=1 AND company_id=$1 AND code=$2",
            &[&company, &code],
        )
        .await?
        .get(0))
}

/// Opens the pages of whatever another walkthrough left behind.
async fn scan(db: &mut Db, services: &Services) -> Outcome<()> {
    println!("page | opened | changes shown | refused");
    for found in every_page(db, services, MANAGER).await? {
        println!(
            "{} {} | {} | {} | {}",
            found.page.service, found.page.operation, found.opened, found.changes, found.refused
        );
        if std::env::var("PAGE_HISTORY_SAMPLES").is_ok() {
            if let Some((address, html)) = found.sample {
                println!("  {address}: {}", words(&html));
            }
        }
    }
    Ok(())
}

/// The words of a panel, for a person to read.
fn words(html: &str) -> String {
    let mut text = String::new();
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => tag = true,
            '>' => {
                tag = false;
                text.push(' ');
            }
            c if !tag => text.push(c),
            _ => {}
        }
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    text.chars().take(1_500).collect()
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4385".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    let services = &app.services;
    if std::env::args().nth(1).as_deref() == Some("scan") {
        services
            .get::<Grants>("base/authz.grants")?
            .reconcile(db)
            .await?;
        return scan(db, services).await;
    }
    install(db, services).await?;
    let mut proof = Proof::default();

    println!("== Changes in Company 001 and Company 002, saved as the pages save them");
    // Staff read the audit log and may not edit Finance; the manager is the
    // other way round.
    db.get()
        .await?
        .batch_execute(
            "INSERT INTO principal_capabilities(tenant_id,user_id,capability,is_allowed) VALUES(1,3,'admin.audit.log.list',true) ON CONFLICT DO NOTHING",
        )
        .await?;
    let first = reader(db, services, 1, MANAGER, Some(1)).await?;
    save(
        db,
        services,
        &first,
        "finance.ledger.book.open",
        json!({"company_id": 2, "currency_code": "MYR", "minor_units": 2}),
    )
    .await?;
    for (company, name) in [(1, "FIRST"), (2, "SECOND")] {
        let scope = reader(db, services, 1, MANAGER, Some(company)).await?;
        for (code, title, kind) in [
            ("1990", "Clearing", "asset"),
            ("2990", "Owed to suppliers", "liability"),
            ("4990", "Other sales", "income"),
        ] {
            save(
                db,
                services,
                &scope,
                "finance.ledger.account.create",
                json!({"company_id": company, "code": code, "name": title, "account_type": kind}),
            )
            .await?;
        }
        let clearing = account(db, company, "1990").await?;
        let owed = account(db, company, "2990").await?;
        let sales = account(db, company, "4990").await?;
        save(
            db,
            services,
            &scope,
            "finance.ledger.account.update",
            json!({"company_id": company, "account_id": clearing, "name": format!("{name}-ACCOUNT")}),
        )
        .await?;
        save(
            db,
            services,
            &scope,
            "finance.payables.settings.put",
            json!({"company_id": company, "payable_account_id": owed, "reason": "First setup"}),
        )
        .await?;
        let tax = save(
            db,
            services,
            &scope,
            "finance.payables.tax_code.create",
            json!({"company_id": company, "code": "INPUT", "name": "Input tax", "rate": "6", "account_id": clearing}),
        )
        .await?;
        save(
            db,
            services,
            &scope,
            "finance.payables.tax_code.update",
            json!({"company_id": company, "tax_code_id": tax, "name": format!("{name}-PURCHASE-TAX")}),
        )
        .await?;
        save(
            db,
            services,
            &scope,
            "finance.receivables.setup.configure",
            json!({"company_id": company, "receivable_account_id": clearing, "income_account_id": sales}),
        )
        .await?;
        save(
            db,
            services,
            &scope,
            "finance.receivables.setup.configure",
            json!({"company_id": company, "invoice_layout": {"address": format!("{name}-ADDRESS")}}),
        )
        .await?;
        save(
            db,
            services,
            &scope,
            "finance.reports.sections.set",
            json!({"company_id": company, "sections": [{"report": "profit_and_loss", "name": format!("{name}-HEADING"), "accounts": ["4990"]}]}),
        )
        .await?;
        let supplier = vendors::vendor(
            db,
            services,
            &scope,
            company,
            &name.to_lowercase(),
            &format!("{name}-SUPPLIER"),
        )
        .await?;
        save(
            db,
            services,
            &scope,
            "finance.payables.vendor.update",
            json!({"company_id": company, "vendor_id": supplier, "payment_terms_days": 45}),
        )
        .await?;
    }
    let year: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT id FROM finance_ledger_fiscal_years WHERE tenant_id=1 AND company_id=1 ORDER BY start_date LIMIT 1",
            &[],
        )
        .await?
        .get(0);
    let sales = account(db, 1, "4990").await?;
    for annual in ["120000", "150000"] {
        save(
            db,
            services,
            &first,
            "finance.reports.budget.line.save",
            json!({"company_id": 1, "fiscal_year_id": year, "account_id": sales, "annual": annual}),
        )
        .await?;
    }
    let period: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT id FROM finance_ledger_periods WHERE tenant_id=1 AND fiscal_year_id=$1 ORDER BY start_date LIMIT 1",
            &[&year],
        )
        .await?
        .get(0);
    save(
        db,
        services,
        &first,
        "finance.ledger.period.close",
        json!({"company_id": 1, "period_id": period}),
    )
    .await?;
    let group = save(
        db,
        services,
        &first,
        "finance.consolidation.group.create",
        json!({"name": "Orchard Group", "parent_label": "Orchard Holdings"}),
    )
    .await?;
    let member = save(
        db,
        services,
        &first,
        "finance.consolidation.member.add",
        json!({"group_id": group, "company_id": 2, "method": "equity", "share": "30"}),
    )
    .await?;
    save(
        db,
        services,
        &first,
        "finance.consolidation.member.update",
        json!({"member_id": member, "share": "35"}),
    )
    .await?;
    limit_contractor_to_company(db, services, 2).await?;

    let first = reader(db, services, 1, MANAGER, Some(1)).await?;
    let second = reader(db, services, 1, MANAGER, Some(2)).await?;
    let viewer = reader(db, services, 1, VIEWER, Some(1)).await?;
    let auditor = sign_in(db, services, 1, AUDITOR).await?;
    let contractor = reader(db, services, 1, CONTRACTOR, Some(2)).await?;
    let other = sign_in(db, services, 2, 5).await?;
    let audits = |scope: &Scope| {
        let scope = scope.clone();
        async move |db: &Db| -> Outcome<bool> {
            let client = db.get().await?;
            Ok(bilibi_authz::effective_capabilities(&**client, &scope)
                .await?
                .contains("admin.audit.log.list"))
        }
    };
    proof.check(
        "the manager and the viewer do not hold the audit permission; staff do",
        !audits(&first)(db).await? && !audits(&viewer)(db).await? && audits(&auditor)(db).await?,
    );

    println!("== Pages that edit a company's settings or lists");
    let here = json!({});
    for (service, operation, own, foreign) in [
        (
            "finance/payables.pages",
            "setup",
            "FIRST-PURCHASE-TAX",
            "SECOND-PURCHASE-TAX",
        ),
        (
            "finance/receivables.pages",
            "settings",
            "FIRST-ADDRESS",
            "SECOND-ADDRESS",
        ),
        (
            "finance/reports.section-pages",
            "sections",
            "FIRST-HEADING",
            "SECOND-HEADING",
        ),
        (
            "finance/payables.pages",
            "vendors",
            "FIRST-SUPPLIER",
            "SECOND-SUPPLIER",
        ),
    ] {
        let mine = panel(db, services, &first, service, operation, &here).await?;
        proof.check(
            &format!("{operation}: an editor without the audit permission sees the changes"),
            shows(&mine, own) && mine.as_ref().is_ok_and(|html| changes(html) > 0),
        );
        proof.check(
            &format!("{operation}: and none of Company 002's"),
            !shows(&mine, foreign),
        );
        let theirs = panel(db, services, &second, service, operation, &here).await?;
        proof.check(
            &format!("{operation}: working in Company 002, only that company's"),
            shows(&theirs, foreign) && !shows(&theirs, own),
        );
        proof.check(
            &format!("{operation}: the view-only person is refused"),
            refused(&panel(db, services, &viewer, service, operation, &here).await?),
        );
        // The other tenant's manager edits this page for their own company.
        let elsewhere = panel(db, services, &other, service, operation, &here).await?;
        proof.check(
            &format!("{operation}: another tenant sees none of either company"),
            !shows(&elsewhere, own) && !shows(&elsewhere, foreign) && empty(&elsewhere),
        );
    }

    println!("== A record's page");
    let own = account(db, 1, "1990").await?;
    let foreign = account(db, 2, "1990").await?;
    let at = |id: i64, company: i64| json!({"id": id.to_string(), "company": company.to_string()});
    let mine = panel(db, services, &first, LEDGER, "account", &at(own, 1)).await?;
    proof.check(
        "the editor sees the account's rename and nothing of another account",
        shows(&mine, "FIRST-ACCOUNT") && !shows(&mine, "SECOND-ACCOUNT"),
    );
    proof.check(
        "the view-only person is refused",
        refused(&panel(db, services, &viewer, LEDGER, "account", &at(own, 1)).await?),
    );
    proof.check(
        "a person of another tenant is refused",
        refused(&panel(db, services, &other, LEDGER, "account", &at(own, 1)).await?),
    );
    proof.check(
        "a person who may edit only Company 002 sees that company's account",
        shows(
            &panel(
                db,
                services,
                &contractor,
                LEDGER,
                "account",
                &at(foreign, 2),
            )
            .await?,
            "SECOND-ACCOUNT",
        ),
    );
    proof.check(
        "and is refused Company 001's, whatever company the address claims",
        refused(&panel(db, services, &contractor, LEDGER, "account", &at(own, 1)).await?)
            && refused(&panel(db, services, &contractor, LEDGER, "account", &at(own, 2)).await?),
    );
    for (label, address) in [
        ("no record", json!({})),
        ("text for a record", json!({"id": "1 OR 1=1"})),
        ("a negative record", json!({"id": "-1"})),
        ("a record that does not exist", json!({"id": "999999"})),
    ] {
        proof.check(
            &format!("an address with {label} is refused"),
            refused(&panel(db, services, &first, LEDGER, "account", &address).await?),
        );
    }
    let audited = panel(db, services, &auditor, LEDGER, "account", &at(own, 1)).await?;
    proof.check(
        "whoever holds the audit permission reads it as before",
        shows(&audited, "FIRST-ACCOUNT"),
    );

    println!("== Lists of a company and of a tenant");
    let closed = panel(db, services, &first, LEDGER, "years", &here).await?;
    proof.check(
        "a closed month is named by month",
        shows(&closed, "January 2026 closed"),
    );
    let budgets = panel(
        db,
        services,
        &first,
        "finance/reports.pages",
        "budgets",
        &here,
    )
    .await?;
    proof.check(
        "a budget change is headed by account and year, with both amounts",
        shows(&budgets, "Other sales · 4990, January to December 2026")
            && shows(&budgets, "120000")
            && shows(&budgets, "150000"),
    );
    let groups = panel(
        db,
        services,
        &first,
        "finance/consolidation.pages",
        "groups",
        &here,
    )
    .await?;
    proof.check(
        "a member's new share is headed by group and company",
        shows(&groups, "Orchard Group · ") && shows(&groups, "35"),
    );
    proof.check(
        "the view-only person is refused the groups",
        refused(
            &panel(
                db,
                services,
                &viewer,
                "finance/consolidation.pages",
                "groups",
                &here,
            )
            .await?,
        ),
    );

    println!("== A page without History, and a page nobody declared");
    for (service, operation) in [
        ("finance/payables.pages", "bills"),
        ("finance/ledger.pages", "trial"),
        ("finance/ledger.pages", "nonsense"),
    ] {
        proof.check(
            &format!("{operation} has none, even by a hand-made request"),
            refused(&panel(db, services, &first, service, operation, &here).await?),
        );
    }

    println!("== Every page that shows changes");
    for found in every_page(db, services, MANAGER).await? {
        println!(
            "{} {}: {} opened, {} changes, {} refused",
            found.page.service, found.page.operation, found.opened, found.changes, found.refused
        );
    }
    let mut leaks = 0;
    for page in PAGES {
        // Record 1 of Company 001, or the page itself.
        let address = json!({"id": "1", "company": "1"});
        for scope in [&viewer, &other] {
            let shown = panel(db, services, scope, page.service, page.operation, &address).await?;
            // A page of the current company opens for the other tenant's own
            // company, which has saved nothing.
            if !refused(&shown) && (scope.user() == VIEWER || !empty(&shown)) {
                println!(
                    "{} {} opened for {}",
                    page.service,
                    page.operation,
                    scope.user()
                );
                leaks += 1;
            }
        }
    }
    proof.check(
        "none opens for the view-only person, or shows another tenant a change",
        leaks == 0,
    );

    println!("== What an AI connection reads for the same page");
    let registry = services.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?;
    let ask = json!({"page": "/finance/payables/setup"});
    let mut answers = Vec::new();
    for scope in [&first, &viewer] {
        answers.push(
            registry
                .read(db, scope, "base.audit_views.record.history", &ask)
                .await
                .map(|answer| answer.to_string()),
        );
    }
    proof.check(
        "the editor's connection reads the changes the editor sees",
        answers[0]
            .as_ref()
            .is_ok_and(|text| text.contains("FIRST-PURCHASE-TAX")),
    );
    proof.check(
        "the view-only person's connection is refused",
        answers[1].is_err(),
    );

    println!("== The permission ends");
    let grants = services.get::<Grants>("base/authz.grants")?;
    let admin = sign_in(db, services, 1, 4).await?;
    grants
        .set_direct(
            db,
            &admin,
            MANAGER,
            bilibi_finance_ledger::MANAGE_ACCOUNTS,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let first = reader(db, services, 1, MANAGER, Some(1)).await?;
    proof.check(
        "an editor whose permission is taken away is refused",
        refused(&panel(db, services, &first, LEDGER, "account", &at(own, 1)).await?),
    );
    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='archived' WHERE tenant_id=1 AND id=2",
            &[],
        )
        .await?;
    proof.check(
        "an archived company has no editor, so no History",
        refused(
            &panel(
                db,
                services,
                &contractor,
                LEDGER,
                "account",
                &at(foreign, 2),
            )
            .await?,
        ),
    );

    if proof.failed > 0 {
        return Err(format!("{} checks failed", proof.failed).into());
    }
    println!("All page History checks passed");
    Ok(())
}
