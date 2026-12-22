//! Paying-company bank account numbers, bank/SWIFT codes and bank-assigned
//! payer IDs per ledger account, passed to [`crate::PaymentFileFormat`] exports
//! and confirmation parsers.
use crate::{
    agent_operations::authorize_on,
    join,
    settings::{account, bank_account_number, optional},
    store::{self, Table},
    Error, MutationTransaction, OperationClient, Payables, Result, MANAGE_SETTINGS, VIEW,
};
use bilibi_database::Db;
use bilibi_finance_ledger::AccountType;
use bilibi_tenancy::Scope;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_postgres::Row;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentBankAccount {
    pub id: i64,
    pub ledger_account_id: i64,
    pub bank_account_number: Option<String>,
    pub bank_code: Option<String>,
    pub payer_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaymentBankAccountInput {
    pub ledger_account_id: i64,
    #[serde(default)]
    pub bank_account_number: Option<String>,
    #[serde(default)]
    pub bank_code: Option<String>,
    #[serde(default)]
    pub payer_id: Option<String>,
}

fn from_row(row: &Row) -> PaymentBankAccount {
    PaymentBankAccount {
        id: row.get(0),
        ledger_account_id: row.get(1),
        bank_account_number: row.get(2),
        bank_code: row.get(3),
        payer_id: row.get(4),
    }
}

pub(crate) async fn find_by_ledger_account(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    ledger_account_id: i64,
) -> Result<Option<PaymentBankAccount>> {
    Ok(c.query_opt(
        "SELECT id, ledger_account_id, bank_account_number, bank_code, payer_id \
         FROM finance_payables_bank_accounts \
         WHERE tenant_id=$1 AND company_id=$2 AND ledger_account_id=$3",
        &[&tenant, &company, &ledger_account_id],
    )
    .await?
    .as_ref()
    .map(from_row))
}

pub(crate) async fn list_for_company(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
) -> Result<Vec<PaymentBankAccount>> {
    Ok(c.query(
        "SELECT id, ledger_account_id, bank_account_number, bank_code, payer_id \
         FROM finance_payables_bank_accounts \
         WHERE tenant_id=$1 AND company_id=$2 ORDER BY ledger_account_id",
        &[&tenant, &company],
    )
    .await?
    .iter()
    .map(from_row)
    .collect())
}

impl Payables {
    pub async fn get_payment_bank_account(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        ledger_account_id: i64,
    ) -> Result<Option<PaymentBankAccount>> {
        let c = db.get().await.map_err(Error::from)?;
        self.get_payment_bank_account_on(&**c, s, company, ledger_account_id)
            .await
    }

    pub(crate) async fn get_payment_bank_account_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        ledger_account_id: i64,
    ) -> Result<Option<PaymentBankAccount>> {
        authorize_on(c, s, company, VIEW).await?;
        find_by_ledger_account(c, s.tenant(), company, ledger_account_id).await
    }

    pub async fn list_payment_bank_accounts(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
    ) -> Result<Vec<PaymentBankAccount>> {
        let c = db.get().await.map_err(Error::from)?;
        self.list_payment_bank_accounts_on(&**c, s, company).await
    }

    pub(crate) async fn list_payment_bank_accounts_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
    ) -> Result<Vec<PaymentBankAccount>> {
        authorize_on(c, s, company, VIEW).await?;
        list_for_company(c, s.tenant(), company).await
    }

    pub async fn put_payment_bank_account(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        input: &PaymentBankAccountInput,
    ) -> Result<PaymentBankAccount> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                MANAGE_SETTINGS,
                "finance.payables.bank_account.put",
            )
            .await?;
        let saved = self
            .put_payment_bank_account_on(&mut tx, s, company, input)
            .await?;
        tx.commit().await?;
        Ok(saved)
    }

    pub(crate) async fn validate_payment_bank_account(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &PaymentBankAccountInput,
    ) -> Result<(Option<PaymentBankAccount>, PaymentBankAccountInput)> {
        let accounts = self.ledger.list_accounts_on(c, s, company).await?;
        account(
            &accounts,
            input.ledger_account_id,
            "ledger_account_id",
            &[AccountType::Asset, AccountType::Liability],
        )?;
        let normalized = PaymentBankAccountInput {
            ledger_account_id: input.ledger_account_id,
            bank_account_number: bank_account_number(&input.bank_account_number)?,
            bank_code: optional(&input.bank_code, "bank_code", 32)?,
            payer_id: optional(&input.payer_id, "payer_id", 64)?,
        };
        let previous =
            find_by_ledger_account(c, s.tenant(), company, input.ledger_account_id).await?;
        Ok((previous, normalized))
    }

    pub(crate) async fn put_payment_bank_account_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &PaymentBankAccountInput,
    ) -> Result<PaymentBankAccount> {
        join(tx, s, company, MANAGE_SETTINGS).await?;
        let (previous, next) = self
            .validate_payment_bank_account(tx.sql(), s, company, input)
            .await?;
        if let Some(prev) = &previous {
            if prev.bank_account_number == next.bank_account_number
                && prev.bank_code == next.bank_code
                && prev.payer_id == next.payer_id
            {
                return Ok(prev.clone());
            }
        }
        let tenant = s.tenant();
        let prev_id = previous.as_ref().map(|p| p.id);
        let ledger_account_id = next.ledger_account_id;
        let bank_account_number = next.bank_account_number;
        let bank_code = next.bank_code;
        let payer_id = next.payer_id;

        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                let id = if let Some(id) = prev_id {
                    let before = store::raw(sql, Table::BankAccounts, tenant, company, id).await?;
                    sql.execute(
                        "UPDATE finance_payables_bank_accounts \
                         SET bank_account_number=$4, bank_code=$5, payer_id=$6, \
                             updated_at=timezone('UTC',clock_timestamp()) \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                        &[
                            &tenant,
                            &company,
                            &id,
                            &bank_account_number,
                            &bank_code,
                            &payer_id,
                        ],
                    )
                    .await?;
                    let after = store::raw(sql, Table::BankAccounts, tenant, company, id).await?;
                    changes.push(store::update_change(Table::BankAccounts, id, before, after));
                    id
                } else {
                    let (row, change) = store::insert(
                        sql,
                        Table::BankAccounts,
                        json!({
                            "tenant_id": tenant,
                            "company_id": company,
                            "ledger_account_id": ledger_account_id,
                            "bank_account_number": bank_account_number,
                            "bank_code": bank_code,
                            "payer_id": payer_id,
                        }),
                    )
                    .await?;
                    changes.push(change);
                    row["id"].as_i64().ok_or(Error::Invalid)?
                };
                Ok((
                    PaymentBankAccount {
                        id,
                        ledger_account_id,
                        bank_account_number,
                        bank_code,
                        payer_id,
                    },
                    changes,
                ))
            })
        })
        .await
        .map_err(Into::into)
    }
}
