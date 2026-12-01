//! Disposal account evidence exposed to sibling modules through
//! [`FixedAssets::disposal_evidence_on`] and
//! [`FixedAssets::list_disposal_evidence_on`].
use crate::{FixedAssets, FixedAssetsError, Result};
use bilibi_agent_api::OperationClient;
use bilibi_finance_ledger::{MinorUnits, Money};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Serialize;
use tokio_postgres::Row;

const DISPOSAL_SELECT: &str = "SELECT e.id, e.entry_id, e.entry_number, e.effective_date::text, \
    r.cost_account_id, r.accumulated_account_id, r.gain_account_id, r.loss_account_id, \
    COALESCE(e.proceeds, 0), rev.entry_number \
 FROM finance_fixed_assets_events e \
 JOIN finance_fixed_assets_assets a \
   ON a.tenant_id = e.tenant_id AND a.company_id = e.company_id AND a.id = e.asset_id \
 JOIN finance_fixed_assets_category_revisions r \
   ON r.tenant_id = a.tenant_id AND r.company_id = a.company_id AND r.id = a.category_revision_id \
 LEFT JOIN finance_fixed_assets_events rev \
   ON rev.tenant_id = e.tenant_id AND rev.company_id = e.company_id \
  AND rev.action = 'disposal_reversed' AND rev.reverses_event_id = e.id \
  AND ($4::bigint IS NULL OR rev.entry_number <= $4)";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DisposalEvidence {
    pub event_id: i64,
    pub entry_id: i64,
    pub entry_number: i64,
    #[serde(with = "crate::date_serde")]
    pub effective_date: Date,
    pub cost_account_id: i64,
    pub accumulated_account_id: i64,
    pub gain_account_id: i64,
    pub loss_account_id: i64,
    pub proceeds: Money,
    pub settlement_account_id: Option<i64>,
    pub reversed_entry_number: Option<i64>,
}

fn check_authority(authority: &str) -> Result<()> {
    if authority != crate::VIEW && authority != bilibi_finance_ledger::VIEW {
        return Err(FixedAssetsError::InvalidOption);
    }
    Ok(())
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
        check_authority(authority)?;
        self.opening_authorize(c, s, company, authority).await?;
        let row = c
            .query_opt(
                &format!(
                    "{DISPOSAL_SELECT} \
                     WHERE e.tenant_id = $1 AND e.company_id = $2 AND e.id = $3 \
                       AND e.action = 'disposed' \
                       AND e.entry_id IS NOT NULL AND e.entry_number IS NOT NULL"
                ),
                &[&s.tenant(), &company, &event_id, &None::<i64>],
            )
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let units = self.ledger.get_book_on(c, s, company).await?.minor_units;
        Ok(Some(self.build_evidence(c, s, company, units, &row).await?))
    }

    /// Authorized disposal evidence for all `disposed` events posted at or
    /// before `through_entry_number`, ordered by `(effective_date, entry_number)`.
    pub async fn list_disposal_evidence_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        through_entry_number: i64,
        authority: &str,
    ) -> Result<Vec<DisposalEvidence>> {
        check_authority(authority)?;
        self.opening_authorize(c, s, company, authority).await?;
        let rows = c
            .query(
                &format!(
                    "{DISPOSAL_SELECT} \
                     WHERE e.tenant_id = $1 AND e.company_id = $2 \
                       AND e.action = 'disposed' \
                       AND e.entry_id IS NOT NULL AND e.entry_number IS NOT NULL \
                       AND e.entry_number <= $3 \
                     ORDER BY e.effective_date ASC, e.entry_number ASC"
                ),
                &[
                    &s.tenant(),
                    &company,
                    &through_entry_number,
                    &Some(through_entry_number),
                ],
            )
            .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let units = self.ledger.get_book_on(c, s, company).await?.minor_units;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(self.build_evidence(c, s, company, units, row).await?);
        }
        Ok(out)
    }

    async fn build_evidence(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        units: MinorUnits,
        row: &Row,
    ) -> Result<DisposalEvidence> {
        let entry_id: i64 = row.get(1);
        let effective_date: Date = row
            .get::<_, String>(3)
            .parse()
            .map_err(|_| FixedAssetsError::from(bilibi_database::Error::Invalid))?;
        let accumulated_account_id: i64 = row.get(5);
        let loss_account_id: i64 = row.get(7);
        let proceeds = Money::new(row.get::<_, Decimal>(8), units)
            .map_err(|_| FixedAssetsError::from(bilibi_database::Error::Invalid))?;
        let settlement_account_id = if proceeds.is_positive() {
            let entry = self.ledger.get_entry_on(c, s, company, entry_id).await?;
            entry
                .lines
                .iter()
                .find(|l| {
                    l.debit == proceeds
                        && l.account_id != accumulated_account_id
                        && l.account_id != loss_account_id
                })
                .or_else(|| {
                    entry
                        .lines
                        .iter()
                        .find(|l| l.debit == proceeds && l.account_id != loss_account_id)
                })
                .map(|l| l.account_id)
        } else {
            None
        };
        Ok(DisposalEvidence {
            event_id: row.get(0),
            entry_id,
            entry_number: row.get(2),
            effective_date,
            cost_account_id: row.get(4),
            accumulated_account_id,
            gain_account_id: row.get(6),
            loss_account_id,
            proceeds,
            settlement_account_id,
            reversed_entry_number: row.get(9),
        })
    }
}
