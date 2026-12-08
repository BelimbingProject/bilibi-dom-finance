use super::*;

pub(super) struct SetRegistration;
impl WriteHandler for SetRegistration {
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
            let reg_input = parse_registration_input(input).map_err(failure)?;
            let (unchanged, fields) = service
                .prepare_register_on(tx_sql, scope, company, &reg_input, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "changed": unchanged.is_none(),
                "registration": fields,
            });
            fence(
                client,
                "finance.sst.registration.set",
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
            let reg_input = parse_registration_input(input).map_err(failure)?;
            let (unchanged, fields) = service
                .prepare_register_on(tx.sql(), scope, company, &reg_input, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "changed": unchanged.is_none(),
                "registration": fields,
            });
            fence(
                tx.sql(),
                "finance.sst.registration.set",
                input,
                &review,
                true,
            )
            .await?;
            let registration = service
                .register_prepared_on(tx, scope, company, unchanged, fields)
                .await
                .map_err(failure)?;
            let record = if can_read {
                registration_view(&registration)
            } else {
                json!({ "id": registration.id })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then_some("/finance/sst/setup"),
            })
            .into())
        })
    }
}

pub(super) struct SetMapping;
impl WriteHandler for SetMapping {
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
            let map_input = parse_mapping_input(input).map_err(failure)?;
            let (unchanged, fields) = service
                .prepare_map_tax_code_on(tx_sql, scope, company, &map_input)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "changed": unchanged.is_none(),
                "mapping": fields,
            });
            fence(client, "finance.sst.mapping.set", input, &review, false).await?;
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
            let map_input = parse_mapping_input(input).map_err(failure)?;
            let (unchanged, fields) = service
                .prepare_map_tax_code_on(tx.sql(), scope, company, &map_input)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "changed": unchanged.is_none(),
                "mapping": fields,
            });
            fence(tx.sql(), "finance.sst.mapping.set", input, &review, true).await?;
            let mapping = service
                .map_tax_code_prepared_on(tx, scope, company, unchanged, fields)
                .await
                .map_err(failure)?;
            let record = if can_read {
                mapping_view(&mapping)
            } else {
                json!({ "id": mapping.id })
            };
            Ok(json!({
                "record": record,
                "path": can_read.then_some("/finance/sst/setup"),
            })
            .into())
        })
    }
}
