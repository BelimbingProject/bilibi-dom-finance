//! The Consolidated view of the Reports page: a consolidation group's profit
//! and loss or balance sheet over the group sum, with one column per full
//! member, the adjustment company's column and the group total, or the fiscal
//! comparative columns of a layout over the group total.
//!
//! The group is read through Consolidation's own operation contract and the
//! figures through `Reports::consolidated`, so the page holds no company list
//! of its own and no figure is added here.
use super::figures::{self, render};
use super::PATH;
use crate::{
    patterns, resolve_layout, Column, ComparativeKind, ComparativeLayout, ConsolidatedRequest,
    ConsolidationNote, Header,
};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Alert, Button, Choice, EmptyState, FilterToolbar, Html, StatusKind, Tab, Tabs,
    ToolbarControl,
};
use jiff::civil::Date;
use serde_json::{json, Value};
use std::collections::HashMap;

/// The token of the member columns in the column selector.
const MEMBERS: &str = "members";

/// A group the page offers, as the consolidation contract lists it.
pub(super) struct GroupChoice {
    pub id: i64,
    pub name: String,
}

/// The view's controls: the group, the report and the column layout.
pub(super) struct View {
    pub report: ComparativeKind,
    pub groups: Vec<GroupChoice>,
    /// Whether the group list was refused (no consolidation access).
    pub groups_refused: bool,
    pub group: Option<i64>,
    pub layouts: Vec<ComparativeLayout>,
    /// `members` or a `pattern:`/`saved:` layout token.
    pub token: String,
    /// The window a member view was drilled to, from a group column.
    pub member_window: Option<Column>,
}

fn page_error(error: crate::ReportsError) -> Error {
    match error {
        crate::ReportsError::Failed(error) => error,
        crate::ReportsError::Unauthorized => Error::Forbidden,
        crate::ReportsError::CompanyNotFound => Error::NotFound,
        _ => Error::Internal,
    }
}

fn groups(value: &Value) -> Vec<GroupChoice> {
    value["result"]["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|group| {
            Some(GroupChoice {
                id: group["id"].as_i64()?,
                name: group["name"].as_str()?.to_owned(),
            })
        })
        .collect()
}

impl View {
    pub(super) async fn read(
        db: &mut Db,
        pages: &super::Pages,
        scope: &Scope,
        company: i64,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        let report = query
            .get("report")
            .and_then(|text| ComparativeKind::parse(text))
            .unwrap_or(ComparativeKind::ProfitAndLoss);
        let layouts = pages
            .reports
            .saved_layouts(db, scope, company)
            .await
            .map_err(page_error)?;
        let (groups, groups_refused) = match pages
            .contracts
            .read(
                db,
                scope,
                "finance.consolidation.group.list",
                &json!({"include_companies": false}),
            )
            .await
        {
            Ok(value) => (groups(&value), false),
            Err(_) => (Vec::new(), true),
        };
        let group = query
            .get("group")
            .and_then(|text| text.parse::<i64>().ok())
            .filter(|id| groups.iter().any(|group| group.id == *id))
            .or_else(|| groups.first().map(|group| group.id));
        let members = query.get("members").is_some_and(|value| value == "1")
            || query.get("columns").is_none();
        let token = match query.get("columns") {
            Some(token) if !members => token.clone(),
            _ => MEMBERS.to_owned(),
        };
        let token = if token == MEMBERS
            || token
                .strip_prefix("pattern:")
                .is_some_and(|name| patterns(report).iter().any(|(token, _)| token == &name))
            || token.strip_prefix("saved:").is_some_and(|name| {
                layouts
                    .iter()
                    .any(|layout| layout.name == name && layout.report == report)
            }) {
            token
        } else {
            MEMBERS.to_owned()
        };
        let member_window = match report {
            ComparativeKind::ProfitAndLoss => query
                .get("member_from")
                .and_then(|text| text.parse().ok())
                .zip(query.get("member_to").and_then(|text| text.parse().ok()))
                .map(|(from, to)| Column::Period { from, to }),
            ComparativeKind::BalanceSheet => query
                .get("member_to")
                .and_then(|text| text.parse().ok())
                .map(|as_of| Column::AsOf { as_of }),
        };
        Ok(Self {
            report,
            groups,
            groups_refused,
            group,
            layouts,
            token,
            member_window,
        })
    }

    /// Whether the columns are the member columns.
    pub(super) fn members(&self) -> bool {
        self.token == MEMBERS
    }

    /// The consolidated read the controls ask for, anchored on the period's
    /// end date.
    pub(super) fn request(&self, company: i64, anchor: Date) -> ConsolidatedRequest {
        let (columns, layout) = if self.members() {
            (Vec::new(), None)
        } else {
            let layout = resolve_layout(&self.layouts, self.report, &self.token);
            (layout.columns, Some(layout.name))
        };
        ConsolidatedRequest {
            group_id: self.group.unwrap_or_default(),
            company_id: company,
            report: self.report,
            anchor,
            columns,
            layout,
            member_window: self.member_window,
        }
    }

    pub(super) fn tabs(&self, query: &HashMap<String, String>) -> Result<Html> {
        let mut addresses = Vec::new();
        for kind in [
            ComparativeKind::ProfitAndLoss,
            ComparativeKind::BalanceSheet,
        ] {
            let mut query = query.clone();
            query.insert("report".into(), kind.as_str().into());
            query.remove("member_from");
            query.remove("member_to");
            addresses.push(params::address(PATH, &query));
        }
        render(Tabs {
            id: "consolidated-reports",
            label: "Consolidated report",
            class: "mb-3",
            tabs: vec![
                Tab::patch(
                    &addresses[0],
                    ComparativeKind::ProfitAndLoss.label(),
                    self.report == ComparativeKind::ProfitAndLoss,
                ),
                Tab::patch(
                    &addresses[1],
                    ComparativeKind::BalanceSheet.label(),
                    self.report == ComparativeKind::BalanceSheet,
                ),
            ],
        })
    }

    pub(super) fn toolbar(&self) -> Result<Html> {
        let mut group_choices: Vec<Choice> = self
            .groups
            .iter()
            .map(|group| Choice::new(group.name.clone(), group.id.to_string()))
            .collect();
        let selected_group = self.group.map(|id| id.to_string()).unwrap_or_default();
        if group_choices.is_empty() {
            group_choices.push(Choice::new("No group", ""));
        }
        let built_in = patterns(self.report);
        let pattern_names: std::collections::HashSet<&str> = built_in
            .iter()
            .map(|(_, layout)| layout.name.as_str())
            .collect();
        let mut column_choices = vec![Choice::new("Members and group total", MEMBERS)];
        column_choices.extend(
            built_in.iter().map(|(token, layout)| {
                Choice::new(layout.name.clone(), format!("pattern:{token}"))
            }),
        );
        column_choices.extend(
            self.layouts
                .iter()
                .filter(|layout| layout.report == self.report)
                .map(|layout| {
                    let label = if pattern_names.contains(layout.name.as_str()) {
                        format!("{} (saved)", layout.name)
                    } else {
                        layout.name.clone()
                    };
                    Choice::new(label, format!("saved:{}", layout.name))
                }),
        );
        let mut toolbar = FilterToolbar::new(
            "consolidated-columns",
            vec![
                ToolbarControl::select(
                    "consolidated-group-choice",
                    "group",
                    "Group",
                    &selected_group,
                    group_choices,
                ),
                ToolbarControl::select(
                    "consolidated-columns-choice",
                    "columns",
                    "Columns",
                    &self.token,
                    column_choices,
                ),
            ],
        );
        toolbar.event = "consolidated_columns";
        render(toolbar)
    }

    /// The empty state when the tenant has no group yet (or none is readable).
    pub(super) fn empty(&self) -> Result<Option<Html>> {
        if !self.groups.is_empty() {
            return Ok(None);
        }
        let state = if self.groups_refused {
            EmptyState::forbidden("read consolidation groups")
        } else {
            EmptyState::missing(
                "No consolidation group yet",
                "Create a group of companies in Consolidation, then come back to report it as one.",
            )
        };
        Ok(Some(render(state.id("consolidated-no-group"))?))
    }
}

/// The group line above the statement: what it sums and what it never sums.
pub(super) fn note(note: &ConsolidationNote) -> Result<Html> {
    let mut text = format!(
        "{} · {} · {} full {} summed",
        note.group_name,
        note.parent_label,
        note.members.len(),
        if note.members.len() == 1 {
            "member"
        } else {
            "members"
        },
    );
    if let Some(adjustment) = note.members.iter().find(|member| member.adjustment) {
        text.push_str(&format!(
            " with {} in the adjustment column",
            adjustment.company_name
        ));
    }
    if !note.associates.is_empty() {
        let names: Vec<String> = note
            .associates
            .iter()
            .map(|associate| {
                format!(
                    "{} (equity accounted at {}%)",
                    associate.company_name,
                    associate.share.trim_end_matches('0').trim_end_matches('.')
                )
            })
            .collect();
        text.push_str(&format!(". Not summed line by line: {}", names.join(", ")));
    }
    let without_book: Vec<&str> = note
        .members
        .iter()
        .filter(|member| !member.has_book)
        .map(|member| member.company_name.as_str())
        .collect();
    if !without_book.is_empty() {
        text.push_str(&format!(
            ". Without an open book, adding 0: {}",
            without_book.join(", ")
        ));
    }
    text.push('.');
    render(Alert {
        id: "consolidated-group-note",
        kind: StatusKind::Info,
        class: "mb-3",
        body: Html::text(&text),
    })
}

/// The statement's own header, or the refusal's.
pub(super) fn header_of(report: &figures::Report) -> Option<&Header> {
    report.header()
}

/// A "Go to Consolidation" button for the empty state.
pub(super) fn go_to_groups() -> Result<Html> {
    render(Button {
        id: "consolidated-open-groups",
        href: "/finance/consolidation",
        body: Html::text("Go to Consolidation"),
        ..Button::default()
    })
}

/// The figures of a consolidated read as the shared statement renderer shows
/// them.
pub(super) fn as_report(statement: crate::ComparativeStatement) -> figures::Report {
    match statement {
        crate::ComparativeStatement::Profit(report) => figures::Report::Profit(report),
        crate::ComparativeStatement::Balance(report) => figures::Report::Balance(report),
    }
}

fn report_error(error: Error) -> crate::ReportsError {
    match error {
        Error::Forbidden | Error::Unauthorized => crate::ReportsError::Unauthorized,
        Error::NotFound => crate::ReportsError::CompanyNotFound,
        other => crate::ReportsError::Failed(other),
    }
}

impl super::State {
    /// Reads the Consolidated view: the group and column controls, then the
    /// statement over the group sum.
    pub(super) async fn load_consolidated(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        _through: Option<i64>,
    ) -> crate::Result<figures::Report> {
        let view = View::read(db, &self.pages, scope, company, &self.query)
            .await
            .map_err(report_error)?;
        let request = view.request(company, self.filter.period.to);
        let loaded = if view.group.is_some() {
            self.pages.reports.consolidated(db, scope, &request).await
        } else {
            Err(crate::ReportsError::InvalidOption)
        };
        self.consolidated = Some(view);
        Ok(as_report(loaded?))
    }

    /// Handles the Consolidated view's own events; `false` leaves the event to
    /// the page.
    pub(super) async fn handle_consolidated_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        kind: &str,
        value: &Value,
    ) -> Result<bool> {
        match kind {
            "consolidated_columns" => {
                let values = params::string_values_checked(value, params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                if let Some(group) = values.get("filters[group]").filter(|g| !g.is_empty()) {
                    self.query.insert("group".into(), group.clone());
                }
                if let Some(columns) = values.get("filters[columns]") {
                    self.query.remove("member_from");
                    self.query.remove("member_to");
                    if columns == MEMBERS {
                        self.query.insert("members".into(), "1".into());
                        self.query.remove("columns");
                    } else {
                        self.query.insert("columns".into(), columns.clone());
                        self.query.remove("members");
                    }
                }
                self.canonicalize();
                self.load(db, scope).await?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}
