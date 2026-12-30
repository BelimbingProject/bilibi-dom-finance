//! The general ledger, module `finance/ledger` (Bilimbi
//! `Bilimbi.Finance.Ledger`): a company's book, chart of accounts, journal
//! entries, fiscal years and their closing, controlled bookkeeping and late
//! recordings, reversals, the separation of duties with its approval
//! exceptions, and manual journals. Other Finance modules post, reverse and
//! ask for approvals through this facade; none reads its tables.
//!
//! Every function takes the sealed [`Scope`] it was handed and an explicit
//! company id. Reads authorize `finance.ledger.view` and writes their own
//! capability for the scope's actor and the target company at the moment
//! they run, through Core Company's `authorize_work_target`: a missing grant, or a
//! sibling company without tenant-wide reach, is
//! [`LedgerError::Unauthorized`], and a company the scope cannot see is
//! [`LedgerError::CompanyNotFound`]. A write then holds the company's row
//! lock for its mutation transaction, so an archived company is
//! [`LedgerError::CompanyArchived`] and the company's ledger writes run one
//! at a time.
//!
//! A book is opened once per company with its currency code and that
//! currency's number of decimal places; both are fixed for good, because
//! every posted amount is denominated in them ([`Money`]). A new company's
//! book opens controlled (see `bookkeeping.rs`). Accounts are never deleted
//! and keep their code and type; the one equity account designated for
//! retained earnings receives the year-end close.
//!
//! A company divides its time into fiscal years of monthly periods. Periods
//! close in date order and reopen in reverse; a reopen needs a reason and the
//! reopen capability, and a locked period never reopens.
//! [`Ledger::close_fiscal_year`] posts the entry that moves the year's income
//! and expense balances into retained earnings and closes the year with its
//! periods. Every close, reopen and lock is an append-only closing event, and
//! a status is the latest event's. A controlled company posts only into a
//! period it has opened and left open; an entry is never refused for being
//! old, but one recorded 45 or more days after its date is listed for an
//! independent review, unless an import posted it or its owner module
//! registered an origin (`copied.rs`). A reopen, and turning controlled bookkeeping off,
//! override a control and are recorded as approval exceptions.
//!
//! A posted entry is never edited or deleted: [`Ledger::reverse_entry`] posts
//! its mirror image, once. An entry another module owns is corrected only
//! through that module, which calls [`Ledger::reverse_owned_entry`] inside the
//! transaction that records its own reversal. The owner is a seam between
//! modules, not an authorization boundary: the ledger cannot tell which module
//! is calling, so a caller holding `finance.ledger.entries.post` that passes an
//! entry's owner from anywhere else reverses it without the owner's record, and
//! the owner's control-account tie-out then shows the difference.
//!
//! Only an opener who manages separation of duties can allow self-approval.
//! No duty-separation row means a second person must approve, which is what an
//! existing book keeps until someone changes it. A company
//! that has recorded separation of duties keeps that setting: the person who
//! approves a record, or whoever impersonated them, is not the person who
//! prepared it, nor anyone they impersonated. [`Ledger::check_approval`] is how
//! Finance approvals outside manual journals ask, inside the approving transaction, and it
//! records what an independent reviewer reads: a same-person approval while
//! separation is off, and an override of a control. A manual journal is
//! submitted to Workflow and posts only once its shared approval round completes
//! ([`Ledger::submit_journal`], [`Ledger::approve_journal`]); its submitter may
//! withdraw or correct it while it waits ([`Ledger::withdraw_journal`],
//! [`Ledger::replace_journal`]).
//!
//! Figures are summed by PostgreSQL ([`Ledger::trial_balance`],
//! [`Ledger::account_totals`], [`Ledger::account_totals_by_owner`]) and name
//! the last entry number they count, which reproduces them exactly: entries
//! are numbered in posting order and never change. [`Ledger::evidence_page`]
//! exports each table for the auditor's pack.
//!
//! Results are plain records; the schema, SQL and validation stay private.
mod accounts;
mod agent_operation_schemas;
mod agent_operations;
pub use dimensions::with_dimensions as dimension_input_schema;
mod bank_links;
mod bookkeeping;
mod books;
mod chart_defaults;
pub mod columns;
pub mod company_input;
mod configuration;
mod contra;
mod contributions;
mod control_operations;
mod conversion;
mod copied;
mod currency;
pub mod dates;
mod dimension_controls;
mod dimensions;
mod duties;
mod entries;
mod errors;
mod evidence;
mod exchange_rate_operations;
mod exchange_rates;
mod facade;
mod fiscal;
mod groups;
mod heap_future;
pub mod history;
#[path = "inventory/mod.rs"]
mod inventory_accounting;
mod journal_approvals;
mod journal_list;
mod journals;
mod late_recordings;
mod line_currency;
mod migrations;
mod money;
mod opening;
mod opening_csv;
mod opening_stage_operations;
mod opening_stages;
mod periods;
mod rates;
mod transaction_currency;
use periods::{closing_lines, duties_reopen, Reopen};
mod postings;
mod records;
mod saved_templates;
pub mod subledger;
mod support;
pub use support::may_pass;
pub(crate) use support::{
    account_change, authorize, controlled_view, entry_changes, fiscal_year, invalid, people,
    refusal, same_person, separation_view,
};
mod templates;
mod totals;
mod web;
mod year_notice;

pub use errors::{FieldError, LedgerError, Result};
use facade::{
    join, lock, prepare_reverse, preview_lock, reverse, submitted_journal, withdrawable_journal,
};
pub use records::as_decimal_text;
pub(crate) use records::{as_optional_text, as_text};
pub use records::{
    Account, AccountChange, AccountGroupChange, AccountTotal, AccountTotals, AccountType, Approval,
    ApprovalException, ApprovalExceptionQuery, ApprovalExceptionReview, Book, BookFigures,
    BookkeepingChange, ChartBalance, ChartBalances, ChartTemplate, ChartTemplateApplied,
    ChartTemplatePreview, ChartTemplateRow, ChartTemplateSection, ClosingAction, ClosingEvent,
    ControlledBookkeeping, DutySeparation, DutySeparationChange, Entry, EntryLine, EntryOwner,
    EntryQuery, FiscalYear, Journal, JournalDecision, JournalQuery, JournalStatus, LateRecording,
    LateRecordingQuery, LateRecordingReview, LateRecordingThresholds, LateStatus, NewAccount,
    NewAccountGroup, NewBook, NewEntry, NewFiscalYear, NewLine, OwnerTotal, OwnerTotals, Period,
    PeriodStatus, PostOptions, PostingEvent, PostingSubscription, Preparer, Reversal, Totals,
    TotalsQuery, TrialBalance, TrialBalanceRow, YearClose, YearStatus,
};
use templates::chart_template_preview;
use totals::{chart_balances_of, trial_balance_of};

pub use bank_links::{money_first, BankLinks, BankLinksDefinition, BankLinksFuture, BANK_LINKS};
pub use chart_defaults::{
    AppliedChart, ChartDefaults, ChartDefaultsDefinition, ChartDefaultsFuture, DefaultsReport,
    PlannedChart, CHART_DEFAULTS,
};
pub use contra::{
    Contra, ContraContext, ContraFuture, ContraOpenItem, ContraParty, ContraPayablesDefinition,
    ContraPayablesSide, ContraQuery, ContraReceivablesDefinition, ContraReceivablesSide,
    ContraReversal, ContraSideDocument, ContraSideParty, NewContra, RecordContraReversal,
    RecordContraSide, ReverseContra, CONTRA_PAYABLES, CONTRA_RECEIVABLES,
};
pub use contributions::{
    APPROVE_JOURNALS, CAPABILITIES, LOCK_PERIODS, MANAGE_ACCOUNTS, MANAGE_CONTROLLED_BOOKKEEPING,
    MANAGE_DIMENSIONS, MANAGE_DUTY_SEPARATION, MANAGE_EXCHANGE_RATES, MANAGE_PERIODS,
    MANAGE_TEMPLATES, POST_ENTRIES, REOPEN_PERIODS, REVIEW_EXCEPTIONS, REVIEW_LATE_RECORDINGS,
    SUBMIT_JOURNALS, VIEW,
};
pub use conversion::OpeningContext;
pub use copied::{
    chart_load_notes, ChartLoadNote, CopiedOrigin, CopiedOriginDefinition, COPIED_ORIGINS,
};
pub use dimension_controls::{DimensionControls, Named as DimensionChoice, NO_VALUE_CHOICE};
pub use dimensions::{
    evaluate_account_rules, parse_dimension_tags, validate_line_dimensions_pure,
    AccountDimensionRequirement, Dimension, DimensionAccountTotal, DimensionChange,
    DimensionColumn, DimensionRef, DimensionRequirement, DimensionRule, DimensionRuleChange,
    DimensionRuleTarget, DimensionSlice, DimensionSummary, DimensionTotals, DimensionTrialBalance,
    DimensionTrialRow, DimensionValue, DimensionValueChange, DimensionView,
    LineDimensionAssignment, LineDimensionTag, NewDimension, NewDimensionRule, NewDimensionValue,
    SliceSummary, TrialFigures, ValueRef, ViewSummary, DEFAULT_RULE_PRIORITY, MAX_SLICE_VALUES,
    NO_VALUE,
};
pub use evidence::EvidencePage;
pub use exchange_rates::{
    parse_bnm_payload, parse_ecb_payload, BnmFeed, EcbFeed, EffectiveExchangeRate, ExchangeRate,
    ExchangeRateQuery, ExchangeRateType, ExchangeRateTypeChange, FeedError, FeedFuture,
    NewExchangeRate, NewExchangeRateType, RateFeed, RateFeedEntry, RateQuote,
    SupersedeExchangeRate, EXCHANGE_RATE_PLACES, FEED_PRINCIPAL as EXCHANGE_RATE_FEED_PRINCIPAL,
    FEED_SCHEDULE_KEY as EXCHANGE_RATE_FEED_SCHEDULE_KEY, RATE_FEEDS,
};
pub use fiscal::{
    sst_numbers_on, FiscalAdjustment, FiscalAdjustmentKind, FiscalAdjustmentPreview, FiscalCharged,
    FiscalChoice, FiscalDocuments, FiscalDocumentsDefinition, FiscalFuture, FiscalLine,
    FiscalParty, FiscalReference, FiscalSource, FiscalSourceKind, FiscalSources,
    FiscalSourcesDefinition, FiscalStagingResult, FiscalStanding, FiscalStandings, FiscalStart,
    FiscalTax, FiscalTone, SkippedFiscalNote, SstNumbers, SstRegistration,
    SstRegistrationDefinition, StagedFiscalNote, FISCAL_ADJUSTMENT_PAGE, FISCAL_DOCUMENTS,
    FISCAL_SOURCES, SST_REGISTRATION,
};
pub use heap_future::on_heap;
pub use money::{MinorUnits, Money, MoneyError};
pub use opening::{OpeningBalances, OpeningImport, OpeningProgress};
pub use opening_stages::{OpeningStage, OpeningStageBatch, OpeningStageState};
pub use periods::PostingPeriodStatus;
pub use rates::{check_rate, parse_rate, RateError, SPOT_RATE_TYPE};
pub use saved_templates::NewChartTemplate;
pub use totals::{ForeignAccountPosition, ForeignAccountPositions};
pub use transaction_currency::TransactionCurrency;
pub use year_notice::{
    open_next_year, read_next_year_notice, read_next_year_notice_in, NextYearNotice,
    NEXT_YEAR_LEAD_DAYS, OPEN_NEXT_YEAR_EVENT, YEAR_READINESS_CONTRACT,
};

use bilibi_company::WriteError;
use bilibi_database::{Change, Error, MutationBoundary, MutationTransaction};
use bilibi_module_registry::{Layer, Module, Service};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Arc;

/// The descriptor id, which later versions record as the owner of entries.
pub const MODULE: &str = "finance/ledger";
/// The registry service id of the [`Ledger`] facade.
pub const SERVICE: &str = "finance/ledger.ledger";

inventory::submit! {
    Module {
        id: MODULE, layer: Layer::Domains,
        dependencies: &["base/agent_api", "base/authz", "base/database", "base/datetime", "base/events", "base/integration", "base/locale", "base/menu", "base/party_ids", "base/principal_directory", "base/queue", "base/records", "base/schedule", "base/settings", "base/tenancy", "base/ui", "base/workflow", "core/company", "core/person", "core/party", "core/currency"],
        migrations: migrations::MIGRATIONS,
        services: &[Service { id: SERVICE, factory: |services| {
            journal_approvals::bind(services.get(bilibi_workflow::SERVICE)?, services.get("base/tenancy.authentication")?)?;
            bank_links::bind()?; chart_defaults::bind()?; fiscal::bind()?; contra::bind()?; copied::bind()?;
            saved_templates::bind(services.get("base/settings.store")?)?;
            currency::bind(services.get("core/currency.currencies")?, services.get("base/settings.store")?)?;
            year_notice::bind(services.get("base/tenancy.authentication")?, services.get(people::DIRECTORY)?)?;
            exchange_rates::feed_bind(services)?;
            let ledger = Arc::new(Ledger { mutations: services.get("base/database.mutations")?, postings: services.get(bilibi_database::NOTIFICATIONS)? });
            contra::operations::bind(ledger.clone())?;
            Ok(ledger)
        } }, Service { id: inventory_accounting::SWEEP_SERVICE, factory: |services| {
            Ok(Arc::new(bilibi_queue::HandlerService(Arc::new(inventory_accounting::InventoryPostingSweep {
                ledger: services.get(SERVICE)?, schedule: services.get("base/schedule.store")?,
            }))))
        } }, Service { id: exchange_rates::SCHEDULE_SERVICE, factory: exchange_rates::schedule_service
        }, Service { id: exchange_rates::SYNC_SERVICE, factory: exchange_rates::sync_service
        }, Service { id: web::PAGES, factory: |services| {
            Ok(Arc::new(bilibi_ui::page::PageService::<Scope, Error>(Arc::new(web::Pages {
                contracts: services.get(bilibi_agent_api::page::SERVICE)?, display: services.get("base/datetime.display")?,
                locales: services.get("base/locale.locales")?, parties: services.get("base/tenancy.parties")?,
                directory: services.get(people::DIRECTORY)?, records: services.get(bilibi_records::SERVICE)?,
            }))))
        } }],
    }
}

/// The facade, resolved from the registry as [`SERVICE`].
pub struct Ledger {
    mutations: Arc<MutationBoundary>,
    postings: Arc<bilibi_database::Notifications>,
}

mod party_links;
pub use bilibi_tenancy::PartyIdentity;
pub use party_links::{related_parties, PartyFacts, PartyLinks, PartyRef, PartyTarget};
mod party_picker;
mod people;
pub use people::{People, DIRECTORY as PEOPLE};
mod list_page;
mod money_seen;
mod owed;
pub use list_page::{ListPage, ListRequest};
pub use money_seen::{MoneySeen, ENTRY as MONEY_SEEN_ENTRY};
mod partner_rights;
mod record_page;
pub use inventory_accounting::{
    HeldSummary, InventoryAccountRole, InventoryBatch, InventoryBatchDetail, InventoryBatchLine,
    InventoryCounterpartRole, InventoryEventQuery, InventoryEventRecord, InventoryMapping,
    InventoryMappingChange, InventoryPostPreview, InventoryPostResult, InventorySummary,
    NewInventoryMapping, PeriodInventoryStatus, PlannedInventoryBatch, PlannedInventoryLine,
    UnmappedRolePair, INVENTORY_PRINCIPAL, WIP_COST_POSTED_EVENT, WIP_COST_SUBSCRIBER,
};
pub use owed::{DocumentTotals, Owed, OwedFigure, OwedSummary, PaymentStatus, Tally};
pub use partner_rights::PartnerRight;
pub use party_picker::{
    party_billing_lines, record_relationship as record_party_relationship,
    relation as party_relation, relationship_flash as party_relationship_flash, MultiPartyChooser,
    PartyChooser, PartyErrors, PartyPickerContext, PartySubmission, Relation as PartyRelation,
    Reviewed as PartyReview,
};
pub use record_page::{
    bottom_panels, header_panels, record_panels, resolve_panels, AccountName, DocumentLayout,
    EntryLink, MountedPanel, RecordAction, RecordActions, RecordPanel, DO as RECORD_DO,
};
