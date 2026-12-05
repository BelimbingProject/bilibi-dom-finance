//! Unrealized foreign-currency revaluation. One run restates open foreign
//! receivables, open foreign payables and foreign bank balances at a closing
//! rate, posts the functional-currency gain or loss, and can reverse that
//! entry on day 1 of the next period.
//!
//! Every call authorizes its capability for the explicit company. A write
//! holds the company lock through [`Ledger::write`]. Open items are read only
//! through the receivables, payables, reconciliation and ledger facades.
mod contributions;
mod evidence;
mod operations;
mod post;
mod preview;
mod settings;
mod store;
mod web;

use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_ledger::{FieldError, Ledger, LedgerError};
use bilibi_finance_payables::{Payables, PayablesError};
use bilibi_finance_receivables::{ReceivableError, Receivables};
use bilibi_finance_reconciliation::{Reconciliation, ReconciliationError};
use bilibi_module_registry::{Layer, Module, Service};
use bilibi_tenancy::Scope;
pub use contributions::{CAPABILITIES, MANAGE_SETTINGS, POST, VIEW};
pub use evidence::EvidencePage;
use jiff::civil::Date;
pub use post::PostInput;
pub use preview::{Preview, PreviewLine};
use rust_decimal::Decimal;
use std::sync::Arc;
pub use store::{Run, RunLine, Settings};
use tokio_postgres::GenericClient;

pub const MODULE: &str = "finance/revaluation";
pub const SERVICE: &str = "finance/revaluation.revaluation";

inventory::submit! { Module {
    id: MODULE, layer: Layer::Domains,
    dependencies: &[
        "base/agent_api", "base/authz", "base/database", "base/datetime", "base/locale", "base/menu",
        "base/party_ids", "base/principal_directory", "base/tenancy", "base/ui", "core/company",
        "finance/ledger", "finance/payables", "finance/receivables", "finance/reconciliation",
    ],
    migrations: &[("finance-revaluation-001-runs", include_str!("../migrations/001-runs.sql"))],
    services: &[Service { id: SERVICE, factory: |s| { let revaluation = Arc::new(Revaluation {
        ledger: s.get(bilibi_finance_ledger::SERVICE)?,
        receivables: s.get(bilibi_finance_receivables::SERVICE)?,
        payables: s.get(bilibi_finance_payables::SERVICE)?,
        reconciliation: s.get(bilibi_finance_reconciliation::SERVICE)?,
    }); operations::bind(revaluation.clone())?; Ok(revaluation) } }, Service { id: web::PAGES, factory: |s| Ok(Arc::new(bilibi_ui::page::PageService::<Scope, Error>(Arc::new(web::Pages {
        contracts: s.get(bilibi_agent_api::page::SERVICE)?,
        display: s.get("base/datetime.display")?,
        locales: s.get("base/locale.locales")?,
        parties: s.get("base/tenancy.parties")?,
    })))) }],
} }

pub type Result<T> = std::result::Result<T, RevaluationError>;

#[derive(Debug, thiserror::Error)]
pub enum RevaluationError {
    #[error("You do not have permission to do that.")]
    Unauthorized,
    #[error("The company could not be found.")]
    CompanyNotFound,
    #[error("The company is archived. Nothing can be changed.")]
    CompanyArchived,
    #[error("Open the company's ledger book first.")]
    BookNotOpen,
    #[error("That revaluation could not be found.")]
    NotFound,
    #[error("Something went wrong. Reload the page and try again.")]
    InvalidOption,
    #[error("Refused: {}.", refused(.0))]
    Invalid(Vec<FieldError>),
    #[error(transparent)]
    Ledger(LedgerError),
    #[error(transparent)]
    Receivables(ReceivableError),
    #[error(transparent)]
    Payables(PayablesError),
    #[error(transparent)]
    Reconciliation(ReconciliationError),
    #[error(transparent)]
    Failed(#[from] Error),
}

fn refused(errors: &[FieldError]) -> String {
    errors
        .iter()
        .map(|error| format!("{} {}", error.field.replace('_', " "), error.message))
        .collect::<Vec<_>>()
        .join("; ")
}

pub(crate) fn invalid(field: &'static str, message: impl Into<String>) -> RevaluationError {
    RevaluationError::Invalid(vec![FieldError::new(field, message)])
}

impl From<tokio_postgres::Error> for RevaluationError {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Failed(error.into())
    }
}
impl From<LedgerError> for RevaluationError {
    fn from(error: LedgerError) -> Self {
        match error {
            LedgerError::Unauthorized => Self::Unauthorized,
            LedgerError::CompanyNotFound => Self::CompanyNotFound,
            LedgerError::CompanyArchived => Self::CompanyArchived,
            LedgerError::BookNotOpen => Self::BookNotOpen,
            LedgerError::Invalid(fields) => Self::Invalid(fields),
            other => Self::Ledger(other),
        }
    }
}
impl From<ReceivableError> for RevaluationError {
    fn from(error: ReceivableError) -> Self {
        match error {
            ReceivableError::Unauthorized => Self::Unauthorized,
            ReceivableError::CompanyNotFound => Self::CompanyNotFound,
            ReceivableError::Invalid(fields) => Self::Invalid(
                fields
                    .into_iter()
                    .map(|field| FieldError::new("base", field.message))
                    .collect(),
            ),
            other => Self::Receivables(other),
        }
    }
}
impl From<PayablesError> for RevaluationError {
    fn from(error: PayablesError) -> Self {
        match error {
            PayablesError::Unauthorized => Self::Unauthorized,
            PayablesError::CompanyNotFound => Self::CompanyNotFound,
            PayablesError::Invalid(fields) => Self::Invalid(fields),
            other => Self::Payables(other),
        }
    }
}
impl From<ReconciliationError> for RevaluationError {
    fn from(error: ReconciliationError) -> Self {
        match error {
            ReconciliationError::Unauthorized => Self::Unauthorized,
            ReconciliationError::CompanyNotFound => Self::CompanyNotFound,
            ReconciliationError::CompanyArchived => Self::CompanyArchived,
            ReconciliationError::BookNotOpen => Self::BookNotOpen,
            ReconciliationError::Invalid(fields) => Self::Invalid(
                fields
                    .into_iter()
                    .map(|field| FieldError::new("base", field.message))
                    .collect(),
            ),
            other => Self::Reconciliation(other),
        }
    }
}

#[derive(Clone)]
pub struct Revaluation {
    ledger: Arc<Ledger>,
    receivables: Arc<Receivables>,
    payables: Arc<Payables>,
    reconciliation: Arc<Reconciliation>,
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
        .map_err(|error| match error {
            Error::Forbidden | Error::Unauthorized => RevaluationError::Unauthorized,
            Error::NotFound => RevaluationError::CompanyNotFound,
            other => RevaluationError::Failed(other),
        })
}

impl Revaluation {
    /// The gain and loss accounts, when the company has chosen them
    /// (`finance.revaluation.view`).
    pub async fn get_settings(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Option<Settings>> {
        let client = db.get().await.map_err(Error::from)?;
        self.get_settings_on(&**client, scope, company_id).await
    }

    pub async fn get_settings_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<Option<Settings>> {
        authorize(client, scope, company_id, VIEW).await?;
        store::settings(client, scope.tenant(), company_id).await
    }

    /// Replaces the gain and loss accounts (`finance.revaluation.settings.manage`).
    pub async fn save_settings(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        gain_account_id: i64,
        loss_account_id: i64,
    ) -> Result<Settings> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .ledger
            .write(
                client,
                scope,
                company_id,
                &[MANAGE_SETTINGS],
                "finance.revaluation.save_settings",
            )
            .await?;
        let saved = self
            .save_settings_on(&mut tx, scope, company_id, gain_account_id, loss_account_id)
            .await?;
        tx.commit().await?;
        Ok(saved)
    }

    pub async fn save_settings_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        gain_account_id: i64,
        loss_account_id: i64,
    ) -> Result<Settings> {
        settings::save(
            self,
            tx,
            scope,
            company_id,
            gain_account_id,
            loss_account_id,
        )
        .await
    }

    /// What a run would post on `valuation_date` (`finance.revaluation.view`).
    /// Nothing is written. A missing rate or a closed period is named on the
    /// preview and also refuses [`Revaluation::post`].
    pub async fn preview(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        input: &PostInput,
    ) -> Result<Preview> {
        let client = db.get().await.map_err(Error::from)?;
        self.preview_on(&**client, scope, company_id, input).await
    }

    pub async fn preview_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        input: &PostInput,
    ) -> Result<Preview> {
        preview::prepare(self, client, scope, company_id, input).await
    }

    /// Posts the preview and, when asked, its reversal on day 1 of the next
    /// period (`finance.revaluation.post`). An empty preview is not stored, so the
    /// date can still be used once there is something to revalue.
    pub async fn post(
        &self,
        db: &mut Db,
        scope: &Scope,
        company_id: i64,
        input: &PostInput,
    ) -> Result<Run> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .ledger
            .write(
                client,
                scope,
                company_id,
                &[POST],
                "finance.revaluation.post",
            )
            .await?;
        let run = self.post_on(&mut tx, scope, company_id, input).await?;
        tx.commit().await?;
        Ok(run)
    }

    pub async fn post_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        input: &PostInput,
    ) -> Result<Run> {
        post::post(self, tx, scope, company_id, input).await
    }

    pub(crate) async fn post_prepared_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        input: &PostInput,
        preview: &Preview,
    ) -> Result<Run> {
        post::post_prepared(self, tx, scope, company_id, input, preview).await
    }

    /// Posted runs, newest valuation date first (`finance.revaluation.view`).
    pub async fn list_runs_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<Vec<Run>> {
        authorize(client, scope, company_id, VIEW).await?;
        store::list_runs(client, scope.tenant(), company_id).await
    }

    /// One run and its lines (`finance.revaluation.view`).
    pub async fn get_run_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        run_id: i64,
    ) -> Result<Run> {
        authorize(client, scope, company_id, VIEW).await?;
        store::run(client, scope.tenant(), company_id, run_id)
            .await?
            .ok_or(RevaluationError::NotFound)
    }

    pub fn evidence_datasets() -> Vec<&'static str> {
        evidence::datasets()
    }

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

    pub async fn evidence_page_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        dataset: &str,
        limit: Option<i64>,
        after: Option<i64>,
    ) -> Result<EvidencePage> {
        authorize(client, scope, company_id, VIEW).await?;
        evidence::page(client, scope.tenant(), company_id, dataset, limit, after).await
    }
}

pub(crate) fn money_of(
    amount: Decimal,
    units: bilibi_finance_ledger::MinorUnits,
) -> Result<bilibi_finance_ledger::Money> {
    bilibi_finance_ledger::Money::new(amount.normalize(), units).map_err(|_| {
        invalid(
            "base",
            "An amount is finer than the book's currency allows.",
        )
    })
}

pub(crate) fn parse_date(text: &str) -> Option<Date> {
    text.parse().ok()
}
