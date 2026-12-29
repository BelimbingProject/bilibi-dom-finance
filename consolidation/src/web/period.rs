//! Month pair for the eliminations list and the intercompany check.
//! The shared period filter picks inclusive days. These pages keep whole
//! months: the month of the first day through the month of the last day.
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{filter::Outcome, Clock, Period, PeriodFilter, Preset};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::Value;
use std::collections::HashMap;

use crate::elimination_types::{month_start, parse_period, period_key};

pub(super) const ELIMINATIONS: &str = "eliminations-period";
pub(super) const INTERCOMPANY: &str = "intercompany-period";

/// The applied month pair and the shared control that edits it.
#[derive(Clone)]
pub(super) struct MonthFilter {
    pub filter: PeriodFilter,
    clock: Clock,
    applied: Period,
    /// The address the control was read from. A preset is read again when the
    /// company day changes; a custom range keeps the days the person applied.
    query: HashMap<String, String>,
    clock_set: bool,
}

impl MonthFilter {
    pub(super) fn new(id: &str, query: &HashMap<String, String>) -> Self {
        // company-day: a placeholder; sync sets the company or tenant clock.
        let today = jiff::Timestamp::now()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date();
        let clock = Clock {
            timezone: "Etc/UTC".into(),
            today,
        };
        let applied = widen(read_period(query, today));
        Self {
            filter: PeriodFilter::new(id, applied, &clock),
            clock,
            applied,
            query: query.clone(),
            clock_set: false,
        }
    }

    /// The company (or tenant) day the presets are read against.
    pub(super) async fn sync(&mut self, db: &Db, scope: &Scope) -> Result<()> {
        let client = db.get().await?;
        let company = scope.current_company();
        let zone = bilibi_datetime::company_zone(&**client, scope, company).await?;
        let today = jiff::Timestamp::now().to_zoned(zone.clone()).date();
        let clock = Clock {
            timezone: zone
                .iana_name()
                .unwrap_or(bilibi_datetime::DEFAULT_TIMEZONE)
                .to_owned(),
            today,
        };
        if !self.clock_set {
            self.applied = widen(read_period(&self.query, today));
            self.clock_set = true;
        } else if !self.filter.is_open() && self.applied.preset != Preset::Custom {
            self.applied = widen(Period::parse(
                |key| (key == "period").then(|| self.applied.preset.as_str().to_owned()),
                today,
            ));
        }
        self.clock = clock;
        self.filter.set(self.applied, &self.clock);
        Ok(())
    }

    pub(super) fn on_params(&mut self, query: &HashMap<String, String>) {
        self.query.clone_from(query);
        // company-day: self.clock holds the company or tenant day set by sync().
        self.applied = widen(read_period(&self.query, self.clock.today));
        self.filter.set(self.applied, &self.clock);
    }

    /// `true` when the event belonged to this control.
    pub(super) fn consume(&mut self, payload: &Value) -> Result<bool> {
        let kind = payload.get("type").and_then(Value::as_str).unwrap_or("");
        match self
            .filter
            .event_checked(kind, payload, &self.clock)
            .map_err(Error::refused)?
        {
            None => Ok(false),
            Some(Outcome::Update) => Ok(true),
            Some(Outcome::Applied(period)) => {
                self.applied = widen(period);
                self.filter.set(self.applied, &self.clock);
                for (key, value) in self.applied.params() {
                    self.query.insert(key.to_owned(), value);
                }
                Ok(true)
            }
        }
    }

    /// First and last month, `YYYY-MM`.
    pub(super) fn months(&self) -> (String, String) {
        (period_key(self.applied.from), period_key(self.applied.to))
    }

    pub(super) fn address(&self) -> HashMap<String, String> {
        self.applied
            .params()
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect()
    }
}

/// The months a download or a fresh page reads from the address.
pub(super) async fn months_from_query(
    db: &Db,
    scope: &Scope,
    query: &HashMap<String, String>,
) -> Result<(String, String)> {
    let mut filter = MonthFilter::new(INTERCOMPANY, query);
    filter.sync(db, scope).await?;
    Ok(filter.months())
}

/// A named preset, a closed from/to pair, or one `YYYY-MM` month. Anything
/// else is the shared default, the last 30 days.
fn read_period(query: &HashMap<String, String>, today: Date) -> Period {
    let named = query.get("period").and_then(|value| {
        Preset::ALL
            .iter()
            .find(|(_, preset)| preset.as_str() == value)
            .map(|(_, preset)| *preset)
    });
    if named.is_some() {
        return Period::parse(|key| query.get(key).cloned(), today);
    }
    if let (Some(from), Some(to)) = (
        query
            .get("from")
            .and_then(|value| value.parse::<Date>().ok()),
        query.get("to").and_then(|value| value.parse::<Date>().ok()),
    ) {
        if from <= to {
            return Period {
                preset: Preset::Custom,
                from,
                to,
            };
        }
    }
    if let Some(month) = query.get("period").and_then(|value| parse_period(value)) {
        let from = month_start(month);
        return Period {
            preset: Preset::Custom,
            from,
            to: from.last_of_month(),
        };
    }
    Period::parse(|_| None, today)
}

/// Whole months covering the selected days. A preset keeps its name.
fn widen(period: Period) -> Period {
    Period {
        preset: period.preset,
        from: month_start(period.from),
        to: month_start(period.to).last_of_month(),
    }
}
