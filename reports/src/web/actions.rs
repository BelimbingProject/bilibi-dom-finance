//! Page actions and dimension toolbar state for `ReportsLive`: dimension
//! choice loading, snapshot issuance confirmation, and auditor pack export.
use super::activity::{company, period, render};
use super::{figures, statements, State};
use crate::ReportsError;
use bilibi_database::{Db, Result};
use bilibi_finance_ledger::{DimensionChoice, DimensionControls};
use bilibi_tenancy::Scope;
use bilibi_ui::{FilterToolbar, Html, StatusKind};
use serde_json::Value;

impl State {
    /// The company's dimensions, and the values of the one narrowed to, for
    /// the profit and loss toolbar.
    pub(super) async fn load_dimension_choices(
        &mut self,
        db: &mut Db,
        scope: &Scope,
    ) -> Result<()> {
        let company = company(scope)?;
        self.dimensions.clear();
        self.dim_values.clear();
        let contracts = self.pages.contracts.clone();
        if let Ok(value) = contracts
            .read(
                db,
                scope,
                "finance.ledger.dimension.list",
                &serde_json::json!({"company_id": company}),
            )
            .await
        {
            self.dimensions = DimensionChoice::parse(&value["result"]["records"]);
        }
        if let Some(id) = self.dims.filter_dimension(&self.dimensions).map(|d| d.id) {
            if let Ok(value) = contracts
                .read(
                    db,
                    scope,
                    "finance.ledger.dimension.value.list",
                    &serde_json::json!({"company_id": company, "dimension_id": id}),
                )
                .await
            {
                self.dim_values = DimensionChoice::parse(&value["result"]["records"]);
            }
        }
        Ok(())
    }

    pub(super) async fn handle_dimensions_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        value: &Value,
    ) -> Result<()> {
        let mut dims = DimensionControls::from_event(value);
        if self.dims.dimension.is_some() && dims.dimension != self.dims.dimension {
            // The old values belong to another dimension.
            dims.values.clear();
            dims.include_untagged = false;
        }
        self.dims = dims;
        self.auditor_pack = None;
        let mut query = self.query.clone();
        self.dims.write_query(&mut query);
        self.query = query;
        self.canonicalize();
        self.load(db, scope).await
    }

    pub(super) async fn handle_confirm_issue_snapshot(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        let confirm = self.issue_confirm.take();
        if !self.may(db, scope, crate::ISSUE).await? {
            self.flash = Some((
                StatusKind::Error,
                "You do not have permission to do that.".into(),
            ));
            return Ok(());
        }
        let current = crate::Period {
            from: self.filter.period.from,
            to: self.filter.period.to,
        };
        let through = confirm
            .as_ref()
            .map(|(pin, _)| *pin)
            .or_else(|| self.pinned())
            .or_else(|| self.loaded_through());
        let Some(fp) = confirm
            .map(|(_, fp)| fp)
            .or_else(|| self.displayed_fingerprint.clone())
        else {
            self.flash = Some((
                StatusKind::Error,
                "The report could not be verified. Reload the page and try again.".into(),
            ));
            self.load(db, scope).await?;
            return Ok(());
        };
        let (flash, needs_reload) = statements::submit_issue_snapshot(
            &self.pages,
            db,
            scope,
            credential,
            self.view(),
            &self.query,
            current,
            through,
            &fp,
            company(scope)?,
        )
        .await;
        if let Some(flash) = flash {
            self.flash = Some(flash);
        }
        if needs_reload {
            self.load(db, scope).await?;
        }
        Ok(())
    }

    pub(super) async fn handle_export_auditor_pack(
        &mut self,
        db: &mut Db,
        scope: &Scope,
    ) -> Result<()> {
        // A mounted control is never authority: every event asks again,
        // and a missing export grant gets Bilimbi's generic denial, not
        // the facade's auditor-access sentence about source modules.
        if !self.may(db, scope, crate::EXPORT).await? {
            self.flash = Some((
                StatusKind::Error,
                "You do not have permission to do that.".into(),
            ));
            return Ok(());
        }
        self.reclock(db, scope).await?;
        let result = match company(scope) {
            Ok(company) => {
                self.pages
                    .reports
                    .export_auditor_pack(
                        db,
                        scope,
                        company,
                        period(&self.query, &self.clock, self.years).to,
                    )
                    .await
            }
            Err(_) => Err(ReportsError::Unauthorized),
        };
        self.flash = Some(match result {
            Ok(artifact) => {
                let message = if artifact.reference.kind == "ledger-pack" {
                    "Ledger pack generated. Payroll and other source records are excluded. Posted payroll journals are included."
                } else {
                    "Auditor pack generated."
                };
                self.auditor_pack = Some(artifact.id);
                (StatusKind::Success, message.into())
            }
            Err(error) => (
                StatusKind::Error,
                crate::auditor_pack::export_refusal(&error).into(),
            ),
        });
        Ok(())
    }

    pub(super) fn render_dimension_toolbar(&self) -> Result<Option<Html>> {
        if self.view() != "profit-and-loss" {
            return Ok(None);
        }
        let controls = self
            .dims
            .controls("report", &self.dimensions, &self.dim_values);
        if controls.is_empty() {
            return Ok(None);
        }
        let mut toolbar = FilterToolbar::new("report-dimensions", controls);
        toolbar.event = "dimensions";
        render(toolbar).map(Some)
    }

    pub(super) fn issue_confirm_dialog(&self) -> Result<Option<Html>> {
        let Some((through, _)) = &self.issue_confirm else {
            return Ok(None);
        };
        let warning = match &self.loaded {
            Some(Ok(figures::Report::CashFlow(cf))) if !cf.ambiguous_entries.is_empty() => {
                let nums: Vec<String> = cf
                    .ambiguous_entries
                    .iter()
                    .map(|e| format!("#{}", e.entry_number))
                    .collect();
                Some(format!(
                    "Warning: compound entries {} have ambiguous cash allocation and leave an unexplained difference.",
                    nums.join(", ")
                ))
            }
            _ => None,
        };
        statements::issue_snapshot_dialog(
            statements::view_label(self.view()),
            Some(*through),
            warning.as_deref(),
        )
        .map(Some)
    }
}
