use super::*;
use bilibi_authz::grants::{Assignment, Grants};
use bilibi_database::MutationBoundary;
use bilibi_finance_ledger::{
    AccountType, EntryOwner, NewAccount, NewBook, NewFiscalYear, OpeningBalances,
    OpeningStageBatch, VIEW,
};
use bilibi_finance_reports::{Reports, SetupState, SERVICE as REPORTS_SERVICE};
use bilibi_finance_walkthrough_fixture::{give_desk, session_token};
use bilibi_ui::page::{LiveBody, LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use std::collections::HashMap;

type State = Box<dyn LiveState<Scope, Error>>;

async fn open_company_book(
    db: &mut bilibi_database::Db,
    ledger: &Ledger,
    scope: &Scope,
    company: i64,
) -> Outcome<HashMap<&'static str, i64>> {
    bilibi_finance_walkthrough_fixture::open_book_alone(&ledger, db,
            scope,
            company,
            &NewBook {
                currency_code: "MYR".into(),
                minor_units: 2,
            },
        )
        .await?;
    let mut ids = HashMap::new();
    for (code, name, kind, retained) in [
        ("1000", "Cash at bank", AccountType::Asset, false),
        ("1100", "Trade receivables", AccountType::Asset, false),
        ("3000", "Share capital", AccountType::Equity, false),
        ("3100", "Retained earnings", AccountType::Equity, true),
        ("4000", "Sales", AccountType::Income, false),
    ] {
        let mut account = NewAccount::new(code, name, kind);
        account.retained_earnings = retained;
        let created = ledger.create_account(db, scope, company, &account).await?;
        ids.insert(code, created.id);
    }
    ledger
        .open_fiscal_year(
            db,
            scope,
            company,
            &NewFiscalYear {
                start_date: Some(date(2026, 1, 1)),
                end_date: None,
            },
        )
        .await?;
    Ok(ids)
}

async fn scope_in_company(
    db: &bilibi_database::Db,
    app: &bilibi_web::App,
    base: &Scope,
    company: i64,
) -> Outcome<(Scope, String)> {
    let token = session_token(base);
    let client = db.get().await?;
    app.security
        .sessions
        .choose_company(&**client, base, Some(company))
        .await?;
    let scope = app.security.sessions.check(&**client, &token).await?;
    assert_eq!(scope.current_company().map(|c| c.get()), Some(company));
    Ok((scope, token))
}

async fn mount_page(
    db: &mut bilibi_database::Db,
    app: &bilibi_web::App,
    operation: &'static str,
    scope: &Scope,
    path: &HashMap<String, String>,
) -> Outcome<State> {
    let pages = app
        .services
        .get::<PageService<Scope, Error>>("finance/ledger.pages")?;
    Ok(pages
        .0
        .mount(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path,
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or("ledger page failed to mount")?)
}

async fn refresh_page(
    db: &mut bilibi_database::Db,
    state: &mut State,
    scope: &Scope,
    token: &str,
) -> Outcome<LiveBody> {
    Ok(state
        .update(LiveRequest {
            db,
            scope,
            credential: token,
            input: LiveInput::Refresh,
        })
        .await?)
}

async fn act_page(
    db: &mut bilibi_database::Db,
    state: &mut State,
    scope: &Scope,
    token: &str,
    event: serde_json::Value,
) -> Outcome<LiveBody> {
    Ok(state
        .update(LiveRequest {
            db,
            scope,
            credential: token,
            input: LiveInput::Event(&event),
        })
        .await?)
}

pub(super) async fn prove(
    db: &mut bilibi_database::Db,
    app: &bilibi_web::App,
    ledger: &Ledger,
    engine: &Engine,
    origin: &str,
) -> Outcome<()> {
    let manager_base = sign_in(db, &app.services, 1, 1).await?;
    let reviewer_base = sign_in(db, &app.services, 1, 4).await?;
    let accountant_base = sign_in(db, &app.services, 1, 2).await?;
    for company in [2_i64, 3, 4, 5] {
        give_desk(db, 1, 1, company).await?;
        give_desk(db, 1, 4, company).await?;
    }
    give_desk(db, 1, 2, 2).await?;

    // Assign production external_accountant role (submit-only, no approve) to user 2 on Company 2.
    let grants = app.services.get::<Grants>("base/authz.grants")?;
    let boundary = app
        .services
        .get::<MutationBoundary>("base/database.mutations")?;
    let ext_role: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT id FROM roles WHERE tenant_id=1 AND code='external_accountant'",
            &[],
        )
        .await?
        .get(0);
    {
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(
                client,
                reviewer_base.mutation_context("finance.walkthrough.optional-accountant"),
            )
            .await?;
        grants
            .assign_role_with_in(
                &mut tx,
                &reviewer_base,
                2,
                ext_role,
                true,
                &Assignment {
                    company_id: Some(2),
                    ..Assignment::default()
                },
            )
            .await?;
        tx.commit().await?;
    }

    let c2 = open_company_book(db, ledger, &manager_base, 2).await?;
    let _c3 = open_company_book(db, ledger, &manager_base, 3).await?;
    let c4 = open_company_book(db, ledger, &manager_base, 4).await?;
    let c5 = open_company_book(db, ledger, &manager_base, 5).await?;
    let units = ledger.get_book(db, &manager_base, 2).await?.minor_units;
    let money = |text: &str| Money::parse(text, units).expect("valid money");
    let make_entry = |ids: &HashMap<&'static str, i64>, desc: &str, day| NewEntry {
        entry_date: day,
        description: desc.into(),
        reference: Some("OPT".into()),
        lines: vec![
            NewLine::debit(ids["1000"], money("250.00")),
            NewLine::credit(ids["4000"], money("250.00")),
        ],
    };

    let registry = app
        .services
        .get::<bilibi_agent_api::Registry>("base/agent_api.registry")?;
    let plans = app.services.get::<Plans>("base/agent_api.plans")?;
    let reports = app.services.get::<Reports>(REPORTS_SERVICE)?;

    // 1. Submit-only user (external_accountant) cannot bypass review when no rule is published.
    let (accountant_c2, accountant_token) = scope_in_company(db, app, &accountant_base, 2).await?;
    let sub_state = registry
        .read(
            db,
            &accountant_c2,
            "finance.ledger.journal.submission",
            &json!({"company_id": 2}),
        )
        .await?;
    assert_eq!(sub_state["result"]["requires_approval"], false);
    assert_eq!(sub_state["result"]["can_post_directly"], false);
    assert!(matches!(
        ledger
            .submit_journal(
                db,
                &accountant_c2,
                2,
                &make_entry(&c2, "Accountant without rule", date(2026, 2, 1)),
            )
            .await,
        Err(LedgerError::ApprovalNotConfigured)
    ));
    let mut acct_opening_page =
        mount_page(db, app, "opening", &accountant_c2, &HashMap::new()).await?;
    let acct_opening_html = refresh_page(
        db,
        &mut acct_opening_page,
        &accountant_c2,
        &accountant_token,
    )
    .await?;
    assert!(acct_opening_html.html.contains("opening-rule-needed"));
    let mut acct_journals_page =
        mount_page(db, app, "journals", &accountant_c2, &HashMap::new()).await?;
    let _ = refresh_page(
        db,
        &mut acct_journals_page,
        &accountant_c2,
        &accountant_token,
    )
    .await?;
    let acct_modal = act_page(
        db,
        &mut acct_journals_page,
        &accountant_c2,
        &accountant_token,
        json!({"type": "new"}),
    )
    .await?;
    assert!(acct_modal.html.contains("ledger-journal-rule-needed"));
    println!("PASS: submit-only accountant refused when no journal approval rule is published");

    // 2. Broken/dangling policy pointer fails closed instead of falling through to direct post.
    let (manager_c2, manager_token) = scope_in_company(db, app, &manager_base, 2).await?;
    {
        let client = db.get_mut().await?;
        let sql = client.transaction().await?;
        sql.execute(
            "INSERT INTO base_settings(key,tenant_id,scope_type,scope_id,value,is_encrypted)
             VALUES('workflow.approval.policy.finance.ledger.manual_journal',1,'company',2,'99999999',false)",
            &[],
        )
        .await?;
        assert!(matches!(
            engine
                .optional_approval_submission_policy_on(&sql, &manager_c2, CASE, 2)
                .await,
            Err(Error::Invalid)
        ));
        sql.rollback().await?;
    }
    db.get()
        .await?
        .execute(
            "INSERT INTO base_settings(key,tenant_id,scope_type,scope_id,value,is_encrypted)
             VALUES('workflow.approval.policy.finance.ledger.manual_journal',1,'company',2,'99999999',false)",
            &[],
        )
        .await?;
    let broken_submit = ledger
        .submit_journal(
            db,
            &manager_c2,
            2,
            &make_entry(&c2, "Must fail closed", date(2026, 2, 2)),
        )
        .await;
    let mut broken_page = mount_page(db, app, "journals", &manager_c2, &HashMap::new()).await?;
    let _ = refresh_page(db, &mut broken_page, &manager_c2, &manager_token).await?;
    let broken_modal = act_page(
        db,
        &mut broken_page,
        &manager_c2,
        &manager_token,
        json!({"type": "new"}),
    )
    .await?;
    db.get()
        .await?
        .execute(
            "DELETE FROM base_settings WHERE key='workflow.approval.policy.finance.ledger.manual_journal' AND tenant_id=1 AND scope_type='company' AND scope_id=2",
            &[],
        )
        .await?;
    assert!(matches!(
        broken_submit,
        Err(LedgerError::Failed(Error::Invalid))
    ));
    assert!(broken_modal.html.contains("ledger-journal-notice"));
    println!("PASS: dangling policy pointer fails closed in facade and UI");

    // 3. Direct 1-step opening balances (single on Company 2 via LiveState, staged on Company 3 via Plans).
    let mut opening_page = mount_page(db, app, "opening", &manager_c2, &HashMap::new()).await?;
    let opening_first = refresh_page(db, &mut opening_page, &manager_c2, &manager_token).await?;
    assert!(opening_first.html.contains("Post opening balances"));
    assert!(opening_first
        .html
        .contains("After the balances are posted."));
    assert!(!opening_first.html.contains("Submit for approval"));
    let mut typed = json!({
        "type": "opening_change",
        "opening[conversion_date]": "2026-01-01",
        "opening[source_reference]": "OPT-OPENING-C2",
    });
    typed[format!("opening[debit_{}]", c2["1100"])] = json!("1,500.00");
    typed[format!("opening[credit_{}]", c2["3000"])] = json!("1,500.00");
    let _ = act_page(db, &mut opening_page, &manager_c2, &manager_token, typed).await?;
    let opening_review = act_page(
        db,
        &mut opening_page,
        &manager_c2,
        &manager_token,
        json!({"type": "preview_opening"}),
    )
    .await?;
    assert!(opening_review.html.contains("opening-review-modal"));
    assert!(opening_review.html.contains("Post opening balances"));
    let opening_posted = act_page(
        db,
        &mut opening_page,
        &manager_c2,
        &manager_token,
        json!({"type": "submit_opening"}),
    )
    .await?;
    assert!(opening_posted.html.contains("is posted."));
    assert!(opening_posted
        .html
        .contains("/finance/receivables/invoices?opening=1"));
    let progress = ledger
        .opening_progress(db, &manager_c2, 2)
        .await?
        .expect("posted opening");
    assert_eq!(progress.status, JournalStatus::Posted);
    assert!(progress.entry_id.is_some());
    let retried_opening = ledger
        .submit_opening_balances(
            db,
            &manager_c2,
            2,
            &OpeningBalances {
                conversion_date: date(2026, 1, 1),
                currency_code: "MYR".into(),
                source_reference: "OPT-OPENING-C2".into(),
                csv:
                    "source_id,account_code,debit,credit\n1100,1100,1500.00,\n3000,3000,,1500.00\n"
                        .into(),
                replaces_journal_id: None,
            },
        )
        .await?;
    assert_eq!(retried_opening.id, progress.journal_id);
    assert_eq!(retried_opening.status, JournalStatus::Posted);
    let overview = reports.setup_overview(db, &manager_c2, 2).await?;
    assert_eq!(
        overview
            .areas
            .iter()
            .find(|a| a.id == "opening-balances")
            .expect("opening area")
            .state,
        SetupState::SetUp
    );
    // Opening recognition works on directly posted opening journals (026 trigger).
    {
        let client = db.get_mut().await?;
        let mut tx = ledger
            .write(
                client,
                &manager_c2,
                2,
                &[VIEW],
                "finance.walkthrough.optional_opening_recognition",
            )
            .await?;
        ledger
            .recognize_opening_on(
                &mut tx,
                &manager_c2,
                2,
                &EntryOwner {
                    module: "finance/receivables".into(),
                    record: "opening:1".into(),
                },
                c2["1100"],
                money("1500.00"),
            )
            .await?;
        tx.commit().await?;
    }
    // Staged opening balances on Company 3 complete directly with no rule.
    ledger
        .stage_opening_balances(
            db,
            &manager_base,
            3,
            &OpeningStageBatch {
                source_reference: "OPT-STAGED-C3".into(),
                part: 1,
                conversion_date: date(2026, 1, 1),
                currency_code: "MYR".into(),
                csv: "source_id,account_code,debit,credit\nrow1,1000,900.00,\n".into(),
                replaces_journal_id: None,
            },
        )
        .await?;
    ledger
        .stage_opening_balances(
            db,
            &manager_base,
            3,
            &OpeningStageBatch {
                source_reference: "OPT-STAGED-C3".into(),
                part: 2,
                conversion_date: date(2026, 1, 1),
                currency_code: "MYR".into(),
                csv: "source_id,account_code,debit,credit\nrow2,3000,,900.00\n".into(),
                replaces_journal_id: None,
            },
        )
        .await?;
    let mgr_login = app.user.login(db, "manager@example.test", PASSWORD).await?;
    let mgr_live = app.security.guard(db, &mgr_login.token).await?;
    let mgr_browser = Browser {
        app,
        token: &mgr_login.token,
    };
    let staged_ops = vec![PlannedOperation {
        key: "finance.ledger.opening_balances.submit_staged".into(),
        input: json!({"company_id": 3, "source_reference": "OPT-STAGED-C3"}),
    }];
    let staged_preview = plans.preview(db, &mgr_browser, &staged_ops).await?;
    assert_eq!(staged_preview["valid"], true);
    assert_eq!(
        staged_preview["results"][0]["preview"]["result"]["changes"]["requires_approval"],
        false
    );
    let staged_commit = plans
        .commit(db, &mgr_live, &mgr_browser, &staged_ops)
        .await?;
    assert_eq!(
        staged_commit["results"][0]["result"]["result"]["record"]["status"],
        "posted"
    );
    println!("PASS: single and staged opening balances post directly in one action and support subledger recognition");

    // 4. Direct manual journal completion via facade, OAuth agent contract, and LiveState.
    let direct_facade = ledger
        .submit_journal(
            db,
            &manager_c2,
            2,
            &make_entry(&c2, "Direct facade manual journal", date(2026, 2, 10)),
        )
        .await?;
    assert_eq!(direct_facade.status, JournalStatus::Posted);
    let decision = direct_facade.decision.as_ref().expect("posted decision");
    assert_eq!(decision.event, JournalStatus::Posted);
    assert_eq!(decision.actor_user_id, manager_c2.user());
    let direct_entry_id = decision.entry_id.expect("posted entry");
    let link_count: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM finance_ledger_journal_approvals WHERE company_id=2 AND journal_id=$1",
            &[&direct_facade.id],
        )
        .await?
        .get(0);
    assert_eq!(link_count, 0);

    let agent_c2 = agent(db, app, &manager_c2, origin).await?;
    struct AgentAuth(Scope);
    impl PlanAuthority for AgentAuth {
        fn verify<'a>(&'a self, _tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
            let scope = self.0.clone();
            Box::pin(async move {
                Ok(PlanIdentity {
                    scope,
                    credential_binding: "agent:optional-journal-proof".into(),
                })
            })
        }
    }
    let agent_ops = vec![PlannedOperation {
        key: "finance.ledger.journal.submit".into(),
        input: json!({
            "company_id": 2,
            "entry_date": "2026-02-11",
            "description": "Agent direct manual journal",
            "lines": [
                {"account_id": c2["1000"], "debit": "88.00"},
                {"account_id": c2["4000"], "credit": "88.00"}
            ]
        }),
    }];
    let agent_auth = AgentAuth(agent_c2.clone());
    let agent_preview = plans.preview(db, &agent_auth, &agent_ops).await?;
    assert_eq!(agent_preview["valid"], true);
    assert_eq!(
        agent_preview["results"][0]["preview"]["result"]["changes"]["posts"],
        true
    );
    assert_eq!(
        agent_preview["results"][0]["preview"]["result"]["changes"]["requires_approval"],
        false
    );
    let agent_commit = plans.commit(db, &agent_c2, &agent_auth, &agent_ops).await?;
    let agent_record = &agent_commit["results"][0]["result"]["result"]["record"];
    assert_eq!(agent_record["status"], "posted");
    assert_eq!(agent_record["decision"]["actor_user_id"], manager_c2.user());
    let listed = registry
        .read(
            db,
            &manager_c2,
            "finance.ledger.journals.list",
            &json!({"company_id": 2, "search": "Agent direct manual journal"}),
        )
        .await?;
    let rows = listed["result"]["records"].as_array().expect("rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["kind"], "entry");
    assert_eq!(rows[0]["status"], "posted");
    assert!(rows[0]["request"].is_null());
    let entry_read = registry
        .read(
            db,
            &manager_c2,
            "finance.ledger.entry.get",
            &json!({"company_id": 2, "entry_id": direct_entry_id}),
        )
        .await?;
    assert!(entry_read["result"]["request_number"].is_null());

    // LiveState on /finance/ledger/journals and /finance/ledger/journals/{id}.
    let mut journals_page = mount_page(db, app, "journals", &manager_c2, &HashMap::new()).await?;
    let _ = refresh_page(db, &mut journals_page, &manager_c2, &manager_token).await?;
    let new_modal = act_page(
        db,
        &mut journals_page,
        &manager_c2,
        &manager_token,
        json!({"type": "new"}),
    )
    .await?;
    assert!(new_modal.html.contains(">Post journal<"));
    assert!(!new_modal.html.contains(">Submit journal<"));
    let _ = act_page(
        db,
        &mut journals_page,
        &manager_c2,
        &manager_token,
        json!({
            "type": "validate",
            "journal[entry_date]": "2026-02-12",
            "journal[description]": "UI direct manual journal",
            "journal[line0_account]": c2["1000"].to_string(),
            "journal[line0_currency]": "MYR",
            "journal[line0_debit]": "45.00",
            "journal[line1_account]": c2["4000"].to_string(),
            "journal[line1_currency]": "MYR",
            "journal[line1_credit]": "45.00",
        }),
    )
    .await?;
    let ui_posted = act_page(
        db,
        &mut journals_page,
        &manager_c2,
        &manager_token,
        json!({"type": "submit_journal"}),
    )
    .await?;
    assert!(ui_posted.html.contains("Journal posted."));
    let mut detail_page = mount_page(
        db,
        app,
        "journal",
        &manager_c2,
        &HashMap::from([("id".to_owned(), direct_facade.id.to_string())]),
    )
    .await?;
    let detail_html = refresh_page(db, &mut detail_page, &manager_c2, &manager_token).await?;
    assert!(detail_html.html.contains("Posted by"));
    assert!(!detail_html.html.contains("Submitted by"));
    assert!(!detail_html.html.contains("Request #"));
    println!("PASS: manual journals post directly via facade, OAuth agent contract and UI with clean attribution");

    // 5. Rule publication in the same plan fences a journal previewed as direct-post; withdrawing a rule keeps pending controls.
    let fenced_ops = vec![
        PlannedOperation {
            key: "finance.ledger.journal.approval.policy".into(),
            input: json!({
                "company": 2,
                "expected": 0,
                "policy": serde_json::to_string(&Ledger::journal_approval_policy())?,
                "reason": "Require review before journal posts"
            }),
        },
        PlannedOperation {
            key: "finance.ledger.journal.submit".into(),
            input: json!({
                "company_id": 2,
                "entry_date": "2026-02-15",
                "description": "Fenced across rule publication",
                "lines": [
                    {"account_id": c2["1000"], "debit": "60.00"},
                    {"account_id": c2["4000"], "credit": "60.00"}
                ]
            }),
        },
    ];
    let pre_rule_preview = plans.preview(db, &mgr_browser, &fenced_ops).await?;
    assert_eq!(pre_rule_preview["valid"], true);
    let journals_before = ledger
        .list_journals(db, &manager_c2, 2, &Default::default())
        .await?
        .len();
    let stale_result = plans.commit(db, &mgr_live, &mgr_browser, &fenced_ops).await;
    assert!(
        matches!(&stale_result, Err(err) if err.is_conflict()),
        "expected conflict on rule change, got {stale_result:?}"
    );
    assert_eq!(
        ledger
            .list_journals(db, &manager_c2, 2, &Default::default())
            .await?
            .len(),
        journals_before
    );
    bilibi_finance_walkthrough_fixture::initialize_journal_approvals(
        db,
        &app.services,
        &manager_c2,
        2,
    )
    .await?;

    // With a rule active, external_accountant can submit for review, and manager's submissions wait.
    let acct_submitted = ledger
        .submit_journal(
            db,
            &accountant_c2,
            2,
            &make_entry(&c2, "Accountant submitted with rule", date(2026, 2, 16)),
        )
        .await?;
    assert_eq!(acct_submitted.status, JournalStatus::Submitted);
    let pending_approve = ledger
        .submit_journal(
            db,
            &manager_c2,
            2,
            &make_entry(&c2, "Submitted before rule withdrawal", date(2026, 2, 17)),
        )
        .await?;
    let pending_replace = ledger
        .submit_journal(
            db,
            &manager_c2,
            2,
            &make_entry(&c2, "Replaced after rule withdrawal", date(2026, 2, 18)),
        )
        .await?;
    assert_eq!(pending_approve.status, JournalStatus::Submitted);
    assert_eq!(pending_replace.status, JournalStatus::Submitted);

    // Withdraw Company 2's approval rule through Workflow's policy contract.
    let (policy_id, _) = engine.approval_policy(db, &manager_c2, CASE, 2).await?;
    let withdraw_rule = PlannedOperation {
        key: "finance.ledger.journal.approval.policy".into(),
        input: json!({
            "company": 2,
            "expected": policy_id,
            "withdraw": true,
            "reason": "Small company direct journal posting"
        }),
    };
    plans
        .submit(db, &mgr_live, &mgr_browser, &withdraw_rule)
        .await?;

    // New journals now post directly again, while pending_approve keeps its independent rule.
    let post_after_withdraw = ledger
        .submit_journal(
            db,
            &manager_c2,
            2,
            &make_entry(&c2, "Direct after rule withdrawal", date(2026, 2, 19)),
        )
        .await?;
    assert_eq!(post_after_withdraw.status, JournalStatus::Posted);
    assert!(matches!(
        ledger
            .approve_journal(db, &manager_c2, 2, pending_approve.id)
            .await,
        Err(LedgerError::ApprovalRefused(_))
    ));
    // Direct SQL cannot mark an already-submitted journal 'posted'.
    assert!(db
        .get()
        .await?
        .execute(
            "INSERT INTO finance_ledger_journal_events(tenant_id,company_id,journal_id,event,entry_id,actor_user_id,occurred_at)
             VALUES(1,2,$1,'posted',$2,1,now())",
            &[&pending_approve.id, &direct_entry_id],
        )
        .await
        .is_err());
    let approved_pending = ledger
        .approve_journal(db, &reviewer_base, 2, pending_approve.id)
        .await?;
    assert_eq!(approved_pending.status, JournalStatus::Approved);

    // Replacing a pre-withdrawal waiting journal recalls its round and posts the replacement directly.
    let replaced_direct = ledger
        .replace_journal(
            db,
            &manager_c2,
            2,
            pending_replace.id,
            &make_entry(&c2, "Replacement posted directly", date(2026, 2, 18)),
            Some("Updated amount"),
        )
        .await?;
    assert_eq!(replaced_direct.status, JournalStatus::Posted);
    assert_eq!(
        replaced_direct.replaces_journal_id,
        Some(pending_replace.id)
    );
    assert_eq!(
        ledger
            .get_journal(db, &manager_c2, 2, pending_replace.id)
            .await?
            .status,
        JournalStatus::Withdrawn
    );
    println!("PASS: rule change fences preview; withdrawn rule lets new and replacement journals post directly while pending rounds keep their controls");

    // 6. Upgrade migration helper preserves prior independent approval without touching direct-only or withdrawn companies.
    let c4_direct = ledger
        .submit_journal(
            db,
            &manager_base,
            4,
            &make_entry(&c4, "Company 4 direct only", date(2026, 2, 20)),
        )
        .await?;
    assert_eq!(c4_direct.status, JournalStatus::Posted);
    let upgrade_sql = "SELECT base_workflow_install_approval_policy(
        tenant_id, company_id, 'finance.ledger.manual_journal', 'finance.ledger.journals.approve',
        'Preserve independent journal approval on upgrade', false
    ) FROM (
        SELECT DISTINCT j.tenant_id, j.company_id
        FROM finance_ledger_journals j
        JOIN finance_ledger_journal_events e
          ON e.tenant_id = j.tenant_id AND e.company_id = j.company_id AND e.journal_id = j.id
        WHERE e.event = 'approved'
          AND e.actor_user_id <> j.submitted_by_user_id
          AND (j.submitted_by_impersonator_id IS NULL OR e.actor_user_id <> j.submitted_by_impersonator_id)
          AND (e.actor_impersonator_id IS NULL OR (
               e.actor_impersonator_id <> j.submitted_by_user_id
               AND (j.submitted_by_impersonator_id IS NULL OR e.actor_impersonator_id <> j.submitted_by_impersonator_id)
          ))
        UNION
        SELECT DISTINCT tenant_id, company_id
        FROM finance_ledger_journal_approvals
    ) AS prior";
    db.get().await?.execute(upgrade_sql, &[]).await?;
    let c4_state = registry
        .read(
            db,
            &manager_base,
            "finance.ledger.journal.submission",
            &json!({"company_id": 4}),
        )
        .await?;
    assert_eq!(c4_state["result"]["requires_approval"], false);
    let c2_state = registry
        .read(
            db,
            &manager_base,
            "finance.ledger.journal.submission",
            &json!({"company_id": 2}),
        )
        .await?;
    assert_eq!(c2_state["result"]["requires_approval"], false);

    // Install upgrade policy on Company 5 twice (idempotent, publisher IS NULL, independent approval enforced).
    for _ in 0..2 {
        db.get()
            .await?
            .query_one(
                "SELECT base_workflow_install_approval_policy(
                    1, 5, 'finance.ledger.manual_journal', 'finance.ledger.journals.approve',
                    'Preserve independent journal approval on upgrade', false
                )",
                &[],
            )
            .await?;
    }
    let c5_row = db
        .get()
        .await?
        .query_one(
            "SELECT count(*), bool_and(publisher IS NULL)
             FROM base_workflow_approval_policies
             WHERE tenant_id=1 AND company_id=5 AND case_key=$1",
            &[&CASE],
        )
        .await?;
    assert_eq!(c5_row.get::<_, i64>(0), 1);
    assert!(c5_row.get::<_, bool>(1));
    let c5_submitted = ledger
        .submit_journal(
            db,
            &manager_base,
            5,
            &make_entry(&c5, "Company 5 upgraded rule", date(2026, 2, 21)),
        )
        .await?;
    assert_eq!(c5_submitted.status, JournalStatus::Submitted);
    assert!(matches!(
        ledger
            .approve_journal(db, &manager_base, 5, c5_submitted.id)
            .await,
        Err(LedgerError::ApprovalRefused(_))
    ));
    let c5_approved = ledger
        .approve_journal(db, &reviewer_base, 5, c5_submitted.id)
        .await?;
    assert_eq!(c5_approved.status, JournalStatus::Approved);
    println!("PASS: upgrade policy helper preserves independent approval idempotently without disturbing direct-only or withdrawn companies");

    // Restore manager_base session back to Company 1 for the rest of approval-journals.
    let _ = scope_in_company(db, app, &manager_base, COMPANY).await?;
    Ok(())
}
