//! Exercise reconciled roles on one company, then restore the fixture roles.
use super::{sign_in, Db, Outcome, Services, COMPANY};
use crate::commit_write_operation;
use bilibi_authz::grants::{Direct, Grants};
use bilibi_finance_ledger::{
    Ledger, LedgerError, NewBook, NewEntry, PostOptions, APPROVE_JOURNALS, MANAGE_DUTY_SEPARATION,
    POST_ENTRIES, SUBMIT_JOURNALS,
};
use serde_json::{json, Value};

const DUTY: &str = "finance.ledger.duty_separation.set";
const RULE: &str = "finance.ledger.journal.approval.policy";
const CASE: &str = "finance.ledger.manual_journal";

pub(super) async fn replace_role(
    db: &mut Db,
    services: &Services,
    user: i64,
    old: &str,
    new: &str,
) -> Outcome<()> {
    assign(db, services, user, new, true).await?;
    assign(db, services, user, old, false).await
}

async fn assign(
    db: &mut Db,
    services: &Services,
    user: i64,
    code: &str,
    assigned: bool,
) -> Outcome<()> {
    let grants = services.get::<Grants>("base/authz.grants")?;
    let authority = sign_in(db, services, 1, 4).await?;
    let role: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT id FROM roles WHERE tenant_id=1 AND code=$1",
            &[&code],
        )
        .await?
        .get(0);
    grants
        .assign_role(db, &authority, user, role, assigned)
        .await?;
    Ok(())
}

async fn refused(
    db: &mut Db,
    services: &Services,
    scope: &bilibi_tenancy::Scope,
    key: &'static str,
    input: &Value,
) {
    let error = commit_write_operation(db, services, scope, key, input)
        .await
        .expect_err(key);
    assert!(
        matches!(
            error.downcast_ref::<bilibi_agent_api::Error>(),
            Some(
                bilibi_agent_api::Error::Forbidden
                    | bilibi_agent_api::Error::Backend(bilibi_database::Error::Forbidden)
            )
        ),
        "{key}: {error:?}"
    );
}

pub async fn run(db: &mut Db, services: &Services) -> Outcome<()> {
    replace_role(db, services, 1, "manager", "finance").await?;
    replace_role(db, services, 2, "viewer", "tenant_admin").await?;
    replace_role(db, services, 3, "clerk", "tenant_owner").await?;
    let owner = sign_in(db, services, 1, 3).await?;
    let finance = sign_in(db, services, 1, 1).await?;
    let admin = sign_in(db, services, 1, 2).await?;
    let authority = sign_in(db, services, 1, 4).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let workflow = services.get::<bilibi_workflow::Engine>(bilibi_workflow::SERVICE)?;
    // Tenant Admin sets the approval controls without reading the ledger.
    assert!(matches!(
        ledger.get_book(db, &admin, COMPANY).await,
        Err(LedgerError::Unauthorized)
    ));
    assert!(matches!(
        ledger.get_duty_separation(db, &admin, COMPANY).await,
        Err(LedgerError::Unauthorized)
    ));
    assert!(matches!(
        ledger
            .list_entries(db, &admin, COMPANY, &Default::default())
            .await,
        Err(LedgerError::Unauthorized)
    ));
    assert!(bilibi_authz::holds(&**db.get().await?, &admin, "workflow.approvals.view").await?);
    for key in [POST_ENTRIES, SUBMIT_JOURNALS, APPROVE_JOURNALS] {
        assert!(
            bilibi_authz::holds(&**db.get().await?, &finance, key).await?,
            "{key}"
        );
    }
    let entry = NewEntry {
        entry_date: crate::FISCAL_YEAR_START,
        description: "Role check".into(),
        reference: None,
        lines: vec![],
    };
    let book = NewBook {
        currency_code: crate::CURRENCY.into(),
        minor_units: crate::MINOR_UNITS,
    };
    assert!(matches!(
        ledger.open_book(db, &admin, COMPANY, &book).await,
        Err(LedgerError::Unauthorized)
    ));
    assert!(matches!(
        ledger
            .post_entry(db, &admin, COMPANY, &entry, &PostOptions::default())
            .await,
        Err(LedgerError::Unauthorized)
    ));
    assert!(matches!(
        ledger.submit_journal(db, &admin, COMPANY, &entry).await,
        Err(LedgerError::Unauthorized)
    ));
    assert!(matches!(
        ledger.approve_journal(db, &admin, COMPANY, 1).await,
        Err(LedgerError::Unauthorized)
    ));
    assert!(matches!(
        ledger
            .set_controlled_bookkeeping(db, &admin, COMPANY, false, Some("Role check"))
            .await,
        Err(LedgerError::Unauthorized)
    ));

    let (version, policy) = workflow.approval_policy(db, &admin, CASE, COMPANY).await?;
    let withdraw = json!({"company":COMPANY,"expected":version,"withdraw":true,"reason":"Change journal approvals"});
    let mut publish = json!({"company":COMPANY,"expected":version,"policy":serde_json::to_string(&policy)?,"reason":"Require journal approval"});
    let off = json!({"company_id":COMPANY,"required":false,"reason":"Single preparer"});
    assert!(
        ledger
            .set_duty_separation(db, &admin, COMPANY, true, None)
            .await?
            .required
    );
    let history = ledger
        .list_duty_separation_changes(db, &finance, COMPANY)
        .await?;
    for actor in [&finance, &admin, &owner] {
        if actor.user() != finance.user() {
            assert!(bilibi_authz::holds(&**db.get().await?, actor, MANAGE_DUTY_SEPARATION).await?);
            grants
                .set_direct(
                    db,
                    &authority,
                    actor.user(),
                    MANAGE_DUTY_SEPARATION,
                    Some(Direct::Deny),
                )
                .await?;
        }
        assert!(matches!(
            ledger
                .set_duty_separation(db, actor, COMPANY, false, Some("Single preparer"))
                .await,
            Err(LedgerError::Unauthorized)
        ));
        refused(db, services, actor, DUTY, &off).await;
        refused(db, services, actor, RULE, &withdraw).await;
        refused(db, services, actor, RULE, &publish).await;
        assert_eq!(
            history,
            ledger
                .list_duty_separation_changes(db, &finance, COMPANY)
                .await?
        );
        assert_eq!(
            version,
            workflow
                .approval_policy(db, &authority, CASE, COMPANY)
                .await?
                .0
        );
        if actor.user() != finance.user() {
            grants
                .set_direct(db, &authority, actor.user(), MANAGE_DUTY_SEPARATION, None)
                .await?;
        }
    }
    // Setting it hands back who changed it, when and why only to a ledger
    // reader, whether the call changes the setting or finds it already set.
    commit_write_operation(db, services, &admin, DUTY, &off).await?;
    let on = json!({"company_id":COMPANY,"required":true});
    let answer = commit_write_operation(db, services, &admin, DUTY, &on).await?;
    assert!(!answer.to_string().contains("Single preparer"), "{answer}");
    for wanted in [false, false, true, true, false] {
        let view = ledger
            .set_duty_separation(db, &admin, COMPANY, wanted, Some("Single preparer"))
            .await?;
        assert_eq!(view.required, wanted);
        assert!(view.change.is_none(), "{view:?}");
    }
    // With a Finance role that reads the ledger, the same person sees it.
    assign(db, services, 2, "viewer", true).await?;
    let reader = sign_in(db, services, 1, 2).await?;
    ledger.get_book(db, &reader, COMPANY).await?;
    let view = ledger
        .set_duty_separation(db, &reader, COMPANY, false, Some("Single preparer"))
        .await?;
    assert_eq!(view.change.unwrap().changed_by_user_id, admin.user());
    assign(db, services, 2, "viewer", false).await?;
    let changed = ledger.get_duty_separation(db, &finance, COMPANY).await?;
    assert!(!changed.required);
    assert_eq!(changed.change.unwrap().changed_by_user_id, admin.user());
    commit_write_operation(db, services, &admin, RULE, &withdraw).await?;
    assert!(matches!(
        workflow.approval_policy(db, &admin, CASE, COMPANY).await,
        Err(bilibi_database::Error::NotFound)
    ));
    publish["expected"] = json!(0);
    commit_write_operation(db, services, &admin, RULE, &publish).await?;
    assert_ne!(
        version,
        workflow.approval_policy(db, &admin, CASE, COMPANY).await?.0
    );
    replace_role(db, services, 1, "finance", "manager").await?;
    replace_role(db, services, 2, "tenant_admin", "viewer").await?;
    replace_role(db, services, 3, "tenant_owner", "clerk").await?;
    println!("PASS Finance operations, Tenant Admin controls, direct deny and journal rules");
    Ok(())
}
