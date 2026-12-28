//! Reviewed agent operations for customer prepayment deposits and allocations
//! (`finance.receivables.prepayment.*`).
use super::{read_prepayment, PrepaymentQuery};
use crate::{
    agent_operations::{decimal_text, failure, fence},
    invalid, ReceivableError as R, Receivables, Result, MODULE, POST_PAYMENTS, VIEW,
};
use bilibi_agent_api::{
    Channels, CreatedRecord, Definitions, Handler, Operation, OperationClient, OperationFuture,
    ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::ListRequest;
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
    pub prepayment_reference: String,
    pub allocation_date: String,
    #[serde(deserialize_with = "crate::records::money")]
    pub amount: bilibi_finance_ledger::Money,
    #[serde(deserialize_with = "crate::records::money")]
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
        "SELECT jsonb_build_object('id',a.id,'prepayment_id',p.id,'prepayment_reference',p.prepayment_reference,
            'allocation_date',a.allocation_date,'amount',l.amount::text,
            'functional_settled_amount',l.functional_settled_amount::text,'reversed',r.id IS NOT NULL)
         FROM finance_receivables_prepayment_allocation_lines l
         JOIN finance_receivables_prepayment_allocations a ON a.tenant_id=$1 AND a.company_id=$2 AND a.id=l.allocation_id
         JOIN finance_receivables_prepayments p ON p.tenant_id=$1 AND p.company_id=$2 AND p.id=a.prepayment_id
         LEFT JOIN finance_receivables_prepayment_allocation_reversals r ON r.tenant_id=$1 AND r.company_id=$2 AND r.allocation_id=a.id
             AND ($4::text IS NULL OR r.reversal_date <= $4::text::date) AND ($5::bigint IS NULL OR r.ledger_entry_number <= $5)
         WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.document_id=$3
             AND ($4::text IS NULL OR a.allocation_date <= $4::text::date) AND ($5::bigint IS NULL OR a.ledger_entry_number <= $5)
         ORDER BY a.allocation_date,a.id",
        &[&scope.tenant(), &company, &document, &day, &entry],
    ).await?;
    Ok(Value::Array(
        rows.into_iter().map(|row| row.get(0)).collect(),
    ))
}

static OWNER: OnceLock<Arc<Receivables>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Receivables>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate receivables prepayment binding".into()))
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
            let service = owner()?;
            let company = company(scope, input).map_err(|e| failure(e, "allocations"))?;
            let id = req_id(input, "prepayment_id").map_err(|e| failure(e, "allocations"))?;
            service
                .authorize_on(client, scope, company, VIEW)
                .await
                .map_err(|e| failure(e, "allocations"))?;
            let record = read_prepayment(client, scope.tenant(), company, id)
                .await
                .map_err(|e| failure(e, "allocations"))?;
            let mut out = json!(record);
            decimal_text(&mut out);
            Ok(out.into())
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
            let service = owner()?;
            let company = company(scope, input).map_err(|e| failure(e, "allocations"))?;
            let query = PrepaymentQuery {
                list: ListRequest::read(input),
                customer_id: input["customer_id"].as_i64(),
                currency_code: input["currency_code"].as_str().map(str::to_owned),
                status: input["status"].as_str().map(str::to_owned),
            };
            let found = service
                .page_prepayments_on(client, scope, company, &query)
                .await
                .map_err(|e| failure(e, "allocations"))?;
            let named = input["names"] != json!(false);
            let ids: Vec<i64> = found
                .records
                .iter()
                .filter(|_| named)
                .map(|p| p.customer_id)
                .collect();
            let names = service
                .customer_names(client, scope, company, &ids)
                .await
                .map_err(|e| failure(e, "allocations"))?;
            let mut out = json!(found);
            if let Some(records) = out["records"].as_array_mut() {
                for record in records {
                    if let Some((code, name)) =
                        record["customer_id"].as_i64().and_then(|id| names.get(&id))
                    {
                        record["customer_code"] = json!(code);
                        record["customer_name"] = json!(name);
                    }
                    // Only the records: the page's `total` is a count, not money.
                    decimal_text(record);
                }
            }
            Ok(out.into())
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
            let service = owner()?;
            let company = company(scope, input).map_err(|e| failure(e, "allocations"))?;
            let customer_id = input["customer_id"].as_i64();
            let currency_code = input["currency_code"].as_str();
            let as_of = match input.get("as_of").and_then(Value::as_str) {
                Some(s) if !s.trim().is_empty() => Some(
                    s.trim()
                        .parse::<Date>()
                        .map_err(|_| failure(invalid("as_of", "is invalid"), "allocations"))?,
                ),
                _ => None,
            };
            let summary = service
                .open_prepayment_summary_on(
                    client,
                    scope,
                    company,
                    customer_id,
                    currency_code,
                    as_of.map(|day| (day, i64::MAX)),
                )
                .await
                .map_err(|e| failure(e, "allocations"))?;
            let mut out = json!(summary);
            decimal_text(&mut out);
            Ok(out.into())
        })
    }
}

impl WritePrepayment {
    fn date_field(self) -> &'static str {
        match self {
            Self::Record => "deposit_date",
            Self::Allocate => "allocation_date",
            Self::Reverse | Self::ReverseAllocation => "reversal_date",
        }
    }

    fn failure(self, e: R) -> bilibi_agent_api::Error {
        let e = match e {
            R::Ledger(bilibi_finance_ledger::LedgerError::Invalid(mut es)) => {
                let date_field = self.date_field();
                for err in &mut es {
                    if err.field == "entry_date" {
                        err.field = date_field;
                    }
                }
                R::Ledger(bilibi_finance_ledger::LedgerError::Invalid(es))
            }
            other => other,
        };
        failure(e, "allocations")
    }

    fn summary(self) -> &'static str {
        match self {
            Self::Record => {
                "Record a customer prepayment deposit, posting cash against the customer deposit liability account."
            }
            Self::Reverse => {
                "Reverse an unallocated customer prepayment deposit and its owned ledger entry."
            }
            Self::Allocate => {
                "Allocate an open customer deposit to one or more issued invoices of the same customer and currency, realizing any foreign-exchange difference."
            }
            Self::ReverseAllocation => {
                "Reverse a customer deposit allocation and its owned ledger entry, restoring both the deposit and invoice balances."
            }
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
        let mut review = match self {
            Self::Record => {
                let p = service
                    .prepare_prepayment(client, scope, company, input)
                    .await?;
                let posting = service
                    .ledger
                    .preview_post_entry_on(client, scope, company, &p.entry, &p.options)
                    .await?;
                json!({
                    "company_id": company,
                    "summary": self.summary(),
                    "changes": {"after": p.after, "facts": p.facts},
                    "posting": posting,
                })
            }
            Self::Reverse => {
                let id = req_id(input, "prepayment_id")?;
                let p = service
                    .prepare_prepayment_reversal(client, scope, company, id, input)
                    .await?;
                let posting = service
                    .ledger
                    .preview_reverse_owned_entry_on(
                        client,
                        scope,
                        company,
                        p.before.ledger_entry_id,
                        &p.owner,
                        &p.reversal,
                    )
                    .await?;
                json!({
                    "company_id": company,
                    "summary": self.summary(),
                    "changes": {"before": p.before, "after": p.after},
                    "posting": posting,
                })
            }
            Self::Allocate => {
                let id = req_id(input, "prepayment_id")?;
                let p = service
                    .prepare_prepayment_allocation(client, scope, company, id, input)
                    .await?;
                let posting = service
                    .ledger
                    .preview_post_entry_on(client, scope, company, &p.entry, &p.options)
                    .await?;
                json!({
                    "company_id": company,
                    "summary": self.summary(),
                    "changes": {"after": p.after, "lines": p.lines, "facts": p.facts},
                    "posting": posting,
                })
            }
            Self::ReverseAllocation => {
                let id = req_id(input, "allocation_id")?;
                let p = service
                    .prepare_prepayment_allocation_reversal(client, scope, company, id, input)
                    .await?;
                let posting = service
                    .ledger
                    .preview_reverse_owned_entry_on(
                        client,
                        scope,
                        company,
                        p.before.ledger_entry_id,
                        &p.owner,
                        &p.reversal,
                    )
                    .await?;
                json!({
                    "company_id": company,
                    "summary": self.summary(),
                    "changes": {"before": p.before, "prepayment": p.prepayment, "after": p.after},
                    "posting": posting,
                })
            }
        };
        decimal_text(&mut review);
        Ok(review)
    }
}

impl WriteHandler for WritePrepayment {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        matches!(self, Self::Record).then_some(CreatedRecord {
            kind: "finance.receivables.prepayment",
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
            let service = owner()?;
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
            let mut out = match self {
                Self::Record => {
                    let record = service
                        .record_prepayment_on(tx, scope, company, input)
                        .await
                        .map_err(|e| self.failure(e))?;
                    let path = format!("{}/{}", crate::web::DEPOSITS, record.id);
                    json!({"record": record, "path": path})
                }
                Self::Reverse => {
                    let id = req_id(input, "prepayment_id").map_err(|e| self.failure(e))?;
                    let record = service
                        .reverse_prepayment_on(tx, scope, company, id, input)
                        .await
                        .map_err(|e| self.failure(e))?;
                    let path = format!("{}/{}", crate::web::DEPOSITS, record.id);
                    json!({"record": record, "path": path})
                }
                Self::Allocate => {
                    let id = req_id(input, "prepayment_id").map_err(|e| self.failure(e))?;
                    let (allocation, prepayment) = service
                        .allocate_prepayment_on(tx, scope, company, id, input)
                        .await
                        .map_err(|e| self.failure(e))?;
                    let path = format!("{}/{}", crate::web::DEPOSITS, prepayment.id);
                    json!({"record": allocation, "prepayment": prepayment, "path": path})
                }
                Self::ReverseAllocation => {
                    let id = req_id(input, "allocation_id").map_err(|e| self.failure(e))?;
                    let (allocation, prepayment) = service
                        .reverse_prepayment_allocation_on(tx, scope, company, id, input)
                        .await
                        .map_err(|e| self.failure(e))?;
                    let path = format!("{}/{}", crate::web::DEPOSITS, prepayment.id);
                    json!({"record": allocation, "prepayment": prepayment, "path": path})
                }
            };
            decimal_text(&mut out);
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
    schema["properties"]["customer_id"] = id_schema();
    schema["properties"]["currency_code"] = json!({"type": "string", "maxLength": 3});
    schema["properties"]["status"] = json!({"type": "string", "enum": ["open", "partially_allocated", "allocated", "reversed", "unallocated"]});
    schema["properties"]["names"] = json!({"type": "boolean", "description": "False leaves out customer_code and customer_name and answers faster. Default true."});
    schema
}

fn prep_open_summary_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [],
        "properties": {
            "company_id": id_schema(),
            "customer_id": id_schema(),
            "currency_code": {"type": "string", "maxLength": 3},
            "as_of": date_schema()
        }
    })
}

fn prep_record_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["customer_id", "deposit_date", "amount", "deposit_account_id"],
        "properties": {
            "company_id": id_schema(),
            "customer_id": id_schema(),
            "deposit_date": date_schema(),
            "amount": decimal_schema(),
            "currency_code": {"type": "string", "maxLength": 3},
            "exchange_rate": decimal_schema(),
            "rate_type": {"type": "string", "maxLength": 32},
            "deposit_account_id": id_schema(),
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
        key: "finance.receivables.prepayment.get",
        title: "Read a customer prepayment deposit",
        summary: "Reads one customer prepayment deposit, its open remaining balance, allocations and reversal.",
        keywords: &["deposit", "prepayment"],
        capability: VIEW,
        input: prep_get_schema,
        output: out_schema,
        handler: Handler::Read(&ReadPrepayment),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.receivables.prepayment.list",
        title: "List customer prepayment deposits",
        summary: "Find customer deposits by number, reference, currency or customer, newest first, one page at a time.",
        keywords: &["deposit", "prepayment"],
        capability: VIEW,
        input: prep_list_schema,
        output: out_schema,
        handler: Handler::Read(&ListPrepayments),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.receivables.prepayment.open_summary",
        title: "Summarize open customer deposits by party and currency",
        summary: "Returns open unallocated customer prepayment balances grouped by customer and transaction currency, plus functional totals.",
        keywords: &["deposit", "prepayment", "open"],
        capability: VIEW,
        input: prep_open_summary_schema,
        output: out_schema,
        handler: Handler::Read(&ReadOpenSummary),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.receivables.prepayment.record",
        title: "Record a customer prepayment deposit",
        summary: "Posts cash received from a customer against a customer-deposit liability account without an invoice, supporting book or foreign currencies.",
        keywords: &["deposit", "prepayment"],
        capability: POST_PAYMENTS,
        input: prep_record_schema,
        output: out_schema,
        handler: Handler::SafeWrite(&WritePrepayment::Record),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.receivables.prepayment.reverse",
        title: "Reverse a customer prepayment deposit",
        summary: "Reverses an unallocated customer prepayment deposit and its owned ledger entry.",
        keywords: &["deposit", "prepayment", "reverse"],
        capability: POST_PAYMENTS,
        input: prep_reverse_schema,
        output: out_schema,
        handler: Handler::SafeWrite(&WritePrepayment::Reverse),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.receivables.prepayment.allocate",
        title: "Allocate a customer deposit to invoices",
        summary: "Allocates part or all of an open customer prepayment deposit to one or more issued invoices of the same customer and currency, realizing FX differences on allocation.",
        keywords: &["deposit", "prepayment", "allocate"],
        capability: POST_PAYMENTS,
        input: prep_allocate_schema,
        output: out_schema,
        handler: Handler::SafeWrite(&WritePrepayment::Allocate),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.receivables.prepayment.allocation.reverse",
        title: "Reverse a customer deposit allocation",
        summary: "Reverses a customer prepayment allocation and its owned ledger entry, restoring both the deposit remaining balance and the allocated invoices.",
        keywords: &["deposit", "prepayment", "reverse"],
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
        "finance/receivables.prepayments",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions { operations: OPS, guides: &[] }
    )
}
