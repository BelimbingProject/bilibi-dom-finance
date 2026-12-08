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

    /// Adds an adjustment to an open return (`finance.sst.returns.sst-prepare`):
    /// it adds to its box, and a deduction box (item 13) deducts from the
    /// tax payable. Refusals: `ReturnNotFound`, `ReturnFinalised`,
    /// `ReturnDiscarded`, and `Invalid` with Bilimbi's field messages.
    pub(crate) async fn prepare_add_adjustment_on(
        &self,
        sql: &tokio_postgres::Transaction<'_>,
        s: &Scope,
        company: i64,
        return_id: i64,
        input: &AdjustmentInput,
        can_read: bool,
    ) -> Result<Value> {
        let key = input.box_key.trim();
        let description = bilibi_ui::params::blank_to_none(input.description.as_deref());
        let reference = bilibi_ui::params::blank_to_none(input.reference.as_deref());
        let preloaded_book = if !can_read {
            let mut errors = Vec::new();
            if !TaxType::ALL
                .iter()
                .any(|t| form::boxes(*t).iter().any(|b| b.adjustable && b.key == key))
            {
                errors.push(FieldError::new(
                    "box",
                    "is not a box of this return a preparer adjusts",
                ));
            }
            if description.is_none() {
                errors.push(FieldError::new("description", "can't be blank"));
            }
            length("description", description.as_deref(), 500, &mut errors);
            length("reference", reference.as_deref(), 100, &mut errors);
            let book = self.ledger.get_book_on(sql, s, company).await?;
            let minor_units = u32::from(book.minor_units.get());
            for (field, raw) in [
                ("taxable_amount", input.taxable_amount.as_deref()),
                ("tax_amount", input.tax_amount.as_deref()),
            ] {
                if bilibi_ui::params::blank_to_none(raw).is_some() {
                    let _ = adjustment_amount(field, raw, true, minor_units, &mut errors);
                }
            }
            if !errors.is_empty() {
                return Err(SstError::Invalid(errors));
            }
            Some(book)
        } else {
            None
        };
        let loaded = load(sql, s, company, return_id).await?;
        match loaded.open() {
            Ok(()) => {}
            Err(SstError::ReturnFinalised | SstError::ReturnDiscarded) if !can_read => {
                return Err(SstError::ReturnNotFound);
            }
            Err(error) => return Err(error),
        }
        let found = form::boxes(loaded.tax_return.tax_type)
            .iter()
            .find(|b| b.adjustable && b.key == key);
        let Some(found) = found else {
            return Err(if can_read {
                SstError::Invalid(vec![FieldError::new(
                    "box",
                    "is not a box of this return a preparer adjusts",
                )])
            } else {
                SstError::ReturnNotFound
            });
        };
        let book = match preloaded_book {
            Some(book) => book,
            None => self.ledger.get_book_on(sql, s, company).await?,
        };
        let minor_units = u32::from(book.minor_units.get());
        let mut errors = Vec::new();
        let taxable = adjustment_amount(
            "taxable_amount",
            input.taxable_amount.as_deref(),
            found.takes_taxable(),
            minor_units,
            &mut errors,
        );
        let tax = adjustment_amount(
            "tax_amount",
            input.tax_amount.as_deref(),
            found.takes_tax(),
            minor_units,
            &mut errors,
        );
        if let (Some(taxable), Some(tax)) = (taxable, tax) {
            if taxable.is_zero() && tax.is_zero() {
                errors.push(FieldError::new(
                    "tax_amount",
                    "or the value must be above zero",
                ));
            }
        }
        if description.is_none() {
            errors.push(FieldError::new("description", "can't be blank"));
        }
        length("description", description.as_deref(), 500, &mut errors);
        length("reference", reference.as_deref(), 100, &mut errors);
        if !errors.is_empty() {
            return Err(if can_read {
                SstError::Invalid(errors)
            } else {
                SstError::ReturnNotFound
            });
        }
        Ok(json!({
            "return_id": return_id,
            "action": "added",
            "box": found.key,
            "taxable_amount": taxable,
            "tax_amount": tax,
            "description": description,
            "reference": reference,
        }))
    }

    pub(crate) async fn add_adjustment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        fields: Value,
    ) -> Result<Adjustment> {
        let tenant = s.tenant();
        let value = store::row(store::identity(s, company), fields);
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
}
