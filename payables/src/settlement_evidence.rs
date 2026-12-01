//! Source allocation evidence for Payables settlements, exposed to sibling
//! domains through [`Payables::payment_settlement_evidence_on`].
use crate::{Payables, PayablesError, Result};
use bilibi_agent_api::OperationClient;
use bilibi_finance_ledger::Money;
use bilibi_tenancy::Scope;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PaymentAllocationAccount {
    pub account_id: i64,
    pub amount: Money,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PaymentAllocationBasis {
    pub document_id: i64,
    pub payable_account_id: i64,
    pub allocated_amount: Money,
    pub bill_total: Money,
    pub account_amounts: Vec<PaymentAllocationAccount>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PaymentSettlementEvidence {
    pub payment_id: i64,
    pub paid_from_account_id: i64,
    pub amount: Money,
    pub allocations: Vec<PaymentAllocationBasis>,
}

impl Payables {
    /// Authorized settlement allocation evidence for `payment_id` on the
    /// caller's connection, returning only account IDs and amounts.
    pub async fn payment_settlement_evidence_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        payment_id: i64,
        authority: &str,
    ) -> Result<PaymentSettlementEvidence> {
        if authority != crate::VIEW && authority != bilibi_finance_ledger::VIEW {
            return Err(PayablesError::InvalidOption);
        }
        crate::agent_operations::authorize_on(c, s, company, authority).await?;
        let p = crate::payments::payment(c, s.tenant(), company, payment_id).await?;
        let allocs = if let Some(orig_id) = p.reverses_payment_id {
            crate::payments::payment(c, s.tenant(), company, orig_id)
                .await?
                .allocations
        } else {
            p.allocations
        };
        let mut allocations = Vec::with_capacity(allocs.len());
        for alloc in allocs {
            let doc = crate::store::document(c, s.tenant(), company, alloc.document_id)
                .await?
                .ok_or(PayablesError::DocumentNotFound)?;
            let payable_account_id = doc.payable_account_id.ok_or(PayablesError::NotPostedBill)?;
            let mut by_account: BTreeMap<i64, Money> = BTreeMap::new();
            for line in &doc.lines {
                if !line.amount.is_zero() {
                    let slot = by_account.entry(line.account_id).or_insert(Money::ZERO);
                    *slot = *slot + line.amount;
                }
            }
            for tax in &doc.tax_lines {
                if !tax.tax_amount.is_zero() {
                    let slot = by_account.entry(tax.account_id).or_insert(Money::ZERO);
                    *slot = *slot + tax.tax_amount;
                }
            }
            let account_amounts = by_account
                .into_iter()
                .filter(|(_, amt)| !amt.is_zero())
                .map(|(account_id, amount)| PaymentAllocationAccount { account_id, amount })
                .collect();
            allocations.push(PaymentAllocationBasis {
                document_id: alloc.document_id,
                payable_account_id,
                allocated_amount: alloc.amount,
                bill_total: doc.total,
                account_amounts,
            });
        }
        Ok(PaymentSettlementEvidence {
            payment_id: p.id,
            paid_from_account_id: p.paid_from_account_id,
            amount: p.amount,
            allocations,
        })
    }
}
