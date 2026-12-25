//! Shared notice and one-click action when a company's follow-on fiscal year
//! is not open yet: shown within [`NEXT_YEAR_LEAD_DAYS`] of the latest year's
//! end date (and after it until opened), with a one-click button for staff
//! holding [`MANAGE_PERIODS`] and named holders to ask otherwise.
use crate::{LedgerError, NewFiscalYear, PeriodStatus, MANAGE_PERIODS};
use askama::Template;
use bilibi_agent_api::{
    page::{Call, PageContracts},
    Error as ContractError, OperationClient,
};
use bilibi_database::{Db, Error};
use bilibi_party_ids::OrganisationId;
use bilibi_principal_directory::{PrincipalDirectory, PrincipalKind, PrincipalRef, Query};
use bilibi_tenancy::{Authentication, Scope};
use bilibi_ui::{Alert, Button, ButtonVariant, Cluster, Html, StatusKind};
use jiff::{civil::Date, ToSpan};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, RwLock};
use tokio_postgres::Client;

/// Days before the latest fiscal year ends when posting pages begin warning
/// that the follow-on year is not open yet.
pub const NEXT_YEAR_LEAD_DAYS: i64 = 30;
/// Live-page event that opens the follow-on fiscal year in one click.
pub const OPEN_NEXT_YEAR_EVENT: &str = "open_next_year";
/// Read contract returning [`NextYearNotice`] for `finance.ledger.view` callers.
pub const YEAR_READINESS_CONTRACT: &str = "finance.ledger.fiscal_year.readiness";
const OPEN_YEAR_CONTRACT: &str = "finance.ledger.fiscal_year.open";

#[derive(Clone)]
struct Bound {
    authentication: Arc<Authentication>,
    directory: Arc<PrincipalDirectory>,
}

static BOUND: RwLock<Option<Bound>> = RwLock::new(None);

pub(crate) fn bind(
    authentication: Arc<Authentication>,
    directory: Arc<PrincipalDirectory>,
) -> bilibi_module_registry::Result<()> {
    let mut guard = BOUND
        .write()
        .map_err(|_| bilibi_module_registry::RegistryError::Service("poisoned".into()))?;
    *guard = Some(Bound {
        authentication,
        directory,
    });
    Ok(())
}

fn bound() -> Option<Bound> {
    BOUND.read().ok().and_then(|guard| guard.clone())
}

#[derive(Template)]
#[template(source = "<span>{{ text }}</span>", ext = "html")]
struct Span<'a> {
    text: &'a str,
}

fn render_html(template: impl Template) -> bilibi_database::Result<Html> {
    Html::render(&template).map_err(|_| Error::Internal)
}

/// Actionable readiness facts when a company's next fiscal year is not open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextYearNotice {
    pub company_id: i64,
    pub current_end_date: String,
    pub start_date: String,
    pub end_date: String,
    /// Full months range, such as `"January to December 2027"`.
    pub label: String,
    /// `"2027"` for a calendar year, else `label`.
    pub short_label: String,
    /// Display date when postings into the next year begin, such as `"1 Jan 2027"`.
    pub starts_display: String,
    /// Whether the viewer holds `finance.ledger.periods.manage` for this company.
    pub can_open: bool,
    /// Who to ask when `!can_open` (empty when `can_open`).
    pub ask: String,
}

impl NextYearNotice {
    /// Renders the shared warning alert with either the one-click open button
    /// or the named person(s) who can open the fiscal year.
    pub fn render(&self, id: &str, company_name: Option<&str>) -> bilibi_database::Result<Html> {
        let sentence = match company_name.map(str::trim).filter(|name| !name.is_empty()) {
            Some(name) => format!(
                "For {name}, fiscal year {} is not open for postings from {}.",
                self.label, self.starts_display
            ),
            None => format!(
                "Fiscal year {} is not open for postings from {}.",
                self.label, self.starts_display
            ),
        };
        let mut parts = vec![render_html(Span { text: &sentence })?];
        if self.can_open {
            let button_id = format!("{id}-open");
            let key = format!("{}:{}", self.company_id, self.start_date);
            let button_text = if self.short_label == self.label {
                "Open next fiscal year".to_owned()
            } else {
                format!("Open {} fiscal year", self.short_label)
            };
            parts.push(render_html(Button {
                id: &button_id,
                button_type: "button",
                event: OPEN_NEXT_YEAR_EVENT,
                data_key: &key,
                variant: ButtonVariant::Primary,
                working: "Opening…",
                body: Html::text(&button_text),
                ..Button::default()
            })?);
        } else {
            let who = if self.ask.trim().is_empty() {
                "your administrator"
            } else {
                self.ask.trim()
            };
            parts.push(render_html(Span {
                text: &format!("Ask {who} to open that fiscal year."),
            })?);
        }
        render_html(Alert {
            kind: StatusKind::Warning,
            id,
            class: "",
            body: render_html(Cluster { parts })?,
        })
    }
}

async fn who_can_open(
    client: &dyn OperationClient,
    sql: &Client,
    scope: &Scope,
    company_id: i64,
) -> String {
    let Some(services) = bound() else {
        return "your administrator".to_owned();
    };
    let holders = bilibi_authz::holder_page(sql, scope, 0, MANAGE_PERIODS, 25)
        .await
        .unwrap_or_default();
    let candidates: Vec<i64> = holders
        .into_iter()
        .filter(|id| *id != scope.user())
        .collect();
    if candidates.is_empty() {
        return "your administrator".to_owned();
    }
    let staff = services
        .authentication
        .live_staff(client, scope, &candidates)
        .await
        .unwrap_or_default();
    let mut eligible = Vec::new();
    for account in staff {
        if bilibi_authz::effective_capabilities_in_company(sql, scope, account, Some(company_id))
            .await
            .is_ok_and(|eff| eff.allowed.contains(MANAGE_PERIODS))
        {
            eligible.push(account);
        }
    }
    let refs: Vec<PrincipalRef> = eligible
        .into_iter()
        .filter_map(|id| PrincipalRef::new(PrincipalKind::User, id).ok())
        .collect();
    if refs.is_empty() {
        return "your administrator".to_owned();
    }
    let names: Vec<String> = services
        .directory
        .rank(sql, scope, &refs, &Query::default())
        .await
        .map(|ranked| ranked.named.into_iter().map(|named| named.name).collect())
        .unwrap_or_default();
    match names.as_slice() {
        [] => "your administrator".to_owned(),
        [one] => one.clone(),
        [first, second] => format!("{first} or {second}"),
        [first, second, third] => format!("{first}, {second} or {third}"),
        [first, second, rest @ ..] => {
            let more = rest.len();
            format!(
                "{first}, {second} or {more} {}",
                if more == 1 { "other" } else { "others" }
            )
        }
    }
}

pub(crate) async fn compute(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    as_of: Option<Date>,
    require_period: bool,
    authority: &str,
) -> crate::Result<Option<NextYearNotice>> {
    if !authority.starts_with("finance.") {
        return Err(LedgerError::InvalidOption);
    }
    crate::agent_operations::authorize_on(client, scope, company_id, authority).await?;
    let tenant = scope.tenant();
    if crate::books::find(client, tenant, company_id)
        .await?
        .is_none()
    {
        return Ok(None);
    }
    let sql = client.sql_client().await?;
    if bilibi_company::require_writable(sql, scope, company_id, false)
        .await
        .is_err()
    {
        return Ok(None);
    }
    let controlled = crate::bookkeeping::controlled(client, tenant, company_id).await?;
    if !controlled && !require_period {
        return Ok(None);
    }
    let state = crate::periods::state(client, tenant, company_id).await?;
    let Some(latest) = state.years.last() else {
        return Ok(None);
    };
    let today = match as_of {
        Some(day) => day,
        None => {
            let org = OrganisationId::new(company_id).ok();
            bilibi_datetime::company_today(sql, scope, org).await?
        }
    };
    let due_soon = latest
        .end_date
        .checked_sub(NEXT_YEAR_LEAD_DAYS.days())
        .is_ok_and(|warn_from| today >= warn_from);
    let no_open_period = !state.periods().any(|p| p.status == PeriodStatus::Open);
    if !due_soon && !no_open_period {
        return Ok(None);
    }
    let Ok((next_start, next_end)) =
        crate::periods::validate_year(Some(latest), &NewFiscalYear::default())
    else {
        return Ok(None);
    };
    let label = crate::dates::months(next_start, next_end);
    let short_label = if next_start.month() == 1
        && next_start.day() == 1
        && next_end.month() == 12
        && next_end.day() == 31
        && next_start.year() == next_end.year()
    {
        next_start.year().to_string()
    } else {
        label.clone()
    };
    let starts_display = crate::dates::display(next_start);
    let can_open = bilibi_authz::effective_grants_in_company(sql, scope, Some(company_id))
        .await?
        .allowed
        .contains(MANAGE_PERIODS);
    let ask = if can_open {
        String::new()
    } else {
        who_can_open(client, sql, scope, company_id).await
    };
    Ok(Some(NextYearNotice {
        company_id,
        current_end_date: latest.end_date.to_string(),
        start_date: next_start.to_string(),
        end_date: next_end.to_string(),
        label,
        short_label,
        starts_display,
        can_open,
        ask,
    }))
}

impl crate::Ledger {
    /// Checks whether `company_id` needs its follow-on fiscal year opened soon
    /// (or already), authorized under any `finance.*` capability.
    pub async fn next_year_notice_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        as_of: Option<Date>,
        require_period: bool,
        authority: &str,
    ) -> crate::Result<Option<NextYearNotice>> {
        compute(client, scope, company_id, as_of, require_period, authority).await
    }
}

/// Reads the current company's [`NextYearNotice`] through [`YEAR_READINESS_CONTRACT`].
pub async fn read_next_year_notice(
    contracts: &PageContracts,
    db: &mut Db,
    scope: &Scope,
    require_period: bool,
) -> Option<NextYearNotice> {
    let company_id = scope.current_company()?.get();
    read_next_year_notice_in(contracts, db, scope, company_id, require_period).await
}

/// Reads a named company's [`NextYearNotice`] through [`YEAR_READINESS_CONTRACT`].
pub async fn read_next_year_notice_in(
    contracts: &PageContracts,
    db: &mut Db,
    scope: &Scope,
    company_id: i64,
    require_period: bool,
) -> Option<NextYearNotice> {
    let answer = contracts
        .read(
            db,
            scope,
            YEAR_READINESS_CONTRACT,
            &json!({"company_id": company_id, "require_period": require_period}),
        )
        .await
        .ok()?;
    serde_json::from_value(answer["result"]["next_fiscal_year"].clone())
        .ok()
        .flatten()
}

fn parse_target(payload: &Value) -> bilibi_database::Result<(i64, String)> {
    let raw = payload["key"].as_str().ok_or(Error::Invalid)?;
    let (company_raw, start_raw) = raw.split_once(':').ok_or(Error::Invalid)?;
    let company_id = company_raw
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or(Error::Invalid)?;
    let start_date: Date = start_raw.parse().map_err(|_| Error::Invalid)?;
    Ok((company_id, start_date.to_string()))
}

/// Commits [`OPEN_NEXT_YEAR_EVENT`] through `finance.ledger.fiscal_year.open`,
/// pinning `start_date` so a concurrent click never opens a second year ahead.
pub async fn open_next_year(
    contracts: &PageContracts,
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    service: &'static str,
    payload: &Value,
) -> bilibi_database::Result<(StatusKind, String)> {
    let (company_id, start_date) = parse_target(payload)?;
    let call = Call {
        scope,
        credential,
        service,
        event: OPEN_NEXT_YEAR_EVENT,
        contract: OPEN_YEAR_CONTRACT,
    };
    match contracts
        .submit(
            db,
            &call,
            json!({"company_id": company_id, "start_date": start_date}),
        )
        .await
    {
        Ok(answer) => {
            let record = &answer["result"]["record"];
            let message = match (record["start_date"].as_str(), record["end_date"].as_str()) {
                (Some(start), Some(end)) => {
                    format!(
                        "Fiscal year {} is open.",
                        crate::dates::months_text(start, end)
                    )
                }
                _ => "The fiscal year is open.".to_owned(),
            };
            Ok((StatusKind::Success, message))
        }
        Err(ContractError::Forbidden | ContractError::Backend(Error::Forbidden)) => {
            Ok((StatusKind::Error, bilibi_ui::forbidden("open fiscal years")))
        }
        Err(ContractError::Backend(
            error @ (Error::Unauthorized | Error::StepUpRequired { .. }),
        )) => Err(error),
        Err(ContractError::Backend(Error::Conflict)) => {
            Ok((StatusKind::Error, bilibi_ui::stale_record().into()))
        }
        Err(ContractError::InvalidInput(fields)) => {
            if fields.get("start_date").is_some_and(|messages| {
                messages
                    .iter()
                    .any(|m| m.contains("the day after the previous fiscal year ends"))
            }) {
                return Ok((
                    StatusKind::Info,
                    "That fiscal year is already open.".to_owned(),
                ));
            }
            let message = fields
                .get("base")
                .and_then(|messages| messages.first())
                .cloned()
                .unwrap_or_else(|| "Nothing was changed. Reload the page and try again.".into());
            Ok((StatusKind::Error, message))
        }
        Err(_) => Ok((
            StatusKind::Error,
            "Nothing was changed. Reload the page and try again.".into(),
        )),
    }
}
