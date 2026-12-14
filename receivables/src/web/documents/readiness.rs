//! First-invoice setup checklist panel on the Invoices list page.
//! Shown only while at least one required setup step is missing; hidden
//! completely once the company is ready to create and issue invoices.
use crate::{
    web::{format as f, render, Pages},
    InvoicingReadiness, ReadinessStatus,
};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{params, Badge, BadgeKind, Card, Cell, FlexRow, Html, ListColumns, SectionHeading};
use serde_json::{json, Value};

pub(super) struct ReadinessPanel {
    readiness: Option<InvoicingReadiness>,
    columns: ListColumns,
}

impl ReadinessPanel {
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            readiness: None,
            columns: f::columns(
                "receivables-readiness-table",
                &[
                    ("step", "Step"),
                    ("status", "Status"),
                    ("detail", "What is needed"),
                ],
                &[],
            )?,
        })
    }

    pub(super) async fn load(&mut self, db: &mut Db, pages: &Pages, scope: &Scope) -> Result<()> {
        self.readiness = pages
            .read(
                db,
                scope,
                "finance.receivables.invoicing.readiness",
                json!({}),
            )
            .await
            .ok()
            .and_then(|value| serde_json::from_value::<InvoicingReadiness>(value).ok());
        Ok(())
    }

    pub(super) fn grid(&mut self, v: &Value) -> Result<()> {
        self.columns.handle(
            &params::string_values_checked(v, params::FIELD_LIMIT).map_err(Error::refused)?,
        );
        Ok(())
    }

    pub(super) fn render(&mut self) -> Result<Html> {
        let Some(readiness) = self.readiness.as_ref().filter(|r| !r.ready) else {
            return Ok(Html::EMPTY);
        };
        self.columns.load(&readiness.items, |item| item.key.clone());
        let missing = readiness
            .items
            .iter()
            .filter(|i| i.status == ReadinessStatus::Missing)
            .count();
        let description = if missing == 1 {
            "1 setup step remaining before you can create and issue an invoice.".to_owned()
        } else {
            format!("{missing} setup steps remaining before you can create and issue an invoice.")
        };
        let mut rows = Vec::with_capacity(readiness.items.len());
        for item in &readiness.items {
            let (kind, label) = match item.status {
                ReadinessStatus::Ready => (BadgeKind::Success, "Ready"),
                ReadinessStatus::Missing => (BadgeKind::Warning, "Missing"),
                ReadinessStatus::Optional => (BadgeKind::Neutral, "Optional"),
            };
            let mut row = FlexRow::new(item.key.clone())
                .slot("step", f::link(&item.href, &item.title)?)
                .slot("status", render(Badge::status(kind, label))?)
                .cell("detail", Cell::text(&item.detail));
            row.dom_id = Some(format!("receivables-readiness-{}", item.key));
            rows.push(row);
        }
        let mut body = render(SectionHeading {
            id: "receivables-readiness-heading",
            title: "Before your first invoice",
            description: &description,
            ..SectionHeading::default()
        })?;
        body.push(&render(Card {
            id: "receivables-readiness-card",
            role: "region",
            labelledby: "receivables-readiness-heading",
            inner_class: "p-0",
            body: f::table(
                &self.columns,
                "readiness_grid",
                "First-invoice setup checklist",
                rows,
                "All setup steps are complete.",
            )?,
            ..Card::default()
        })?);
        Ok(body)
    }
}
