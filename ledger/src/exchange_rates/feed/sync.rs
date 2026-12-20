//! Scheduled (`Reach::EachTenant`) and on-demand (`Queue::enqueue_for`)
//! exchange-rate feed workers.
//!
//! Strict ADR 38 unit-of-work discipline:
//! 1. Short fenced DB read (`execution.begin`) loads target companies, book
//!    currencies, active rate type and feed settings, then calls `db.release()`.
//! 2. External HTTP runs via `Integration::send` (`Outgoing::public_https()`)
//!    with NO database connection held, deduplicated by `(provider, book_currency)`.
//! 3. One short `MutationBoundary` transaction per company (`ledger.write` +
//!    `execution.fence(tx.sql())`) skips existing slots, guards >50% deviations,
//!    and records new quotes through [`Ledger::record_exchange_rate_on`].
use super::{
    load_settings, resolve_feed, today_utc, CompanySyncSummary, FeedError, FeedSettings, RateFeed,
    RateQuote, FEED_PRINCIPAL, SCHEDULE_KEY, SCHEDULE_WORKER_ID, SYNC_WORKER_ID,
};
use crate::exchange_rates::{store, valid_currency_shape, validate_rate_value};
use crate::{
    currency, Ledger, LedgerError, NewExchangeRate, Result, MANAGE_EXCHANGE_RATES, MODULE,
};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_integration::{Integration, Origin};
use bilibi_module_registry::{Contribution, Provenance, Services};
use bilibi_queue::{
    Execution, Handler, HandlerBinding, HandlerFuture, HandlerService, Identity, Outcome,
    TenantFifo, Worker, CAPABILITY_POLICIES, HANDLERS, TENANT_FIFO, WORKERS,
};
use bilibi_schedule::{
    Definition, ExecutionPrincipal, Misfire, Overlap, Reach, Schedule, DEFINITIONS, EXECUTE,
    EXECUTION_PRINCIPALS,
};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub(crate) const SCHEDULE_SERVICE: &str = "finance/ledger.exchange_rate_feed_schedule";
pub(crate) const SYNC_SERVICE: &str = "finance/ledger.exchange_rate_feed_sync";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

fn no_args(args: Value) -> bilibi_database::Result<Value> {
    if args.as_object().is_some_and(|o| o.is_empty()) {
        Ok(args)
    } else {
        Err(Error::Invalid)
    }
}

fn sync_args(args: Value) -> bilibi_database::Result<Value> {
    let obj = args.as_object().ok_or(Error::Invalid)?;
    let company_id = obj
        .get("company_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0);
    match (obj.len(), company_id) {
        (1, Some(company_id)) => Ok(json!({ "company_id": company_id })),
        _ => Err(Error::Invalid),
    }
}

fn sync_fifo_key(args: &Value) -> bilibi_database::Result<i64> {
    args.get("company_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or(Error::Invalid)
}

// ── Daily each-tenant schedule (`base/schedule`, off until reviewed & enabled) ──
inventory::submit! {
    Contribution::new(
        WORKERS,
        SCHEDULE_WORKER_ID,
        provenance!(),
        &Worker {
            max_attempts: 5,
            validate: |args| bilibi_schedule::worker::validate(args, no_args),
        },
    )
}
inventory::submit! {
    Contribution::new(
        HANDLERS,
        SCHEDULE_WORKER_ID,
        provenance!(),
        &HandlerBinding {
            service: SCHEDULE_SERVICE,
            capability: EXECUTE,
        },
    )
}
inventory::submit! {
    Contribution::new(
        CAPABILITY_POLICIES,
        SCHEDULE_WORKER_ID,
        provenance!(),
        &bilibi_schedule::TENANT_POLICY,
    )
}
inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        SCHEDULE_KEY,
        provenance!(),
        &Definition {
            name: "Sync exchange rates",
            expression: "0 10 * * *",
            timezone: "Etc/UTC",
            task_name: "Fetch public exchange rates into company spot rates without overwriting existing entries",
            worker: SCHEDULE_WORKER_ID,
            args: || json!({}),
            overlap: Overlap::Forbid,
            misfire: Misfire::Coalesce,
            reach: Reach::EachTenant,
            owner_route: Some("/finance/ledger/exchange-rates"),
        },
    )
}
inventory::submit! {
    Contribution::new(
        EXECUTION_PRINCIPALS,
        SCHEDULE_KEY,
        provenance!(),
        &ExecutionPrincipal {
            principal: FEED_PRINCIPAL,
        },
    )
}

// ── On-demand single-company sync worker (`Queue::enqueue_for`) ──
inventory::submit! {
    Contribution::new(
        WORKERS,
        SYNC_WORKER_ID,
        provenance!(),
        &Worker {
            max_attempts: 5,
            validate: sync_args,
        },
    )
}
inventory::submit! {
    Contribution::new(
        HANDLERS,
        SYNC_WORKER_ID,
        provenance!(),
        &HandlerBinding {
            service: SYNC_SERVICE,
            capability: MANAGE_EXCHANGE_RATES,
        },
    )
}
inventory::submit! {
    Contribution::new(
        TENANT_FIFO,
        SYNC_WORKER_ID,
        provenance!(),
        &TenantFifo(sync_fifo_key),
    )
}

pub(crate) fn schedule_service(
    services: &Services,
) -> bilibi_module_registry::Result<bilibi_module_registry::Value> {
    Ok(Arc::new(HandlerService(Arc::new(ScheduledFeedHandler {
        runner: FeedRunner {
            ledger: services.get(crate::SERVICE)?,
            integration: services.get(bilibi_integration::SERVICE)?,
        },
        schedule: services.get("base/schedule.store")?,
    }))))
}

pub(crate) fn sync_service(
    services: &Services,
) -> bilibi_module_registry::Result<bilibi_module_registry::Value> {
    Ok(Arc::new(HandlerService(Arc::new(OnDemandFeedHandler {
        runner: FeedRunner {
            ledger: services.get(crate::SERVICE)?,
            integration: services.get(bilibi_integration::SERVICE)?,
        },
    }))))
}

struct ScheduledFeedHandler {
    runner: FeedRunner,
    schedule: Arc<Schedule>,
}

impl Handler for ScheduledFeedHandler {
    fn perform<'a>(
        &'a self,
        db: &'a mut Db,
        execution: &'a Execution,
        args: Value,
    ) -> HandlerFuture<'a> {
        Box::pin(self.schedule.run(db, execution, args, async |db, _| {
            self.runner.run(db, execution, None).await
        }))
    }
}

struct OnDemandFeedHandler {
    runner: FeedRunner,
}

impl Handler for OnDemandFeedHandler {
    fn perform<'a>(
        &'a self,
        db: &'a mut Db,
        execution: &'a Execution,
        args: Value,
    ) -> HandlerFuture<'a> {
        Box::pin(async move {
            let Ok(args) = sync_args(args) else {
                return Outcome::Cancel("invalid_arguments");
            };
            let Some(company_id) = args.get("company_id").and_then(Value::as_i64) else {
                return Outcome::Cancel("invalid_arguments");
            };
            self.runner.run(db, execution, Some(company_id)).await
        })
    }
}

struct CompanyPlan {
    company_id: i64,
    book_currency: String,
    settings: FeedSettings,
    feed: &'static dyn RateFeed,
}

struct FeedRunner {
    ledger: Arc<Ledger>,
    integration: Arc<Integration>,
}

impl FeedRunner {
    async fn run(
        &self,
        db: &mut Db,
        execution: &Execution,
        target_company: Option<i64>,
    ) -> Outcome {
        let Some(scope) = execution.scope() else {
            return Outcome::Cancel("owner_refused");
        };
        let plans = match self
            .plan_targets(db, execution, scope, target_company)
            .await
        {
            Ok(plans) => plans,
            Err(LedgerError::Unauthorized) => return Outcome::Cancel("owner_refused"),
            Err(
                LedgerError::CompanyNotFound
                | LedgerError::CompanyArchived
                | LedgerError::BookNotOpen,
            ) => {
                return Outcome::Cancel("company_unavailable");
            }
            Err(_) => return Outcome::Retry("exchange_rate_feed_read_failed"),
        };
        if plans.is_empty() {
            return Outcome::Completed;
        }

        // Strict ADR 38: release the pooled DB connection before any HTTP call.
        db.release();

        let today = today_utc();
        let origin = match execution.identity() {
            Identity::User(user) => Origin::User(user),
            Identity::System(system) => Origin::Principal(system),
        };
        let mut fetched: BTreeMap<(&'static str, String), Vec<RateQuote>> = BTreeMap::new();
        let mut saw_transient = false;
        let mut saw_malformed = false;
        for plan in &plans {
            let key = (plan.feed.code(), plan.book_currency.clone());
            if fetched.contains_key(&key) {
                continue;
            }
            match plan
                .feed
                .fetch(
                    &self.integration,
                    origin,
                    plan.company_id,
                    &plan.book_currency,
                    today,
                )
                .await
            {
                Ok(quotes) => {
                    fetched.insert(key, quotes);
                }
                Err(FeedError::UnsupportedBookCurrency) => {}
                Err(FeedError::Transient(_)) => {
                    saw_transient = true;
                }
                Err(FeedError::Malformed(_)) => {
                    saw_malformed = true;
                }
            }
        }
        if fetched.is_empty() {
            if saw_transient {
                return Outcome::Retry("exchange_rate_feed_unavailable");
            }
            if saw_malformed {
                return Outcome::Cancel("exchange_rate_feed_malformed");
            }
            return Outcome::Completed;
        }

        match self
            .write_all(db, execution, scope, &plans, &fetched, today)
            .await
        {
            Ok(()) if saw_transient => Outcome::Retry("exchange_rate_feed_partial"),
            Ok(()) => Outcome::Completed,
            Err(LedgerError::Unauthorized) => Outcome::Cancel("owner_refused"),
            Err(_) => Outcome::Retry("exchange_rate_feed_write_failed"),
        }
    }

    async fn plan_targets(
        &self,
        db: &mut Db,
        execution: &Execution,
        scope: &Scope,
        target_company: Option<i64>,
    ) -> Result<Vec<CompanyPlan>> {
        let tenant = scope.tenant();
        let client = db.get_mut().await.map_err(Error::from)?;
        let fence = execution
            .begin(&mut *client, "finance.ledger.exchange_rate_feed_plan")
            .await?;

        let books: Vec<(i64, String)> = if let Some(company_id) = target_company {
            crate::authorize(fence.sql(), scope, company_id, MANAGE_EXCHANGE_RATES).await?;
            let row = fence
                .sql()
                .query_opt(
                    "SELECT b.company_id, b.currency_code
                     FROM finance_ledger_books b
                     JOIN companies c
                       ON c.tenant_id = b.tenant_id
                      AND c.id = b.company_id
                      AND c.deleted_at IS NULL
                      AND c.status <> 'archived'
                     WHERE b.tenant_id = $1 AND b.company_id = $2",
                    &[&tenant, &company_id],
                )
                .await
                .map_err(Error::from)?;
            match row {
                Some(r) => vec![(r.get(0), r.get(1))],
                None => {
                    fence.commit().await?;
                    return Err(LedgerError::BookNotOpen);
                }
            }
        } else {
            let rows = fence
                .sql()
                .query(
                    "SELECT b.company_id, b.currency_code
                     FROM finance_ledger_books b
                     JOIN companies c
                       ON c.tenant_id = b.tenant_id
                      AND c.id = b.company_id
                      AND c.deleted_at IS NULL
                      AND c.status <> 'archived'
                     WHERE b.tenant_id = $1
                     ORDER BY b.company_id",
                    &[&tenant],
                )
                .await
                .map_err(Error::from)?;
            rows.into_iter().map(|r| (r.get(0), r.get(1))).collect()
        };

        let mut plans = Vec::new();
        for (company_id, book_currency) in books {
            if target_company.is_none()
                && crate::authorize(fence.sql(), scope, company_id, MANAGE_EXCHANGE_RATES)
                    .await
                    .is_err()
            {
                continue;
            }
            let settings = load_settings(fence.sql(), scope, company_id).await?;
            let Some(rt) =
                store::find_type_by_code(fence.sql(), tenant, company_id, &settings.rate_type)
                    .await?
            else {
                continue;
            };
            if !rt.active {
                continue;
            }
            let Some(feed) = resolve_feed(&settings.source, &book_currency) else {
                continue;
            };
            if !feed.supports_book_currency(&book_currency) {
                continue;
            }
            plans.push(CompanyPlan {
                company_id,
                book_currency,
                settings,
                feed,
            });
        }
        fence.commit().await?;
        Ok(plans)
    }

    async fn write_all(
        &self,
        db: &mut Db,
        execution: &Execution,
        scope: &Scope,
        plans: &[CompanyPlan],
        fetched: &BTreeMap<(&'static str, String), Vec<RateQuote>>,
        today: Date,
    ) -> Result<()> {
        let client = db.get_mut().await.map_err(Error::from)?;
        for plan in plans {
            let key = (plan.feed.code(), plan.book_currency.clone());
            let Some(quotes) = fetched.get(&key) else {
                continue;
            };
            if quotes.is_empty() {
                continue;
            }
            let mut tx = match self
                .ledger
                .write(
                    &mut *client,
                    scope,
                    plan.company_id,
                    &[MANAGE_EXCHANGE_RATES],
                    "finance.ledger.sync_exchange_rates",
                )
                .await
            {
                Ok(tx) => tx,
                Err(LedgerError::CompanyArchived | LedgerError::CompanyNotFound) => continue,
                Err(err) => return Err(err),
            };
            execution.fence(tx.sql()).await?;
            let summary = apply_quotes_on(
                &mut tx,
                scope,
                plan.company_id,
                &plan.book_currency,
                &plan.settings.rate_type,
                &plan.settings.currencies,
                today,
                quotes,
            )
            .await?;
            for warning in &summary.warnings {
                eprintln!(
                    "exchange_rate_feed warning (company {}): {warning}",
                    plan.company_id
                );
            }
            if summary.recorded > 0 {
                tx.commit().await?;
            } else {
                tx.rollback().await?;
            }
        }
        Ok(())
    }
}

/// Applies validated feed quotes inside the caller's audited transaction:
/// skips existing `(pair, date)` slots (never overwriting manual or prior feed
/// entries), rejects invalid/future quotes, skips unknown/withdrawn Core
/// currencies, and skips any quote deviating by more than 50% from the latest
/// recorded rate for that pair.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_quotes_on(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    book_currency: &str,
    rate_type_code: &str,
    allow_list: &BTreeSet<String>,
    today_utc: Date,
    quotes: &[RateQuote],
) -> Result<CompanySyncSummary> {
    let tenant = scope.tenant();
    let mut summary = CompanySyncSummary::default();
    let Some(rt) = store::find_type_by_code(tx.sql(), tenant, company_id, rate_type_code).await?
    else {
        return Ok(summary);
    };
    if !rt.active {
        return Ok(summary);
    }
    let max_date = today_utc.tomorrow().unwrap_or(today_utc);
    let low_factor = Decimal::new(5, 1); // 0.5x
    let high_factor = Decimal::new(15, 1); // 1.5x

    for quote in quotes {
        let (Ok(from), Ok(to)) = (
            valid_currency_shape(&quote.from_currency, "from_currency"),
            valid_currency_shape(&quote.to_currency, "to_currency"),
        ) else {
            summary.skipped_invalid += 1;
            continue;
        };
        if from == to || !to.eq_ignore_ascii_case(book_currency) {
            summary.skipped_invalid += 1;
            continue;
        }
        if !allow_list.is_empty() && !allow_list.contains(&from) {
            summary.skipped_filtered += 1;
            continue;
        }
        if quote.effective_date > max_date {
            summary.skipped_invalid += 1;
            continue;
        }
        let Ok(rate) = validate_rate_value(quote.rate) else {
            summary.skipped_invalid += 1;
            continue;
        };
        if currency::choose_field(tx.sql(), scope, &from, "from_currency")
            .await?
            .is_err()
        {
            summary.skipped_invalid += 1;
            continue;
        }
        if store::slot_exists(
            tx.sql(),
            tenant,
            company_id,
            rt.id,
            &from,
            &to,
            quote.effective_date,
        )
        .await?
        {
            summary.skipped_existing += 1;
            continue;
        }
        if let Some(prior) =
            store::latest_rate_for_pair(tx.sql(), tenant, company_id, rt.id, &from, &to).await?
        {
            let low = prior * low_factor;
            let high = prior * high_factor;
            if rate < low || rate > high {
                summary.skipped_deviation += 1;
                summary.warnings.push(format!(
                    "skipped {from}->{to} on {} (rate {rate} deviates >50% from prior {prior})",
                    quote.effective_date
                ));
                continue;
            }
        }
        let source = quote.source.trim();
        let bounded_source = if source.is_empty() {
            None
        } else {
            Some(source.chars().take(200).collect::<String>())
        };
        Ledger::record_exchange_rate_on(
            tx,
            scope,
            company_id,
            &NewExchangeRate {
                rate_type: rt.code.clone(),
                from_currency: from,
                to_currency: to,
                effective_date: quote.effective_date,
                rate,
                source: bounded_source,
                note: None,
            },
        )
        .await?;
        summary.recorded += 1;
    }
    Ok(summary)
}
