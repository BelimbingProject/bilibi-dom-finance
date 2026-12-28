use super::*;
use bilibi_authz::{
    grants::{Direct, Grants},
    Reach,
};
use bilibi_workflow::ApprovalCover;

/// The clerk, chosen to cover the reviewer's journal approvals.
const COVER: i64 = 3;

/// Whether the reviewer may name the clerk as cover for Company 001 now. The
/// arrangement is rolled back.
async fn accepted(
    db: &mut bilibi_database::Db,
    ledger: &Ledger,
    engine: &Engine,
    reviewer: &Scope,
) -> Outcome<bool> {
    let client = db.get_mut().await?;
    let mut tx = ledger
        .write(
            client,
            reviewer,
            COMPANY,
            &[APPROVE_JOURNALS],
            "finance.walkthrough.journal_cover",
        )
        .await?;
    let now = jiff::Timestamp::now();
    let answer = engine
        .delegate_approvals_in(
            &mut tx,
            reviewer,
            ApprovalCover {
                case: CASE,
                company: COMPANY,
                delegate: COVER,
                starts: &now.to_string(),
                ends: &(now + jiff::SignedDuration::from_hours(24)).to_string(),
                reason: "Annual leave",
            },
        )
        .await;
    tx.rollback().await?;
    match answer {
        Ok(_) => Ok(true),
        Err(Error::Forbidden) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// An approver is someone who works in the journal's company: by a desk there
/// or by All desks, whichever company their contact belongs to.
pub(super) async fn prove(
    db: &mut bilibi_database::Db,
    app: &bilibi_web::App,
    ledger: &Ledger,
    engine: &Engine,
    reviewer: &Scope,
) -> Outcome<()> {
    let grants = app.services.get::<Grants>("base/authz.grants")?;
    for key in [APPROVE_JOURNALS, bilibi_company::TENANT_WIDE] {
        grants
            .set_direct(db, reviewer, COVER, key, Some(Direct::Allow(Reach::All)))
            .await?;
    }
    for (desk, all, expected) in [
        (false, false, false),
        (true, false, true),
        (false, true, true),
    ] {
        let c = db.get().await?;
        c.execute(
            "DELETE FROM user_desks WHERE tenant_id=1 AND user_id=$1 AND company_id=$2",
            &[&COVER, &COMPANY],
        )
        .await?;
        c.execute(
            "UPDATE users SET all_desks=$2 WHERE tenant_id=1 AND id=$1",
            &[&COVER, &all],
        )
        .await?;
        if desk {
            bilibi_finance_walkthrough_fixture::give_desk(db, 1, COVER, COMPANY).await?;
        }
        assert_eq!(
            accepted(db, ledger, engine, reviewer).await?,
            expected,
            "desk={desk} all_desks={all}"
        );
    }
    db.get()
        .await?
        .execute(
            "UPDATE users SET all_desks=false WHERE tenant_id=1 AND id=$1",
            &[&COVER],
        )
        .await?;
    bilibi_finance_walkthrough_fixture::give_desk(db, 1, COVER, COMPANY).await?;
    for key in [APPROVE_JOURNALS, bilibi_company::TENANT_WIDE] {
        grants.set_direct(db, reviewer, COVER, key, None).await?;
    }
    println!("PASS: a journal approver needs a desk in the company, or All desks");
    Ok(())
}
