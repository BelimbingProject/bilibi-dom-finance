//! Shared browser and AI Connect write operations for Payroll posting.
use crate::{
    authorize, ledger_error, posting::Document, reason, source, MappingChange, Payroll,
    PayrollError, Posting, Result, SettingsChange, MANAGE_SETTINGS, MODULE, POST_POSTINGS, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
    DEFINITIONS,
};
use bilibi_company::{require_writable, WriteError};
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::{FieldError, LedgerError};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

static OWNER: OnceLock<Arc<Payroll>> = OnceLock::new();

pub(super) fn bind(owner: Arc<Payroll>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate payroll operation binding".into()))
}

fn owner() -> bilibi_agent_api::Result<&'static Payroll> {
    OWNER.get().map(Arc::as_ref).ok_or(Error::Internal.into())
}

fn sql<'a>(
    client: &'a dyn OperationClient,
) -> bilibi_agent_api::Result<&'a tokio_postgres::Transaction<'a>> {
    client
        .transaction()
        .ok_or_else(|| bilibi_agent_api::Error::from(Error::Internal))
}

fn failure(error: PayrollError) -> bilibi_agent_api::Error {
    use bilibi_agent_api::Error as E;
    match error {
        PayrollError::Unauthorized | PayrollError::Ledger(LedgerError::Unauthorized) => {
            E::Forbidden
        }
        PayrollError::CompanyNotFound
        | PayrollError::SourceNotFound
        | PayrollError::PostingNotFound
        | PayrollError::Ledger(
            LedgerError::CompanyNotFound
            | LedgerError::AccountNotFound
            | LedgerError::EntryNotFound,
        ) => E::NotFound,
        PayrollError::Invalid(errors) | PayrollError::Ledger(LedgerError::Invalid(errors)) => {
            let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for e in errors {
                fields.entry(e.field.into()).or_default().push(e.message);
            }
            E::InvalidInput(fields)
        }
        PayrollError::Failed(e) | PayrollError::Ledger(LedgerError::Failed(e)) => e.into(),
        other => E::InvalidInput(BTreeMap::from([("base".into(), vec![other.to_string()])])),
    }
}

fn invalid(field: &'static str, message: impl Into<String>) -> PayrollError {
    PayrollError::Invalid(vec![FieldError::new(field, message)])
}

fn write_refusal(error: WriteError) -> PayrollError {
    match error {
        WriteError::Archived => PayrollError::CompanyArchived,
        WriteError::NotFound => PayrollError::CompanyNotFound,
        WriteError::Access(Error::Forbidden | Error::Unauthorized) => PayrollError::Unauthorized,
        WriteError::Access(other) => PayrollError::Failed(other),
        WriteError::Invalid(errors) => PayrollError::Invalid(
            errors
                .into_iter()
                .map(|e| FieldError::new("base", format!("{} {}", e.field, e.message)))
                .collect(),
        ),
        WriteError::InUse => PayrollError::Failed(Error::Conflict),
        WriteError::Stale => PayrollError::Failed(Error::Conflict),
    }
}

fn id(input: &Value, key: &'static str) -> Result<i64> {
    input[key]
        .as_i64()
        .filter(|v| *v > 0)
        .ok_or_else(|| invalid(key, "is invalid"))
}

fn company(scope: &Scope, input: &Value) -> Result<i64> {
    bilibi_finance_ledger::company_input::target(scope, input)
        .map_err(|_| invalid("company_id", "is invalid"))
}

fn optional_id(input: &Value, key: &'static str) -> Result<Option<i64>> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| invalid(key, "is invalid")),
    }
}

fn text<'a>(input: &'a Value, key: &'static str) -> Result<&'a str> {
    input[key]
        .as_str()
        .ok_or_else(|| invalid(key, "can't be blank"))
}

fn optional_text(input: &Value, key: &'static str) -> Result<Option<String>> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| invalid(key, "is invalid")),
    }
}

fn optional_date(input: &Value, key: &'static str) -> Result<Option<Date>> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::String(s)) => s
            .trim()
            .parse()
            .map(Some)
            .map_err(|_| invalid(key, "is invalid")),
        _ => Err(invalid(key, "is invalid")),
    }
}

async fn fence(
    client: &dyn OperationClient,
    operation: &str,
    input: &Value,
    review: &Value,
    consume: bool,
) -> bilibi_agent_api::Result<()> {
    let facts = json!({"operation": operation, "input": input, "review": review}).to_string();
    let row = client
        .query_opt(
            "SELECT encode(sha256(convert_to($1,'UTF8')),'hex'), COALESCE(NULLIF(current_setting('finance.payroll_reviews',true),''),'[]')::jsonb",
            &[&facts],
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
            "SELECT set_config('finance.payroll_reviews',$1,true)",
            &[&json!(pending).to_string()],
        )
        .await?;
    Ok(())
}

async fn can_read_view(
    tx_sql: &tokio_postgres::Transaction<'_>,
    scope: &Scope,
    company: i64,
) -> bilibi_agent_api::Result<bool> {
    match authorize(tx_sql, scope, company, VIEW).await {
        Ok(()) => Ok(true),
        Err(PayrollError::Unauthorized) => Ok(false),
        Err(error) => Err(failure(error)),
    }
}

fn hide_ledger_error(error: LedgerError, not_found: PayrollError, can_read: bool) -> PayrollError {
    if can_read {
        return ledger_error(error);
    }
    match error {
        LedgerError::Unauthorized => PayrollError::Unauthorized,
        LedgerError::CompanyNotFound => PayrollError::CompanyNotFound,
        LedgerError::Failed(e) => PayrollError::Failed(e),
        _ => not_found,
    }
}

fn hide_payroll_error(
    error: PayrollError,
    not_found: PayrollError,
    can_read: bool,
) -> PayrollError {
    if can_read {
        return error;
    }
    match error {
        PayrollError::Unauthorized
        | PayrollError::CompanyNotFound
        | PayrollError::Failed(_)
        | PayrollError::Ledger(
            LedgerError::Unauthorized | LedgerError::CompanyNotFound | LedgerError::Failed(_),
        ) => error,
        _ => not_found,
    }
}

fn redact_ledger_preview(mut ledger: Value) -> Value {
    if let Some(bookkeeping) = ledger.get_mut("bookkeeping").and_then(Value::as_object_mut) {
        bookkeeping.remove("changed_by_user_id");
        bookkeeping.remove("changed_by_impersonator_id");
    }
    if let Some(original) = ledger.get_mut("original").and_then(Value::as_object_mut) {
        original.remove("posted_by_user_id");
        original.remove("posted_by_impersonator_id");
    }
    ledger
}

fn posting_view(p: &Posting) -> Value {
    let mut out = json!({
        "id": p.id,
        "source_kind": p.source_kind,
        "claim_posting_id": p.claim_posting_id,
        "source_id": p.source_id,
        "source_reference": p.source_reference,
        "entry_id": p.entry_id,
        "entry_number": p.entry_number,
        "entry_date": p.entry_date,
        "total": p.total,
        "currency_code": p.currency_code,
        "posted_at": p.posted_at,
    });
    if let Some(r) = &p.reversal {
        out["reversal"] = json!({
            "entry_id": r.entry_id,
            "entry_number": r.entry_number,
            "entry_date": r.entry_date,
            "reason": r.reason,
            "reversed_at": r.reversed_at,
        });
    }
    out
}

fn parse_settings_change(input: &Value) -> Result<SettingsChange> {
    Ok(SettingsChange {
        net_pay_account_id: optional_id(input, "net_pay_account_id")?,
        claims_payable_account_id: optional_id(input, "claims_payable_account_id")?,
        reason: optional_text(input, "reason")?,
    })
}

fn parse_mapping_change(input: &Value) -> Result<MappingChange> {
    Ok(MappingChange {
        kind: text(input, "kind")?.to_owned(),
        code: text(input, "code")?.to_owned(),
        direction: text(input, "direction")?.to_owned(),
        expense_account_id: optional_id(input, "expense_account_id")?,
        liability_account_id: optional_id(input, "liability_account_id")?,
        reason: optional_text(input, "reason")?,
    })
}

mod posting;
mod settings;
mod settlement;

use posting::{ReversePosting, SourcePost};
use settings::{SaveMapping, SetSettings};
fn object(required: &[&str], properties: Value) -> Value {
    // company_id defaults to the connection's work company, so it is offered
    // but never required.
    let required: Vec<_> = required
        .iter()
        .copied()
        .filter(|field| *field != "company_id")
        .collect();
    json!({"type": "object", "required": required, "additionalProperties": false, "properties": properties})
}
fn identifier() -> Value {
    json!({"type": "integer", "minimum": 1})
}
fn string(max: usize) -> Value {
    json!({"type": "string", "maxLength": max})
}
fn settings_input() -> Value {
    object(
        &["company_id"],
        json!({
            "company_id": identifier(),
            "net_pay_account_id": identifier(),
            "claims_payable_account_id": identifier(),
            "reason": {"type": "string", "maxLength": 500},
        }),
    )
}
fn mapping_input() -> Value {
    object(
        &["company_id", "kind", "code", "direction"],
        json!({
            "company_id": identifier(),
            "kind": {"type": "string", "enum": ["component", "claim_category"]},
            "code": string(60),
            "direction": {"type": "string", "enum": ["earning", "deduction", "employer", "claim"]},
            "expense_account_id": identifier(),
            "liability_account_id": identifier(),
            "reason": {"type": "string", "maxLength": 500},
        }),
    )
}
fn run_post_input() -> Value {
    object(
        &["company_id", "run_id"],
        json!({"company_id": identifier(), "run_id": identifier()}),
    )
}
fn claim_post_input() -> Value {
    object(
        &["company_id", "claim_id"],
        json!({"company_id": identifier(), "claim_id": identifier()}),
    )
}
fn reverse_input() -> Value {
    object(
        &["company_id", "posting_id", "reason"],
        json!({
            "company_id": identifier(),
            "posting_id": identifier(),
            "reason": string(500),
            "entry_date": {"type": "string", "format": "date"},
        }),
    )
}
fn output() -> Value {
    json!({"type": "object", "description": "Payroll settings, component/category mapping, or posted/reversed summary without internal actor identifiers."})
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/payroll.operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation {
            key: "finance.payroll.settings.set",
            title: "Set payroll posting accounts",
            summary: "Set the company's net pay and claims payable liability accounts. Requires ledger view.",
            keywords: &["payroll", "settings", "accounts"],
            capability: MANAGE_SETTINGS,
            input: settings_input,
            output,
            handler: Handler::SafeWrite(&SetSettings),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.payroll.mapping.save",
            title: "Save a payroll posting mapping",
            summary: "Upsert the expense and liability accounts for a payroll component or claim category. Requires ledger view.",
            keywords: &["payroll", "mapping", "component", "claim"],
            capability: MANAGE_SETTINGS,
            input: mapping_input,
            output,
            handler: Handler::SafeWrite(&SaveMapping),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.payroll.run.post",
            title: "Post a payroll run to the ledger",
            summary: "Post an approved payroll run from People to the ledger and record its posting event.",
            keywords: &["payroll", "run", "post", "journal"],
            capability: POST_POSTINGS,
            input: run_post_input,
            output,
            handler: Handler::SafeWrite(&SourcePost::Run),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.payroll.claim.post",
            title: "Post a staff claim to the ledger",
            summary: "Post an approved staff claim from People to the ledger and record its posting event. If no expense account fits the claim's category, propose finance.ledger.account.create (code, name, type, group) in its own review, then save its mapping with finance.payroll.mapping.save and post.",
            keywords: &["payroll", "claim", "post", "journal"],
            capability: POST_POSTINGS,
            input: claim_post_input,
            output,
            handler: Handler::SafeWrite(&SourcePost::Claim),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key:"finance.payroll.claim.settlement_options",
            title:"Find a staff claim payment",
            summary:"Read the payment date, reference, available accounts and matching journals for a reimbursed claim.",
            keywords:&["claim","settlement","reimbursement"],
            capability:POST_POSTINGS,input:claim_post_input,output,
            handler:Handler::Read(&settlement::Options),channels:Channels::Every,step_up:&[],
        },
        Operation {
            key:"finance.payroll.claim.settle",
            title:"Record a staff claim settlement",
            summary:"Clear a reimbursed claim without sending money. Use entry_id alone to link a matching journal, or account_id with optional entry_date and reference to post a new one.",
            keywords:&["claim","settlement","reimbursement"],
            capability:POST_POSTINGS,input:settlement::input,output,
            handler:Handler::SafeWrite(&settlement::Settle),channels:Channels::Every,step_up:&[],
        },
        Operation {
            key: "finance.payroll.posting.reverse",
            title: "Reverse a payroll posting",
            summary: "Reverse a recorded payroll or claim posting in the ledger with a reason and optional entry date.",
            keywords: &["payroll", "reverse", "journal"],
            capability: POST_POSTINGS,
            input: reverse_input,
            output,
            handler: Handler::SafeWrite(&ReversePosting),
            channels: Channels::Every,
            step_up: &[],
        },
    ],
    guides: &[],
}) }
