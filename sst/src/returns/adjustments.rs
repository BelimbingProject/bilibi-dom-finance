use super::rows::*;
use super::types::*;
use super::*;

impl Sst {
    pub async fn add_adjustment(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        return_id: i64,
        input: &AdjustmentInput,
    ) -> Result<Adjustment> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(c, s, company, PREPARE_RETURNS, "finance.sst.add-adjustment")
            .await?;
        let fields = self
            .prepare_add_adjustment_on(tx.sql(), s, company, return_id, input, true)
            .await?;
        let adjustment = self.add_adjustment_on(&mut tx, s, company, fields).await?;
        tx.commit().await?;
        Ok(adjustment)
    }

    /// Withdraws a standing adjustment of an open return with a `reason`, as
    /// an appended row (`finance.sst.returns.sst-prepare`). Refusals:
    /// `AdjustmentNotFound`, `AdjustmentWithdrawn`, `ReturnFinalised`,
    /// `ReturnDiscarded`, and `Invalid` on `description` (the reason).
    pub(crate) async fn prepare_withdraw_adjustment_on(
        &self,
        sql: &(impl GenericClient + Sync),
        s: &Scope,
        company: i64,
        adjustment_id: i64,
        reason: Option<&str>,
        can_read: bool,
    ) -> Result<(Adjustment, String)> {
        let description = bilibi_ui::params::blank_to_none(reason);
        let mut errors = Vec::new();
        if description.is_none() {
            errors.push(FieldError::new("description", "can't be blank"));
        }
        length("description", description.as_deref(), 500, &mut errors);
        if !errors.is_empty() {
            return Err(SstError::Invalid(errors));
        }
        let description = description.expect("validated reason");
        let tenant = s.tenant();
        let adjustment = match adjustment_id {
            id if id > 0 => fetch_adjustment(sql, tenant, company, id).await?,
            _ => None,
        }
        .filter(|a| a.action == "added")
        .ok_or(SstError::AdjustmentNotFound)?;
        let loaded = load(sql, s, company, adjustment.return_id).await?;
        if loaded
            .adjustments
            .iter()
            .any(|a| a.withdraws_adjustment_id == Some(adjustment.id))
        {
            return Err(if can_read {
                SstError::AdjustmentWithdrawn
            } else {
                SstError::AdjustmentNotFound
            });
        }
        match loaded.open() {
            Ok(()) => {}
            Err(SstError::ReturnFinalised | SstError::ReturnDiscarded) if !can_read => {
                return Err(SstError::AdjustmentNotFound);
            }
            Err(error) => return Err(error),
        }
        Ok((adjustment, description))
    }

    pub(crate) async fn withdraw_adjustment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        adjustment: &Adjustment,
        description: String,
    ) -> Result<Adjustment> {
        let tenant = s.tenant();
        let value = store::row(
            store::identity(s, company),
            json!({
                "return_id": adjustment.return_id,
                "action": "withdrawn",
                "withdraws_adjustment_id": adjustment.id,
                "description": description,
            }),
        );
        let id = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let (id, change) = store::insert(sql, Table::Adjustment, value).await?;
                    Ok((id, vec![change]))
                })
            })
            .await?;
        Ok(fetch_adjustment(tx.sql(), tenant, company, id)
            .await?
            .ok_or(Error::Invalid)?)
    }

    pub async fn withdraw_adjustment(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        adjustment_id: i64,
        reason: Option<&str>,
    ) -> Result<Adjustment> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                PREPARE_RETURNS,
                "finance.sst.withdraw-adjustment",
            )
            .await?;
        let (adjustment, description) = self
            .prepare_withdraw_adjustment_on(tx.sql(), s, company, adjustment_id, reason, true)
            .await?;
        let withdrawal = self
            .withdraw_adjustment_on(&mut tx, s, company, &adjustment, description)
            .await?;
        tx.commit().await?;
        Ok(withdrawal)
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
        if !loaded.period_ended() {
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
}
