//! Upgrade a stored Staff grant and exercise the mounted pages and writes
//! with ordinary accounts. Requires a fresh disposable database.
#[path = "support/page.rs"]
mod page;

use bilibi_authz::grants::{Direct, Grants};
use bilibi_database::Db;
use bilibi_finance_ledger::{
    JournalStatus, Ledger, LedgerError, Money, NewEntry, NewLine, PartnerRight, PeriodStatus,
    PostOptions, MANAGE_DUTY_SEPARATION, MANAGE_EXCHANGE_RATES, POST_ENTRIES, VIEW,
};
use bilibi_finance_payables::{Payables, PayablesError, Settings, SettingsInput};
use bilibi_finance_walkthrough_fixture::{
    adopter_setup::approval_grants::{assign, replace_role},
    commit_write_operation, give_desk, install, install_platform, payments, sign_in, vendors,
    without_step_up, COMPANY, FISCAL_YEAR_START, PASSWORD,
};
use bilibi_tenancy::Scope;
use bilibi_user::{AccountError, AccountField};
use bilibi_web::App;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

// The twelve modules' former Staff grants. No duty policy, rate feed or
// e-invoice credentials, even when Finance is the person's only role.
fn accounting() -> BTreeSet<&'static str> {
    [
        bilibi_finance_ledger::CAPABILITIES.as_slice(),
        &bilibi_finance_attachments::CAPABILITIES,
        &bilibi_finance_consolidation::CAPABILITIES,
        &bilibi_finance_einvoice::CAPABILITIES,
        &bilibi_finance_fixed_assets::CAPABILITIES,
        &bilibi_finance_payables::CAPABILITIES,
        &bilibi_finance_payroll::CAPABILITIES,
        &bilibi_finance_receivables::CAPABILITIES,
        &bilibi_finance_reconciliation::CAPABILITIES,
        &bilibi_finance_reports::CAPABILITIES,
        &bilibi_finance_revaluation::CAPABILITIES,
        &bilibi_finance_sst::CAPABILITIES,
    ]
    .into_iter()
    .flatten()
    .copied()
    .filter(|key| {
        ![
            MANAGE_DUTY_SEPARATION,
            MANAGE_EXCHANGE_RATES,
            bilibi_finance_einvoice::SETTINGS,
        ]
        .contains(key)
    })
    .collect()
}

async fn rights(db: &Db, scope: &Scope) -> Outcome<BTreeSet<&'static str>> {
    Ok(
        bilibi_authz::effective_capabilities(&**db.get().await?, scope)
            .await?
            .into_iter()
            .filter(|key| key.starts_with("finance."))
            .collect(),
    )
}

async fn collisions(db: &mut Db, grants: &Grants) -> Outcome<()> {
    // Before the first install, try each conflict alone, including a custom
    // grant and a member who must never inherit the new role's rights.
    for (code, name) in [("finance", "Local team"), ("local_team", "Finance")] {
        let tx = db.get_mut().await?.transaction().await?;
        let id: i64 = tx
            .query_one(
                "INSERT INTO roles(tenant_id,company_id,code,name)
                 VALUES(2,100,$1,$2) RETURNING id",
                &[&code, &name],
            )
            .await?
            .get(0);
        tx.execute(
            "INSERT INTO role_capabilities(tenant_id,role_id,capability) VALUES(2,$1,$2)",
            &[&id, &VIEW],
        )
        .await?;
        tx.execute(
            "INSERT INTO principal_roles(tenant_id,user_id,role_id) VALUES(2,5,$1)",
            &[&id],
        )
        .await?;
        grants.reconcile_tenant_in(&tx, 2).await?;
        let row = tx
            .query_one(
                "SELECT r.id,r.code,r.name,r.is_system,c.capability,p.user_id
                 FROM roles r JOIN role_capabilities c ON (r.tenant_id,r.id)=(c.tenant_id,c.role_id)
                 JOIN principal_roles p ON (r.tenant_id,r.id)=(p.tenant_id,p.role_id)
                 WHERE r.tenant_id=2 AND (r.code='finance' OR r.name='Finance')",
                &[],
            )
            .await?;
        assert_eq!(row.get::<_, i64>(0), id);
        assert_eq!(row.get::<_, &str>(1), code);
        assert_eq!(row.get::<_, &str>(2), name);
        assert!(!row.get::<_, bool>(3));
        assert_eq!(row.get::<_, &str>(4), VIEW);
        assert_eq!(row.get::<_, i64>(5), 5);
        tx.rollback().await?;
    }
    println!("PASS Tenant roles that use the Finance name or code keep their grants and members");
    Ok(())
}

async fn upgrade(db: &mut Db, app: &App, grants: &Grants) -> Outcome<Scope> {
    let services = &app.services;
    replace_role(db, services, 2, "viewer", "staff").await?;
    let staff = sign_in(db, services, 1, 2).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    grants
        .set_direct(
            db,
            &admin,
            3,
            POST_ENTRIES,
            Some(Direct::Allow(bilibi_authz::Reach::All)),
        )
        .await?;
    grants
        .set_direct(db, &admin, 3, VIEW, Some(Direct::Deny))
        .await?;
    let old = accounting();
    db.get().await?.execute(
        "INSERT INTO role_capabilities(tenant_id,role_id,capability)
         SELECT tenant_id,id,unnest($1::text[]) FROM roles WHERE tenant_id=1 AND code='staff' AND is_system",
        &[&old.iter().copied().collect::<Vec<_>>()],
    ).await?;
    assert_eq!(rights(db, &staff).await?, old);
    assert_eq!(grants.reconcile(db).await?, (1, vec![]));
    assert_eq!(grants.reconcile(db).await?, (0, vec![]));
    assert!(rights(db, &staff).await?.is_empty());
    assert!(bilibi_authz::holds(&**db.get().await?, &staff, "workflow.approvals.view").await?);
    let clerk = sign_in(db, services, 1, 3).await?;
    let effective = bilibi_authz::effective_grants(&**db.get().await?, &clerk).await?;
    assert!(effective.direct_allowed.contains(POST_ENTRIES));
    assert!(effective.direct_denied.contains(VIEW));
    assert!(effective.allowed.contains(POST_ENTRIES));
    assert!(!effective.allowed.contains(VIEW));
    println!(
        "PASS Reconciliation withdrew {} Staff grants and preserved direct allows and denies",
        old.len()
    );
    Ok(staff)
}

async fn pages(db: &mut Db, app: &App, addr: &str) -> Outcome<String> {
    let staff = app.user.login(db, "viewer@example.test", PASSWORD).await?;
    let finance = app.user.login(db, "manager@example.test", PASSWORD).await?;
    // The page may name the permission to ask for, so match the refusal's sentence.
    let forbidden = bilibi_ui::forbidden("open this page");
    let message = forbidden.split(" Ask ").next().unwrap_or(&forbidden);
    for path in [
        "/finance/ledger/journals",
        "/finance/ledger/fiscal-years",
        "/finance/payables/bills",
        "/finance/payables/payments",
        "/finance/receivables/invoices",
        "/finance/payroll",
        "/finance/reports",
    ] {
        let (status, html) = page::http_get(addr, path, &staff.token).await?;
        assert_eq!(status, 403, "{path}");
        assert!(
            html.contains(message),
            "{path} lacks the permission message"
        );
        let (status, _) = page::http_get(addr, path, &finance.token).await?;
        assert_eq!(status, 200, "{path}");
        println!("PASS {path} opens for Finance. Staff sees “{message}”");
    }
    Ok(finance.token)
}

/// Send the actual dialog events through the staff router so the reviewed
/// write runs on a server worker with its default stack, including the live
/// transport and the page. The agent calls below run on the main thread.
async fn add_company(addr: &str, token: &str, code: &str) -> Outcome<()> {
    let (path, open, submit, name) = match code {
        "customer" => (
            "/finance/receivables/customers",
            "show_create",
            "create_customer",
            "Juniper Books",
        ),
        "vendor" => (
            "/finance/payables/vendors",
            "show_vendor",
            "create_vendor",
            "Copper Mill",
        ),
        _ => unreachable!(),
    };
    let mut request = format!("ws://{addr}/live").into_client_request()?;
    request
        .headers_mut()
        .insert("Origin", format!("http://{addr}").parse()?);
    request.headers_mut().insert(
        "Cookie",
        format!("{}={token}", bilibi_web::STAFF_COOKIE).parse()?,
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await?;
    let event = |payload| json!({"type":"event","target":"page","payload":payload});
    let messages = [
        json!({"type":"mount","path":path,"params":{}}),
        event(json!({"type":open})),
        event(json!({"type":"new_company","query":format!("  {name}  ")})),
        event(json!({"type":submit})),
    ];
    for (index, mut message) in messages.into_iter().enumerate() {
        let id = index + 1;
        message["request_id"] = json!(id);
        socket.send(Message::text(message.to_string())).await?;
        let reply = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while let Some(frame) = socket.next().await {
                if let Message::Text(text) = frame? {
                    let reply: Value = serde_json::from_str(&text)?;
                    if reply["request_id"] == id {
                        return Ok::<_, Box<dyn std::error::Error>>(reply);
                    }
                }
            }
            Err(format!("{path} closed before reply {id}").into())
        })
        .await??;
        if message["payload"]["type"] == submit {
            assert_eq!(
                reply["notice"]["kind"], "success",
                "{submit}: {}",
                reply["notice"]
            );
            assert!(
                reply["html"]
                    .as_str()
                    .is_some_and(|html| html.contains(name)),
                "{path} missing {name}"
            );
        }
    }
    socket.close(None).await?;
    println!("PASS {path} added and listed {name}");
    Ok(())
}

/// Finance adds a customer or supplier that Companies already records. A new
/// one is Sales or Supply chain, and the refusal names that role.
async fn partners(db: &mut Db, app: &App, maker: &Scope, addr: &str, token: &str) -> Outcome<()> {
    let services = &app.services;
    let core = services.get::<bilibi_company::CompanyService>(bilibi_company::SERVICE)?;
    let admin = sign_in(db, services, 1, 4).await?;
    for (key, right, role, code) in [
        (
            "finance.receivables.customer.create",
            PartnerRight::CUSTOMER,
            bilibi_company::SALES_ROLE,
            "customer",
        ),
        (
            "finance.payables.vendor.create",
            PartnerRight::SUPPLIER,
            bilibi_company::SUPPLY_CHAIN_ROLE,
            "vendor",
        ),
    ] {
        let created = core
            .create_company(
                db,
                &admin,
                &bilibi_company::NewCompany {
                    name: format!("Recorded {code}"),
                    status: Some("active".into()),
                    ..Default::default()
                },
            )
            .await?;
        let bilibi_company::CreateOutcome::Created(known) = created else {
            return Err("fixture company refused".into());
        };
        let input = |party: Value| {
            let mut input = json!({"company_id":COMPANY,"payment_terms_days":0});
            if key.ends_with("vendor.create") {
                input["active"] = json!(true);
            }
            for (field, value) in party.as_object().unwrap() {
                input[field] = value.clone();
            }
            input
        };
        let existing = input(json!({"record_kind":"company","record_id":known.id}));
        let new = input(json!({"new_company":{"name":format!("New {code}")}}));
        for attempt in [&existing, &new] {
            let refused = commit_write_operation(db, services, maker, key, attempt)
                .await
                .expect_err("Finance alone records no new relationship");
            let Some(bilibi_agent_api::Error::InvalidInput(fields)) =
                refused.downcast_ref::<bilibi_agent_api::Error>()
            else {
                return Err(format!("{key}: {refused:?}").into());
            };
            assert_eq!(fields["base"], [right.refusal()]);
        }
        // Sales or Supply chain records the relationship; Finance then adds it.
        let relation = db
            .get()
            .await?
            .query_one(
                "SELECT id FROM company_relationship_roles WHERE tenant_id=1 AND code=$1",
                &[&code],
            )
            .await?
            .get::<_, i64>(0);
        commit_write_operation(
            db,
            services,
            &admin,
            "core.company.relationship.assign",
            &json!({"source_organisation_id":COMPANY,"target_kind":"organisation","target_id":known.id,"role_id":relation}),
        )
        .await?;
        commit_write_operation(db, services, maker, key, &existing).await?;
        assign(db, services, maker.user(), role, true).await?;
        commit_write_operation(db, services, maker, key, &new).await?;
        db.release();
        add_company(addr, token, code).await?;
        println!("PASS Finance adds a recorded {code}; a new one needs the {role} role");
        // Sales alone also adds a customer in Finance.
        if role == bilibi_company::SALES_ROLE {
            replace_role(db, services, 3, "clerk", role).await?;
            give_desk(db, 1, 3, COMPANY).await?;
            let sales = sign_in(db, services, 1, 3).await?;
            let own = input(json!({"new_company":{"name":"Sales found this one"}}));
            commit_write_operation(db, services, &sales, key, &own).await?;
            replace_role(db, services, 3, role, "clerk").await?;
            println!("PASS Sales alone adds a new customer in Finance");
        }
        // The rest of the walkthrough adds a supplier.
        if role == bilibi_company::SALES_ROLE {
            assign(db, services, maker.user(), role, false).await?;
        }
    }
    Ok(())
}

/// A Tenant Admin keeps accounts that hold only an ordinary sales job in
/// order, and leaves one that also holds Finance to a Tenant Owner.
async fn ordinary_accounts(db: &mut Db, app: &App) -> Outcome<()> {
    let services = &app.services;
    const TARGET: i64 = 3;
    // Direct permissions keep the full comparison, so clear the ones set earlier.
    let grants = services.get::<Grants>("base/authz.grants")?;
    let authority = sign_in(db, services, 1, 4).await?;
    for key in [POST_ENTRIES, VIEW] {
        grants.set_direct(db, &authority, TARGET, key, None).await?;
    }
    replace_role(db, services, 2, "finance", "tenant_admin").await?;
    replace_role(
        db,
        services,
        TARGET,
        "clerk",
        bilibi_finance_receivables::SALES_WORKFLOW,
    )
    .await?;
    let helper = sign_in(db, services, 1, 2).await?;
    let owner = sign_in(db, services, 1, 4).await?;
    for (job, name) in [
        (
            bilibi_finance_receivables::SALES_WORKFLOW,
            "Sales workflow person",
        ),
        (bilibi_company::SALES_ROLE, "Sales person"),
    ] {
        if job == bilibi_company::SALES_ROLE {
            replace_role(
                db,
                services,
                TARGET,
                bilibi_finance_receivables::SALES_WORKFLOW,
                job,
            )
            .await?;
        }
        let account = app.user.account(db, &helper, TARGET).await?;
        let renamed = app
            .user
            .update_account(
                db,
                &helper,
                TARGET,
                account.version,
                AccountField::Name,
                name,
            )
            .await?;
        assert_eq!(renamed.name, name);
        println!("PASS A Tenant Admin renames an account that holds {job}");
    }
    assign(db, services, TARGET, "finance", true).await?;
    let account = app.user.account(db, &helper, TARGET).await?;
    assert!(matches!(
        app.user
            .update_account(
                db,
                &helper,
                TARGET,
                account.version,
                AccountField::Name,
                "Not allowed"
            )
            .await,
        Err(AccountError::Outranked)
    ));
    let account = app.user.account(db, &owner, TARGET).await?;
    app.user
        .update_account(
            db,
            &owner,
            TARGET,
            account.version,
            AccountField::Name,
            "Sales and Finance",
        )
        .await?;
    println!(
        "PASS A Tenant Admin cannot rename an account that also holds Finance; a Tenant Owner can"
    );
    assign(db, services, TARGET, "finance", false).await?;
    replace_role(db, services, TARGET, bilibi_company::SALES_ROLE, "clerk").await?;
    replace_role(db, services, 2, "tenant_admin", "finance").await?;
    Ok(())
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
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    install_platform(db).await?;
    bilibi_walkthrough_fixture::set_instance_role(db, "development").await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?.to_string();
    let app = App::new(&pool, &format!("http://{addr}"))?;
    let services = &app.services;
    without_step_up(services)?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    collisions(db, &grants).await?;
    let installed = install(db, services).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let admin = sign_in(db, services, 1, 4).await?;
    ledger
        .set_duty_separation(db, &admin, COMPANY, true, None)
        .await?;
    let staff = upgrade(db, &app, &grants).await?;
    replace_role(db, services, 1, "manager", "finance").await?;
    let maker = sign_in(db, services, 1, 1).await?;
    assert_eq!(rights(db, &maker).await?, accounting());
    let roles = &grants.vocabulary().roles;
    assert_eq!(roles["finance"].definition.name, "Finance");
    assert!(roles["finance"]
        .capabilities
        .is_subset(&roles["tenant_owner"].capabilities));
    let router = bilibi_web::staff_router(app.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
    });
    let token = pages(db, &app, &addr).await?;

    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .unwrap()
            .id
    };
    let units = installed.book.minor_units;
    let amount = Money::parse("12.34", units)?;
    let entry = NewEntry {
        entry_date: FISCAL_YEAR_START,
        description: "Cash sale".into(),
        reference: None,
        lines: vec![
            NewLine::debit(account("1000"), amount),
            NewLine::credit(account("4000"), amount),
        ],
    };
    assert!(matches!(
        ledger
            .post_entry(db, &staff, COMPANY, &entry, &PostOptions::default())
            .await,
        Err(LedgerError::Unauthorized)
    ));
    assert!(matches!(
        ledger.submit_journal(db, &staff, COMPANY, &entry).await,
        Err(LedgerError::Unauthorized)
    ));
    let period = ledger.list_fiscal_years(db, &maker, COMPANY).await?[0].periods[0].id;
    assert!(matches!(
        ledger.close_period(db, &staff, COMPANY, period, None).await,
        Err(LedgerError::Unauthorized)
    ));
    assert_eq!(
        ledger
            .close_period(db, &maker, COMPANY, period, None)
            .await?
            .status,
        PeriodStatus::Closed
    );
    let reason = "Record a late sale";
    assert!(matches!(
        ledger
            .reopen_period(db, &staff, COMPANY, period, reason)
            .await,
        Err(LedgerError::Unauthorized)
    ));
    assert_eq!(
        ledger
            .reopen_period(db, &maker, COMPANY, period, reason)
            .await?
            .status,
        PeriodStatus::Open
    );
    let journal = ledger.submit_journal(db, &maker, COMPANY, &entry).await?;
    assert!(matches!(
        ledger
            .approve_journal(db, &staff, COMPANY, journal.id)
            .await,
        Err(LedgerError::Unauthorized)
    ));
    assert!(matches!(
        ledger
            .approve_journal(db, &maker, COMPANY, journal.id)
            .await,
        Err(LedgerError::ApprovalRefused(_))
    ));
    let p = services.get::<Payables>(bilibi_finance_payables::SERVICE)?;
    let settings = SettingsInput {
        settings: Settings {
            payable_account_id: account("2000"),
            quantity_tolerance: None,
            price_tolerance: None,
            realized_fx_gain_account_id: None,
            realized_fx_loss_account_id: None,
            supplier_advance_account_id: None,
        },
        reason: Some("Start paying suppliers".into()),
    };
    assert!(matches!(
        p.put_settings(db, &staff, COMPANY, &settings).await,
        Err(PayablesError::Unauthorized)
    ));
    p.put_settings(db, &maker, COMPANY, &settings).await?;
    partners(db, &app, &maker, &addr, &token).await?;
    // The clerk has a direct denial of ledger view from the upgrade above.
    // Both accounts can open the lists. Only one can read the aging reports.
    assign(db, services, 3, "finance", true).await?;
    let clerk = app.user.login(db, "staff@example.test", PASSWORD).await?;
    db.release();
    for (path, name, columns) in [
        (
            "/finance/receivables/customers",
            "Juniper Books",
            &["owed", "overdue", "held"][..],
        ),
        (
            "/finance/payables/vendors",
            "Copper Mill",
            &["owed", "overdue"],
        ),
    ] {
        for (reader, balances) in [(&token, true), (&clerk.token, false)] {
            let (status, html) = page::http_get(&addr, path, reader).await?;
            assert_eq!(status, 200, "{path}");
            assert!(html.contains(name), "{path} missing {name}");
            for column in columns {
                for element in ["header", "chip"] {
                    let marker = format!(r#"data-{element}="{column}""#);
                    assert_eq!(html.contains(&marker), balances, "{path} {marker}");
                }
            }
        }
    }
    assign(db, services, 3, "finance", false).await?;
    println!("PASS Customer and supplier balances appear only with access to aging");
    server.abort();
    let vendor = vendors::vendor(db, services, &maker, COMPANY, "SUP-1", "Stationery").await?;
    let input = payments::bill_input(vendor, "SUP-100", account("5000"), amount);
    assert!(matches!(
        p.create_bill(db, &staff, COMPANY, &input).await,
        Err(PayablesError::Unauthorized)
    ));
    let draft = p.create_bill(db, &maker, COMPANY, &input).await?;
    assert!(matches!(
        p.approve_document(db, &staff, COMPANY, draft.id).await,
        Err(PayablesError::Unauthorized)
    ));
    assert!(matches!(
        p.post_document(db, &staff, COMPANY, draft.id).await,
        Err(PayablesError::Unauthorized)
    ));
    println!("PASS Staff cannot post entries, submit or approve journals, change periods or record bills");

    replace_role(db, services, 2, "staff", "finance").await?;
    let reviewer = sign_in(db, services, 1, 2).await?;
    let approved = ledger
        .approve_journal(db, &reviewer, COMPANY, journal.id)
        .await?;
    assert_eq!(approved.status, JournalStatus::Approved);
    assert!(approved.decision.unwrap().entry_id.is_some());
    println!("PASS Finance closed and reopened a period. A second Finance user approved the journal and posted it.");
    let bill = p.approve_document(db, &reviewer, COMPANY, draft.id).await?;
    assert_eq!(bill.status, "posted");
    let input = payments::request(vendor, bill.id, account("1000"), amount, bill.document_date);
    let request = p.submit_payment(db, &maker, COMPANY, &input).await?;
    // A reviewer losing Finance cannot release a payment already waiting,
    // even in the same session. The request remains for a valid decision.
    replace_role(db, services, 2, "finance", "staff").await?;
    assert!(matches!(
        p.submit_payment(db, &reviewer, COMPANY, &input).await,
        Err(PayablesError::Unauthorized)
    ));
    assert!(matches!(
        p.approve_payment(db, &reviewer, COMPANY, request.id).await,
        Err(PayablesError::Unauthorized)
    ));
    replace_role(db, services, 2, "staff", "finance").await?;
    // The reviewer approved the bill, so someone else releases its payment.
    assert!(matches!(
        p.approve_payment(db, &reviewer, COMPANY, request.id).await,
        Err(PayablesError::Ledger(LedgerError::SamePerson))
    ));
    grants.set_direct(db, &admin, 3, VIEW, None).await?;
    replace_role(db, services, 3, "clerk", "finance").await?;
    give_desk(db, 1, 3, COMPANY).await?;
    let payer = sign_in(db, services, 1, 3).await?;
    let payment = p.approve_payment(db, &payer, COMPANY, request.id).await?;
    assert_eq!(payment.amount, amount);
    assert_eq!(payment.posted_by_user_id, payer.user());
    replace_role(db, services, 3, "finance", "clerk").await?;
    println!("PASS Finance set up a supplier. One person records the bill, a second approves it and a third pays it");
    ordinary_accounts(db, &app).await?;
    Ok(())
}
