//! Controlled bookkeeping and late recordings.
use crate::{
    authorize, bookkeeping, controlled_view, join, late_recordings, people, BookkeepingChange,
    ControlledBookkeeping, LateRecording, LateRecordingQuery, LateRecordingReview,
    LateRecordingThresholds, Ledger, Result, MANAGE_CONTROLLED_BOOKKEEPING, REVIEW_LATE_RECORDINGS,
    VIEW,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_tenancy::Scope;

impl Ledger {
    /// The company's controlled bookkeeping (`finance.ledger.view`). A company
    /// with no change is not controlled; a new company's book opens
    /// controlled.
    pub async fn get_controlled_bookkeeping(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<ControlledBookkeeping> {
        let client = db.get().await.map_err(Error::from)?;
        self.get_controlled_bookkeeping_on(&**client, scope, company_id)
            .await
    }

    /// Authorized controlled bookkeeping read on the caller's connection.
    pub async fn get_controlled_bookkeeping_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<ControlledBookkeeping> {
        authorize(client, scope, company_id, VIEW).await?;
        controlled_view(client, scope.tenant(), company_id).await
    }

    /// Turns the company's controlled bookkeeping on or off
    /// (`finance.ledger.controlled-bookkeeping.manage`); turning it off needs
    /// a `reason` (`reason is required to turn this off`). The change is
    /// appended with the actor, any impersonator and the database's time; a
    /// call that changes nothing records nothing. Turning it off overrides a
    /// control, so it is also recorded as an approval exception with its
    /// reason.
    pub async fn set_controlled_bookkeeping(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        controlled: bool,
        reason: Option<&str>,
    ) -> Result<ControlledBookkeeping> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_CONTROLLED_BOOKKEEPING],
                "finance.ledger.set_controlled_bookkeeping",
            )
            .await?;
        let (view, wrote) =
            Self::set_controlled_bookkeeping_on(&mut tx, scope, company_id, controlled, reason)
                .await?;
        if wrote {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(view)
    }

    /// Every change of the company's controlled bookkeeping, oldest first
    /// (`finance.ledger.view`).
    pub async fn list_controlled_bookkeeping_changes(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<BookkeepingChange>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        Ok(bookkeeping::changes(&**client, scope.tenant(), company_id).await?)
    }

    /// The late-recording report's thresholds: listed from 45 days, late
    /// past 60.
    pub fn late_recording_thresholds() -> LateRecordingThresholds {
        LateRecordingThresholds {
            approaching_days: late_recordings::APPROACHING_DAYS,
            late_days: late_recordings::LATE_DAYS,
        }
    }

    /// Posted entries recorded 45 or more days after their date, oldest entry
    /// number first, each with its review (`finance.ledger.view`); year-end
    /// closing entries and their reversals are never listed. An entry the
    /// import path posted, and one whose owner module registered an origin,
    /// are left out. An out-of-range option is `InvalidOption`.
    pub async fn list_late_recordings(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: &LateRecordingQuery,
    ) -> Result<Vec<LateRecording>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        late_recordings::list(&**client, scope.tenant(), company_id, query).await
    }

    /// Records an independent review of a late entry with its `reason`
    /// (`finance.ledger.late-recordings.review`). The entry must be listed
    /// (`NotLateRecorded`), is reviewed once (`AlreadyReviewed`), and never by
    /// whoever posted it or impersonated its poster (`ReviewerNotIndependent`).
    pub async fn record_late_recording_review(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        entry_id: i64,
        reason: &str,
    ) -> Result<LateRecordingReview> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[REVIEW_LATE_RECORDINGS],
                "finance.ledger.record_late_recording_review",
            )
            .await?;
        let review =
            Self::record_late_recording_review_on(&mut tx, scope, company_id, entry_id, reason)
                .await?;
        tx.commit().await?;
        Ok(review)
    }

    pub(crate) async fn record_late_recording_review_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        entry_id: i64,
        reason: &str,
    ) -> Result<LateRecordingReview> {
        join(tx, scope, company_id, REVIEW_LATE_RECORDINGS).await?;
        let reason =
            late_recordings::prepare(tx.sql(), scope, company_id, entry_id, reason).await?;
        let tenant = scope.tenant();
        let (actor, impersonator) = people(scope);
        let review = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let (review, change) = late_recordings::insert_review(
                        sql,
                        tenant,
                        company_id,
                        entry_id,
                        actor,
                        impersonator,
                        &reason,
                    )
                    .await?;
                    Ok((review, vec![change]))
                })
            })
            .await?;
        Ok(review)
    }
}
