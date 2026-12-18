//! Reviewed agent operations for early-payment cash discounts
//! (`finance.receivables.cash_discount.*`).
use super::CashDiscountTerm;
use crate::{
    agent_operations::{failure, fence},
    store, ReceivableError as R, Receivables, Result, MANAGE_SETUP, MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, CreatedRecord, Definitions, Handler, Operation, OperationClient, OperationFuture,
    ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Receivables>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Receivables>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate receivables cash-discount binding".into()))
}

fn owner() -> bilibi_agent_api::Result<&'static Receivables> {
    OWNER.get().map(Arc::as_ref).ok_or(Error::Internal.into())
}

fn company(scope: &Scope, input: &Value) -> Result<i64> {
    bilibi_finance_ledger::company_input::target(scope, input).map_err(|_| R::InvalidOption)
}
fn req_id(input: &Value, key: &str) -> Result<i64> {
    input[key]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or(R::InvalidOption)
}

struct ReadTerms;
struct ReadSettlements;
#[derive(Clone, Copy)]
struct WriteTerm(bool);

impl ReadHandler for ReadTerms {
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
            let service = owner()?;
            let company = company(scope, input).map_err(|e| failure(e, "lines"))?;
            service
                .authorize_on(client, scope, company, VIEW)
                .await
                .map_err(|e| failure(e, "lines"))?;
            let tenant = scope.tenant();
            let limit = input["page_size"].as_i64().unwrap_or(100).clamp(1, 100);
            let cursor = input["after_code"].as_str();
            let mut rows: Vec<Value> = client
                .query(
                    "SELECT to_jsonb(r) FROM finance_receivables_cash_discount_terms r WHERE tenant_id=$1 AND company_id=$2 AND ($3::text IS NULL OR code>$3) ORDER BY code LIMIT $4",
                    &[&tenant, &company, &cursor, &(limit + 1)],
                )
                .await?
                .iter()
                .map(|r| r.get(0))
                .collect();
            let more = rows.len() > limit as usize;
            rows.truncate(limit as usize);
            let next = more
                .then(|| rows.last().map(|r| r["code"].clone()))
                .flatten();
            let records: Vec<Value> = rows
                .into_iter()
                .map(|r| store::decode::<CashDiscountTerm>(r).map(|t| json!(t)))
                .collect::<std::result::Result<_, _>>()
                .map_err(|e| failure(R::from(e), "lines"))?;
            Ok(json!({"records": records, "next_after_code": next}).into())
        })
    }
}

impl ReadHandler for ReadSettlements {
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
            let service = owner()?;
            let company = company(scope, input).map_err(|e| failure(e, "lines"))?;
            service
                .authorize_on(client, scope, company, VIEW)
                .await
                .map_err(|e| failure(e, "lines"))?;
            let limit = input["page_size"].as_i64().unwrap_or(100).clamp(1, 100);
            let after = input["after_entry_number"].as_i64().unwrap_or(0);
            let records = service
                .list_cash_discount_settlements_on(client, scope, company, Some(limit), Some(after))
                .await
                .map_err(|e| failure(e, "lines"))?;
            let next = records.last().map(|r| r.ledger_entry_number);
            Ok(json!({"records": records, "next_after_entry_number": next}).into())
        })
    }
}

impl WriteTerm {
    fn summary(self) -> &'static str {
        if self.0 {
            "Change cash discount term name, account or active flag; code, window days and rate never change."
        } else {
            "Create an early-payment cash discount term; code, window days and rate are permanent."
        }
    }

    async fn review(
        self,
        client: &dyn OperationClient,
        scope: &Scope,
        input: &Value,
    ) -> Result<Value> {
        let service = owner().map_err(|_| Error::Internal)?;
        let company = company(scope, input)?;
        let term_id = self
            .0
            .then(|| req_id(input, "cash_discount_term_id"))
            .transpose()?;
        let p = service
            .prepare_cash_discount_term(client, scope, company, term_id, input)
            .await?;
        let mut review = json!({
            "company_id": company,
            "summary": self.summary(),
            "changes": {"before": p.before, "after": p.after, "accounts": p.accounts},
        });
        crate::agent_operations::decimal_text(&mut review);
        Ok(review)
    }
}

impl WriteHandler for WriteTerm {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        (!self.0).then_some(CreatedRecord {
            kind: "finance.receivables.cash_discount_term",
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
            let review = self
                .review(client, scope, input)
                .await
                .map_err(|e| failure(e, "lines"))?;
            fence(
                client,
                &json!({"action": self.summary(), "input": input, "review": review}),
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
            let service = owner()?;
            let company = company(scope, input).map_err(|e| failure(e, "lines"))?;
            let term_id = self
                .0
                .then(|| req_id(input, "cash_discount_term_id"))
                .transpose()
                .map_err(|e| failure(e, "lines"))?;
            let review = self
                .review(tx.sql(), scope, input)
                .await
                .map_err(|e| failure(e, "lines"))?;
            fence(
                tx.sql(),
                &json!({"action": self.summary(), "input": input, "review": review}),
                true,
            )
            .await?;
            let record = service
                .save_cash_discount_term_on(tx, scope, company, term_id, input)
                .await
                .map_err(|e| failure(e, "lines"))?;
            Ok(json!({"record": record, "path": crate::web::SETTINGS}).into())
        })
    }
}

fn list_schema() -> Value {
    json!({
        "type": "object",
        "required": [],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "after_code": {"type": "string", "maxLength": 50},
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100}
        }
    })
}

fn settlements_schema() -> Value {
    json!({
        "type": "object",
        "required": [],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "after_entry_number": {"type": "integer", "minimum": 0},
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100}
        }
    })
}

fn create_schema() -> Value {
    json!({
        "type": "object",
        "required": ["code", "name", "discount_days", "rate"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "code": {"type": "string", "maxLength": 50},
            "name": {"type": "string", "maxLength": 200},
            "discount_days": {"type": "integer", "minimum": 0, "maximum": 3650},
            "rate": {"type": "string", "maxLength": 40},
            "account_id": {"type": "integer", "minimum": 1},
            "active": {"type": "boolean"}
        }
    })
}

fn update_schema() -> Value {
    json!({
        "type": "object",
        "required": ["cash_discount_term_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "cash_discount_term_id": {"type": "integer", "minimum": 1},
            "name": {"type": "string", "maxLength": 200},
            "account_id": {"type": "integer", "minimum": 1},
            "clear_account": {"type": "boolean"},
            "active": {"type": "boolean"}
        }
    })
}

fn output_schema() -> Value {
    json!({"type": "object"})
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "finance/receivables.cash_discount_operations",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions {
            operations: &[
                Operation {
                    key: "finance.receivables.cash_discount.list",
                    title: "List early-payment cash discount terms",
                    summary: "Read active and inactive early-payment cash discount terms in code order.",
                    keywords: &["discount", "early payment", "rebate", "terms"],
                    capability: VIEW,
                    input: list_schema,
                    output: output_schema,
                    handler: Handler::Read(&ReadTerms),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.receivables.cash_discount.create",
                    title: "Create an early-payment cash discount term",
                    summary: "Create a company early-payment discount rule with days from invoice date, percentage rate and optional income or expense GL account.",
                    keywords: &["discount", "early payment", "rebate"],
                    capability: MANAGE_SETUP,
                    input: create_schema,
                    output: output_schema,
                    handler: Handler::SafeWrite(&WriteTerm(false)),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.receivables.cash_discount.update",
                    title: "Change an early-payment cash discount term",
                    summary: "Change name, GL account or active flag; code, discount window days and rate never change.",
                    keywords: &["discount", "early payment", "rebate"],
                    capability: MANAGE_SETUP,
                    input: update_schema,
                    output: output_schema,
                    handler: Handler::SafeWrite(&WriteTerm(true)),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.receivables.cash_discount.settlements",
                    title: "List cash-discount settlement facts",
                    summary: "Read receipts that granted an early-payment cash discount in posting order, including reversal status and discounted allocations.",
                    keywords: &["discount", "settlement", "rebate"],
                    capability: VIEW,
                    input: settlements_schema,
                    output: output_schema,
                    handler: Handler::Read(&ReadSettlements),
                    channels: Channels::Every,
                    step_up: &[],
                },
            ],
            guides: &[],
        }
    )
}
