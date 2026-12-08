use super::rows::*;
use super::types::*;
use super::*;

impl Sst {
    pub async fn open_return(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        tax_type: TaxType,
        period_start: Date,
    ) -> Result<TaxReturn> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(c, s, company, PREPARE_RETURNS, "finance.sst.open-return")
            .await?;
        let (registration, period) = self
            .prepare_open_return_on(tx.sql(), s, company, tax_type, period_start, true)
            .await?;
        let tax_return = self
            .open_return_on(&mut tx, s, company, &registration, &period)
            .await?;
        tx.commit().await?;
        Ok(tax_return)
    }

    /// Opens an amendment of a finalised return (`finance.sst.returns.sst-amend`):
    /// a new return for its tax and period that names it, with a `reason`,
    /// carrying copies of its standing adjustments. Only the period's latest
    /// finalised return is amended, and only while no other return of the
    /// period is open (`ReturnNotFinalised`, `ReturnSuperseded`,
    /// `ReturnOpen`); a missing reason is `Invalid`.
    pub(crate) async fn prepare_amend_return_on(
        &self,
        sql: &(impl GenericClient + Sync),
        s: &Scope,
        company: i64,
        id: i64,
        reason: Option<&str>,
        can_read: bool,
    ) -> Result<(TaxReturn, Registration, Period, String, Vec<Value>)> {
        let mut errors = Vec::new();
        let valid_reason = crate::reason(reason, &mut errors);
        if valid_reason.is_none() {
            errors.push(FieldError::new(
                "reason",
                "is needed to amend a finalised return",
            ));
        }
        if !errors.is_empty() {
            return Err(SstError::Invalid(errors));
        }
        let valid_reason = valid_reason.expect("validated reason");
        let tenant = s.tenant();
        let amended = load(sql, s, company, id).await?;
        if amended.status() != ReturnStatus::Finalised {
            return Err(if can_read {
                SstError::ReturnNotFinalised
            } else {
                SstError::ReturnNotFound
            });
        }
        if amended.tax_return.superseded_by_return_id.is_some() {
            return Err(if can_read {
                SstError::ReturnSuperseded
            } else {
                SstError::ReturnNotFound
            });
        }
        let period = amended.period();
        if period_returns(sql, tenant, company, &period)
            .await?
            .iter()
            .any(|r| r.status == ReturnStatus::Open)
        {
            return Err(if can_read {
                SstError::ReturnOpen
            } else {
                SstError::ReturnNotFound
            });
        }
        let registration = registrations::governing(sql, tenant, company, period.period_start)
            .await?
            .ok_or(if can_read {
                SstError::NotRegistered
            } else {
                SstError::ReturnNotFound
            })?;
        let copies = amended
            .standing(i64::MAX)
            .into_iter()
            .map(|a| {
                json!({
                    "action": "added",
                    "copied_from_adjustment_id": a.id,
                    "box": a.box_key,
                    "taxable_amount": a.taxable_amount,
                    "tax_amount": a.tax_amount,
                    "description": a.description,
                    "reference": a.reference,
                })
            })
            .collect();
        Ok((
            amended.tax_return,
            registration,
            period,
            valid_reason,
            copies,
        ))
    }

    pub(crate) async fn amend_return_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        amends_id: i64,
        registration: &Registration,
        period: &Period,
        reason: String,
        copies: Vec<Value>,
    ) -> Result<TaxReturn> {
        let id = insert_return(
            tx,
            s,
            company,
            registration,
            period,
            Some(amends_id),
            Some(&reason),
            copies,
        )
        .await?;
        let opened = fetch(tx.sql(), s.tenant(), company, id)
            .await?
            .ok_or(Error::Invalid)?;
        Ok(opened.tax_return)
    }

    pub async fn amend_return(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        id: i64,
        reason: Option<&str>,
    ) -> Result<TaxReturn> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(c, s, company, AMEND_RETURNS, "finance.sst.amend-return")
            .await?;
        let (amended, registration, period, valid_reason, copies) = self
            .prepare_amend_return_on(tx.sql(), s, company, id, reason, true)
            .await?;
        let opened = self
            .amend_return_on(
                &mut tx,
                s,
                company,
                amended.id,
                &registration,
                &period,
                valid_reason,
                copies,
            )
            .await?;
        tx.commit().await?;
        Ok(opened)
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
}

/// The period's returns of its tax, each with its status.
pub(super) async fn period_returns(
    c: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    period: &Period,
) -> bilibi_database::Result<Vec<TaxReturn>> {
    read_returns(
        c,
        tenant,
        company,
        "AND r.tax_type=$3 AND r.period_start=$4::text::date ORDER BY r.id",
        &[&period.tax_type.as_str(), &period.period_start.to_string()],
    )
    .await
}

/// Whether a return of the tax not discarded covers a different period that
/// overlaps this one.
pub(super) async fn overlapping(
    c: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    period: &Period,
) -> bilibi_database::Result<bool> {
    Ok(c
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM finance_sst_returns r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.tax_type=$3 AND (r.period_start<>$4::text::date OR r.period_end<>$5::text::date) AND r.period_start<=$5::text::date AND r.period_end>=$4::text::date AND NOT EXISTS (SELECT 1 FROM finance_sst_return_events e WHERE e.return_id=r.id AND e.company_id=r.company_id AND e.action='discarded'))",
            &[
                &tenant,
                &company,
                &period.tax_type.as_str(),
                &period.period_start.to_string(),
                &period.period_end.to_string(),
            ],
        )
        .await?
        .get(0))
}

/// Records a return with its `opened` event and any adjustment `copies`,
/// in one audited write; returns its id.
pub(super) async fn insert_return(
    tx: &mut MutationTransaction<'_>,
    s: &Scope,
    company: i64,
    registration: &Registration,
    period: &Period,
    amends: Option<i64>,
    reason: Option<&str>,
    copies: Vec<Value>,
) -> Result<i64> {
    let mut errors = Vec::new();
    let reason = crate::reason(reason, &mut errors);
    if amends.is_some() && reason.is_none() {
        errors.push(FieldError::new(
            "reason",
            "is needed to amend a finalised return",
        ));
    }
    if !errors.is_empty() {
        return Err(SstError::Invalid(errors));
    }
    let due_date = registration
        .cycle()
        .due_date(period.period_end)
        .ok_or(SstError::InvalidOption)?;
    let identity = json!({
        "tenant_id": s.tenant(),
        "company_id": company,
        "opened_by_user_id": s.user(),
        "opened_by_impersonator_id": s.impersonator().map(|p| p.user()),
    });
    let value = store::row(
        identity,
        json!({
            "tax_type": period.tax_type.as_str(),
            "registration_id": registration.id,
            "period_start": period.period_start.to_string(),
            "period_end": period.period_end.to_string(),
            "due_date": due_date.to_string(),
            "amends_return_id": amends,
            "reason": reason,
        }),
    );
    let event = store::row(
        store::identity(s, company),
        json!({"action": "opened", "reason": reason}),
    );
    let copies: Vec<Value> = copies
        .into_iter()
        .map(|copy| store::row(store::identity(s, company), copy))
        .collect();
    Ok(tx
        .mutate(move |sql| {
            Box::pin(async move {
                let (id, change) = store::insert(sql, Table::Return, value).await?;
                let owned = |row| store::row(row, json!({"return_id": id}));
                let mut changes = vec![
                    change,
                    store::insert(sql, Table::ReturnEvent, owned(event))
                        .await?
                        .1,
                ];
                for copy in copies {
                    changes.push(store::insert(sql, Table::Adjustment, owned(copy)).await?.1);
                }
                Ok((id, changes))
            })
        })
        .await?)
}
