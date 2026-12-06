//! Reviewed agent and HTTP operations for contra settlements
//! (`finance.ledger.contra.*`).
use super::{ContraQuery, NewContra, ReverseContra};
use crate::{
    agent_operations::{fence, invalid as map_error},
    invalid, join, Ledger, LedgerError, Result, MODULE, POST_ENTRIES, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, ReadHandler,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Ledger>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Ledger>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate ledger contra operations binding".into()))
}

fn owner() -> bilibi_agent_api::Result<&'static Ledger> {
    OWNER.get().map(Arc::as_ref).ok_or(Error::Internal.into())
}

fn req_id(input: &Value, field: &'static str) -> Result<i64> {
    input[field]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid(field, "must identify a record"))
}

fn req_date(input: &Value, field: &'static str) -> Result<Date> {
    input[field]
        .as_str()
        .ok_or_else(|| invalid(field, "is required"))?
        .trim()
        .parse()
        .map_err(|_| invalid(field, "must be YYYY-MM-DD"))
}

fn req_text(input: &Value, field: &'static str) -> Result<String> {
    input[field]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| invalid(field, "is required"))
}

fn opt_text(input: &Value, field: &str) -> Option<String> {
    input[field]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn remap_entry_date(error: LedgerError, field: &'static str) -> LedgerError {
    match error {
        LedgerError::Invalid(mut errors) => {
            for e in &mut errors {
                if e.field == "entry_date" {
                    e.field = field;
                }
            }
            LedgerError::Invalid(errors)
        }
        other => other,
    }
}

#[derive(Clone, Copy)]
enum Read {
    Context,
    List,
    Get,
}

impl ReadHandler for Read {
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
            let ledger = owner()?;
            let company = req_id(input, "company_id").map_err(map_error)?;
            let out = match self {
                Self::Context => {
                    let party = match (opt_text(input, "party_kind"), input["party_id"].as_i64()) {
                        (Some(kind), Some(id)) if id > 0 => Some((kind, id)),
                        (None, None) => None,
                        _ => {
                            return Err(map_error(invalid(
                                "party_id",
                                "supply both party_kind and party_id, or omit both",
                            )));
                        }
                    };
                    let ctx = ledger
                        .contra_context_on(
                            client,
                            scope,
                            company,
                            party.as_ref().map(|(k, id)| (k.as_str(), *id)),
                        )
                        .await
                        .map_err(map_error)?;
                    json!(ctx)
                }
                Self::List => {
                    let limit = input["page_size"].as_i64().unwrap_or(100).clamp(1, 100);
                    let query = ContraQuery {
                        party_kind: opt_text(input, "party_kind"),
                        party_id: input["party_id"].as_i64().filter(|id| *id > 0),
                        status: opt_text(input, "status"),
                        after: input["after"].as_i64().filter(|id| *id > 0),
                        limit: Some(limit + 1),
                    };
                    let mut rows = ledger
                        .list_contras_on(client, scope, company, &query)
                        .await
                        .map_err(map_error)?;
                    let more = rows.len() > limit as usize;
                    rows.truncate(limit as usize);
                    let next = more.then(|| rows.last().map(|r| r.id)).flatten();
                    json!({"records": rows, "next_after": next})
                }
                Self::Get => {
                    let contra_id = req_id(input, "contra_id").map_err(map_error)?;
                    let record = ledger
                        .get_contra_on(client, scope, company, contra_id)
                        .await
                        .map_err(map_error)?;
                    json!(record)
                }
            };
            Ok(out.into())
        })
    }
}

#[derive(Clone, Copy)]
enum Write {
    Post,
    Reverse,
}

impl Write {
    fn date_field(self) -> &'static str {
        match self {
            Self::Post => "contra_date",
            Self::Reverse => "reversal_date",
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::Post => {
                "Offset an open customer invoice against an open supplier bill of the same Core party and currency in one ledger posting."
            }
            Self::Reverse => {
                "Reverse a contra settlement and its owned ledger entry, restoring both the invoice and bill balances together."
            }
        }
    }

    async fn review(
        self,
        client: &dyn OperationClient,
        scope: &Scope,
        input: &Value,
    ) -> Result<Value> {
        let ledger = owner().map_err(|_| Error::Internal)?;
        let company = req_id(input, "company_id")?;
        match self {
            Self::Post => {
                let parsed = NewContra {
                    party_kind: opt_text(input, "party_kind"),
                    party_id: input["party_id"].as_i64().filter(|n| *n > 0),
                    receivable_document_id: req_id(input, "receivable_document_id")?,
                    payable_document_id: req_id(input, "payable_document_id")?,
                    contra_date: req_date(input, "contra_date")?,
                    amount: req_text(input, "amount")?,
                    reference: opt_text(input, "reference"),
                    description: opt_text(input, "description"),
                };
                let prepared = ledger
                    .prepare_contra(client, scope, company, &parsed)
                    .await
                    .map_err(|e| remap_entry_date(e, self.date_field()))?;
                let posting = ledger
                    .preview_post_entry_on(
                        client,
                        scope,
                        company,
                        &prepared.entry,
                        &prepared.options,
                    )
                    .await
                    .map_err(|e| remap_entry_date(e, self.date_field()))?;
                Ok(json!({
                    "company_id": company,
                    "summary": self.summary(),
                    "changes": {"after": prepared.facts, "posting": posting.clone()},
                    "posting": posting,
                }))
            }
            Self::Reverse => {
                let parsed = ReverseContra {
                    contra_id: req_id(input, "contra_id")?,
                    reversal_date: req_date(input, "reversal_date")?,
                    reason: req_text(input, "reason")?,
                };
                let prepared = ledger
                    .prepare_reverse_contra(client, scope, company, &parsed)
                    .await
                    .map_err(|e| remap_entry_date(e, self.date_field()))?;
                let posting = ledger
                    .preview_reverse_owned_entry_on(
                        client,
                        scope,
                        company,
                        prepared.before.ledger_entry_id,
                        &prepared.owner,
                        &prepared.reversal,
                    )
                    .await
                    .map_err(|e| remap_entry_date(e, self.date_field()))?;
                Ok(json!({
                    "company_id": company,
                    "summary": self.summary(),
                    "changes": {
                        "before": prepared.before,
                        "after": {
                            "contra_id": parsed.contra_id,
                            "reversal_date": parsed.reversal_date.to_string(),
                            "reason": prepared.reason,
                        },
                        "posting": posting.clone(),
                    },
                    "posting": posting,
                }))
            }
        }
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
            let review = self.review(client, scope, input).await.map_err(map_error)?;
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
            let ledger = owner()?;
            let company = req_id(input, "company_id").map_err(map_error)?;
            join(tx, scope, company, POST_ENTRIES)
                .await
                .map_err(map_error)?;
            let review = self
                .review(tx.sql(), scope, input)
                .await
                .map_err(map_error)?;
            fence(
                tx.sql(),
                &json!({"action": self.summary(), "input": input, "review": review}),
                true,
            )
            .await?;
            let record = match self {
                Self::Post => {
                    let parsed = NewContra {
                        party_kind: opt_text(input, "party_kind"),
                        party_id: input["party_id"].as_i64().filter(|n| *n > 0),
                        receivable_document_id: req_id(input, "receivable_document_id")
                            .map_err(map_error)?,
                        payable_document_id: req_id(input, "payable_document_id")
                            .map_err(map_error)?,
                        contra_date: req_date(input, "contra_date").map_err(map_error)?,
                        amount: req_text(input, "amount").map_err(map_error)?,
                        reference: opt_text(input, "reference"),
                        description: opt_text(input, "description"),
                    };
                    ledger
                        .post_contra_on(tx, scope, company, &parsed)
                        .await
                        .map_err(|e| map_error(remap_entry_date(e, self.date_field())))?
                }
                Self::Reverse => {
                    let parsed = ReverseContra {
                        contra_id: req_id(input, "contra_id").map_err(map_error)?,
                        reversal_date: req_date(input, "reversal_date").map_err(map_error)?,
                        reason: req_text(input, "reason").map_err(map_error)?,
                    };
                    ledger
                        .reverse_contra_on(tx, scope, company, &parsed)
                        .await
                        .map_err(|e| map_error(remap_entry_date(e, self.date_field())))?
                }
            };
            let path = format!("/finance/ledger/contras/{}", record.id);
            Ok(json!({"record": record, "path": path}).into())
        })
    }
}

fn id_prop() -> Value {
    json!({"type": "integer", "minimum": 1})
}

fn context_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["company_id"],
        "properties": {
            "company_id": id_prop(),
            "party_kind": {"type": "string", "enum": ["company", "person"]},
            "party_id": id_prop(),
        }
    })
}

fn list_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["company_id"],
        "properties": {
            "company_id": id_prop(),
            "party_kind": {"type": "string", "enum": ["company", "person"]},
            "party_id": id_prop(),
            "status": {"type": "string", "enum": ["all", "posted", "reversed"]},
            "after": id_prop(),
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100},
        }
    })
}

fn get_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["company_id", "contra_id"],
        "properties": {
            "company_id": id_prop(),
            "contra_id": id_prop(),
        }
    })
}

fn post_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["company_id", "receivable_document_id", "payable_document_id", "contra_date", "amount"],
        "properties": {
            "company_id": id_prop(),
            "party_kind": {"type": "string", "enum": ["company", "person"]},
            "party_id": id_prop(),
            "receivable_document_id": id_prop(),
            "payable_document_id": id_prop(),
            "contra_date": {"type": "string", "format": "date"},
            "amount": {"type": "string", "maxLength": 32},
            "reference": {"type": "string", "maxLength": 100},
            "description": {"type": "string", "maxLength": 500},
        }
    })
}

fn reverse_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["company_id", "contra_id", "reversal_date", "reason"],
        "properties": {
            "company_id": id_prop(),
            "contra_id": id_prop(),
            "reversal_date": {"type": "string", "format": "date"},
            "reason": {"type": "string", "maxLength": 500},
        }
    })
}

fn output_schema() -> Value {
    json!({"type": "object"})
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "finance/ledger.contra",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions {
            operations: &[
                Operation {
                    key: "finance.ledger.contra.context",
                    title: "Read contra settlement context",
                    summary: "List Core parties with both open customer invoices and open supplier bills, and inspect open items for a chosen party.",
                    keywords: &["contra", "offset", "netting"],
                    capability: VIEW,
                    input: context_schema,
                    output: output_schema,
                    handler: Handler::Read(&Read::Context),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.contra.list",
                    title: "List contra settlements",
                    summary: "List contra settlements for the current company by ID, optionally filtered by party or status.",
                    keywords: &["contra", "offset", "netting"],
                    capability: VIEW,
                    input: list_schema,
                    output: output_schema,
                    handler: Handler::Read(&Read::List),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.contra.get",
                    title: "Read a contra settlement",
                    summary: "Read a contra settlement, its linked invoice and bill, posted ledger entry and optional reversal.",
                    keywords: &["contra", "offset", "netting"],
                    capability: VIEW,
                    input: get_schema,
                    output: output_schema,
                    handler: Handler::Read(&Read::Get),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.contra.post",
                    title: "Post a contra settlement",
                    summary: "Offset an open receivable invoice against an open payable bill for the same Core party and currency in one ledger entry.",
                    keywords: &["contra", "offset", "netting"],
                    capability: POST_ENTRIES,
                    input: post_schema,
                    output: output_schema,
                    handler: Handler::SafeWrite(&Write::Post),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.contra.reverse",
                    title: "Reverse a contra settlement",
                    summary: "Reverse a contra settlement and its owned ledger entry, restoring both invoice and bill open balances atomically.",
                    keywords: &["contra", "reverse", "offset"],
                    capability: POST_ENTRIES,
                    input: reverse_schema,
                    output: output_schema,
                    handler: Handler::SafeWrite(&Write::Reverse),
                    channels: Channels::Every,
                    step_up: &[],
                },
            ],
            guides: &[bilibi_agent_api::Guide {
                key: "finance.ledger.contra",
                title: "Contra settlements",
                summary: "Offset an open receivable invoice against an open payable bill for the same Core party and currency, and reverse atomically.",
                keywords: &["contra", "offset", "netting"],
                capability: VIEW,
                body: include_str!("../../contra-guide.md"),
            }],
        }
    )
}
