//! Unmatched items, reconciliation preview/get, and statement-line charge or
//! interest posting agent operations.
use super::{
    authorize_op, company, failure, fence, owner, parse_optional_rate, positive_id,
    require_writable_op,
};
use crate::{
    bank_accounts, currency, matching, reconciliations, FieldError, Pins, PostLine, Reconciliation,
    ReconciliationError, Result, MODULE, POST_STATEMENT_LINES, VIEW,
};
use bilibi_agent_api::{OperationClient, OperationFuture, ReadHandler, WriteHandler};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};

pub(super) struct ListUnmatched;
impl ReadHandler for ListUnmatched {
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
            let to = match input["to"]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                Some(raw) => Some(
                    raw.parse::<Date>()
                        .map_err(|_| ReconciliationError::InvalidOption)
                        .map_err(failure)?,
                ),
                None => None,
            };
            let sides = matching::unmatched(
                &owner.ledger,
                sql,
                s,
                company_id,
                &account,
                matching::Bounds {
                    to,
                    ..Default::default()
                },
            )
            .await
            .map_err(failure)?;
            let suggested = crate::suggestions::suggest(
                &sides.lines,
                &sides.entries,
                account.match_window_days,
            );
            Ok(json!({
                "bank_account": account,
                "lines": sides.lines,
                "entries": sides.entries,
                "opening_items": sides.opening_items,
                "currency_mismatches": sides.currency_mismatches,
                "suggestions": suggested.pairs,
                "group_suggestions": suggested.groups,
            })
            .into())
        })
    }
}

pub(super) struct PreviewReconciliation;
impl ReadHandler for PreviewReconciliation {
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
            let end_date = input["end_date"]
                .as_str()
                .and_then(|v| v.parse::<Date>().ok());
            let statement_balance = input["statement_balance"].as_str().unwrap_or("");
            let book = owner
                .ledger
                .get_book_on(c, s, company_id)
                .await
                .map_err(ReconciliationError::from)
                .map_err(failure)?;
            let units = currency::minor_units_for_op(c, &book, &account.currency_code)
                .await
                .map_err(ReconciliationError::Failed)
                .map_err(failure)?;
            let (end_date, balance) = reconciliations::opening(end_date, statement_balance, units)
                .map_err(ReconciliationError::Invalid)
                .map_err(failure)?;
            let preview = reconciliations::compute(
                &owner.ledger,
                sql,
                s,
                company_id,
                &account,
                end_date,
                balance,
                Pins::default(),
            )
            .await
            .map_err(failure)?;
            Ok(json!(preview).into())
        })
    }
}

pub(super) struct GetReconciliation;
impl ReadHandler for GetReconciliation {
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
            let id = positive_id(input, "reconciliation_id").map_err(failure)?;
            let sql = c.sql_client().await?;
            let record = owner()
                .map_err(failure)?
                .get_reconciliation_on(sql, s, company_id, id)
                .await
                .map_err(failure)?;
            Ok(json!({ "record": record }).into())
        })
    }
}

async fn prepare_post_line(
    owner: &Reconciliation,
    c: &dyn OperationClient,
    s: &Scope,
    company_id: i64,
    input: &Value,
) -> Result<(i64, PostLine, Value)> {
    authorize_op(c, s, company_id, POST_STATEMENT_LINES).await?;
    let line_id = positive_id(input, "statement_line_id")?;
    let kind = input["kind"].as_str().unwrap_or("").trim().to_owned();
    let description = input["description"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned);
    let explicit_rate = parse_optional_rate(input)?;
    let sql = c.sql_client().await?;
    let line = matching::find_line(sql, s.tenant(), company_id, line_id)
        .await?
        .ok_or(ReconciliationError::StatementLineNotFound)?;
    let account = bank_accounts::find(sql, s.tenant(), company_id, line.bank_account_id)
        .await?
        .ok_or(ReconciliationError::BankAccountNotFound)?;
    if !account.active {
        return Err(ReconciliationError::BankAccountInactive);
    }
    let counter_account_id = match kind.as_str() {
        "charge" => account
            .charges_account_id
            .ok_or(ReconciliationError::NoChargesAccount)?,
        "interest" => account
            .interest_account_id
            .ok_or(ReconciliationError::NoInterestAccount)?,
        _ => return Err(ReconciliationError::InvalidKind),
    };
    match kind.as_str() {
        "charge" if line.amount.is_positive() => return Err(ReconciliationError::NotACharge),
        "interest" if !line.amount.is_positive() => return Err(ReconciliationError::NotInterest),
        _ => {}
    }
    let (lines_taken, _) = matching::taken(sql, s.tenant(), company_id, account.id, None).await?;
    if lines_taken.contains(&line.id) {
        return Err(ReconciliationError::StatementLineMatched);
    }
    let book = owner.ledger.get_book_on(c, s, company_id).await?;
    let rate = currency::resolve_exchange_rate_on(
        &owner.ledger,
        c,
        s,
        company_id,
        &book,
        &account.currency_code,
        explicit_rate,
        line.line_date,
    )
    .await?;
    let absolute = line.amount.abs();
    let functional = if account.is_foreign() {
        let converted = currency::convert_to_functional(
            absolute.amount(),
            rate,
            book.minor_units,
            "exchange_rate",
        )?;
        if !converted.is_positive() {
            return Err(ReconciliationError::Invalid(vec![FieldError::new(
                "exchange_rate",
                "converts this amount to zero in the book currency",
            )]));
        }
        converted
    } else {
        absolute
    };
    let review = json!({
        "statement_line_id": line.id,
        "bank_account_id": account.id,
        "kind": kind,
        "entry_date": line.line_date.to_string(),
        "description": description.as_deref().unwrap_or(&line.description),
        "ledger_account_id": account.ledger_account_id,
        "counter_account_id": counter_account_id,
        "currency_code": account.currency_code,
        "book_currency_code": account.book_currency_code,
        "exchange_rate": rate.normalize().to_string(),
        "transaction_amount": absolute,
        "functional_amount": functional,
        "posts": true,
    });
    let post = PostLine {
        kind,
        description,
        exchange_rate: Some(rate),
    };
    Ok((line_id, post, review))
}

pub(super) struct PostStatementLine;
impl WriteHandler for PostStatementLine {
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
            require_writable_op(c, s, company_id, false)
                .await
                .map_err(failure)?;
            let (_, _, review) = prepare_post_line(owner, c, s, company_id, input)
                .await
                .map_err(failure)?;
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
            require_writable_op(tx.sql(), s, company_id, true)
                .await
                .map_err(failure)?;
            let (line_id, post, review) = prepare_post_line(owner, tx.sql(), s, company_id, input)
                .await
                .map_err(failure)?;
            fence(tx.sql(), &json!({ "input": input, "review": review }), true).await?;
            let posted = owner
                .post_statement_line_on(tx, s, company_id, line_id, &post)
                .await
                .map_err(failure)?;
            Ok(json!({ "record": posted }).into())
        })
    }
}
