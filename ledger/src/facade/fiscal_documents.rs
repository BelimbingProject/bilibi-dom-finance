//! What the modules say about a posted record's fiscal document.
use crate::{
    fiscal, FiscalCharged, FiscalChoice, FiscalReference, FiscalSource, FiscalStandings, Ledger,
    Result,
};
use bilibi_tenancy::Scope;

impl Ledger {
    /// One posted record of `module`, as that module describes it for its
    /// fiscal document (`FISCAL_SOURCES`), on the connection handed in. The
    /// module authorizes the person with its own view capability; `None` when
    /// it has no such posted record, the person may not view it, or the
    /// module is not mounted.
    pub async fn fiscal_source_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        module: &str,
        record: &str,
    ) -> Result<Option<FiscalSource>> {
        Ok(fiscal::source(client, scope, company_id, module, record).await?)
    }

    /// The tax a posted record put in the ledger, as its own module answers.
    pub async fn fiscal_charged_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        module: &str,
        record: &str,
    ) -> Result<FiscalCharged> {
        Ok(fiscal::charged(client, scope, company_id, module, record).await?)
    }

    /// The authorized references of a module's requested posted documents.
    pub async fn fiscal_references_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        module: &str,
        records: &[String],
    ) -> Result<Vec<FiscalReference>> {
        Ok(fiscal::references(client, scope, company_id, module, records).await?)
    }

    /// The newest posted records a fiscal document can be made for, each
    /// under the module that posted it, at most `limit` a module.
    pub async fn fiscal_sources_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        limit: i64,
    ) -> Result<Vec<(&'static str, FiscalChoice)>> {
        Ok(fiscal::recent(client, scope, company_id, limit).await?)
    }

    /// Where the fiscal documents of `module`'s records stand
    /// (`FISCAL_DOCUMENTS`), on the connection handed in, for that module's
    /// own list and page. The issuing module authorizes the person with its
    /// own view capability; nothing when it is not mounted.
    pub async fn fiscal_standing_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &Scope,
        company_id: i64,
        module: &str,
        records: &[String],
    ) -> Result<FiscalStandings> {
        Ok(fiscal::standing(client, scope, company_id, module, records).await?)
    }

    /// Validation URL for the valid fiscal document of a posted record.
    pub async fn fiscal_validation_url_on(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        settings: &bilibi_settings::Settings,
        scope: &Scope,
        company_id: i64,
        module: &str,
        record: &str,
    ) -> Result<Option<String>> {
        Ok(fiscal::validation_url(client, settings, scope, company_id, module, record).await?)
    }
}
