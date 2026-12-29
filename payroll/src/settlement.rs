//! A payment already made to an employee. Always clear the actual credit,
//! even after a change of mappings or deactivation of the original liability.
use crate::{store, Payroll, PayrollError, Posting, Result, MODULE};
use bilibi_database::Error;
use bilibi_finance_ledger::{Account, AccountType, Entry, EntryOwner, LedgerError, Money};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use tokio_postgres::{Client, Transaction};

pub(crate) struct Claim {
    pub original: Posting,
    pub predecessor: i64,
    pub payable: i64,
    pub amount: Money,
    pub paid_on: Option<String>,
    pub reference: Option<String>,
    pub accounts: Vec<Account>,
    pub matches: Vec<Entry>,
}

impl Claim {
    pub fn owner(&self) -> EntryOwner {
        EntryOwner {
            module: MODULE.into(),
            record: format!("claim_settlement:{}", self.predecessor),
        }
    }
    pub fn accounts(&self) -> impl Iterator<Item = &Account> {
        self.accounts
            .iter()
            .filter(|a| a.postable() && a.account_type == AccountType::Asset)
    }
}

impl Payroll {
    pub(crate) async fn settlement_standing(
        &self,
        client: &Client,
        scope: &Scope,
        company: i64,
        rows: &mut [Value],
    ) -> Result<()> {
        let active = client.query(
            "SELECT s.claim_posting_id, s.entry_id, s.entry_number, s.source_kind='claim_link'
             FROM finance_payroll_posting_events s
             WHERE s.tenant_id=$1 AND s.company_id=$2 AND s.claim_posting_id IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM finance_payroll_posting_events r
                 WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.source_kind=s.source_kind
                   AND r.source_id=s.source_id AND r.event='reversed')
             AND NOT EXISTS (SELECT 1 FROM finance_payroll_posting_events n
                 WHERE n.tenant_id=$1 AND n.company_id=$2 AND n.claim_posting_id=s.claim_posting_id AND n.id>s.id)",
            &[&scope.tenant(),&company]).await?;
        let linked: Vec<i64> = active
            .iter()
            .filter(|r| r.get(3))
            .map(|r| r.get(1))
            .collect();
        let reversed = if linked.is_empty() {
            Some(Default::default())
        } else {
            match self
                .ledger
                .reversed_entry_ids_on(client, scope, company, &linked)
                .await
            {
                Ok(ids) => Some(ids),
                Err(LedgerError::Unauthorized) => None,
                Err(e) => return Err(e.into()),
            }
        };
        let mut by_post = HashMap::new();
        for r in active {
            let id: i64 = r.get(1);
            let linked: bool = r.get(3);
            if linked && reversed.as_ref().is_some_and(|ids| ids.contains(&id)) {
                continue;
            }
            by_post.insert(r.get::<_,i64>(0),json!({"entry_id":id,"entry_number":r.get::<_,i64>(2),"linked":linked,"verified":!linked||reversed.is_some()}));
        }
        for row in rows {
            if let Some(id) = row["posting"]["id"].as_i64() {
                row["settlement"] = by_post.remove(&id).unwrap_or(Value::Null);
            }
        }
        Ok(())
    }

    // The previous posted event is also the next owner's stable identity.
    // Approval and execution run this same check under the company lock.
    pub(crate) async fn next_settlement(
        &self,
        tx: &Transaction<'_>,
        scope: &Scope,
        company: i64,
        original: i64,
    ) -> Result<Option<i64>> {
        let last=tx.query_opt(
            "SELECT s.id,s.entry_id,s.source_kind,EXISTS (
                SELECT 1 FROM finance_payroll_posting_events r WHERE r.tenant_id=$1 AND r.company_id=$2
                AND r.source_kind=s.source_kind AND r.source_id=s.source_id AND r.event='reversed')
             FROM finance_payroll_posting_events s WHERE s.tenant_id=$1 AND s.company_id=$2
             AND s.claim_posting_id=$3 ORDER BY s.id DESC LIMIT 1",
            &[&scope.tenant(),&company,&original]).await?;
        let Some(last) = last else {
            return Ok(Some(original));
        };
        let reversed = if last.get::<_, &str>(2) == "claim_link" {
            self.ledger
                .get_entry_on(tx, scope, company, last.get(1))
                .await?
                .reversed_by_entry_id
                .is_some()
        } else {
            last.get(3)
        };
        Ok(reversed.then(|| last.get(0)))
    }

    pub(crate) async fn settlement_claim(
        &self,
        tx: &Transaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Claim> {
        let tenant = scope.tenant();
        let row=tx.query_opt(
            "SELECT c.reimbursed,(c.reimbursed_at AT TIME ZONE base_company_zone($1,$2))::date::text,c.payment_reference,p.id
             FROM finance_payroll_source_claims c LEFT JOIN finance_payroll_posting_events p
             ON p.tenant_id=c.tenant_id AND p.company_id=c.company_id AND p.source_kind='claim' AND p.source_id=c.claim_id AND p.event='posted'
             WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.claim_id=$3",
            &[&tenant,&company,&id]).await?.ok_or(PayrollError::SourceNotFound)?;
        if !row.get::<_, bool>(0) {
            return Err(refusal("Record the reimbursement in Claims first."));
        }
        let posting = row
            .get::<_, Option<i64>>(3)
            .ok_or_else(|| refusal("Post the claim first."))?;
        let original = store::posting(tx, tenant, company, posting).await?;
        let entry = self
            .ledger
            .get_entry_on(tx, scope, company, original.entry_id)
            .await?;
        if original.reversal.is_some() || entry.reversed_by_entry_id.is_some() {
            return Err(refusal("Review the reversed claim in Journals."));
        }
        let predecessor = self
            .next_settlement(tx, scope, company, posting)
            .await?
            .ok_or_else(|| refusal("Reload to see the settlement journal."))?;
        if entry.owner
            != Some(EntryOwner {
                module: MODULE.into(),
                record: format!("claim:{id}"),
            })
            || entry.lines.len() != 2
        {
            return Err(refusal("Check the original claim journal."));
        }
        let credit = entry
            .lines
            .iter()
            .find(|l| l.credit.is_positive())
            .ok_or(Error::Internal)?;
        let payable = credit.account_id;
        let amount = credit.credit;
        let accounts = self.ledger.list_accounts_on(tx, scope, company).await?;
        let assets: HashSet<_> = accounts
            .iter()
            .filter(|a| a.account_type == AccountType::Asset)
            .map(|a| a.id)
            .collect();
        let mut matches = self
            .ledger
            .manual_settlements_on(tx, scope, company, payable, amount)
            .await?;
        let ids: Vec<_> = matches.iter().map(|e| e.id).collect();
        let used:HashSet<i64>=tx.query("SELECT entry_id FROM finance_payroll_posting_events WHERE tenant_id=$1 AND company_id=$2 AND entry_id=ANY($3)",&[&tenant,&company,&ids]).await?.iter().map(|r|r.get(0)).collect();
        matches.retain(|e| {
            !used.contains(&e.id)
                && e.currency_code == entry.currency_code
                && e.lines
                    .iter()
                    .all(|l| l.transaction_currency_code == entry.currency_code)
                && e.lines.iter().any(|l| {
                    l.credit == amount && assets.contains(&l.account_id) && l.account_id != payable
                })
        });
        Ok(Claim {
            original,
            predecessor,
            payable,
            amount,
            paid_on: row.get(1),
            reference: row.get(2),
            accounts,
            matches,
        })
    }
}

pub(crate) fn refusal(message: &str) -> PayrollError {
    PayrollError::Invalid(vec![bilibi_finance_ledger::FieldError::new(
        "base", message,
    )])
}
