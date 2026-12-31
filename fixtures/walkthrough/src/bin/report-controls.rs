//! NT3 running proof: the controls page and the agent operation call the same
//! ledger write against a fresh disposable database. No mocks, unit tests or
//! product seeds.
use bilibi_authz::grants::Grants;
use bilibi_database::Error;
use bilibi_finance_ledger::{
    AccountType, ApprovalExceptionQuery, LateRecordingQuery, Ledger, MinorUnits, Money, NewAccount,
    NewBook, NewEntry, NewLine, PostOptions, MANAGE_CONTROLLED_BOOKKEEPING, REVIEW_EXCEPTIONS,
};
use bilibi_finance_walkthrough_fixture::sign_in;
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveBody, LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use jiff::{Timestamp, ToSpan};
use serde_json::{json, Value};
use std::collections::HashMap;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

async fn mount(
    db: &mut bilibi_database::Db,
    services: &Services,
    scope: &Scope,
    operation: &'static str,
) -> Outcome<Box<dyn LiveState<Scope, Error>>> {
    let pages = services.get::<PageService<Scope, Error>>("finance/reports.control-pages")?;
    let map = HashMap::new();
    let query = HashMap::new();
    Ok(pages
        .0
        .mount(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path: &map,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .unwrap())
}
async fn mount_entry(
    db: &mut bilibi_database::Db,
    services: &Services,
    scope: &Scope,
    entry_id: i64,
) -> Outcome<Box<dyn LiveState<Scope, Error>>> {
    let pages = services.get::<PageService<Scope, Error>>("finance/ledger.pages")?;
    let path = HashMap::from([("id".into(), format!("entry-{entry_id}"))]);
    let query = HashMap::new();
    Ok(pages
        .0
        .mount(PageRequest {
            db,
            operation: "journal",
            scope: Some(scope),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .unwrap())
}
async fn mount_book(
    db: &mut bilibi_database::Db,
    services: &Services,
    scope: &Scope,
    company_id: i64,
) -> Outcome<Box<dyn LiveState<Scope, Error>>> {
    let pages = services.get::<PageService<Scope, Error>>("finance/ledger.pages")?;
    let path = HashMap::from([("id".into(), company_id.to_string())]);
    let query = HashMap::new();
    Ok(pages
        .0
        .mount(PageRequest {
            db,
            operation: "book",
            scope: Some(scope),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .unwrap())
}
fn session_token(scope: &Scope) -> String {
    // sign_in stores this token's digest as the session id.
    format!("walkthrough-{}-{}", scope.tenant(), scope.user())
}
async fn update(
    db: &mut bilibi_database::Db,
    state: &mut dyn LiveState<Scope, Error>,
    scope: &Scope,
    input: LiveInput<'_>,
) -> Outcome<LiveBody> {
    let token = session_token(scope);
    Ok(state
        .update(LiveRequest {
            db,
            scope,
            credential: &token,
            input,
        })
        .await?)
}
async fn event(
    db: &mut bilibi_database::Db,
    state: &mut dyn LiveState<Scope, Error>,
    scope: &Scope,
    value: Value,
) -> Outcome<String> {
    Ok(update(db, state, scope, LiveInput::Event(&value))
        .await?
        .html)
}
async fn refresh(
    db: &mut bilibi_database::Db,
    state: &mut dyn LiveState<Scope, Error>,
    scope: &Scope,
) -> Outcome<String> {
    Ok(update(db, state, scope, LiveInput::Refresh).await?.html)
}
fn contains(html: &str, text: &str) {
    assert!(html.contains(text), "page missing {text:?}");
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
    bilibi_database::migrate(db, &modules).await?;
    let services = bilibi_finance_walkthrough_fixture::services(&pool, &modules)?;
    bilibi_finance_walkthrough_fixture::install_platform(db).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(db).await?;
    if std::env::args().any(|arg| arg == "--empty") {
        println!("NT3: empty reference state installed for browser capture");
        return Ok(());
    }
    let today = Timestamp::now()
        .to_zoned(bilibi_finance_walkthrough_fixture::zone())
        .date();
    let late_date = today.checked_sub(120.days())?;
    let manager = sign_in(db, &services, 1, 1).await?;
    let authority = sign_in(db, &services, 1, 4).await?;
    // A page needs the session's current company, not a user's organisation field.
    // The grant-all fixture administrator is intentionally unaffiliated.
    let mut missing = mount(db, &services, &authority, "approval-exceptions").await?;
    contains(
        &refresh(db, missing.as_mut(), &authority).await?,
        "No current company",
    );
    for capability in [
        bilibi_finance_ledger::REVIEW_LATE_RECORDINGS,
        REVIEW_EXCEPTIONS,
    ] {
        grants
            .set_direct(
                db,
                &authority,
                7,
                capability,
                Some(bilibi_authz::grants::Direct::Allow(
                    bilibi_authz::Reach::All,
                )),
            )
            .await?;
    }
    let affiliations =
        services.get::<bilibi_affiliation::AffiliationService>(bilibi_affiliation::SERVICE)?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let affiliation = affiliations
        .create(
            db,
            &authority,
            &bilibi_affiliation::AffiliationInput {
                person_id: bilibi_affiliation::PersonId::new(2)?,
                organisation_id: bilibi_affiliation::OrganisationId::new(1)?,
                title: Some("Independent ledger reviewer".into()),
                work_email: None,
                work_phone: None,
                dates: bilibi_affiliation::EffectiveDates::new(None, None)?,
            },
        )
        .await?;
    users
        .link_person(db, &authority, 7, affiliation.affiliation.person_id)
        .await?;
    users.set_desk(db, &authority, 1, 7, true).await?;
    // The reviewer works in Company 001 now; its first desk is Company 002.
    db.get()
        .await?
        .execute(
            "UPDATE users SET last_desk_id=1 WHERE tenant_id=1 AND id=7",
            &[],
        )
        .await?;
    let reviewer_scope = sign_in(db, &services, 1, 7).await?;
    let viewer = sign_in(db, &services, 1, 7).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    bilibi_finance_walkthrough_fixture::open_book_alone(
        &ledger,
        db,
        &manager,
        1,
        &NewBook {
            currency_code: "MYR".into(),
            minor_units: 2,
        },
    )
    .await?;
    let mut book = mount_book(db, &services, &manager, 1).await?;
    let page = refresh(db, book.as_mut(), &manager).await?;
    contains(
        &page,
        "No fiscal year is open, so no entry can be posted yet.",
    );
    contains(&page, "/finance/ledger/fiscal-years");
    ledger
        .open_fiscal_year(
            db,
            &manager,
            1,
            &bilibi_finance_ledger::NewFiscalYear {
                start_date: Some(late_date.first_of_month()),
                end_date: None,
            },
        )
        .await?;
    println!("NT3: controls link to the single Fiscal years home");

    event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"open_dialog","dialog":"controlled-off"}),
    )
    .await?;
    let invalid = event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"turn_off","dialog[text]":""}),
    )
    .await?;
    contains(&invalid, "Give a reason of 1 to 500 characters.");
    contains(&invalid, "controlled-off-modal");
    let reason = "界".repeat(400);
    let changed = event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"turn_off","dialog[text]":reason}),
    )
    .await?;
    contains(
        &changed,
        "Bookkeeping is not controlled; the change is listed as an override.",
    );
    assert!(
        !ledger
            .get_controlled_bookkeeping(db, &manager, 1)
            .await?
            .controlled
    );
    assert_eq!(
        ledger
            .list_controlled_bookkeeping_changes(db, &manager, 1)
            .await?
            .last()
            .unwrap()
            .reason
            .as_deref(),
        Some(reason.as_str())
    );
    let exceptions = ledger
        .list_approval_exceptions(db, &manager, 1, &ApprovalExceptionQuery::default())
        .await?;
    assert_eq!(exceptions.len(), 1);
    assert!(exceptions[0].overrides);
    event(db, book.as_mut(), &manager, json!({"type":"turn_on"})).await?;
    assert!(
        ledger
            .get_controlled_bookkeeping(db, &manager, 1)
            .await?
            .controlled
    );
    println!("NT3: controlled off requires reason, Unicode is preserved, override audited, controlled on restored");
    same_operation(db, &services, &ledger, &manager, &viewer, &reason).await?;

    let cash = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount::new("1000", "Cash", AccountType::Asset),
        )
        .await?;
    let capital = ledger
        .create_account(
            db,
            &manager,
            1,
            &NewAccount::new("3000", "Capital", AccountType::Equity),
        )
        .await?;
    let amount = Money::parse("100.00", MinorUnits::new(2).unwrap())?;
    let hand = ledger
        .post_entry(
            db,
            &manager,
            1,
            &NewEntry {
                entry_date: late_date,
                description: "Capital paid in, entered late".into(),
                reference: None,
                lines: vec![
                    NewLine::debit(cash.id, amount),
                    NewLine::credit(capital.id, amount),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let controls = refresh(db, book.as_mut(), &manager).await?;
    contains(&controls, "/finance/ledger/journals?entered_late=pending");
    contains(&controls, "Entries awaiting review (1)");
    let journal_pages = services.get::<PageService<Scope, Error>>("finance/ledger.pages")?;
    let mut queue = journal_pages
        .0
        .mount(PageRequest {
            db,
            operation: "journals",
            scope: Some(&manager),
            path: &HashMap::new(),
            query: &HashMap::from([("entered_late".into(), "pending".into())]),
            body: &[],
            framed: false,
        })
        .await?
        .unwrap();
    let queue = refresh(db, queue.as_mut(), &manager).await?;
    contains(&queue, "Capital paid in, entered late");
    assert!(!queue.contains(" days late · Not reviewed"));
    println!("NT3: Entries awaiting review counts the late entry and opens the Not reviewed queue");
    let copied = ledger
        .post_entry(
            db,
            &manager,
            1,
            &NewEntry {
                entry_date: late_date,
                description: "Copied capital from the old books".into(),
                reference: None,
                lines: vec![
                    NewLine::debit(cash.id, amount),
                    NewLine::credit(capital.id, amount),
                ],
            },
            &PostOptions {
                copied: true,
                ..PostOptions::default()
            },
        )
        .await?;
    contains(
        &refresh(db, book.as_mut(), &manager).await?,
        "Entries awaiting review (1)",
    );
    let mut queue = journal_pages
        .0
        .mount(PageRequest {
            db,
            operation: "journals",
            scope: Some(&manager),
            path: &HashMap::new(),
            query: &HashMap::from([("entered_late".into(), "pending".into())]),
            body: &[],
            framed: false,
        })
        .await?
        .unwrap();
    let queue = refresh(db, queue.as_mut(), &manager).await?;
    contains(&queue, "Capital paid in, entered late");
    assert!(!queue.contains("Copied capital from the old books"));
    let listed = ledger
        .list_late_recordings(db, &manager, 1, &LateRecordingQuery::default())
        .await?;
    assert!(listed.iter().any(|row| row.entry_id == hand.id));
    assert!(listed.iter().all(|row| row.entry_id != copied.id));
    let mut copied_page = mount_entry(db, &services, &manager, copied.id).await?;
    let copied_page = refresh(db, copied_page.as_mut(), &manager).await?;
    contains(&copied_page, "Copied from another system");
    assert!(!copied_page.contains("Late recording"));
    let mut hand_page = mount_entry(db, &services, &manager, hand.id).await?;
    let hand_page = refresh(db, hand_page.as_mut(), &manager).await?;
    contains(&hand_page, "Late recording");
    println!("NT3: a copied entry skips late review and says it was copied");

    // A new book lets the preparer approve. Turn separation on, which needs no
    // reason, before proving that turning it off does.
    event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"open_dialog","dialog":"separation"}),
    )
    .await?;
    event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"change_separation","dialog[text]":""}),
    )
    .await?;
    assert!(ledger.get_duty_separation(db, &manager, 1).await?.required);
    let mut approvals = mount(db, &services, &manager, "approval-exceptions").await?;
    let initial = refresh(db, approvals.as_mut(), &manager).await?;
    contains(&initial, "exceptions-period-period");
    contains(&initial, "Override");
    assert!(!initial.contains("id=\"duty-separation-toggle\""));
    contains(
        &refresh(db, book.as_mut(), &manager).await?,
        "duty-separation-toggle",
    );
    event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"open_dialog","dialog":"separation"}),
    )
    .await?;
    let invalid = event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"change_separation","dialog[text]":""}),
    )
    .await?;
    contains(&invalid, "Give a reason of 1 to 500 characters.");
    event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"change_separation","dialog[text]":"Only one finance preparer this month"}),
    )
    .await?;
    assert!(!ledger.get_duty_separation(db, &manager, 1).await?.required);
    let stale_people = event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"change_people","payment[people]":"3"}),
    )
    .await?;
    contains(
        &stale_people,
        "Nothing was changed. Reload the page and try again.",
    );
    let still_off = ledger.get_duty_separation(db, &manager, 1).await?;
    assert!(!still_off.required && still_off.people == 2);
    event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"open_dialog","dialog":"separation"}),
    )
    .await?;
    event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"change_separation","dialog[text]":""}),
    )
    .await?;
    assert!(ledger.get_duty_separation(db, &manager, 1).await?.required);
    let exception_id = exceptions[0].id.to_string();
    event(
        db,
        approvals.as_mut(),
        &manager,
        json!({"type":"open_dialog","exception":exception_id}),
    )
    .await?;
    let refused = event(
        db,
        approvals.as_mut(),
        &manager,
        json!({"type":"review","dialog[text]":""}),
    )
    .await?;
    contains(
        &refused,
        "An exception is reviewed by someone who neither approved nor prepared what it records.",
    );
    let mut reviewer = mount(db, &services, &reviewer_scope, "approval-exceptions").await?;
    event(
        db,
        reviewer.as_mut(),
        &reviewer_scope,
        json!({"type":"open_dialog","exception":exception_id}),
    )
    .await?;
    let reviewed = event(
        db,
        reviewer.as_mut(),
        &reviewer_scope,
        json!({"type":"review","dialog[text]":""}),
    )
    .await?;
    contains(&reviewed, "Review of exception 1 recorded.");
    assert!(ledger
        .get_approval_exception(db, &manager, 1, exceptions[0].id)
        .await?
        .review
        .is_some());
    let period = HashMap::from([
        ("period".into(), "custom".into()),
        ("from".into(), today.to_string()),
        ("to".into(), today.to_string()),
        ("review".into(), "reviewed".into()),
    ]);
    let filtered = update(db, approvals.as_mut(), &manager, LiveInput::Params(&period)).await?;
    contains(&filtered.html, "exception-review-1");
    let unreadable = HashMap::from([
        ("period".into(), "custom".into()),
        ("from".into(), "2026-10-20".into()),
        ("to".into(), "2026-10-01".into()),
    ]);
    let refused_period = update(
        db,
        approvals.as_mut(),
        &manager,
        LiveInput::Params(&unreadable),
    )
    .await?;
    contains(&refused_period.html, "The exceptions cannot be shown");
    contains(
        &refused_period.html,
        "Choose another period or reload the page.",
    );
    update(db, approvals.as_mut(), &manager, LiveInput::Params(&period)).await?;
    event(
        db,
        approvals.as_mut(),
        &manager,
        json!({"type":"period_select:exceptions-period","period_filter[period]":"custom"}),
    )
    .await?;
    let backwards = event(
        db,
        approvals.as_mut(),
        &manager,
        json!({"type":"period_apply:exceptions-period","range[from]":"2026-10-20","range[to]":"2026-10-01"}),
    )
    .await?;
    contains(&backwards, "Start date must be on or before end date.");
    event(
        db,
        approvals.as_mut(),
        &manager,
        json!({"type":"period_cancel:exceptions-period"}),
    )
    .await?;
    println!("NT3: period/review filtering, separation reason, require again, approver refused, independent optional-note review committed");

    let mut restricted = mount_book(db, &services, &viewer, 1).await?;
    let withheld = refresh(db, restricted.as_mut(), &viewer).await?;
    // As in Bilimbi, a control the viewer may not use is simply absent.
    assert!(
        !withheld.contains("id=\"controlled-bookkeeping-toggle\""),
        "restricted page shows the controlled bookkeeping toggle"
    );
    let forged = event(db, restricted.as_mut(), &viewer, json!({"type":"turn_on"})).await?;
    contains(&forged, "You do not have permission to do that.");
    event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"open_dialog","dialog":"controlled-off"}),
    )
    .await?;
    grants
        .set_direct(
            db,
            &authority,
            1,
            MANAGE_CONTROLLED_BOOKKEEPING,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let revoked = event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"turn_off","dialog[text]":"Stale page"}),
    )
    .await?;
    contains(&revoked, "You do not have permission to do that.");
    assert!(
        ledger
            .get_controlled_bookkeeping(db, &manager, 1)
            .await?
            .controlled
    );
    grants
        .set_direct(db, &authority, 1, MANAGE_CONTROLLED_BOOKKEEPING, None)
        .await?;
    grants
        .set_direct(
            db,
            &authority,
            1,
            REVIEW_EXCEPTIONS,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let forged = event(
        db,
        approvals.as_mut(),
        &manager,
        json!({"type":"review","dialog[text]":"forged"}),
    )
    .await?;
    contains(&forged, "You do not have permission to do that.");
    grants
        .set_direct(db, &authority, 1, REVIEW_EXCEPTIONS, None)
        .await?;
    println!("NT3: withheld controls, forged writes and mid-page grant revocation refuse without losing the live page");

    db.get()
        .await?
        .batch_execute("UPDATE companies SET status='archived' WHERE tenant_id=1 AND id=1")
        .await?;
    event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"open_dialog","dialog":"controlled-off"}),
    )
    .await?;
    let archived = event(
        db,
        book.as_mut(),
        &manager,
        json!({"type":"turn_off","dialog[text]":"Archived"}),
    )
    .await?;
    contains(&archived, "This company is archived and read-only.");
    let raw = db.get().await?;
    raw.batch_execute("UPDATE companies SET status='active' WHERE tenant_id=1 AND id=1")
        .await?;
    for statement in ["DELETE FROM finance_ledger_approval_exception_reviews"] {
        assert!(
            raw.batch_execute(statement).await.is_err(),
            "append-only refusal missing"
        );
    }
    // Check `finance.ledger.approval_exception.review` hides AlreadyReviewed/ReviewerNotIndependent
    // behind NotFound when `finance.ledger.view` is absent, and redacts reviewer IDs on success.
    grants
        .set_direct(
            db,
            &authority,
            1,
            REVIEW_EXCEPTIONS,
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    grants
        .set_direct(
            db,
            &authority,
            1,
            bilibi_finance_ledger::VIEW,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    let no_view_review = bilibi_finance_walkthrough_fixture::commit_write_operation(
        db,
        &services,
        &manager,
        "finance.ledger.approval_exception.review",
        &json!({
            "company_id": 1,
            "exception_id": 1,
            "note": "Should be hidden without view",
        }),
    )
    .await;
    grants
        .set_direct(db, &authority, 1, REVIEW_EXCEPTIONS, None)
        .await?;
    grants
        .set_direct(db, &authority, 1, bilibi_finance_ledger::VIEW, None)
        .await?;
    assert!(
        matches!(
            no_view_review
                .as_ref()
                .err()
                .and_then(|e| e.downcast_ref::<bilibi_agent_api::Error>()),
            Some(bilibi_agent_api::Error::NotFound)
        ),
        "approval_exception.review without ledger.view must refuse NotFound, got {no_view_review:?}"
    );
    let open_exception = ledger
        .list_approval_exceptions(db, &manager, 1, &ApprovalExceptionQuery::default())
        .await?
        .into_iter()
        .find(|row| row.review.is_none())
        .ok_or("expected an unreviewed exception for agent review redaction check")?;
    let reviewed_json = bilibi_finance_walkthrough_fixture::commit_write_operation(
        db,
        &services,
        &reviewer_scope,
        "finance.ledger.approval_exception.review",
        &json!({
            "company_id": 1,
            "exception_id": open_exception.id,
            "note": "Checked by independent reviewer",
        }),
    )
    .await?;
    let rec_obj = &reviewed_json["result"]["record"];
    assert_eq!(rec_obj["id"], open_exception.id);
    assert_eq!(rec_obj["reviewed"], true);
    for hidden in ["reviewed_by_user_id", "reviewed_by_impersonator_id"] {
        assert!(
            rec_obj.get(hidden).is_none(),
            "approval_exception.review leaked {hidden}: {rec_obj}"
        );
    }
    println!("NT3 proof passed: controls link to record homes, archived write refuses, append-only approval reviews refuse direct edits");
    Ok(())
}

/// The browser contract and `finance.ledger.controlled_bookkeeping.set` write
/// the same history. A caller without the capability is refused and changes nothing.
async fn same_operation(
    db: &mut bilibi_database::Db,
    services: &Services,
    ledger: &Ledger,
    manager: &Scope,
    viewer: &Scope,
    page_reason: &str,
) -> Outcome<()> {
    use bilibi_agent_api::{Error as AgentError, Handler, Registry};
    use bilibi_database::MutationBoundary;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    let Handler::SafeWrite(handler) = registry
        .operations
        .get("finance.ledger.controlled_bookkeeping.set")
        .ok_or(Error::NotFound)?
        .definition
        .handler
    else {
        return Err(Error::Invalid.into());
    };
    let before = ledger
        .list_controlled_bookkeeping_changes(db, manager, 1)
        .await?;
    let exceptions_before = ledger
        .list_approval_exceptions(db, manager, 1, &ApprovalExceptionQuery::default())
        .await?;
    let off = json!({"company_id": 1, "controlled": false, "reason": "Agent API parity"});
    let on = json!({"company_id": 1, "controlled": true});
    for action in [
        "finance.walkthrough.controls.refused",
        "finance.walkthrough.controls.preview",
    ] {
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(client, viewer.mutation_context(action))
            .await?;
        let refused = if action.ends_with("preview") {
            handler.preview(tx.sql(), viewer, &off).await
        } else {
            handler.commit(&mut tx, viewer, &off).await
        };
        if !matches!(refused, Err(AgentError::Forbidden)) {
            let detail = match &refused {
                Ok(_) => "the operation wrote".to_string(),
                Err(error) => error.to_string(),
            };
            return Err(
                format!("a caller without the capability was not refused: {detail}").into(),
            );
        }
        tx.rollback().await?;
    }
    let unchanged = ledger
        .list_controlled_bookkeeping_changes(db, manager, 1)
        .await?;
    if unchanged != before
        || !ledger
            .get_controlled_bookkeeping(db, manager, 1)
            .await?
            .controlled
    {
        return Err("a refused caller changed controlled bookkeeping".into());
    }
    let written = commit_control(db, &boundary, handler, manager, &off).await?;
    if written["result"]["record"]["controlled"] != json!(false)
        || written["result"]["record"]
            .get("changed_by_user_id")
            .is_some()
        || written["result"]["record"]
            .get("changed_by_impersonator_id")
            .is_some()
    {
        return Err(format!("agent turn off returned {written}").into());
    }
    let mid = ledger
        .list_controlled_bookkeeping_changes(db, manager, 1)
        .await?;
    let agent_off = mid.last().ok_or("agent turn off wrote no history")?;
    let page_off = before
        .iter()
        .rev()
        .find(|row| !row.controlled && row.reason.as_deref() == Some(page_reason))
        .ok_or("page turn off missing from history")?;
    let expected_user = manager.user();
    let expected_impersonator = manager.impersonator().map(|operator| operator.user());
    if mid.len() != before.len() + 1
        || agent_off.controlled
        || agent_off.reason.as_deref() != Some("Agent API parity")
        || page_off.changed_by_user_id != expected_user
        || page_off.changed_by_impersonator_id != expected_impersonator
        || agent_off.changed_by_user_id != expected_user
        || agent_off.changed_by_impersonator_id != expected_impersonator
        || page_off.reason.as_ref().is_none_or(String::is_empty)
    {
        return Err("page and agent turn-off history differ".into());
    }
    let exceptions = ledger
        .list_approval_exceptions(db, manager, 1, &ApprovalExceptionQuery::default())
        .await?;
    let mut added = exceptions
        .iter()
        .filter(|row| !exceptions_before.iter().any(|before| before.id == row.id));
    let exception = added.next().ok_or("agent turn off wrote no exception")?;
    if exceptions.len() != exceptions_before.len() + 1
        || added.next().is_some()
        || !exception.overrides
        || exception.action != "controlled_bookkeeping_off"
        || exception.reason != "Agent API parity"
        || exception.subject_type != "bookkeeping"
        || exception.subject_id != agent_off.id
    {
        return Err("agent turn off did not record the same override".into());
    }
    let restored = commit_control(db, &boundary, handler, manager, &on).await?;
    if restored["result"]["record"]["controlled"] != json!(true)
        || restored["result"]["record"]
            .get("changed_by_user_id")
            .is_some()
        || restored["result"]["record"]
            .get("changed_by_impersonator_id")
            .is_some()
    {
        return Err(format!("agent turn on returned {restored}").into());
    }
    let end = ledger
        .list_controlled_bookkeeping_changes(db, manager, 1)
        .await?;
    let agent_on = end.last().ok_or("agent turn on wrote no history")?;
    let page_on = before
        .iter()
        .rev()
        .find(|row| row.controlled && row.reason.is_none())
        .ok_or("page turn on missing from history")?;
    if end.len() != before.len() + 2
        || end[..before.len()] != before[..]
        || !agent_on.controlled
        || agent_on.reason.is_some()
        || page_on.changed_by_user_id != expected_user
        || page_on.changed_by_impersonator_id != expected_impersonator
        || agent_on.changed_by_user_id != expected_user
        || agent_on.changed_by_impersonator_id != expected_impersonator
        || !ledger
            .get_controlled_bookkeeping(db, manager, 1)
            .await?
            .controlled
    {
        return Err("page and agent turn-on history differ".into());
    }
    println!("NT3: browser contract and agent operation record the same bookkeeping history; a caller without the capability is refused");
    Ok(())
}

async fn commit_control(
    db: &mut bilibi_database::Db,
    boundary: &bilibi_database::MutationBoundary,
    handler: &dyn bilibi_agent_api::WriteHandler,
    scope: &Scope,
    input: &Value,
) -> Outcome<Value> {
    let client = db.get_mut().await?;
    let mut tx = boundary
        .begin(
            client,
            scope.mutation_context("finance.walkthrough.controls.agent"),
        )
        .await?;
    handler.preview(tx.sql(), scope, input).await?;
    let written = handler
        .commit(&mut tx, scope, input)
        .await?
        .envelope("finance.ledger.controlled_bookkeeping.set");
    tx.commit().await?;
    Ok(written)
}
