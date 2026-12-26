//! Agent API operations and AI Connect parity for inventory-to-ledger
//! mappings, staged events, batches, and summarised journal posting.
use super::{
    classify, mappings, posting, queries, reconcile, wip_relief, InventoryAccountRole,
    InventoryCounterpartRole, InventoryEventQuery, NewInventoryMapping, WipReliefEventQuery,
};
use crate::{
    agent_operations::{authorize_on, fence, invalid},
    join, LedgerError, Result, MANAGE_ACCOUNTS, MODULE, POST_ENTRIES, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Guide, Handler, Operation, OperationClient, OperationFuture,
    ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_database::MutationTransaction;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

fn id(input: &Value, field: &str) -> Result<i64> {
    input[field]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or(LedgerError::InvalidOption)
}

fn text<'a>(input: &'a Value, field: &str) -> Result<&'a str> {
    input[field].as_str().ok_or(LedgerError::InvalidOption)
}

fn opt_text(input: &Value, field: &str) -> Result<Option<String>> {
    match input.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(|s| Some(s.to_owned()))
            .ok_or(LedgerError::InvalidOption),
    }
}

fn opt_id(input: &Value, field: &str) -> Result<Option<i64>> {
    match input.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .filter(|id| *id > 0)
            .map(Some)
            .ok_or(LedgerError::InvalidOption),
    }
}

fn parse_roles(input: &Value) -> Result<(InventoryAccountRole, InventoryCounterpartRole)> {
    let account_role = InventoryAccountRole::parse(text(input, "account_role")?)
        .ok_or(LedgerError::InvalidOption)?;
    let counterpart_role = InventoryCounterpartRole::parse(text(input, "counterpart_role")?)
        .ok_or(LedgerError::InvalidOption)?;
    Ok((account_role, counterpart_role))
}

#[derive(Clone, Copy)]
enum ReadOp {
    Summary,
    Mappings,
    MappingChanges,
    Events,
    WipReliefs,
    Batches,
    Batch,
}

impl ReadHandler for ReadOp {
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
            let company = crate::company_input::ledger_target(scope, input).map_err(invalid)?;
            authorize_on(client, scope, company, VIEW)
                .await
                .map_err(invalid)?;
            let tenant = scope.tenant();
            let page_size = match input.get("page_size") {
                None | Some(Value::Null) => 100u32,
                Some(v) => v
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|n| (1..=100).contains(n))
                    .ok_or_else(|| invalid(LedgerError::InvalidOption))?,
            };
            let result = match self {
                Self::Summary => {
                    let period = opt_text(input, "period").map_err(invalid)?;
                    json!(queries::summary(client, tenant, company, period.as_deref())
                        .await
                        .map_err(invalid)?)
                }
                Self::Mappings => {
                    let records = mappings::list(client, tenant, company)
                        .await
                        .map_err(invalid)?;
                    let account_roles: Vec<_> = InventoryAccountRole::ALL
                        .iter()
                        .map(|r| json!({"value": r.as_str(), "label": r.label()}))
                        .collect();
                    let counterpart_roles: Vec<_> = InventoryCounterpartRole::ALL
                        .iter()
                        .map(|r| json!({"value": r.as_str(), "label": r.label()}))
                        .collect();
                    json!({
                        "records": records,
                        "account_roles": account_roles,
                        "counterpart_roles": counterpart_roles,
                    })
                }
                Self::MappingChanges => {
                    let after = opt_id(input, "after").map_err(invalid)?;
                    let rows =
                        mappings::list_changes(client, tenant, company, after, Some(page_size))
                            .await
                            .map_err(invalid)?;
                    let next_after = (rows.len() as u32 == page_size)
                        .then(|| rows.last().map(|r| r.id))
                        .flatten();
                    json!({"records": rows, "next_after": next_after})
                }
                Self::Events => {
                    let query = InventoryEventQuery {
                        period: opt_text(input, "period").map_err(invalid)?,
                        status: opt_text(input, "status").map_err(invalid)?,
                        hold_code: opt_text(input, "hold_code").map_err(invalid)?,
                        batch_id: opt_id(input, "batch_id").map_err(invalid)?,
                        batch_line_id: opt_id(input, "batch_line_id").map_err(invalid)?,
                        entry_id: opt_id(input, "entry_id").map_err(invalid)?,
                        entry_line_id: opt_id(input, "entry_line_id").map_err(invalid)?,
                        search: opt_text(input, "search").map_err(invalid)?,
                        after_id: opt_id(input, "after_id").map_err(invalid)?,
                        limit: Some(page_size),
                    };
                    let (rows, next_after_id) =
                        queries::list_combined_events_json(client, tenant, company, &query)
                            .await
                            .map_err(invalid)?;
                    json!({"records": rows, "next_after_id": next_after_id})
                }
                Self::WipReliefs => {
                    let query = WipReliefEventQuery {
                        order_id: opt_id(input, "order_id").map_err(invalid)?,
                        order_code: opt_text(input, "order_code").map_err(invalid)?,
                        reason: opt_text(input, "reason").map_err(invalid)?,
                        period: opt_text(input, "period").map_err(invalid)?,
                        status: opt_text(input, "status").map_err(invalid)?,
                        hold_code: opt_text(input, "hold_code").map_err(invalid)?,
                        batch_id: opt_id(input, "batch_id").map_err(invalid)?,
                        batch_line_id: opt_id(input, "batch_line_id").map_err(invalid)?,
                        entry_id: opt_id(input, "entry_id").map_err(invalid)?,
                        entry_line_id: opt_id(input, "entry_line_id").map_err(invalid)?,
                        search: opt_text(input, "search").map_err(invalid)?,
                        after_id: opt_id(input, "after_id").map_err(invalid)?,
                        limit: Some(page_size),
                    };
                    let rows = wip_relief::list_events(client, tenant, company, &query)
                        .await
                        .map_err(invalid)?;
                    let next_after_id = (rows.len() as u32 == page_size)
                        .then(|| rows.last().map(|r| r.id))
                        .flatten();
                    json!({"records": rows, "next_after_id": next_after_id})
                }
                Self::Batches => {
                    let period = opt_text(input, "period").map_err(invalid)?;
                    let after_id = opt_id(input, "after_id").map_err(invalid)?;
                    let rows = queries::list_batches(
                        client,
                        tenant,
                        company,
                        period.as_deref(),
                        after_id,
                        Some(page_size),
                    )
                    .await
                    .map_err(invalid)?;
                    let next_after_id = (rows.len() as u32 == page_size)
                        .then(|| rows.last().map(|r| r.id))
                        .flatten();
                    json!({"records": rows, "next_after_id": next_after_id})
                }
                Self::Batch => {
                    let batch_id = id(input, "batch_id").map_err(invalid)?;
                    let detail = queries::get_batch(client, tenant, company, batch_id)
                        .await
                        .map_err(invalid)?
                        .ok_or(bilibi_agent_api::Error::NotFound)?;
                    json!(detail)
                }
            };
            Ok(result.into())
        })
    }
}

#[derive(Clone, Copy)]
enum WriteOp {
    SetMapping,
    RemoveMapping,
    Post,
    ReconcileWipRelief,
}

impl WriteOp {
    fn capability(self) -> &'static str {
        match self {
            Self::SetMapping | Self::RemoveMapping => MANAGE_ACCOUNTS,
            Self::Post | Self::ReconcileWipRelief => POST_ENTRIES,
        }
    }

    fn consequence(self) -> &'static str {
        match self {
            Self::SetMapping => {
                "Set the inventory and counterpart accounts for this Factory role pair. Future posting runs use these accounts."
            }
            Self::RemoveMapping => {
                "Remove this inventory role mapping. Already-posted batches are unchanged; new events with this pair wait until mapped again."
            }
            Self::Post => {
                "Post all ready unposted inventory events into summarised ledger journal entries per period and effective date."
            }
            Self::ReconcileWipRelief => {
                "Reconcile custom-job Work in Progress relief history per job and currency against staged events and ledger entries, then stage and post missing movements."
            }
        }
    }

    async fn review(
        self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        let tenant = scope.tenant();
        let changes = match self {
            Self::SetMapping => {
                let (account_role, counterpart_role) = parse_roles(input)?;
                let new = NewInventoryMapping {
                    account_role,
                    counterpart_role,
                    inventory_account_id: id(input, "inventory_account_id")?,
                    counterpart_account_id: id(input, "counterpart_account_id")?,
                    reason: opt_text(input, "reason")?,
                };
                let valid = mappings::validate_upsert(client, tenant, company, &new).await?;
                json!({
                    "action": if valid.existing.is_some() { "update" } else { "create" },
                    "account_role": valid.account_role.as_str(),
                    "counterpart_role": valid.counterpart_role.as_str(),
                    "before": valid.existing,
                    "after": {
                        "inventory_account_id": valid.inventory_account.id,
                        "inventory_account_code": valid.inventory_account.code,
                        "inventory_account_name": valid.inventory_account.name,
                        "counterpart_account_id": valid.counterpart_account.id,
                        "counterpart_account_code": valid.counterpart_account.code,
                        "counterpart_account_name": valid.counterpart_account.name,
                    },
                    "reason": valid.reason,
                })
            }
            Self::RemoveMapping => {
                let (account_role, counterpart_role) = parse_roles(input)?;
                let existing =
                    mappings::find_pair(client, tenant, company, account_role, counterpart_role)
                        .await?
                        .ok_or(LedgerError::InventoryMappingNotFound)?;
                json!({
                    "action": "remove",
                    "before": existing,
                    "reason": opt_text(input, "reason")?,
                })
            }
            Self::Post => {
                let period = opt_text(input, "period")?
                    .map(|p| super::valid_period_str(&p).ok_or(LedgerError::InvalidOption))
                    .transpose()?;
                let preview =
                    classify::preview_company_on(client, scope, company, period.as_deref()).await?;
                json!({
                    "period": period,
                    "preview": preview,
                })
            }
            Self::ReconcileWipRelief => {
                let (entries, options) = reconcile::parse_operation_input(input)?;
                if options.post_ready
                    && crate::books::find(client, tenant, company).await?.is_none()
                {
                    return Err(LedgerError::BookNotOpen);
                }
                let reconciliation =
                    reconcile::preview_on(client, tenant, company, &entries, options).await?;
                json!({
                    "reconciliation": reconciliation,
                })
            }
        };
        Ok(json!({
            "company_id": company,
            "summary": self.consequence(),
            "changes": changes,
        }))
    }
}

impl WriteHandler for WriteOp {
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
            let company = crate::company_input::ledger_target(scope, input).map_err(invalid)?;
            authorize_on(client, scope, company, self.capability())
                .await
                .map_err(invalid)?;
            let review = self
                .review(client, scope, company, input)
                .await
                .map_err(invalid)?;
            fence(
                client,
                &json!({"action": self.consequence(), "input": input, "review": review}),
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
            join(tx, scope, company, self.capability())
                .await
                .map_err(invalid)?;
            let review = self
                .review(tx.sql(), scope, company, input)
                .await
                .map_err(invalid)?;
            fence(
                tx.sql(),
                &json!({"action": self.consequence(), "input": input, "review": review}),
                true,
            )
            .await?;
            let record = match self {
                Self::SetMapping => {
                    let (account_role, counterpart_role) = parse_roles(input).map_err(invalid)?;
                    let new = NewInventoryMapping {
                        account_role,
                        counterpart_role,
                        inventory_account_id: id(input, "inventory_account_id").map_err(invalid)?,
                        counterpart_account_id: id(input, "counterpart_account_id")
                            .map_err(invalid)?,
                        reason: opt_text(input, "reason").map_err(invalid)?,
                    };
                    json!(mappings::upsert_on(tx, scope, company, &new)
                        .await
                        .map_err(invalid)?)
                }
                Self::RemoveMapping => {
                    let (account_role, counterpart_role) = parse_roles(input).map_err(invalid)?;
                    let reason = opt_text(input, "reason").map_err(invalid)?;
                    mappings::remove_on(
                        tx,
                        scope,
                        company,
                        account_role,
                        counterpart_role,
                        reason.as_deref(),
                    )
                    .await
                    .map_err(invalid)?;
                    json!({"removed": true})
                }
                Self::Post => {
                    let period = opt_text(input, "period")
                        .map_err(invalid)?
                        .map(|p| super::valid_period_str(&p).ok_or(LedgerError::InvalidOption))
                        .transpose()
                        .map_err(invalid)?;
                    let result = posting::post_company_on(tx, scope, company, period.as_deref())
                        .await
                        .map_err(invalid)?;
                    json!(result)
                }
                Self::ReconcileWipRelief => {
                    let (entries, options) =
                        reconcile::parse_operation_input(input).map_err(invalid)?;
                    let result = reconcile::reconcile_on(tx, scope, company, &entries, options)
                        .await
                        .map_err(invalid)?;
                    json!(result)
                }
            };
            Ok(json!({"record": record, "path": Value::Null}).into())
        })
    }
}

fn identifier() -> Value {
    json!({"type": "integer", "minimum": 1})
}
fn string(max: usize) -> Value {
    json!({"type": "string", "maxLength": max})
}
fn schema(required: &[&str], properties: Value) -> Value {
    let mut props = properties.as_object().cloned().unwrap_or_default();
    props.insert("company_id".into(), identifier());
    let req = required.to_vec();
    json!({"type": "object", "required": req, "properties": props})
}
fn output() -> Value {
    json!({"type": "object", "description": "Inventory accounting records or review facts. Amounts are exact decimal strings."})
}
fn account_role_prop() -> Value {
    json!({"type": "string", "enum": ["raw_material", "work_in_progress", "finished_goods"]})
}
fn counterpart_role_prop() -> Value {
    json!({"type": "string", "enum": ["goods_received_not_invoiced", "work_in_progress", "cost_of_goods_sold", "variance", "inventory_transfer"]})
}

fn summary_schema() -> Value {
    schema(&[], json!({"period": string(7)}))
}
fn target_schema() -> Value {
    schema(&[], json!({}))
}
fn changes_schema() -> Value {
    schema(
        &[],
        json!({"after": identifier(), "page_size": {"type": "integer", "minimum": 1, "maximum": 100}}),
    )
}
fn events_schema() -> Value {
    schema(
        &[],
        json!({
            "period": string(7),
            "status": {"type": "string", "enum": ["pending", "held", "posted"]},
            "hold_code": string(64),
            "batch_id": identifier(),
            "batch_line_id": identifier(),
            "entry_id": identifier(),
            "entry_line_id": identifier(),
            "search": string(100),
            "after_id": identifier(),
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100}
        }),
    )
}
fn batches_schema() -> Value {
    schema(
        &[],
        json!({
            "period": string(7),
            "after_id": identifier(),
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100}
        }),
    )
}
fn batch_schema() -> Value {
    schema(&["batch_id"], json!({"batch_id": identifier()}))
}
fn set_mapping_schema() -> Value {
    schema(
        &[
            "account_role",
            "counterpart_role",
            "inventory_account_id",
            "counterpart_account_id",
        ],
        json!({
            "account_role": account_role_prop(),
            "counterpart_role": counterpart_role_prop(),
            "inventory_account_id": identifier(),
            "counterpart_account_id": identifier(),
            "reason": string(500)
        }),
    )
}
fn remove_mapping_schema() -> Value {
    schema(
        &["account_role", "counterpart_role"],
        json!({
            "account_role": account_role_prop(),
            "counterpart_role": counterpart_role_prop(),
            "reason": string(500)
        }),
    )
}
fn post_schema() -> Value {
    schema(&[], json!({"period": string(7)}))
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "finance/ledger.inventory_operations",
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
        &Definitions {
            operations: &[
                Operation {
                    key: "finance.ledger.inventory.summary.get",
                    title: "Read inventory posting summary",
                    summary: "Read counts of pending, held and posted inventory cost events, unmapped role pairs and per-period totals.",
                    keywords: &["inventory", "valuation", "unmapped"],
                    capability: VIEW,
                    input: summary_schema,
                    output,
                    handler: Handler::Read(&ReadOp::Summary),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.inventory.mapping.list",
                    title: "List inventory account mappings",
                    summary: "List configured (account_role, counterpart_role) ledger account mappings and valid role definitions.",
                    keywords: &["inventory", "mapping", "accounts"],
                    capability: VIEW,
                    input: target_schema,
                    output,
                    handler: Handler::Read(&ReadOp::Mappings),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.inventory.mapping_changes.list",
                    title: "List inventory mapping changes",
                    summary: "List the append-only change history of inventory role-to-account mappings.",
                    keywords: &["inventory", "mapping", "history"],
                    capability: VIEW,
                    input: changes_schema,
                    output,
                    handler: Handler::Read(&ReadOp::MappingChanges),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.inventory.event.list",
                    title: "List staged inventory events",
                    summary: "List staged Factory inventory cost and custom-job Work in Progress relief events with filters for status, period, hold reason, batch, entry or entry line.",
                    keywords: &["inventory", "events", "held", "drill-down", "wip_relief"],
                    capability: VIEW,
                    input: events_schema,
                    output,
                    handler: Handler::Read(&ReadOp::Events),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.inventory.wip_relief.list",
                    title: "List custom-job WIP relief events",
                    summary: "List staged and posted custom-job Work in Progress cost relief movements with filters for order, reason, period, status or batch.",
                    keywords: &["inventory", "wip", "wip_relief", "cogs", "production"],
                    capability: VIEW,
                    input: reconcile::wip_list_schema,
                    output,
                    handler: Handler::Read(&ReadOp::WipReliefs),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.inventory.batch.list",
                    title: "List inventory posting batches",
                    summary: "List summarised inventory journal batches posted to the general ledger.",
                    keywords: &["inventory", "batches"],
                    capability: VIEW,
                    input: batches_schema,
                    output,
                    handler: Handler::Read(&ReadOp::Batches),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.inventory.batch.get",
                    title: "Read an inventory posting batch",
                    summary: "Read one summarised inventory batch and its lines linking GL entry lines back to source events.",
                    keywords: &["inventory", "batch", "drill-down"],
                    capability: VIEW,
                    input: batch_schema,
                    output,
                    handler: Handler::Read(&ReadOp::Batch),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.inventory.mapping.set",
                    title: "Set an inventory account mapping",
                    summary: "Create or update the inventory asset account and counterpart account for a Factory (account_role, counterpart_role) pair.",
                    keywords: &["inventory", "mapping", "settings"],
                    capability: MANAGE_ACCOUNTS,
                    input: set_mapping_schema,
                    output,
                    handler: Handler::SafeWrite(&WriteOp::SetMapping),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.inventory.mapping.remove",
                    title: "Remove an inventory account mapping",
                    summary: "Remove an inventory role mapping without changing already-posted batches.",
                    keywords: &["inventory", "mapping"],
                    capability: MANAGE_ACCOUNTS,
                    input: remove_mapping_schema,
                    output,
                    handler: Handler::SafeWrite(&WriteOp::RemoveMapping),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.inventory.post",
                    title: "Post inventory journals",
                    summary: "Classify staged inventory cost events, hold unmapped or invalid rows, and post summarised journal entries per period and effective date.",
                    keywords: &["inventory", "post", "journal"],
                    capability: POST_ENTRIES,
                    input: post_schema,
                    output,
                    handler: Handler::SafeWrite(&WriteOp::Post),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.ledger.inventory.wip_relief.reconcile",
                    title: "Reconcile custom-job WIP relief history",
                    summary: "Reconcile custom-job Work in Progress relief history per job and currency against staged events and ledger entries before staging and posting missing movements.",
                    keywords: &["inventory", "wip", "wip_relief", "reconcile", "cogs"],
                    capability: POST_ENTRIES,
                    input: reconcile::reconcile_schema,
                    output,
                    handler: Handler::SafeWrite(&WriteOp::ReconcileWipRelief),
                    channels: Channels::Every,
                    step_up: &[],
                },
            ],
            guides: &[Guide {
                key: "finance.ledger.inventory",
                title: "Inventory accounting",
                summary: "Map Factory inventory roles to GL accounts, inspect held exceptions and post summarised daily/period-close inventory journals.",
                keywords: &["inventory", "cost_posted", "cost_reversed", "wip_cost_posted"],
                capability: VIEW,
                body: "Factory inventory cost and custom-job Work in Progress relief events arrive idempotently into staging. Read finance.ledger.inventory.summary.get, finance.ledger.inventory.event.list (status=held) and finance.ledger.inventory.wip_relief.list to see unmapped role pairs or cost-center exceptions. Configure active asset inventory accounts and counterpart accounts via finance.ledger.inventory.mapping.set, ensure any required cost_center dimension values exist in finance.ledger.dimension.value.create, and post summarised entries per (period, effective_date, account, cost_center) with finance.ledger.inventory.post. For relief history older than event retention, reconcile each job and currency with finance.ledger.inventory.wip_relief.reconcile before posting gaps. Period close posts mapped events automatically and refuses if any held events remain for that period.",
            }],
        },
    )
}
