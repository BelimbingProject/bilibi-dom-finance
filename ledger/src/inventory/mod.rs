//! Inventory-to-ledger accounting: idempotent staging of Factory inventory
//! cost events (`factory/inventory.cost_posted` v1 and
//! `factory/inventory.cost_reversed` v1) and custom-job Work in Progress
//! relief events (`factory/production_execution.wip_cost_posted` v1),
//! per-company `(account_role, counterpart_role)` account mappings, set-based
//! summarised GL posting per `(company, period, effective_date, account,
//! cost_center)`, per-job/per-currency relief history reconciliation,
//! unmapped/held exception surfacing, period-close guards, daily scheduled
//! sweeps, and line-level drill-down for the Auditor Pack.
mod classify;
mod mappings;
mod operations;
mod posting;
mod queries;
mod reconcile;
mod schedule;
mod subscriber;
mod wip_relief;

pub use reconcile::{
    FactoryWipReliefInput, ManualWipLedgerEntry, WipReliefOrderReconciliation,
    WipReliefReconciliationOptions, WipReliefReconciliationPreview, WipReliefReconciliationResult,
};
pub use wip_relief::{
    WipReliefEventQuery, WipReliefEventRecord, WIP_COST_POSTED_EVENT, WIP_COST_SUBSCRIBER,
};

pub(crate) use classify::preview_period_on;
pub(crate) use posting::post_period_on;
pub(crate) use schedule::{InventoryPostingSweep, SWEEP_SERVICE};

use crate::{authorize, Ledger, LedgerError, Money, Result, MANAGE_ACCOUNTS, POST_ENTRIES, VIEW};
use bilibi_database::{Db, Error};
use bilibi_tenancy::Scope;
use jiff::{civil::Date, Timestamp};
use serde::{Deserialize, Serialize};

/// System principal declared for the daily inventory posting job.
pub const INVENTORY_PRINCIPAL: &str = "finance-ledger-inventory";

/// Entry owner module recorded on summarised inventory journal entries.
pub(crate) const OWNER_MODULE: &str = crate::MODULE;

/// Factory inventory asset role classification (`factory/inventory` v1 contract).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InventoryAccountRole {
    RawMaterial,
    WorkInProgress,
    FinishedGoods,
}

impl InventoryAccountRole {
    pub const ALL: [Self; 3] = [Self::RawMaterial, Self::WorkInProgress, Self::FinishedGoods];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RawMaterial => "raw_material",
            Self::WorkInProgress => "work_in_progress",
            Self::FinishedGoods => "finished_goods",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::RawMaterial => "Raw material",
            Self::WorkInProgress => "Work in progress",
            Self::FinishedGoods => "Finished goods",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "raw_material" => Some(Self::RawMaterial),
            "work_in_progress" => Some(Self::WorkInProgress),
            "finished_goods" => Some(Self::FinishedGoods),
            _ => None,
        }
    }
}

/// Factory inventory offsetting role classification (`factory/inventory` v1 contract).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InventoryCounterpartRole {
    GoodsReceivedNotInvoiced,
    WorkInProgress,
    CostOfGoodsSold,
    Variance,
    InventoryTransfer,
}

impl InventoryCounterpartRole {
    pub const ALL: [Self; 5] = [
        Self::GoodsReceivedNotInvoiced,
        Self::WorkInProgress,
        Self::CostOfGoodsSold,
        Self::Variance,
        Self::InventoryTransfer,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GoodsReceivedNotInvoiced => "goods_received_not_invoiced",
            Self::WorkInProgress => "work_in_progress",
            Self::CostOfGoodsSold => "cost_of_goods_sold",
            Self::Variance => "variance",
            Self::InventoryTransfer => "inventory_transfer",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::GoodsReceivedNotInvoiced => "Goods received not invoiced",
            Self::WorkInProgress => "Work in progress",
            Self::CostOfGoodsSold => "Cost of goods sold",
            Self::Variance => "Variance",
            Self::InventoryTransfer => "Inventory transfer",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "goods_received_not_invoiced" => Some(Self::GoodsReceivedNotInvoiced),
            "work_in_progress" => Some(Self::WorkInProgress),
            "cost_of_goods_sold" => Some(Self::CostOfGoodsSold),
            "variance" => Some(Self::Variance),
            "inventory_transfer" => Some(Self::InventoryTransfer),
            _ => None,
        }
    }
}

/// One company's GL account mapping for an `(account_role, counterpart_role)` pair.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InventoryMapping {
    pub id: i64,
    pub account_role: InventoryAccountRole,
    pub counterpart_role: InventoryCounterpartRole,
    pub inventory_account_id: i64,
    pub inventory_account_code: String,
    pub inventory_account_name: String,
    pub counterpart_account_id: i64,
    pub counterpart_account_code: String,
    pub counterpart_account_name: String,
    #[serde(serialize_with = "crate::as_text")]
    pub created_at: Timestamp,
    #[serde(serialize_with = "crate::as_text")]
    pub updated_at: Timestamp,
}

/// Input to create or update an inventory role mapping.
#[derive(Clone, Debug)]
pub struct NewInventoryMapping {
    pub account_role: InventoryAccountRole,
    pub counterpart_role: InventoryCounterpartRole,
    pub inventory_account_id: i64,
    pub counterpart_account_id: i64,
    pub reason: Option<String>,
}

/// Append-only audit entry for an inventory mapping change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InventoryMappingChange {
    pub id: i64,
    pub mapping_id: i64,
    pub action: String,
    pub account_role: InventoryAccountRole,
    pub counterpart_role: InventoryCounterpartRole,
    pub old_inventory_account_id: Option<i64>,
    pub new_inventory_account_id: Option<i64>,
    pub old_counterpart_account_id: Option<i64>,
    pub new_counterpart_account_id: Option<i64>,
    pub reason: Option<String>,
    pub changed_by_user_id: i64,
    pub changed_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "crate::as_text")]
    pub changed_at: Timestamp,
}

/// One staged Factory inventory cost event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InventoryEventRecord {
    pub id: i64,
    pub base_event_id: i64,
    pub event_key: String,
    pub event_name: String,
    pub movement_id: String,
    pub cost_entry_id: i64,
    pub transaction_id: i64,
    pub transaction_entry_id: i64,
    pub movement_kind: String,
    pub transaction_kind: String,
    pub entry_kind: String,
    pub cost_source: String,
    pub item_id: i64,
    pub sku: String,
    pub lot_id: Option<i64>,
    pub lot_code: Option<String>,
    pub lot_kind: Option<String>,
    pub quantity: String,
    pub native_unit_code: String,
    pub unit_cost: String,
    pub amount: String,
    pub currency_code: String,
    #[serde(serialize_with = "crate::as_text")]
    pub effective_date: Date,
    pub period: String,
    pub closing_id: Option<i64>,
    pub closing_run_number: Option<i32>,
    pub account_role: InventoryAccountRole,
    pub counterpart_role: InventoryCounterpartRole,
    pub cost_center: Option<String>,
    pub reverses_transaction_id: Option<i64>,
    pub reverses_movement_id: Option<String>,
    pub reversal_reason: Option<String>,
    pub status: String,
    pub hold_code: Option<String>,
    pub hold_message: Option<String>,
    pub batch_id: Option<i64>,
    pub inventory_batch_line_id: Option<i64>,
    pub counterpart_batch_line_id: Option<i64>,
    #[serde(serialize_with = "crate::as_text")]
    pub received_at: Timestamp,
    #[serde(serialize_with = "crate::as_optional_text")]
    pub posted_at: Option<Timestamp>,
}

/// Filter and pagination options for [`Ledger::list_inventory_events`].
#[derive(Clone, Debug, Default)]
pub struct InventoryEventQuery {
    pub period: Option<String>,
    pub status: Option<String>,
    pub hold_code: Option<String>,
    pub batch_id: Option<i64>,
    pub batch_line_id: Option<i64>,
    pub entry_id: Option<i64>,
    pub entry_line_id: Option<i64>,
    pub search: Option<String>,
    pub after_id: Option<i64>,
    pub limit: Option<u32>,
}

/// One summarised inventory posting batch (one per company, period, effective date and run).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InventoryBatch {
    pub id: i64,
    pub period: String,
    #[serde(serialize_with = "crate::as_text")]
    pub entry_date: Date,
    pub currency_code: String,
    pub entry_id: Option<i64>,
    pub entry_number: Option<i64>,
    pub status: String,
    pub event_count: i32,
    pub total_debit: Money,
    pub total_credit: Money,
    pub posted_by_user_id: i64,
    pub posted_by_impersonator_id: Option<i64>,
    #[serde(serialize_with = "crate::as_text")]
    pub posted_at: Timestamp,
}

/// One summarised journal line inside an [`InventoryBatch`], linking back to source events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InventoryBatchLine {
    pub id: i64,
    pub batch_id: i64,
    pub entry_id: Option<i64>,
    pub entry_line_id: Option<i64>,
    pub line_number: Option<i32>,
    pub account_id: i64,
    pub account_code: String,
    pub account_name: String,
    pub cost_center: Option<String>,
    pub dimension_id: Option<i64>,
    pub dimension_value_id: Option<i64>,
    pub debit: Money,
    pub credit: Money,
    pub raw_net_amount: String,
    pub event_count: i32,
}

/// A posting batch together with its summarised lines.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InventoryBatchDetail {
    pub batch: InventoryBatch,
    pub lines: Vec<InventoryBatchLine>,
}

/// A planned batch in a posting dry-run preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlannedInventoryBatch {
    pub period: String,
    #[serde(serialize_with = "crate::as_text")]
    pub entry_date: Date,
    pub event_count: i64,
    pub total_debit: Money,
    pub total_credit: Money,
    pub net_zero: bool,
    pub lines: Vec<PlannedInventoryLine>,
}

/// One planned line inside a [`PlannedInventoryBatch`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlannedInventoryLine {
    pub account_id: i64,
    pub account_code: String,
    pub account_name: String,
    pub cost_center: Option<String>,
    pub dimension_id: Option<i64>,
    pub dimension_value_id: Option<i64>,
    pub debit: Money,
    pub credit: Money,
    pub raw_net_amount: String,
    pub event_count: i64,
}

/// Held-event breakdown by code and message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HeldSummary {
    pub hold_code: String,
    pub hold_message: String,
    pub count: i64,
}

/// An unmapped `(account_role, counterpart_role)` pair referenced by unposted events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UnmappedRolePair {
    pub account_role: InventoryAccountRole,
    pub counterpart_role: InventoryCounterpartRole,
    pub count: i64,
}

/// Dry-run preview of posting unposted inventory events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InventoryPostPreview {
    pub candidate_count: i64,
    pub to_post_count: i64,
    pub held_count: i64,
    pub batches: Vec<PlannedInventoryBatch>,
    pub held_groups: Vec<HeldSummary>,
    pub unmapped_pairs: Vec<UnmappedRolePair>,
}

/// Outcome of posting inventory events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InventoryPostResult {
    pub posted_batches: Vec<InventoryBatch>,
    pub posted_events: i64,
    pub held_events: i64,
}

/// Per-period inventory staging summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PeriodInventoryStatus {
    pub period: String,
    pub pending_count: i64,
    pub held_count: i64,
    pub posted_count: i64,
}

/// Overall company inventory staging summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InventorySummary {
    pub book_open: bool,
    pub currency_code: Option<String>,
    pub minor_units: Option<i64>,
    pub pending_count: i64,
    pub held_count: i64,
    pub posted_count: i64,
    pub unmapped_pairs: Vec<UnmappedRolePair>,
    pub held_by_code: Vec<HeldSummary>,
    pub periods: Vec<PeriodInventoryStatus>,
}

impl Ledger {
    /// Lists the company's inventory role-to-account mappings (`finance.ledger.view`).
    pub async fn list_inventory_mappings(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<InventoryMapping>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        mappings::list(&**client, scope.tenant(), company_id).await
    }

    /// The accounts the company maps as goods received not invoiced
    /// (`finance.ledger.view`). A receipt credits one, so a supplier bill for
    /// stock debits it instead of a purchases account, or the cost is counted
    /// twice.
    pub async fn goods_received_accounts(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<i64>> {
        let client = db.get().await.map_err(Error::from)?;
        self.goods_received_accounts_on(&**client, scope, company_id)
            .await
    }

    /// The same read on the caller's connection, for a record owner checking
    /// a line's account under its company write lock.
    pub async fn goods_received_accounts_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<i64>> {
        crate::agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        mappings::goods_received_accounts(client, scope.tenant(), company_id).await
    }

    /// Creates or updates an `(account_role, counterpart_role)` mapping
    /// (`finance.ledger.accounts.manage`).
    pub async fn set_inventory_mapping(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        new: &NewInventoryMapping,
    ) -> Result<InventoryMapping> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_ACCOUNTS],
                "finance.ledger.set_inventory_mapping",
            )
            .await?;
        let mapping = mappings::upsert_on(&mut tx, scope, company_id, new).await?;
        tx.commit().await?;
        Ok(mapping)
    }

    /// Removes an inventory role mapping (`finance.ledger.accounts.manage`).
    pub async fn remove_inventory_mapping(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        account_role: InventoryAccountRole,
        counterpart_role: InventoryCounterpartRole,
        reason: Option<&str>,
    ) -> Result<()> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_ACCOUNTS],
                "finance.ledger.remove_inventory_mapping",
            )
            .await?;
        mappings::remove_on(
            &mut tx,
            scope,
            company_id,
            account_role,
            counterpart_role,
            reason,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Lists inventory mapping change history (`finance.ledger.view`).
    pub async fn list_inventory_mapping_changes(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        after: Option<i64>,
        limit: Option<u32>,
    ) -> Result<Vec<InventoryMappingChange>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        mappings::list_changes(&**client, scope.tenant(), company_id, after, limit).await
    }

    /// Lists staged inventory events (`finance.ledger.view`).
    pub async fn list_inventory_events(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: &InventoryEventQuery,
    ) -> Result<Vec<InventoryEventRecord>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        queries::list_events(&**client, scope.tenant(), company_id, query).await
    }

    /// Lists staged custom-job Work in Progress relief movements (`finance.ledger.view`).
    pub async fn list_wip_relief_events(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: &WipReliefEventQuery,
    ) -> Result<Vec<WipReliefEventRecord>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        wip_relief::list_events(&**client, scope.tenant(), company_id, query).await
    }

    /// Previews per-job and per-currency reconciliation of Factory's append-only
    /// custom-job Work in Progress relief history against staged/posted Finance
    /// records and manual ledger entries (`finance.ledger.view`).
    pub async fn preview_wip_relief_reconciliation(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        entries: &[FactoryWipReliefInput],
        options: WipReliefReconciliationOptions,
    ) -> Result<WipReliefReconciliationPreview> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        reconcile::preview_on(&**client, scope.tenant(), company_id, entries, options).await
    }

    /// Reconciles custom-job Work in Progress relief history per job and currency,
    /// stages missing movements (including entries older than `base/events`
    /// retention), and optionally posts ready batches in one audited transaction
    /// (`finance.ledger.entries.post`).
    pub async fn reconcile_wip_reliefs(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        entries: &[FactoryWipReliefInput],
        options: WipReliefReconciliationOptions,
    ) -> Result<WipReliefReconciliationResult> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[POST_ENTRIES],
                "finance.ledger.reconcile_wip_reliefs",
            )
            .await?;
        let result = reconcile::reconcile_on(&mut tx, scope, company_id, entries, options).await?;
        tx.commit().await?;
        Ok(result)
    }

    /// Reads company inventory staging summary (`finance.ledger.view`).
    pub async fn inventory_summary(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        period: Option<&str>,
    ) -> Result<InventorySummary> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        queries::summary(&**client, scope.tenant(), company_id, period).await
    }

    /// Lists summarised inventory posting batches (`finance.ledger.view`).
    pub async fn list_inventory_batches(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        period: Option<&str>,
        after_id: Option<i64>,
        limit: Option<u32>,
    ) -> Result<Vec<InventoryBatch>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        queries::list_batches(
            &**client,
            scope.tenant(),
            company_id,
            period,
            after_id,
            limit,
        )
        .await
    }

    /// Reads one summarised inventory batch and its lines (`finance.ledger.view`).
    pub async fn get_inventory_batch(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        batch_id: i64,
    ) -> Result<InventoryBatchDetail> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        queries::get_batch(&**client, scope.tenant(), company_id, batch_id)
            .await?
            .ok_or(LedgerError::InventoryBatchNotFound)
    }

    /// Posts all ready unposted inventory events for the company (optionally for
    /// a single `YYYY-MM` period) into summarised GL journal entries
    /// (`finance.ledger.entries.post`).
    pub async fn post_inventory_events(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        period: Option<&str>,
    ) -> Result<InventoryPostResult> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                &[POST_ENTRIES],
                "finance.ledger.post_inventory_events",
            )
            .await?;
        let result = posting::post_company_on(&mut tx, scope, company_id, period).await?;
        tx.commit().await?;
        Ok(result)
    }
}

pub(crate) fn valid_period_str(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let b = trimmed.as_bytes();
    if b.len() != 7
        || b[4] != b'-'
        || !b[..4].iter().all(u8::is_ascii_digit)
        || !b[5..].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let year: i32 = trimmed[0..4].parse().ok()?;
    let month: i32 = trimmed[5..7].parse().ok()?;
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    Some(trimmed.to_owned())
}

pub(crate) fn fold_closing_balances(
    existing: Vec<crate::periods::ClosingBalance>,
    accounts: &[crate::Account],
    year: &crate::FiscalYear,
    previews: &[InventoryPostPreview],
) -> Vec<crate::periods::ClosingBalance> {
    let by_id: std::collections::BTreeMap<i64, &crate::Account> =
        accounts.iter().map(|a| (a.id, a)).collect();
    let mut merged: std::collections::BTreeMap<(i64, Vec<(i64, i64)>), rust_decimal::Decimal> =
        std::collections::BTreeMap::new();
    for b in existing {
        let key = b
            .dimensions
            .iter()
            .map(|d| (d.dimension_id, d.value_id))
            .collect();
        *merged.entry((b.account_id, key)).or_default() += b.net;
    }
    for preview in previews {
        for batch in &preview.batches {
            if batch.entry_date < year.start_date || batch.entry_date > year.end_date {
                continue;
            }
            for line in &batch.lines {
                let Some(acc) = by_id.get(&line.account_id) else {
                    continue;
                };
                if !matches!(
                    acc.account_type,
                    crate::AccountType::Income | crate::AccountType::Expense
                ) {
                    continue;
                }
                let net = line.debit.amount() - line.credit.amount();
                if net.is_zero() {
                    continue;
                }
                let dims = match (line.dimension_id, line.dimension_value_id) {
                    (Some(dim_id), Some(val_id)) => vec![(dim_id, val_id)],
                    _ => Vec::new(),
                };
                *merged.entry((line.account_id, dims)).or_default() += net;
            }
        }
    }
    struct SortableBalance {
        code: String,
        dims: Vec<(i64, i64)>,
        balance: crate::periods::ClosingBalance,
    }
    let mut out: Vec<SortableBalance> = merged
        .into_iter()
        .filter(|(_, net)| !net.is_zero())
        .map(|((account_id, dims), net)| {
            let code = by_id
                .get(&account_id)
                .map_or_else(String::new, |a| a.code.clone());
            let dimensions = dims
                .iter()
                .map(|&(dimension_id, value_id)| crate::LineDimensionTag {
                    dimension_id,
                    value_id,
                })
                .collect();
            SortableBalance {
                code,
                dims,
                balance: crate::periods::ClosingBalance {
                    account_id,
                    net,
                    dimensions,
                },
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.code
            .cmp(&b.code)
            .then_with(|| a.dims.len().cmp(&b.dims.len()))
            .then_with(|| a.dims.cmp(&b.dims))
    });
    out.into_iter().map(|entry| entry.balance).collect()
}
