//! Fiscal documents (the tax document an authority clears, such as an
//! e-invoice) and the posted records they are made for. The ledger keeps
//! neither; it carries what two siblings need of each other so neither
//! depends on the other:
//!
//! - a module that posts sales documents (`finance/receivables`) contributes
//!   a [`FiscalSources`] reader: what one posted record says (its party, its
//!   lines, the entry it posted) and posted settlement adjustments, for the
//!   module that issues fiscal documents;
//! - a module that issues fiscal documents (`finance/einvoice`) contributes a
//!   [`FiscalDocuments`] reader: where each record's fiscal document stands,
//!   the address that starts one, and previewing or idempotently staging
//!   settlement adjustment notes inside the caller's audited transaction.
//!
//! Each reader works on the connection it is handed and authorizes the person
//! itself with its own capability: a person who may not view the other side
//! gets nothing, never a refusal, and staging skips ineligible or
//! unauthorized adjustments without failing the caller.
use crate::MODULE;
use bilibi_agent_api::OperationClient;
use bilibi_module_registry::{Catalog, Consumer, Entry, RegistryError};
use bilibi_tenancy::Scope;
use bilibi_ui::{params, BadgeKind, Html};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, future::Future, pin::Pin, sync::OnceLock};

/// The catalog key readers of posted records are contributed to.
pub const FISCAL_SOURCES: &str = "finance/ledger.fiscal_sources";
/// Most allocations one [`FiscalSources::adjustments`] call returns.
/// Ask again with `after_id` set to the greatest allocation id already seen.
pub const FISCAL_ADJUSTMENT_PAGE: i64 = 500;
/// The catalog key readers of fiscal documents are contributed to.
pub const FISCAL_DOCUMENTS: &str = "finance/ledger.fiscal_documents";

pub type FiscalFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, bilibi_database::Error>> + Send + 'a>>;

/// What a posted record is to its fiscal document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FiscalSourceKind {
    Invoice,
    /// Corrects an earlier invoice ([`FiscalSource::corrects`]).
    CreditNote,
}

/// One posted record, as the module that issues its fiscal document reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiscalSource {
    /// The record in its owner's terms (`document:17`), as the ledger entry's
    /// owner names it.
    pub record: String,
    pub kind: FiscalSourceKind,
    /// The number the record was issued under.
    pub number: String,
    /// The record's own page, a path on this site.
    pub href: String,
    /// `YYYY-MM-DD`.
    pub issue_date: String,
    pub currency_code: String,
    pub total: Decimal,
    /// The company's book currency, and what one unit of `currency_code` was
    /// worth in it when the record posted.
    pub functional_currency_code: String,
    pub exchange_rate: Option<Decimal>,
    /// The entry the record posted.
    pub ledger_entry_id: i64,
    /// For a credit note, the record of the invoice it corrects.
    pub corrects: Option<String>,
    pub party: FiscalParty,
    pub lines: Vec<FiscalLine>,
}

/// The other party as the record froze it when it was issued.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FiscalParty {
    pub name: Option<String>,
    pub tax_id: Option<String>,
    pub registration_number: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address_lines: Vec<String>,
    pub city: Option<String>,
    pub postcode: Option<String>,
    /// The state or province code as the owner stores it.
    pub state: Option<String>,
    /// The country code as the owner stores it.
    pub country: Option<String>,
    /// Linked Core party kind (`"company"` or `"person"`), when known.
    pub party_kind: Option<String>,
    /// Linked Core party record ID, when known.
    pub party_id: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiscalLine {
    pub description: String,
    pub quantity: Decimal,
    pub unit_price: Decimal,
    /// Whether the quoted unit price includes tax. The posted amount is always net.
    pub price_includes_tax: bool,
    /// A percentage; `None` for a line with no tax.
    pub tax_rate: Option<Decimal>,
    /// The line's amount and tax as posted. A line that completes a part of
    /// another document may differ by a cent from quantity times price.
    pub amount: Decimal,
    pub tax_amount: Decimal,
}

/// A posted record offered as a choice: enough to name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiscalChoice {
    pub record: String,
    pub number: String,
    pub party_name: String,
    /// `YYYY-MM-DD`.
    pub issue_date: String,
}

/// The identity and link of a posted source record.
pub struct FiscalReference {
    pub record: String,
    pub label: String,
    pub href: String,
}

/// Whether a settlement adjustment note reduces (credit note) or restores
/// (debit note) the value of an earlier invoice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FiscalAdjustmentKind {
    CreditNote,
    DebitNote,
}

impl FiscalAdjustmentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CreditNote => "credit_note",
            Self::DebitNote => "debit_note",
        }
    }
}

/// The tax of one rate and tariff code as a record posted it, in its currency
/// and, as `functional_tax_amount`, in the book's. On a settlement adjustment
/// it is what the original invoice gives up (or, on a debit note, takes back),
/// and what the adjustment's `amount` holds beyond these is untaxed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiscalTax {
    pub tax_rate: Decimal,
    pub tariff_code: String,
    pub taxable_amount: Decimal,
    pub tax_amount: Decimal,
    pub functional_tax_amount: Decimal,
}

/// The tax a posted record put in the ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FiscalCharged {
    /// Its tax lines, at least one.
    Lines(Vec<FiscalTax>),
    /// It records none, as a payment or a document without tax codes does.
    Unrecorded,
    /// The person may not view the record.
    Hidden,
}

impl From<Vec<FiscalTax>> for FiscalCharged {
    fn from(lines: Vec<FiscalTax>) -> Self {
        if lines.is_empty() {
            Self::Unrecorded
        } else {
            Self::Lines(lines)
        }
    }
}

/// One posted settlement adjustment (such as an early-payment cash discount or
/// its reversal) that may need a fiscal credit or debit note referencing the
/// original invoice's validated fiscal document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiscalAdjustment {
    /// The posting module (`finance/receivables`).
    pub module: String,
    /// Unique source record key (`cash_discount:42` or
    /// `cash_discount_reversal:42`).
    pub record: String,
    pub kind: FiscalAdjustmentKind,
    /// The original invoice's record in the posting module (`document:17`).
    pub original_record: String,
    /// The ledger entry that recognised this adjustment (the receipt entry or
    /// its reversal entry).
    pub ledger_entry_id: i64,
    /// Reference of the settlement (e.g., `RCP-00001`).
    pub settlement_reference: String,
    /// Reference of the original invoice (e.g., `INV-00001`).
    pub invoice_reference: String,
    /// `YYYY-MM-DD` of the settlement or reversal.
    pub adjustment_date: String,
    pub currency_code: String,
    pub amount: Decimal,
    pub taxes: Vec<FiscalTax>,
    pub exchange_rate: Decimal,
    pub functional_amount: Decimal,
    pub functional_currency_code: String,
    /// For a debit note reversing an earlier adjustment, the source record of
    /// the credit note it reverses (`cash_discount:42`).
    pub reverses_record: Option<String>,
    pub description: String,
}

/// Read-only preview of what staging one fiscal adjustment note would do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiscalAdjustmentPreview {
    pub record: String,
    pub kind: FiscalAdjustmentKind,
    pub settlement_reference: String,
    pub invoice_reference: String,
    pub currency_code: String,
    pub amount: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exchange_rate: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_document_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_code_number: Option<String>,
    pub document_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub already_staged: Option<FiscalStanding>,
    pub will_stage: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
}

/// Outcome of staging one fiscal adjustment note.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedFiscalNote {
    pub record: String,
    pub kind: FiscalAdjustmentKind,
    pub document_id: i64,
    pub code_number: String,
    pub status: String,
    pub href: String,
    /// True when newly staged now; false when an existing non-replaceable note
    /// already stood for the same source record.
    pub created: bool,
}

/// Why a fiscal adjustment was skipped instead of staging a note.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedFiscalNote {
    pub record: String,
    pub kind: FiscalAdjustmentKind,
    pub reason: String,
}

/// Outcome of staging a batch of fiscal adjustment notes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiscalStagingResult {
    pub staged: Vec<StagedFiscalNote>,
    pub skipped: Vec<SkippedFiscalNote>,
}

/// Reads a module's posted records for the module that issues their fiscal
/// documents. The reader authorizes the person with its own view capability.
pub trait FiscalSources: Send + Sync {
    /// One posted record, or `None` when the company has none by that name,
    /// it is not posted, or the person may not view it.
    fn read<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        record: &'a str,
    ) -> FiscalFuture<'a, Option<FiscalSource>>;

    /// The tax a posted record put in the ledger.
    fn charged<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        record: &'a str,
    ) -> FiscalFuture<'a, FiscalCharged>;

    /// References for the requested posted records the reader may view.
    fn references<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        records: &'a [String],
    ) -> FiscalFuture<'a, Vec<FiscalReference>>;

    /// The company's newest posted records, at most `limit`, newest first;
    /// none when the person may not view them.
    fn recent<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        limit: i64,
    ) -> FiscalFuture<'a, Vec<FiscalChoice>>;

    /// Posted settlement adjustments eligible for fiscal credit/debit notes,
    /// optionally narrowed to one adjustment record (`cash_discount:42`).
    /// `after_id` keeps only adjustments whose source allocation id is greater
    /// than it. Credit notes precede debit notes, oldest first, at most
    /// `limit` allocations (a value above [`FISCAL_ADJUSTMENT_PAGE`] is read
    /// as that page size). A reversal may add a second note for the same
    /// allocation.
    fn adjustments<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        record: Option<&'a str>,
        after_id: Option<i64>,
        limit: i64,
    ) -> FiscalFuture<'a, Vec<FiscalAdjustment>> {
        let _ = (client, scope, company_id, record, after_id, limit);
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// The contribution payload: `Contribution::new(FISCAL_SOURCES, "<module id>/fiscal_sources", provenance, &FiscalSourcesDefinition { sources: &Posted })`.
pub struct FiscalSourcesDefinition {
    pub sources: &'static dyn FiscalSources,
}

/// How a fiscal document stands, for the colour of its badge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FiscalTone {
    /// The authority accepted it.
    Good,
    /// On its way: recorded or sent, not answered yet.
    Waiting,
    /// The authority or the buyer turned it back; a person must act.
    Problem,
    /// It is cancelled, or the buyer asked for it to be.
    Ended,
}

/// Where the fiscal document of one record stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiscalStanding {
    /// The record it is the fiscal document of (`document:17`).
    pub record: String,
    /// The issuing module's own status word (`valid`, `submitted`).
    pub status: String,
    /// The status as a person reads it ("Valid").
    pub label: String,
    pub tone: FiscalTone,
    /// The fiscal document's number.
    pub number: String,
    /// The fiscal document's page.
    pub href: String,
    /// Whether a new fiscal document may be started for the record: this one
    /// does not stand.
    pub replaceable: bool,
}

#[derive(askama::Template)]
#[template(
    source = r#"<a href="{{ href }}" title="E-invoice {{ number }}" class="hover:underline">{{ badge|safe }}</a>"#,
    ext = "html"
)]
struct StandingLink<'a> {
    href: &'a str,
    number: &'a str,
    badge: Html,
}

impl FiscalStanding {
    /// The status as a badge that opens the fiscal document, the same on the
    /// record's list and page.
    pub fn badge(&self) -> Html {
        let kind = match self.tone {
            FiscalTone::Good => BadgeKind::Success,
            FiscalTone::Waiting => BadgeKind::Plain,
            FiscalTone::Problem => BadgeKind::Danger,
            FiscalTone::Ended => BadgeKind::Warning,
        };
        let badge = bilibi_ui::status_badge(kind, &self.label);
        // Only escaped text is written, so rendering cannot fail.
        Html::render(&StandingLink {
            href: &self.href,
            number: &self.number,
            badge: badge.clone(),
        })
        .unwrap_or(badge)
    }
}

/// The fiscal documents of the records asked about, and the page that starts
/// one when this person may.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FiscalStandings {
    /// Whether a mounted reader let this person read fiscal documents at all;
    /// when not, a page leaves the subject out instead of showing blanks.
    pub readable: bool,
    pub documents: Vec<FiscalStanding>,
    /// The path of the page that starts a fiscal document
    /// ([`FiscalStart::href`]); `None` when the person may not start one.
    pub start: Option<String>,
}

/// Reads the fiscal documents of a module's records, for that module's list
/// and page. The reader authorizes the person with its own view capability.
pub trait FiscalDocuments: Send + Sync {
    /// A valid fiscal document's authority validation URL.
    fn validation_url<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        settings: &'a bilibi_settings::Settings,
        scope: &'a Scope,
        company_id: i64,
        module: &'a str,
        record: &'a str,
    ) -> FiscalFuture<'a, Option<String>>;
    fn standing<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        module: &'a str,
        records: &'a [String],
    ) -> FiscalFuture<'a, FiscalStandings>;

    /// Read-only preview of what staging fiscal notes for `adjustments` would
    /// do, writing nothing.
    fn preview_adjustments<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        adjustments: &'a [FiscalAdjustment],
    ) -> FiscalFuture<'a, Vec<FiscalAdjustmentPreview>> {
        let _ = (client, scope, company_id, adjustments);
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Stages fiscal credit/debit notes for `adjustments` inside the caller's
    /// audited transaction (which already holds the company's write lock).
    /// Idempotent: an adjustment that already has a non-replaceable note
    /// returns it with `created: false` and writes nothing.
    fn stage_adjustments<'a, 'c>(
        &'a self,
        tx: &'a mut bilibi_database::MutationTransaction<'c>,
        scope: &'a Scope,
        company_id: i64,
        adjustments: &'a [FiscalAdjustment],
    ) -> FiscalFuture<'a, FiscalStagingResult> {
        let _ = (tx, scope, company_id, adjustments);
        Box::pin(async { Ok(FiscalStagingResult::default()) })
    }
}

/// The contribution payload: `Contribution::new(FISCAL_DOCUMENTS, "<module id>/fiscal_documents", provenance, &FiscalDocumentsDefinition { documents: &Issued })`.
pub struct FiscalDocumentsDefinition {
    pub documents: &'static dyn FiscalDocuments,
}

pub const SST_REGISTRATION: &str = "finance/ledger.sst_registration";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct SstNumbers {
    pub sales: Option<String>,
    pub service: Option<String>,
}

pub trait SstRegistration: Send + Sync {
    fn numbers_on<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company: i64,
        date: jiff::civil::Date,
    ) -> FiscalFuture<'a, SstNumbers>;
}

pub struct SstRegistrationDefinition {
    pub registration: &'static dyn SstRegistration,
}

pub async fn sst_numbers_on(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    date: jiff::civil::Date,
) -> Result<SstNumbers, bilibi_database::Error> {
    match SST.get().copied().flatten() {
        Some(reader) => reader.numbers_on(client, scope, company, date).await,
        None => Ok(SstNumbers::default()),
    }
}

const SOURCE: &str = "source";
const RECORD: &str = "record";

/// The address that starts a fiscal document for a record: built by the
/// record's page, read by the page that starts it. An address is a request,
/// never proof: the starting page reads the record again through
/// [`FiscalSources`] under the person's own scope.
pub struct FiscalStart;

impl FiscalStart {
    /// `path` with the record to start from (`module` and its `record`).
    pub fn href(path: &str, module: &str, record: &str) -> String {
        params::address(
            path,
            &HashMap::from([
                (SOURCE.to_owned(), module.to_owned()),
                (RECORD.to_owned(), record.to_owned()),
            ]),
        )
    }

    /// The module and record an address asks to start from, if it names one.
    pub fn read(query: &HashMap<String, String>) -> Option<(String, String)> {
        let text = |key: &str| {
            query
                .get(key)
                .map(|value| value.trim())
                .filter(|value| !value.is_empty() && value.len() <= 100)
                .map(str::to_owned)
        };
        Some((text(SOURCE)?, text(RECORD)?))
    }
}

fn owned(entry: &Entry, what: &str) -> bilibi_module_registry::Result<()> {
    if entry.id.starts_with(entry.provenance.module) {
        return Ok(());
    }
    Err(RegistryError::Contribution(format!(
        "invalid {what} reader {} at {}:{}",
        entry.id, entry.provenance.source, entry.provenance.line
    )))
}

fn validate_sources(entries: &[Entry]) -> bilibi_module_registry::Result<()> {
    for entry in entries {
        entry.get::<FiscalSourcesDefinition>()?;
        owned(entry, "fiscal sources")?;
    }
    Ok(())
}
fn validate_documents(entries: &[Entry]) -> bilibi_module_registry::Result<()> {
    for entry in entries {
        entry.get::<FiscalDocumentsDefinition>()?;
        owned(entry, "fiscal documents")?;
    }
    Ok(())
}
inventory::submit! { Consumer::new::<FiscalSourcesDefinition>(FISCAL_SOURCES, MODULE, validate_sources) }
inventory::submit! { Consumer::new::<FiscalDocumentsDefinition>(FISCAL_DOCUMENTS, MODULE, validate_documents) }

fn validate_sst(entries: &[Entry]) -> bilibi_module_registry::Result<()> {
    if entries.len() > 1 {
        return Err(RegistryError::Contribution(
            "multiple SST registration readers".into(),
        ));
    }
    for entry in entries {
        entry.get::<SstRegistrationDefinition>()?;
        owned(entry, "SST registration")?;
    }
    Ok(())
}
inventory::submit! { Consumer::new::<SstRegistrationDefinition>(SST_REGISTRATION, MODULE, validate_sst) }

static SST: OnceLock<Option<&'static dyn SstRegistration>> = OnceLock::new();

/// Each sources reader under the module that contributed it.
static SOURCES: OnceLock<Vec<(&'static str, &'static dyn FiscalSources)>> = OnceLock::new();
static DOCUMENTS: OnceLock<Vec<&'static dyn FiscalDocuments>> = OnceLock::new();

pub(crate) fn bind() -> bilibi_module_registry::Result<()> {
    let catalog = Catalog::discover(&bilibi_module_registry::discover()?)?;
    let mut sources = Vec::new();
    for entry in catalog.entries::<FiscalSourcesDefinition>(FISCAL_SOURCES)? {
        sources.push((
            entry.provenance.module,
            entry.get::<FiscalSourcesDefinition>()?.sources,
        ));
    }
    let mut documents = Vec::new();
    for entry in catalog.entries::<FiscalDocumentsDefinition>(FISCAL_DOCUMENTS)? {
        documents.push(entry.get::<FiscalDocumentsDefinition>()?.documents);
    }
    let mut registration = None;
    for entry in catalog.entries::<SstRegistrationDefinition>(SST_REGISTRATION)? {
        registration = Some(entry.get::<SstRegistrationDefinition>()?.registration);
    }
    let duplicate = || RegistryError::Service("duplicate ledger fiscal binding".into());
    SST.set(registration).map_err(|_| duplicate())?;
    SOURCES.set(sources).map_err(|_| duplicate())?;
    DOCUMENTS.set(documents).map_err(|_| duplicate())
}

/// One posted record of `module`, as its own reader describes it.
pub(crate) async fn source(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    module: &str,
    record: &str,
) -> Result<Option<FiscalSource>, bilibi_database::Error> {
    for (owner, reader) in SOURCES.get().into_iter().flatten() {
        if *owner == module {
            return reader.read(client, scope, company_id, record).await;
        }
    }
    Ok(None)
}

pub(crate) async fn charged(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    module: &str,
    record: &str,
) -> Result<FiscalCharged, bilibi_database::Error> {
    for (owner, reader) in SOURCES.get().into_iter().flatten() {
        if *owner == module {
            return reader.charged(client, scope, company_id, record).await;
        }
    }
    Ok(FiscalCharged::Unrecorded)
}

pub(crate) async fn references(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    module: &str,
    records: &[String],
) -> Result<Vec<FiscalReference>, bilibi_database::Error> {
    for (owner, reader) in SOURCES.get().into_iter().flatten() {
        if *owner == module {
            return reader.references(client, scope, company_id, records).await;
        }
    }
    Ok(Vec::new())
}

/// Every mounted reader's newest posted records, each under its module.
pub(crate) async fn recent(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    limit: i64,
) -> Result<Vec<(&'static str, FiscalChoice)>, bilibi_database::Error> {
    let mut choices = Vec::new();
    for (owner, reader) in SOURCES.get().into_iter().flatten() {
        for choice in reader.recent(client, scope, company_id, limit).await? {
            choices.push((*owner, choice));
        }
    }
    Ok(choices)
}

/// Where the fiscal documents of `module`'s records stand; nothing when no
/// module issues them.
pub(crate) async fn standing(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    module: &str,
    records: &[String],
) -> Result<FiscalStandings, bilibi_database::Error> {
    let mut all = FiscalStandings::default();
    for reader in DOCUMENTS.get().into_iter().flatten() {
        let found = reader
            .standing(client, scope, company_id, module, records)
            .await?;
        all.readable |= found.readable;
        all.documents.extend(found.documents);
        all.start = all.start.or(found.start);
    }
    Ok(all)
}

/// Validation URL for a posted record, when its issuer permits the reader to see it.
pub(crate) async fn validation_url(
    client: &dyn OperationClient,
    settings: &bilibi_settings::Settings,
    scope: &Scope,
    company_id: i64,
    module: &str,
    record: &str,
) -> Result<Option<String>, bilibi_database::Error> {
    for reader in DOCUMENTS.get().into_iter().flatten() {
        if let Some(url) = reader
            .validation_url(client, settings, scope, company_id, module, record)
            .await?
        {
            return Ok(Some(url));
        }
    }
    Ok(None)
}

impl crate::Ledger {
    /// Posted settlement adjustments across mounted `FISCAL_SOURCES` readers,
    /// optionally narrowed to one adjustment `record` and to allocation ids
    /// greater than `after_id`.
    pub async fn fiscal_adjustments_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        record: Option<&str>,
        after_id: Option<i64>,
        limit: i64,
    ) -> crate::Result<Vec<FiscalAdjustment>> {
        let mut all = Vec::new();
        for (_, reader) in SOURCES.get().into_iter().flatten() {
            all.extend(
                reader
                    .adjustments(client, scope, company_id, record, after_id, limit)
                    .await?,
            );
        }
        Ok(all)
    }

    /// Read-only preview of staging fiscal adjustment notes across mounted
    /// `FISCAL_DOCUMENTS` issuers; empty when none is mounted.
    pub async fn fiscal_preview_adjustments_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        adjustments: &[FiscalAdjustment],
    ) -> crate::Result<Vec<FiscalAdjustmentPreview>> {
        if adjustments.is_empty() {
            return Ok(Vec::new());
        }
        let mut all = Vec::new();
        for issuer in DOCUMENTS.get().into_iter().flatten() {
            all.extend(
                issuer
                    .preview_adjustments(client, scope, company_id, adjustments)
                    .await?,
            );
        }
        Ok(all)
    }

    /// Stages fiscal adjustment notes inside the caller's audited transaction
    /// through mounted `FISCAL_DOCUMENTS` issuers; empty when none is mounted.
    pub async fn fiscal_stage_adjustments_on(
        &self,
        tx: &mut bilibi_database::MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        adjustments: &[FiscalAdjustment],
    ) -> crate::Result<FiscalStagingResult> {
        if adjustments.is_empty() {
            return Ok(FiscalStagingResult::default());
        }
        let mut combined = FiscalStagingResult::default();
        for issuer in DOCUMENTS.get().into_iter().flatten() {
            let outcome = issuer
                .stage_adjustments(tx, scope, company_id, adjustments)
                .await?;
            combined.staged.extend(outcome.staged);
            combined.skipped.extend(outcome.skipped);
        }
        Ok(combined)
    }
}
