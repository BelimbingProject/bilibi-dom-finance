//! Reviewed read and on-demand sync contracts for the exchange-rate feed:
//! - `finance.ledger.exchange_rate.feed.status` (`VIEW`)
//! - `finance.ledger.exchange_rate.feed.sync` (`MANAGE_EXCHANGE_RATES`, enqueues
//!   via `Queue::enqueue_for` — never runs synchronous HTTP in a request or transaction)
use super::{bound, load_settings, resolve_feed, switched_off, SCHEDULE_KEY, SYNC_WORKER_ID};
use crate::{
    agent_operations::{authorize_on, fence, invalid},
    books, exchange_rates as er, join, FieldError, LedgerError, Result, MANAGE_EXCHANGE_RATES,
    MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, CreatedRecord, Definitions, Guide, Handler, Operation, OperationClient,
    OperationFuture, ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_database::MutationTransaction;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::{Channel, Scope};
use serde_json::{json, Value};

struct SyncTarget {
    company_id: i64,
    book_currency: String,
    provider_code: &'static str,
    provider_label: &'static str,
    rate_type_code: String,
    currencies: Vec<String>,
}

async fn validate_sync_target(
    client: &dyn OperationClient,
    scope: &Scope,
    input: &Value,
) -> Result<SyncTarget> {
    if scope.principal().is_some()
        || scope.impersonator().is_some()
        || scope.channel() == Channel::Job
    {
        return Err(LedgerError::Unauthorized);
    }
    let company_id = crate::company_input::ledger_target(scope, input)?;
    authorize_on(client, scope, company_id, MANAGE_EXCHANGE_RATES).await?;
    let row = client
        .query_opt(
            "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE NOWAIT",
            &[&scope.tenant(), &company_id],
        )
        .await?
        .ok_or(LedgerError::CompanyNotFound)?;
    if row.get::<_, String>(0) == "archived" {
        return Err(LedgerError::CompanyArchived);
    }
    let book = books::find(client, scope.tenant(), company_id)
        .await?
        .ok_or(LedgerError::BookNotOpen)?;
    let settings = load_settings(client, scope, company_id).await?;
    if switched_off(&settings.source) {
        return Err(LedgerError::Invalid(vec![FieldError::new(
            "source",
            "the exchange-rate feed is switched off for this company; choose a source in Ledger settings",
        )]));
    }
    let rt = er::store::find_type_by_code(client, scope.tenant(), company_id, &settings.rate_type)
        .await?;
    match rt {
        Some(rt) if rt.active => {}
        Some(_) => {
            return Err(LedgerError::Invalid(vec![FieldError::new(
                "rate_type",
                format!(
                    "rate type '{}' is inactive; activate it before syncing exchange rates",
                    settings.rate_type
                ),
            )]));
        }
        None => {
            return Err(LedgerError::Invalid(vec![FieldError::new(
                "rate_type",
                format!(
                    "rate type '{}' does not exist in this company; create it before syncing exchange rates",
                    settings.rate_type
                ),
            )]));
        }
    }
    let feed = resolve_feed(&settings.source, &book.currency_code).ok_or_else(|| {
        LedgerError::Invalid(vec![FieldError::new(
            "source",
            format!("exchange-rate feed '{}' is not available", settings.source),
        )])
    })?;
    if !feed.supports_book_currency(&book.currency_code) {
        return Err(LedgerError::Invalid(vec![FieldError::new(
            "source",
            format!(
                "{} feed does not support book currency {}; choose auto or ecb in Ledger settings",
                feed.label(),
                book.currency_code
            ),
        )]));
    }
    Ok(SyncTarget {
        company_id,
        book_currency: book.currency_code,
        provider_code: feed.code(),
        provider_label: feed.label(),
        rate_type_code: settings.rate_type,
        currencies: settings.currencies.into_iter().collect(),
    })
}

struct ReadStatus;

impl ReadHandler for ReadStatus {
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
            let company_id = crate::company_input::ledger_target(scope, input).map_err(invalid)?;
            authorize_on(client, scope, company_id, VIEW)
                .await
                .map_err(invalid)?;
            let tenant = scope.tenant();
            let book = books::find(client, tenant, company_id)
                .await
                .map_err(|e| invalid(LedgerError::Failed(e)))?;
            let settings = load_settings(client, scope, company_id)
                .await
                .map_err(invalid)?;
            let rt = er::store::find_type_by_code(client, tenant, company_id, &settings.rate_type)
                .await
                .map_err(invalid)?;
            let feed = book
                .as_ref()
                .and_then(|b| resolve_feed(&settings.source, &b.currency_code))
                .filter(|f| {
                    book.as_ref()
                        .is_some_and(|b| f.supports_book_currency(&b.currency_code))
                });
            let schedule = &bound().map_err(invalid)?.schedule;
            let schedule_active = if let Some(tx) = client.transaction() {
                schedule
                    .runs_here(tx, SCHEDULE_KEY, tenant)
                    .await
                    .unwrap_or(false)
            } else {
                match client.sql_client().await {
                    Ok(sql) => schedule
                        .runs_here(sql, SCHEDULE_KEY, tenant)
                        .await
                        .unwrap_or(false),
                    Err(_) => false,
                }
            };
            let feed_off = switched_off(&settings.source);
            Ok(json!({
                "company_id": company_id,
                "book_currency": book.as_ref().map(|b| b.currency_code.as_str()),
                "source_setting": settings.source,
                "switched_off": feed_off,
                "provider": feed.map(|f| f.code()),
                "provider_label": feed.map(|f| f.label()),
                "rate_type": settings.rate_type,
                "rate_type_active": rt.is_some_and(|t| t.active),
                "currencies": settings.currencies.into_iter().collect::<Vec<_>>(),
                "schedule_key": SCHEDULE_KEY,
                "schedule_active": schedule_active,
            })
            .into())
        })
    }
}

struct WriteSync;

impl WriteSync {
    const CONSEQUENCE: &'static str =
        "Queue a background exchange-rate feed sync for this company. Existing rates for the same currency pair and effective date are never overwritten.";

    async fn review(
        client: &dyn OperationClient,
        scope: &Scope,
        input: &Value,
    ) -> Result<(SyncTarget, Value)> {
        let target = validate_sync_target(client, scope, input).await?;
        let review = json!({
            "action": Self::CONSEQUENCE,
            "company_id": target.company_id,
            "changes": {
                "company_id": target.company_id,
                "book_currency": target.book_currency,
                "provider": target.provider_code,
                "provider_label": target.provider_label,
                "rate_type": target.rate_type_code,
                "currencies": target.currencies,
            }
        });
        Ok((target, review))
    }
}

impl WriteHandler for WriteSync {
    fn owner(&self) -> &'static str {
        MODULE
    }

    fn creates(&self) -> Option<CreatedRecord> {
        None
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
            let (_, review) = Self::review(client, scope, input).await.map_err(invalid)?;
            fence(
                client,
                &json!({"action": Self::CONSEQUENCE, "input": input, "review": review}),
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
            let company = crate::company_input::ledger_target(scope, input).map_err(invalid)?;
            join(tx, scope, company, MANAGE_EXCHANGE_RATES)
                .await
                .map_err(invalid)?;
            let (target, review) = Self::review(tx.sql(), scope, input)
                .await
                .map_err(invalid)?;
            fence(
                tx.sql(),
                &json!({"action": Self::CONSEQUENCE, "input": input, "review": review}),
                true,
            )
            .await?;
            let queue = &bound().map_err(invalid)?.queue;
            let job = queue
                .enqueue_for(
                    tx,
                    scope,
                    SYNC_WORKER_ID,
                    json!({ "company_id": target.company_id }),
                )
                .await
                .map_err(|e| invalid(LedgerError::Failed(e)))?;
            Ok(json!({
                "queued": true,
                "job_id": job.id(),
                "company_id": target.company_id,
                "book_currency": target.book_currency,
                "provider": target.provider_code,
                "provider_label": target.provider_label,
                "rate_type": target.rate_type_code,
                "path": null
            })
            .into())
        })
    }
}

fn company_schema() -> Value {
    json!({
        "type": "object",
        "required": [],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1}
        }
    })
}

fn output_schema() -> Value {
    json!({
        "type": "object",
        "description": "Exchange-rate feed status or queued on-demand sync job metadata."
    })
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "finance/ledger.exchange_rate_feed_operations",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions {
            operations: &[
                Operation {
                    key: "finance.ledger.exchange_rate.feed.status",
                    title: "Read exchange-rate feed status",
                    summary: "Read the company's configured public exchange-rate feed source, target rate type, currency filter and whether the daily schedule is enabled for this tenant.",
                    keywords: &["currency", "fx", "exchange rate", "feed", "bnm", "ecb", "sync"],
                    capability: VIEW,
                    input: company_schema,
                    output: output_schema,
                    handler: Handler::Read(&ReadStatus),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.exchange_rate.feed.sync",
                    title: "Sync exchange rates from public feed",
                    summary: "Queue a background sync of the configured public exchange-rate feed (BNM for MYR books, ECB via Frankfurter for other book currencies) into the company's spot rates. Existing rates for the same currency pair and date are never overwritten. Refused while the company's feed source is off.",
                    keywords: &["currency", "fx", "exchange rate", "feed", "sync", "bnm", "ecb"],
                    capability: MANAGE_EXCHANGE_RATES,
                    input: company_schema,
                    output: output_schema,
                    handler: Handler::SafeWrite(&WriteSync),
                    channels: Channels::Every,
                    step_up: &[],
                },
            ],
            guides: &[Guide {
                key: "finance.ledger.exchange_rate_feed",
                title: "Automatic exchange-rate feed",
                summary: "Scheduled daily sync and on-demand public exchange-rate feed (BNM / ECB) into company spot rates.",
                keywords: &["currency", "fx", "exchange rate", "feed", "sync", "bnm", "ecb"],
                capability: VIEW,
                body: "Read finance.ledger.exchange_rate.feed.status to check the company's resolved public rate feed (BNM for MYR books, ECB via Frankfurter for other book currencies), target rate type (default spot), optional currency filter and daily schedule state. A feed source of off switches every import off and is reported as switched_off. Call finance.ledger.exchange_rate.feed.sync to queue an immediate background sync without blocking the request. Existing rates for the same (rate_type, pair, effective_date) slot are always preserved, and quotes deviating by more than 50% from the latest recorded rate are skipped.",
            }],
        },
    )
}
