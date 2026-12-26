//! Staged opening balances: a trial balance too long for one call (a company
//! that splits its balances by account and analytical dimension can need
//! thousands of rows) is kept as immutable source batches of up to 500 rows,
//! checked as a whole and submitted once through the same opening journal as a
//! small import: posted directly when no Manual journals rule is published, or
//! left for approval when one is. A batch is never edited: an identical retry
//! is a no-op, and a discard is its own record that retires the source
//! reference, so the audit trail keeps what was staged.
//!
//! Whoever submits must have staged every batch, so when a rule is published
//! the person who approves stays independent of everyone who prepared the source.
use crate::{
    books, opening, opening_csv, Journal, Ledger, LedgerError, OpeningBalances, Result,
    SUBMIT_JOURNALS, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Db, MutationTransaction};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};

/// Batches one source reference may hold.
pub(crate) const MAX_PARTS: i32 = 20;
/// Data rows in one batch.
pub(crate) const MAX_BATCH_ROWS: usize = 500;
/// Data rows in a staged source.
pub(crate) const MAX_ROWS: usize = MAX_PARTS as usize * MAX_BATCH_ROWS;
/// Bytes in one batch.
pub(crate) const MAX_BATCH_BYTES: usize = opening_csv::MAX_BYTES;
/// Bytes in a staged source.
pub(crate) const MAX_BYTES: usize = MAX_PARTS as usize * MAX_BATCH_BYTES;

/// One batch of source rows to retain.
#[derive(Clone, Debug)]
pub struct OpeningStageBatch {
    /// Permanent identifier of the whole source, shared by its batches.
    pub source_reference: String,
    /// 1 to 20. Batches combine in this order; none may be missing.
    pub part: i32,
    pub conversion_date: Date,
    pub currency_code: String,
    /// The waiting opening journal the finished source corrects.
    pub replaces_journal_id: Option<i64>,
    /// The same header in every batch, then at most 500 rows.
    pub csv: String,
}

/// Where a staged source stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OpeningStageState {
    /// Batches are being added; nothing is submitted.
    Staging,
    /// Submitted as the opening journal of its source reference.
    Submitted,
    /// Retired; its batches stay as evidence and its reference is not reused.
    Discarded,
}

/// One source reference's batches: what is staged, not what would post.
#[derive(Clone, Debug, serde::Serialize)]
pub struct OpeningStage {
    pub source_reference: String,
    #[serde(serialize_with = "crate::as_text")]
    pub conversion_date: Date,
    pub currency_code: String,
    pub replaces_journal_id: Option<i64>,
    pub parts: Vec<i32>,
    pub rows: i64,
    /// Batches 1 to the last are all staged, with none missing.
    pub complete: bool,
    pub state: OpeningStageState,
    pub journal_id: Option<i64>,
    pub discard_reason: Option<String>,
}

fn refused(field: &'static str, message: impl Into<String>) -> LedgerError {
    opening::refused(field, message)
}

fn check_reference(reference: &str) -> Result<&str> {
    let reference = reference.trim();
    if reference.is_empty() || reference.chars().count() > 100 || reference.contains('\0') {
        return Err(refused(
            "source_reference",
            "must contain 1 to 100 characters without null characters",
        ));
    }
    Ok(reference)
}

/// Every source reference with batches, newest first.
pub(crate) async fn list(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
) -> Result<Vec<OpeningStage>> {
    let tenant = scope.tenant();
    let rows = client
        .query(
            "SELECT source_reference,part,conversion_date::text,currency_code,replaces_journal_id,row_count FROM finance_ledger_opening_stages WHERE tenant_id=$1 AND company_id=$2 ORDER BY id",
            &[&tenant, &company],
        )
        .await?;
    let discards = client
        .query(
            "SELECT source_reference,reason FROM finance_ledger_opening_stage_discards WHERE tenant_id=$1 AND company_id=$2",
            &[&tenant, &company],
        )
        .await?;
    let submitted = client
        .query(
            "SELECT source_reference,journal_id FROM finance_ledger_opening_balances WHERE tenant_id=$1 AND company_id=$2",
            &[&tenant, &company],
        )
        .await?;
    let mut stages: Vec<OpeningStage> = Vec::new();
    for row in &rows {
        let reference: String = row.get(0);
        let part: i32 = row.get(1);
        let count: i32 = row.get(5);
        if let Some(stage) = stages.iter_mut().find(|s| s.source_reference == reference) {
            stage.parts.push(part);
            stage.rows += i64::from(count);
            continue;
        }
        let state_of = |reference: &str| {
            if let Some(d) = discards.iter().find(|d| d.get::<_, String>(0) == reference) {
                (
                    OpeningStageState::Discarded,
                    None,
                    d.get::<_, Option<String>>(1),
                )
            } else if let Some(s) = submitted
                .iter()
                .find(|s| s.get::<_, String>(0) == reference)
            {
                (OpeningStageState::Submitted, Some(s.get::<_, i64>(1)), None)
            } else {
                (OpeningStageState::Staging, None, None)
            }
        };
        let (state, journal_id, discard_reason) = state_of(&reference);
        let date: String = row.get(2);
        stages.push(OpeningStage {
            conversion_date: date.parse().map_err(|_| bilibi_database::Error::Internal)?,
            currency_code: row.get(3),
            replaces_journal_id: row.get(4),
            parts: vec![part],
            rows: i64::from(count),
            complete: false,
            state,
            journal_id,
            discard_reason,
            source_reference: reference,
        });
    }
    for stage in &mut stages {
        stage.parts.sort_unstable();
        stage.complete = stage
            .parts
            .iter()
            .enumerate()
            .all(|(index, part)| *part == index as i32 + 1);
    }
    stages.reverse();
    Ok(stages)
}

async fn one(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    reference: &str,
) -> Result<Option<OpeningStage>> {
    Ok(list(client, scope, company)
        .await?
        .into_iter()
        .find(|stage| stage.source_reference == reference))
}

/// The checks of staging one batch, with nothing written.
pub(crate) struct StagePlan {
    pub review: Value,
    pub already_staged: bool,
}

pub(crate) async fn prepare_stage(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    batch: &OpeningStageBatch,
) -> Result<StagePlan> {
    let tenant = scope.tenant();
    let reference = check_reference(&batch.source_reference)?;
    if !(1..=MAX_PARTS).contains(&batch.part) {
        return Err(refused(
            "part",
            format!("must be 1 to {MAX_PARTS}; a source holds at most {MAX_ROWS} rows"),
        ));
    }
    if batch.csv.contains('\0') {
        return Err(refused("csv", "must not contain null characters"));
    }
    let rows = opening_csv::parse(batch.csv.as_bytes(), ",")
        .map_err(|error| opening::csv_refusal(error, MAX_BATCH_BYTES))?;
    if rows
        .first()
        .and_then(|header| opening::header_dimensions(header))
        .is_none()
    {
        return Err(refused("csv", opening::HEADER_RULE));
    }
    if !(2..=MAX_BATCH_ROWS + 1).contains(&rows.len()) {
        return Err(refused(
            "csv",
            format!("must contain 1 to {MAX_BATCH_ROWS} rows in each batch; stage more batches for more rows"),
        ));
    }
    let book = books::find(client, tenant, company)
        .await?
        .ok_or(LedgerError::BookNotOpen)?;
    if batch.currency_code != book.currency_code {
        return Err(refused(
            "currency_code",
            "must match the book's currency; conversion does not exchange currencies",
        ));
    }
    let known = one(client, scope, company, reference).await?;
    if let Some(stage) = &known {
        match stage.state {
            OpeningStageState::Discarded => {
                return Err(refused(
                    "source_reference",
                    "was discarded; stage the source again under a new source reference",
                ))
            }
            OpeningStageState::Submitted => {
                return Err(refused(
                    "source_reference",
                    "is already submitted; use a new source reference for another source",
                ))
            }
            OpeningStageState::Staging => {}
        }
        if stage.conversion_date != batch.conversion_date
            || stage.currency_code != batch.currency_code
            || stage.replaces_journal_id != batch.replaces_journal_id
        {
            return Err(refused(
                "source_reference",
                "already holds batches for a different conversion date, currency or correction; use a new source reference",
            ));
        }
    } else if client
        .query_opt(
            "SELECT 1 FROM finance_ledger_opening_balances WHERE tenant_id=$1 AND company_id=$2 AND source_reference=$3",
            &[&tenant, &company, &reference],
        )
        .await?
        .is_some()
    {
        return Err(refused(
            "source_reference",
            "is already submitted; use a new source reference for another source",
        ));
    }
    let mut already_staged = false;
    for existing in client
        .query(
            "SELECT part,source_csv FROM finance_ledger_opening_stages WHERE tenant_id=$1 AND company_id=$2 AND source_reference=$3 ORDER BY part",
            &[&tenant, &company, &reference],
        )
        .await?
    {
        let csv: String = existing.get(1);
        if existing.get::<_, i32>(0) == batch.part {
            if csv != batch.csv {
                return Err(refused(
                    "part",
                    "is already staged with different rows; batches are never changed, so discard this source and stage it again under a new source reference",
                ));
            }
            already_staged = true;
        } else if opening_csv::parse(csv.as_bytes(), ",")
            .ok()
            .and_then(|other| other.into_iter().next())
            != rows.first().cloned()
        {
            return Err(refused(
                "csv",
                "needs the same header as the batches already staged for this source reference",
            ));
        }
    }
    // Each row is checked as it arrives, so a typo shows in its own batch;
    // balance, duplicate source ids across batches and the dimension
    // requirements are checked on the whole source when it is submitted.
    let mut seen = std::collections::BTreeSet::new();
    let mapped = opening::map_rows(
        client,
        tenant,
        company,
        &book,
        &rows,
        1,
        &mut seen,
        &opening::Shape::single(),
        false,
    )
    .await?;
    let mut parts: Vec<i32> = known.map(|s| s.parts).unwrap_or_default();
    if !parts.contains(&batch.part) {
        parts.push(batch.part);
        parts.sort_unstable();
    }
    Ok(StagePlan {
        review: json!({"state":"previewed","source_reference":reference,"part":batch.part,
            "parts_staged":parts,"rows":mapped.len(),"already_staged":already_staged,
            "posts":false,"settleable":false}),
        already_staged,
    })
}

/// The source's batches combined in order, as one submission and the data rows
/// before each batch. Refuses a source that is not ready as a whole.
pub(crate) async fn resolve(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    reference: &str,
) -> Result<(OpeningBalances, opening::Shape)> {
    let reference = check_reference(reference)?;
    let tenant = scope.tenant();
    let stage = one(client, scope, company, reference)
        .await?
        .ok_or_else(|| refused("source_reference", "has no staged batches"))?;
    match stage.state {
        OpeningStageState::Discarded => {
            return Err(refused(
                "source_reference",
                "was discarded; stage the source again under a new source reference",
            ))
        }
        OpeningStageState::Submitted | OpeningStageState::Staging => {}
    }
    if !stage.complete {
        return Err(refused(
            "source_reference",
            format!(
                "is missing batches: staged batches are {}; stage every batch from 1 to the last before submitting",
                stage
                    .parts
                    .iter()
                    .map(i32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    let actor = (scope.user(), scope.impersonator().map(|o| o.user()));
    let batches = client
        .query(
            "SELECT source_csv,recorded_by_user_id,recorded_by_impersonator_id FROM finance_ledger_opening_stages WHERE tenant_id=$1 AND company_id=$2 AND source_reference=$3 ORDER BY part",
            &[&tenant, &company, &reference],
        )
        .await?;
    let mut combined: Vec<Vec<String>> = Vec::new();
    let mut starts = Vec::new();
    for (index, row) in batches.iter().enumerate() {
        if (row.get::<_, i64>(1), row.get::<_, Option<i64>>(2)) != actor {
            return Err(refused(
                "source_reference",
                "has batches staged by someone else; the person who submits stages every batch",
            ));
        }
        let csv: String = row.get(0);
        let mut rows = opening_csv::parse(csv.as_bytes(), ",")
            .map_err(|_| refused("csv", "a retained batch cannot be read"))?;
        if index == 0 {
            combined.push(rows.remove(0));
        } else {
            rows.remove(0);
        }
        starts.push(combined.len() - 1);
        combined.extend(rows);
    }
    let source = OpeningBalances {
        conversion_date: stage.conversion_date,
        currency_code: stage.currency_code,
        source_reference: reference.to_owned(),
        csv: opening_csv::encode(&combined),
        replaces_journal_id: stage.replaces_journal_id,
    };
    Ok((source, opening::Shape::staged(starts)))
}

/// The whole staged source as one review: what would be submitted.
pub(crate) async fn prepare_submit(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    reference: &str,
) -> Result<opening::Prepared> {
    let (source, shape) = resolve(client, scope, company, reference).await?;
    opening::prepare_shaped(client, scope, company, &source, &shape).await
}

fn check_reason(reason: Option<&str>) -> Result<Option<String>> {
    let reason = reason
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_owned);
    if reason
        .as_ref()
        .is_some_and(|r| r.chars().count() > 500 || r.contains('\0'))
    {
        return Err(refused(
            "reason",
            "must contain 1 to 500 characters without null characters",
        ));
    }
    Ok(reason)
}

/// The checks of discarding a staged source.
pub(crate) async fn prepare_discard(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    reference: &str,
    reason: Option<&str>,
) -> Result<Value> {
    let reference = check_reference(reference)?;
    let reason = check_reason(reason)?;
    let stage = one(client, scope, company, reference)
        .await?
        .ok_or_else(|| refused("source_reference", "has no staged batches"))?;
    match stage.state {
        OpeningStageState::Discarded => Err(refused("source_reference", "was already discarded")),
        OpeningStageState::Submitted => Err(refused(
            "source_reference",
            "is already submitted as an opening journal; withdraw or reject that journal instead",
        )),
        OpeningStageState::Staging => Ok(json!({"source_reference":reference,
            "reason":reason,"parts":stage.parts,"rows":stage.rows,"posts":false})),
    }
}

impl Ledger {
    /// Staged sources of the current company, newest first (`finance.ledger.view`).
    pub async fn opening_stages(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
    ) -> Result<Vec<OpeningStage>> {
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        self.opening_stages_on(&**client, scope, company).await
    }

    /// Authorized staged-source read on the caller's connection.
    pub async fn opening_stages_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
    ) -> Result<Vec<OpeningStage>> {
        crate::authorize(client, scope, company, VIEW).await?;
        list(client, scope, company).await
    }

    /// Retain one batch of a long opening trial balance, or recognise an
    /// identical retry. Nothing posts and nothing is submitted.
    pub async fn stage_opening_balances(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        batch: &OpeningStageBatch,
    ) -> Result<OpeningStage> {
        let client = db.get_mut().await.map_err(bilibi_database::Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                &[SUBMIT_JOURNALS],
                "finance.ledger.opening_balances.stage",
            )
            .await?;
        let stage = Self::stage_opening_balances_on(&mut tx, scope, company, batch).await?;
        tx.commit().await?;
        Ok(stage)
    }

    pub(crate) async fn stage_opening_balances_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        batch: &OpeningStageBatch,
    ) -> Result<OpeningStage> {
        crate::join(tx, scope, company, SUBMIT_JOURNALS).await?;
        let plan = prepare_stage(tx.sql(), scope, company, batch).await?;
        let reference = batch.source_reference.trim().to_owned();
        if !plan.already_staged {
            let tenant = scope.tenant();
            let actor = scope.user();
            let impersonator = scope.impersonator().map(|o| o.user());
            let batch = batch.clone();
            let rows = plan.review["rows"].as_i64().unwrap_or(0) as i32;
            let reference = reference.clone();
            tx.mutate(move |sql| {
                Box::pin(async move {
                    let date = batch.conversion_date.to_string();
                    let row = sql
                        .query_one(
                            "INSERT INTO finance_ledger_opening_stages(tenant_id,company_id,source_reference,part,conversion_date,currency_code,replaces_journal_id,source_csv,row_count,recorded_by_user_id,recorded_by_impersonator_id) VALUES($1,$2,$3,$4,$5::text::date,$6,$7,$8,$9,$10,$11) RETURNING id",
                            &[&tenant, &company, &reference, &batch.part, &date, &batch.currency_code, &batch.replaces_journal_id, &batch.csv, &rows, &actor, &impersonator],
                        )
                        .await?;
                    Ok((
                        (),
                        vec![Change {
                            kind: "finance.ledger.opening_stage".into(),
                            id: row.get(0),
                            old: Value::Null,
                            new: json!({"source_reference":reference,"part":batch.part,"rows":rows,
                                "conversion_date":date,"currency_code":batch.currency_code}),
                        }],
                    ))
                })
            })
            .await?;
        }
        one(tx.sql(), scope, company, &reference)
            .await?
            .ok_or_else(|| bilibi_database::Error::Internal.into())
    }

    /// Submit a staged source as one opening journal, posting it directly when
    /// no Manual journals rule is published and otherwise leaving it for
    /// approval, or return the journal an identical earlier submission recorded.
    pub async fn submit_staged_opening_balances(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        source_reference: &str,
    ) -> Result<Journal> {
        let client = db.get_mut().await.map_err(bilibi_database::Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                &[SUBMIT_JOURNALS],
                "finance.ledger.opening_balances.submit_staged",
            )
            .await?;
        let journal =
            Self::submit_staged_opening_balances_on(&mut tx, scope, company, source_reference)
                .await?;
        tx.commit().await?;
        Ok(journal)
    }

    pub(crate) async fn submit_staged_opening_balances_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        source_reference: &str,
    ) -> Result<Journal> {
        crate::join(tx, scope, company, SUBMIT_JOURNALS).await?;
        let (source, shape) = resolve(tx.sql(), scope, company, source_reference).await?;
        Self::submit_opening_shaped_on(tx, scope, company, &source, &shape).await
    }

    /// Retire a staged source that was not submitted. Its batches stay as
    /// evidence and its reference is not reused.
    pub async fn discard_opening_stage(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        source_reference: &str,
        reason: Option<&str>,
    ) -> Result<()> {
        let client = db.get_mut().await.map_err(bilibi_database::Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                &[SUBMIT_JOURNALS],
                "finance.ledger.opening_balances.discard",
            )
            .await?;
        Self::discard_opening_stage_on(&mut tx, scope, company, source_reference, reason).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn discard_opening_stage_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        source_reference: &str,
        reason: Option<&str>,
    ) -> Result<()> {
        crate::join(tx, scope, company, SUBMIT_JOURNALS).await?;
        let reference = check_reference(source_reference)?.to_owned();
        let reason = check_reason(reason)?;
        prepare_discard(tx.sql(), scope, company, &reference, reason.as_deref()).await?;
        let tenant = scope.tenant();
        let actor = scope.user();
        let impersonator = scope.impersonator().map(|o| o.user());
        tx.mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        "INSERT INTO finance_ledger_opening_stage_discards(tenant_id,company_id,source_reference,reason,recorded_by_user_id,recorded_by_impersonator_id) VALUES($1,$2,$3,$4,$5,$6) RETURNING id",
                        &[&tenant, &company, &reference, &reason, &actor, &impersonator],
                    )
                    .await?;
                Ok((
                    (),
                    vec![Change {
                        kind: "finance.ledger.opening_stage_discard".into(),
                        id: row.get(0),
                        old: Value::Null,
                        new: json!({"source_reference":reference,"reason":reason}),
                    }],
                ))
            })
        })
        .await?;
        Ok(())
    }
}
