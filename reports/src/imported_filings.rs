//! Imported SST and payroll schedules as a conversion report counts and lists
//! them: what the source system reports, and whether an accountant has checked
//! the acknowledgement.
use serde_json::Value;

/// An imported SST or payroll schedule as a conversion review shows it.
pub(crate) struct Filing {
    pub kind: String,
    pub id: i64,
    pub source_reference: String,
    pub source_system: String,
    pub period_start: String,
    pub period_end: String,
    pub verified: bool,
}

impl Filing {
    /// What the source system says happened.
    pub fn status(&self) -> &'static str {
        if self.kind == "sst" {
            "filed"
        } else {
            "remitted"
        }
    }

    pub fn area(&self) -> &'static str {
        if self.kind == "sst" {
            "tax"
        } else {
            "payroll"
        }
    }
}

/// The current imported SST and payroll schedules in a report's retained
/// `sources`. A status is verified only by an acknowledgement check; a
/// withdrawn or replaced schedule no longer counts.
pub(crate) fn read(sources: &serde_json::Map<String, Value>) -> Vec<Filing> {
    let rows = |dataset: &str| {
        sources
            .get("reports")
            .and_then(|reports| reports[dataset]["rows"].as_array())
            .into_iter()
            .flatten()
    };
    let schedules = |dataset| {
        rows(dataset)
            .filter_map(|row| row["schedule_id"].as_i64())
            .collect::<std::collections::HashSet<_>>()
    };
    let corrected = schedules("source_period_correction");
    let checked = schedules("source_period_acknowledgement");
    rows("source_period")
        .filter_map(|row| {
            let kind = row["kind"].as_str()?;
            let id = row["id"].as_i64()?;
            if !matches!(kind, "sst" | "payroll") || corrected.contains(&id) {
                return None;
            }
            let text = |key: &str| row[key].as_str().unwrap_or("").to_owned();
            Some(Filing {
                kind: kind.into(),
                id,
                source_reference: text("source_reference"),
                source_system: text("source_system"),
                period_start: text("period_start"),
                period_end: text("period_end"),
                verified: checked.contains(&id),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_an_acknowledgement_check_verifies_a_current_imported_status() {
        let schedule = |id: i64, kind: &str| json!({"id":id,"kind":kind});
        let sources = json!({"reports":{
            "source_period":{"rows":[schedule(1,"sst"),schedule(2,"payroll"),schedule(3,"sst"),schedule(4,"comparative")]},
            "source_period_correction":{"rows":[{"schedule_id":3}]},
            "source_period_acknowledgement":{"rows":[{"schedule_id":2}]},
        }});
        let filings: Vec<_> = read(sources.as_object().unwrap())
            .into_iter()
            .map(|f| (f.id, f.verified))
            .collect();
        assert_eq!(filings, [(1, false), (2, true)]);
    }
}
