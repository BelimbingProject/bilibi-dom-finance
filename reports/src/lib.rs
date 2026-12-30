//! Management reports, module `finance/reports` (Bilimbi
//! `Bilimbi.Finance.Reports`): a company's figures read live from its general
//! ledger: profit and loss for date ranges, the balance sheet and the cash
//! position as of dates, comparative headline figures (see the module README),
//! and the entries behind any account's figure. They are management
//! reports for the company's own use, not statutory financial statements. The
//! module also retains source-period conversion schedules as evidence without
//! turning them into postings, tax returns, payroll runs or remittances.
//!
//! Every report figure comes from the [`Ledger`] facade; this module stores
//! issued snapshots and source-period evidence and reads none of the ledger's
//! tables. Every function takes the sealed [`Scope`] it was handed and an
//! explicit company id, and authorizes
//! the ledger's view capability (`finance.ledger.view`) for the scope's actor
//! and that company when it runs, through Core Company's `authorize_work_target`: a
//! missing grant, or a sibling company without tenant-wide reach, is
//! [`ReportsError::Unauthorized`], and a company the scope cannot see is
//! [`ReportsError::CompanyNotFound`]. Issuing a report asks for
//! [`ISSUE`] as well.
//!
//! A report names `through_entry_number`, the last ledger entry it counts, and
//! every column of one report is read at that same number, so passing it back
//! reproduces the postings counted. It does not freeze the chart, account
//! names or the layout: cash membership and section totals can still change.
//! [`Reports::issue_report`] stores a durable issued copy, and
//! [`Reports::get_issued_report`] reads it back without recomputing anything.
//!
//! Accounts are grouped by their type and, within a type, by the sections the
//! company configures in the [`SECTIONS`] setting (see `layout.rs`). Section
//! headings and account choices are the company's data; a report reads them as
//! they are when it runs.
mod activity;
mod agent_operations;
mod auditor_pack;
mod budget;
mod budget_operations;
mod cash_flow;
mod cash_flow_engine;
mod cash_flow_evidence;
mod comparative_operations;
mod comparatives;
mod configuration;
mod consolidated;
mod contributions;
mod controls;
mod conversion;
mod dimensional;
pub use conversion::ConversionPins;
mod conversion_operations;
mod conversion_page;
mod equity;
mod export;
mod history;
mod imported_filings;
mod issued;
mod layout;
mod pack_owner;
mod ratio_engine;
mod ratio_operations;
mod ratios;
mod setup;
mod setup_page;
mod source_period;
mod source_period_web;
mod statement;
mod statement_operations;
mod web;

pub use activity::{AccountActivity, ActivityEntry, ActivityQuery};
pub use auditor_pack::AuditorPack;
pub use bilibi_finance_ledger::{PostingEvent, PostingSubscription};
pub use budget::{
    BudgetBook, BudgetImportRow, BudgetLine, BudgetLineInput, BudgetMonth, SavedBudgetLine,
};
pub use cash_flow::{
    AccountCashFlowClassification, CashFlow, CashFlowAmbiguousEntry, CashFlowClassification,
    CashFlowDifference, CashFlowDirection, CashFlowRow,
};
pub use comparatives::{
    default_layout, pattern, patterns, resolve_layout, ActualColumn, AverageColumn, BudgetColumn,
    ColumnSpec, ComparativeKind, ComparativeLayout, ComparativeNote, ComparativeRequest,
    ComparativeStatement, Mode, ReferencePair,
};
pub use configuration::{
    CASH_FLOW_CLASSIFICATIONS, COMPARATIVE_LAYOUTS, RATIO_ROWS, SECTIONS, SHARE_COUNTS,
};
pub use consolidated::{ConsolidatedMember, ConsolidatedRequest, ConsolidationNote};
pub use contributions::{CAPABILITIES, EXPORT, ISSUE, SIGN_OFF};
pub use equity::{ChangesInEquity, EquityAccountMovement, EquityClosingTie};
pub use issued::{EvidencePage, IssuedReport};
pub use ratios::{
    starting_json, starting_rows, Formula, Line, RatioFormat, RatioLine, RatioReport, RatioRow,
    ShareCount, BLANK, MAX_ROWS as MAX_RATIO_ROWS, MAX_SHARE_COUNTS,
};
pub use setup::{SetupArea, SetupOverview, SetupState};
pub use statement::{previous_period, previous_year};

use bilibi_company::WriteError;
use bilibi_database::{Db, Error, MutationBoundary, MutationTransaction};
use bilibi_finance_ledger::{
    Account, AccountType, Ledger, LedgerError, MinorUnits, Money, TotalsQuery,
};
use bilibi_module_registry::{Layer, Module, Service};
use bilibi_party_ids::OrganisationId;
use bilibi_settings::{Settings, Target};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde::Serialize;
use serde_json::{json, Value};
use statement::Column as Totals;
use std::{collections::BTreeMap, sync::Arc};

/// The descriptor id.
pub const MODULE: &str = "finance/reports";
/// The registry service id of the [`Reports`] facade.
pub const SERVICE: &str = "finance/reports.reports";
/// The capability every report asks for: the ledger's view capability.
pub const VIEW: &str = "finance.ledger.view";

/// Bump whenever the interpretation of issued content or a report's
/// calculation changes.
const IMPLEMENTATION_VERSION: &str = "4";
/// A report reads one to four columns.
const MAX_COLUMNS: usize = 4;

inventory::submit! {
    Module {
        id: MODULE, layer: Layer::Domains,
        dependencies: &[
            "base/agent_api", "base/authz", "base/dashboard", "base/database", "base/datetime", "base/locale", "base/menu",
            "base/party_ids", "base/principal_directory", "base/settings", "base/tenancy", "base/ui",
            "core/company", "base/artifacts", "finance/ledger",
            "finance/attachments", "finance/receivables", "finance/payables",
            "finance/reconciliation", "finance/einvoice", "finance/payroll",
            "finance/sst", "finance/fixed_assets", "finance/revaluation",
            "finance/consolidation",
        ],
        migrations: &[
            ("finance-reports-001-issued", include_str!("../migrations/001-issued.sql")),
            ("finance-reports-002-source-period", include_str!("../migrations/002-source-period.sql")),
            ("finance-reports-002-conversion-signoffs", include_str!("../migrations/002-conversion-signoffs.sql")),
            ("finance-reports-003-conversion-signoff-attestation", include_str!("../migrations/003-conversion-signoff-attestation.sql")),
            ("finance-reports-004-source-period-corrections", include_str!("../migrations/004-source-period-corrections.sql")),
            ("finance-reports-005-budgets", include_str!("../migrations/005-budgets.sql")),
            ("finance-reports-006-source-period-acknowledgements", include_str!("../migrations/006-source-period-acknowledgements.sql")),
        ],
        services: &[Service { id: SERVICE, factory: |services| { let reports = Arc::new(Reports {
            mutations: services.get("base/database.mutations")?,
            settings: services.get("base/settings.store")?,
            ledger: services.get(bilibi_finance_ledger::SERVICE)?,
            consolidation: services.get(bilibi_finance_consolidation::SERVICE)?,
            artifacts: services.get("base/artifacts.store")?,
            sources: auditor_pack::Sources {
                attachments: services.get(bilibi_finance_attachments::SERVICE)?,
                receivables: services.get(bilibi_finance_receivables::SERVICE)?,
                payables: services.get(bilibi_finance_payables::SERVICE)?,
                reconciliation: services.get(bilibi_finance_reconciliation::SERVICE)?,
                einvoice: services.get(bilibi_finance_einvoice::SERVICE)?,
                payroll: services.get(bilibi_finance_payroll::SERVICE)?,
                sst: services.get(bilibi_finance_sst::SERVICE)?,
                fixed_assets: services.get(bilibi_finance_fixed_assets::SERVICE)?,
                revaluation: services.get(bilibi_finance_revaluation::SERVICE)?,
            },
        }); agent_operations::bind(reports.clone())?; statement_operations::bind(reports.clone())?; comparative_operations::bind(reports.clone())?; budget_operations::bind(reports.clone())?; ratio_operations::bind(reports.clone())?; Ok(reports) } }, Service { id: "finance/reports.pages", factory: |services| {
            Ok(Arc::new(bilibi_ui::page::PageService::<Scope, Error>(Arc::new(web::Pages {
                reports: services.get(SERVICE)?,
                contracts: services.get(bilibi_agent_api::page::SERVICE)?,
                display: services.get("base/datetime.display")?,
                locales: services.get("base/locale.locales")?,
                directory: services.get(bilibi_finance_ledger::PEOPLE)?,
                parties: services.get("base/tenancy.parties")?,
            }))))
        } }, Service { id: "finance/reports.section-pages", factory: |services| {
            Ok(Arc::new(bilibi_ui::page::PageService::<Scope, Error>(Arc::new(web::Pages {
                reports: services.get(SERVICE)?,
                contracts: services.get(bilibi_agent_api::page::SERVICE)?,
                display: services.get("base/datetime.display")?,
                locales: services.get("base/locale.locales")?,
                directory: services.get(bilibi_finance_ledger::PEOPLE)?,
                parties: services.get("base/tenancy.parties")?,
            }))))
        } }, Service { id: "finance/reports.control-pages", factory: |services| {
            Ok(Arc::new(bilibi_ui::page::PageService::<Scope, Error>(Arc::new(controls::Pages {
                parties: services.get("base/tenancy.parties")?,
                reports: services.get(SERVICE)?,
                contracts: services.get(bilibi_agent_api::page::SERVICE)?,
                display: services.get("base/datetime.display")?,
                locales: services.get("base/locale.locales")?,
                directory: services.get(bilibi_finance_ledger::PEOPLE)?,
            }))))
        } }, Service { id: source_period_web::PAGES, factory: |services| {
            Ok(Arc::new(bilibi_ui::page::PageService::<Scope, Error>(Arc::new(source_period_web::Pages {
                contracts: services.get(bilibi_agent_api::page::SERVICE)?,
                directory: services.get(bilibi_finance_ledger::PEOPLE)?,
                display: services.get("base/datetime.display")?,
                locales: services.get("base/locale.locales")?,
            }))))
        } }, Service { id: setup_page::PAGES, factory: |services| {
            Ok(Arc::new(bilibi_ui::page::PageService::<Scope, Error>(Arc::new(setup_page::Pages {
                contracts: services.get(bilibi_agent_api::page::SERVICE)?,
                parties: services.get("base/tenancy.parties")?,
                display: services.get("base/datetime.display")?,
                locales: services.get("base/locale.locales")?,
            }))))
        } }, Service { id: conversion_page::SERVICE, factory: |services| {
            Ok(Arc::new(bilibi_ui::page::PageService::<Scope, Error>(Arc::new(conversion_page::Pages {
                contracts: services.get(bilibi_agent_api::page::SERVICE)?,
                parties: services.get("base/tenancy.parties")?,
            }))))
        } }, Service { id: "finance/reports.export-downloads", factory: |services| {
            Ok(Arc::new(bilibi_ui::download::DownloadService::<Scope, Error>(Arc::new(export::Downloads { reports: services.get(SERVICE)?, locales: services.get("base/locale.locales")? }))))
        } }, Service { id: "finance/reports.downloads", factory: |services| {
            Ok(Arc::new(bilibi_ui::download::DownloadService::<Scope, Error>(Arc::new(auditor_pack::Downloads { reports: services.get(SERVICE)? }))))
        } }],
    }
}

pub type Result<T> = std::result::Result<T, ReportsError>;

/// Why a call did not happen (Bilimbi's refusal atoms).
#[derive(Debug, thiserror::Error)]
pub enum ReportsError {
    /// A system scope, a missing grant, or a sibling company without
    /// tenant-wide reach.
    #[error("Access denied")]
    Unauthorized,
    /// A company the scope cannot see: missing, deleted or another tenant's.
    #[error("Not found")]
    CompanyNotFound,
    #[error("This company is archived and read-only")]
    CompanyArchived,
    #[error("The company's book is not open")]
    BookNotOpen,
    #[error("Not found")]
    AccountNotFound,
    #[error("Not found")]
    ReportNotFound,
    /// No periods or dates, more than four, a period that ends before it
    /// starts, a negative entry number, or a limit, cursor or dataset the
    /// ledger refuses.
    #[error("Invalid option")]
    InvalidOption,
    /// The ledger's posting relay could not listen.
    #[error("Posting notices are unavailable")]
    NoticesUnavailable,
    #[error("The cash account choices are unavailable. Try again.")]
    CashAccountsUnavailable,
    /// Any other refusal of the ledger's facade, as the ledger words it.
    #[error(transparent)]
    Ledger(LedgerError),
    #[error("The company changed while the pack was being generated")]
    SnapshotChanged,
    #[error("Archive exceeds the configured size limit")]
    InvalidSize,
    #[error("Evidence control totals do not agree")]
    ControlTotalsMismatch,
    #[error("Source integrity failure")]
    SourceIntegrityFailure,
    #[error("Artifact storage: {0}")]
    Artifact(&'static str),
    /// A database or capture failure; never a refusal.
    #[error(transparent)]
    Failed(#[from] Error),
}
impl From<tokio_postgres::Error> for ReportsError {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Failed(error.into())
    }
}
impl From<LedgerError> for ReportsError {
    fn from(error: LedgerError) -> Self {
        match error {
            LedgerError::Unauthorized => Self::Unauthorized,
            LedgerError::CompanyNotFound => Self::CompanyNotFound,
            LedgerError::CompanyArchived => Self::CompanyArchived,
            LedgerError::BookNotOpen => Self::BookNotOpen,
            LedgerError::AccountNotFound => Self::AccountNotFound,
            LedgerError::InvalidOption => Self::InvalidOption,
            LedgerError::NoticesUnavailable => Self::NoticesUnavailable,
            LedgerError::Failed(error) => Self::Failed(error),
            other => Self::Ledger(other),
        }
    }
}

/// A date range, both days inclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Period {
    pub from: Date,
    pub to: Date,
}

/// One column of a report: a period for flows, a date for balances.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Column {
    Period {
        #[serde(serialize_with = "as_text")]
        from: Date,
        #[serde(serialize_with = "as_text")]
        to: Date,
    },
    AsOf {
        #[serde(serialize_with = "as_text")]
        as_of: Date,
    },
    /// One column of a breakdown by dimension value: the period's figures
    /// for the lines with the value `Header::dimensions.columns[slot]` names
    /// (or with no value of the dimension).
    Slice {
        #[serde(serialize_with = "as_text")]
        from: Date,
        #[serde(serialize_with = "as_text")]
        to: Date,
        slot: usize,
    },
    /// A calculated column of a comparative report (a difference, a percent
    /// change or an average): it has no date window of its own.
    Calculated(CalculatedColumn),
    /// A budget column of a comparative profit and loss: the budget book's
    /// amounts for the same months. It links to no ledger entries.
    Budget {
        #[serde(rename = "budget_from", serialize_with = "as_text")]
        from: Date,
        #[serde(rename = "budget_to", serialize_with = "as_text")]
        to: Date,
    },
    /// One member company's column of a consolidated report: its own figures
    /// for the report's member window (`Header::consolidation`).
    Member { company_id: i64, adjustment: bool },
}

/// A calculated column of a comparative layout, naming the columns it uses
/// (0-based positions). Its label is derived, so the column stays `Copy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CalculatedColumn {
    Difference { left: u8, right: u8 },
    Percent { left: u8, right: u8 },
    Average { source: u8, months: u8 },
}

impl CalculatedColumn {
    /// The column's heading: `A − B`, `A ÷ B − 1` or `A ÷ 12`.
    pub fn label(self) -> String {
        match self {
            Self::Difference { left, right } => {
                format!("{} − {}", Self::letter(left), Self::letter(right))
            }
            Self::Percent { left, right } => {
                format!("{} ÷ {} − 1", Self::letter(left), Self::letter(right))
            }
            Self::Average { source, months } => {
                format!("{} ÷ {months}", Self::letter(source))
            }
        }
    }
    /// Whether its figures are percentages.
    pub fn percent(self) -> bool {
        matches!(self, Self::Percent { .. })
    }
    /// A column position as a spreadsheet letter (A, B, ..., Z, AA, ...).
    pub fn letter(index: u8) -> String {
        let mut index = usize::from(index);
        let mut letters = Vec::new();
        loop {
            letters.push(b'A' + (index % 26) as u8);
            if index < 26 {
                break;
            }
            index = index / 26 - 1;
        }
        letters.reverse();
        String::from_utf8(letters).unwrap_or_default()
    }
}

/// What every report names: the company, its book's currency, the last entry
/// counted and its columns, in the order the periods or dates were given (the
/// first is the reporting column, the rest its comparatives).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Header {
    pub company_id: i64,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub through_entry_number: i64,
    pub columns: Vec<Column>,
    /// What the figures were narrowed to and split by, and the names of the
    /// breakdown's columns (each `Column::Slice` points at one by `slot`).
    /// Absent when no dimension was used, so such a report reads as before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<DimensionNote>,
    /// The comparative layout's name and the heading of each column, when the
    /// columns came from a comparative layout. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparative: Option<ComparativeNote>,
    /// The group a consolidated report covers and the members behind its
    /// columns. Absent for a single company's report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consolidation: Option<ConsolidationNote>,
}

/// The dimension view of a report: see [`Header::dimensions`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DimensionNote {
    pub view: bilibi_finance_ledger::ViewSummary,
    pub columns: Vec<bilibi_finance_ledger::DimensionColumn>,
}

/// One account of a report with one amount per column, on its type's natural
/// side (on the cash position, debits less credits).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Row {
    pub account_id: i64,
    pub code: String,
    pub name: String,
    pub account_type: AccountType,
    pub parent_id: Option<i64>,
    pub active: bool,
    pub amounts: Vec<Money>,
    /// A consolidated report: each column's account in that column's own
    /// company (absent when that company has no such account), so a member
    /// cell drills into the right chart. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_accounts: Option<Vec<Option<i64>>>,
}
/// A configured section's rows and totals; `name` is `None` for the accounts
/// no section covers, listed after the named sections.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Section {
    pub name: Option<String>,
    pub rows: Vec<Row>,
    pub totals: Vec<Money>,
}
/// One account type's sections and totals.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Group {
    pub account_type: AccountType,
    pub sections: Vec<Section>,
    pub totals: Vec<Money>,
}

/// Income then expense, and income less expense per column. Year-end closing
/// entries are left out, so a closed year shows its activity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProfitAndLoss {
    #[serde(flatten)]
    pub header: Header,
    /// Codes the layout lists that the chart does not have.
    pub unmatched_codes: Vec<String>,
    pub groups: Vec<Group>,
    pub net_income: Vec<Money>,
    /// Ratio rows under the statement, one value per column. Empty when the
    /// company keeps no ratio for this report.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ratios: Vec<RatioLine>,
}
/// Assets, liabilities and equity. `earnings` is income less expense not yet
/// closed into an equity account; it is counted in equity's totals, so
/// `total_assets` equals `total_liabilities_and_equity`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BalanceSheet {
    #[serde(flatten)]
    pub header: Header,
    pub unmatched_codes: Vec<String>,
    pub groups: Vec<Group>,
    pub earnings: Vec<Money>,
    /// Current financial-year earnings, absent where no year covers the date.
    pub current_year_earnings: Vec<Option<Money>>,
    /// Unclosed earnings from earlier financial years, absent without a year.
    pub earlier_years_earnings: Vec<Option<Money>>,
    pub total_assets: Vec<Money>,
    pub total_liabilities_and_equity: Vec<Money>,
    /// Ratio rows under the statement, one value per column. Empty when the
    /// company keeps no ratio for this report.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ratios: Vec<RatioLine>,
}
/// Every account the cash sections cover, by section, and the total. Without
/// configured cash sections it lists nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CashPosition {
    #[serde(flatten)]
    pub header: Header,
    pub unmatched_codes: Vec<String>,
    pub sections: Vec<Section>,
    pub totals: Vec<Money>,
}
/// Headline figures for a period and the one before it, each a two-value
/// list: flows over each period, balances as of each period's last day.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Overview {
    #[serde(flatten)]
    pub header: Header,
    pub income: Vec<Money>,
    pub expense: Vec<Money>,
    pub net_income: Vec<Money>,
    pub assets: Vec<Money>,
    pub liabilities: Vec<Money>,
    pub equity: Vec<Money>,
    pub cash: Vec<Money>,
}

/// What [`Reports::issue_report`] freezes: a statement with the periods or
/// dates its live read takes, or the ledger's trial balance as of a date.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Issue {
    ProfitAndLoss(Vec<Period>),
    BalanceSheet(Vec<Date>),
    CashPosition(Vec<Date>),
    CashFlow(Vec<Period>),
    ChangesInEquity(Vec<Period>),
    TrialBalance(Date),
    // TODO(finance/receivables, finance/payables): Bilimbi also issues the
    // aged receivables and aged payables, under each module's own view
    // capability; they arrive with those modules' aging reports.
}
impl Issue {
    /// The stored `kind`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ProfitAndLoss(_) => "profit_and_loss",
            Self::BalanceSheet(_) => "balance_sheet",
            Self::CashPosition(_) => "cash_position",
            Self::CashFlow(_) => "cash_flow",
            Self::ChangesInEquity(_) => "changes_in_equity",
            Self::TrialBalance(_) => "trial_balance",
        }
    }
}

/// The facade, resolved from the registry as [`SERVICE`].
pub struct Reports {
    mutations: Arc<MutationBoundary>,
    settings: Arc<Settings>,
    ledger: Arc<Ledger>,
    consolidation: Arc<bilibi_finance_consolidation::Consolidation>,
    artifacts: Arc<bilibi_artifacts::Artifacts>,
    sources: auditor_pack::Sources,
}

/// One live read: the ledger's columns at one entry number, the chart and the
/// layout they are arranged by.
pub(crate) struct Read {
    pub(crate) company_id: i64,
    pub(crate) currency_code: String,
    pub(crate) minor_units: MinorUnits,
    pub(crate) through_entry_number: i64,
    pub(crate) accounts: Vec<Account>,
    pub(crate) columns: Vec<Totals>,
    pub(crate) layout: Value,
    pub(crate) cash_defaults: Option<Vec<i64>>,
    /// Set when the read was narrowed or split by dimension.
    pub(crate) dimensions: Option<DimensionNote>,
}
impl Read {
    pub(crate) fn header(&self, columns: Vec<Column>) -> Header {
        Header {
            company_id: self.company_id,
            currency_code: self.currency_code.clone(),
            minor_units: self.minor_units,
            through_entry_number: self.through_entry_number,
            columns,
            dimensions: self.dimensions.clone(),
            comparative: None,
            consolidation: None,
        }
    }
    /// One report's sections, each account's section and the unmatched codes.
    pub(crate) fn arrange(&self, report: &str) -> Arranged {
        let sections = layout::sections(&self.layout, report);
        let (mut membership, unmatched) = layout::assign(&self.accounts, &sections);
        if report == "cash_position" {
            if let Some(ids) = &self.cash_defaults {
                membership.retain(|id, _| ids.contains(id));
            }
        }
        Arranged {
            sections,
            membership,
            unmatched,
        }
    }
}
pub(crate) struct Arranged {
    pub(crate) sections: Vec<layout::Section>,
    pub(crate) membership: BTreeMap<i64, usize>,
    pub(crate) unmatched: Vec<String>,
}
impl Arranged {
    /// What an issued statement stores of its layout: every covered account's
    /// section, the effective sections and the unmatched codes.
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "account_sections": self.membership.iter().map(|(id, index)| (id.to_string(), json!(index))).collect::<serde_json::Map<_, _>>(),
            "sections": self.sections,
            "unmatched_codes": self.unmatched,
        })
    }
}

impl Reports {
    /// Profit and loss for each period (one to four; the first is the
    /// reporting period, the rest its comparatives): income and expense
    /// groups with their sections and rows, and `net_income` per column.
    pub async fn profit_and_loss(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        periods: &[Period],
        through_entry_number: Option<i64>,
    ) -> Result<ProfitAndLoss> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        Ok(self
            .profit_and_loss_read(&**client, scope, company_id, periods, through_entry_number)
            .await?
            .0)
    }

    /// The balance sheet as of each date (one to four).
    pub async fn balance_sheet(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        dates: &[Date],
        through_entry_number: Option<i64>,
    ) -> Result<BalanceSheet> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        Ok(self
            .balance_sheet_read(&**client, scope, company_id, dates, through_entry_number)
            .await?
            .0)
    }

    /// The cash position as of each date (one to four): every account the
    /// company's cash sections cover, with its balance as debits less
    /// credits, by section, and the total.
    pub async fn cash_position(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        dates: &[Date],
        through_entry_number: Option<i64>,
    ) -> Result<CashPosition> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        Ok(self
            .cash_position_read(&**client, scope, company_id, dates, through_entry_number)
            .await?
            .0)
    }

    /// Headline figures for `period` and [`previous_year`] of it: income,
    /// expense and net income over each period, and assets, liabilities,
    /// equity and cash as of each period's last day.
    pub async fn overview(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        company_id: i64,
        period: Period,
        through_entry_number: Option<i64>,
    ) -> Result<Overview> {
        self.overview_compared(
            db,
            scope,
            company_id,
            period,
            previous_year(period)?,
            through_entry_number,
        )
        .await
    }

    /// Headline figures compared with the specified period at one ledger cutoff.
    pub async fn overview_compared(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        period: Period,
        comparison: Period,
        through_entry_number: Option<i64>,
    ) -> Result<Overview> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        let current = periods_checked(&[period])?[0];
        let previous = periods_checked(&[comparison])?[0];
        let windows = vec![
            flow(current),
            flow(previous),
            balance(current.to),
            balance(previous.to),
        ];
        let read = self
            .read(&**client, scope, company_id, windows, through_entry_number)
            .await?;
        let (flows, stocks) = read.columns.split_at(2);
        let profit = read.arrange("profit_and_loss");
        let cash = read.arrange("cash_position");
        let (groups, net_income) =
            statement::profit_and_loss(&read.accounts, &profit.sections, &profit.membership, flows);
        let sheet = statement::balance_sheet(&read.accounts, &[], &BTreeMap::new(), stocks);
        let (_, cash) =
            statement::cash_position(&read.accounts, &cash.sections, &cash.membership, stocks);
        Ok(Overview {
            header: read.header(
                [current, previous]
                    .map(|p| Column::Period {
                        from: p.from,
                        to: p.to,
                    })
                    .to_vec(),
            ),
            income: groups[0].totals.clone(),
            expense: groups[1].totals.clone(),
            net_income,
            assets: sheet.groups[0].totals.clone(),
            liabilities: sheet.groups[1].totals.clone(),
            equity: sheet.groups[2].totals.clone(),
            cash,
        })
    }

    /// The company's posting notices ([`Ledger::subscribe_postings`]), so a
    /// live report reads again when the ledger changes. A notice carries no
    /// figures; on [`PostingEvent::Refresh`] read again as well.
    pub async fn subscribe(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<PostingSubscription> {
        Ok(self
            .ledger
            .subscribe_postings(db, scope, company_id)
            .await?)
    }

    /// Issues an immutable report ([`ISSUE`] and the source report's view
    /// capability): its figures, the chart and layout they were arranged by,
    /// each covered account's section, the issuer and a time the database
    /// stamps. The issuing transaction holds the company's lock, which every
    /// ledger write takes, so the figures, chart and book it reads describe
    /// one state of the ledger; the stored content uses string keys, exact
    /// decimal strings and ISO dates. An archived company is
    /// `CompanyArchived`.
    pub async fn issue_report(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        issue: &Issue,
        through_entry_number: Option<i64>,
    ) -> Result<IssuedReport> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company_id,
                ISSUE,
                "finance.reports.issue_report",
            )
            .await?;
        let stored = self
            .issue_report_on(&mut tx, scope, company_id, issue, through_entry_number)
            .await?;
        tx.commit().await?;
        Ok(stored)
    }

    pub async fn get_issued_report(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<IssuedReport> {
        let client = db.get().await.map_err(Error::from)?;
        self.get_issued_report_on(&**client, scope, company_id, id)
            .await
    }

    pub(crate) async fn get_issued_report_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        id: i64,
    ) -> Result<IssuedReport> {
        authorize(client, scope, company_id, VIEW).await?;
        let report = issued::find(client, scope.tenant(), company_id, id)
            .await?
            .ok_or(ReportsError::ReportNotFound)?;
        if report.kind == conversion::KIND {
            self.conversion_access(client, scope, company_id, VIEW)
                .await?;
        }
        Ok(report)
    }

    /// The datasets [`Reports::evidence_page`] exports, one per table this
    /// module owns.
    pub fn evidence_datasets() -> Vec<&'static str> {
        issued::DATASETS
            .iter()
            .copied()
            .chain([
                "source_period",
                "source_period_correction",
                "source_period_acknowledgement",
            ])
            .collect()
    }

    /// One ID-ordered evidence page of `dataset` with explicit fields, rows
    /// and next cursor (`finance.ledger.view`), for the auditor's pack.
    /// `limit` is 1 to 500 (500 when absent) and `after` the last id of the
    /// previous page; an unknown dataset or an option out of range is
    /// `InvalidOption`.
    pub async fn evidence_page(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        dataset: &str,
        limit: Option<i64>,
        after: Option<i64>,
    ) -> Result<EvidencePage> {
        let client = db.get().await.map_err(Error::from)?;
        self.evidence_page_on(&**client, scope, company_id, dataset, limit, after)
            .await
    }

    /// Authorized evidence on the caller's snapshot; never opens another connection.
    pub async fn evidence_page_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        dataset: &str,
        limit: Option<i64>,
        after: Option<i64>,
    ) -> Result<EvidencePage> {
        authorize(client, scope, company_id, VIEW).await?;
        if matches!(
            dataset,
            "source_period" | "source_period_correction" | "source_period_acknowledgement"
        ) {
            authorize(client, scope, company_id, bilibi_finance_sst::VIEW).await?;
            authorize(client, scope, company_id, bilibi_finance_payroll::VIEW).await?;
            return source_period::evidence(client, scope, company_id, dataset, limit, after).await;
        }
        issued::page_options(dataset, limit, after, None)?;
        if dataset == "conversion_signoff" {
            self.conversion_access(client, scope, company_id, VIEW)
                .await?;
            return issued::page(
                client,
                scope.tenant(),
                company_id,
                dataset,
                limit,
                after,
                None,
            )
            .await;
        }
        let selected =
            issued::select_issued_page(client, scope.tenant(), company_id, limit, after, None)
                .await?;
        if selected.kinds.iter().any(|kind| kind == conversion::KIND) {
            self.conversion_access(client, scope, company_id, VIEW)
                .await?;
        }
        issued::selected_issued_page(client, scope.tenant(), company_id, selected).await
    }

    // Reading

    pub(crate) async fn profit_and_loss_read(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        periods: &[Period],
        through: Option<i64>,
    ) -> Result<(ProfitAndLoss, Read, Arranged)> {
        let periods = periods_checked(periods)?;
        let read = self
            .read(
                client,
                scope,
                company_id,
                periods.iter().map(|p| flow(*p)).collect(),
                through,
            )
            .await?;
        let arranged = read.arrange("profit_and_loss");
        let (groups, net_income) = statement::profit_and_loss(
            &read.accounts,
            &arranged.sections,
            &arranged.membership,
            &read.columns,
        );
        let report = ProfitAndLoss {
            header: read.header(
                periods
                    .iter()
                    .map(|p| Column::Period {
                        from: p.from,
                        to: p.to,
                    })
                    .collect(),
            ),
            unmatched_codes: arranged.unmatched.clone(),
            groups,
            net_income,
            ratios: Vec::new(),
        };
        Ok((report, read, arranged))
    }

    pub(crate) async fn balance_sheet_read(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        dates: &[Date],
        through: Option<i64>,
    ) -> Result<(BalanceSheet, Read, Arranged)> {
        let dates = dates_checked(dates)?;
        let years = self
            .ledger
            .list_fiscal_years_on(client, scope, company_id)
            .await?;
        let starts: Vec<Option<Date>> = dates
            .iter()
            .map(|date| {
                years
                    .iter()
                    .find(|year| year.start_date <= *date && *date <= year.end_date)
                    .map(|year| year.start_date)
            })
            .collect();
        let mut windows: Vec<_> = dates.iter().map(|d| balance(*d)).collect();
        windows.extend(starts.iter().zip(dates.iter()).filter_map(|(start, end)| {
            start.map(|start| TotalsQuery {
                from: Some(start),
                to: Some(*end),
                ..TotalsQuery::default()
            })
        }));
        let mut read = self
            .read(client, scope, company_id, windows, through)
            .await?;
        let current_columns = read.columns.split_off(dates.len());
        let arranged = read.arrange("balance_sheet");
        let sheet = statement::balance_sheet(
            &read.accounts,
            &arranged.sections,
            &arranged.membership,
            &read.columns,
        );
        let mut columns = current_columns.iter();
        let current_year_earnings: Vec<Option<Money>> = starts
            .iter()
            .map(|start| {
                start.map(|_| {
                    let totals = columns.next().expect("one totals window per fiscal year");
                    read.accounts
                        .iter()
                        .filter(|a| {
                            matches!(a.account_type, AccountType::Income | AccountType::Expense)
                        })
                        .filter_map(|a| totals.get(&a.id))
                        .map(|(debits, credits)| *credits - *debits)
                        .sum()
                })
            })
            .collect();
        let earlier_years_earnings = sheet
            .earnings
            .iter()
            .zip(&current_year_earnings)
            .map(|(total, current)| current.map(|current| *total - current))
            .collect();
        let report = BalanceSheet {
            current_year_earnings,
            earlier_years_earnings,
            header: read.header(as_of(dates)),
            unmatched_codes: arranged.unmatched.clone(),
            groups: sheet.groups,
            earnings: sheet.earnings,
            total_assets: sheet.total_assets,
            total_liabilities_and_equity: sheet.total_liabilities_and_equity,
            ratios: Vec::new(),
        };
        Ok((report, read, arranged))
    }

    pub(crate) async fn cash_position_read(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        dates: &[Date],
        through: Option<i64>,
    ) -> Result<(CashPosition, Read, Arranged)> {
        let dates = dates_checked(dates)?;
        let read = self
            .read(
                client,
                scope,
                company_id,
                dates.iter().map(|d| balance(*d)).collect(),
                through,
            )
            .await?;
        let arranged = read.arrange("cash_position");
        let (sections, totals) = statement::cash_position(
            &read.accounts,
            &arranged.sections,
            &arranged.membership,
            &read.columns,
        );
        let report = CashPosition {
            header: read.header(as_of(dates)),
            unmatched_codes: arranged.unmatched.clone(),
            sections,
            totals,
        };
        Ok((report, read, arranged))
    }

    /// Reads every window at the first one's entry number, so the columns
    /// describe one state of the ledger, then the chart and the layout. The
    /// ledger validates the number.
    async fn read(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        windows: Vec<TotalsQuery>,
        through: Option<i64>,
    ) -> Result<Read> {
        self.read_view(client, scope, company_id, windows, through, None)
            .await
    }

    /// [`Reports::read`], narrowed and split by `view` when it names a filter
    /// or a breakdown. With a breakdown the first window's column is followed
    /// by one column per value (and one for no value), which add up to it.
    pub(crate) async fn read_view(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        windows: Vec<TotalsQuery>,
        through: Option<i64>,
        view: Option<&bilibi_finance_ledger::DimensionView>,
    ) -> Result<Read> {
        let view = view.filter(|view| !view.is_empty());
        if view.is_some_and(|view| view.breakdown.is_some()) && windows.len() != 1 {
            return Err(ReportsError::Ledger(LedgerError::Invalid(vec![
                bilibi_finance_ledger::FieldError::new(
                    "breakdown",
                    "A breakdown by dimension shows one period; ask for one period.",
                ),
            ])));
        }
        let mut through = through;
        let mut book = None;
        let mut note = None;
        let mut columns: Vec<Totals> = Vec::with_capacity(windows.len());
        for mut window in windows {
            window.through_entry_number = through;
            let Some(view) = view else {
                let totals = self
                    .ledger
                    .account_totals_on(client, scope, company_id, &window)
                    .await?;
                through = Some(totals.through_entry_number);
                columns.push(
                    totals
                        .rows
                        .iter()
                        .map(|row| (row.account.id, (row.debits, row.credits)))
                        .collect(),
                );
                book.get_or_insert((totals.currency_code, totals.minor_units));
                continue;
            };
            let totals = self
                .ledger
                .account_totals_by_dimension_on(client, scope, company_id, &window, view)
                .await?;
            through = Some(totals.through_entry_number);
            let mut whole: Totals = Default::default();
            let mut parts: Vec<Totals> = vec![Default::default(); totals.columns.len()];
            for row in &totals.rows {
                let entry = whole.entry(row.account.id).or_default();
                *entry = (entry.0 + row.debits, entry.1 + row.credits);
                if let Some(slot) = totals
                    .columns
                    .iter()
                    .position(|column| column.value_id == row.value_id)
                {
                    parts[slot].insert(row.account.id, (row.debits, row.credits));
                }
            }
            columns.push(whole);
            columns.extend(parts);
            book.get_or_insert((totals.currency_code, totals.minor_units));
            note = Some(DimensionNote {
                view: totals.view,
                columns: totals.columns,
            });
        }
        let (currency_code, minor_units) = book.ok_or(ReportsError::InvalidOption)?;
        let accounts = self
            .ledger
            .list_accounts_on(client, scope, company_id)
            .await?;
        let mut layout = self.layout(client, scope, company_id).await?;
        // An explicit cash section wins, including an intentionally empty one.
        // The fallback covers exactly the bank accounts, never their descendants.
        let mut cash_defaults = None;
        if layout::sections(&layout, "cash_position").is_empty() {
            let ids = self
                .sources
                .reconciliation
                .cash_account_ids_on(client, scope, company_id)
                .await
                .map_err(|error| match error {
                    bilibi_finance_reconciliation::ReconciliationError::Failed(error) => {
                        ReportsError::Failed(error)
                    }
                    bilibi_finance_reconciliation::ReconciliationError::Unauthorized => {
                        ReportsError::Unauthorized
                    }
                    _ => ReportsError::CashAccountsUnavailable,
                })?;
            cash_defaults = Some(ids.clone());
            let codes: Vec<_> = accounts
                .iter()
                .filter(|a| ids.contains(&a.id))
                .map(|a| a.code.clone())
                .collect();
            if !codes.is_empty() {
                if !layout::valid(&layout) {
                    layout = json!([]);
                }
                layout
                    .as_array_mut()
                    .ok_or(ReportsError::InvalidOption)?
                    .push(
                        json!({"report":"cash_position","name":"Cash and bank","accounts":codes}),
                    );
            }
        }
        Ok(Read {
            company_id,
            currency_code,
            minor_units,
            through_entry_number: through.ok_or(ReportsError::InvalidOption)?,
            accounts,
            columns,
            layout,
            cash_defaults,
            dimensions: note,
        })
    }

    /// The company's [`SECTIONS`] value as Base Settings resolves it (company,
    /// then tenant, then the empty default). A stored value that no longer
    /// validates groups nothing rather than grouping wrongly.
    pub(crate) async fn layout(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<Value> {
        let target = Target::Company(
            OrganisationId::new(company_id).map_err(|_| ReportsError::CompanyNotFound)?,
        );
        match self.settings.get(client, scope, target, SECTIONS).await {
            Ok(resolved) => Ok(resolved.value),
            Err(Error::Invalid) => Ok(Value::Array(Vec::new())),
            Err(error) => Err(refusal(error)),
        }
    }

    async fn authorize(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        capability: &str,
    ) -> Result<()> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, capability).await
    }

    async fn write<'c>(
        &self,
        client: &'c mut tokio_postgres::Client,
        scope: &Scope,
        company_id: i64,
        capability: &str,
        action: &str,
    ) -> Result<MutationTransaction<'c>> {
        authorize(&*client, scope, company_id, capability).await?;
        let mut tx = self
            .mutations
            .begin(client, scope.mutation_context(action))
            .await?;
        lock_company(&mut tx, scope, company_id).await?;
        Ok(tx)
    }
}

async fn lock_company(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
) -> Result<()> {
    bilibi_company::require_writable(tx.sql(), scope, company_id, true)
        .await
        .map(|_| ())
        .map_err(|error| match error {
            WriteError::NotFound => ReportsError::CompanyNotFound,
            WriteError::Archived => ReportsError::CompanyArchived,
            WriteError::Access(error) => refusal(error),
            WriteError::InUse | WriteError::Stale | WriteError::Invalid(_) => {
                ReportsError::Failed(Error::Internal)
            }
        })
}

// Income and expense over a period leave out year-end closing entries, or a
// period ending a closed year would show the year's result as zero.
fn flow(period: Period) -> TotalsQuery {
    TotalsQuery {
        from: Some(period.from),
        to: Some(period.to),
        through_entry_number: None,
        exclude_closing: true,
    }
}

fn balance(as_of: Date) -> TotalsQuery {
    TotalsQuery {
        to: Some(as_of),
        ..TotalsQuery::default()
    }
}

fn as_of(dates: &[Date]) -> Vec<Column> {
    dates.iter().map(|&as_of| Column::AsOf { as_of }).collect()
}

fn periods_checked(periods: &[Period]) -> Result<&[Period]> {
    if (1..=MAX_COLUMNS).contains(&periods.len()) && periods.iter().all(|p| p.from <= p.to) {
        Ok(periods)
    } else {
        Err(ReportsError::InvalidOption)
    }
}

fn dates_checked(dates: &[Date]) -> Result<&[Date]> {
    if (1..=MAX_COLUMNS).contains(&dates.len()) {
        Ok(dates)
    } else {
        Err(ReportsError::InvalidOption)
    }
}

/// Issued content is a durable JSON contract: string keys, exact decimal
/// strings, ISO dates and UTC timestamps.
fn json(value: &impl Serialize) -> Result<Value> {
    serde_json::to_value(value).map_err(|_| ReportsError::Failed(Error::Internal))
}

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

fn refusal(error: Error) -> ReportsError {
    match error {
        Error::Forbidden | Error::Unauthorized => ReportsError::Unauthorized,
        Error::NotFound => ReportsError::CompanyNotFound,
        other => ReportsError::Failed(other),
    }
}

/// Dates are written as their ISO 8601 text, so the Domain does not switch on
/// a serde feature of the shared `jiff` crate.
fn as_text<T: std::fmt::Display, S: serde::Serializer>(
    value: &T,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}
