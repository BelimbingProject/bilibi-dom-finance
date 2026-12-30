//! Starter charts: a template is data in `templates/*.json`, never a code
//! identifier. A person (or an agent) previews one and applies it to a company
//! whose chart is empty; the groups and accounts it creates are then the
//! company's own, with no link back, so editing a chart never reaches another
//! company that started from the same template, and a later template edit never
//! reaches a book. Applying never changes a chart that has accounts.
use crate::{
    accounts, saved_templates, AccountType, ChartTemplate, ChartTemplatePreview, ChartTemplateRow,
    ChartTemplateSection, LedgerError,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::Result;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

const FILES: [&str; 1] = [include_str!("../templates/my-small-business.json")];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    key: String,
    name: String,
    review: String,
    description: String,
    #[serde(default)]
    notes: Vec<String>,
    #[serde(default)]
    sections: Vec<Section>,
    /// Account roles modules wire their defaults from, by role name, as the
    /// code of the row that fills it.
    #[serde(default)]
    defaults: BTreeMap<String, String>,
    rows: Vec<Row>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Section {
    key: String,
    name: String,
    description: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    code: String,
    name: String,
    account_type: String,
    #[serde(default)]
    group: bool,
    parent: Option<String>,
    #[serde(default)]
    retained_earnings: bool,
    section: Option<String>,
}

/// Every template, parsed and checked once: parents come first, are groups of
/// the same type, codes are unique, at most one equity account is designated
/// for retained earnings, and a row of an optional section sits only under a
/// group of the same section or of none, so leaving the section out never
/// leaves a row without its group.
pub(crate) fn all() -> &'static [ChartTemplate] {
    static ALL: OnceLock<Vec<ChartTemplate>> = OnceLock::new();
    ALL.get_or_init(|| {
        FILES
            .iter()
            .map(|source| parse(source).unwrap_or_else(|why| panic!("starter chart: {why}")))
            .collect()
    })
}

pub(crate) fn find(key: &str) -> Option<&'static ChartTemplate> {
    all().iter().find(|template| template.key == key)
}

fn parse(source: &str) -> std::result::Result<ChartTemplate, String> {
    let file: File = serde_json::from_str(source).map_err(|e| e.to_string())?;
    let mut seen: BTreeMap<&str, (AccountType, bool, Option<&str>)> = BTreeMap::new();
    let mut section_keys = BTreeSet::new();
    for section in &file.sections {
        if !section_keys.insert(section.key.as_str()) {
            return Err(format!("section {}: key repeated", section.key));
        }
    }
    let mut retained = 0;
    let mut rows = Vec::with_capacity(file.rows.len());
    for row in &file.rows {
        let account_type = AccountType::parse(&row.account_type)
            .ok_or_else(|| format!("{}: unknown account type", row.code))?;
        let section = row.section.as_deref();
        if section.is_some_and(|key| !section_keys.contains(key)) {
            return Err(format!("{}: unknown section", row.code));
        }
        if seen
            .insert(&row.code, (account_type, row.group, section))
            .is_some()
        {
            return Err(format!("{}: code repeated", row.code));
        }
        if let Some(parent) = &row.parent {
            match seen.get(parent.as_str()) {
                Some((parent_type, true, parent_section))
                    if *parent_type == account_type
                        && (parent_section.is_none() || *parent_section == section) => {}
                _ => {
                    return Err(format!(
                        "{}: parent {parent} is not an earlier group of its type and section",
                        row.code
                    ));
                }
            }
        }
        if row.retained_earnings {
            if row.group || account_type != AccountType::Equity {
                return Err(format!(
                    "{}: retained earnings must be an equity account",
                    row.code
                ));
            }
            retained += 1;
        }
        rows.push(ChartTemplateRow {
            code: row.code.clone(),
            name: row.name.clone(),
            account_type,
            is_group: row.group,
            parent_code: row.parent.clone(),
            retained_earnings: row.retained_earnings,
            section: row.section.clone(),
        });
    }
    if retained > 1 {
        return Err("more than one retained earnings account".into());
    }
    for (role, code) in &file.defaults {
        if role.trim().is_empty() {
            return Err("a default has an empty role".into());
        }
        match rows.iter().find(|row| &row.code == code) {
            Some(row) if !row.is_group => {}
            Some(_) => return Err(format!("{role}: {code} is a group, not an account")),
            None => return Err(format!("{role}: {code} is not a row of the chart")),
        }
    }
    Ok(ChartTemplate {
        key: file.key,
        name: file.name,
        review: file.review,
        description: file.description,
        notes: file.notes,
        sections: file
            .sections
            .into_iter()
            .map(|section| ChartTemplateSection {
                key: section.key,
                name: section.name,
                description: section.description,
            })
            .collect(),
        defaults: file.defaults,
        rows,
    })
}

/// The rows a request creates: every row of no section, and every row of a
/// section it chose. A section the template does not have is refused.
pub(crate) fn select<'a>(
    template: &'a ChartTemplate,
    chosen: &[String],
) -> std::result::Result<Vec<&'a ChartTemplateRow>, LedgerError> {
    if chosen
        .iter()
        .any(|key| !template.sections.iter().any(|s| &s.key == key))
    {
        return Err(LedgerError::Invalid(vec![crate::FieldError::new(
            "sections",
            "names a section the starter chart does not have",
        )]));
    }
    Ok(template
        .rows
        .iter()
        .filter(|row| row.section.as_ref().is_none_or(|key| chosen.contains(key)))
        .collect())
}

/// How many accounts and groups the company has, and which of the rows a
/// request would create it already uses.
pub(crate) async fn existing(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    rows: &[&ChartTemplateRow],
) -> Result<(usize, Vec<String>)> {
    let chart = accounts::list(client, tenant, company_id).await?;
    let conflicts = rows
        .iter()
        .filter(|row| chart.iter().any(|a| a.code == row.code))
        .map(|row| row.code.clone())
        .collect();
    Ok((chart.len(), conflicts))
}

/// The starter chart `key` with the optional `sections` chosen, against the
/// company's chart as it is now.
pub(crate) async fn chart_template_preview(
    client: &dyn bilibi_agent_api::OperationClient,
    tenant: i64,
    company_id: i64,
    key: &str,
    sections: &[String],
) -> crate::Result<ChartTemplatePreview> {
    let template = saved_templates::require(client, tenant, key).await?;
    let rows = select(&template, sections)?;
    let (existing_rows, conflicting_codes) = existing(client, tenant, company_id, &rows).await?;
    Ok(ChartTemplatePreview {
        chosen_sections: template
            .sections
            .iter()
            .filter(|s| sections.contains(&s.key))
            .map(|s| s.key.clone())
            .collect(),
        template: ChartTemplate {
            rows: rows.into_iter().cloned().collect(),
            ..template.clone()
        },
        existing_rows,
        conflicting_codes,
        applicable: existing_rows == 0,
    })
}
