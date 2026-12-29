//! Reviewed agent operations for supplier prepayment advances and allocations
//! (`finance.payables.prepayment.*`).
use super::{
    read_prepayment, NewPrepayment, NewPrepaymentAllocation, PrepaymentAllocationInput,
    PrepaymentQuery,
};
use crate::{
    currency, invalid, Error, MutationTransaction, OperationClient, Payables, PayablesError,
    Result, MODULE, POST_PAYMENTS, VIEW,
};
use bilibi_agent_api::{
    Channels, CreatedRecord, Definitions, Handler, Operation, OperationFuture, ReadHandler,
    WriteHandler, DEFINITIONS,
};
use bilibi_finance_ledger::{ListRequest, MinorUnits, Money};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

/// Only the line applied to this document, even when one payment covered several.
#[derive(serde::Deserialize)]
pub(crate) struct Applied {
    pub id: i64,
    pub prepayment_id: i64,
    pub prepayment_number: i64,
    pub allocation_date: String,
    #[serde(deserialize_with = "crate::read_money")]
    pub amount: bilibi_finance_ledger::Money,
    #[serde(deserialize_with = "crate::read_money")]
    pub functional_settled_amount: bilibi_finance_ledger::Money,
    pub reversed: bool,
}

/// Called inside the authorised document.get read. A later reversal must not
/// change the history seen from a pinned ageing report.
pub(crate) async fn applied(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    document: i64,
    pins: &Value,
) -> Result<Value> {
    let day = pins["as_of"].as_str();
    let entry = pins["through_entry_number"].as_i64();
    let rows = client.query(
        "SELECT jsonb_build_object('id',a.id,'prepayment_id',p.id,'prepayment_number',p.prepayment_number,
            'allocation_date',a.allocation_date,'amount',l.amount::text,
            'functional_settled_amount',l.functional_settled_amount::text,'reversed',r.id IS NOT NULL)
         FROM finance_payables_prepayment_allocation_lines l
         JOIN finance_payables_prepayment_allocations a ON a.tenant_id=$1 AND a.company_id=$2 AND a.id=l.allocation_id
         JOIN finance_payables_prepayments p ON p.tenant_id=$1 AND p.company_id=$2 AND p.id=a.prepayment_id
         LEFT JOIN finance_payables_prepayment_allocation_reversals r ON r.tenant_id=$1 AND r.company_id=$2 AND r.allocation_id=a.id
             AND ($4::text IS NULL OR r.reversal_date <= $4::text::date) AND ($5::bigint IS NULL OR r.entry_number <= $5)
         WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.document_id=$3
             AND ($4::text IS NULL OR a.allocation_date <= $4::text::date) AND ($5::bigint IS NULL OR a.entry_number <= $5)
         ORDER BY a.allocation_date,a.id",
        &[&scope.tenant(), &company, &document, &day, &entry],
    ).await?;
    Ok(Value::Array(
        rows.into_iter().map(|row| row.get(0)).collect(),
    ))
}

static OWNER: OnceLock<Arc<Payables>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Payables>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate payables prepayment binding".into()))
}

fn owner() -> Result<&'static Payables> {
    OWNER
        .get()
        .map(Arc::as_ref)
        .ok_or_else(|| Error::Internal.into())
}

fn failure(e: PayablesError) -> bilibi_agent_api::Error {
    match e {
        PayablesError::PrepaymentNotFound | PayablesError::PrepaymentAllocationNotFound => {
            bilibi_agent_api::Error::NotFound
        }
        other => crate::agent_operations::error(other, "allocations"),
    }
}

fn company(scope: &Scope, input: &Value) -> Result<i64> {
    bilibi_finance_ledger::company_input::target(scope, input)
        .map_err(|_| PayablesError::InvalidOption)
}
fn id_field(v: &Value, field: &'static str) -> Result<i64> {
    v[field]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid(field, "is required"))
}

fn opt_id(v: &Value, field: &'static str) -> Result<Option<i64>> {
    match v.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(val) => val
            .as_i64()
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| invalid(field, "must be positive")),
    }
}

fn text_req<'a>(v: &'a Value, field: &'static str) -> Result<&'a str> {
    v[field]
        .as_str()
        .ok_or_else(|| invalid(field, "is required"))
}

fn opt_text(v: &Value, field: &str) -> Option<String> {
    v[field].as_str().map(str::to_owned)
}

fn date_req(v: &Value, field: &'static str) -> Result<Date> {
    text_req(v, field)?
        .trim()
        .parse()
        .map_err(|_| invalid(field, "has invalid format"))
}

fn money_req(v: &Value, field: &'static str) -> Result<Money> {
    let raw = text_req(v, field)?;
    Money::parse(raw.trim(), MinorUnits::new(4).ok_or(Error::Internal)?)
        .map_err(|_| invalid(field, "is invalid"))
}

async fn fence(
    c: &dyn OperationClient,
    facts: &Value,
    consume: bool,
) -> bilibi_agent_api::Result<()> {
    let row = c
        .query_opt(
            "SELECT encode(sha256(convert_to($1,'UTF8')),'hex'), \
                    COALESCE(NULLIF(current_setting('finance.payables_reviews',true),''),'[]')::jsonb",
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
    c.query_opt(
        "SELECT set_config('finance.payables_reviews',$1,true)",
        &[&json!(pending).to_string()],
    )
    .await?;
    Ok(())
}

fn parse_record_input(v: &Value) -> Result<NewPrepayment> {
    let exchange_rate = match v.get("exchange_rate") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(currency::parse_rate_text(s, "exchange_rate")?),
        _ => {
            return Err(invalid(
                "exchange_rate",
                "must be a positive decimal string",
            ))
        }
    };
    Ok(NewPrepayment {
        vendor_id: id_field(v, "vendor_id")?,
        payment_date: date_req(v, "payment_date")?,
        amount: money_req(v, "amount")?,
        currency_code: opt_text(v, "currency_code"),
        exchange_rate,
        paid_from_account_id: id_field(v, "paid_from_account_id")?,
        prepayment_account_id: opt_id(v, "prepayment_account_id")?,
        reference: opt_text(v, "reference"),
        description: opt_text(v, "description"),
    })
}

fn parse_allocate_input(v: &Value) -> Result<NewPrepaymentAllocation> {
    let rows = v["allocations"]
        .as_array()
        .ok_or_else(|| invalid("allocations", "needs at least one bill"))?;
    let mut allocations = Vec::with_capacity(rows.len());
    for (idx, item) in rows.iter().enumerate() {
        let doc = id_field(item, "document_id").map_err(|e| match e {
            PayablesError::Invalid(mut es) => {
                for err in &mut es {
                    err.line = Some(idx + 1);
                }
                PayablesError::Invalid(es)
            }
            other => other,
        })?;
        let amount = money_req(item, "amount").map_err(|e| match e {
            PayablesError::Invalid(mut es) => {
                for err in &mut es {
                    err.line = Some(idx + 1);
                }
                PayablesError::Invalid(es)
            }
            other => other,
        })?;
        allocations.push(PrepaymentAllocationInput {
            document_id: doc,
            amount,
        });
    }
    Ok(NewPrepaymentAllocation {
        allocation_date: date_req(v, "allocation_date")?,
        reference: opt_text(v, "reference"),
        description: opt_text(v, "description"),
        allocations,
    })
}

struct ReadPrepayment;
struct ListPrepayments;
struct ReadOpenSummary;

#[derive(Clone, Copy)]
enum WritePrepayment {
    Record,
    Reverse,
    Allocate,
    ReverseAllocation,
}

impl ReadHandler for ReadPrepayment {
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
            let company = company(scope, input).map_err(failure)?;
            let id = id_field(input, "prepayment_id").map_err(failure)?;
            crate::agent_operations::authorize_on(client, scope, company, VIEW)
                .await
                .map_err(failure)?;
            let record = read_prepayment(client, scope.tenant(), company, id)
                .await
                .map_err(failure)?;
            Ok(json!(record).into())
        })
    }
}

impl ReadHandler for ListPrepayments {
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
            let service = owner().map_err(failure)?;
            let company = company(scope, input).map_err(failure)?;
            let q = PrepaymentQuery {
                list: ListRequest::read(input),
                vendor_id: opt_id(input, "vendor_id").map_err(failure)?,
                currency_code: opt_text(input, "currency_code"),
                status: opt_text(input, "status"),
            };
            let found = service
                .page_prepayments_on(client, scope, company, &q)
                .await
                .map_err(failure)?;
            Ok(json!(found).into())
        })
    }
}

impl ReadHandler for ReadOpenSummary {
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
            let service = owner().map_err(failure)?;
            let company = company(scope, input).map_err(failure)?;
            let vendor_id = opt_id(input, "vendor_id").map_err(failure)?;
            let currency_code = input["currency_code"].as_str();
            let as_of = match input.get("as_of").and_then(Value::as_str) {
                Some(s) if !s.trim().is_empty() => Some(
                    s.trim()
                        .parse::<Date>()
                        .map_err(|_| failure(invalid("as_of", "has invalid format")))?,
                ),
                _ => None,
            };
            let summary = service
                .open_prepayment_summary_on(client, scope, company, vendor_id, currency_code, as_of)
                .await
                .map_err(failure)?;
            Ok(json!(summary).into())
        })
    }
}

impl WritePrepayment {
    fn date_field(self) -> &'static str {
        match self {
            Self::Record => "payment_date",
            Self::Allocate => "allocation_date",
            Self::Reverse | Self::ReverseAllocation => "reversal_date",
        }
    }

    fn failure(self, e: PayablesError) -> bilibi_agent_api::Error {
        let e = match e {
            PayablesError::Ledger(bilibi_finance_ledger::LedgerError::Invalid(mut es)) => {
                let date_field = self.date_field();
                for err in &mut es {
                    if err.field == "entry_date" {
                        err.field = date_field;
                    }
                }
                PayablesError::Ledger(bilibi_finance_ledger::LedgerError::Invalid(es))
            }
            other => other,
        };
        failure(e)
    }

    fn summary(self) -> &'static str {
        match self {
            Self::Record => {
                "Record a supplier prepayment advance, debiting the supplier advance asset account and crediting the paid-from account."
            }
            Self::Reverse => {
                "Reverse an unallocated supplier prepayment advance and its owned ledger entry."
            }
            Self::Allocate => {
                "Allocate an open supplier advance to one or more posted bills of the same supplier and currency, realizing any foreign-exchange difference."
            }
            Self::ReverseAllocation => {
                "Reverse a supplier advance allocation and its owned ledger entry, restoring both the advance and bill balances."
            }
        }
    }

    async fn review(self, c: &dyn OperationClient, s: &Scope, input: &Value) -> Result<Value> {
        let service = owner()?;
        let company = company(s, input)?;
        crate::agent_operations::authorize_on(c, s, company, POST_PAYMENTS).await?;
        let row = c
            .query_opt(
                "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR NO KEY UPDATE NOWAIT",
                &[&s.tenant(), &company],
            )
            .await?
            .ok_or(PayablesError::CompanyNotFound)?;
        if row.get::<_, String>(0) == "archived" {
            return Err(PayablesError::CompanyArchived);
        }
        match self {
            Self::Record => {
                let parsed = parse_record_input(input)?;
                let p = service.prepare_prepayment(c, s, company, &parsed).await?;
                let posting = service
                    .ledger
                    .preview_post_entry_on(c, s, company, &p.entry, &p.options)
                    .await?;
                Ok(json!({
                    "company_id": company,
                    "summary": self.summary(),
                    "changes": {"after": p.after, "facts": p.facts},
                    "posting": posting,
                }))
            }
            Self::Reverse => {
                let id = id_field(input, "prepayment_id")?;
                let date = date_req(input, "reversal_date")?;
                let reason = text_req(input, "reason")?;
                let p = service
                    .prepare_prepayment_reversal(c, s, company, id, date, reason)
                    .await?;
                let posting = service
                    .ledger
                    .preview_reverse_owned_entry_on(
                        c,
                        s,
                        company,
                        p.before.entry_id,
                        &p.owner,
                        &p.reversal,
                    )
                    .await?;
                Ok(json!({
                    "company_id": company,
                    "summary": self.summary(),
                    "changes": {"before": p.before, "reversal_date": p.reversal_date.to_string(), "reason": p.reason},
                    "posting": posting,
                }))
            }
            Self::Allocate => {
                let id = id_field(input, "prepayment_id")?;
                let parsed = parse_allocate_input(input)?;
                let p = service
                    .prepare_prepayment_allocation(c, s, company, id, &parsed)
                    .await?;
                let posting = service
                    .ledger
                    .preview_post_entry_on(c, s, company, &p.entry, &p.options)
                    .await?;
                Ok(json!({
                    "company_id": company,
                    "summary": self.summary(),
                    "changes": {"after": p.after, "lines": p.lines, "facts": p.facts},
                    "posting": posting,
                }))
            }
            Self::ReverseAllocation => {
                let id = id_field(input, "allocation_id")?;
                let date = date_req(input, "reversal_date")?;
                let reason = text_req(input, "reason")?;
                let p = service
                    .prepare_prepayment_allocation_reversal(c, s, company, id, date, reason)
                    .await?;
                let posting = service
                    .ledger
                    .preview_reverse_owned_entry_on(
                        c,
                        s,
                        company,
                        p.before.entry_id,
                        &p.owner,
                        &p.reversal,
                    )
                    .await?;
                Ok(json!({
                    "company_id": company,
                    "summary": self.summary(),
                    "changes": {"before": p.before, "prepayment": p.prepayment, "reversal_date": p.reversal_date.to_string(), "reason": p.reason},
                    "posting": posting,
                }))
            }
        }
    }
}

impl WriteHandler for WritePrepayment {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        matches!(self, Self::Record).then_some(CreatedRecord {
            kind: "finance.payables.prepayment",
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
                .map_err(|e| self.failure(e))?;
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
            let service = owner().map_err(|e| self.failure(e))?;
            let company = company(scope, input).map_err(|e| self.failure(e))?;
            let review = self
                .review(tx.sql(), scope, input)
                .await
                .map_err(|e| self.failure(e))?;
            fence(
                tx.sql(),
                &json!({"action": self.summary(), "input": input, "review": review}),
                true,
            )
            .await?;
            let out = match self {
                Self::Record => {
                    let parsed = parse_record_input(input).map_err(|e| self.failure(e))?;
                    let record = service
                        .record_prepayment_on(tx, scope, company, &parsed)
                        .await
                        .map_err(|e| self.failure(e))?;
                    let path = format!("{}/{}", crate::web::ADVANCES, record.id);
                    json!({"record": record, "path": path})
                }
                Self::Reverse => {
                    let id = id_field(input, "prepayment_id").map_err(|e| self.failure(e))?;
                    let date = date_req(input, "reversal_date").map_err(|e| self.failure(e))?;
                    let reason = text_req(input, "reason").map_err(|e| self.failure(e))?;
                    let record = service
                        .reverse_prepayment_on(tx, scope, company, id, date, reason)
                        .await
                        .map_err(|e| self.failure(e))?;
                    let path = format!("{}/{}", crate::web::ADVANCES, record.id);
                    json!({"record": record, "path": path})
                }
                Self::Allocate => {
                    let id = id_field(input, "prepayment_id").map_err(|e| self.failure(e))?;
                    let parsed = parse_allocate_input(input).map_err(|e| self.failure(e))?;
                    let (allocation, prepayment) = service
                        .allocate_prepayment_on(tx, scope, company, id, &parsed)
                        .await
                        .map_err(|e| self.failure(e))?;
                    let path = format!("{}/{}", crate::web::ADVANCES, prepayment.id);
                    json!({"record": allocation, "prepayment": prepayment, "path": path})
                }
                Self::ReverseAllocation => {
                    let id = id_field(input, "allocation_id").map_err(|e| self.failure(e))?;
                    let date = date_req(input, "reversal_date").map_err(|e| self.failure(e))?;
                    let reason = text_req(input, "reason").map_err(|e| self.failure(e))?;
                    let (allocation, prepayment) = service
                        .reverse_prepayment_allocation_on(tx, scope, company, id, date, reason)
                        .await
                        .map_err(|e| self.failure(e))?;
                    let path = format!("{}/{}", crate::web::ADVANCES, prepayment.id);
                    json!({"record": allocation, "prepayment": prepayment, "path": path})
                }
            };
            Ok(out.into())
        })
    }
}

fn id_schema() -> Value {
    json!({"type": "integer", "minimum": 1})
}
fn decimal_schema() -> Value {
    json!({"type": "string", "maxLength": 64})
}
fn date_schema() -> Value {
    json!({"type": "string", "format": "date"})
}
fn out_schema() -> Value {
    json!({"type": "object"})
}

fn prep_get_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["prepayment_id"],
        "properties": {
            "company_id": id_schema(),
            "prepayment_id": id_schema()
        }
    })
}

fn prep_list_schema() -> Value {
    let mut schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": [],
        "properties": ListRequest::schema(&["number", "payment_date", "amount"])
    });
    schema["properties"]["company_id"] = id_schema();
    schema["properties"]["vendor_id"] = id_schema();
    schema["properties"]["currency_code"] = json!({"type": "string", "maxLength": 3});
    schema["properties"]["status"] = json!({"type": "string", "enum": ["open", "partially_allocated", "allocated", "reversed", "unallocated"]});
    schema
}

fn prep_open_summary_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [],
        "properties": {
            "company_id": id_schema(),
            "vendor_id": id_schema(),
            "currency_code": {"type": "string", "maxLength": 3},
            "as_of": date_schema()
        }
    })
}

fn prep_record_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["vendor_id", "payment_date", "amount", "paid_from_account_id"],
        "properties": {
            "company_id": id_schema(),
            "vendor_id": id_schema(),
            "payment_date": date_schema(),
            "amount": decimal_schema(),
            "currency_code": {"type": "string", "maxLength": 3},
            "exchange_rate": decimal_schema(),
            "paid_from_account_id": id_schema(),
            "prepayment_account_id": id_schema(),
            "reference": {"type": "string", "maxLength": 100},
            "description": {"type": "string", "maxLength": 500}
        }
    })
}

fn prep_reverse_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["prepayment_id", "reversal_date", "reason"],
        "properties": {
            "company_id": id_schema(),
            "prepayment_id": id_schema(),
            "reversal_date": date_schema(),
            "reason": {"type": "string", "maxLength": 500}
        }
    })
}

fn prep_allocate_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["prepayment_id", "allocation_date", "allocations"],
        "properties": {
            "company_id": id_schema(),
            "prepayment_id": id_schema(),
            "allocation_date": date_schema(),
            "reference": {"type": "string", "maxLength": 100},
            "description": {"type": "string", "maxLength": 500},
            "allocations": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["document_id", "amount"],
                    "properties": {
                        "document_id": id_schema(),
                        "amount": decimal_schema()
                    }
                }
            }
        }
    })
}

fn prep_alloc_reverse_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["allocation_id", "reversal_date", "reason"],
        "properties": {
            "company_id": id_schema(),
            "allocation_id": id_schema(),
            "reversal_date": date_schema(),
            "reason": {"type": "string", "maxLength": 500}
        }
    })
}

static OPS: &[Operation] = &[
    Operation {
        key: "finance.payables.prepayment.get",
        title: "Read a supplier prepayment advance",
        summary: "Reads one supplier prepayment advance, its open remaining balance, allocations and reversal.",
        keywords: &["advance", "prepayment"],
        capability: VIEW,
        input: prep_get_schema,
        output: out_schema,
        handler: Handler::Read(&ReadPrepayment),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.payables.prepayment.list",
        title: "List supplier prepayment advances",
        summary: "Find supplier advances by number, reference, description, currency or supplier, newest first, one page at a time.",
        keywords: &["advance", "prepayment"],
        capability: VIEW,
        input: prep_list_schema,
        output: out_schema,
        handler: Handler::Read(&ListPrepayments),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.payables.prepayment.open_summary",
        title: "Summarize open supplier advances by party and currency",
        summary: "Returns open unallocated supplier prepayment balances grouped by supplier and transaction currency, plus book-currency totals.",
        keywords: &["advance", "prepayment", "open"],
        capability: VIEW,
        input: prep_open_summary_schema,
        output: out_schema,
        handler: Handler::Read(&ReadOpenSummary),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.payables.prepayment.record",
        title: "Record a supplier prepayment advance",
        summary: "Posts cash paid to a supplier against a supplier-advance asset account without a bill, supporting book or foreign currencies.",
        keywords: &["advance", "prepayment"],
        capability: POST_PAYMENTS,
        input: prep_record_schema,
        output: out_schema,
        handler: Handler::SafeWrite(&WritePrepayment::Record),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.payables.prepayment.reverse",
        title: "Reverse a supplier prepayment advance",
        summary: "Reverses an unallocated supplier prepayment advance and its owned ledger entry.",
        keywords: &["advance", "prepayment", "reverse"],
        capability: POST_PAYMENTS,
        input: prep_reverse_schema,
        output: out_schema,
        handler: Handler::SafeWrite(&WritePrepayment::Reverse),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.payables.prepayment.allocate",
        title: "Allocate a supplier advance to bills",
        summary: "Allocates part or all of an open supplier prepayment advance to one or more posted bills of the same supplier and currency, realizing FX differences on allocation.",
        keywords: &["advance", "prepayment", "allocate"],
        capability: POST_PAYMENTS,
        input: prep_allocate_schema,
        output: out_schema,
        handler: Handler::SafeWrite(&WritePrepayment::Allocate),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.payables.prepayment.allocation.reverse",
        title: "Reverse a supplier advance allocation",
        summary: "Reverses a supplier prepayment allocation and its owned ledger entry, restoring both the advance remaining balance and the allocated bills.",
        keywords: &["advance", "prepayment", "reverse"],
        capability: POST_PAYMENTS,
        input: prep_alloc_reverse_schema,
        output: out_schema,
        handler: Handler::SafeWrite(&WritePrepayment::ReverseAllocation),
        channels: Channels::Every,
        step_up: &[],
    },
];

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "finance/payables.prepayments",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions { operations: OPS, guides: &[] }
    )
}
