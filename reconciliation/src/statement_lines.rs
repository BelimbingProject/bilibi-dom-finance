//! Single-line additions onto an existing unfinalised bank statement
//! (`finance.reconciliation.statement_line.create`).
//!
//! Validates tenant/company ownership, active bank account, that the statement
//! is not covered by any finalised reconciliation, that the line date falls
//! within the statement period and on/after any opening conversion date,
//! currency precision, duplicate fingerprint and `(date, amount, reference)`
//! uniqueness, and closing-balance consistency. Updates `line_count` (and
//! `closing_balance` when tracked) and inserts the new line atomically inside
//! the caller's [`MutationTransaction`].
use crate::{
    bank_accounts,
    import::{self, DESCRIPTION_LIMIT, REFERENCE_LIMIT},
    statements, BankAccount, DuplicateLine, FieldError, ReconciliationError, Result, Statement,
    StatementLine,
};
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_finance_ledger::{MinorUnits, Money};
use jiff::civil::Date;
use serde_json::{json, Value};
use tokio_postgres::GenericClient;

/// Validated input for creating a single line on an existing open statement.
#[derive(Clone, Debug)]
pub(crate) struct NewStatementLine {
    pub(crate) statement_id: i64,
    pub(crate) line_date: Date,
    pub(crate) description: String,
    pub(crate) reference: Option<String>,
    pub(crate) amount: Money,
    pub(crate) running_balance: Option<Money>,
}

/// Validated statement-line addition ready to preview or commit.
pub(crate) struct PreparedStatementLine {
    pub(crate) statement: Statement,
    pub(crate) account: BankAccount,
    pub(crate) next_line_number: i32,
    pub(crate) line_date: Date,
    pub(crate) description: String,
    pub(crate) reference: Option<String>,
    pub(crate) amount: Money,
    pub(crate) running_balance: Option<Money>,
    pub(crate) new_closing_balance: Option<Money>,
    pub(crate) fingerprint: String,
}

/// Validates a single-line addition against live DB state without writing.
pub(crate) async fn prepare_create_line_on(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    new: &NewStatementLine,
    units: MinorUnits,
) -> Result<PreparedStatementLine> {
    let statement = statements::find(client, tenant, company_id, new.statement_id, false)
        .await?
        .ok_or(ReconciliationError::StatementNotFound)?;
    let account = bank_accounts::find(client, tenant, company_id, statement.bank_account_id)
        .await?
        .ok_or(ReconciliationError::BankAccountNotFound)?;
    if !account.active {
        return Err(ReconciliationError::BankAccountInactive);
    }

    let source_kind: String = client
        .query_one(
            "SELECT source_kind FROM finance_reconciliation_statements \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&tenant, &company_id, &statement.id],
        )
        .await
        .map_err(Error::from)?
        .get(0);
    if source_kind != "rows" {
        return Err(ReconciliationError::StatementFileBacked);
    }

    // Refuse if any finalised reconciliation covers this statement or line date.
    let finalised = client
        .query_opt(
            "SELECT 1 FROM finance_reconciliation_reconciliations r \
             JOIN finance_reconciliation_reconciliation_events e ON e.reconciliation_id = r.id \
             WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.bank_account_id=$3 \
               AND e.action='finalised' \
               AND (e.through_statement_number >= $4 OR r.end_date >= $5::text::date OR r.end_date >= $6::text::date) \
             LIMIT 1",
            &[
                &tenant,
                &company_id,
                &account.id,
                &statement.statement_number,
                &statement.end_date.to_string(),
                &new.line_date.to_string(),
            ],
        )
        .await
        .map_err(Error::from)?
        .is_some();
    if finalised {
        return Err(ReconciliationError::StatementFinalised);
    }

    if new.line_date < statement.start_date || new.line_date > statement.end_date {
        return Err(ReconciliationError::Invalid(vec![FieldError::new(
            "line_date",
            format!(
                "must fall within the statement period {} to {}",
                statement.start_date, statement.end_date
            ),
        )]));
    }

    if let Some(row) = client
        .query_opt(
            "SELECT to_char(conversion_date,'YYYY-MM-DD') \
             FROM finance_reconciliation_opening_bridges \
             WHERE tenant_id=$1 AND company_id=$2 AND bank_account_id=$3 \
             ORDER BY id DESC LIMIT 1",
            &[&tenant, &company_id, &account.id],
        )
        .await
        .map_err(Error::from)?
    {
        let conv: Date = row
            .get::<_, String>(0)
            .parse()
            .map_err(|_| Error::Internal)?;
        if new.line_date < conv {
            return Err(ReconciliationError::Invalid(vec![FieldError::new(
                "line_date",
                format!("must be on or after the opening conversion date {conv}"),
            )]));
        }
    }

    let description = new.description.trim();
    if description.is_empty() || description.chars().count() > DESCRIPTION_LIMIT {
        return Err(ReconciliationError::Invalid(vec![FieldError::new(
            "description",
            format!("must be between 1 and {DESCRIPTION_LIMIT} characters"),
        )]));
    }
    let reference = new
        .reference
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.chars().count() > REFERENCE_LIMIT {
                Err(ReconciliationError::Invalid(vec![FieldError::new(
                    "reference",
                    format!("must be at most {REFERENCE_LIMIT} characters"),
                )]))
            } else {
                Ok(s.to_owned())
            }
        })
        .transpose()?;

    if new.amount.is_zero() {
        return Err(ReconciliationError::Invalid(vec![FieldError::new(
            "amount",
            "must be non-zero",
        )]));
    }
    let amount = Money::new(new.amount.amount(), units).map_err(|_| {
        ReconciliationError::Invalid(vec![FieldError::new(
            "amount",
            "has more decimal places than the bank account's currency",
        )])
    })?;

    if statement.line_count as usize >= import::MAX_LINES {
        return Err(ReconciliationError::TooManyLines(import::MAX_LINES));
    }

    let (running_balance, new_closing_balance) = match statement.closing_balance {
        Some(prev_closing) => {
            // If a subsequent statement already exists with an opening balance,
            // changing this statement's closing balance would break the chain.
            let chained = client
                .query_opt(
                    "SELECT 1 FROM finance_reconciliation_statements \
                     WHERE tenant_id=$1 AND company_id=$2 AND bank_account_id=$3 \
                       AND start_date > $4::text::date AND opening_balance IS NOT NULL \
                     LIMIT 1",
                    &[
                        &tenant,
                        &company_id,
                        &account.id,
                        &statement.end_date.to_string(),
                    ],
                )
                .await
                .map_err(Error::from)?
                .is_some();
            if chained {
                return Err(ReconciliationError::StatementBalanceChained);
            }
            let sum = prev_closing
                .amount()
                .checked_add(amount.amount())
                .ok_or_else(|| {
                    ReconciliationError::BalanceMismatch(
                        "statement closing balance exceeds currency bounds".into(),
                    )
                })?;
            let expected = Money::new(sum, units).map_err(|_| {
                ReconciliationError::BalanceMismatch(
                    "statement closing balance exceeds currency bounds".into(),
                )
            })?;
            if let Some(given) = new.running_balance {
                if given != expected {
                    return Err(ReconciliationError::Invalid(vec![FieldError::new(
                        "running_balance",
                        format!(
                            "expected {expected} (statement closing balance {prev_closing} plus line amount {amount})"
                        ),
                    )]));
                }
            }
            (Some(expected), Some(expected))
        }
        None => (new.running_balance, None),
    };

    let next_line_number = statement.line_count + 1;
    let existing_same: i64 = client
        .query_one(
            "SELECT count(*) FROM finance_reconciliation_statement_lines \
             WHERE tenant_id=$1 AND company_id=$2 AND statement_id=$3 \
               AND line_date=$4::text::date AND amount=$5 AND description=$6",
            &[
                &tenant,
                &company_id,
                &statement.id,
                &new.line_date.to_string(),
                &amount.amount(),
                &description,
            ],
        )
        .await
        .map_err(Error::from)?
        .get(0);
    let occurrence = usize::try_from(existing_same).unwrap_or(0) + 1;
    let fingerprint = import::line_fingerprint(
        new.line_date,
        description,
        reference.as_deref(),
        amount,
        running_balance,
        occurrence,
    );

    // Check fingerprint uniqueness on this bank account.
    if let Some(row) = client
        .query_opt(
            "SELECT s.statement_number, l.line_number \
             FROM finance_reconciliation_statement_lines l \
             JOIN finance_reconciliation_statements s ON s.id=l.statement_id AND s.company_id=l.company_id \
             WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.bank_account_id=$3 AND l.fingerprint=$4",
            &[&tenant, &company_id, &account.id, &fingerprint],
        )
        .await
        .map_err(Error::from)?
    {
        return Err(ReconciliationError::DuplicateLines(vec![DuplicateLine {
            row: 1,
            line_number: next_line_number,
            statement_number: row.get(0),
            statement_line_number: row.get(1),
        }]));
    }

    // Check `(date, amount, non-empty reference)` uniqueness on this bank account.
    if let Some(ref ref_text) = reference {
        if let Some(row) = client
            .query_opt(
                "SELECT s.statement_number, l.line_number \
                 FROM finance_reconciliation_statement_lines l \
                 JOIN finance_reconciliation_statements s ON s.id=l.statement_id AND s.company_id=l.company_id \
                 WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.bank_account_id=$3 \
                   AND l.line_date=$4::text::date AND l.amount=$5 \
                   AND l.reference IS NOT NULL AND lower(btrim(l.reference))=$6 \
                 LIMIT 1",
                &[
                    &tenant,
                    &company_id,
                    &account.id,
                    &new.line_date.to_string(),
                    &amount.amount(),
                    &ref_text.to_ascii_lowercase(),
                ],
            )
            .await
            .map_err(Error::from)?
        {
            return Err(ReconciliationError::DuplicateLines(vec![DuplicateLine {
                row: 1,
                line_number: next_line_number,
                statement_number: row.get(0),
                statement_line_number: row.get(1),
            }]));
        }
    }

    Ok(PreparedStatementLine {
        statement,
        account,
        next_line_number,
        line_date: new.line_date,
        description: description.to_owned(),
        reference,
        amount,
        running_balance,
        new_closing_balance,
        fingerprint,
    })
}

/// Atomically increments the parent statement's `line_count` (and updates
/// `closing_balance` when tracked) and inserts the new line inside `tx`.
pub(crate) async fn insert_line_on(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    company_id: i64,
    prepared: &PreparedStatementLine,
) -> Result<(Statement, StatementLine)> {
    let statement_id = prepared.statement.id;
    let bank_account_id = prepared.account.id;
    let old_count = prepared.statement.line_count;
    let new_count = prepared.next_line_number;
    let old_closing = prepared.statement.closing_balance.map(Money::amount);
    let new_closing = prepared.new_closing_balance.map(Money::amount);
    let line_date = prepared.line_date.to_string();
    let description = prepared.description.clone();
    let reference = prepared.reference.clone();
    let amount = prepared.amount.amount();
    let running_balance = prepared.running_balance.map(Money::amount);
    let fingerprint = prepared.fingerprint.clone();

    let line_id = tx
        .mutate(move |sql| {
            Box::pin(async move {
                sql.execute(
                    "UPDATE finance_reconciliation_statements \
                     SET line_count=$4, closing_balance=$5 \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                    &[
                        &tenant,
                        &company_id,
                        &statement_id,
                        &new_count,
                        &new_closing,
                    ],
                )
                .await?;
                let row = sql
                    .query_one(
                        "INSERT INTO finance_reconciliation_statement_lines(\
                            tenant_id,company_id,statement_id,bank_account_id,line_number,\
                            line_date,description,reference,amount,running_balance,fingerprint) \
                         VALUES($1,$2,$3,$4,$5,$6::text::date,$7,$8,$9,$10,$11) RETURNING id",
                        &[
                            &tenant,
                            &company_id,
                            &statement_id,
                            &bank_account_id,
                            &new_count,
                            &line_date,
                            &description,
                            &reference,
                            &amount,
                            &running_balance,
                            &fingerprint,
                        ],
                    )
                    .await?;
                let id: i64 = row.get(0);
                let changes = vec![
                    Change {
                        kind: "finance.reconciliation.statement".into(),
                        id: statement_id,
                        old: json!({
                            "line_count": old_count,
                            "closing_balance": old_closing.map(|v| v.to_string()),
                        }),
                        new: json!({
                            "line_count": new_count,
                            "closing_balance": new_closing.map(|v| v.to_string()),
                        }),
                    },
                    Change {
                        kind: "finance.reconciliation.statement_line".into(),
                        id,
                        old: Value::Null,
                        new: json!({
                            "company_id": company_id,
                            "statement_id": statement_id,
                            "bank_account_id": bank_account_id,
                            "line_number": new_count,
                            "line_date": line_date,
                            "description": description,
                            "reference": reference,
                            "amount": amount.to_string(),
                            "running_balance": running_balance.map(|v| v.to_string()),
                            "fingerprint": fingerprint,
                        }),
                    },
                ];
                Ok((id, changes))
            })
        })
        .await?;

    let statement = statements::find(tx.sql(), tenant, company_id, statement_id, true)
        .await?
        .ok_or(Error::Internal)?;
    let line = statement
        .lines
        .iter()
        .find(|l| l.id == line_id)
        .cloned()
        .ok_or(Error::Internal)?;
    Ok((statement, line))
}
