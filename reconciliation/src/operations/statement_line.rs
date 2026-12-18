//! Reviewed AI Connect contract for `finance.reconciliation.statement_line.create`.
//!
//! Adds one statement line onto an existing unfinalised bank statement within
//! the statement's period, enforcing duplicate detection, currency precision,
//! balance consistency, and finalised-reconciliation immutability.
use super::{authorize_op, company, failure, fence, owner, positive_id, require_writable_op};
use crate::{
    bank_accounts, currency,
    statement_import::parse_money_field,
    statement_lines::{
        insert_line_on, prepare_create_line_on, NewStatementLine, PreparedStatementLine,
    },
    statements, FieldError, Reconciliation, ReconciliationError, Result, IMPORT_STATEMENTS, MODULE,
    VIEW,
};
use bilibi_agent_api::{CreatedRecord, OperationClient, OperationFuture, WriteHandler};
use bilibi_database::MutationTransaction;
use bilibi_finance_ledger::MinorUnits;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};

pub(super) struct CreateStatementLine;

pub(super) fn statement_line_create_schema() -> Value {
    json!({
        "type": "object",
        "required": ["statement_id", "line_date", "description"],
        "properties": {
            "company_id": { "type": "integer", "minimum": 1 },
            "statement_id": { "type": "integer", "minimum": 1 },
            "line_date": { "type": "string", "format": "date" },
            "description": { "type": "string", "maxLength": 500 },
            "reference": { "type": "string", "maxLength": 100, "nullable": true },
            "amount": { "type": "string", "x-bilibi-money": true, "nullable": true, "description": "Signed amount: positive for money in (deposits), negative for money out (withdrawals)." },
            "debit": { "type": "string", "x-bilibi-money": true, "nullable": true, "description": "Money out (withdrawal) amount when not using signed amount." },
            "credit": { "type": "string", "x-bilibi-money": true, "nullable": true, "description": "Money in (deposit) amount when not using signed amount." },
            "running_balance": { "type": "string", "x-bilibi-money": true, "nullable": true }
        }
    })
}

fn parse_line_input(input: &Value, units: MinorUnits) -> Result<NewStatementLine> {
    let statement_id = positive_id(input, "statement_id")?;
    let date_raw = input["line_date"].as_str().unwrap_or("").trim();
    let line_date: Date = date_raw.parse().map_err(|_| {
        ReconciliationError::Invalid(vec![FieldError::new(
            "line_date",
            "must be a valid YYYY-MM-DD date",
        )])
    })?;
    let description = input["description"].as_str().unwrap_or("").to_owned();
    let reference = input["reference"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let opt_str = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let amount = match (opt_str("amount"), opt_str("debit"), opt_str("credit")) {
        (Some(_), Some(_), _) | (Some(_), _, Some(_)) => {
            return Err(ReconciliationError::Invalid(vec![FieldError::new(
                "amount",
                "provide either amount or debit/credit, not both",
            )]));
        }
        (Some(raw), None, None) => parse_money_field(raw, units, "amount")?,
        (None, Some(d), Some(c)) => {
            let debit = parse_money_field(d, units, "debit")?;
            let credit = parse_money_field(c, units, "credit")?;
            if !debit.is_zero() && !credit.is_zero() {
                return Err(ReconciliationError::Invalid(vec![FieldError::new(
                    "debit",
                    "both debit and credit cannot hold a non-zero amount",
                )]));
            }
            credit.abs() - debit.abs()
        }
        (None, Some(d), None) => -parse_money_field(d, units, "debit")?.abs(),
        (None, None, Some(c)) => parse_money_field(c, units, "credit")?.abs(),
        (None, None, None) => {
            return Err(ReconciliationError::Invalid(vec![FieldError::new(
                "amount",
                "provide amount (or debit/credit)",
            )]));
        }
    };
    let running_balance = opt_str("running_balance")
        .map(|raw| parse_money_field(raw, units, "running_balance"))
        .transpose()?;

    Ok(NewStatementLine {
        statement_id,
        line_date,
        description,
        reference,
        amount,
        running_balance,
    })
}

async fn evaluate_line_on(
    service: &Reconciliation,
    c: &dyn OperationClient,
    s: &Scope,
    company_id: i64,
    input: &Value,
) -> Result<(PreparedStatementLine, Value)> {
    authorize_op(c, s, company_id, IMPORT_STATEMENTS).await?;
    authorize_op(c, s, company_id, VIEW).await?;
    let statement_id = positive_id(input, "statement_id")?;
    let sql = c.sql_client().await.map_err(ReconciliationError::Failed)?;
    let statement = statements::find(sql, s.tenant(), company_id, statement_id, false)
        .await?
        .ok_or(ReconciliationError::StatementNotFound)?;
    let account = bank_accounts::find(sql, s.tenant(), company_id, statement.bank_account_id)
        .await?
        .ok_or(ReconciliationError::BankAccountNotFound)?;
    let book = service.ledger.get_book_on(c, s, company_id).await?;
    let units = currency::minor_units_for_op(c, &book, &account.currency_code).await?;
    let new = parse_line_input(input, units)?;
    let prepared = prepare_create_line_on(sql, s.tenant(), company_id, &new, units).await?;
    let review = json!({
        "company_id": company_id,
        "statement_id": prepared.statement.id,
        "statement_number": prepared.statement.statement_number,
        "bank_account_id": prepared.account.id,
        "bank_account_name": prepared.account.name,
        "currency_code": prepared.account.currency_code,
        "line_number": prepared.next_line_number,
        "line_date": prepared.line_date.to_string(),
        "description": prepared.description,
        "reference": prepared.reference,
        "amount": prepared.amount,
        "running_balance": prepared.running_balance,
        "previous_line_count": prepared.statement.line_count,
        "new_line_count": prepared.next_line_number,
        "previous_closing_balance": prepared.statement.closing_balance,
        "new_closing_balance": prepared.new_closing_balance,
    });
    Ok((prepared, review))
}

impl WriteHandler for CreateStatementLine {
    fn owner(&self) -> &'static str {
        MODULE
    }

    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: "finance.reconciliation.statement_line",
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
            let service = owner().map_err(failure)?;
            let company_id = company(s, input).map_err(failure)?;
            require_writable_op(c, s, company_id, false)
                .await
                .map_err(failure)?;
            let (_, review) = evaluate_line_on(service, c, s, company_id, input)
                .await
                .map_err(failure)?;
            fence(
                c,
                &json!({ "op": "statement_line.create", "review": review }),
                false,
            )
            .await?;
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
            let service = owner().map_err(failure)?;
            let company_id = company(s, input).map_err(failure)?;
            require_writable_op(tx.sql(), s, company_id, true)
                .await
                .map_err(failure)?;
            let (prepared, review) = evaluate_line_on(service, tx.sql(), s, company_id, input)
                .await
                .map_err(failure)?;
            fence(
                tx.sql(),
                &json!({ "op": "statement_line.create", "review": review }),
                true,
            )
            .await?;
            let (statement, line) = insert_line_on(tx, s.tenant(), company_id, &prepared)
                .await
                .map_err(failure)?;
            Ok(json!({
                "record": line,
                "statement": {
                    "id": statement.id,
                    "statement_number": statement.statement_number,
                    "line_count": statement.line_count,
                    "opening_balance": statement.opening_balance,
                    "closing_balance": statement.closing_balance,
                },
            })
            .into())
        })
    }
}
