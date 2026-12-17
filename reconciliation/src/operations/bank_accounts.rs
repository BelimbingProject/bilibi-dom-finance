//! Bank account list, get, create, and update agent operations.
use super::{authorize_op, company, failure, fence, owner, positive_id, require_writable_op};
use crate::{
    bank_accounts, currency, BankAccountEdit, NewBankAccount, ReconciliationError, Result,
    MANAGE_BANK_ACCOUNTS, MODULE, VIEW,
};
use bilibi_agent_api::{
    CreatedRecord, OperationClient, OperationFuture, ReadHandler, WriteHandler,
};
use bilibi_database::MutationTransaction;
use bilibi_finance_ledger::EntryQuery;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::collections::HashMap;

fn new_bank_account_from_input(input: &Value) -> Result<NewBankAccount> {
    let ledger_account_id = positive_id(input, "ledger_account_id")?;
    let name = input["name"].as_str().unwrap_or("").to_owned();
    let currency_code = input["currency_code"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let import_mapping = input.get("import_mapping").cloned().unwrap_or(Value::Null);
    let charges_account_id = input["charges_account_id"].as_i64();
    let interest_account_id = input["interest_account_id"].as_i64();
    let match_window_days = input["match_window_days"]
        .as_i64()
        .and_then(|v| i32::try_from(v).ok());
    let active = input["active"].as_bool();
    let reason = input["reason"].as_str().map(str::to_owned);
    Ok(NewBankAccount {
        name,
        ledger_account_id,
        currency_code,
        import_mapping,
        charges_account_id,
        interest_account_id,
        match_window_days,
        active,
        reason,
    })
}

fn edit_bank_account_from_input(input: &Value) -> BankAccountEdit {
    let opt_account = |key: &str| match input.get(key) {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(v.as_i64()),
    };
    BankAccountEdit {
        name: input.get("name").and_then(Value::as_str).map(str::to_owned),
        currency_code: input
            .get("currency_code")
            .and_then(Value::as_str)
            .map(str::to_owned),
        charges_account_id: opt_account("charges_account_id"),
        interest_account_id: opt_account("interest_account_id"),
        match_window_days: input
            .get("match_window_days")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok()),
        import_mapping: input.get("import_mapping").cloned(),
        active: input.get("active").and_then(Value::as_bool),
        reason: input
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

pub(super) struct ListBankAccounts;
impl ReadHandler for ListBankAccounts {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company_id = company(s, input).map_err(failure)?;
            let sql = c.sql_client().await?;
            let records = owner()
                .map_err(failure)?
                .list_bank_accounts_on(sql, s, company_id)
                .await
                .map_err(failure)?;
            Ok(json!({ "records": records }).into())
        })
    }
}

pub(super) struct GetBankAccount;
impl ReadHandler for GetBankAccount {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let company_id = company(s, input).map_err(failure)?;
            let id = positive_id(input, "bank_account_id").map_err(failure)?;
            authorize_op(c, s, company_id, VIEW)
                .await
                .map_err(failure)?;
            let sql = c.sql_client().await?;
            let account = bank_accounts::find(sql, s.tenant(), company_id, id)
                .await
                .map_err(ReconciliationError::Failed)
                .map_err(failure)?
                .ok_or(ReconciliationError::BankAccountNotFound)
                .map_err(failure)?;
            let locked = owner
                .currency_locked_on(sql, s, company_id, &account)
                .await
                .map_err(failure)?;
            let book = owner
                .ledger
                .get_book_on(c, s, company_id)
                .await
                .map_err(ReconciliationError::from)
                .map_err(failure)?;
            let minor_units = currency::minor_units_for_op(c, &book, &account.currency_code)
                .await
                .map_err(ReconciliationError::Failed)
                .map_err(failure)?;
            Ok(json!({
                "record": account,
                "currency_locked": locked,
                "minor_units": minor_units.get(),
            })
            .into())
        })
    }
}

pub(super) struct CreateBankAccount;
impl WriteHandler for CreateBankAccount {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: "finance.reconciliation.bank_account",
            id_pointer: "/record/id",
        })
    }
    fn in_import_picker(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let company_id = company(s, input).map_err(failure)?;
            authorize_op(c, s, company_id, MANAGE_BANK_ACCOUNTS)
                .await
                .map_err(failure)?;
            require_writable_op(c, s, company_id, false)
                .await
                .map_err(failure)?;
            let new = new_bank_account_from_input(input).map_err(failure)?;
            let book = owner
                .ledger
                .get_book_on(c, s, company_id)
                .await
                .map_err(ReconciliationError::from)
                .map_err(failure)?;
            let chart: HashMap<_, _> = owner
                .ledger
                .list_accounts_on(c, s, company_id)
                .await
                .map_err(ReconciliationError::from)
                .map_err(failure)?
                .into_iter()
                .map(|a| (a.id, a))
                .collect();
            let sql = c.sql_client().await?;
            let valid =
                bank_accounts::validate_new(sql, s.tenant(), company_id, &book, &chart, &new)
                    .await
                    .map_err(ReconciliationError::Failed)
                    .map_err(failure)?
                    .map_err(ReconciliationError::Invalid)
                    .map_err(failure)?;
            let review = json!({
                "name": new.name.trim(),
                "ledger_account_id": new.ledger_account_id,
                "currency_code": valid.currency_code,
                "book_currency_code": book.currency_code,
                "is_foreign": valid.currency_code != book.currency_code,
            });
            fence(c, &json!({ "input": input, "review": review }), false).await?;
            Ok(json!({ "changes": review }).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let company_id = company(s, input).map_err(failure)?;
            authorize_op(tx.sql(), s, company_id, MANAGE_BANK_ACCOUNTS)
                .await
                .map_err(failure)?;
            require_writable_op(tx.sql(), s, company_id, true)
                .await
                .map_err(failure)?;
            let new = new_bank_account_from_input(input).map_err(failure)?;
            let book = owner
                .ledger
                .get_book_on(tx.sql(), s, company_id)
                .await
                .map_err(ReconciliationError::from)
                .map_err(failure)?;
            let chart: HashMap<_, _> = owner
                .ledger
                .list_accounts_on(tx.sql(), s, company_id)
                .await
                .map_err(ReconciliationError::from)
                .map_err(failure)?
                .into_iter()
                .map(|a| (a.id, a))
                .collect();
            let valid =
                bank_accounts::validate_new(tx.sql(), s.tenant(), company_id, &book, &chart, &new)
                    .await
                    .map_err(ReconciliationError::Failed)
                    .map_err(failure)?
                    .map_err(ReconciliationError::Invalid)
                    .map_err(failure)?;
            let review = json!({
                "name": new.name.trim(),
                "ledger_account_id": new.ledger_account_id,
                "currency_code": valid.currency_code,
                "book_currency_code": book.currency_code,
                "is_foreign": valid.currency_code != book.currency_code,
            });
            fence(tx.sql(), &json!({ "input": input, "review": review }), true).await?;
            let record = owner
                .create_bank_account_on(tx, s, company_id, &new)
                .await
                .map_err(failure)?;
            Ok(json!({
                "record": record,
                "path": format!("/finance/reconciliation/accounts/{}", record.id),
            })
            .into())
        })
    }
}

pub(super) struct UpdateBankAccount;
impl WriteHandler for UpdateBankAccount {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let company_id = company(s, input).map_err(failure)?;
            let id = positive_id(input, "bank_account_id").map_err(failure)?;
            authorize_op(c, s, company_id, MANAGE_BANK_ACCOUNTS)
                .await
                .map_err(failure)?;
            require_writable_op(c, s, company_id, false)
                .await
                .map_err(failure)?;
            let sql = c.sql_client().await?;
            let current = bank_accounts::find(sql, s.tenant(), company_id, id)
                .await
                .map_err(ReconciliationError::Failed)
                .map_err(failure)?
                .ok_or(ReconciliationError::BankAccountNotFound)
                .map_err(failure)?;
            let edit = edit_bank_account_from_input(input);
            let book = owner
                .ledger
                .get_book_on(c, s, company_id)
                .await
                .map_err(ReconciliationError::from)
                .map_err(failure)?;
            let chart: HashMap<_, _> = owner
                .ledger
                .list_accounts_on(c, s, company_id)
                .await
                .map_err(ReconciliationError::from)
                .map_err(failure)?
                .into_iter()
                .map(|a| (a.id, a))
                .collect();
            let has_entries = if edit.currency_code.is_some() {
                !owner
                    .ledger
                    .list_entries_on(
                        c,
                        s,
                        company_id,
                        &EntryQuery {
                            account_id: Some(current.ledger_account_id),
                            limit: Some(1),
                            ..EntryQuery::default()
                        },
                    )
                    .await
                    .map_err(ReconciliationError::from)
                    .map_err(failure)?
                    .is_empty()
            } else {
                false
            };
            let next = bank_accounts::validate_change(
                sql,
                s.tenant(),
                company_id,
                &book,
                &chart,
                &current,
                &edit,
                has_entries,
            )
            .await
            .map_err(ReconciliationError::Failed)
            .map_err(failure)?
            .map_err(ReconciliationError::Invalid)
            .map_err(failure)?;
            let review = match next {
                Some(n) => json!({ "changed": true, "after": n.account }),
                None => json!({ "changed": false, "after": current }),
            };
            fence(c, &json!({ "input": input, "review": review }), false).await?;
            Ok(json!({ "changes": review }).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let company_id = company(s, input).map_err(failure)?;
            let id = positive_id(input, "bank_account_id").map_err(failure)?;
            authorize_op(tx.sql(), s, company_id, MANAGE_BANK_ACCOUNTS)
                .await
                .map_err(failure)?;
            require_writable_op(tx.sql(), s, company_id, true)
                .await
                .map_err(failure)?;
            let current = bank_accounts::find(tx.sql(), s.tenant(), company_id, id)
                .await
                .map_err(ReconciliationError::Failed)
                .map_err(failure)?
                .ok_or(ReconciliationError::BankAccountNotFound)
                .map_err(failure)?;
            let edit = edit_bank_account_from_input(input);
            let book = owner
                .ledger
                .get_book_on(tx.sql(), s, company_id)
                .await
                .map_err(ReconciliationError::from)
                .map_err(failure)?;
            let chart: HashMap<_, _> = owner
                .ledger
                .list_accounts_on(tx.sql(), s, company_id)
                .await
                .map_err(ReconciliationError::from)
                .map_err(failure)?
                .into_iter()
                .map(|a| (a.id, a))
                .collect();
            let has_entries = if edit.currency_code.is_some() {
                !owner
                    .ledger
                    .list_entries_on(
                        tx.sql(),
                        s,
                        company_id,
                        &EntryQuery {
                            account_id: Some(current.ledger_account_id),
                            limit: Some(1),
                            ..EntryQuery::default()
                        },
                    )
                    .await
                    .map_err(ReconciliationError::from)
                    .map_err(failure)?
                    .is_empty()
            } else {
                false
            };
            let next = bank_accounts::validate_change(
                tx.sql(),
                s.tenant(),
                company_id,
                &book,
                &chart,
                &current,
                &edit,
                has_entries,
            )
            .await
            .map_err(ReconciliationError::Failed)
            .map_err(failure)?
            .map_err(ReconciliationError::Invalid)
            .map_err(failure)?;
            let review = match &next {
                Some(n) => json!({ "changed": true, "after": n.account }),
                None => json!({ "changed": false, "after": current }),
            };
            fence(tx.sql(), &json!({ "input": input, "review": review }), true).await?;
            let record = owner
                .update_bank_account_on(tx, s, company_id, id, &edit)
                .await
                .map_err(failure)?;
            Ok(json!({ "record": record }).into())
        })
    }
}
