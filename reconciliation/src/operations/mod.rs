//! Agent operations for multi-currency Bank Reconciliation: bank account
//! setup, unmatched items, reconciliation previews/reads, and direct
//! statement-line postings (charges and interest) through `/api/v1` and `/mcp`.
//!
//! Every write previews on the handed `OperationClient` with a transaction-local
//! review fence and joins the plan's `MutationTransaction` on commit via the
//! module's `*_on` methods.
mod bank_accounts;
mod import;
mod reconciliation_ops;
mod reconciliation_writes;
mod statement_line;
mod unmatch;

use crate::{
    currency, FieldError, Reconciliation, ReconciliationError, Result, FINALISE_RECONCILIATIONS,
    IMPORT_STATEMENTS, MANAGE_BANK_ACCOUNTS, MANAGE_MATCHES, MANAGE_RECONCILIATIONS, MODULE,
    POST_STATEMENT_LINES, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Guide, Handler, Operation, OperationClient, DEFINITIONS,
};
use bilibi_company::WriteError;
use bilibi_database::Error;
use bilibi_finance_attachments::AttachmentError;
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

static OWNER: OnceLock<Arc<Reconciliation>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Reconciliation>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate reconciliation operations binding".into()))
}

pub(super) fn owner() -> Result<&'static Reconciliation> {
    OWNER
        .get()
        .map(Arc::as_ref)
        .ok_or_else(|| Error::Internal.into())
}

pub(super) fn company(scope: &Scope, input: &Value) -> Result<i64> {
    bilibi_finance_ledger::company_input::target(scope, input)
        .map_err(|_| ReconciliationError::InvalidOption)
}

pub(super) fn positive_id(input: &Value, field: &'static str) -> Result<i64> {
    input[field].as_i64().filter(|id| *id > 0).ok_or_else(|| {
        ReconciliationError::Invalid(vec![FieldError::new(field, "must be a positive integer")])
    })
}

pub(super) fn parse_optional_rate(input: &Value) -> Result<Option<Decimal>> {
    match &input["exchange_rate"] {
        Value::Null => Ok(None),
        Value::String(s) if s.trim().is_empty() => Ok(None),
        Value::String(s) => Ok(Some(currency::parse_rate_text(s, "exchange_rate")?)),
        _ => Err(ReconciliationError::Invalid(vec![FieldError::new(
            "exchange_rate",
            "must be a positive decimal, like 4.50",
        )])),
    }
}

pub(super) fn failure(error: ReconciliationError) -> bilibi_agent_api::Error {
    use bilibi_agent_api::Error as E;
    match error {
        ReconciliationError::Unauthorized => E::Forbidden,
        ReconciliationError::CompanyNotFound
        | ReconciliationError::BankAccountNotFound
        | ReconciliationError::StatementNotFound
        | ReconciliationError::StatementLineNotFound
        | ReconciliationError::MatchNotFound
        | ReconciliationError::ReconciliationNotFound => E::NotFound,
        ReconciliationError::LinesNotInBooks(count) => E::InvalidInput(BTreeMap::from([(
            "lines_not_in_books".into(),
            vec![ReconciliationError::LinesNotInBooks(count).to_string()],
        )])),
        ReconciliationError::Failed(e) => e.into(),
        ReconciliationError::Invalid(fields) => {
            let mut result = BTreeMap::new();
            for field in fields {
                result
                    .entry(field.field.to_owned())
                    .or_insert_with(Vec::new)
                    .push(field.message);
            }
            E::InvalidInput(result)
        }
        ReconciliationError::Attachment(AttachmentError::RequestKeyConflict) => {
            bilibi_agent_api::invalid(
                "request_key",
                "This request key was already used for a different pending upload; use a new request key or wait for it to expire.",
            )
        }
        ReconciliationError::Attachment(AttachmentError::TooManyStagedUploads) => {
            bilibi_agent_api::invalid(
                "content",
                "Too many pending uploads; commit an existing upload or wait for older ones to expire.",
            )
        }
        ReconciliationError::Attachment(AttachmentError::StagedStorageQuotaExceeded) => {
            bilibi_agent_api::invalid(
                "content",
                "Pending upload storage limit reached; commit an existing upload or wait for older ones to expire.",
            )
        }
        ReconciliationError::Attachment(AttachmentError::Invalid(fields)) => {
            let mut result = BTreeMap::new();
            for field in fields {
                result
                    .entry(field.field.to_owned())
                    .or_insert_with(Vec::new)
                    .push(field.message);
            }
            E::InvalidInput(result)
        }
        ReconciliationError::DuplicateLines(dups) => {
            let details: Vec<String> = dups
                .iter()
                .take(10)
                .map(|d| {
                    if d.statement_number == 0 {
                        format!(
                            "row {} duplicates line {} in the same batch",
                            d.row, d.statement_line_number
                        )
                    } else {
                        format!(
                            "row {} duplicates statement {} line {}",
                            d.row, d.statement_number, d.statement_line_number
                        )
                    }
                })
                .collect();
            E::InvalidInput(BTreeMap::from([(
                "duplicate_lines".into(),
                vec![format!("Duplicate statement lines: {}", details.join("; "))],
            )]))
        }
        ReconciliationError::InvalidLines(lines) => {
            let details: Vec<String> = lines
                .iter()
                .take(10)
                .map(|l| format!("row {}: {}", l.row, l.message))
                .collect();
            E::InvalidInput(BTreeMap::from([(
                "lines".into(),
                vec![format!("Unreadable rows: {}", details.join("; "))],
            )]))
        }
        other => E::InvalidInput(BTreeMap::from([("base".into(), vec![other.to_string()])])),
    }
}

pub(super) async fn authorize_op(
    c: &dyn OperationClient,
    s: &Scope,
    company_id: i64,
    capability: &str,
) -> Result<()> {
    bilibi_company::authorize_work_target(c, s, company_id, capability)
        .await
        .map(|_| ())
        .map_err(crate::refusal)
}

pub(super) async fn require_writable_op(
    c: &dyn OperationClient,
    s: &Scope,
    company_id: i64,
    lock: bool,
) -> Result<()> {
    bilibi_company::require_writable(c, s, company_id, lock)
        .await
        .map(|_| ())
        .map_err(|err| match err {
            WriteError::NotFound => ReconciliationError::CompanyNotFound,
            WriteError::Archived => ReconciliationError::CompanyArchived,
            WriteError::Access(e) => crate::refusal(e),
            WriteError::InUse | WriteError::Stale | WriteError::Invalid(_) => {
                ReconciliationError::Failed(Error::Internal)
            }
        })
}

pub(super) async fn fence(
    c: &dyn OperationClient,
    facts: &Value,
    consume: bool,
) -> bilibi_agent_api::Result<()> {
    let row = c
        .query_opt(
            "SELECT encode(sha256(convert_to($1,'UTF8')),'hex'),\
                    COALESCE(NULLIF(current_setting('finance.reconciliation_op_reviews',true),''),'[]')::jsonb",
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
        "SELECT set_config('finance.reconciliation_op_reviews',$1,true)",
        &[&json!(pending).to_string()],
    )
    .await?;
    Ok(())
}

fn output() -> Value {
    json!({"type": "object"})
}

fn company_schema() -> Value {
    json!({
        "type": "object",
        "required": [],
        "properties": { "company_id": { "type": "integer", "minimum": 1 } }
    })
}

fn bank_account_get_schema() -> Value {
    json!({
        "type": "object",
        "required": ["bank_account_id"],
        "properties": {
            "company_id": { "type": "integer", "minimum": 1 },
            "bank_account_id": { "type": "integer", "minimum": 1 }
        }
    })
}

pub(super) fn import_mapping_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "delimiter": { "type": "string" },
            "header_rows": { "type": "integer", "minimum": 0, "maximum": 20 },
            "date": column_schema(),
            "description": column_schema(),
            "reference": column_schema(),
            "amount": column_schema(),
            "debit": column_schema(),
            "credit": column_schema(),
            "balance": column_schema(),
            "date_format": { "type": "string" },
            "amount_sign": { "type": "string" },
            "decimal_separator": { "type": "string" }
        }
    })
}

fn column_schema() -> Value {
    json!({
        "type": "string",
        "nullable": true,
        "description": "Column header, or a 1-based position written as digits; null leaves an optional column unmapped."
    })
}

fn bank_account_create_schema() -> Value {
    json!({
        "type": "object",
        "required": ["name", "ledger_account_id"],
        "properties": {
            "company_id": { "type": "integer", "minimum": 1 },
            "name": { "type": "string", "maxLength": 200 },
            "ledger_account_id": { "type": "integer", "minimum": 1 },
            "currency_code": { "type": "string", "maxLength": 3 },
            "charges_account_id": { "type": "integer", "minimum": 1, "nullable": true },
            "interest_account_id": { "type": "integer", "minimum": 1, "nullable": true },
            "match_window_days": { "type": "integer", "minimum": 0, "maximum": 90 },
            "import_mapping": import_mapping_schema(),
            "active": { "type": "boolean" },
            "reason": { "type": "string", "maxLength": 500 }
        }
    })
}

fn bank_account_update_schema() -> Value {
    json!({
        "type": "object",
        "required": ["bank_account_id"],
        "properties": {
            "company_id": { "type": "integer", "minimum": 1 },
            "bank_account_id": { "type": "integer", "minimum": 1 },
            "name": { "type": "string", "maxLength": 200 },
            "currency_code": { "type": "string", "maxLength": 3 },
            "charges_account_id": { "type": "integer", "minimum": 1, "nullable": true },
            "interest_account_id": { "type": "integer", "minimum": 1, "nullable": true },
            "match_window_days": { "type": "integer", "minimum": 0, "maximum": 90 },
            "import_mapping": import_mapping_schema(),
            "active": { "type": "boolean" },
            "reason": { "type": "string", "maxLength": 500 }
        }
    })
}

fn unmatched_schema() -> Value {
    json!({
        "type": "object",
        "required": ["bank_account_id"],
        "properties": {
            "company_id": { "type": "integer", "minimum": 1 },
            "bank_account_id": { "type": "integer", "minimum": 1 },
            "to": { "type": "string", "format": "date" }
        }
    })
}

fn reconciliation_preview_schema() -> Value {
    json!({
        "type": "object",
        "required": ["bank_account_id", "end_date", "statement_balance"],
        "properties": {
            "company_id": { "type": "integer", "minimum": 1 },
            "bank_account_id": { "type": "integer", "minimum": 1 },
            "end_date": { "type": "string", "format": "date" },
            "statement_balance": { "type": "string" }
        }
    })
}

fn reconciliation_get_schema() -> Value {
    json!({
        "type": "object",
        "required": ["reconciliation_id"],
        "properties": {
            "company_id": { "type": "integer", "minimum": 1 },
            "reconciliation_id": { "type": "integer", "minimum": 1 }
        }
    })
}

fn statement_line_post_schema() -> Value {
    json!({
        "type": "object",
        "required": ["statement_line_id", "kind"],
        "properties": {
            "company_id": { "type": "integer", "minimum": 1 },
            "statement_line_id": { "type": "integer", "minimum": 1 },
            "kind": { "type": "string", "enum": ["charge", "interest"] },
            "description": { "type": "string", "maxLength": 500 },
            "exchange_rate": { "type": "string", "nullable": true }
        }
    })
}

inventory::submit! { Contribution::new(
    DEFINITIONS,
    "finance/reconciliation.operations",
    Provenance { module: MODULE, source: file!(), line: line!() },
    &Definitions {
        operations: &[
            Operation {
                key: "finance.reconciliation.bank_account.list",
                title: "List bank accounts",
                summary: "List the company's bank accounts with their currencies and linked ledger accounts.",
                keywords: &["bank", "reconciliation", "currency"],
                capability: VIEW,
                input: company_schema,
                output,
                handler: Handler::Read(&bank_accounts::ListBankAccounts),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.bank_account.get",
                title: "Get bank account",
                summary: "Read one bank account and whether its currency is locked by activity.",
                keywords: &["bank", "reconciliation", "currency"],
                capability: VIEW,
                input: bank_account_get_schema,
                output,
                handler: Handler::Read(&bank_accounts::GetBankAccount),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.bank_account.create",
                title: "Create bank account",
                summary: "Add a bank account in book or foreign currency mapped to an asset ledger account.",
                keywords: &["bank", "reconciliation", "currency"],
                capability: MANAGE_BANK_ACCOUNTS,
                input: bank_account_create_schema,
                output,
                handler: Handler::SafeWrite(&bank_accounts::CreateBankAccount),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.bank_account.update",
                title: "Update bank account",
                summary: "Update a bank account's name, counter accounts, match window, active state, or currency before activity.",
                keywords: &["bank", "reconciliation", "currency"],
                capability: MANAGE_BANK_ACCOUNTS,
                input: bank_account_update_schema,
                output,
                handler: Handler::SafeWrite(&bank_accounts::UpdateBankAccount),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.unmatched.list",
                title: "List unmatched bank items",
                summary: "Read unmatched statement lines, ledger entries and opening items. suggestions pairs a line with the one entry inside the match window that shares its reference and amount, or with the same amount inside that window. group_suggestions lists the entries inside the window that sum to one line. Record either with match.create.",
                keywords: &["bank", "reconciliation", "matching"],
                capability: VIEW,
                input: unmatched_schema,
                output,
                handler: Handler::Read(&reconciliation_ops::ListUnmatched),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.reconciliation.preview",
                title: "Preview bank reconciliation",
                summary: "Compute transaction-currency and functional-currency reconciliation figures as of an end date.",
                keywords: &["bank", "reconciliation", "currency"],
                capability: VIEW,
                input: reconciliation_preview_schema,
                output,
                handler: Handler::Read(&reconciliation_ops::PreviewReconciliation),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.reconciliation.get",
                title: "Get bank reconciliation",
                summary: "Read a bank reconciliation with its transaction-currency and functional-currency figures and items.",
                keywords: &["bank", "reconciliation", "currency"],
                capability: VIEW,
                input: reconciliation_get_schema,
                output,
                handler: Handler::Read(&reconciliation_ops::GetReconciliation),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.match.list",
                title: "List standing bank matches",
                summary: "Find standing matches for a bank account. Use the match ID to undo a match. Matches with opening items use the opening unmatch operation.",
                keywords: &["bank", "reconciliation", "match", "unmatch"],
                capability: VIEW,
                input: unmatch::list_schema,
                output,
                handler: Handler::Read(&unmatch::ListStanding),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.match.create",
                title: "Match statement lines with ledger entries",
                summary: "Match unmatched statement lines and ledger entries of equal net amount in the bank account's currency.",
                keywords: &["bank", "reconciliation", "match"],
                capability: MANAGE_MATCHES,
                input: reconciliation_writes::match_create_schema,
                output,
                handler: Handler::SafeWrite(&reconciliation_writes::CreateMatch),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.match.unmatch",
                title: "Unmatch a bank statement line",
                summary: "Unmatch a standing match with a reason. A match a finalised reconciliation counted is kept.",
                keywords: &["bank", "reconciliation", "match"],
                capability: MANAGE_MATCHES,
                input: unmatch::schema,
                output,
                handler: Handler::SafeWrite(&unmatch::Unmatch),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.reconciliation.open",
                title: "Open a bank reconciliation",
                summary: "Open a bank reconciliation as of a statement end date with its closing statement balance.",
                keywords: &["bank", "reconciliation", "open"],
                capability: MANAGE_RECONCILIATIONS,
                input: reconciliation_writes::reconciliation_open_schema,
                output,
                handler: Handler::SafeWrite(&reconciliation_writes::OpenReconciliation),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.reconciliation.finalise",
                title: "Finalise a bank reconciliation",
                summary: "Finalise an open bank reconciliation once its difference is zero, recording a reason if statement lines are not yet in the books.",
                keywords: &["bank", "reconciliation", "finalise"],
                capability: FINALISE_RECONCILIATIONS,
                input: reconciliation_writes::reconciliation_finalise_schema,
                output,
                handler: Handler::SafeWrite(&reconciliation_writes::FinaliseReconciliation),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.reconciliation.abandon",
                title: "Abandon a bank reconciliation",
                summary: "Abandon an open bank reconciliation with a required reason.",
                keywords: &["bank", "reconciliation", "abandon"],
                capability: MANAGE_RECONCILIATIONS,
                input: reconciliation_writes::reconciliation_abandon_schema,
                output,
                handler: Handler::SafeWrite(&reconciliation_writes::AbandonReconciliation),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.statement.import",
                title: "Import a bank statement",
                summary: "Preview and import bank statement lines from structured tabular rows or an uploaded CSV, OFX, or PDF statement file.",
                keywords: &["bank", "reconciliation", "statement", "import", "csv", "ofx", "pdf"],
                capability: IMPORT_STATEMENTS,
                input: import::statement_import_schema,
                output,
                handler: Handler::SafeWrite(&import::ImportStatement),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.statement_line.create",
                title: "Add a bank statement line",
                summary: "Add one statement line onto an existing unfinalised rows-mode bank statement within its period.",
                keywords: &["bank", "reconciliation", "statement", "line", "create"],
                capability: IMPORT_STATEMENTS,
                input: statement_line::statement_line_create_schema,
                output,
                handler: Handler::SafeWrite(&statement_line::CreateStatementLine),
                channels: Channels::Every,
                step_up: &[],
            },
            Operation {
                key: "finance.reconciliation.statement_line.post",
                title: "Post bank charge or interest",
                summary: "Post an unmatched statement line as a bank charge or interest with spot or explicit exchange rate and match it.",
                keywords: &["bank", "reconciliation", "charge", "interest", "currency"],
                capability: POST_STATEMENT_LINES,
                input: statement_line_post_schema,
                output,
                handler: Handler::SafeWrite(&reconciliation_ops::PostStatementLine),
                channels: Channels::Every,
                step_up: &[],
            },
        ],
        guides: &[Guide {
            key: "finance.reconciliation",
            title: "Bank reconciliation statements, matching and closing",
            summary: "Import bank statements (tabular rows, CSV, OFX, PDF), add edge-case statement lines, match ledger entries, post bank charges or interest, and finalise reconciliations.",
            keywords: &["bank", "reconciliation", "statement", "import", "matching"],
            capability: VIEW,
            body: include_str!("../../guide.md"),
        }],
    },
) }
