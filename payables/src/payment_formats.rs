//! Pluggable bank-payment file export and return-file confirmation seam.
//!
//! Public Domain code stays vendor- and bank-neutral: `Payables` ships one
//! standard reference format (`generic_csv`), while Extensions register their
//! own bank-specific adapters either by contributing to [`PAYMENT_FILE_FORMATS`]
//! or calling [`PaymentFileRegistry::register`].
use crate::MODULE;
use bilibi_finance_ledger::{columns::Sheet, MinorUnits, Money};
use bilibi_module_registry::{Catalog, Consumer, Entry, RegistryError};
use bilibi_party_ids::OrganisationId;
use bilibi_settings::{Settings, Target};
use bilibi_tenancy::{ReadClient, Scope};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt,
    future::Future,
    pin::Pin,
    sync::{Arc, RwLock},
};

/// Catalog key where Extensions contribute bank-payment file format adapters.
pub const PAYMENT_FILE_FORMATS: &str = "finance/payables.payment_file_formats";
/// Built-in vendor-neutral CSV payment batch summary format.
pub const GENERIC_CSV_FORMAT: &str = "generic_csv";

/// Error reported by a [`PaymentFileFormat`] during export generation or
/// confirmation file parsing.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct PaymentFormatError {
    pub message: String,
}

impl PaymentFormatError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

pub type PaymentFormatFuture<'a, T> =
    Pin<Box<dyn Future<Output = std::result::Result<T, PaymentFormatError>> + Send + 'a>>;

/// Read-only access handed to [`PaymentFileFormat`] during export generation,
/// preview and confirmation parsing.
///
/// Runs on the caller's unit-of-work connection and sealed [`Scope`], so an
/// adapter can read `base/settings` or its own tables without opening a second
/// connection or performing writes.
#[derive(Clone, Copy)]
pub struct PaymentFormatReader<'a> {
    pub scope: &'a Scope,
    pub client: &'a dyn ReadClient,
    pub settings: &'a Settings,
}

impl PaymentFormatReader<'_> {
    pub fn tenant_id(&self) -> i64 {
        self.scope.tenant()
    }

    /// Settings target for a company ID inside the caller's tenant.
    pub fn company_target(
        &self,
        company_id: i64,
    ) -> std::result::Result<Target, PaymentFormatError> {
        OrganisationId::new(company_id)
            .map(Target::Company)
            .map_err(|_| PaymentFormatError::new("invalid company_id"))
    }
}

/// Complete, company-scoped context handed to [`PaymentFileFormat::generate_export`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BatchExportContext {
    pub company_id: i64,
    pub company_code: String,
    pub company_name: String,
    pub company_tax_id: Option<String>,
    pub company_registration_number: Option<String>,
    pub batch_id: i64,
    pub batch_number: i64,
    #[serde(serialize_with = "crate::as_text")]
    pub payment_date: Date,
    pub paid_from_account_id: i64,
    pub paid_from_account_code: String,
    pub paid_from_account_name: String,
    pub paid_from_bank_account_number: Option<String>,
    pub paid_from_bank_code: Option<String>,
    pub paid_from_payer_id: Option<String>,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub total_amount: Money,
    pub functional_total_amount: Money,
    pub items: Vec<BatchExportItem>,
}

/// One supplier payment instruction inside a [`BatchExportContext`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchExportItem {
    pub line_number: i32,
    pub item_id: i64,
    pub request_id: i64,
    pub request_number: i64,
    pub payment_id: i64,
    pub payment_number: i64,
    pub vendor_id: Option<i64>,
    #[serde(default)]
    pub party_kind: Option<String>,
    pub party_key: String,
    pub party_code: String,
    pub party_name: String,
    #[serde(default)]
    pub party_tax_id: Option<String>,
    #[serde(default)]
    pub party_registration_number: Option<String>,
    #[serde(default)]
    pub party_national_id: Option<String>,
    #[serde(default)]
    pub bank_account_number: Option<String>,
    #[serde(default)]
    pub bank_code: Option<String>,
    #[serde(default)]
    pub payee_id: Option<String>,
    #[serde(deserialize_with = "crate::read_money")]
    pub amount: Money,
    pub currency_code: String,
    #[serde(serialize_with = "bilibi_finance_ledger::as_decimal_text")]
    pub exchange_rate: Decimal,
    #[serde(deserialize_with = "crate::read_money")]
    pub functional_amount: Money,
    pub payment_reference: Option<String>,
    pub document_numbers: Vec<String>,
}

/// Batch and paying-account context handed to [`PaymentFileFormat::parse_confirmation`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BatchConfirmationContext {
    pub company_id: i64,
    pub company_code: String,
    pub company_name: String,
    pub company_tax_id: Option<String>,
    pub company_registration_number: Option<String>,
    pub batch_id: i64,
    pub batch_number: i64,
    #[serde(serialize_with = "crate::as_text")]
    pub payment_date: Date,
    pub paid_from_account_id: i64,
    pub paid_from_account_code: String,
    pub paid_from_account_name: String,
    pub paid_from_bank_account_number: Option<String>,
    pub paid_from_bank_code: Option<String>,
    pub paid_from_payer_id: Option<String>,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub items: Vec<BatchConfirmationItem>,
}

/// One payment line inside [`BatchConfirmationContext`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BatchConfirmationItem {
    pub line_number: i32,
    pub item_id: i64,
    pub request_id: i64,
    pub request_number: i64,
    pub payment_id: i64,
    pub payment_number: i64,
    pub vendor_id: Option<i64>,
    pub party_key: String,
    pub party_code: String,
    pub party_name: String,
    pub amount: Money,
    pub currency_code: String,
    pub payment_reference: Option<String>,
    pub status: String,
    pub bank_account_number: Option<String>,
    pub bank_code: Option<String>,
    pub payee_id: Option<String>,
}

/// File bytes and metadata generated by [`PaymentFileFormat::generate_export`].
#[derive(Clone, PartialEq, Eq)]
pub struct ExportedPaymentFile {
    pub file_name: String,
    pub media_type: String,
    pub bytes: Vec<u8>,
}

impl fmt::Debug for ExportedPaymentFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportedPaymentFile")
            .field("file_name", &self.file_name)
            .field("media_type", &self.media_type)
            .field("byte_len", &self.bytes.len())
            .finish()
    }
}

/// Settlement outcome reported by the bank for one payment instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchConfirmationOutcome {
    Accepted,
    Rejected,
}

impl BatchConfirmationOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }
}

/// Parsed bank confirmation result for one batch line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchConfirmationRow {
    pub line_number: Option<i32>,
    pub payment_id: Option<i64>,
    pub payment_number: Option<i64>,
    #[serde(default)]
    pub payment_reference: Option<String>,
    pub amount: Option<Decimal>,
    pub outcome: BatchConfirmationOutcome,
    pub bank_reference: Option<String>,
    pub detail: Option<String>,
}

/// Public metadata for a registered [`PaymentFileFormat`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaymentFileFormatInfo {
    pub format_key: String,
    pub display_name: String,
}

/// Pluggable adapter for generating a bank-payment export file and parsing the
/// corresponding bank confirmation return file.
pub trait PaymentFileFormat: Send + Sync {
    fn format_key(&self) -> &str;
    fn display_name(&self) -> &str;
    fn generate_export<'a>(
        &'a self,
        reader: &'a PaymentFormatReader<'a>,
        context: &'a BatchExportContext,
    ) -> PaymentFormatFuture<'a, ExportedPaymentFile>;
    fn parse_confirmation<'a>(
        &'a self,
        reader: &'a PaymentFormatReader<'a>,
        context: &'a BatchConfirmationContext,
        bytes: &'a [u8],
    ) -> PaymentFormatFuture<'a, Vec<BatchConfirmationRow>>;
}

/// Static contribution payload for [`PAYMENT_FILE_FORMATS`].
pub struct PaymentFileFormatDefinition {
    pub format: &'static dyn PaymentFileFormat,
}

pub(crate) fn valid_format_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key.as_bytes()[0].is_ascii_lowercase()
        && !key.ends_with('_')
        && !key.contains("__")
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn valid_display_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty() && trimmed.chars().count() <= 120
}

fn validate_catalog(entries: &[Entry]) -> bilibi_module_registry::Result<()> {
    let mut keys = BTreeMap::from([(GENERIC_CSV_FORMAT, MODULE)]);
    for entry in entries {
        let def = entry.get::<PaymentFileFormatDefinition>()?;
        let key = def.format.format_key();
        let name = def.format.display_name();
        if !valid_format_key(key) || !valid_display_name(name) {
            return Err(RegistryError::Contribution(format!(
                "invalid payment file format {key:?} in {} at {}:{}",
                entry.id, entry.provenance.source, entry.provenance.line
            )));
        }
        if let Some(existing) = keys.insert(key, entry.provenance.module) {
            return Err(RegistryError::Contribution(format!(
                "duplicate payment file format {key:?} in {} (already owned by {existing})",
                entry.id
            )));
        }
    }
    Ok(())
}

inventory::submit! {
    Consumer::new::<PaymentFileFormatDefinition>(PAYMENT_FILE_FORMATS, MODULE, validate_catalog)
}

#[derive(Clone)]
struct StaticFormat(&'static dyn PaymentFileFormat);

impl PaymentFileFormat for StaticFormat {
    fn format_key(&self) -> &str {
        self.0.format_key()
    }
    fn display_name(&self) -> &str {
        self.0.display_name()
    }
    fn generate_export<'a>(
        &'a self,
        reader: &'a PaymentFormatReader<'a>,
        context: &'a BatchExportContext,
    ) -> PaymentFormatFuture<'a, ExportedPaymentFile> {
        self.0.generate_export(reader, context)
    }
    fn parse_confirmation<'a>(
        &'a self,
        reader: &'a PaymentFormatReader<'a>,
        context: &'a BatchConfirmationContext,
        bytes: &'a [u8],
    ) -> PaymentFormatFuture<'a, Vec<BatchConfirmationRow>> {
        self.0.parse_confirmation(reader, context, bytes)
    }
}

/// Registry of built-in and extension-provided [`PaymentFileFormat`] adapters.
pub struct PaymentFileRegistry {
    formats: RwLock<BTreeMap<String, Arc<dyn PaymentFileFormat>>>,
}

impl Default for PaymentFileRegistry {
    fn default() -> Self {
        let mut map: BTreeMap<String, Arc<dyn PaymentFileFormat>> = BTreeMap::new();
        map.insert(
            GENERIC_CSV_FORMAT.to_owned(),
            Arc::new(GenericCsvFormat) as Arc<dyn PaymentFileFormat>,
        );
        Self {
            formats: RwLock::new(map),
        }
    }
}

impl PaymentFileRegistry {
    pub(crate) fn from_catalog(catalog: &Catalog) -> bilibi_module_registry::Result<Self> {
        let registry = Self::default();
        {
            let mut guard = registry
                .formats
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for entry in catalog.entries::<PaymentFileFormatDefinition>(PAYMENT_FILE_FORMATS)? {
                let format = entry.get::<PaymentFileFormatDefinition>()?.format;
                guard.insert(
                    format.format_key().to_owned(),
                    Arc::new(StaticFormat(format)),
                );
            }
        }
        Ok(registry)
    }

    /// Registers a format adapter dynamically; refuses malformed or duplicate keys.
    pub fn register(
        &self,
        format: Arc<dyn PaymentFileFormat>,
    ) -> std::result::Result<(), PaymentFormatError> {
        let key = format.format_key().to_owned();
        if !valid_format_key(&key) {
            return Err(PaymentFormatError::new(
                "format_key must be lowercase snake_case up to 64 characters",
            ));
        }
        if !valid_display_name(format.display_name()) {
            return Err(PaymentFormatError::new(
                "display_name must be 1 to 120 characters",
            ));
        }
        let mut guard = self
            .formats
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.contains_key(&key) {
            return Err(PaymentFormatError::new(format!(
                "payment file format {key} is already registered"
            )));
        }
        guard.insert(key, format);
        Ok(())
    }

    pub fn get(&self, key: &str) -> Option<Arc<dyn PaymentFileFormat>> {
        self.formats
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .cloned()
    }

    /// Lists all registered formats, built-in `generic_csv` first, then alphabetical.
    pub fn list(&self) -> Vec<PaymentFileFormatInfo> {
        let guard = self
            .formats
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut items: Vec<PaymentFileFormatInfo> = guard
            .values()
            .map(|f| PaymentFileFormatInfo {
                format_key: f.format_key().to_owned(),
                display_name: f.display_name().trim().to_owned(),
            })
            .collect();
        items.sort_by(|a, b| {
            (a.format_key != GENERIC_CSV_FORMAT, &a.format_key)
                .cmp(&(b.format_key != GENERIC_CSV_FORMAT, &b.format_key))
        });
        items
    }
}

/// Built-in vendor-neutral CSV payment summary and confirmation format.
struct GenericCsvFormat;

impl PaymentFileFormat for GenericCsvFormat {
    fn format_key(&self) -> &str {
        GENERIC_CSV_FORMAT
    }

    fn display_name(&self) -> &str {
        "Standard CSV"
    }

    fn generate_export<'a>(
        &'a self,
        _reader: &'a PaymentFormatReader<'a>,
        context: &'a BatchExportContext,
    ) -> PaymentFormatFuture<'a, ExportedPaymentFile> {
        Box::pin(async move {
            if context.items.is_empty() {
                return Err(PaymentFormatError::new("payment batch has no items"));
            }
            let mut out = String::from(
                "batch_number,line_number,payment_date,payment_number,request_number,supplier_code,supplier_name,currency_code,amount,payment_reference,documents\r\n",
            );
            let date = context.payment_date.to_string();
            for item in &context.items {
                let docs = item.document_numbers.join("; ");
                let cells = [
                    csv_number(&context.batch_number.to_string()),
                    csv_number(&item.line_number.to_string()),
                    csv_text(&date),
                    csv_number(&item.payment_number.to_string()),
                    csv_number(&item.request_number.to_string()),
                    csv_text(&item.party_code),
                    csv_text(&item.party_name),
                    csv_text(&item.currency_code),
                    csv_number(&item.amount.shown(context.minor_units)),
                    csv_text(item.payment_reference.as_deref().unwrap_or("")),
                    csv_text(&docs),
                ];
                out.push_str(&cells.join(","));
                out.push_str("\r\n");
            }
            Ok(ExportedPaymentFile {
                file_name: format!(
                    "payment-batch-{}-{}.csv",
                    context.batch_number, context.payment_date
                ),
                media_type: "text/csv; charset=utf-8".into(),
                bytes: out.into_bytes(),
            })
        })
    }

    fn parse_confirmation<'a>(
        &'a self,
        _reader: &'a PaymentFormatReader<'a>,
        _context: &'a BatchConfirmationContext,
        bytes: &'a [u8],
    ) -> PaymentFormatFuture<'a, Vec<BatchConfirmationRow>> {
        Box::pin(async move { parse_generic_csv_confirmation(bytes) })
    }
}

fn parse_generic_csv_confirmation(
    bytes: &[u8],
) -> std::result::Result<Vec<BatchConfirmationRow>, PaymentFormatError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| PaymentFormatError::new("confirmation file must be valid UTF-8 text"))?;
    let sheet = Sheet::read(text).map_err(|e| PaymentFormatError::new(e.to_string()))?;
    let Some((header, rows)) = sheet.rows.split_first() else {
        return Err(PaymentFormatError::new("confirmation file is empty"));
    };
    if rows.is_empty() {
        return Err(PaymentFormatError::new(
            "confirmation file has no result rows",
        ));
    }
    let normalized: Vec<String> = header
        .iter()
        .map(|h| {
            h.trim()
                .trim_start_matches('\u{feff}')
                .to_ascii_lowercase()
                .replace([' ', '-'], "_")
        })
        .collect();
    let col = |names: &[&str]| -> Option<usize> {
        normalized.iter().position(|h| names.contains(&h.as_str()))
    };
    let line_col = col(&["line_number", "line"]);
    let payment_id_col = col(&["payment_id"]);
    let payment_no_col = col(&["payment_number", "payment"]);
    let payment_ref_col = col(&["payment_reference", "reference", "voucher"]);
    if line_col.is_none()
        && payment_id_col.is_none()
        && payment_no_col.is_none()
        && payment_ref_col.is_none()
    {
        return Err(PaymentFormatError::new(
            "confirmation CSV needs a line_number, payment_number, payment_id or payment_reference column",
        ));
    }
    let status_col = col(&["status", "outcome", "bank_status"]).ok_or_else(|| {
        PaymentFormatError::new("confirmation CSV needs a status column (accepted or rejected)")
    })?;
    let amount_col = col(&["amount"]);
    let bank_ref_col = col(&["bank_reference", "bank_ref", "settlement_reference"]);
    let detail_col = col(&["detail", "reason", "rejection_reason", "note", "message"]);

    fn cell(row: &[String], index: Option<usize>) -> Option<&str> {
        index
            .and_then(|i| row.get(i))
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    let mut parsed = Vec::with_capacity(rows.len());
    for (idx, row) in rows.iter().enumerate() {
        let row_no = idx + 2;
        let line_number = match cell(row, line_col) {
            Some(v) => Some(v.parse::<i32>().map_err(|_| {
                PaymentFormatError::new(format!("row {row_no}: invalid line_number"))
            })?),
            None => None,
        };
        let payment_id = match cell(row, payment_id_col) {
            Some(v) => Some(v.parse::<i64>().map_err(|_| {
                PaymentFormatError::new(format!("row {row_no}: invalid payment_id"))
            })?),
            None => None,
        };
        let payment_number = match cell(row, payment_no_col) {
            Some(v) => Some(v.parse::<i64>().map_err(|_| {
                PaymentFormatError::new(format!("row {row_no}: invalid payment_number"))
            })?),
            None => None,
        };
        let payment_reference = cell(row, payment_ref_col).map(str::to_owned);
        if line_number.is_none()
            && payment_id.is_none()
            && payment_number.is_none()
            && payment_reference.is_none()
        {
            return Err(PaymentFormatError::new(format!(
                "row {row_no}: missing line_number, payment_number or payment_reference"
            )));
        }
        let status_raw = cell(row, Some(status_col))
            .ok_or_else(|| PaymentFormatError::new(format!("row {row_no}: status is required")))?;
        let outcome = match status_raw.to_ascii_lowercase().as_str() {
            "accepted" | "paid" | "settled" | "completed" => BatchConfirmationOutcome::Accepted,
            "rejected" | "failed" | "returned" | "refused" => BatchConfirmationOutcome::Rejected,
            _ => {
                return Err(PaymentFormatError::new(format!(
                    "row {row_no}: status must be accepted or rejected"
                )))
            }
        };
        let amount = match cell(row, amount_col) {
            Some(v) => {
                let plain = bilibi_locale::ungrouped(v).ok_or_else(|| {
                    PaymentFormatError::new(format!("row {row_no}: invalid amount"))
                })?;
                Some(Decimal::from_str_exact(&plain).map_err(|_| {
                    PaymentFormatError::new(format!("row {row_no}: invalid amount"))
                })?)
            }
            None => None,
        };
        parsed.push(BatchConfirmationRow {
            line_number,
            payment_id,
            payment_number,
            payment_reference,
            amount,
            outcome,
            bank_reference: cell(row, bank_ref_col).map(str::to_owned),
            detail: cell(row, detail_col).map(str::to_owned),
        });
    }
    Ok(parsed)
}

fn csv_number(value: &str) -> String {
    value.to_owned()
}

fn csv_text(value: &str) -> String {
    let unsafe_formula = matches!(value.chars().next(), Some('\t' | '\r' | '\n'))
        || value
            .trim_start_matches(|c: char| c.is_whitespace() || c.is_control())
            .starts_with(['=', '+', '-', '@']);
    let prefix = if unsafe_formula { "'" } else { "" };
    format!("\"{prefix}{}\"", value.replace('"', "\"\""))
}
