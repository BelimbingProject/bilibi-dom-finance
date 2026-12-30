//! The operations over a [`Desk`]. Each module declares its own keys, titles
//! and capabilities; the input shapes, the review fence and what a preview and
//! a commit do are the same for all of them.
use super::{refuse, CreditDesk, Desk, OpeningDesk};
use crate::company_input;
use bilibi_agent_api::{OperationClient, OperationFuture, ReadHandler, WriteHandler};
use bilibi_database::{Error, MutationTransaction};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::marker::PhantomData;

/// Holds each reviewed step to what was reviewed. A plan previews every step
/// before it runs any, so an earlier step could change the facts of a later
/// one: the preview queues a digest under the transaction-local `setting`, and
/// the commit must meet the same facts in the same order. Only digests are
/// kept, never inputs.
pub async fn fence(
    setting: &str,
    c: &dyn OperationClient,
    facts: &Value,
    consume: bool,
) -> bilibi_agent_api::Result<()> {
    let row = c
        .query_opt(
            "SELECT encode(sha256(convert_to($1,'UTF8')),'hex'),COALESCE(NULLIF(current_setting($2,true),''),'[]')::jsonb",
            &[&facts.to_string(), &setting],
        )
        .await?
        .ok_or(Error::Internal)?;
    let digest: String = row.get(0);
    let mut pending: Vec<String> =
        serde_json::from_value(row.get(1)).map_err(|_| Error::Internal)?;
    if consume {
        if pending.first() != Some(&digest) {
            return Err(bilibi_agent_api::Error::Backend(Error::Conflict));
        }
        pending.remove(0);
    } else {
        pending.push(digest);
    }
    c.query_opt(
        "SELECT set_config($1,$2,true)",
        &[&setting, &json!(pending).to_string()],
    )
    .await?;
    Ok(())
}

async fn reviewed<D: Desk>(
    c: &dyn OperationClient,
    input: &Value,
    review: &Value,
    consume: bool,
) -> bilibi_agent_api::Result<()> {
    fence(
        D::REGISTER.reviews,
        c,
        &json!({"input":input,"review":review}),
        consume,
    )
    .await
}

fn company<D: Desk>(s: &Scope, input: &Value) -> bilibi_agent_api::Result<i64> {
    company_input::target(s, input)
        .map_err(|_| D::failure(refuse("company_id", "must identify the current company").into()))
}

/// Reads where a module's conversion stands.
pub struct Context<D>(pub PhantomData<D>);

impl<D: OpeningDesk + 'static> ReadHandler for Context<D> {
    fn owner(&self) -> &'static str {
        D::REGISTER.module
    }
    fn call<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let context = D::desk()?
                .opening_context(c, s, company::<D>(s, input)?, input)
                .await
                .map_err(D::failure)?;
            Ok(context.into())
        })
    }
}

/// Reconciles a source.
pub struct Import<D>(pub PhantomData<D>);

impl<D: OpeningDesk + 'static> Import<D> {
    async fn review(
        c: &dyn OperationClient,
        s: &Scope,
        input: &Value,
    ) -> bilibi_agent_api::Result<Value> {
        let (desk, company) = (D::desk()?, company::<D>(s, input)?);
        let resolved = desk
            .resolve_opening(c, s, company, input)
            .await
            .map_err(D::failure)?;
        let prepared = desk
            .prepare_opening(c, s, company, &resolved)
            .await
            .map_err(D::failure)?;
        Ok(prepared.review())
    }
}

impl<D: OpeningDesk + 'static> WriteHandler for Import<D> {
    fn owner(&self) -> &'static str {
        D::REGISTER.module
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let review = Self::review(c, s, input).await?;
            reviewed::<D>(c, input, &review, false).await?;
            Ok(json!({ "changes": review }).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let review = Self::review(tx.sql(), s, input).await?;
            reviewed::<D>(tx.sql(), input, &review, true).await?;
            let record = D::desk()?
                .import_opening_on(tx, s, company::<D>(s, input)?, input)
                .await
                .map_err(D::failure)?;
            Ok(json!({"record":record,"path":D::PAGE}).into())
        })
    }
}

/// Keeps one batch of a staged source.
pub struct Stage<D>(pub PhantomData<D>);

impl<D: OpeningDesk + 'static> Stage<D> {
    async fn review(
        c: &dyn OperationClient,
        s: &Scope,
        input: &Value,
    ) -> bilibi_agent_api::Result<Value> {
        D::desk()?
            .prepare_opening_stage(c, s, company::<D>(s, input)?, input)
            .await
            .map_err(D::failure)
    }
}

impl<D: OpeningDesk + 'static> WriteHandler for Stage<D> {
    fn owner(&self) -> &'static str {
        D::REGISTER.module
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let review = Self::review(c, s, input).await?;
            reviewed::<D>(c, input, &review, false).await?;
            Ok(json!({ "changes": review }).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let review = Self::review(tx.sql(), s, input).await?;
            reviewed::<D>(tx.sql(), input, &review, true).await?;
            let record = D::desk()?
                .stage_opening_on(tx, s, company::<D>(s, input)?, input)
                .await
                .map_err(D::failure)?;
            Ok(json!({"record":record,"path":D::PAGE}).into())
        })
    }
}

/// Settles a credit by the named action: `apply`, `refund` or `reverse`.
pub struct Credit<D>(pub &'static str, pub PhantomData<D>);

impl<D: CreditDesk + 'static> Credit<D> {
    async fn review(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        input: &Value,
    ) -> bilibi_agent_api::Result<Value> {
        let prepared = D::desk()?
            .prepare_credit(c, s, company::<D>(s, input)?, self.0, input)
            .await
            .map_err(D::failure)?;
        Ok(prepared.review)
    }
}

impl<D: CreditDesk + 'static> WriteHandler for Credit<D> {
    fn owner(&self) -> &'static str {
        D::REGISTER.module
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let review = self.review(c, s, input).await?;
            reviewed::<D>(c, input, &review, false).await?;
            Ok(json!({ "changes": review }).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let review = self.review(tx.sql(), s, input).await?;
            reviewed::<D>(tx.sql(), input, &review, true).await?;
            let record = D::desk()?
                .settle_credit_on(tx, s, company::<D>(s, input)?, self.0, input)
                .await
                .map_err(D::failure)?;
            Ok(json!({ "record": record }).into())
        })
    }
}

/// Reads what a credit can settle.
pub struct CreditContext<D>(pub PhantomData<D>);

impl<D: CreditDesk + 'static> ReadHandler for CreditContext<D> {
    fn owner(&self) -> &'static str {
        D::REGISTER.module
    }
    fn call<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let context = D::desk()?
                .credit_context(c, s, company::<D>(s, input)?, input)
                .await
                .map_err(D::failure)?;
            Ok(context.into())
        })
    }
}

/// Reads the control accounts beside their subledger, all figures from one
/// snapshot.
pub struct ControlTieOut<D>(pub PhantomData<D>);

impl<D: CreditDesk + 'static> ReadHandler for ControlTieOut<D> {
    fn owner(&self) -> &'static str {
        D::REGISTER.module
    }
    fn requires_transaction(&self) -> bool {
        true
    }
    fn isolation(&self) -> tokio_postgres::IsolationLevel {
        tokio_postgres::IsolationLevel::RepeatableRead
    }
    fn call<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let date = input["as_of"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| D::failure(refuse("as_of", "must be YYYY-MM-DD").into()))?;
            let pins = (
                input["through_entry_number"].as_i64(),
                input["through_opening_batch_id"].as_i64(),
                input["through_settlement_number"].as_i64(),
            );
            let report = D::desk()?
                .tie_out_controls(c, s, company::<D>(s, input)?, date, pins)
                .await
                .map_err(D::failure)?;
            Ok(report.into())
        })
    }
}

/// An object whose `company_id` is the one optional field every operation
/// takes, with `fields` added.
fn schema(required: &[&str], fields: Value) -> Value {
    super::merged(
        json!({"type":"object","required":required}),
        [json!({"properties": super::merged(
            json!({"company_id":{"type":"integer","minimum":1}}),
            [fields],
        )})],
    )
}

pub fn output() -> Value {
    json!({"type":"object"})
}

pub fn opening_context_schema() -> Value {
    schema(
        &[],
        json!({
            "items_after":{"type":"integer","minimum":0,"description":"Return imported items after this item id; pass the previous items_next."},
            "limit":{"type":"integer","minimum":1,"maximum":500,"description":"Items per page, default 200."}
        }),
    )
}

/// The input of an import. `csv` describes the module's file; `required` and
/// `fields` are what only its register takes.
pub fn opening_schema(csv: &str, required: &[&str], fields: Value) -> Value {
    let mut all = vec!["source_reference", "currency_code", "csv"];
    all.extend(required);
    super::merged_properties(
        schema(
            &all,
            json!({
                "source_reference":{"type":"string","maxLength":100},
                "currency_code":{"type":"string","maxLength":3},
                "csv":{"type":"string","maxLength":131072,"description":csv},
                "override_reason":{"type":"string","maxLength":500},
                "part":{"type":"integer","minimum":1,"maximum":200},
                "part_count":{"type":"integer","minimum":1,"maximum":200},
                "staged":{"type":"boolean","description":"Reconcile retained source batches; pass an empty csv."},
                "replaces_batch_id":{"type":"integer","minimum":1},
                "reason":{"type":"string","maxLength":500}
            }),
        ),
        fields,
    )
}

/// The input of an import whose source classifies its opening accounts.
pub fn classified_schema(required: &[&str], fields: Value) -> Value {
    let mut all = vec!["opening_account_classifications"];
    all.extend(required);
    super::merged_properties(
        opening_schema(
            "UTF-8 CSV; obtain the exact required header from opening.context. Import the complete opening register, at most 500 rows.",
            &all,
            json!({"opening_account_classifications":{"type":"array","items":{"type":"object","required":["account_id","classification"],"properties":{"account_id":{"type":"integer","minimum":1},"classification":{"type":"string","enum":["receivables_control","payables_control","not_a_control"]}}},"description":"Classify every non-zero asset and liability returned by opening.context."}}),
        ),
        fields,
    )
}

/// An import's input, for one batch of it.
pub fn stage_schema(mut import: Value) -> Value {
    if let Some(required) = import["required"].as_array_mut() {
        required.extend([json!("part"), json!("part_count")]);
    }
    import
}

/// The input of a settlement. `rate` is how the module takes the exchange rate
/// of a foreign refund.
pub fn credit_schema(action: &str, rate: Value) -> Value {
    let mut required = vec!["effective_date", "reference"];
    match action {
        "reverse" => required.push("settlement_id"),
        _ => required.extend(["credit_document_id", "amount"]),
    }
    match action {
        "apply" => required.push("target_document_id"),
        "refund" => required.push("cash_account_id"),
        _ => {}
    }
    super::merged_properties(
        schema(
            &required,
            json!({
                "credit_document_id":{"type":"integer","minimum":1},
                "target_document_id":{"type":"integer","minimum":1},
                "settlement_id":{"type":"integer","minimum":1},
                "cash_account_id":{"type":"integer","minimum":1},
                "effective_date":{"type":"string","format":"date"},
                "amount":{"type":"string","description":"Positive amount in the credit's currency minor units."},
                "reference":{"type":"string","maxLength":100},
                "override_reason":{"type":"string","maxLength":500}
            }),
        ),
        rate,
    )
}

/// The input of a read of what a credit can settle.
pub fn credit_context_schema(rate: Value) -> Value {
    let mut schema = super::merged_properties(
        credit_schema("apply", rate),
        json!({
            "search":{"type":"string","maxLength":100},
            "after_id":{"type":"integer","minimum":0}
        }),
    );
    schema["required"] = json!(["credit_document_id"]);
    schema
}

/// The three `through_` boundaries go together. The desk refuses a part of the
/// tuple, because the operation schemas have no rule across fields.
pub fn tie_out_schema() -> Value {
    schema(
        &["as_of"],
        json!({
            "as_of":{"type":"string","format":"date"},
            "through_entry_number":{"type":"integer","minimum":0},
            "through_opening_batch_id":{"type":"integer","minimum":0},
            "through_settlement_number":{"type":"integer","minimum":0}
        }),
    )
}
