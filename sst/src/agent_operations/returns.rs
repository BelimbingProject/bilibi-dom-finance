use super::*;

pub(super) struct PrepareReturn;
impl WriteHandler for PrepareReturn {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: "finance.sst.return",
            id_pointer: "/record/id",
        })
    }
    fn in_import_picker(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company(scope, input).map_err(failure)?;
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let (tax_type, period_start) = parse_prepare(input).map_err(failure)?;
            let (_reg, period) = service
                .prepare_open_return_on(tx_sql, scope, company, tax_type, period_start, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "tax_type": period.tax_type,
                "period_start": period.period_start.to_string(),
                "period_end": period.period_end.to_string(),
            });
            fence(client, "finance.sst.return.prepare", input, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company,
                    "tax_type": tax_type,
                    "period_start": period_start.to_string(),
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company(scope, input).map_err(failure)?;
            authorize(tx.sql(), scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let (tax_type, period_start) = parse_prepare(input).map_err(failure)?;
            let (reg, period) = service
                .prepare_open_return_on(tx.sql(), scope, company, tax_type, period_start, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "tax_type": period.tax_type,
                "period_start": period.period_start.to_string(),
                "period_end": period.period_end.to_string(),
            });
            fence(tx.sql(), "finance.sst.return.prepare", input, &review, true).await?;
            let opened = service
                .open_return_on(tx, scope, company, &reg, &period)
                .await
                .map_err(failure)?;
            let record = if can_read {
                return_view(&opened)
            } else {
                json!({ "id": opened.id, "status": opened.status })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/sst/returns/{}", opened.id)),
            })
            .into())
        })
    }
}

pub(super) struct FinaliseReturn;
impl WriteHandler for FinaliseReturn {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company(scope, input).map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, FINALISE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let (loaded, figures) = service
                .prepare_finalise_return_on(tx_sql, scope, company, return_id, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "return_id": loaded.tax_return.id,
                "return_number": loaded.tax_return.return_number,
                "tax_type": loaded.tax_return.tax_type,
                "period_start": loaded.tax_return.period_start.to_string(),
                "period_end": loaded.tax_return.period_end.to_string(),
                "tax_payable": figures.tax_payable,
                "currency_code": figures.currency_code,
            });
            fence(client, "finance.sst.return.finalise", input, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company,
                    "return_id": return_id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company(scope, input).map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            authorize(tx.sql(), scope, company, FINALISE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let (loaded, figures) = service
                .prepare_finalise_return_on(tx.sql(), scope, company, return_id, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "return_id": loaded.tax_return.id,
                "return_number": loaded.tax_return.return_number,
                "tax_type": loaded.tax_return.tax_type,
                "period_start": loaded.tax_return.period_start.to_string(),
                "period_end": loaded.tax_return.period_end.to_string(),
                "tax_payable": figures.tax_payable,
                "currency_code": figures.currency_code,
            });
            fence(
                tx.sql(),
                "finance.sst.return.finalise",
                input,
                &review,
                true,
            )
            .await?;
            let finalised = service
                .finalise_return_on(tx, scope, company, return_id, &figures)
                .await
                .map_err(failure)?;
            let record = if can_read {
                return_view(&finalised)
            } else {
                json!({ "id": finalised.id, "status": finalised.status })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/sst/returns/{}", finalised.id)),
            })
            .into())
        })
    }
}

pub(super) struct DiscardReturn;
impl WriteHandler for DiscardReturn {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company(scope, input).map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let valid_reason = service
                .prepare_discard_return_on(tx_sql, scope, company, return_id, reason, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "return_id": return_id,
                "reason": valid_reason,
            });
            fence(client, "finance.sst.return.discard", input, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company,
                    "return_id": return_id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company(scope, input).map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            authorize(tx.sql(), scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let valid_reason = service
                .prepare_discard_return_on(tx.sql(), scope, company, return_id, reason, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "return_id": return_id,
                "reason": valid_reason,
            });
            fence(tx.sql(), "finance.sst.return.discard", input, &review, true).await?;
            let discarded = service
                .discard_return_on(tx, scope, company, return_id, valid_reason)
                .await
                .map_err(failure)?;
            let record = if can_read {
                return_view(&discarded)
            } else {
                json!({ "id": discarded.id, "status": discarded.status })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/sst/returns/{}", discarded.id)),
            })
            .into())
        })
    }
}

pub(super) struct AmendReturn;
impl WriteHandler for AmendReturn {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company(scope, input).map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, AMEND_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let (amended, _reg, period, valid_reason, copies) = service
                .prepare_amend_return_on(tx_sql, scope, company, return_id, reason, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "amends_return_id": amended.id,
                "tax_type": period.tax_type,
                "period_start": period.period_start.to_string(),
                "period_end": period.period_end.to_string(),
                "reason": valid_reason,
                "copied_adjustments": copies.len(),
            });
            fence(client, "finance.sst.return.amend", input, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company,
                    "amends_return_id": return_id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company(scope, input).map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            authorize(tx.sql(), scope, company, AMEND_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let (amended, reg, period, valid_reason, copies) = service
                .prepare_amend_return_on(tx.sql(), scope, company, return_id, reason, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "amends_return_id": amended.id,
                "tax_type": period.tax_type,
                "period_start": period.period_start.to_string(),
                "period_end": period.period_end.to_string(),
                "reason": valid_reason,
                "copied_adjustments": copies.len(),
            });
            fence(tx.sql(), "finance.sst.return.amend", input, &review, true).await?;
            let opened = service
                .amend_return_on(
                    tx,
                    scope,
                    company,
                    amended.id,
                    &reg,
                    &period,
                    valid_reason,
                    copies,
                )
                .await
                .map_err(failure)?;
            let record = if can_read {
                return_view(&opened)
            } else {
                json!({ "id": opened.id, "status": opened.status })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/sst/returns/{}", opened.id)),
            })
            .into())
        })
    }
}

pub(super) struct RecordFiling;
impl WriteHandler for RecordFiling {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company(scope, input).map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, FINALISE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let given = parse_filing_input(input).map_err(failure)?;
            let (filed, filing) = service
                .prepare_record_filing_on(tx_sql, scope, company, return_id, &given, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "return_id": return_id,
                "return_number": filed.return_number,
                "version": filed.version,
                "tax_type": filed.tax_type,
                "period_start": filed.period_start.to_string(),
                "period_end": filed.period_end.to_string(),
                "filed_as": filing.filed_as,
                "filed_on": filing.filed_on.to_string(),
                "acknowledgement": filing.acknowledgement,
            });
            fence(client, "finance.sst.filing.record", input, &review, false).await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company,
                    "return_id": return_id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = company(scope, input).map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            authorize(tx.sql(), scope, company, FINALISE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let given = parse_filing_input(input).map_err(failure)?;
            let (filed, filing) = service
                .prepare_record_filing_on(tx.sql(), scope, company, return_id, &given, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "return_id": return_id,
                "return_number": filed.return_number,
                "version": filed.version,
                "tax_type": filed.tax_type,
                "period_start": filed.period_start.to_string(),
                "period_end": filed.period_end.to_string(),
                "filed_as": filing.filed_as,
                "filed_on": filing.filed_on.to_string(),
                "acknowledgement": filing.acknowledgement,
            });
            fence(tx.sql(), "finance.sst.filing.record", input, &review, true).await?;
            let recorded = service
                .record_filing_on(tx, scope, company, return_id, filing)
                .await
                .map_err(failure)?;
            let record = if can_read {
                filing_view(&recorded)
            } else {
                json!({ "id": recorded.id })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/sst/returns/{return_id}")),
            })
            .into())
        })
    }
}
