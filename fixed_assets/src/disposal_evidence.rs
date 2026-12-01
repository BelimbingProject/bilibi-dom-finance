//! Disposal account evidence exposed to sibling modules through
//! [`FixedAssets::disposal_evidence_on`].
use crate::{FixedAssets, FixedAssetsError, Result};
use bilibi_agent_api::OperationClient;
use bilibi_finance_ledger::{MinorUnits, Money};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DisposalEvidence {
    pub event_id: i64,
    pub cost_account_id: i64,
    pub accumulated_account_id: i64,
    pub gain_account_id: i64,
    pub loss_account_id: i64,
    pub proceeds: Money,
}

impl FixedAssets {
    /// Authorized disposal account evidence for `event_id` on the caller's
    /// connection, returning `None` for missing or non-disposal events.
    pub async fn disposal_evidence_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        event_id: i64,
        authority: &str,
    ) -> Result<Option<DisposalEvidence>> {
        if authority != crate::VIEW && authority != bilibi_finance_ledger::VIEW {
            return Err(FixedAssetsError::InvalidOption);
        }
        self.opening_authorize(c, s, company, authority).await?;
        let row = c
            .query_opt(
                "SELECT e.action, r.cost_account_id, r.accumulated_account_id, \
                        r.gain_account_id, r.loss_account_id, COALESCE(e.proceeds, 0) \
                 FROM finance_fixed_assets_events e \
                 JOIN finance_fixed_assets_assets a \
                   ON a.tenant_id = e.tenant_id AND a.company_id = e.company_id AND a.id = e.asset_id \
                 JOIN finance_fixed_assets_category_revisions r \
                   ON r.tenant_id = a.tenant_id AND r.company_id = a.company_id AND r.id = a.category_revision_id \
                 WHERE e.tenant_id = $1 AND e.company_id = $2 AND e.id = $3",
                &[&s.tenant(), &company, &event_id],
            )
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        if row.get::<_, String>(0) != "disposed" {
            return Ok(None);
        }
        let proceeds = Money::new(
            row.get::<_, Decimal>(5),
            MinorUnits::new(4).ok_or(bilibi_database::Error::Invalid)?,
        )
        .map_err(|_| FixedAssetsError::from(bilibi_database::Error::Invalid))?;
        Ok(Some(DisposalEvidence {
            event_id,
            cost_account_id: row.get(1),
            accumulated_account_id: row.get(2),
            gain_account_id: row.get(3),
            loss_account_id: row.get(4),
            proceeds,
        }))
    }
}
