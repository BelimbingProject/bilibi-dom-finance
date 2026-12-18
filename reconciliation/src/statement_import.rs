//! Unified bank statement import engine for AI Connect (`statement.import`):
//! supports structured tabular rows as well as uploaded CSV, OFX, and PDF
//! statement files parsed through the bank account's [`ImportMapping`].
use crate::{
    import::{
        self, Line, Prepared, Read, DESCRIPTION_LIMIT, FILE_NAME_LIMIT, MAX_LINES, REFERENCE_LIMIT,
    },
    mapping::{Column, ImportMapping},
    ofx, pdf,
    statement_checks::{
        check_balance_chaining, check_batch_reference_duplicates,
        check_existing_reference_duplicates, check_period_overlap, collect_duplicate_warnings,
        DuplicateWarning,
    },
    BankAccount, FieldError, LineError, ReconciliationError, Result,
};
use bilibi_agent_api::INLINE_FILE_BYTES;
use bilibi_finance_attachments::NewFile;
use bilibi_finance_ledger::{MinorUnits, Money, MoneyError};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Serialize;
use tokio_postgres::GenericClient;

/// Which format an import uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceFormat {
    Rows,
    Csv,
    Ofx,
    Pdf,
}

impl SourceFormat {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Rows => "rows",
            Self::Csv => "csv",
            Self::Ofx => "ofx",
            Self::Pdf => "pdf",
        }
    }

    pub(crate) fn default_content_type(self) -> &'static str {
        match self {
            Self::Rows | Self::Csv => "text/csv",
            Self::Ofx => "application/x-ofx",
            Self::Pdf => "application/pdf",
        }
    }
}

/// One structured tabular row passed directly to `statement.import`.
#[derive(Clone, Debug)]
pub(crate) struct TabularRow {
    pub(crate) row: usize,
    pub(crate) date: Date,
    pub(crate) description: String,
    pub(crate) reference: Option<String>,
    pub(crate) amount: Money,
    pub(crate) balance: Option<Money>,
}

/// Input source for [`prepare_import`].
pub(crate) enum ImportSource {
    Rows {
        file_name: Option<String>,
        rows: Vec<TabularRow>,
        skipped: usize,
    },
    File {
        file: NewFile,
        format: SourceFormat,
    },
}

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
    pub(crate) format: &'static str,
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
    pub(crate) retains_source_document: bool,
    pub(crate) save_mapping: bool,
}

/// Resolves an uploaded file's format from explicit `format` or auto-detection.
pub(crate) fn detect_format(
    explicit: Option<&str>,
    file_name: &str,
    content_type: Option<&str>,
    bytes: &[u8],
) -> Result<SourceFormat> {
    match explicit.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("auto") => {
            let ext = file_name
                .rsplit_once('.')
                .map(|(_, e)| e.to_ascii_lowercase())
                .unwrap_or_default();
            let ct = content_type
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if pdf::looks_like_pdf(bytes) || ext == "pdf" || ct == "application/pdf" {
                Ok(SourceFormat::Pdf)
            } else if ofx::looks_like_ofx(bytes)
                || matches!(ext.as_str(), "ofx" | "qfx")
                || matches!(ct.as_str(), "application/x-ofx" | "application/ofx")
            {
                Ok(SourceFormat::Ofx)
            } else {
                Ok(SourceFormat::Csv)
            }
        }
        Some("csv") => Ok(SourceFormat::Csv),
        Some("ofx") => Ok(SourceFormat::Ofx),
        Some("pdf") => Ok(SourceFormat::Pdf),
        Some(other) => Err(ReconciliationError::UnsupportedFormat(other.to_owned())),
    }
}

/// Canonical `ImportMapping` stored on statements imported from tabular rows.
pub(crate) fn tabular_mapping(has_balance: bool) -> ImportMapping {
    ImportMapping {
        delimiter: ",".into(),
        header_rows: 1,
        date: Some(Column::Header("date".into())),
        date_format: "YYYY-MM-DD".into(),
        description: Some(Column::Header("description".into())),
        reference: Some(Column::Header("reference".into())),
        amount: Some(Column::Header("amount".into())),
        amount_sign: "deposits_positive".into(),
        debit: None,
        credit: None,
        balance: has_balance.then(|| Column::Header("running_balance".into())),
        decimal_separator: ".".into(),
    }
}

/// Parses one money string at the bank account's currency precision.
pub(crate) fn parse_money_field(
    raw: &str,
    units: MinorUnits,
    field: &'static str,
) -> Result<Money> {
    Money::parse(raw.trim(), units).map_err(|error| {
        ReconciliationError::Invalid(vec![FieldError::new(
            field,
            match error {
                MoneyError::TooLarge => "amount is too large",
                MoneyError::TooFine(_) => {
                    "has more decimal places than the bank account's currency"
                }
                _ => "must be a valid decimal number",
            },
        )])
    })
}

/// Prepares and validates an import (tabular rows or CSV/OFX/PDF file) against
/// live database state on `client` without writing anything.
pub(crate) async fn prepare_import(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    account: &BankAccount,
    units: MinorUnits,
    source: ImportSource,
    explicit_mapping: Option<ImportMapping>,
    save_mapping: bool,
    explicit_opening: Option<Money>,
    explicit_closing: Option<Money>,
) -> Result<PreparedImport> {
    let (
        raw_lines,
        skipped,
        mapping,
        file,
        sha256,
        format,
        retains_source_document,
        file_closing,
        byte_size,
    ) = match source {
        ImportSource::Rows {
            file_name,
            rows,
            skipped,
        } => {
            if rows.len() > MAX_LINES {
                return Err(ReconciliationError::TooManyLines(MAX_LINES));
            }
            if rows.is_empty() {
                return Err(ReconciliationError::NoLines);
            }
            let all_bal = rows.iter().all(|r| r.balance.is_some());
            let any_bal = rows.iter().any(|r| r.balance.is_some());
            if any_bal && !all_bal {
                return Err(ReconciliationError::Invalid(vec![FieldError::new(
                    "rows",
                    "provide running_balance on either all rows or none",
                )]));
            }
            let read: Vec<Read> = rows
                .into_iter()
                .map(|r| Read {
                    row: r.row,
                    date: r.date,
                    description: r.description,
                    reference: r.reference,
                    amount: r.amount,
                    balance: r.balance,
                })
                .collect();
            let ordered = import::ordered_by_balance(read, all_bal)?;
            let start = ordered.iter().map(|l| l.date).min().expect("non-empty");
            let end = ordered.iter().map(|l| l.date).max().expect("non-empty");
            let name = match file_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(n) if n.chars().count() <= FILE_NAME_LIMIT => n.to_owned(),
                Some(_) => return Err(ReconciliationError::InvalidFileName),
                None => format!("statement-{start}-to-{end}.csv"),
            };
            let canonical =
                canonical_tabular_bytes(account.id, &ordered, explicit_opening, explicit_closing);
            let sha = import::hash(&canonical);
            let new_file = NewFile {
                file_name: name,
                content: Vec::new(),
                content_type: Some("text/csv".into()),
            };
            (
                ordered,
                skipped,
                tabular_mapping(all_bal),
                new_file,
                sha,
                SourceFormat::Rows,
                false,
                None,
                None,
            )
        }
        ImportSource::File { file, format } => {
            let name = file.file_name.trim();
            if name.is_empty() || name.chars().count() > FILE_NAME_LIMIT {
                return Err(ReconciliationError::InvalidFileName);
            }
            if file.content.is_empty() {
                return Err(ReconciliationError::NoLines);
            }
            if file.content.len() > INLINE_FILE_BYTES {
                return Err(ReconciliationError::Invalid(vec![FieldError::new(
                    "content",
                    format!("must be at most 8 MiB ({INLINE_FILE_BYTES} bytes) decoded"),
                )]));
            }
            let sha = import::hash(&file.content);
            import::fresh_file(client, tenant, company_id, &sha).await?;
            let content_type = file
                .content_type
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| format.default_content_type())
                .to_owned();
            let normalized_file = NewFile {
                file_name: name.to_owned(),
                content: file.content,
                content_type: Some(content_type),
            };
            let byte_len = normalized_file.content.len();
            match format {
                SourceFormat::Csv => {
                    let mapping = explicit_mapping
                        .or_else(|| account.import_mapping.clone())
                        .ok_or(ReconciliationError::MappingNotSet)?;
                    let (read, skipped) = import::read_with_limit(
                        &normalized_file.content,
                        &mapping,
                        units,
                        INLINE_FILE_BYTES,
                    )?;
                    let ordered = import::ordered_by_balance(read, mapping.balance.is_some())?;
                    (
                        ordered,
                        skipped,
                        mapping,
                        normalized_file,
                        sha,
                        SourceFormat::Csv,
                        true,
                        None,
                        Some(byte_len),
                    )
                }
                SourceFormat::Pdf => {
                    let mapping = explicit_mapping
                        .or_else(|| account.import_mapping.clone())
                        .ok_or(ReconciliationError::MappingNotSet)?;
                    let (read, skipped) = pdf::parse(&normalized_file.content, &mapping, units)?;
                    let ordered = import::ordered_by_balance(read, mapping.balance.is_some())?;
                    (
                        ordered,
                        skipped,
                        mapping,
                        normalized_file,
                        sha,
                        SourceFormat::Pdf,
                        true,
                        None,
                        Some(byte_len),
                    )
                }
                SourceFormat::Ofx => {
                    let parsed =
                        ofx::parse(&normalized_file.content, &account.currency_code, units)?;
                    let ordered = import::ordered_by_balance(parsed.lines, false)?;
                    (
                        ordered,
                        parsed.skipped,
                        parsed.mapping,
                        normalized_file,
                        sha,
                        SourceFormat::Ofx,
                        true,
                        parsed.closing_balance,
                        Some(byte_len),
                    )
                }
                SourceFormat::Rows => unreachable!("file source never uses Rows format"),
            }
        }
    };

    if format == SourceFormat::Rows {
        import::fresh_file(client, tenant, company_id, &sha256).await?;
    }

    let lines = import::fingerprinted(raw_lines);
    check_batch_reference_duplicates(&lines)?;
    import::fresh_lines(client, tenant, company_id, account.id, &lines).await?;
    check_existing_reference_duplicates(client, tenant, company_id, account.id, &lines).await?;

    let start_date = lines.iter().map(|l| l.date).min().expect("non-empty");
    let end_date = lines.iter().map(|l| l.date).max().expect("non-empty");

    check_period_overlap(client, tenant, company_id, account.id, start_date, end_date).await?;
    import::check_cutover(client, tenant, company_id, account.id, &lines).await?;

    let (total_debits, total_credits, net_amount) = totals(&lines, units)?;
    let (opening_balance, closing_balance) = resolve_balances(
        &lines,
        net_amount,
        units,
        explicit_opening,
        explicit_closing.or(file_closing),
    )?;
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
        collect_duplicate_warnings(client, tenant, company_id, account.id, &lines).await?;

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

    let mapping_updated = save_mapping
        && matches!(format, SourceFormat::Csv | SourceFormat::Pdf)
        && account.import_mapping.as_ref() != Some(&mapping);

    let preview = StatementImportPreview {
        bank_account_id: account.id,
        bank_account_name: account.name.clone(),
        currency_code: account.currency_code.clone(),
        source_mode: if retains_source_document {
            "file"
        } else {
            "rows"
        },
        format: format.as_str(),
        file_name: file.file_name.clone(),
        file_sha256: sha256.clone(),
        byte_size,
        retains_source_document,
        start_date: start_date.to_string(),
        end_date: end_date.to_string(),
        line_count: lines.len(),
        skipped_count: skipped,
        total_debits,
        total_credits,
        net_amount,
        opening_balance,
        closing_balance,
        prior_statement_number,
        prior_closing_balance,
        duplicate_count: 0,
        duplicate_warnings,
        mapping_updated,
        sample_lines,
    };

    let prepared = Prepared {
        file,
        source_kind: if retains_source_document {
            "file"
        } else {
            "rows"
        },
        sha256,
        lines,
        skipped,
        start_date,
        end_date,
        opening_balance,
        closing_balance,
        mapping,
    };

    Ok(PreparedImport {
        prepared,
        preview,
        retains_source_document,
        save_mapping: mapping_updated,
    })
}

/// Validates a tabular row's fields (`date`, `description`, `reference`,
/// `amount` or `debit`/`credit`, optional `running_balance`).
pub(crate) fn parse_tabular_rows(
    raw_rows: &[serde_json::Value],
    units: MinorUnits,
) -> Result<(Vec<TabularRow>, usize)> {
    if raw_rows.len() > MAX_LINES {
        return Err(ReconciliationError::TooManyLines(MAX_LINES));
    }
    let mut out = Vec::new();
    let mut errors = Vec::new();
    let mut skipped = 0usize;

    for (idx, item) in raw_rows.iter().enumerate() {
        let row_num = idx + 1;
        match parse_one_tabular_row(item, row_num, units) {
            Ok(Some(row)) => out.push(row),
            Ok(None) => skipped += 1,
            Err(err) => errors.push(err),
        }
    }
    if !errors.is_empty() {
        return Err(ReconciliationError::InvalidLines(errors));
    }
    if out.is_empty() {
        return Err(ReconciliationError::NoLines);
    }
    Ok((out, skipped))
}

fn parse_one_tabular_row(
    item: &serde_json::Value,
    row: usize,
    units: MinorUnits,
) -> std::result::Result<Option<TabularRow>, LineError> {
    let fail = |message: String| LineError { row, message };
    let date_raw = item["date"].as_str().unwrap_or("").trim();
    let date: Date = date_raw
        .parse()
        .map_err(|_| fail(format!("date {date_raw:?} is not YYYY-MM-DD")))?;
    let desc_raw = item["description"].as_str().unwrap_or("").trim();
    if desc_raw.is_empty() {
        return Err(fail("description is blank".into()));
    }
    let description: String = desc_raw.chars().take(DESCRIPTION_LIMIT).collect();
    let reference = item["reference"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(REFERENCE_LIMIT).collect::<String>());

    let opt_str = |key: &str| {
        item.get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let amount = match (opt_str("amount"), opt_str("debit"), opt_str("credit")) {
        (Some(_), Some(_), _) | (Some(_), _, Some(_)) => {
            return Err(fail(
                "provide either amount or debit/credit, not both".into(),
            ));
        }
        (Some(raw), None, None) => parse_row_money(raw, units, "amount").map_err(fail)?,
        (None, Some(d), Some(c)) => {
            let debit = parse_row_money(d, units, "debit").map_err(fail)?;
            let credit = parse_row_money(c, units, "credit").map_err(fail)?;
            if !debit.is_zero() && !credit.is_zero() {
                return Err(fail("both debit and credit hold an amount".into()));
            }
            credit.abs() - debit.abs()
        }
        (None, Some(d), None) => -parse_row_money(d, units, "debit").map_err(fail)?.abs(),
        (None, None, Some(c)) => parse_row_money(c, units, "credit").map_err(fail)?.abs(),
        (None, None, None) => return Err(fail("amount (or debit/credit) is required".into())),
    };

    let balance = match opt_str("running_balance") {
        Some(raw) => Some(parse_row_money(raw, units, "running_balance").map_err(fail)?),
        None => None,
    };

    if amount.is_zero() {
        return Ok(None);
    }
    Ok(Some(TabularRow {
        row,
        date,
        description,
        reference,
        amount,
        balance,
    }))
}

fn parse_row_money(
    raw: &str,
    units: MinorUnits,
    label: &str,
) -> std::result::Result<Money, String> {
    Money::parse(raw, units).map_err(|error| match error {
        MoneyError::TooLarge => format!("{label} is too large"),
        MoneyError::TooFine(_) => {
            format!("{label} has more decimal places than the bank account's currency")
        }
        _ => format!("{label} {raw:?} is not a number"),
    })
}

fn canonical_tabular_bytes(
    bank_account_id: i64,
    lines: &[Read],
    opening: Option<Money>,
    closing: Option<Money>,
) -> Vec<u8> {
    let mut out = format!(
        "tabular:v1\naccount:{bank_account_id}\nopen:{}\nclose:{}\n",
        opening.map_or_else(String::new, |m| m.amount().normalize().to_string()),
        closing.map_or_else(String::new, |m| m.amount().normalize().to_string()),
    );
    for line in lines {
        out.push_str(&format!(
            "{}|{}|{}|{}|{}\n",
            line.date,
            line.description,
            line.reference.as_deref().unwrap_or(""),
            line.amount.amount().normalize(),
            line.balance
                .map_or_else(String::new, |b| b.amount().normalize().to_string()),
        ));
    }
    out.into_bytes()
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

fn resolve_balances(
    lines: &[Line],
    net_amount: Money,
    units: MinorUnits,
    explicit_opening: Option<Money>,
    explicit_closing: Option<Money>,
) -> Result<(Option<Money>, Option<Money>)> {
    let (derived_open, derived_close) = import::derived_balances(lines);
    if let (Some(d_open), Some(d_close)) = (derived_open, derived_close) {
        if let Some(e_open) = explicit_opening {
            if e_open != d_open {
                return Err(ReconciliationError::BalanceMismatch(format!(
                    "Opening balance {e_open} does not match first line running balance opening {d_open}"
                )));
            }
        }
        if let Some(e_close) = explicit_closing {
            if e_close != d_close {
                return Err(ReconciliationError::BalanceMismatch(format!(
                    "Closing balance {e_close} does not match last line running balance {d_close}"
                )));
            }
        }
        return Ok((Some(d_open), Some(d_close)));
    }
    let wrap = |value: Option<Decimal>| -> Result<Money> {
        let dec = value.ok_or_else(|| {
            ReconciliationError::BalanceMismatch("statement balance exceeds currency bounds".into())
        })?;
        Money::new(dec, units).map_err(|_| {
            ReconciliationError::BalanceMismatch("statement balance exceeds currency bounds".into())
        })
    };
    match (explicit_opening, explicit_closing) {
        (Some(open), Some(close)) => {
            let expected = wrap(open.amount().checked_add(net_amount.amount()))?;
            if expected != close {
                return Err(ReconciliationError::BalanceMismatch(format!(
                    "Closing balance {close} does not equal opening balance {open} plus net line amount {net_amount}"
                )));
            }
            Ok((Some(open), Some(close)))
        }
        (Some(open), None) => {
            let close = wrap(open.amount().checked_add(net_amount.amount()))?;
            Ok((Some(open), Some(close)))
        }
        (None, Some(close)) => {
            let open = wrap(close.amount().checked_sub(net_amount.amount()))?;
            Ok((Some(open), Some(close)))
        }
        (None, None) => Ok((None, None)),
    }
}
