use super::*;

pub(super) struct AddAdjustment;
impl WriteHandler for AddAdjustment {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: "finance.sst.adjustment",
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
            let company = id(input, "company_id").map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let adj_input = parse_adjustment_input(input).map_err(failure)?;
            let fields = service
                .prepare_add_adjustment_on(tx_sql, scope, company, return_id, &adj_input, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "adjustment": fields,
            });
            fence(client, "finance.sst.adjustment.add", input, &review, false).await?;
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
            let company = id(input, "company_id").map_err(failure)?;
            let return_id = id(input, "return_id").map_err(failure)?;
            authorize(tx.sql(), scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let adj_input = parse_adjustment_input(input).map_err(failure)?;
            let fields = service
                .prepare_add_adjustment_on(
                    tx.sql(),
                    scope,
                    company,
                    return_id,
                    &adj_input,
                    can_read,
                )
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "adjustment": fields,
            });
            fence(tx.sql(), "finance.sst.adjustment.add", input, &review, true).await?;
            let adjustment = service
                .add_adjustment_on(tx, scope, company, fields)
                .await
                .map_err(failure)?;
            let record = if can_read {
                adjustment_view(&adjustment)
            } else {
                json!({ "id": adjustment.id, "action": adjustment.action })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/sst/returns/{}", adjustment.return_id)),
            })
            .into())
        })
    }
}

pub(super) struct WithdrawAdjustment;
fn map_withdraw_reason_error(error: SstError) -> bilibi_agent_api::Error {
    match error {
        SstError::Invalid(errors) => failure(SstError::Invalid(
            errors
                .into_iter()
                .map(|e| FieldError {
                    field: if e.field == "description" {
                        "reason"
                    } else {
                        e.field
                    },
                    ..e
                })
                .collect(),
        )),
        other => failure(other),
    }
}

impl WriteHandler for WithdrawAdjustment {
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
            let company = id(input, "company_id").map_err(failure)?;
            let adjustment_id = id(input, "adjustment_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let (adjustment, description) = service
                .prepare_withdraw_adjustment_on(
                    tx_sql,
                    scope,
                    company,
                    adjustment_id,
                    reason,
                    can_read,
                )
                .await
                .map_err(map_withdraw_reason_error)?;
            let review = json!({
                "company_id": company,
                "adjustment_id": adjustment.id,
                "return_id": adjustment.return_id,
                "reason": description,
            });
            fence(
                client,
                "finance.sst.adjustment.withdraw",
                input,
                &review,
                false,
            )
            .await?;
            let review = if can_read {
                review
            } else {
                json!({
                    "company_id": company,
                    "adjustment_id": adjustment_id,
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
            let company = id(input, "company_id").map_err(failure)?;
            let adjustment_id = id(input, "adjustment_id").map_err(failure)?;
            let reason = input["reason"].as_str();
            authorize(tx.sql(), scope, company, PREPARE_RETURNS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let (adjustment, description) = service
                .prepare_withdraw_adjustment_on(
                    tx.sql(),
                    scope,
                    company,
                    adjustment_id,
                    reason,
                    can_read,
                )
                .await
                .map_err(map_withdraw_reason_error)?;
            let review = json!({
                "company_id": company,
                "adjustment_id": adjustment.id,
                "return_id": adjustment.return_id,
                "reason": description,
            });
            fence(
                tx.sql(),
                "finance.sst.adjustment.withdraw",
                input,
                &review,
                true,
            )
            .await?;
            let withdrawal = service
                .withdraw_adjustment_on(tx, scope, company, &adjustment, description)
                .await
                .map_err(map_withdraw_reason_error)?;
            let record = if can_read {
                adjustment_view(&withdrawal)
            } else {
                json!({ "id": withdrawal.id, "action": withdrawal.action })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/sst/returns/{}", withdrawal.return_id)),
            })
            .into())
        })
    }
}
