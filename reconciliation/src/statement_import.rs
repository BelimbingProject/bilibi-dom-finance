//! Prepares uploaded CSV statement files for AI Connect.
use crate::{
    import::{self, Line, Prepared},
    mapping::ImportMapping,
    statement_checks::{
        check_balance_chaining, check_batch_reference_duplicates,
        check_existing_reference_duplicates, check_period_overlap, collect_duplicate_warnings,
        DuplicateWarning,
    },
    BankAccount, ReconciliationError, Result,
};
use bilibi_finance_attachments::NewFile;
use bilibi_finance_ledger::{MinorUnits, Money};
use rust_decimal::Decimal;
use serde::Serialize;
use tokio_postgres::GenericClient;

/// Preview line included in the dry-run review payload.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct ImportPreviewLine {
    pub(crate) line_number: i32,
    pub(crate) date: String,
    pub(crate) description: String,
    pub(crate) reference: Option<String>,
    pub(crate) amount: Money,
    pub(crate) running_balance: Option<Money>,
}

/// Rich dry-run preview returned by `finance.reconciliation.statement.import`.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct StatementImportPreview {
    pub(crate) bank_account_id: i64,
    pub(crate) bank_account_name: String,
    pub(crate) currency_code: String,
    pub(crate) source_mode: &'static str,
    pub(crate) file_name: String,
    pub(crate) file_sha256: String,
    pub(crate) byte_size: Option<usize>,
    pub(crate) retains_source_document: bool,
    pub(crate) start_date: String,
    pub(crate) end_date: String,
    pub(crate) line_count: usize,
    pub(crate) skipped_count: usize,
    pub(crate) total_debits: Money,
    pub(crate) total_credits: Money,
    pub(crate) net_amount: Money,
    pub(crate) opening_balance: Option<Money>,
    pub(crate) closing_balance: Option<Money>,
    pub(crate) prior_statement_number: Option<i64>,
    pub(crate) prior_closing_balance: Option<Money>,
    pub(crate) duplicate_count: usize,
    pub(crate) duplicate_warnings: Vec<DuplicateWarning>,
    pub(crate) mapping_updated: bool,
    pub(crate) sample_lines: Vec<ImportPreviewLine>,
}

/// Validated import ready to preview or commit.
pub(crate) struct PreparedImport {
    pub(crate) prepared: Prepared,
    pub(crate) preview: StatementImportPreview,
}

/// Reads `file` as the upload screen does, then checks it against the bank
/// account's earlier statements on `client` without writing anything.
pub(crate) async fn prepare_import(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    account: &BankAccount,
    units: MinorUnits,
    file: &NewFile,
    explicit_mapping: Option<ImportMapping>,
) -> Result<PreparedImport> {
    let mapping = explicit_mapping
        .or_else(|| account.import_mapping.clone())
        .ok_or(ReconciliationError::MappingNotSet)?;
    let prepared = import::prepare(
        client, tenant, company_id, account.id, &mapping, units, file,
    )
    .await?;
    let Prepared {
        lines,
        start_date,
        end_date,
        opening_balance,
        closing_balance,
        ..
    } = &prepared;
    let (start_date, end_date) = (*start_date, *end_date);
    let (opening_balance, closing_balance) = (*opening_balance, *closing_balance);
    check_batch_reference_duplicates(lines)?;
    check_existing_reference_duplicates(client, tenant, company_id, account.id, lines).await?;
    check_period_overlap(client, tenant, company_id, account.id, start_date, end_date).await?;

    let (total_debits, total_credits, net_amount) = totals(lines, units)?;
    let (prior_statement_number, prior_closing_balance) = check_balance_chaining(
        client,
        tenant,
        company_id,
        account.id,
        start_date,
        end_date,
        opening_balance,
        closing_balance,
    )
    .await?;

    let duplicate_warnings =
        collect_duplicate_warnings(client, tenant, company_id, account.id, lines).await?;

    let sample_lines = lines
        .iter()
        .take(10)
        .map(|l| ImportPreviewLine {
            line_number: l.line_number,
            date: l.date.to_string(),
            description: l.description.clone(),
            reference: l.reference.clone(),
            amount: l.amount,
            running_balance: l.balance,
        })
        .collect();

    let preview = StatementImportPreview {
        bank_account_id: account.id,
        bank_account_name: account.name.clone(),
        currency_code: account.currency_code.clone(),
        source_mode: "file",
        file_name: prepared.file.file_name.clone(),
        file_sha256: prepared.sha256.clone(),
        byte_size: Some(prepared.file.content.len()),
        retains_source_document: true,
        start_date: start_date.to_string(),
        end_date: end_date.to_string(),
        line_count: lines.len(),
        skipped_count: prepared.skipped,
        total_debits,
        total_credits,
        net_amount,
        opening_balance,
        closing_balance,
        prior_statement_number,
        prior_closing_balance,
        duplicate_count: 0,
        duplicate_warnings,
        mapping_updated: account.import_mapping.as_ref() != Some(&mapping),
        sample_lines,
    };

    Ok(PreparedImport { prepared, preview })
}

fn totals(lines: &[Line], units: MinorUnits) -> Result<(Money, Money, Money)> {
    let mut debits = Decimal::ZERO;
    let mut credits = Decimal::ZERO;
    for line in lines {
        let amt = line.amount.amount();
        if amt.is_sign_negative() {
            debits += amt.abs();
        } else {
            credits += amt;
        }
    }
    let net = credits - debits;
    let wrap = |d: Decimal| {
        Money::new(d, units).map_err(|_| {
            ReconciliationError::BalanceMismatch("statement totals overflow currency bounds".into())
        })
    };
    Ok((wrap(debits)?, wrap(credits)?, wrap(net)?))
}
