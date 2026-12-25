use super::rows::*;
use super::types::*;
use super::*;

/// How many times finalising reads the figures again when a mapping or one
/// of the return's adjustments was recorded between the reading and the lock.
const FINALISE_ATTEMPTS: usize = 3;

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
                if !loaded.period_ended(crate::today(&**c, tenant, company).await?) {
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

    /// Finalises an open return (`finance.sst.returns.sst-finalise`): refuses
    /// one whose period has not ended (`PeriodNotEnded`), one with tax under
    /// a code no mapping names (`UnmappedTaxCodes`) and one with a code
    /// whose rate does not fit its box (`RateMismatch`); otherwise records
    /// the figures read now with the entry, mapping and adjustment numbers
    /// they were read at, every box, every source row and the ledger
    /// reconciliation, difference included. Needs the receivables, payables
    /// and ledger view capabilities.
    pub(crate) async fn prepare_finalise_return_on(
        &self,
        sql: &tokio_postgres::Transaction<'_>,
        s: &Scope,
        company: i64,
        id: i64,
        can_read: bool,
    ) -> Result<(Loaded, Figures)> {
        if !can_read {
            authorize(sql, s, company, bilibi_finance_ledger::VIEW).await?;
            authorize(sql, s, company, bilibi_finance_receivables::VIEW).await?;
            authorize(sql, s, company, bilibi_finance_payables::VIEW).await?;
            self.ledger.get_book_on(sql, s, company).await?;
        }
        let tenant = s.tenant();
        let loaded = load(sql, s, company, id).await?;
        match loaded.open() {
            Ok(()) => {}
            Err(SstError::ReturnFinalised | SstError::ReturnDiscarded) if !can_read => {
                return Err(SstError::ReturnNotFound);
            }
            Err(error) => return Err(error),
        }
        if !loaded.period_ended(crate::today(sql, tenant, company).await?) {
            return Err(if can_read {
                SstError::PeriodNotEnded
            } else {
                SstError::ReturnNotFound
            });
        }
        let registration =
            registrations::get(sql, tenant, company, loaded.tax_return.registration_id)
                .await?
                .ok_or(Error::Invalid)?;
        let standing = loaded.standing(i64::MAX);
        let figures = self
            .compute_on(
                sql,
                s,
                company,
                &loaded.period(),
                &registration,
                &standing,
                Pins::default(),
            )
            .await?;
        if !figures.unmapped.is_empty() {
            return Err(if can_read {
                SstError::UnmappedTaxCodes(figures.unmapped)
            } else {
                SstError::ReturnNotFound
            });
        }
        if !figures.rate_mismatches.is_empty() {
            return Err(if can_read {
                SstError::RateMismatch(figures.rate_mismatches)
            } else {
                SstError::ReturnNotFound
            });
        }
        Ok((loaded, figures))
    }

    pub(crate) async fn finalise_return_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        id: i64,
        figures: &Figures,
    ) -> Result<TaxReturn> {
        let tenant = s.tenant();
        let through_adjustment_number: i64 = tx
            .sql()
            .query_one(
                "SELECT COALESCE(max(adjustment_number),0) FROM finance_sst_return_adjustments WHERE tenant_id=$1 AND company_id=$2",
                &[&tenant, &company],
            )
            .await?
            .get(0);
        let owned = || {
            store::row(
                json!({"tenant_id": tenant, "company_id": company}),
                json!({"return_id": id}),
            )
        };
        let event = store::row(
            store::identity(s, company),
            json!({
                "return_id": id,
                "action": "finalised",
                "through_entry_number": figures.through_entry_number,
                "through_mapping_number": figures.through_mapping_number,
                "through_adjustment_number": through_adjustment_number,
                "currency_code": figures.currency_code,
                "minor_units": figures.minor_units,
                "tax_payable": figures.tax_payable,
            }),
        );
        let mut rows: Vec<(Table, Value)> = vec![(Table::ReturnEvent, event)];
        rows.extend(figures.boxes.iter().enumerate().map(|(n, b)| {
            (
                Table::ReturnBox,
                store::row(
                    owned(),
                    json!({"line_number": n + 1, "box": b.key, "taxable_amount": b.taxable_amount, "tax_amount": b.tax_amount}),
                ),
            )
        }));
        rows.extend(figures.sources.iter().map(|r| {
            (
                Table::ReturnSource,
                store::row(
                    owned(),
                    json!({
                        "line_number": r.line_number,
                        "source": r.source.as_str(),
                        "document_kind": r.document_kind,
                        "measure": r.measure,
                        "prior_period": r.prior_period,
                        "tax_code_id": r.tax_code_id,
                        "tax_code": r.tax_code,
                        "tariff_code": r.tariff_code,
                        "rate": r.rate,
                        "account_id": r.account_id,
                        "box": r.box_key,
                        "mapping_number": r.mapping_number,
                        "document_count": r.document_count,
                        "taxable_amount": r.taxable_amount,
                        "tax_amount": r.tax_amount,
                    }),
                ),
            )
        }));
        rows.extend(figures.accounts.iter().map(|a| {
            (
                Table::ReturnAccount,
                store::row(
                    owned(),
                    json!({
                        "line_number": a.line_number,
                        "account_id": a.account_id,
                        "account_code": a.account_code,
                        "account_name": a.account_name,
                        "ledger_debits": a.ledger_debits,
                        "ledger_credits": a.ledger_credits,
                        "document_debits": a.document_debits,
                        "document_credits": a.document_credits,
                        "difference": a.difference,
                    }),
                ),
            )
        }));
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::with_capacity(rows.len());
                for (table, value) in rows {
                    changes.push(store::insert(sql, table, value).await?.1);
                }
                Ok(((), changes))
            })
        })
        .await?;
        let finalised = fetch(tx.sql(), tenant, company, id)
            .await?
            .ok_or(Error::Invalid)?;
        Ok(finalised.tax_return)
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
}
