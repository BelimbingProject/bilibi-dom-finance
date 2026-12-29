//! The retain-until a source document gets (Bilimbi `Attachments.Retention`):
//! the company's retention years after the end of the financial year its
//! record falls in, at the end of that day in UTC.
use jiff::{
    civil::{Date, DateTime},
    tz::TimeZone,
    Span, Timestamp,
};

/// The years a company keeps source documents until it sets its own; the
/// migration's trigger uses the same number.
pub const DEFAULT_YEARS: i32 = 7;

impl crate::Attachments {
    /// Keep the calendar fallback for a date no opened year covers.
    pub(crate) async fn financial_year_end(
        &self,
        client: &dyn bilibi_agent_api::OperationClient,
        scope: &bilibi_tenancy::Scope,
        company_id: i64,
        date: Date,
    ) -> crate::Result<Date> {
        use bilibi_finance_ledger::LedgerError;
        let years = self
            .ledger
            .list_fiscal_years_on(client, scope, company_id)
            .await
            .map_err(|error| match error {
                LedgerError::Unauthorized => crate::AttachmentError::Unauthorized,
                LedgerError::CompanyNotFound => crate::AttachmentError::CompanyNotFound,
                LedgerError::Failed(e) => crate::refusal_of(e),
                _ => crate::AttachmentError::Failed(bilibi_database::Error::Internal),
            })?;
        Ok(years
            .iter()
            .find(|year| year.start_date <= date && date <= year.end_date)
            .map_or_else(|| Date::constant(date.year(), 12, 31), |year| year.end_date))
    }
}

/// The end of the day `years` after `year_end`, in UTC.
pub(crate) fn until(year_end: Date, years: i32) -> Timestamp {
    let shifted = year_end
        .checked_add(Span::new().years(i64::from(years)))
        .unwrap_or(year_end);
    end_of_day(shifted)
}

/// The last instant of `date` in UTC, at the microsecond Base Artifacts stores.
pub(crate) fn end_of_day(date: Date) -> Timestamp {
    DateTime::from(date)
        .with()
        .hour(23)
        .minute(59)
        .second(59)
        .subsec_nanosecond(999_999_000)
        .build()
        .ok()
        .and_then(|moment| moment.to_zoned(TimeZone::UTC).ok())
        .map_or(Timestamp::MAX, |zoned| zoned.timestamp())
}
