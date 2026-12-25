//! Bank reconciliation, module `finance/reconciliation` (Bilimbi
//! `Bilimbi.Finance.Reconciliation`): a company's bank accounts, each mapped
//! to one ledger account and carrying the import mapping its bank's CSV export
//! is read through, and the bank statements imported for them; the opening
//! bridge between an approved opening entry, the source statement and its
//! outstanding items; the matches between statement lines and the book side;
//! the reconciliations of an account as of a statement end date; and the bank
//! charges and interest posted from statement lines.
//!
//! Every function takes the sealed [`Scope`] it was handed and an explicit
//! company id. Reads authorize `finance.reconciliation.view` and writes their
//! own capability for the scope's actor and the target company at the moment
//! they run, through Core Company's `authorize_work_target`: a missing grant, or a
//! sibling company without tenant-wide reach, is
//! [`ReconciliationError::Unauthorized`], and a company the scope cannot see
//! is [`ReconciliationError::CompanyNotFound`]. A write then holds the
//! company's row lock for its mutation transaction, so an archived company is
//! [`ReconciliationError::CompanyArchived`] and the company's reconciliation
//! writes run one at a time.
//!
//! The ledger is read only through `finance/ledger`'s facade with the same
//! scope, so a call that reads the chart (adding or changing a bank account)
//! or the book (importing a statement) also needs `finance.ledger.view`, and
//! the file an import keeps needs `finance.attachments.create`: each facade
//! authorizes its own calls.
//!
//! A bank account names an active asset account of the ledger that no other
//! bank account maps, and keeps it for good. Its name, counter accounts, match
//! window, import mapping and active flag change in place, and every change
//! is appended to its change log with the field, the values before and after,
//! the actor, the reason and the database's time. A bank account is never
//! deleted; deactivate it, and it imports and reconciles no more.
//!
//! A statement and its lines are inserted in one transaction, together with
//! the file itself kept whole as the statement's source document through
//! `finance/attachments` ([`STATEMENT_SOURCE`]), and are never changed or
//! deleted. Opening bridges expose their retained source statements through
//! [`OPENING_BRIDGE_SOURCE`]. The same statement file (by SHA-256) and the
//! same line (by fingerprint) are refused a second time; PostgreSQL refuses
//! them on its own as well.
//!
//! A match groups statement lines of a bank account with ledger entries on
//! its ledger account, or with one outstanding opening item, whose sides
//! agree. It is undone only by an appended `unmatched` event with a reason;
//! PostgreSQL refuses a line, entry or opening item in two standing matches.
//! A reconciliation reads its figures at pinned entry, statement, match-event
//! and opening-bridge boundaries, is finalised once its difference is zero by
//! someone other than whoever opened it (or as the ledger's approval exception
//! while the company does not separate duties), and keeps the matches it
//! counted for good.
//!
//! Results are plain records; the schema, SQL and validation stay private.
mod bank_accounts;
mod contributions;
mod csv;
mod currency;
mod evidence;
mod guess;
mod import;
mod mapping;
mod matching;
mod opening;
mod opening_operations;
mod operations;
mod posting;
mod reconciliations;
mod source;
mod statement_checks;
mod statement_import;
mod statements;
mod suggestions;
mod web;

pub use contributions::{
    CAPABILITIES, FINALISE_RECONCILIATIONS, IMPORT_STATEMENTS, MANAGE_BANK_ACCOUNTS,
    MANAGE_MATCHES, MANAGE_RECONCILIATIONS, MANAGE_STATEMENT_LINES, POST_STATEMENT_LINES, VIEW,
};
pub use evidence::EvidencePage;
pub use import::{PreviewLine, StatementPreview, MAX_LINES};
pub use mapping::{
    Column, ImportMapping, AMOUNT_SIGNS, DATE_FORMATS, DECIMAL_SEPARATORS, DELIMITERS,
};
pub use posting::KINDS as POSTING_KINDS;
pub use source::{OPENING_BRIDGE_SOURCE, STATEMENT_SOURCE};

use bilibi_currency::Currencies;
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_attachments::{AttachmentError, Attachments, NewFile};
use bilibi_finance_ledger::{
    Approval, Entry, EntryQuery, Ledger, LedgerError, MinorUnits, Money, Preparer,
};
use bilibi_module_registry::{Layer, Module, Service};
use bilibi_tenancy::Scope;
use bilibi_ui::page::PageService;
use jiff::{civil::Date, Timestamp};
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

/// The descriptor id.
pub const MODULE: &str = "finance/reconciliation";
/// The registry service id of the [`Reconciliation`] facade.
pub const SERVICE: &str = "finance/reconciliation.reconciliation";

inventory::submit! {
    Module {
        id: MODULE, layer: Layer::Domains,
        dependencies: &[
            "base/agent_api", "base/authz", "base/database", "base/datetime", "base/party_ids", "base/locale", "base/menu", "base/principal_directory", "base/tenancy", "base/ui", "core/company", "core/currency", "finance/attachments", "finance/ledger",
        ],
        migrations: &[
            ("finance-reconciliation-001-reconciliation", include_str!("../migrations/001-reconciliation.sql")),
            ("finance-reconciliation-002-opening-bridge", include_str!("../migrations/002-opening-bridge.sql")),
            ("finance-reconciliation-003-mapping-on-first-import", include_str!("../migrations/003-mapping-on-first-import.sql")),
            ("finance-reconciliation-004-multi-currency-before", include_str!("../migrations/004-multi-currency-before.sql")),
            ("finance-reconciliation-004-multi-currency", include_str!("../migrations/004-multi-currency.sql")),
            ("finance-reconciliation-004-multi-currency-after", include_str!("../migrations/004-multi-currency-after.sql")),
            ("finance-reconciliation-005-statement-line-additions", include_str!("../migrations/005-statement-line-additions.sql")),
        ],
        services: &[Service { id: SERVICE, factory: |services| {
            let reconciliation = Arc::new(Reconciliation {
                ledger: services.get(bilibi_finance_ledger::SERVICE)?,
                attachments: services.get(bilibi_finance_attachments::SERVICE)?,
                currencies: services.get(bilibi_currency::SERVICE)?,
            });
            opening_operations::bind(reconciliation.clone())?;
            operations::bind(reconciliation.clone())?;
            Ok(reconciliation)
        } }, Service { id: web::PAGES, factory: |services| Ok(Arc::new(PageService::<Scope, Error>(Arc::new(web::Pages {
            reconciliation: services.get(SERVICE)?,
            ledger: services.get(bilibi_finance_ledger::SERVICE)?,
            attachments: services.get(bilibi_finance_attachments::SERVICE)?,
            display: services.get("base/datetime.display")?,
            locales: services.get("base/locale.locales")?,
            contracts: services.get(bilibi_agent_api::page::SERVICE)?,
            parties: services.get("base/tenancy.parties")?,
            directory: services.get(bilibi_finance_ledger::PEOPLE)?,
        })))) }],
    }
}

mod api;
mod errors;
mod records;

pub use errors::*;
pub use records::*;

/// The actor's current grant and company reach decide every call.
async fn authorize(
    client: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    capability: &str,
) -> Result<()> {
    bilibi_company::authorize_work_target(client, scope, company_id, capability)
        .await
        .map(|_| ())
        .map_err(refusal)
}

fn refusal(error: Error) -> ReconciliationError {
    match error {
        Error::Forbidden | Error::Unauthorized => ReconciliationError::Unauthorized,
        Error::NotFound => ReconciliationError::CompanyNotFound,
        other => ReconciliationError::Failed(other),
    }
}

async fn authorize_match_details(
    client: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
) -> Result<()> {
    authorize(client, scope, company_id, VIEW).await?;
    authorize(client, scope, company_id, bilibi_finance_ledger::VIEW).await
}

/// The scope's actor and any impersonator, as every record names them.
pub(crate) fn people(scope: &Scope) -> (i64, Option<i64>) {
    (
        scope.user(),
        scope.impersonator().map(|operator| operator.user()),
    )
}

fn as_text<T: std::fmt::Display, S: serde::Serializer>(
    value: &T,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}
