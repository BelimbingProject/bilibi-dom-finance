//! Statement import validation checks against existing bank account records:
//! within-batch and cross-statement `(date, amount, reference)` duplicate
//! detection, period-overlap refusal, opening/closing balance chaining against
//! adjacent statements, and non-blocking same-date/amount warnings.
use crate::{import::Line, statements::stored, DuplicateLine, ReconciliationError, Result};
use bilibi_finance_ledger::Money;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use tokio_postgres::GenericClient;

/// Informational duplicate warning (e.g. identical date + amount without a
/// reference) reported in the dry-run preview without blocking valid fees.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct DuplicateWarning {
    pub(crate) row: usize,
    pub(crate) date: String,
    pub(crate) amount: Money,
    pub(crate) message: String,
}

/// Detects duplicate `(date, amount, non-empty reference)` within one batch.
pub(crate) fn check_batch_reference_duplicates(lines: &[Line]) -> Result<()> {
    let mut seen: HashMap<(Date, Decimal, String), i32> = HashMap::new();
    let mut duplicates = Vec::new();
    for line in lines {
        if let Some(reference) = line.reference.as_deref() {
            let key = (
                line.date,
                line.amount.amount().normalize(),
                reference.trim().to_ascii_lowercase(),
            );
            if let Some(&first_line) = seen.get(&key) {
                duplicates.push(DuplicateLine {
                    row: line.row,
                    line_number: line.line_number,
                    statement_number: 0,
                    statement_line_number: first_line,
                });
            } else {
                seen.insert(key, line.line_number);
            }
        }
    }
    if duplicates.is_empty() {
        Ok(())
    } else {
        Err(ReconciliationError::DuplicateLines(duplicates))
    }
}

/// Detects `(date, amount, non-empty reference)` duplicates against existing
/// statement lines on the same bank account.
pub(crate) async fn check_existing_reference_duplicates(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    bank_account_id: i64,
    lines: &[Line],
) -> Result<()> {
    let ref_lines: Vec<&Line> = lines.iter().filter(|l| l.reference.is_some()).collect();
    if ref_lines.is_empty() {
        return Ok(());
    }
    let min_date = ref_lines.iter().map(|l| l.date).min().expect("non-empty");
    let max_date = ref_lines.iter().map(|l| l.date).max().expect("non-empty");
    let rows = client
        .query(
            "SELECT to_char(l.line_date,'YYYY-MM-DD'), l.amount, lower(btrim(l.reference)), \
                    s.statement_number, l.line_number \
             FROM finance_reconciliation_statement_lines l \
             JOIN finance_reconciliation_statements s ON s.id=l.statement_id AND s.company_id=l.company_id \
             WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.bank_account_id=$3 \
               AND l.reference IS NOT NULL \
               AND l.line_date BETWEEN $4::text::date AND $5::text::date",
            &[
                &tenant,
                &company_id,
                &bank_account_id,
                &min_date.to_string(),
                &max_date.to_string(),
            ],
        )
        .await
        .map_err(bilibi_database::Error::from)?;
    let mut existing: HashMap<(Date, Decimal, String), (i64, i32)> = HashMap::new();
    for row in rows {
        let d: Date = row
            .get::<_, String>(0)
            .parse()
            .map_err(|_| bilibi_database::Error::Internal)?;
        let amt: Decimal = row.get::<_, Decimal>(1).normalize();
        let r: String = row.get(2);
        existing.insert((d, amt, r), (row.get(3), row.get(4)));
    }
    let duplicates: Vec<DuplicateLine> = ref_lines
        .into_iter()
        .filter_map(|line| {
            let reference = line.reference.as_deref()?.trim().to_ascii_lowercase();
            let key = (line.date, line.amount.amount().normalize(), reference);
            existing
                .get(&key)
                .map(|&(stmt_num, stmt_line)| DuplicateLine {
                    row: line.row,
                    line_number: line.line_number,
                    statement_number: stmt_num,
                    statement_line_number: stmt_line,
                })
        })
        .collect();
    if duplicates.is_empty() {
        Ok(())
    } else {
        Err(ReconciliationError::DuplicateLines(duplicates))
    }
}

/// Refuses overlapping statement date ranges on the same bank account.
pub(crate) async fn check_period_overlap(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    bank_account_id: i64,
    start_date: Date,
    end_date: Date,
) -> Result<()> {
    if let Some(row) = client
        .query_opt(
            "SELECT statement_number, to_char(start_date,'YYYY-MM-DD'), to_char(end_date,'YYYY-MM-DD') \
             FROM finance_reconciliation_statements \
             WHERE tenant_id=$1 AND company_id=$2 AND bank_account_id=$3 \
               AND start_date <= $5::text::date AND end_date >= $4::text::date \
             ORDER BY statement_number LIMIT 1",
            &[
                &tenant,
                &company_id,
                &bank_account_id,
                &start_date.to_string(),
                &end_date.to_string(),
            ],
        )
        .await
        .map_err(bilibi_database::Error::from)?
    {
        return Err(ReconciliationError::PeriodOverlap {
            statement_number: row.get(0),
            start_date: row
                .get::<_, String>(1)
                .parse()
                .map_err(|_| bilibi_database::Error::Internal)?,
            end_date: row
                .get::<_, String>(2)
                .parse()
                .map_err(|_| bilibi_database::Error::Internal)?,
        });
    }
    Ok(())
}

/// Checks opening/closing balance chaining against the immediately preceding
/// and following statements on the bank account.
pub(crate) async fn check_balance_chaining(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    bank_account_id: i64,
    start_date: Date,
    end_date: Date,
    opening_balance: Option<Money>,
    closing_balance: Option<Money>,
) -> Result<(Option<i64>, Option<Money>)> {
    let prior = client
        .query_opt(
            "SELECT statement_number, closing_balance \
             FROM finance_reconciliation_statements \
             WHERE tenant_id=$1 AND company_id=$2 AND bank_account_id=$3 \
               AND end_date < $4::text::date \
             ORDER BY end_date DESC, statement_number DESC LIMIT 1",
            &[
                &tenant,
                &company_id,
                &bank_account_id,
                &start_date.to_string(),
            ],
        )
        .await
        .map_err(bilibi_database::Error::from)?;

    let (prior_num, prior_closing) = match prior {
        Some(row) => (
            Some(row.get::<_, i64>(0)),
            row.get::<_, Option<Decimal>>(1).map(stored).transpose()?,
        ),
        None => (None, None),
    };

    if let (Some(num), Some(expected), Some(actual)) = (prior_num, prior_closing, opening_balance) {
        if actual != expected {
            return Err(ReconciliationError::OpeningBalanceMismatch {
                expected,
                actual,
                prior_statement_number: num,
            });
        }
    }

    if let Some(actual_close) = closing_balance {
        if let Some(row) = client
            .query_opt(
                "SELECT statement_number, opening_balance \
                 FROM finance_reconciliation_statements \
                 WHERE tenant_id=$1 AND company_id=$2 AND bank_account_id=$3 \
                   AND start_date > $4::text::date \
                 ORDER BY start_date ASC, statement_number ASC LIMIT 1",
                &[
                    &tenant,
                    &company_id,
                    &bank_account_id,
                    &end_date.to_string(),
                ],
            )
            .await
            .map_err(bilibi_database::Error::from)?
        {
            if let Some(next_open) = row.get::<_, Option<Decimal>>(1).map(stored).transpose()? {
                if actual_close != next_open {
                    let next_num: i64 = row.get(0);
                    return Err(ReconciliationError::BalanceMismatch(format!(
                        "Closing balance {actual_close} does not match subsequent statement {next_num} opening balance {next_open}"
                    )));
                }
            }
        }
    }

    Ok((prior_num, prior_closing))
}

pub(crate) async fn collect_duplicate_warnings(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    bank_account_id: i64,
    lines: &[Line],
) -> Result<Vec<DuplicateWarning>> {
    let mut warnings = Vec::new();
    let mut seen_unreferenced: HashSet<(Date, Decimal)> = HashSet::new();
    for line in lines {
        if line.reference.is_none() {
            let key = (line.date, line.amount.amount().normalize());
            if !seen_unreferenced.insert(key) {
                warnings.push(DuplicateWarning {
                    row: line.row,
                    date: line.date.to_string(),
                    amount: line.amount,
                    message: "Another line in this batch has the same date and amount without a reference".into(),
                });
            }
        }
    }
    let min_date = lines.iter().map(|l| l.date).min().expect("non-empty");
    let max_date = lines.iter().map(|l| l.date).max().expect("non-empty");
    let existing_rows = client
        .query(
            "SELECT to_char(line_date,'YYYY-MM-DD'), amount \
             FROM finance_reconciliation_statement_lines \
             WHERE tenant_id=$1 AND company_id=$2 AND bank_account_id=$3 \
               AND line_date BETWEEN $4::text::date AND $5::text::date",
            &[
                &tenant,
                &company_id,
                &bank_account_id,
                &min_date.to_string(),
                &max_date.to_string(),
            ],
        )
        .await
        .map_err(bilibi_database::Error::from)?;
    let mut existing_pairs: HashSet<(Date, Decimal)> = HashSet::new();
    for row in existing_rows {
        let d: Date = row
            .get::<_, String>(0)
            .parse()
            .map_err(|_| bilibi_database::Error::Internal)?;
        existing_pairs.insert((d, row.get::<_, Decimal>(1).normalize()));
    }
    for line in lines {
        if line.reference.is_none()
            && existing_pairs.contains(&(line.date, line.amount.amount().normalize()))
        {
            warnings.push(DuplicateWarning {
                row: line.row,
                date: line.date.to_string(),
                amount: line.amount,
                message:
                    "An existing statement line on this bank account has the same date and amount"
                        .into(),
            });
        }
    }
    Ok(warnings)
}
