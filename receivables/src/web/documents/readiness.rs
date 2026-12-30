//! First-invoice setup checklist panel on the Invoices list page.
//! Shown only while at least one required setup step is missing; hidden
//! completely once the company is ready to create and issue invoices.
use crate::{
    web::{format as f, render, Pages},
    InvoicingReadiness, ReadinessStatus,
};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Badge, BadgeKind, Card, FlexRow, FlexTable, Html, ListColumns, RecordLink,
    SectionHeading, TableEmpty,
};
use serde_json::{json, Value};

pub(super) struct ReadinessPanel {
    readiness: Option<InvoicingReadiness>,
    columns: ListColumns,
    grants: std::collections::BTreeSet<&'static str>,
}

impl ReadinessPanel {
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            readiness: None,
            grants: Default::default(),
            columns: f::columns(
                "receivables-readiness-table",
                &[
                    ("step", "Step"),
                    ("status", "Status"),
                    ("detail", "Details"),
                ],
                &[],
            )?,
        })
    }

    pub(super) async fn load(&mut self, db: &mut Db, pages: &Pages, scope: &Scope) -> Result<()> {
        self.grants = bilibi_authz::effective_capabilities(&**db.get().await?, scope).await?;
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

    pub(super) fn can_set_up(&self, key: &str) -> bool {
        let capability = match key {
            "book" | "chart_of_accounts" => bilibi_finance_ledger::MANAGE_ACCOUNTS,
            "open_period" => bilibi_finance_ledger::MANAGE_PERIODS,
            "customer" => crate::MANAGE_CUSTOMERS,
            _ => crate::MANAGE_SETUP,
        };
        self.grants.contains(capability)
    }

    pub(super) fn draft_setup(&self, kind: &str) -> Option<&crate::ReadinessItem> {
        self.readiness.as_ref()?.items.iter().find(|step| {
            step.status == ReadinessStatus::Missing
                && (matches!(
                    step.key.as_str(),
                    "book" | "chart_of_accounts" | "receivables_setup"
                ) || (kind == "invoice" && step.key == "invoice_series"))
        })
    }

    pub(super) fn grid(&mut self, v: &Value) -> Result<()> {
        self.columns.handle(
            &params::string_values_checked(v, params::FIELD_LIMIT).map_err(Error::refused)?,
        );
        Ok(())
    }

    pub(super) fn render(&mut self) -> Result<Html> {
        let Some(readiness) = self.readiness.as_ref() else {
            return Ok(Html::EMPTY);
        };
        let mut body = match &readiness.next_fiscal_year {
            Some(notice) => notice.render("receivables-invoices-next-year", None)?,
            None => Html::EMPTY,
        };
        let initial_missing = readiness.items.iter().any(|item| {
            item.status == ReadinessStatus::Missing
                && (item.key != "open_period" || readiness.next_fiscal_year.is_none())
        });
        if !initial_missing {
            return Ok(body);
        }
        self.columns.load(&readiness.items, |item| item.key.clone());
        let missing = readiness
            .items
            .iter()
            .filter(|i| i.status == ReadinessStatus::Missing)
            .count();
        let description = if self
            .draft_setup("invoice")
            .is_some_and(|step| !self.can_set_up(&step.key))
        {
            "Ask your accountant to finish invoice setup.".to_owned()
        } else if missing == 1 {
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
                .slot(
                    "step",
                    if self.can_set_up(&item.key) {
                        render(RecordLink {
                            workspace: false,
                            kind: "",
                            record_id: "",
                            href: &format!(
                                "{}?return_to=%2Ffinance%2Freceivables%2Finvoices",
                                item.href
                            ),
                            class: "font-medium text-action hover:underline",
                            body: Html::text(&item.title),
                        })?
                    } else {
                        Html::text(&item.title)
                    },
                )
                .slot("status", render(Badge::status(kind, label))?)
                .slot("detail", Html::text(&item.detail));
            row.dom_id = Some(format!("receivables-readiness-{}", item.key));
            rows.push(row);
        }
        let mut table = FlexTable::new(&self.columns.id, self.columns.flex_columns(), rows)
            .phone_columns(&["step", "status", "detail"]);
        table.event = "readiness_grid";
        table.caption = "First-invoice setup checklist";
        table.framed = false;
        self.columns.apply_to(&mut table);
        table.empty = Some(TableEmpty::Content(Html::text(
            "All setup steps are complete.",
        )));
        body.push(&render(SectionHeading {
            id: "receivables-readiness-heading",
            title: "Before your first invoice",
            description: &description,
            ..SectionHeading::default()
        })?);
        body.push(&render(Card {
            id: "receivables-readiness-card",
            role: "region",
            labelledby: "receivables-readiness-heading",
            inner_class: "p-0",
            body: render(table)?,
            ..Card::default()
        })?);
        Ok(body)
    }
}
