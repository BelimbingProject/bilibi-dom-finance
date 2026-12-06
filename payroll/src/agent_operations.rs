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

struct SetSettings;

impl WriteHandler for SetSettings {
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
            let change = parse_settings_change(input).map_err(failure)?;
            let prepared = service
                .prepare_put_settings(tx_sql, scope, company, &change, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "net_pay_account_id": prepared.net,
                "claims_payable_account_id": prepared.claims,
                "reason": prepared.reason,
                "changed": !prepared.no_change,
            });
            fence(
                client,
                "finance.payroll.settings.set",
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
            let change = parse_settings_change(input).map_err(failure)?;
            let prepared = service
                .prepare_put_settings(tx.sql(), scope, company, &change, can_read)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "net_pay_account_id": prepared.net,
                "claims_payable_account_id": prepared.claims,
                "reason": prepared.reason,
                "changed": !prepared.no_change,
            });
            fence(
                tx.sql(),
                "finance.payroll.settings.set",
                input,
                &review,
                true,
            )
            .await?;
            let settings = service
                .put_settings_prepared(tx, scope, company, prepared)
                .await
                .map_err(failure)?;
            let settings = if can_read {
                json!(settings)
            } else {
                json!({ "company_id": company })
            };
            Ok(json!({
                "settings": settings,
                "path": can_read.then_some("/finance/payroll/setup"),
            })
            .into())
        })
    }
}

struct SaveMapping;

impl WriteHandler for SaveMapping {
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
            let change = parse_mapping_change(input).map_err(failure)?;
            let prepared = service
                .prepare_put_mapping(tx_sql, scope, company, &change)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "kind": prepared.kind,
                "code": prepared.code,
                "direction": prepared.direction,
                "expense_account_id": prepared.expense,
                "liability_account_id": prepared.liability,
                "reason": prepared.reason,
                "changed": !prepared.no_change,
            });
            fence(
                client,
                "finance.payroll.mapping.save",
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
            let change = parse_mapping_change(input).map_err(failure)?;
            let prepared = service
                .prepare_put_mapping(tx.sql(), scope, company, &change)
                .await
                .map_err(failure)?;
            let review = json!({
                "company_id": company,
                "kind": prepared.kind,
                "code": prepared.code,
                "direction": prepared.direction,
                "expense_account_id": prepared.expense,
                "liability_account_id": prepared.liability,
                "reason": prepared.reason,
                "changed": !prepared.no_change,
            });
            fence(
                tx.sql(),
                "finance.payroll.mapping.save",
                input,
                &review,
                true,
            )
            .await?;
            let mapping = service
                .put_mapping_prepared(tx, scope, company, prepared)
                .await
                .map_err(failure)?;
            let mapping = if can_read {
                json!(mapping)
            } else {
                json!({ "id": mapping.id })
            };
            Ok(json!({
                "mapping": mapping,
                "path": can_read.then_some("/finance/payroll/setup"),
            })
            .into())
        })
    }
}

#[derive(Clone, Copy)]
enum SourcePost {
    Run,
    Claim,
}

impl SourcePost {
    fn key(self) -> &'static str {
        match self {
            Self::Run => "finance.payroll.run.post",
            Self::Claim => "finance.payroll.claim.post",
        }
    }
    fn id_field(self) -> &'static str {
        match self {
            Self::Run => "run_id",
            Self::Claim => "claim_id",
        }
    }
    async fn load(
        self,
        service: &Payroll,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
        source_id: i64,
        can_read: bool,
    ) -> Result<Document> {
        service.require_source()?;
        match self {
            Self::Run => {
                let run = source::run(client, scope, company, source_id).await?;
                if !run.finalised {
                    return Err(if can_read {
                        PayrollError::NotFinalised
                    } else {
                        PayrollError::SourceNotFound
                    });
                }
                Ok(Document::Run(run))
            }
            Self::Claim => {
                let claim = source::claims(client, scope, company)
                    .await?
                    .into_iter()
                    .find(|c| c.id == source_id)
                    .ok_or(PayrollError::SourceNotFound)?;
                Ok(Document::Claim(claim))
            }
        }
    }
}

impl WriteHandler for SourcePost {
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
            authorize(tx_sql, scope, company, POST_POSTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let source_id = id(input, self.id_field()).map_err(failure)?;
            if !can_read {
                authorize(tx_sql, scope, company, bilibi_finance_ledger::POST_ENTRIES)
                    .await
                    .map_err(failure)?;
                authorize(tx_sql, scope, company, bilibi_finance_ledger::VIEW)
                    .await
                    .map_err(failure)?;
            }
            let doc = self
                .load(service, tx_sql, scope, company, source_id, can_read)
                .await
                .map_err(failure)?;
            let prepared = service
                .prepare_post_on(tx_sql, scope, company, doc, can_read)
                .await
                .map_err(failure)?;
            let ledger_review = service
                .ledger
                .preview_post_entry_on(
                    client,
                    scope,
                    company,
                    &prepared.entry,
                    &bilibi_finance_ledger::PostOptions {
                        owner: Some(prepared.owner.clone()),
                        ..Default::default()
                    },
                )
                .await
                .map_err(|e| {
                    failure(hide_ledger_error(e, PayrollError::SourceNotFound, can_read))
                })?;
            let identity = prepared.document.source();
            let review = json!({
                "company_id": company,
                "source_kind": identity.kind,
                "source_id": identity.id,
                "source_reference": identity.reference,
                "total": prepared.total.to_string(),
                "ledger": ledger_review,
            });
            fence(client, self.key(), input, &review, false).await?;
            let review = if can_read {
                let mut out = review;
                out["ledger"] = redact_ledger_preview(out["ledger"].take());
                out
            } else {
                json!({
                    "company_id": company,
                    self.id_field(): source_id,
                })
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
            authorize(tx.sql(), scope, company, POST_POSTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let source_id = id(input, self.id_field()).map_err(failure)?;
            if !can_read {
                authorize(
                    tx.sql(),
                    scope,
                    company,
                    bilibi_finance_ledger::POST_ENTRIES,
                )
                .await
                .map_err(failure)?;
                authorize(tx.sql(), scope, company, bilibi_finance_ledger::VIEW)
                    .await
                    .map_err(failure)?;
            }
            let doc = self
                .load(service, tx.sql(), scope, company, source_id, can_read)
                .await
                .map_err(failure)?;
            let prepared = service
                .prepare_post_on(tx.sql(), scope, company, doc, can_read)
                .await
                .map_err(failure)?;
            let ledger_review = service
                .ledger
                .preview_post_entry_on(
                    tx.sql(),
                    scope,
                    company,
                    &prepared.entry,
                    &bilibi_finance_ledger::PostOptions {
                        owner: Some(prepared.owner.clone()),
                        ..Default::default()
                    },
                )
                .await
                .map_err(|e| {
                    failure(hide_ledger_error(e, PayrollError::SourceNotFound, can_read))
                })?;
            let identity = prepared.document.source();
            let review = json!({
                "company_id": company,
                "source_kind": identity.kind,
                "source_id": identity.id,
                "source_reference": identity.reference,
                "total": prepared.total.to_string(),
                "ledger": ledger_review,
            });
            fence(tx.sql(), self.key(), input, &review, true).await?;
            let posting = service
                .post_prepared_on(tx, scope, company, prepared)
                .await
                .map_err(|e| {
                    failure(hide_payroll_error(
                        e,
                        PayrollError::SourceNotFound,
                        can_read,
                    ))
                })?;
            let posting = if can_read {
                posting_view(&posting)
            } else {
                json!({ "id": posting.id, "outcome": "posted" })
            };
            Ok(json!({
                "posting": posting,
                "path": can_read.then_some("/finance/payroll"),
            })
            .into())
        })
    }
}

struct ReversePosting;

impl WriteHandler for ReversePosting {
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
            authorize(tx_sql, scope, company, POST_POSTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let posting_id = id(input, "posting_id").map_err(failure)?;
            let why = reason(Some(text(input, "reason").map_err(failure)?), true)
                .map_err(failure)?
                .expect("required reason");
            let entry_date = optional_date(input, "entry_date").map_err(failure)?;
            if !can_read {
                authorize(tx_sql, scope, company, bilibi_finance_ledger::POST_ENTRIES)
                    .await
                    .map_err(failure)?;
            }
            let prepared = service
                .prepare_reverse_on(
                    tx_sql, scope, company, posting_id, entry_date, &why, can_read,
                )
                .await
                .map_err(failure)?;
            let ledger_review = service
                .ledger
                .preview_reverse_owned_entry_on(
                    client,
                    scope,
                    company,
                    prepared.entry_id,
                    &prepared.owner,
                    &prepared.ledger_reversal,
                )
                .await
                .map_err(|e| {
                    failure(hide_ledger_error(
                        e,
                        PayrollError::PostingNotFound,
                        can_read,
                    ))
                })?;
            let review = json!({
                "company_id": company,
                "posting_id": prepared.posting.id,
                "source_kind": prepared.posting.source_kind,
                "source_id": prepared.posting.source_id,
                "source_reference": prepared.posting.source_reference,
                "entry_number": prepared.posting.entry_number,
                "reason": prepared.reason,
                "ledger": ledger_review,
            });
            fence(
                client,
                "finance.payroll.posting.reverse",
                input,
                &review,
                false,
            )
            .await?;
            let review = if can_read {
                let mut out = review;
                out["ledger"] = redact_ledger_preview(out["ledger"].take());
                out
            } else {
                json!({
                    "company_id": company,
                    "posting_id": posting_id,
                })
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
            authorize(tx.sql(), scope, company, POST_POSTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let posting_id = id(input, "posting_id").map_err(failure)?;
            let why = reason(Some(text(input, "reason").map_err(failure)?), true)
                .map_err(failure)?
                .expect("required reason");
            let entry_date = optional_date(input, "entry_date").map_err(failure)?;
            if !can_read {
                authorize(
                    tx.sql(),
                    scope,
                    company,
                    bilibi_finance_ledger::POST_ENTRIES,
                )
                .await
                .map_err(failure)?;
            }
            let prepared = service
                .prepare_reverse_on(
                    tx.sql(),
                    scope,
                    company,
                    posting_id,
                    entry_date,
                    &why,
                    can_read,
                )
                .await
                .map_err(failure)?;
            let ledger_review = service
                .ledger
                .preview_reverse_owned_entry_on(
                    tx.sql(),
                    scope,
                    company,
                    prepared.entry_id,
                    &prepared.owner,
                    &prepared.ledger_reversal,
                )
                .await
                .map_err(|e| {
                    failure(hide_ledger_error(
                        e,
                        PayrollError::PostingNotFound,
                        can_read,
                    ))
                })?;
            let review = json!({
                "company_id": company,
                "posting_id": prepared.posting.id,
                "source_kind": prepared.posting.source_kind,
                "source_id": prepared.posting.source_id,
                "source_reference": prepared.posting.source_reference,
                "entry_number": prepared.posting.entry_number,
                "reason": prepared.reason,
                "ledger": ledger_review,
            });
            fence(
                tx.sql(),
                "finance.payroll.posting.reverse",
                input,
                &review,
                true,
            )
            .await?;
            let posting = service
                .reverse_prepared_on(tx, scope, company, prepared)
                .await
                .map_err(|e| {
                    failure(hide_payroll_error(
                        e,
                        PayrollError::PostingNotFound,
                        can_read,
                    ))
                })?;
            let posting = if can_read {
                posting_view(&posting)
            } else {
                json!({ "id": posting.id, "outcome": "reversed" })
            };
            Ok(json!({
                "posting": posting,
                "path": can_read.then_some("/finance/payroll"),
            })
            .into())
        })
    }
}

fn object(required: &[&str], properties: Value) -> Value {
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
            summary: "Post an approved staff claim from People to the ledger and record its posting event.",
            keywords: &["payroll", "claim", "post", "journal"],
            capability: POST_POSTINGS,
            input: claim_post_input,
            output,
            handler: Handler::SafeWrite(&SourcePost::Claim),
            channels: Channels::Every,
            step_up: &[],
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
