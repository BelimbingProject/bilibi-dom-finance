//! Reviewed agent and page operations for staged opening balances
//! (`finance.ledger.opening_balances.stage`, `.stages`, `.submit_staged`,
//! `.discard`). A page and an agent call the same contracts; the facade methods
//! in `opening_stages` do the work, so both get the same answer.
use crate::{
    agent_operations::{authorize_on, fence, invalid},
    join, opening_stages as stages, FieldError, Ledger, LedgerError, OpeningStageBatch, Result,
    MODULE, SUBMIT_JOURNALS, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, ReadHandler,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::MutationTransaction;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

fn company(scope: &Scope, input: &Value) -> Result<i64> {
    crate::company_input::ledger_target(scope, input)
}
fn text<'a>(input: &'a Value, field: &'static str) -> Result<&'a str> {
    input[field]
        .as_str()
        .ok_or_else(|| LedgerError::Invalid(vec![FieldError::new(field, "can't be blank")]))
}
fn optional_text<'a>(input: &'a Value, field: &'static str) -> Result<Option<&'a str>> {
    match input.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .map(Some)
            .ok_or_else(|| LedgerError::Invalid(vec![FieldError::new(field, "must be text")])),
    }
}
fn batch(input: &Value) -> Result<OpeningStageBatch> {
    let bad = |field: &'static str, message: &'static str| {
        LedgerError::Invalid(vec![FieldError::new(field, message)])
    };
    Ok(OpeningStageBatch {
        source_reference: text(input, "source_reference")?.into(),
        part: input["part"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| bad("part", "must be a whole number from 1 to 20"))?,
        conversion_date: text(input, "conversion_date")?
            .parse()
            .map_err(|_| bad("conversion_date", "has invalid format"))?,
        currency_code: text(input, "currency_code")?.into(),
        replaces_journal_id: match input.get("replaces_journal_id") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_i64()
                    .filter(|id| *id > 0)
                    .ok_or_else(|| bad("replaces_journal_id", "must be a journal id"))?,
            ),
        },
        csv: text(input, "csv")?.into(),
    })
}

#[derive(Clone, Copy)]
pub(crate) enum Write {
    Stage,
    Submit,
    Discard,
}

impl Write {
    fn consequence(self) -> &'static str {
        match self {
            Self::Stage => "Retain one batch of opening balance rows. It is never changed; an identical retry changes nothing. Nothing is submitted or posted.",
            Self::Submit => "A Manual journals rule is published, so every staged batch is submitted as one opening journal for approval and no entry posts until that approval. The person who approves must be someone other than you. Identical retries return the recorded journal.",
            Self::Discard => "Retire the staged source. Its batches stay as evidence and its source reference cannot be used again.",
        }
    }

    async fn review(
        self,
        client: &dyn OperationClient,
        scope: &Scope,
        input: &Value,
        tx: Option<&tokio_postgres::Transaction<'_>>,
    ) -> Result<Value> {
        let company = company(scope, input)?;
        authorize_on(client, scope, company, SUBMIT_JOURNALS).await?;
        let changes = match self {
            Self::Stage => {
                stages::prepare_stage(client, scope, company, &batch(input)?)
                    .await?
                    .review
            }
            Self::Submit => {
                let mut review = stages::prepare_submit(
                    client,
                    scope,
                    company,
                    text(input, "source_reference")?,
                )
                .await?
                .review;
                let sql = tx
                    .or_else(|| client.transaction())
                    .ok_or(bilibi_database::Error::Internal)?;
                crate::opening::apply_submission_policy(sql, scope, company, &mut review).await?;
                review
            }
            Self::Discard => {
                stages::prepare_discard(
                    client,
                    scope,
                    company,
                    text(input, "source_reference")?,
                    optional_text(input, "reason")?,
                )
                .await?
            }
        };
        let action = match self {
            Self::Submit if changes["posts"] == true => {
                "No Manual journals rule is published, so every staged batch is posted as one opening journal directly under your name. Identical retries return the recorded journal."
            }
            Self::Submit if !changes["existing_journal"].is_null() => {
                "This opening source is already recorded. An identical retry returns that journal and posts nothing new."
            }
            _ => self.consequence(),
        };
        Ok(json!({"action": action, "company_id": company, "changes": changes}))
    }
}

impl WriteHandler for Write {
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
            let review = self
                .review(client, scope, input, None)
                .await
                .map_err(invalid)?;
            fence(
                client,
                &json!({"action":review["action"],"input":input,"review":review}),
                false,
            )
            .await?;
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
            let company = company(scope, input).map_err(invalid)?;
            join(tx, scope, company, SUBMIT_JOURNALS)
                .await
                .map_err(invalid)?;
            let review = self
                .review(tx.sql(), scope, input, Some(tx.sql()))
                .await
                .map_err(invalid)?;
            fence(
                tx.sql(),
                &json!({"action":review["action"],"input":input,"review":review}),
                true,
            )
            .await?;
            let record = match self {
                Self::Stage => json!(Ledger::stage_opening_balances_on(
                    tx,
                    scope,
                    company,
                    &batch(input).map_err(invalid)?
                )
                .await
                .map_err(invalid)?),
                Self::Submit => json!(Ledger::submit_staged_opening_balances_on(
                    tx,
                    scope,
                    company,
                    text(input, "source_reference").map_err(invalid)?
                )
                .await
                .map_err(invalid)?),
                Self::Discard => {
                    let reference = text(input, "source_reference").map_err(invalid)?.trim();
                    let reason = optional_text(input, "reason").map_err(invalid)?;
                    Ledger::discard_opening_stage_on(tx, scope, company, reference, reason)
                        .await
                        .map_err(invalid)?;
                    json!({"source_reference":reference,"discarded":true})
                }
            };
            Ok(json!({"record":record,"path":null}).into())
        })
    }
}

pub(crate) struct Stages;

impl ReadHandler for Stages {
    fn owner(&self) -> &'static str {
        MODULE
    }

    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(scope, input).map_err(invalid)?;
            authorize_on(client, scope, company, VIEW)
                .await
                .map_err(invalid)?;
            let mut found = stages::list(client, scope, company)
                .await
                .map_err(invalid)?;
            if let Some(reference) = input["source_reference"].as_str() {
                found.retain(|stage| stage.source_reference == reference.trim());
            }
            Ok(json!({"stages":found}).into())
        })
    }
}

fn schema(required: &[&str], properties: Value) -> Value {
    let mut properties = properties.as_object().cloned().unwrap_or_default();
    properties.insert("company_id".into(), json!({"type":"integer","minimum":1}));
    let required = required.to_vec();
    json!({"type":"object","required":required,"properties":properties})
}
fn reference() -> Value {
    json!({"type":"string","maxLength":100,"description":"Permanent identifier of the whole source, the same in every batch."})
}
fn output() -> Value {
    json!({"type":"object","description":"Staged source facts, or a deterministic review of what the write would do."})
}
fn stage_schema() -> Value {
    schema(
        &[
            "source_reference",
            "part",
            "conversion_date",
            "currency_code",
            "csv",
        ],
        json!({
            "source_reference": reference(),
            "part": {"type":"integer","minimum":1,"maximum":20,"description":"This batch's number. Batches combine in this order and none may be missing; re-sending a number with identical rows changes nothing."},
            "conversion_date": {"type":"string","format":"date","description":"The same in every batch."},
            "currency_code": {"type":"string","maxLength":3,"description":"Must match the book's currency; the same in every batch."},
            "replaces_journal_id": {"type":"integer","minimum":1,"description":"Optional. The waiting opening journal you submitted, to correct; the same in every batch."},
            "csv": {"type":"string","maxLength":131072,"description":"UTF-8 CSV with the header source_id,account_code,debit,credit, then one dimension:<dimension code> column per analytical dimension that splits a balance (a cell holds a value code, or is blank); 1 to 500 rows; the same header in every batch; source ids unique across all batches. At most 128 KiB."}
        }),
    )
}
fn submit_schema() -> Value {
    schema(
        &["source_reference"],
        json!({"source_reference": reference()}),
    )
}
fn discard_schema() -> Value {
    schema(
        &["source_reference"],
        json!({"source_reference": reference(), "reason": {"type":"string","maxLength":500}}),
    )
}
fn stages_schema() -> Value {
    schema(&[], json!({"source_reference": reference()}))
}

inventory::submit! { Contribution::new(DEFINITIONS,"finance/ledger.opening-stages",Provenance { module:MODULE,source:file!(),line:line!() }, &Definitions {
    operations:&[
        Operation {key:"finance.ledger.opening_balances.stages",title:"Read staged opening balances",summary:"Read the staged opening sources of a company: batches staged, rows, whether every batch from 1 to the last is present, and whether the source is still staging, was submitted as a journal or was discarded.",keywords:&["conversion","opening balances","staged"],capability:VIEW,input:stages_schema,output,handler:Handler::Read(&Stages),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.ledger.opening_balances.stage",title:"Stage opening balances",summary:"Retain one batch (up to 500 rows) of a long opening trial balance; up to 20 batches make 10,000 rows. Rows may carry dimension values in dimension:<code> columns. Each row is checked as it arrives; the whole source is checked when you submit. Nothing posts.",keywords:&["conversion","opening balances","CSV","staged","dimension"],capability:SUBMIT_JOURNALS,input:stage_schema,output,handler:Handler::SafeWrite(&Write::Stage),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.ledger.opening_balances.submit_staged",title:"Submit or post staged opening balances",summary:"Check every staged batch together and post the opening journal directly, or send it for approval when a Manual journals rule is published.",keywords:&["conversion","opening balances","staged"],capability:SUBMIT_JOURNALS,input:submit_schema,output,handler:Handler::SafeWrite(&Write::Submit),channels:Channels::Every,step_up:&[]},
        Operation {key:"finance.ledger.opening_balances.discard",title:"Discard staged opening balances",summary:"Retire a staged source that was not submitted. Its batches stay as evidence and its source reference is not reused.",keywords:&["conversion","opening balances","staged"],capability:SUBMIT_JOURNALS,input:discard_schema,output,handler:Handler::SafeWrite(&Write::Discard),channels:Channels::Every,step_up:&[]},
    ],
    guides:&[bilibi_agent_api::Guide {key:"finance.ledger.opening_stages",title:"Staged opening balances",summary:"Stage a long or dimension-split opening trial balance in batches, check it as a whole and submit one opening journal.",keywords:&["conversion","opening balances","staged","dimension"],capability:VIEW,body:include_str!("../opening-stages-guide.md")}],
}) }
