//! Record and query types for multi-supplier payment batch runs.
use crate::{payment_formats::BatchConfirmationOutcome, Money};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaymentBatch {
    pub id: i64,
    pub batch_number: i64,
    #[serde(
        serialize_with = "crate::as_text",
        deserialize_with = "crate::read_date"
    )]
    pub payment_date: Date,
    pub paid_from_account_id: i64,
    pub currency_code: String,
    pub format_key: String,
    pub format_display_name: String,
    pub status: String,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub item_count: i32,
    #[serde(deserialize_with = "crate::read_money")]
    pub total_amount: Money,
    #[serde(deserialize_with = "crate::read_money")]
    pub functional_total_amount: Money,
    pub export_artifact_id: Option<String>,
    pub export_file_name: Option<String>,
    pub export_content_type: Option<String>,
    pub export_byte_size: Option<i64>,
    pub export_sha256: Option<String>,
    pub exported_by_user_id: Option<i64>,
    pub exported_by_impersonator_id: Option<i64>,
    pub exported_at: Option<String>,
    pub confirmed_by_user_id: Option<i64>,
    pub confirmed_by_impersonator_id: Option<i64>,
    pub confirmed_at: Option<String>,
    pub accepted_count: Option<i32>,
    pub rejected_count: Option<i32>,
    pub cancelled_by_user_id: Option<i64>,
    pub cancelled_by_impersonator_id: Option<i64>,
    pub cancelled_at: Option<String>,
    pub cancel_reason: Option<String>,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub created_at: String,
    pub items: Vec<PaymentBatchItem>,
    pub confirmation: Option<PaymentBatchConfirmation>,
    #[serde(default)]
    pub confirmations: Vec<PaymentBatchConfirmation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaymentBatchSummary {
    pub id: i64,
    pub batch_number: i64,
    #[serde(
        serialize_with = "crate::as_text",
        deserialize_with = "crate::read_date"
    )]
    pub payment_date: Date,
    pub paid_from_account_id: i64,
    pub currency_code: String,
    pub format_key: String,
    pub format_display_name: String,
    pub status: String,
    pub reference: Option<String>,
    pub item_count: i32,
    #[serde(deserialize_with = "crate::read_money")]
    pub total_amount: Money,
    #[serde(deserialize_with = "crate::read_money")]
    pub functional_total_amount: Money,
    pub accepted_count: Option<i32>,
    pub rejected_count: Option<i32>,
    pub has_export: bool,
    pub affected_export: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaymentBatchItem {
    pub id: i64,
    pub line_number: i32,
    pub request_id: i64,
    pub request_number: i64,
    pub payment_id: i64,
    pub payment_number: i64,
    pub vendor_id: Option<i64>,
    pub party_key: String,
    pub party_code: String,
    pub party_name: String,
    #[serde(deserialize_with = "crate::read_money")]
    pub amount: Money,
    pub currency_code: String,
    #[serde(serialize_with = "bilibi_finance_ledger::as_decimal_text")]
    pub exchange_rate: Decimal,
    #[serde(deserialize_with = "crate::read_money")]
    pub functional_amount: Money,
    pub payment_reference: Option<String>,
    pub status: String,
    pub bank_reference: Option<String>,
    pub confirmation_detail: Option<String>,
    pub confirmed_at: Option<String>,
    /// Who marked the payment rejected by the bank; `None` when a bank
    /// confirmation file settled it.
    pub rejected_by_user_id: Option<i64>,
    pub rejected_by_impersonator_id: Option<i64>,
    /// A later payment reversed this one.
    pub reversed: bool,
    pub(crate) already_paid: bool,
    pub(crate) needs_paid_review: bool,
    pub(crate) bank_review_resolved: bool,
    pub(crate) supplier_check: bool,
    pub(crate) legacy_paid_review: bool,
    pub(crate) current_attempt: bool,
}

impl PaymentBatchItem {
    pub(crate) fn export_blocker(&self) -> Option<&'static str> {
        if self.bank_review_resolved {
            Some("was reconciled with the bank")
        } else if self.already_paid {
            Some("was already paid")
        } else if self.needs_paid_review {
            Some("needs a bank statement check")
        } else if self.supplier_check {
            Some("needs a supplier check")
        } else {
            None
        }
    }

    pub(crate) fn needs_bank_reconciliation(&self) -> bool {
        self.legacy_paid_review
            && self.current_attempt
            && !self.bank_review_resolved
            && (self.already_paid || self.needs_paid_review)
    }

    pub(crate) fn blocks_standalone_undo(&self) -> bool {
        self.already_paid || self.needs_paid_review || self.bank_review_resolved
    }

    pub(crate) fn can_replace_manual_rejection(&self) -> bool {
        self.rejected_by_user_id.is_some() && !self.reversed && self.needs_bank_reconciliation()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaymentBatchConfirmation {
    pub id: i64,
    pub format_key: String,
    pub artifact_id: Option<String>,
    pub file_name: String,
    pub content_type: String,
    pub byte_size: i64,
    pub sha256: String,
    pub accepted_count: i32,
    pub rejected_count: i32,
    pub imported_by_user_id: i64,
    pub imported_by_impersonator_id: Option<i64>,
    pub imported_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaymentBatchCandidate {
    pub payment_id: i64,
    pub payment_number: i64,
    pub request_id: i64,
    pub request_number: i64,
    #[serde(
        serialize_with = "crate::as_text",
        deserialize_with = "crate::read_date"
    )]
    pub payment_date: Date,
    pub vendor_id: Option<i64>,
    pub party_key: String,
    pub party_code: String,
    pub party_name: String,
    pub paid_from_account_id: i64,
    #[serde(deserialize_with = "crate::read_money")]
    pub amount: Money,
    pub currency_code: String,
    #[serde(serialize_with = "bilibi_finance_ledger::as_decimal_text")]
    pub exchange_rate: Decimal,
    #[serde(deserialize_with = "crate::read_money")]
    pub functional_amount: Money,
    pub reference: Option<String>,
    pub document_numbers: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaymentBatchLink {
    pub batch_id: i64,
    pub batch_number: i64,
    pub batch_status: String,
    pub item_status: String,
}

#[derive(Clone, Debug)]
pub struct NewPaymentBatch {
    pub payment_date: Date,
    pub paid_from_account_id: i64,
    pub format_key: String,
    pub payment_ids: Vec<i64>,
    pub reference: Option<String>,
    pub description: Option<String>,
}

#[derive(Clone)]
pub struct BatchConfirmationInput {
    pub file_name: String,
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

impl fmt::Debug for BatchConfirmationInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchConfirmationInput")
            .field("file_name", &self.file_name)
            .field("content_type", &self.content_type)
            .field("byte_len", &self.bytes.len())
            .finish()
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct BatchExportPreview {
    pub batch_id: i64,
    pub batch_number: i64,
    pub format_key: String,
    pub format_display_name: String,
    pub file_name: String,
    pub media_type: String,
    pub byte_size: i64,
    pub sha256: String,
    pub item_count: i32,
    pub total_amount: Money,
    pub currency_code: String,
    pub preview_lines: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BatchConfirmationPreviewItem {
    pub item_id: i64,
    pub line_number: i32,
    pub payment_id: i64,
    pub payment_number: i64,
    pub request_id: i64,
    pub request_number: i64,
    pub party_code: String,
    pub party_name: String,
    pub amount: Money,
    pub outcome: BatchConfirmationOutcome,
    pub bank_reference: Option<String>,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BatchConfirmationPreview {
    pub batch_id: i64,
    pub batch_number: i64,
    pub format_key: String,
    pub format_display_name: String,
    pub file_name: String,
    pub content_type: String,
    pub byte_size: i64,
    pub sha256: String,
    pub accepted_count: i32,
    pub rejected_count: i32,
    pub pending_count: i32,
    pub accepted_amount: Money,
    pub rejected_amount: Money,
    pub pending_amount: Money,
    pub currency_code: String,
    pub items: Vec<BatchConfirmationPreviewItem>,
}

/// Verified bytes read back from `base/artifacts` for an authenticated download.
pub struct BatchFile {
    pub file_name: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct PaymentBatchQuery {
    pub status: Option<String>,
    pub format_key: Option<String>,
    pub after_id: Option<i64>,
    pub limit: Option<i64>,
    pub newest_first: bool,
}

#[derive(Clone, Debug)]
pub struct PaymentBatchPageQuery {
    pub status: Option<String>,
    pub format_key: Option<String>,
    pub search: String,
    pub page: i64,
    pub page_size: i64,
}

impl Default for PaymentBatchPageQuery {
    fn default() -> Self {
        Self {
            status: None,
            format_key: None,
            search: String::new(),
            page: 1,
            page_size: 25,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PaymentBatchPage {
    pub batches: Vec<PaymentBatchSummary>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
}
