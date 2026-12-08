use super::*;

pub(super) struct SetSettings;

impl WriteHandler for SetSettings {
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
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, MANAGE_SETTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let change = parse_settings_change(input).map_err(failure)?;
            let prepared = service
                .prepare_put_settings(tx_sql, scope, company, &change, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "net_pay_account_id": prepared.net,
                "claims_payable_account_id": prepared.claims,
                "reason": prepared.reason,
                "changed": !prepared.no_change,
            });
            fence(
                client,
                "finance.payroll.settings.set",
                input,
                &review,
                false,
            )
            .await?;
            let review = if can_read {
                review
            } else {
                json!({ "company_id": company })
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
            authorize(tx.sql(), scope, company, MANAGE_SETTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let change = parse_settings_change(input).map_err(failure)?;
            let prepared = service
                .prepare_put_settings(tx.sql(), scope, company, &change, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "net_pay_account_id": prepared.net,
                "claims_payable_account_id": prepared.claims,
                "reason": prepared.reason,
                "changed": !prepared.no_change,
            });
            fence(
                tx.sql(),
                "finance.payroll.settings.set",
                input,
                &review,
                true,
            )
            .await?;
            let settings = service
                .put_settings_prepared(tx, scope, company, prepared)
                .await
                .map_err(failure)?;
            let settings = if can_read {
                json!(settings)
            } else {
                json!({ "company_id": company })
            };
            Ok(json!({
                "settings": settings,
                "path": can_read.then_some("/finance/payroll/setup"),
            })
            .into())
        })
    }
}

pub(super) struct SaveMapping;

impl WriteHandler for SaveMapping {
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
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, MANAGE_SETTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let change = parse_mapping_change(input).map_err(failure)?;
            let prepared = service
                .prepare_put_mapping(tx_sql, scope, company, &change)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "kind": prepared.kind,
                "code": prepared.code,
                "direction": prepared.direction,
                "expense_account_id": prepared.expense,
                "liability_account_id": prepared.liability,
                "reason": prepared.reason,
                "changed": !prepared.no_change,
            });
            fence(
                client,
                "finance.payroll.mapping.save",
                input,
                &review,
                false,
            )
            .await?;
            let review = if can_read {
                review
            } else {
                json!({ "company_id": company })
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
            authorize(tx.sql(), scope, company, MANAGE_SETTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let change = parse_mapping_change(input).map_err(failure)?;
            let prepared = service
                .prepare_put_mapping(tx.sql(), scope, company, &change)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "kind": prepared.kind,
                "code": prepared.code,
                "direction": prepared.direction,
                "expense_account_id": prepared.expense,
                "liability_account_id": prepared.liability,
                "reason": prepared.reason,
                "changed": !prepared.no_change,
            });
            fence(
                tx.sql(),
                "finance.payroll.mapping.save",
                input,
                &review,
                true,
            )
            .await?;
            let mapping = service
                .put_mapping_prepared(tx, scope, company, prepared)
                .await
                .map_err(failure)?;
            let mapping = if can_read {
                json!(mapping)
            } else {
                json!({ "id": mapping.id })
            };
            Ok(json!({
                "mapping": mapping,
                "path": can_read.then_some("/finance/payroll/setup"),
            })
            .into())
        })
    }
}
