//! Asset depreciation worksheet: periods across (monthly up to 12 periods, or
//! yearly with per-year monthly tabs beyond that) using the shared read-only
//! `bilibi_ui::Worksheet`, telling live posted, reversed and projected periods
//! apart with right-aligned money columns.
use super::*;
use crate::{AssetDetail, ScheduleRow};
use bilibi_finance_ledger::{MinorUnits, Money};
use bilibi_ui::{Card, SectionHeading, Tab, Tabs, Worksheet, WorksheetColumn, WorksheetRow};
use jiff::civil::Date;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Template)]
#[template(
    source = r#"<p class="mt-2 text-xs text-ink-muted">{{ text }}</p>"#,
    ext = "html"
)]
struct QuietNote<'a> {
    text: &'a str,
}

fn short_month(date: Date) -> String {
    let name = match date.month() {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "",
    };
    format!("{name} {}", date.year())
}

fn right_col(key: impl Into<String>, label: impl Into<String>) -> WorksheetColumn {
    let mut col = WorksheetColumn::text(key, label).width("w-28");
    col.align_right = true;
    col
}

fn fnv_update(hash: &mut u64, text: &str) {
    for &b in text.as_bytes() {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    *hash ^= 0xff;
    *hash = hash.wrapping_mul(0x1000_0000_01b3);
}

struct PeriodSummary {
    period: Date,
    has_live: bool,
    has_reversed: bool,
    posted: Option<Money>,
    projected: Option<Money>,
    accumulated: Option<Money>,
    carrying: Option<Money>,
}

fn summarize_periods(d: &AssetDetail) -> Vec<PeriodSummary> {
    let mut all_periods: BTreeSet<Date> = d.schedule.iter().map(|r| r.period).collect();
    for c in &d.charges {
        all_periods.insert(c.period);
    }
    let schedule_by_period: BTreeMap<Date, &ScheduleRow> =
        d.schedule.iter().map(|r| (r.period, r)).collect();
    let last_live_period = d
        .charges
        .iter()
        .filter(|c| c.reversal.is_none())
        .map(|c| c.period)
        .max();

    all_periods
        .into_iter()
        .map(|period| {
            let sched = schedule_by_period.get(&period).copied();
            let mut live_sum = Money::ZERO;
            let mut has_live = false;
            let mut has_reversed = false;
            for c in d.charges.iter().filter(|c| c.period == period) {
                if c.reversal.is_none() {
                    has_live = true;
                    live_sum = live_sum + c.amount;
                } else {
                    has_reversed = true;
                }
            }
            let posted = has_live.then_some(live_sum);
            let projected = if has_live || last_live_period.is_some_and(|last| period <= last) {
                None
            } else {
                sched.map(|s| s.amount)
            };
            PeriodSummary {
                period,
                has_live,
                has_reversed,
                posted,
                projected,
                accumulated: sched.map(|s| s.accumulated),
                carrying: sched.map(|s| s.carrying_value),
            }
        })
        .collect()
}

pub(super) fn render_card(
    d: &AssetDetail,
    units: Option<MinorUnits>,
    view: Option<&str>,
) -> Result<Html> {
    let periods = summarize_periods(d);
    let fmt = |v: Option<Money>| v.map_or_else(|| "—".to_owned(), |m| m.display(units));

    let years: Vec<i16> = periods
        .iter()
        .map(|p| p.period.year())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let multi_year = periods.len() > 12 && years.len() > 1;
    let selected_year = if multi_year {
        view.and_then(|v| v.parse::<i16>().ok())
            .filter(|y| years.contains(y))
    } else {
        None
    };

    let visible: Vec<&PeriodSummary> = periods
        .iter()
        .filter(|p| selected_year.is_none_or(|y| p.period.year() == y))
        .collect();
    let total_posted: Money = visible.iter().filter_map(|p| p.posted).sum();
    let total_projected: Money = visible.iter().filter_map(|p| p.projected).sum();

    let view_key = if multi_year && selected_year.is_none() {
        "by-year".to_owned()
    } else if let Some(y) = selected_year {
        y.to_string()
    } else {
        "months".to_owned()
    };

    // Worksheet's tbody is data-live-ignore, so key the container id by view
    // and rendered contents; tab switches and live post/reversal patches then
    // replace the whole table instead of updating only thead.
    let mut fp: u64 = 0xcbf2_9ce4_8422_2325;
    fnv_update(&mut fp, &d.asset.id.to_string());
    fnv_update(&mut fp, &view_key);

    let mut columns = vec![WorksheetColumn::text("line", "Line").width("w-36")];
    let mut status_row = WorksheetRow::new().cell("line", "Status");
    let mut posted_row = WorksheetRow::new().cell("line", "Posted");
    let mut projected_row = WorksheetRow::new().cell("line", "Projected");
    let mut accumulated_row = WorksheetRow::new().cell("line", "Accumulated");
    let mut carrying_row = WorksheetRow::new().cell("line", "Carrying value");

    if multi_year && selected_year.is_none() {
        for &year in &years {
            let key = format!("y{year}");
            let label = year.to_string();
            columns.push(right_col(&key, &label));
            let in_year: Vec<&PeriodSummary> =
                periods.iter().filter(|p| p.period.year() == year).collect();
            let live_count = in_year.iter().filter(|p| p.has_live).count();
            let rev_count = in_year
                .iter()
                .filter(|p| !p.has_live && p.has_reversed)
                .count();
            let status = if live_count == in_year.len() && live_count > 0 {
                "Posted"
            } else if live_count > 0 {
                "Partial"
            } else if rev_count > 0 {
                "Reversed"
            } else {
                "Projected"
            };
            let year_posted = fmt(in_year
                .iter()
                .any(|p| p.posted.is_some())
                .then(|| in_year.iter().filter_map(|p| p.posted).sum::<Money>()));
            let year_projected = fmt(in_year
                .iter()
                .any(|p| p.projected.is_some())
                .then(|| in_year.iter().filter_map(|p| p.projected).sum::<Money>()));
            let end_accumulated = fmt(in_year.iter().rev().find_map(|p| p.accumulated));
            let end_carrying = fmt(in_year.iter().rev().find_map(|p| p.carrying));

            for part in [
                key.as_str(),
                label.as_str(),
                status,
                year_posted.as_str(),
                year_projected.as_str(),
                end_accumulated.as_str(),
                end_carrying.as_str(),
            ] {
                fnv_update(&mut fp, part);
            }

            status_row = status_row.cell(&key, status);
            posted_row = posted_row.cell(&key, year_posted);
            projected_row = projected_row.cell(&key, year_projected);
            accumulated_row = accumulated_row.cell(&key, end_accumulated);
            carrying_row = carrying_row.cell(&key, end_carrying);
        }
    } else {
        for p in &visible {
            let key = format!("p_{}_{:02}", p.period.year(), p.period.month());
            let label = short_month(p.period);
            columns.push(right_col(&key, &label));
            let status = if p.has_live {
                "Posted"
            } else if p.has_reversed {
                "Reversed"
            } else {
                "Projected"
            };
            let posted = fmt(p.posted);
            let projected = fmt(p.projected);
            let accumulated = fmt(p.accumulated);
            let carrying = fmt(p.carrying);

            for part in [
                key.as_str(),
                label.as_str(),
                status,
                posted.as_str(),
                projected.as_str(),
                accumulated.as_str(),
                carrying.as_str(),
            ] {
                fnv_update(&mut fp, part);
            }

            status_row = status_row.cell(&key, status);
            posted_row = posted_row.cell(&key, posted);
            projected_row = projected_row.cell(&key, projected);
            accumulated_row = accumulated_row.cell(&key, accumulated);
            carrying_row = carrying_row.cell(&key, carrying);
        }
    }

    let total_posted_str = total_posted.display(units);
    let total_projected_str = total_projected.display(units);
    fnv_update(&mut fp, &total_posted_str);
    fnv_update(&mut fp, &total_projected_str);

    columns.push(right_col("total", "Total"));
    status_row = status_row.cell("total", "—");
    posted_row = posted_row.cell("total", total_posted_str);
    projected_row = projected_row.cell("total", total_projected_str);
    accumulated_row = accumulated_row.cell("total", "—");
    carrying_row = carrying_row.cell("total", "—");

    let mut body = render(SectionHeading {
        title: "Depreciation",
        id: "asset-schedule-heading",
        ..Default::default()
    })?;

    if multi_year {
        let base = format!("/finance/fixed-assets/register/{}", d.asset.id);
        let visible_years: Vec<i16> = if years.len() <= 8 {
            years.clone()
        } else {
            let mut pick: BTreeSet<i16> = years.iter().take(4).copied().collect();
            if let Some(y) = selected_year {
                pick.insert(y);
            }
            for c in &d.charges {
                pick.insert(c.period.year());
            }
            if let Some(&last) = years.last() {
                pick.insert(last);
            }
            pick.into_iter().collect()
        };
        let mut hrefs: Vec<(String, String, bool)> =
            vec![(base.clone(), "By year".into(), selected_year.is_none())];
        for y in visible_years {
            hrefs.push((
                format!("{base}?depreciation={y}"),
                y.to_string(),
                selected_year == Some(y),
            ));
        }
        let tabs: Vec<Tab<'_>> = hrefs
            .iter()
            .map(|(href, label, active)| Tab::patch(href, label, *active))
            .collect();
        body.push(&render(Tabs {
            id: "asset-depreciation-tabs",
            label: "Depreciation period view",
            class: "mb-2",
            tabs,
        })?);
    }

    let worksheet_id = format!("asset-schedule-{view_key}-{fp:016x}");
    let worksheet = Worksheet::new(
        worksheet_id,
        "",
        columns,
        vec![
            status_row,
            posted_row,
            projected_row,
            accumulated_row,
            carrying_row,
        ],
    )
    .readonly(true);
    body.push(&render(worksheet)?);

    if d.charges.is_empty() {
        body.push(&render(QuietNote {
            text: "No depreciation posted yet.",
        })?);
    }

    render(Card {
        id: "asset-depreciation-card",
        role: "region",
        labelledby: "asset-schedule-heading",
        body,
        ..Default::default()
    })
}
