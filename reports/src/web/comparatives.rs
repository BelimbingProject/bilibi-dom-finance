//! The Comparatives view of the Reports page: a saved (or built-in) column
//! layout over the existing profit and loss or balance sheet sections. The
//! period filter's end date is the anchor: its fiscal year is BASE and its
//! month is the elapsed month.
use super::figures::{self, render};
use super::{company, PATH};
use crate::{patterns, ColumnSpec, ComparativeKind, ComparativeLayout, ComparativeRequest};
use bilibi_agent_api::page::Call;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Alert, Button, ButtonVariant, Choice, Field, FilterToolbar, Form, Html, Modal,
    StatusKind, ToolbarControl,
};
use jiff::civil::Date;
use serde_json::{json, Value};

pub(super) struct View {
    pub report: ComparativeKind,
    /// `pattern:<token>` or `saved:<name>`.
    pub token: String,
    pub layouts: Vec<ComparativeLayout>,
    pub columns: ComparativeLayout,
    /// The name field of the save dialog when it is open.
    pub dialog: Option<String>,
    pub dialog_error: Option<String>,
}

impl View {
    pub(super) async fn read(
        db: &Db,
        pages: &super::Pages,
        scope: &Scope,
        company: i64,
        query: &std::collections::HashMap<String, String>,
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
        let token = query.get("columns").cloned().unwrap_or_default();
        let columns = crate::comparatives::resolve_layout(&layouts, report, &token);
        let saved = token.strip_prefix("saved:").is_some_and(|name| {
            layouts
                .iter()
                .any(|layout| layout.name == name && layout.report == report)
        });
        let token = if saved {
            token
        } else if let Some(pattern) = token.strip_prefix("pattern:") {
            patterns(report)
                .iter()
                .find(|(name, _)| *name == pattern)
                .map(|_| token.clone())
                .unwrap_or_else(|| format!("pattern:{}", default_token(report)))
        } else {
            format!("pattern:{}", default_token(report))
        };
        Ok(Self {
            report,
            token,
            layouts,
            columns,
            dialog: None,
            dialog_error: None,
        })
    }

    pub(super) fn request(&self, anchor: Date) -> ComparativeRequest {
        ComparativeRequest {
            report: self.report,
            anchor,
            columns: self.columns.columns.clone(),
            layout: Some(self.columns.name.clone()),
        }
    }

    pub(super) fn tabs(&self, query: &std::collections::HashMap<String, String>) -> Result<Html> {
        let mut addresses = Vec::new();
        for kind in [
            ComparativeKind::ProfitAndLoss,
            ComparativeKind::BalanceSheet,
        ] {
            let mut query = query.clone();
            query.insert("report".into(), kind.as_str().into());
            query.remove("columns");
            addresses.push(params::address(PATH, &query));
        }
        render(bilibi_ui::Tabs {
            id: "comparative-reports",
            label: "Comparative report",
            class: "mb-3",
            tabs: vec![
                bilibi_ui::Tab::patch(
                    &addresses[0],
                    ComparativeKind::ProfitAndLoss.label(),
                    self.report == ComparativeKind::ProfitAndLoss,
                ),
                bilibi_ui::Tab::patch(
                    &addresses[1],
                    ComparativeKind::BalanceSheet.label(),
                    self.report == ComparativeKind::BalanceSheet,
                ),
            ],
        })
    }

    pub(super) fn toolbar(&self) -> Result<Html> {
        let report_patterns = patterns(self.report);
        let pattern_names: std::collections::HashSet<&str> = report_patterns
            .iter()
            .map(|(_, layout)| layout.name.as_str())
            .collect();
        let mut choices: Vec<Choice> = report_patterns
            .iter()
            .map(|(token, layout)| Choice::new(layout.name.clone(), format!("pattern:{token}")))
            .collect();
        choices.extend(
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
            "comparative-columns",
            vec![ToolbarControl::select(
                "comparative-columns-choice",
                "columns",
                "Column layout",
                &self.token,
                choices,
            )],
        );
        toolbar.event = "comparative_columns";
        render(toolbar)
    }

    pub(super) fn actions(&self) -> Result<Html> {
        render(Button {
            id: "save-comparative-layout",
            event: "open_save_layout",
            button_type: "button",
            body: Html::text("Save column layout"),
            ..Button::default()
        })
    }

    pub(super) fn dialog(&self, report_name: &str) -> Result<Option<Html>> {
        let Some(name) = &self.dialog else {
            return Ok(None);
        };
        let note = columns_note(&self.columns.columns);
        let mut fields = render(
            Field::in_form("layout", "name")
                .id("comparative-layout-name")
                .label("Layout name")
                .required()
                .value(name)
                .errors(self.dialog_error.clone().into_iter().collect()),
        )?;
        if let Some(error) = &self.dialog_error {
            fields.push(&render(Alert {
                id: "comparative-layout-error",
                kind: StatusKind::Error,
                body: Html::text(error),
                ..Alert::default()
            })?);
        }
        let mut buttons = render(Button {
            id: "cancel-comparative-layout",
            event: "close_save_layout",
            button_type: "button",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        buttons.push(&render(Button {
            id: "confirm-comparative-layout",
            event: "save_layout",
            button_type: "submit",
            variant: ButtonVariant::Primary,
            body: Html::text("Save layout"),
            ..Button::default()
        })?);
        Ok(Some(render(Modal {
            id: "comparative-layout-modal",
            title: "Save column layout",
            description: &format!(
                "Keep these {report_name} columns ({note}) under a name, so you can run the same report each month."
            ),
            cancel_event: "close_save_layout",
            body: render(Form {
                id: "comparative-layout-form",
                event: "save_layout",
                class: "mt-4",
                body: fields,
                actions: actions_row(buttons)?,
                ..Form::default()
            })?,
            ..Modal::default()
        })?))
    }

    /// Reads the save dialog's name field and validates it.
    pub(super) fn name_from(value: &Value) -> std::result::Result<String, String> {
        let values = params::form_values_checked(value, "layout", 100)
            .map_err(|_| "The layout name is too long.".to_owned())?;
        let name = values.get("name").map(|name| name.trim()).unwrap_or("");
        if name.is_empty() || name.chars().count() > 100 {
            Err("Enter a layout name with 1 to 100 characters.".into())
        } else {
            Ok(name.to_owned())
        }
    }

    pub(super) fn saved_input(&self, name: &str, company: i64) -> Value {
        json!({
            "company_id": company,
            "name": name,
            "report": self.report.as_str(),
            "columns": self.columns.columns,
        })
    }
}

fn page_error(error: crate::ReportsError) -> Error {
    match error {
        crate::ReportsError::Failed(error) => error,
        crate::ReportsError::Unauthorized => Error::Forbidden,
        crate::ReportsError::CompanyNotFound => Error::NotFound,
        _ => Error::Internal,
    }
}

fn default_token(report: ComparativeKind) -> &'static str {
    match report {
        ComparativeKind::ProfitAndLoss => "monthly-is",
        ComparativeKind::BalanceSheet => "monthly-bs",
    }
}

/// A dialog actions row: Cancel, then the one primary verb.
pub(super) fn actions_row(buttons: Html) -> Result<Html> {
    render(ActionsRow { buttons })
}

#[derive(askama::Template)]
#[template(
    source = r#"<div class="ml-auto flex flex-wrap items-center justify-end gap-2">{{ buttons }}</div>"#,
    ext = "html"
)]
struct ActionsRow {
    buttons: Html,
}

/// One column's heading for the summary line under the report.
pub(super) fn columns_note(columns: &[ColumnSpec]) -> String {
    let (mut actual, mut budget, mut calculated) = (0, 0, 0);
    for column in columns {
        match column {
            ColumnSpec::Actual(_) => actual += 1,
            ColumnSpec::Budget(_) => budget += 1,
            ColumnSpec::Difference(_) | ColumnSpec::Percent(_) | ColumnSpec::Average(_) => {
                calculated += 1
            }
        }
    }
    let mut parts = vec![format!("{actual} ledger columns")];
    if budget > 0 {
        parts.push(format!("{budget} budget"));
    }
    if calculated > 0 {
        parts.push(format!("{calculated} calculated"));
    }
    match parts.pop() {
        Some(last) if !parts.is_empty() => format!("{} and {last}", parts.join(", ")),
        last => last.unwrap_or_default(),
    }
}

impl super::State {
    /// Reads the Comparatives view: the resolved layout, then the statement.
    pub(super) async fn load_comparative(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        through: Option<i64>,
    ) -> crate::Result<figures::Report> {
        let view = View::read(db, &self.pages, scope, company, &self.query).await?;
        let request = view.request(self.filter.period.to);
        let loaded = self
            .pages
            .reports
            .comparative(db, scope, company, &request, through)
            .await;
        self.comparatives = Some(view);
        match loaded? {
            crate::ComparativeStatement::Profit(report) => Ok(figures::Report::Profit(report)),
            crate::ComparativeStatement::Balance(report) => Ok(figures::Report::Balance(report)),
        }
    }

    /// Handles the Comparatives view's own events; `false` leaves the event
    /// to the page.
    pub(super) async fn handle_comparative_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        kind: &str,
        value: &Value,
    ) -> Result<bool> {
        match kind {
            "comparative_columns" => {
                let values = params::string_values_checked(value, params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                if let Some(columns) = values.get("filters[columns]") {
                    self.query.insert("columns".into(), columns.clone());
                }
                self.canonicalize();
                self.load(db, scope).await?;
            }
            "open_save_layout" => {
                if let Some(view) = &mut self.comparatives {
                    view.dialog = Some(String::new());
                    view.dialog_error = None;
                }
            }
            "close_save_layout" => {
                if let Some(view) = &mut self.comparatives {
                    view.dialog = None;
                    view.dialog_error = None;
                }
            }
            "save_layout" => {
                let Some(view) = &self.comparatives else {
                    return Ok(true);
                };
                let name = match View::name_from(value) {
                    Ok(name) => name,
                    Err(error) => {
                        if let Some(view) = &mut self.comparatives {
                            view.dialog_error = Some(error);
                        }
                        return Ok(true);
                    }
                };
                let input = view.saved_input(&name, company(scope)?);
                let call = Call {
                    scope,
                    credential,
                    service: "finance/reports.pages",
                    event: "save_layout",
                    contract: "finance.reports.comparative_layout.save",
                };
                let mut saved = false;
                let flash = match self.pages.contracts.submit(db, &call, input).await {
                    Ok(_) => {
                        saved = true;
                        self.query.insert("columns".into(), format!("saved:{name}"));
                        (
                            StatusKind::Success,
                            format!("Column layout “{name}” saved."),
                        )
                    }
                    Err(bilibi_agent_api::Error::InvalidInput(fields)) => (
                        StatusKind::Error,
                        fields
                            .values()
                            .flatten()
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(" "),
                    ),
                    Err(bilibi_agent_api::Error::Forbidden) => (
                        StatusKind::Error,
                        "You do not have permission to keep report layouts.".into(),
                    ),
                    Err(_) => (
                        StatusKind::Error,
                        "The column layout was not saved. Reload and try again.".into(),
                    ),
                };
                if saved {
                    self.canonicalize();
                    self.load(db, scope).await?;
                    if let Some(view) = &mut self.comparatives {
                        view.dialog = None;
                        view.dialog_error = None;
                    }
                } else if let Some(view) = &mut self.comparatives {
                    view.dialog_error = Some(flash.1.clone());
                }
                self.flash = Some(flash);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}
