//! Company payables documents, mirroring Bilimbi.Finance.Payables, plus
//! source-backed opening supplier credits and their immutable settlements.
//! Records are immutable after creation; approval and posting advance their
//! status, and ordinary corrections are debit notes. A bill naming order lines
//! is matched against Payables' own copy of the order source, kept from domain
//! events (`orders`). SQL and validation remain private.
mod agent_operations;
mod bank_accounts;
pub use bank_accounts::{PaymentBankAccount, PaymentBankAccountInput};
mod batch_operations;
mod bill_attachments;
mod chart_defaults;
mod contra;
pub use contra::ContraSettlement;
mod contributions;
mod currency;
mod direct_expense;
mod direct_expense_operations;
pub use direct_expense::{DirectExpense, NewDirectExpense};
mod document_page;
mod document_tax;
mod documents;
mod fiscal;
mod fx_posting;
pub use documents::NotPosted;
mod opening;
mod opening_csv;
mod opening_lifecycle;
mod opening_operations;
mod payment_batch_confirm;
mod payment_batch_export;
mod payment_batch_store;
mod payment_batch_types;
mod payment_batches;
mod payment_formats;
pub use payment_batches::{
    BatchConfirmationInput, BatchConfirmationPreview, BatchConfirmationPreviewItem,
    BatchExportPreview, BatchFile, NewPaymentBatch, PaymentBatch, PaymentBatchCandidate,
    PaymentBatchConfirmation, PaymentBatchItem, PaymentBatchLink, PaymentBatchPage,
    PaymentBatchPageQuery, PaymentBatchQuery, PaymentBatchSummary,
};
pub use payment_formats::{
    BatchConfirmationContext, BatchConfirmationItem, BatchConfirmationOutcome,
    BatchConfirmationRow, BatchExportContext, BatchExportItem, ExportedPaymentFile,
    PaymentFileFormat, PaymentFileFormatDefinition, PaymentFileFormatInfo, PaymentFileRegistry,
    PaymentFormatError, PaymentFormatFuture, PaymentFormatReader, GENERIC_CSV_FORMAT,
    PAYMENT_FILE_FORMATS,
};
mod settlements;
mod vendors;
pub use vendors::{Vendor, VendorBankDetails, VendorInput};
mod payments;
pub use payments::{
    Allocation, AllocationInput, NewPayment, Payment, PaymentDecision, PaymentQuery,
    PaymentRequest, PaymentRequestMatch, PaymentRequestPage, PaymentRequestPageQuery,
    PaymentRequestQuery,
};
mod prepayments;
pub use prepayments::{
    NewPrepayment, NewPrepaymentAllocation, OpenPrepaymentPartySummary, OpenPrepaymentSummary,
    Prepayment, PrepaymentAllocation, PrepaymentAllocationInput, PrepaymentAllocationLine,
    PrepaymentAllocationReversal, PrepaymentQuery, PrepaymentReversal,
};
mod settlement_evidence;
pub use settlement_evidence::{
    PaymentAllocationAccount, PaymentAllocationBasis, PaymentSettlementEvidence,
};
mod balances;
pub use balances::{
    AgedDocument, AgedParty, AgedPayables, AgingQuery, BalancePins, ControlAccount, OtherPosting,
    TaxQuery, TaxTotal, TieOut,
};
mod evidence;
mod evidence_datasets;
pub use evidence::EvidencePage;
mod match_operations;
mod matching;
mod order_lines;
mod orders;
mod party_sync;
mod settings;
mod source;
mod store;
mod supplier_issues;
mod web;

use bilibi_agent_api::OperationClient;
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::{FieldError, Ledger, LedgerError, LineDimensionTag, Money};
use bilibi_module_registry::{Layer, Module, Service};
use bilibi_tenancy::Scope;
pub use contributions::{
    APPROVE_DOCUMENTS, APPROVE_MATCH, CAPABILITIES, CREATE_DOCUMENTS, MANAGE_SETTINGS,
    POST_DOCUMENTS, POST_PAYMENTS, SUBMIT_PAYMENTS, VIEW,
};
use jiff::civil::Date;
pub use matching::{MATCH_EXCEPTION_CODES, MATCH_STATUSES};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio_postgres::GenericClient;

pub const MODULE: &str = "finance/payables";
pub const SERVICE: &str = "finance/payables.payables";
pub const PAYMENT_SOURCE: &str = "finance/payables/payment";
pub const DOCUMENT_SOURCE: &str = "finance/payables/document";
pub const PREPAYMENT_SOURCE: &str = prepayments::PREPAYMENT_SOURCE;

inventory::submit! { Module {
    id: MODULE, layer: Layer::Domains,
    dependencies: &["base/agent_api", "base/ai", "base/media", "base/artifacts", "base/audit", "base/authz", "base/database", "base/datetime", "base/events", "base/locale", "base/menu", "base/party_ids", "base/principal_directory", "base/records", "base/settings", "base/tenancy", "base/ui", "core/address", "core/company", "core/currency", "core/party", "finance/attachments", "finance/ledger"],
    migrations: &[
        ("finance-payables-001-documents", include_str!("../migrations/001-documents.sql")),
        ("finance-payables-002-payments", include_str!("../migrations/002-payments.sql")),
        ("finance-payables-003-matching", include_str!("../migrations/003-matching.sql")),
        ("finance-payables-004-vendors", include_str!("../migrations/004-vendors.sql")),
        ("finance-payables-005-vendor-company-scope", include_str!("../migrations/005-vendor-company-scope.sql")),
        ("finance-payables-006-opening-items", include_str!("../migrations/006-opening-items.sql")),
            ("finance-payables-007-opening-lifecycle", include_str!("../migrations/007-opening-lifecycle.sql")),
        ("finance-payables-008-core-party-code", include_str!("../migrations/008-core-party-code.sql")),
            ("finance-payables-009-opening-credits", include_str!("../migrations/009-opening-credits.sql")),
            ("finance-payables-010-credit-settlements", include_str!("../migrations/010-credit-settlements.sql")),
            ("finance-payables-011-drop-vendor-keys", include_str!("../migrations/011-drop-vendor-keys.sql")),
            ("finance-payables-012-payment-batches", include_str!("../migrations/012-payment-batches.sql")),
            ("finance-payables-013-multi-currency-before", include_str!("../migrations/013-multi-currency-before.sql")),
            ("finance-payables-013-multi-currency", include_str!("../migrations/013-multi-currency.sql")),
            ("finance-payables-013-multi-currency-after", include_str!("../migrations/013-multi-currency-after.sql")),
            ("finance-payables-014-line-dimensions", include_str!("../migrations/014-line-dimensions.sql")),
            ("finance-payables-015-payment-bank-details", include_str!("../migrations/015-payment-bank-details.sql")),
            ("finance-payables-016-prepayments", include_str!("../migrations/016-prepayments.sql")),
            ("finance-payables-017-contra-settlements", include_str!("../migrations/017-contra-settlements.sql")),
            ("finance-payables-018-order-line-received-quantity", include_str!("../migrations/018-order-line-received-quantity.sql")),
            ("finance-payables-019-tariff-code", include_str!("../migrations/019-tariff-code.sql")),
            ("finance-payables-020-document-sort-indexes", include_str!("../migrations/020-document-sort-indexes.sql")),
            ("finance-payables-021-already-billed-quantity", include_str!("../migrations/021-already-billed-quantity.sql")),
            ("finance-payables-022-order-line-supplier", include_str!("../migrations/022-order-line-supplier.sql")),
            ("finance-payables-023-bank-rejections", include_str!("../migrations/023-bank-rejections.sql")),
            ("finance-payables-024-already-paid", include_str!("../migrations/024-already-paid.sql")),
            ("finance-payables-025-paid-expenses", include_str!("../migrations/025-paid-expenses.sql")),
            ("finance-payables-026-order-owners", include_str!("../migrations/026-order-owners.sql")),
    ],
    services: &[Service { id: SERVICE, factory: |s| { let catalog = bilibi_module_registry::Catalog::discover(&bilibi_module_registry::discover()?)?; let payables = Arc::new(Payables {
        ai: s.get(bilibi_ai::SERVICE)?,
        ledger: s.get(bilibi_finance_ledger::SERVICE)?,
        attachments: s.get(bilibi_finance_attachments::SERVICE)?,
        currencies: s.get(bilibi_currency::SERVICE)?,
        artifacts: s.get("base/artifacts.store")?,
        parties: s.get("base/tenancy.parties")?,
        records: s.get(bilibi_records::SERVICE)?,
        settings: s.get("base/settings.store")?,
        formats: PaymentFileRegistry::from_catalog(&catalog)?,
        order_source: orders::available(&*s.get::<bilibi_events::Events>(bilibi_events::SERVICE)?),
        events: s.get::<bilibi_events::Events>(bilibi_events::SERVICE)?,
    }); opening_operations::bind(payables.clone())?; agent_operations::bind(payables.clone())?; batch_operations::bind(payables.clone())?; prepayments::operations::bind(payables.clone())?; contra::bind(payables.clone())?; Ok(payables) } }, Service { id: web::PAGES, factory: |s| Ok(Arc::new(bilibi_ui::page::PageService::<Scope, Error>(Arc::new(web::Pages {
        media: s.get(bilibi_media::SERVICE)?,
        background: s.get(bilibi_database::BACKGROUND)?,
        records: s.get(bilibi_records::SERVICE)?,
        parties: s.get("base/tenancy.parties")?,
        contracts: s.get(bilibi_agent_api::page::SERVICE)?,
        payables: s.get(SERVICE)?,
        ledger: s.get(bilibi_finance_ledger::SERVICE)?,
        display: s.get("base/datetime.display")?,
        locales: s.get("base/locale.locales")?,
        directory: s.get(bilibi_finance_ledger::PEOPLE)?,
        panels: bilibi_finance_ledger::record_panels(
            "finance/payables.payment",
            "payables-payment",
        )?,
    })))) }, Service { id: web::FILES, factory: |s| Ok(Arc::new(bilibi_ui::download::DownloadService::<Scope, Error>(Arc::new(web::Downloads {
        payables: s.get(SERVICE)?,
    })))) }],
} }

pub type Result<T> = std::result::Result<T, PayablesError>;
#[derive(Debug, thiserror::Error)]
pub enum PayablesError {
    #[error("Access denied")]
    Unauthorized,
    #[error("Not found")]
    CompanyNotFound,
    #[error("This company is archived and read-only")]
    CompanyArchived,
    #[error("Payables are not configured")]
    PayablesNotConfigured,
    #[error("Not found")]
    DocumentNotFound,
    #[error("Not found")]
    TaxCodeNotFound,
    #[error("The document is not a draft")]
    NotDraft,
    #[error("The document is not approved")]
    NotApproved,
    #[error("The document is already posted")]
    AlreadyPosted,
    #[error("The document cannot be voided")]
    NotVoidable,
    #[error("The corrected document is not a posted bill")]
    NotPostedBill,
    #[error("The amount exceeds what is outstanding")]
    ExceedsOutstanding,
    #[error("Not found")]
    PaymentRequestNotFound,
    #[error("The payment request is already decided")]
    PaymentRequestDecided,
    #[error("Not found")]
    PaymentNotFound,
    #[error("Not found")]
    PrepaymentNotFound,
    #[error("Not found")]
    PrepaymentAllocationNotFound,
    #[error("The payment is already reversed")]
    AlreadyReversed,
    #[error("A reversal cannot be reversed")]
    ReversalNotReversible,
    #[error("Not found")]
    PaymentBatchNotFound,
    #[error("The payment already belongs to an active or confirmed payment batch")]
    PaymentInBatch,
    #[error("The payment batch is not a draft")]
    PaymentBatchNotDraft,
    #[error("The payment batch must be exported before importing confirmation")]
    PaymentBatchNotExported,
    #[error("The payment batch has not been exported yet")]
    PaymentBatchNotExportedYet,
    #[error("Not found")]
    PaymentBatchConfirmationNotFound,
    #[error("The payment batch is already confirmed")]
    PaymentBatchConfirmed,
    #[error("The payment batch already has confirmed items and cannot be cancelled")]
    PaymentBatchPartiallyConfirmed,
    #[error("The bank already accepted this payment")]
    PaymentAcceptedByBank,
    #[error("The bank already rejected this payment")]
    PaymentRejectedByBank,
    #[error("This payment is not marked as rejected")]
    PaymentNotRejected,
    #[error("A bank file recorded this rejection, so it cannot be undone")]
    RejectionFromBankFile,
    #[error("{0}")]
    RejectionUndoBlocked(String),
    #[error("The payment batch is already confirmed. If your bank says it paid a payment that was marked as rejected, choose Undo rejection on that line, then import the file")]
    PaymentBatchConfirmedByHand,
    #[error("The payment batch is cancelled")]
    PaymentBatchCancelled,
    #[error("The payment file format is not installed")]
    PaymentFormatUnavailable,
    #[error("{0}")]
    PaymentFormatFailed(String),
    #[error("The payment batch file could not be stored or read ({0})")]
    BatchStorage(&'static str),
    /// A debit note takes back more of an order line than its bill billed.
    #[error("The quantity exceeds what the bill billed on its order line")]
    ExceedsBilledQuantity,
    #[error("The bill is not held")]
    NotHeld,
    /// The bill's last hold is already approved; post it.
    #[error("The bill's match exceptions are already approved")]
    AlreadyApproved,
    /// A hold was recorded since the one the approver saw.
    #[error("The bill was held again since; review the new figures")]
    StaleHold,
    #[error("Invalid option")]
    InvalidOption,
    #[error("Invalid input")]
    Invalid(Vec<FieldError>),
    #[error(transparent)]
    Ledger(#[from] LedgerError),
    #[error(transparent)]
    Failed(#[from] Error),
}
impl From<tokio_postgres::Error> for PayablesError {
    fn from(e: tokio_postgres::Error) -> Self {
        Self::Failed(e.into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToleranceKind {
    Percent,
    Amount,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tolerance {
    pub kind: ToleranceKind,
    pub value: Decimal,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub payable_account_id: i64,
    pub quantity_tolerance: Option<Tolerance>,
    pub price_tolerance: Option<Tolerance>,
    #[serde(default)]
    pub realized_fx_gain_account_id: Option<i64>,
    #[serde(default)]
    pub realized_fx_loss_account_id: Option<i64>,
    #[serde(default)]
    pub supplier_advance_account_id: Option<i64>,
}
#[derive(Clone, Debug)]
pub struct SettingsInput {
    pub settings: Settings,
    pub reason: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaxCode {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub rate: Decimal,
    pub account_id: i64,
    pub active: bool,
}
#[derive(Clone, Debug)]
pub struct NewTaxCode {
    pub code: String,
    pub details: TaxCodeDetails,
}
#[derive(Clone, Debug)]
pub struct TaxCodeDetails {
    pub name: String,
    pub rate: String,
    pub account_id: i64,
    pub active: bool,
    pub reason: Option<String>,
}
/// Histories retain the reference's explicit `old_*` and `new_*` values,
/// reason, actor, impersonator and database timestamp.
#[derive(Clone, Debug)]
pub struct HistoryPage {
    pub rows: Vec<serde_json::Value>,
    pub next_after: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Party {
    pub key: String,
    pub code: String,
    pub name: String,
    pub tax_id: Option<String>,
    pub registration_id: Option<String>,
    pub address: Option<String>,
}
#[derive(Clone, Debug)]
pub struct NewDocument {
    /// Required for a new bill; a debit note retains its original bill.
    pub vendor_id: Option<i64>,
    pub party_document_number: Option<String>,
    pub document_date: Date,
    pub due_date: Option<Date>,
    /// Optional 3-letter ISO currency code; defaults to the book's currency
    /// for bills and to the original bill's currency for debit notes.
    pub currency_code: Option<String>,
    /// Optional positive exchange rate (`1 currency = rate book`). When
    /// omitted on a foreign bill, resolved from Ledger's `spot` rate on or
    /// before `document_date`. Debit notes inherit their bill's booking rate.
    pub exchange_rate: Option<Decimal>,
    pub description: Option<String>,
    pub lines: Vec<DocumentLineInput>,
    /// None computes tax. Some overrides amounts for the used codes the party states.
    pub tax_lines: Option<Vec<TaxAmountInput>>,
}
#[derive(Clone, Debug)]
pub struct DocumentLineInput {
    pub description: String,
    pub account_id: i64,
    pub amount: Money,
    pub tax_code_id: Option<i64>,
    pub external_order_line_id: Option<String>,
    pub order_line_id: Option<i64>,
    pub quantity: Option<Decimal>,
    /// The product tariff (HS) code, when the line carries one.
    pub tariff_code: Option<String>,
    /// Active dimension values for this expense line. Empty when it has none.
    pub dimensions: Vec<LineDimensionTag>,
}
#[derive(Clone, Debug)]
pub struct TaxAmountInput {
    pub tax_code_id: i64,
    pub tax_amount: Money,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DocumentLine {
    pub id: i64,
    pub line_number: i32,
    pub description: String,
    pub account_id: i64,
    #[serde(deserialize_with = "read_money")]
    pub amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_amount: Money,
    pub tax_code_id: Option<i64>,
    pub external_order_line_id: Option<String>,
    pub order_line_id: Option<i64>,
    pub quantity: Option<Decimal>,
    /// The product tariff (HS) code, empty when the line carries none.
    #[serde(default)]
    pub tariff_code: String,
    /// Active dimension values stored with this expense line.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dimensions: Vec<LineDimensionTag>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaxLine {
    pub id: i64,
    pub line_number: i32,
    pub tax_code_id: i64,
    pub tax_code: String,
    pub rate: Decimal,
    pub account_id: i64,
    #[serde(deserialize_with = "read_money")]
    pub taxable_amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub tax_amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_taxable_amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_tax_amount: Money,
    /// The tariff code the tax lines of this code were grouped under.
    #[serde(default)]
    pub tariff_code: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Document {
    #[serde(default)]
    pub settlements: Vec<serde_json::Value>,
    pub opening: Option<serde_json::Value>,
    pub id: i64,
    pub vendor_id: Option<i64>,
    pub document_type: String,
    pub status: String,
    pub document_number: Option<i64>,
    pub corrects_document_id: Option<i64>,
    pub party: Party,
    pub party_document_number: Option<String>,
    #[serde(serialize_with = "as_text", deserialize_with = "read_date")]
    pub document_date: Date,
    #[serde(serialize_with = "as_text", deserialize_with = "read_date")]
    pub due_date: Date,
    pub currency_code: String,
    pub book_currency_code: String,
    #[serde(serialize_with = "bilibi_finance_ledger::as_decimal_text")]
    pub exchange_rate: Decimal,
    pub description: Option<String>,
    #[serde(deserialize_with = "read_money")]
    pub total_net: Money,
    #[serde(deserialize_with = "read_money")]
    pub total_tax: Money,
    #[serde(deserialize_with = "read_money")]
    pub total: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_total_net: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_total_tax: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_total: Money,
    pub created_by_user_id: i64,
    pub created_by_impersonator_id: Option<i64>,
    pub created_at: String,
    pub approved_by_user_id: Option<i64>,
    pub approved_by_impersonator_id: Option<i64>,
    pub approved_at: Option<String>,
    pub posted_by_user_id: Option<i64>,
    pub posted_by_impersonator_id: Option<i64>,
    pub posted_at: Option<String>,
    pub voided_by_user_id: Option<i64>,
    pub voided_by_impersonator_id: Option<i64>,
    pub voided_at: Option<String>,
    pub void_reason: Option<String>,
    pub payable_account_id: Option<i64>,
    pub entry_id: Option<i64>,
    pub entry_number: Option<i64>,
    pub lines: Vec<DocumentLine>,
    pub tax_lines: Vec<TaxLine>,
    #[serde(default)]
    pub debit_note_ids: Vec<i64>,
    #[serde(default, deserialize_with = "read_optional_money")]
    pub outstanding: Option<Money>,
    #[serde(default, deserialize_with = "read_optional_money")]
    pub functional_outstanding: Option<Money>,
    /// None unless a bill (not voided) names an order line; else one of
    /// [`MATCH_STATUSES`] (`review_needed` when an open match review exists,
    /// otherwise read from its latest match event).
    pub match_status: Option<String>,
    /// Every match attempt, oldest first.
    pub match_events: Vec<MatchEvent>,
    /// Post-posting review flags when total billed exceeds net received quantity.
    #[serde(default)]
    pub match_reviews: Vec<MatchReview>,
    #[serde(default)]
    pub contra_settlements: Vec<ContraSettlement>,
}
/// Flag recorded on a posted bill when an order line's total billed quantity
/// (including pre-entry billing) exceeds net received quantity plus tolerance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchReview {
    pub id: i64,
    pub order_line_id: i64,
    pub billed_quantity: Decimal,
    pub received_quantity: Decimal,
    pub reason: String,
    pub status: String,
    pub resolution_reason: Option<String>,
    pub resolved_at: Option<String>,
}
/// One append-only match record: `held`, `exception_approved` (naming the
/// hold it approves, with a reason) or `posted`, with the database's time.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MatchEvent {
    pub id: i64,
    pub event: String,
    pub reason: Option<String>,
    pub held_event_id: Option<i64>,
    pub actor_user_id: i64,
    pub actor_impersonator_id: Option<i64>,
    pub occurred_at: String,
    /// One per bill line naming an order line; none for an approval.
    pub lines: Vec<MatchLine>,
}
/// The figures one match compared for one bill line. Ordered and received
/// figures are absent when the order source could not answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchLine {
    pub line_number: i32,
    pub order_line_id: i64,
    pub order_number: Option<i64>,
    pub billed_quantity: Decimal,
    pub billed_unit_price: Decimal,
    pub previously_billed_quantity: Decimal,
    pub ordered_quantity: Option<Decimal>,
    pub ordered_unit_price: Option<Decimal>,
    pub received_quantity: Option<Decimal>,
    pub quantity_tolerance: Option<Tolerance>,
    pub price_tolerance: Option<Tolerance>,
    pub exceptions: Vec<MatchException>,
}
/// One of [`MATCH_EXCEPTION_CODES`] with its plain-language detail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchException {
    pub code: String,
    pub detail: String,
}
/// What `approve_match_exception` takes: the reason, and the `id` of the
/// hold the approver saw in `match_events`.
#[derive(Clone, Debug)]
pub struct MatchApproval {
    pub reason: String,
    pub held_event_id: i64,
}
impl Document {
    pub fn label(&self) -> String {
        document_label(&self.document_type, self.document_number)
    }
}
fn document_label(document_type: &str, number: Option<i64>) -> String {
    let kind = match document_type {
        "bill" => "Bill",
        "opening_credit" => "Supplier credit",
        _ => "Debit note",
    };
    match number {
        Some(n) => format!("{kind} {n}"),
        None => format!("{kind} (no number yet)"),
    }
}
#[derive(Clone, Debug)]
pub struct DocumentQuery {
    pub document_type: Option<String>,
    pub status: Option<String>,
    pub party_key: Option<String>,
    pub from: Option<Date>,
    pub to: Option<Date>,
    pub after: Option<(Date, i64)>,
    pub limit: i64,
}
impl Default for DocumentQuery {
    fn default() -> Self {
        Self {
            document_type: None,
            status: None,
            party_key: None,
            from: None,
            to: None,
            after: None,
            limit: 100,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DocumentSort {
    #[default]
    DocumentDate,
    DocumentNumber,
    PartyDocumentNumber,
    DueDate,
    PartyName,
    Total,
    Status,
}
impl DocumentSort {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "document_date" => Some(Self::DocumentDate),
            "document_number" => Some(Self::DocumentNumber),
            "party_document_number" => Some(Self::PartyDocumentNumber),
            "due_date" => Some(Self::DueDate),
            "party_name" => Some(Self::PartyName),
            "total" => Some(Self::Total),
            "status" => Some(Self::Status),
            _ => None,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortDirection {
    Asc,
    #[default]
    Desc,
}
impl SortDirection {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "asc" => Some(Self::Asc),
            "desc" => Some(Self::Desc),
            _ => None,
        }
    }
}
#[derive(Clone, Debug)]
pub struct DocumentPageQuery {
    pub source: Option<String>,
    pub document_type: Option<String>,
    /// A stored status, or where a posted bill's money is: `unpaid` (still
    /// owed, overdue included), `overdue` or `paid`.
    pub status: Option<String>,
    pub search: String,
    pub page: i64,
    pub page_size: i64,
    /// The day overdue is counted against: today where the company is.
    /// Absent means today in UTC.
    pub as_of: Option<Date>,
    pub sort_by: DocumentSort,
    pub sort_dir: SortDirection,
}
impl Default for DocumentPageQuery {
    fn default() -> Self {
        Self {
            source: None,
            document_type: None,
            status: None,
            search: String::new(),
            page: 1,
            page_size: 25,
            as_of: None,
            sort_by: DocumentSort::DocumentDate,
            sort_dir: SortDirection::Desc,
        }
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct DocumentPage {
    pub documents: Vec<DocumentPageRow>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
    /// The day `days_overdue` was counted against.
    pub as_of: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DocumentPageRow {
    pub id: i64,
    pub document_number: Option<i64>,
    pub document_type: String,
    pub party_code: String,
    pub party_name: String,
    pub party_document_number: Option<String>,
    pub document_date: String,
    pub due_date: String,
    pub total: Decimal,
    /// What a posted bill or supplier credit still owes; absent otherwise.
    pub outstanding: Option<Decimal>,
    pub currency_code: String,
    pub book_currency_code: String,
    #[serde(serialize_with = "bilibi_finance_ledger::as_decimal_text")]
    pub exchange_rate: Decimal,
    pub functional_total: Decimal,
    pub functional_outstanding: Option<Decimal>,
    pub status: String,
    pub match_status: Option<String>,
    pub opening: bool,
    /// An opening bill a later opening register replaced: kept as source
    /// evidence, it owes nothing and was never paid.
    pub replaced: bool,
    /// Where a posted bill's money is; absent on anything else.
    pub payment_status: Option<bilibi_finance_ledger::PaymentStatus>,
    /// Days past the due date while money is still owed.
    pub days_overdue: Option<i64>,
}

pub struct Payables {
    ai: Arc<bilibi_ai::Ai>,
    ledger: Arc<Ledger>,
    attachments: Arc<bilibi_finance_attachments::Attachments>,
    currencies: Arc<bilibi_currency::Currencies>,
    artifacts: Arc<bilibi_artifacts::Artifacts>,
    parties: Arc<bilibi_tenancy::PartyProofs>,
    records: Arc<bilibi_records::Records>,
    settings: Arc<bilibi_settings::Settings>,
    formats: PaymentFileRegistry,
    /// Whether every order-source event the copy reads is mounted.
    order_source: bool,
    events: std::sync::Arc<bilibi_events::Events>,
}
impl Payables {
    /// Whether an order source is mounted, so a bill line may name an order
    /// line (Bilimbi `OrderSource.available?/0`).
    pub fn order_source_available(&self) -> bool {
        self.order_source
    }
    async fn write<'c>(
        &self,
        client: &'c mut tokio_postgres::Client,
        scope: &Scope,
        company: i64,
        capability: &str,
        action: &str,
    ) -> Result<MutationTransaction<'c>> {
        self.write_all(client, scope, company, &[capability], action)
            .await
    }
    async fn write_all<'c>(
        &self,
        client: &'c mut tokio_postgres::Client,
        scope: &Scope,
        company: i64,
        capabilities: &[&str],
        action: &str,
    ) -> Result<MutationTransaction<'c>> {
        self.ledger
            .write(client, scope, company, capabilities, action)
            .await
            .map_err(|e| match e {
                LedgerError::Unauthorized => PayablesError::Unauthorized,
                LedgerError::CompanyNotFound => PayablesError::CompanyNotFound,
                LedgerError::CompanyArchived => PayablesError::CompanyArchived,
                e => PayablesError::Ledger(e),
            })
    }
}
async fn authorize(
    c: &(impl GenericClient + Sync),
    s: &Scope,
    company: i64,
    cap: &str,
) -> Result<()> {
    bilibi_company::authorize_work_target(c, s, company, cap)
        .await
        .map(|_| ())
        .map_err(refusal)
}
fn refusal(e: Error) -> PayablesError {
    match e {
        Error::Forbidden | Error::Unauthorized => PayablesError::Unauthorized,
        Error::NotFound => PayablesError::CompanyNotFound,
        e => PayablesError::Failed(e),
    }
}
fn invalid(field: &'static str, message: impl Into<String>) -> PayablesError {
    PayablesError::Invalid(vec![FieldError::new(field, message)])
}

fn as_text<S: serde::Serializer>(
    date: &Date,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&date.to_string())
}

fn read_date<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Date, D::Error> {
    String::deserialize(d)?
        .parse()
        .map_err(serde::de::Error::custom)
}

fn read_money<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Money, D::Error> {
    let amount = <Decimal as serde::Deserialize>::deserialize(d)?;
    Money::new(amount, bilibi_finance_ledger::MinorUnits::new(4).unwrap())
        .map_err(serde::de::Error::custom)
}

fn read_optional_money<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Money>, D::Error> {
    Option::<Decimal>::deserialize(d)?
        .map(|amount| {
            Money::new(amount, bilibi_finance_ledger::MinorUnits::new(4).unwrap())
                .map_err(serde::de::Error::custom)
        })
        .transpose()
}

async fn join(tx: &MutationTransaction<'_>, s: &Scope, company: i64, cap: &str) -> Result<()> {
    authorize(tx.sql(), s, company, cap).await?;
    bilibi_company::require_writable(tx.sql(), s, company, true)
        .await
        .map(|_| ())
        .map_err(|e| match e {
            bilibi_company::WriteError::Archived => PayablesError::CompanyArchived,
            bilibi_company::WriteError::NotFound => PayablesError::CompanyNotFound,
            bilibi_company::WriteError::Access(e) => refusal(e),
            _ => PayablesError::Failed(Error::Internal),
        })
}
