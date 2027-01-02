//! Account entries drill-down view (`Bilimbi Reports.Web.AccountActivityLive`).
use super::figures::{amount, render as fig_render, row, table_keyed, text, EntryLink};
use super::{Pages, PATH};
use crate::AccountActivity;
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{Clock, DisplayContext, FinancialYears, Format, Period, Precision};
use bilibi_finance_ledger::People;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Alert, Button, Card, Choice, EmptyState, FilterToolbar, FlashMap, Html, ListColumns,
    ListState, StatItem, StatStrip, StatusKind, ToolbarControl,
};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Template)]
#[template(path = "posted.html")]
struct Posted<'a> {
    id: &'a str,
    instant: bilibi_ui::flex_table::Instant,
    by: &'a str,
    compact: bool,
}

/// Entry description in the account activity table: plain on desktop (where
/// Entry and Date sit in their own columns), and stacked above muted `#N · date`
/// as a single 44 px link on phones.
#[derive(Template)]
#[template(
    source = r#"{% if let Some(id) = link_id %}<a href="/finance/ledger/journals/entry-{{ id }}" class="text-ink hover:text-link hover:underline"><span class="line-clamp-2">{{ description }}</span><span class="sm:hidden block text-xs font-normal tabular-nums text-ink-muted">#{{ number }} · {{ date }}</span></a>{% else %}<span class="line-clamp-2">{{ description }}</span><span class="sm:hidden block text-xs font-normal tabular-nums text-ink-muted">#{{ number }} · {{ date }}</span>{% endif %}"#,
    ext = "html"
)]
struct ActivityDesc<'a> {
    link_id: Option<i64>,
    number: i64,
    date: &'a str,
    description: &'a str,
}

pub(super) fn window(a: &AccountActivity) -> String {
    match (a.from, a.to) {
        (None, None) => "All entries".into(),
        (None, Some(to)) => format!("Up to {}", bilibi_finance_ledger::dates::display(to)),
        (Some(from), None) => format!("From {}", bilibi_finance_ledger::dates::display(from)),
        (Some(from), Some(to)) => format!(
            "{} – {}",
            bilibi_finance_ledger::dates::display(from),
            bilibi_finance_ledger::dates::display(to)
        ),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn activity(
    a: &AccountActivity,
    columns: &mut HashMap<String, ListColumns>,
    list: &ListState,
    query: &HashMap<String, String>,
    display: &DisplayContext,
    names: &People,
    cross_company: Option<&str>,
) -> Result<Vec<Html>> {
    let units = a.minor_units;
    let totals = fig_render(StatStrip {
        id: "activity-totals",
        title: "Totals",
        href: "",
        items: vec![
            StatItem::number("Debits", amount(a.debits, units)).detail(&a.currency_code),
            StatItem::number("Credits", amount(a.credits, units)).detail(&a.currency_code),
            StatItem::number("Net", amount(a.debits - a.credits, units))
                .detail(&a.currency_code)
                .hint("Debits less credits"),
        ],
    })?;
    let compact = columns
        .get("activity-entries")
        .is_some_and(|c| c.mode() == bilibi_ui::RowMode::Compact);
    let mut rows = Vec::new();
    for own in &a.entries {
        let e = &own.entry;
        let mut desc = e.description.clone();
        if e.reverses_entry_id.is_some() {
            desc.push_str(" · reversal");
        }
        if e.reversed_by_entry_id.is_some() {
            desc.push_str(" · reversed");
        }
        let instant = display.render(e.posted_at, Format::DateTime, Precision::Minute);
        let posted = fig_render(Posted {
            id: &format!("activity-entry-{}-posted", e.id),
            instant: bilibi_ui::flex_table::Instant::new(
                &instant.iso,
                &instant.text,
                &instant.company,
                &instant.utc,
                instant.mode.as_str(),
            ),
            by: &names.who(Some(e.posted_by_user_id), e.posted_by_impersonator_id),
            compact,
        })?;
        let entry = match cross_company {
            Some(_) => text(
                &format!("activity-entry-{}-number", e.id),
                &e.entry_number.to_string(),
                false,
            )?,
            None => fig_render(EntryLink {
                id: e.id,
                number: e.entry_number,
            })?,
        };
        let date_text = bilibi_finance_ledger::dates::display(e.entry_date);
        let desc_cell = fig_render(ActivityDesc {
            link_id: cross_company.is_none().then_some(e.id),
            number: e.entry_number,
            date: &date_text,
            description: &desc,
        })?;
        rows.push(
            row(&format!("activity-entry-{}", e.id))
                .slot("entry", entry)
                .slot("date", Html::text(&date_text))
                .slot("description", desc_cell)
                .slot(
                    "reference",
                    Html::text(e.reference.as_deref().unwrap_or("")),
                )
                .slot(
                    "debit",
                    if own.debit.is_zero() {
                        Html::EMPTY
                    } else {
                        text("", &amount(own.debit, units), false)?
                    },
                )
                .slot(
                    "credit",
                    if own.credit.is_zero() {
                        Html::EMPTY
                    } else {
                        text("", &amount(own.credit, units), false)?
                    },
                )
                .slot("posted", posted),
        );
    }
    let labels = [
        ("entry", "Entry"),
        ("date", "Date"),
        ("description", "Description"),
        ("reference", "Reference"),
        ("debit", "Debit"),
        ("credit", "Credit"),
        ("posted", "Posted"),
    ]
    .map(|(k, v)| (k.into(), v.into()));
    let t = table_keyed(
        "activity-entries",
        None,
        &labels,
        rows,
        "Entries",
        Some(EmptyState::missing(
            "No entries",
            "No entry in this window posts to this account.",
        )),
        columns,
        list,
        &["description", "debit", "credit"],
    )?;
    let mut parts = Vec::new();
    if let Some(name) = cross_company {
        parts.push(fig_render(Alert {
            id: "activity-other-company",
            kind: StatusKind::Info,
            body: Html::text(&format!(
                "These entries belong to {name}. Choose it in the top bar to open an entry."
            )),
            ..Alert::default()
        })?);
    }
    parts.push(totals);
    parts.push(fig_render(Card {
        id: "activity-entries-card",
        inner_class: "p-0",
        body: t,
        ..Card::default()
    })?);
    if a.more {
        if let Some(last) = a.entries.last() {
            let mut q = HashMap::from([
                ("through".into(), a.through_entry_number.to_string()),
                ("after_date".into(), last.entry.entry_date.to_string()),
                ("after_id".into(), last.entry.id.to_string()),
            ]);
            if let Some(d) = a.from {
                q.insert("from".into(), d.to_string());
            }
            if let Some(d) = a.to {
                q.insert("to".into(), d.to_string());
            }
            if query.get("closing").is_some_and(|v| v == "excluded") {
                q.insert("closing".into(), "excluded".into());
            }
            if let Some(company) = query.get("company") {
                q.insert("company".into(), company.clone());
            }
            bilibi_finance_ledger::DimensionControls::keep_drill_keys(query, &mut q);
            parts.push(fig_render(Button {
                id: "activity-next",
                href: &params::address(&format!("{PATH}/accounts/{}", a.account.id), &q),
                body: Html::text("Next entries"),
                ..Button::default()
            })?);
        }
    }
    Ok(parts)
}

pub(super) async fn financial_years(
    pages: &Pages,
    db: &mut Db,
    scope: &Scope,
    today: jiff::civil::Date,
    company: i64,
) -> Result<Option<FinancialYears>> {
    let mut after: Option<String> = None;
    let mut previous: Option<(jiff::civil::Date, jiff::civil::Date)> = None;
    loop {
        let mut input = serde_json::json!({"company_id": company, "page_size": 100});
        if let Some(cursor) = &after {
            input["after_start_date"] = cursor.clone().into();
        }
        let page = match pages
            .contracts
            .read(db, scope, "finance.ledger.fiscal_year.list", &input)
            .await
        {
            Ok(page) => page,
            Err(
                bilibi_agent_api::Error::Forbidden
                | bilibi_agent_api::Error::Backend(Error::Forbidden),
            ) => return Ok(None),
            Err(_) => return Err(Error::Internal),
        };
        let records = page["result"]["records"]
            .as_array()
            .ok_or(Error::Internal)?;
        for row in records {
            let start = row["start_date"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or(Error::Internal)?;
            let end: jiff::civil::Date = row["end_date"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or(Error::Internal)?;
            if start <= today && today <= end {
                let next_start = end.tomorrow().map_err(|_| Error::Internal)?;
                let years = match previous {
                    Some((prior_start, prior_end)) if prior_end.tomorrow().ok() == Some(start) => {
                        FinancialYears::new(prior_start, start, next_start)
                    }
                    _ => FinancialYears::current(start, next_start),
                };
                return years.map(Some).map_err(|_| Error::Internal);
            }
            previous = Some((start, end));
        }
        after = page["result"]["next_after_start_date"]
            .as_str()
            .map(str::to_owned);
        if after.is_none() {
            return Ok(None);
        }
    }
}

pub(super) async fn display(
    pages: &Pages,
    db: &Db,
    scope: &Scope,
    company: i64,
) -> Result<DisplayContext> {
    let client = db.get().await?;
    let locale = pages.locales.resolve(&**client, scope, None).await?.locale;
    let target = bilibi_party_ids::OrganisationId::new(company).ok();
    pages
        .display
        .display(&**client, scope, target, locale)
        .await
}

pub(super) async fn default_custom_period(
    pages: &Pages,
    db: &mut Db,
    scope: &Scope,
    query: &mut HashMap<String, String>,
) -> Result<()> {
    if ["period", "from", "to"]
        .iter()
        .any(|key| query.contains_key(*key))
    {
        return Ok(());
    }
    let book = pages
        .contracts
        .read(
            db,
            scope,
            "finance.ledger.book.get",
            &serde_json::json!({"company_id": company(scope)?}),
        )
        .await
        .map_err(|_| Error::Internal)?;
    if let Some(date) = book["result"]["latest_entry_date"]
        .as_str()
        .and_then(|s| s.parse::<jiff::civil::Date>().ok())
    {
        query.insert("period".into(), "custom".into());
        query.insert("from".into(), date.first_of_month().to_string());
        query.insert("to".into(), date.last_of_month().to_string());
    }
    Ok(())
}

pub(super) fn period_event(kind: &str) -> bool {
    matches!(
        kind.split_once(':').map(|(name, _)| name).unwrap_or(kind),
        "period_select" | "period_apply" | "period_cancel"
    )
}

pub(super) fn period(
    query: &HashMap<String, String>,
    clock: &Clock,
    years: Option<FinancialYears>,
) -> Period {
    Period::parse_with_financial_years(
        |k| {
            query
                .get(k)
                .cloned()
                .or_else(|| (k == "period").then(|| "this_month".into()))
        },
        clock.today,
        years,
    )
}

// The browser may dismiss an older success while a refusal is in flight.
pub(crate) fn clear_flash(flash: &mut Option<(StatusKind, String)>, value: &Value) {
    if flash
        .as_ref()
        .is_some_and(|(kind, _)| value["key"].as_str() == Some(kind.name()))
    {
        *flash = None;
    }
}

pub(crate) fn company(scope: &Scope) -> Result<i64> {
    scope
        .current_company()
        .map(|id| id.get())
        .ok_or(Error::Forbidden)
}

pub(crate) fn render(template: impl Template) -> Result<Html> {
    Html::render(&template).map_err(|_| Error::Internal)
}

/// The page error a Reports facade refusal becomes.
pub(super) fn page_error(error: crate::ReportsError) -> Error {
    match error {
        crate::ReportsError::Failed(error) => error,
        crate::ReportsError::Unauthorized => Error::Forbidden,
        crate::ReportsError::CompanyNotFound => Error::NotFound,
        _ => Error::Internal,
    }
}

pub(super) fn compare_toolbar(view: &str, selected: &str) -> Result<Html> {
    let mut choices = vec![
        Choice::new("Same dates last year", "year"),
        Choice::new("Previous period", "previous"),
    ];
    if view != "overview" {
        choices.push(Choice::new("No comparison", "none"));
    }
    let mut toolbar = FilterToolbar::new(
        "report-comparison",
        vec![ToolbarControl::select(
            "report-comparison-choice",
            "compare",
            "Compare with",
            selected,
            choices,
        )],
    );
    toolbar.event = "compare";
    render(toolbar)
}

#[derive(Template)]
#[template(path = "page.html")]
pub(super) struct PageView<'a> {
    pub(super) id: &'a str,
    pub(super) before: Vec<Html>,
    pub(super) after: Vec<Html>,
    pub(super) filter: Option<Html>,
    pub(super) compare: Option<Html>,
    pub(super) timezone_request: &'a str,
    pub(super) flash: FlashMap<'a>,
}
