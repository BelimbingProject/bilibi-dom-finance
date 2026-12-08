use super::rows::*;
use super::types::*;
use super::*;

impl Sst {
    pub async fn finalise_return(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        id: i64,
    ) -> Result<TaxReturn> {
        let tenant = s.tenant();
        for _ in 0..FINALISE_ATTEMPTS {
            // Read the figures through the sibling facades' pooled reads
            // before taking the company lock, so no second connection is
            // held while it is; then check, under the lock, that nothing the
            // reading depends on was recorded in between.
            let (loaded, figures) = {
                let c = db.get().await.map_err(Error::from)?;
                authorize(&**c, s, company, FINALISE_RETURNS).await?;
                let loaded = load(&**c, s, company, id).await?;
                loaded.open()?;
                if !loaded.period_ended() {
                    return Err(SstError::PeriodNotEnded);
                }
                let registration =
                    registrations::get(&**c, tenant, company, loaded.tax_return.registration_id)
                        .await?
                        .ok_or(Error::Invalid)?;
                let standing = loaded.standing(i64::MAX);
                let figures = self
                    .compute(
                        db,
                        s,
                        company,
                        &loaded.period(),
                        &registration,
                        &standing,
                        Pins::default(),
                    )
                    .await?;
                (loaded, figures)
            };
            if !figures.unmapped.is_empty() {
                return Err(SstError::UnmappedTaxCodes(figures.unmapped));
            }
            if !figures.rate_mismatches.is_empty() {
                return Err(SstError::RateMismatch(figures.rate_mismatches));
            }
            let c = db.get_mut().await.map_err(Error::from)?;
            let mut tx = self
                .write(
                    c,
                    s,
                    company,
                    FINALISE_RETURNS,
                    "finance.sst.finalise-return",
                )
                .await?;
            let now = load(tx.sql(), s, company, id).await?;
            now.open()?;
            let ids = |l: &Loaded| l.adjustments.iter().map(|a| a.id).collect::<Vec<_>>();
            if ids(&now) != ids(&loaded)
                || mappings::last_number(tx.sql(), tenant, company).await?
                    != figures.through_mapping_number
            {
                continue;
            }
            let tax_return = self
                .finalise_return_on(&mut tx, s, company, id, &figures)
                .await?;
            tx.commit().await?;
            return Ok(tax_return);
        }
        Err(SstError::Failed(Error::Conflict))
    }

    /// Discards an open return with a `reason` (`finance.sst.returns.sst-prepare`);
    /// it stays on record, numbered, with its adjustments, and the period can
    /// be prepared again. Refusals: `ReturnNotFound`, `ReturnFinalised`,
    /// `ReturnDiscarded`, and `Invalid` on `reason`.
    pub(crate) async fn prepare_discard_return_on(
        &self,
        sql: &(impl GenericClient + Sync),
        s: &Scope,
        company: i64,
        id: i64,
        reason: Option<&str>,
        can_read: bool,
    ) -> Result<String> {
        let mut errors = Vec::new();
        let reason = crate::reason(reason, &mut errors);
        if reason.is_none() {
            errors.push(FieldError::new("reason", "is needed to discard a return"));
        }
        if !errors.is_empty() {
            return Err(SstError::Invalid(errors));
        }
        let reason = reason.expect("validated reason");
        match load(sql, s, company, id).await?.open() {
            Ok(()) => {}
            Err(SstError::ReturnFinalised | SstError::ReturnDiscarded) if !can_read => {
                return Err(SstError::ReturnNotFound);
            }
            Err(error) => return Err(error),
        }
        Ok(reason)
    }

    pub(crate) async fn discard_return_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        id: i64,
        reason: String,
    ) -> Result<TaxReturn> {
        let event = store::row(
            store::identity(s, company),
            json!({"return_id": id, "action": "discarded", "reason": reason}),
        );
        tx.mutate(move |sql| {
            Box::pin(async move {
                let (_, change) = store::insert(sql, Table::ReturnEvent, event).await?;
                Ok(((), vec![change]))
            })
        })
        .await?;
        let discarded = fetch(tx.sql(), s.tenant(), company, id)
            .await?
            .ok_or(Error::Invalid)?;
        Ok(discarded.tax_return)
    }

    pub async fn discard_return(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        id: i64,
        reason: Option<&str>,
    ) -> Result<TaxReturn> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(c, s, company, PREPARE_RETURNS, "finance.sst.discard-return")
            .await?;
        let valid_reason = self
            .prepare_discard_return_on(tx.sql(), s, company, id, reason, true)
            .await?;
        let discarded = self
            .discard_return_on(&mut tx, s, company, id, valid_reason)
            .await?;
        tx.commit().await?;
        Ok(discarded)
    }

    /// One return's report for an export: authorized, and refused when it
    /// was discarded.
    pub(crate) async fn export_report(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        id: i64,
    ) -> Result<(String, ReturnReport)> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        let name = bilibi_company::identity(&**c, s, company)
            .await?
            .ok_or(SstError::CompanyNotFound)?
            .display_name;
        let loaded = load(&**c, s, company, id).await?;
        if loaded.status() == ReturnStatus::Discarded {
            return Err(SstError::ReturnDiscarded);
        }
        Ok((name, self.report(db, s, company, loaded).await?))
    }
}
