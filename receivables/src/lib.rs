//! Receivables documents, settlements and figures, mirroring Bilimbi.Finance.Receivables.
//! H2 exposes reviewed agent operations. The reference has no pages (`web: nil`);
//! `web/` adds them, calling those same operations (ADR 01).
mod agent_operations;
mod billing;
mod cash_discounts;
mod chart_defaults;
mod commerce_invoice;
mod companies;
mod configuration;
mod contra;
mod contributions;
mod counter;
mod default_tax;
mod deliveries;
mod document_page;
mod documents;
mod evidence;
mod evidence_datasets;
mod fiscal;
mod fx;
mod mail;
mod opening;
mod opening_operations;
mod order_operations;
mod orders;
mod payment_terms;
mod pdf;
mod ports;
mod posting;
mod prepayments;
mod print_layouts;
mod print_snapshot;
mod print_values;
mod readiness;
mod records;
mod reports;
mod returns;
mod settlements;
mod sources;
mod statement_mail;
mod store;
mod validation;
mod web;
mod write_offs;

pub use cash_discounts::{
    CashDiscountAllocationFact, CashDiscountSettlement, CashDiscountTerm,
    EVENT_REVERSED as CASH_DISCOUNT_REVERSED_EVENT, EVENT_SETTLED as CASH_DISCOUNT_SETTLED_EVENT,
};
pub use contra::ContraSettlement;
pub use contributions::{
    APPROVE_WRITE_OFFS, CAPABILITIES, ISSUE, MANAGE_CUSTOMERS, MANAGE_DOCUMENTS, MANAGE_SETUP,
    POST_PAYMENTS, SALES_WORKFLOW, SUBMIT_WRITE_OFFS, VIEW,
};
pub use deliveries::SalesDelivery;
pub use documents::parts::{Whole, WholeLine, WholeTax};
pub use evidence::EvidencePage;
pub use fiscal::Fiscal;
pub use orders::SalesOrder;
pub use pdf::PdfFile;
pub use prepayments::{
    OpenPrepaymentPartySummary, OpenPrepaymentSummary, Prepayment, PrepaymentAllocation,
    PrepaymentAllocationLine, PrepaymentAllocationReversal, PrepaymentQuery, PrepaymentReversal,
};
pub use readiness::{InvoicingReadiness, ReadinessItem, ReadinessStatus};
pub use records::{
    Allocation, Customer, Document, DocumentLine, DocumentQuery, InvoiceLayout, Page, Payment,
    PaymentQuery, PaymentReversal, Series, Setup, SetupChange, TaxCode, TaxLine,
};
pub use reports::{
    AgedCustomer, AgedDocument, AgedReceivables, AgingBucket, AgingOptions, BalancePins,
    CashDiscountTaxTotal, ControlAccountTieOut, ControlAccountsTieOut, OtherPosting,
    ReceivedTaxOptions, ReceivedTaxTotal, TaxOptions, TaxTotal,
};
pub use returns::SalesReturn;
pub use write_offs::{WriteOff, WriteOffEvent};

use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_attachments::Attachments;
use bilibi_finance_ledger::{Ledger, LedgerError};
use bilibi_module_registry::{Layer, Module, Service};
use bilibi_tenancy::Scope;
use std::sync::Arc;
use tokio_postgres::GenericClient;

pub const MODULE: &str = "finance/receivables";
pub const SERVICE: &str = "finance/receivables.receivables";

inventory::submit! {
    Module {
        id: MODULE, layer: Layer::Domains,
        dependencies: &["base/artifacts", "base/branding", "base/media", "base/mail", "base/templates", "base/settings", "base/settings_editor", "base/agent_api", "base/audit", "base/authz", "base/database", "base/datetime", "base/events", "base/notifications", "base/queue", "base/schedule", "base/locale", "base/menu", "base/party_ids", "base/ports", "base/principal_directory", "base/records", "base/tenancy", "base/ui", "core/address", "core/company", "core/currency", "core/party", "finance/ledger", "finance/attachments"],
        migrations: &[("finance-receivables-001-receivables", include_str!("../migrations/001-receivables.sql")), ("finance-receivables-002-write-offs", include_str!("../migrations/002-write-offs.sql")), ("finance-receivables-003-core-company", include_str!("../migrations/003-core-company.sql")), ("finance-receivables-004-opening-items", include_str!("../migrations/004-opening-items.sql")),
            ("finance-receivables-005-opening-lifecycle", include_str!("../migrations/005-opening-lifecycle.sql")), ("finance-receivables-006-party-facts", include_str!("../migrations/006-party-facts.sql")), ("finance-receivables-007-core-party-code", include_str!("../migrations/007-core-party-code.sql")),
            ("finance-receivables-008-opening-credits", include_str!("../migrations/008-opening-credits.sql")),
            ("finance-receivables-009-credit-settlements", include_str!("../migrations/009-credit-settlements.sql")),
            ("finance-receivables-010-invoice-layout", include_str!("../migrations/010-invoice-layout.sql")),
            ("finance-receivables-011-sales-orders", include_str!("../migrations/011-sales-orders.sql")),
            ("finance-receivables-012-mail", include_str!("../migrations/012-mail.sql")),
            ("finance-receivables-013-statement-mail", include_str!("../migrations/013-statement-mail.sql")),
            ("finance-receivables-014-print-facts", include_str!("../migrations/014-print-facts.sql")),
            ("finance-receivables-015-cash-discounts-before", include_str!("../migrations/015-cash-discounts-before.sql")),
            ("finance-receivables-015-cash-discounts", include_str!("../migrations/015-cash-discounts.sql")),
            ("finance-receivables-015-cash-discounts-after", include_str!("../migrations/015-cash-discounts-after.sql")),
            ("finance-receivables-016-cash-discount-term-required", include_str!("../migrations/016-cash-discount-term-required.sql")),
            ("finance-receivables-017-multi-currency-before", include_str!("../migrations/017-multi-currency-before.sql")),
            ("finance-receivables-017-multi-currency", include_str!("../migrations/017-multi-currency.sql")),
            ("finance-receivables-017-multi-currency-after", include_str!("../migrations/017-multi-currency-after.sql")),
            ("finance-receivables-018-line-dimensions", include_str!("../migrations/018-line-dimensions.sql")),
            ("finance-receivables-019-prepayments", include_str!("../migrations/019-prepayments.sql")),
            ("finance-receivables-020-sales-deliveries", include_str!("../migrations/020-sales-deliveries.sql")),
            ("finance-receivables-021-contra-settlements", include_str!("../migrations/021-contra-settlements.sql")),
            ("finance-receivables-022-sales-returns", include_str!("../migrations/022-sales-returns.sql")),
            ("finance-receivables-023-cash-discount-tax", include_str!("../migrations/023-cash-discount-tax.sql")), ("finance-receivables-024-tariff-code", include_str!("../migrations/024-tariff-code.sql")),
            ("finance-receivables-025-document-source", include_str!("../migrations/025-document-source.sql")),
            ("finance-receivables-026-price-includes-tax", include_str!("../migrations/026-price-includes-tax.sql")),
            ("finance-receivables-027-sales-billing", include_str!("../migrations/027-sales-billing.sql")),
            ("finance-receivables-028-discarded-sales-draft-links", include_str!("../migrations/028-discarded-sales-draft-links.sql")),
            ("finance-receivables-029-default-tax", include_str!("../migrations/029-default-tax.sql")),
            ("finance-receivables-030-mail-failure-reason", include_str!("../migrations/030-mail-failure-reason.sql"))],
        services: &[Service { id: SERVICE, factory: |services| {
            let receivables = Arc::new(Receivables {
                ledger: services.get(bilibi_finance_ledger::SERVICE)?,
                currencies: services.get(bilibi_currency::SERVICE)?,
                attachments: services.get(bilibi_finance_attachments::SERVICE)?,
                templates: services.get(bilibi_templates::SERVICE)?,
                parties: services.get("base/tenancy.parties")?,
                records: services.get(bilibi_records::SERVICE)?,
                artifacts: services.get("base/artifacts.store")?,
                branding: services.get(bilibi_branding::SERVICE)?,
                media: services.get(bilibi_media::SERVICE)?,
                settings: services.get("base/settings.store")?,
                queue: services.get(bilibi_queue::SERVICE)?,
                events: services.get(bilibi_events::SERVICE)?,
            });
            services.get::<bilibi_notifications::NotificationBoundary>("base/notifications.sink")?.register_todos(Arc::new(counter::CounterTodos))?;
            agent_operations::bind(receivables.clone())?;
            cash_discounts::bind(receivables.clone())?;
            order_operations::bind(receivables.clone())?;
            opening_operations::bind(receivables.clone())?;
            prepayments::operations::bind(receivables.clone())?;
            contra::bind(receivables.clone())?;
            Ok(receivables)
        }}, Service { id: mail::ENDING_SERVICE, factory: |services| Ok(Arc::new(bilibi_queue::EndingService(Arc::new(mail::MailEnded { receivables: services.get(SERVICE)? })))) }, Service { id: mail::SERVICE, factory: |services| Ok(Arc::new(bilibi_queue::HandlerService(Arc::new(mail::SendInvoice { receivables: services.get(SERVICE)?, mailer: services.get(bilibi_mail::SERVICE)? })))) }, Service { id: orders::SWEEP_SERVICE, factory: |services| Ok(Arc::new(bilibi_queue::HandlerService(Arc::new(orders::InvoiceOrders {
            receivables: services.get(SERVICE)?, schedule: services.get("base/schedule.store")?, queue: services.get(bilibi_queue::SERVICE)?,
        })))) }, Service { id: counter::JOB_SERVICE, factory: |services| Ok(Arc::new(bilibi_queue::HandlerService(Arc::new(counter::Worker { receivables: services.get(SERVICE)? })))) }, Service { id: deliveries::DELIVERY_JOB_SERVICE, factory: |services| Ok(Arc::new(bilibi_queue::HandlerService(Arc::new(deliveries::InvoiceDelivery { receivables: services.get(SERVICE)? })))) }, Service { id: commerce_invoice::JOB_SERVICE, factory: |services| Ok(Arc::new(bilibi_queue::HandlerService(Arc::new(commerce_invoice::CommerceInvoice { receivables: services.get(SERVICE)? })))) }, Service { id: commerce_invoice::ENDING_SERVICE, factory: |services| Ok(Arc::new(bilibi_queue::EndingService(Arc::new(commerce_invoice::CommerceInvoiceEnded { receivables: services.get(SERVICE)? })))) }, Service { id: returns::RETURN_JOB_SERVICE, factory: |services| Ok(Arc::new(bilibi_queue::HandlerService(Arc::new(returns::CreditReturn { receivables: services.get(SERVICE)? })))) }, Service { id: pdf::FILES, factory: |services| Ok(Arc::new(bilibi_ui::download::DownloadService::<Scope, Error>(Arc::new(pdf::Downloads { receivables: services.get(SERVICE)? })))) }, Service { id: web::PAGES, factory: |services| Ok(Arc::new(bilibi_ui::page::PageService::<Scope, Error>(Arc::new(web::Pages {
            contracts: services.get(bilibi_agent_api::page::SERVICE)?,
            display: services.get("base/datetime.display")?,
            locales: services.get("base/locale.locales")?,
            parties: services.get("base/tenancy.parties")?,
            records: services.get(bilibi_records::SERVICE)?,
            directory: services.get(bilibi_finance_ledger::PEOPLE)?,
            panels: bilibi_finance_ledger::record_panels(
                "finance/receivables.document",
                "receivables-document",
            )?,
        })))) }],
    }
}

pub type Result<T> = std::result::Result<T, ReceivableError>;

#[derive(Debug, thiserror::Error)]
pub enum ReceivableError {
    #[error("Access denied")]
    Unauthorized,
    #[error("Not found")]
    CompanyNotFound,
    #[error("This company is archived and read-only")]
    CompanyArchived,
    #[error("Receivables is not configured")]
    NotConfigured,
    #[error("Series not found")]
    SeriesNotFound,
    #[error("Tax code not found")]
    TaxCodeNotFound,
    #[error("Cash discount term not found")]
    CashDiscountTermNotFound,
    #[error("Customer not found")]
    CustomerNotFound,
    #[error("Document not found")]
    DocumentNotFound,
    #[error("Not a draft")]
    NotADraft,
    #[error("Payment not found")]
    PaymentNotFound,
    #[error("Customer deposit not found")]
    PrepaymentNotFound,
    #[error("Customer deposit allocation not found")]
    PrepaymentAllocationNotFound,
    #[error("Already reversed")]
    AlreadyReversed,
    #[error(transparent)]
    Attachment(#[from] bilibi_finance_attachments::AttachmentError),
    #[error("PDF could not be generated: {0}")]
    Pdf(&'static str),
    #[error("Only issued documents can be printed")]
    NotIssued,
    #[error("Invalid option")]
    InvalidOption,
    #[error("Invalid input")]
    Invalid(Vec<FieldError>),
    #[error(transparent)]
    Ledger(#[from] LedgerError),
    #[error(transparent)]
    Failed(#[from] Error),
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct FieldError {
    pub field: String,
    /// One-based input line number, if this error belongs to a line.
    pub line: Option<usize>,
    pub message: String,
}

pub(crate) fn invalid(field: &str, message: impl Into<String>) -> ReceivableError {
    ReceivableError::Invalid(vec![FieldError {
        field: field.into(),
        line: None,
        message: message.into(),
    }])
}

fn refusal(error: Error) -> ReceivableError {
    match error {
        Error::Forbidden | Error::Unauthorized => ReceivableError::Unauthorized,
        Error::NotFound => ReceivableError::CompanyNotFound,
        other => ReceivableError::Failed(other),
    }
}

pub(crate) async fn authorize(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    capability: &str,
) -> Result<()> {
    bilibi_company::authorize_work_target(client, scope, company, capability)
        .await
        .map(|_| ())
        .map_err(refusal)
}

/// Each method authorizes the sealed scope and explicit target company.
/// Attributes are JSON objects with Bilimbi's field names; immutable and
/// unknown fields are ignored, and omitted fields preserve existing values.
pub struct Receivables {
    artifacts: Arc<bilibi_artifacts::Artifacts>,
    branding: Arc<bilibi_branding::Branding>,
    media: Arc<bilibi_media::Media>,
    settings: Arc<bilibi_settings::Settings>,
    ledger: Arc<Ledger>,
    currencies: Arc<bilibi_currency::Currencies>,
    attachments: Arc<Attachments>,
    templates: Arc<bilibi_templates::Templates>,
    parties: Arc<bilibi_tenancy::PartyProofs>,
    records: Arc<bilibi_records::Records>,
    queue: Arc<bilibi_queue::Queue>,
    events: Arc<bilibi_events::Events>,
}

impl Receivables {
    async fn authorize_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company: i64,
        capability: &str,
    ) -> Result<()> {
        bilibi_company::authorize_work_target(client, scope, company, capability)
            .await
            .map(|_| ())
            .map_err(refusal)
    }

    // No pooled side reads: preparation and execution share the handed client.
    async fn join(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company: i64,
        capability: &str,
    ) -> Result<()> {
        self.lock(client, scope, company, capability, true).await
    }

    async fn join_waiting(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company: i64,
        capability: &str,
    ) -> Result<()> {
        self.lock(client, scope, company, capability, false).await
    }

    async fn lock(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company: i64,
        capability: &str,
        nowait: bool,
    ) -> Result<()> {
        self.authorize_on(client, scope, company, capability)
            .await?;
        // Match Ledger::write's company lock. Account and desk proofs may
        // hold KEY SHARE while their mutations wait for the company. Non-waiting
        // previews use SKIP LOCKED so a competing writer returns Conflict
        // without aborting the transaction (55P03).
        let row = if nowait {
            let Some(row) = client
                .query_opt(
                    "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR NO KEY UPDATE SKIP LOCKED",
                    &[&scope.tenant(), &company],
                )
                .await?
            else {
                let live = client
                    .query_opt(
                        "SELECT 1 FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL",
                        &[&scope.tenant(), &company],
                    )
                    .await?
                    .is_some();
                return Err(if live {
                    ReceivableError::Failed(Error::Conflict)
                } else {
                    ReceivableError::CompanyNotFound
                });
            };
            row
        } else {
            client
                .query_opt(
                    "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR NO KEY UPDATE",
                    &[&scope.tenant(), &company],
                )
                .await?
                .ok_or(ReceivableError::CompanyNotFound)?
        };
        if row.get::<_, String>(0) == "archived" {
            return Err(ReceivableError::CompanyArchived);
        }
        Ok(())
    }

    pub fn series_kinds() -> &'static [&'static str] {
        &["invoice", "credit_note", "payment"]
    }
    pub fn document_kinds() -> &'static [&'static str] {
        &["invoice", "credit_note"]
    }

    async fn write<'c>(
        &self,
        client: &'c mut tokio_postgres::Client,
        scope: &Scope,
        company: i64,
        capability: &str,
        action: &str,
    ) -> Result<MutationTransaction<'c>> {
        authorize(client, scope, company, capability).await?;
        let tx = self
            .ledger
            .write(client, scope, company, &[capability], action)
            .await
            .map_err(|e| match e {
                LedgerError::CompanyNotFound => ReceivableError::CompanyNotFound,
                LedgerError::CompanyArchived => ReceivableError::CompanyArchived,
                LedgerError::Unauthorized => ReceivableError::Unauthorized,
                other => ReceivableError::Ledger(other),
            })?;
        authorize(tx.sql(), scope, company, capability).await?;
        Ok(tx)
    }
}

pub use bilibi_finance_ledger::PartyFacts;
