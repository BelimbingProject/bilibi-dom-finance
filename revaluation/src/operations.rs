//! Agent contracts for unrealized foreign-currency revaluation. A page and an
//! agent call the same operations. A write reviews its facts on the plan's
//! transaction, then commits there.
use crate::{MODULE, Revaluation, RevaluationError, post::PostInput};
use bilibi_agent_api::{
    Channels, DEFINITIONS, Definitions, Handler, Operation, OperationClient, OperationFuture,
    ReadHandler, WriteHandler,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Revaluation>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Revaluation>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate revaluation binding".into()))
}

fn owner() -> crate::Result<&'static Revaluation> {
    OWNER
        .get()
        .map(Arc::as_ref)
        .ok_or_else(|| RevaluationError::Failed(Error::Internal))
}

fn failure(error: impl Into<RevaluationError>) -> bilibi_agent_api::Error {
    use bilibi_agent_api::Error as AgentError;
    let error = error.into();
    match error {
        RevaluationError::Unauthorized => AgentError::Forbidden,
        RevaluationError::NotFound => AgentError::NotFound,
        RevaluationError::Invalid(fields) => AgentError::InvalidInput(
            fields
                .into_iter()
                .map(|field| (field.field.to_string(), vec![field.message]))
                .collect(),
        ),
        RevaluationError::Failed(error) => error.into(),
        other => AgentError::InvalidInput(std::collections::BTreeMap::from([(
            "base".into(),
            vec![other.to_string()],
        )])),
    }
}

fn company(input: &Value) -> crate::Result<i64> {
    input["company_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| crate::invalid("company_id", "Choose the current company."))
}

fn post_input(input: &Value) -> crate::Result<PostInput> {
    let valuation_date = input["valuation_date"]
        .as_str()
        .and_then(crate::parse_date)
        .ok_or_else(|| crate::invalid("valuation_date", "Choose a date."))?;
    let rate_type = input["rate_type"].as_str().unwrap_or("").trim().to_string();
    let auto_reverse = match &input["auto_reverse"] {
        Value::Bool(value) => *value,
        Value::Null => true,
        _ => {
            return Err(crate::invalid(
                "auto_reverse",
                "Choose whether to reverse this on day 1 of the next period.",
            ));
        }
    };
    Ok(PostInput {
        valuation_date,
        rate_type,
        auto_reverse,
    })
}

fn accounts(input: &Value) -> crate::Result<(i64, i64)> {
    let gain = input["gain_account_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            crate::invalid(
                "gain_account_id",
                "Choose an income account for unrealized gains.",
            )
        })?;
    let loss = input["loss_account_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            crate::invalid(
                "loss_account_id",
                "Choose an expense account for unrealized losses.",
            )
        })?;
    Ok((gain, loss))
}

async fn fence(
    client: &dyn OperationClient,
    facts: &Value,
    consume: bool,
) -> bilibi_agent_api::Result<()> {
    let row = client
        .query_opt(
            "SELECT encode(sha256(convert_to($1,'UTF8')),'hex'), \
             COALESCE(NULLIF(current_setting('finance.revaluation_reviews', true), ''), '[]')::jsonb",
            &[&facts.to_string()],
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
    client
        .query_opt(
            "SELECT set_config('finance.revaluation_reviews', $1, true)",
            &[&json!(pending).to_string()],
        )
        .await?;
    Ok(())
}

macro_rules! on_connection {
    ($client:expr, $owner:ident, $method:ident ( $($arg:expr),* $(,)? )) => {{
        if let Some(tx) = $client.transaction() {
            $owner.$method(tx, $($arg),*).await
        } else {
            let sql = $client.sql_client().await.map_err(|_| Error::Internal)?;
            $owner.$method(sql, $($arg),*).await
        }
    }};
}

fn output() -> Value {
    json!({"type":"object"})
}

fn company_schema() -> Value {
    json!({"type":"object","required":["company_id"],"properties":{"company_id":{"type":"integer","minimum":1}}})
}

fn run_schema() -> Value {
    json!({"type":"object","required":["company_id","run_id"],"properties":{"company_id":{"type":"integer","minimum":1},"run_id":{"type":"integer","minimum":1}}})
}

fn post_schema() -> Value {
    json!({"type":"object","required":["company_id","valuation_date","rate_type","auto_reverse"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "valuation_date":{"type":"string","format":"date"},
        "rate_type":{"type":"string","maxLength":40},
        "auto_reverse":{"type":"boolean"}
    }})
}

fn settings_schema() -> Value {
    json!({"type":"object","required":["company_id","gain_account_id","loss_account_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "gain_account_id":{"type":"integer","minimum":1},
        "loss_account_id":{"type":"integer","minimum":1}
    }})
}

struct SettingsGet;
impl ReadHandler for SettingsGet {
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
            let owner = owner().map_err(failure)?;
            let company = company(input).map_err(failure)?;
            let settings =
                on_connection!(client, owner, get_settings_on(scope, company)).map_err(failure)?;
            let accounts = owner
                .ledger
                .list_accounts_on(client, scope, company)
                .await
                .map_err(failure)?;
            let rate_types = owner
                .ledger
                .list_exchange_rate_types_on(client, scope, company)
                .await
                .map_err(failure)?;
            let choice = |account: &bilibi_finance_ledger::Account| json!({"id": account.id, "code": account.code, "name": account.name, "account_type": account.account_type, "postable": account.postable()});
            Ok(json!({
                "settings": settings,
                "accounts": accounts.iter().map(choice).collect::<Vec<_>>(),
                "gain_accounts": accounts.iter().filter(|account| account.postable() && account.account_type == bilibi_finance_ledger::AccountType::Income).map(choice).collect::<Vec<_>>(),
                "loss_accounts": accounts.iter().filter(|account| account.postable() && account.account_type == bilibi_finance_ledger::AccountType::Expense).map(choice).collect::<Vec<_>>(),
                "rate_types": rate_types.into_iter().filter(|kind| kind.active).map(|kind| json!({"code": kind.code, "name": kind.name})).collect::<Vec<_>>(),
            })
            .into())
        })
    }
}

struct Preview;
impl ReadHandler for Preview {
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
            let owner = owner().map_err(failure)?;
            let company = company(input).map_err(failure)?;
            let input = post_input(input).map_err(failure)?;
            let preview = on_connection!(client, owner, preview_on(scope, company, &input))
                .map_err(failure)?;
            Ok(json!({"preview": preview}).into())
        })
    }
}

struct Runs;
impl ReadHandler for Runs {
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
            let owner = owner().map_err(failure)?;
            let company = company(input).map_err(failure)?;
            let runs =
                on_connection!(client, owner, list_runs_on(scope, company)).map_err(failure)?;
            Ok(json!({"runs": runs}).into())
        })
    }
}

struct RunGet;
impl ReadHandler for RunGet {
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
            let owner = owner().map_err(failure)?;
            let company = company(input).map_err(failure)?;
            let run_id = input["run_id"]
                .as_i64()
                .filter(|id| *id > 0)
                .ok_or_else(|| failure(crate::invalid("run_id", "Choose a revaluation.")))?;
            let run = on_connection!(client, owner, get_run_on(scope, company, run_id))
                .map_err(failure)?;
            Ok(json!({"run": run}).into())
        })
    }
}

struct SaveSettings;
impl WriteHandler for SaveSettings {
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
            let owner = owner().map_err(failure)?;
            let company = company(input).map_err(failure)?;
            let (gain, loss) = accounts(input).map_err(failure)?;
            let chart = owner
                .ledger
                .list_accounts_on(client, scope, company)
                .await
                .map_err(failure)?;
            let errors = crate::settings::account_errors(&chart, gain, loss);
            if !errors.is_empty() {
                return Err(failure(RevaluationError::Invalid(errors)));
            }
            let facts = json!({"gain_account_id": gain, "loss_account_id": loss});
            fence(client, &facts, false).await?;
            Ok(json!({"changes": facts}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let company = company(input).map_err(failure)?;
            let (gain, loss) = accounts(input).map_err(failure)?;
            let facts = json!({"gain_account_id": gain, "loss_account_id": loss});
            fence(tx.sql(), &facts, true).await?;
            let saved = owner
                .save_settings_on(tx, scope, company, gain, loss)
                .await
                .map_err(failure)?;
            Ok(json!({"record": saved}).into())
        })
    }
}

struct PostRun;
impl WriteHandler for PostRun {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn lock_before_plan<'a>(
        &'a self,
        tx: &'a tokio_postgres::Transaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a, ()> {
        Box::pin(async move {
            let company = company(input).map_err(failure)?;
            crate::settings::company_lock(tx, scope, company)
                .await
                .map_err(failure)?;
            Ok(())
        })
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let company = company(input).map_err(failure)?;
            let posted = post_input(input).map_err(failure)?;
            if let Some(tx) = client.transaction() {
                crate::settings::company_lock(tx, scope, company)
                    .await
                    .map_err(failure)?;
            }
            let prepared = on_connection!(client, owner, preview_on(scope, company, &posted))
                .map_err(failure)?;
            if !prepared.postable {
                return Err(failure(RevaluationError::Invalid(crate::post::refused(
                    &prepared,
                ))));
            }
            fence(client, &json!(prepared), false).await?;
            Ok(json!({"changes": prepared}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let company = company(input).map_err(failure)?;
            let posted = post_input(input).map_err(failure)?;
            crate::settings::company_lock(tx.sql(), scope, company)
                .await
                .map_err(failure)?;
            let prepared = owner
                .preview_on(tx.sql(), scope, company, &posted)
                .await
                .map_err(failure)?;
            if !prepared.postable {
                return Err(failure(RevaluationError::Invalid(crate::post::refused(
                    &prepared,
                ))));
            }
            fence(tx.sql(), &json!(prepared), true).await?;
            let run = owner
                .post_prepared_on(tx, scope, company, &posted, &prepared)
                .await
                .map_err(failure)?;
            Ok(json!({"record": run}).into())
        })
    }
}

inventory::submit! { Contribution::new(DEFINITIONS, MODULE, Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions { operations: &[
    Operation { key: "finance.revaluation.settings.get", title: "Revaluation accounts", summary: "Read the unrealized gain and loss accounts, the accounts a company can choose, and its exchange rate types.", keywords: &["foreign currency", "revaluation"], capability: crate::VIEW, input: company_schema, output, handler: Handler::Read(&SettingsGet), channels: Channels::Every, step_up: &[] },
    Operation { key: "finance.revaluation.settings.save", title: "Save revaluation accounts", summary: "Choose the income account for unrealized gains and the expense account for unrealized losses.", keywords: &["foreign currency", "revaluation"], capability: crate::MANAGE_SETTINGS, input: settings_schema, output, handler: Handler::SafeWrite(&SaveSettings), channels: Channels::Every, step_up: &[] },
    Operation { key: "finance.revaluation.preview", title: "Preview a revaluation", summary: "Show the functional unrealized gain or loss on open foreign receivables, payables and bank balances at a closing rate. Nothing is posted.", keywords: &["foreign currency", "revaluation"], capability: crate::VIEW, input: post_schema, output, handler: Handler::Read(&Preview), channels: Channels::Every, step_up: &[] },
    Operation { key: "finance.revaluation.run.list", title: "Revaluation runs", summary: "Read posted revaluations, newest valuation date first.", keywords: &["foreign currency", "revaluation"], capability: crate::VIEW, input: company_schema, output, handler: Handler::Read(&Runs), channels: Channels::Every, step_up: &[] },
    Operation { key: "finance.revaluation.run.get", title: "Revaluation run", summary: "Read one posted revaluation and the open balances it restated.", keywords: &["foreign currency", "revaluation"], capability: crate::VIEW, input: run_schema, output, handler: Handler::Read(&RunGet), channels: Channels::Every, step_up: &[] },
    Operation { key: "finance.revaluation.run.post", title: "Post a revaluation", summary: "Post the functional unrealized gain or loss and, when asked, reverse it on day 1 of the next period. One valuation date is posted once.", keywords: &["foreign currency", "revaluation"], capability: crate::POST, input: post_schema, output, handler: Handler::SafeWrite(&PostRun), channels: Channels::Every, step_up: &[] },
], guides: &[bilibi_agent_api::Guide { key: "finance.revaluation", title: "Foreign currency revaluation", summary: "Preview and post month-end unrealized foreign-currency gains and losses.", keywords: &["foreign currency", "revaluation"], capability: crate::VIEW, body: include_str!("../guide.md") }] }) }
