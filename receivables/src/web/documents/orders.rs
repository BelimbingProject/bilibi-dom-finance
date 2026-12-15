//! Held and waiting Commerce deliveries section on the Invoices list page.
use super::Documents;
use crate::web::{format as f, format::Errors, render, Written, DENIED, INVOICES};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::dates;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Button, Cell, Choice, Field, FlexRow, FlexTable, Form, Html, InputKind, ListColumns,
    PageCounts, Pagination, RecordLink, SectionHeading, StatusKind,
};
use serde_json::{json, Value};

pub(super) fn columns() -> Result<ListColumns> {
    f::columns(
        "receivables-delivery-invoices",
        &[
            ("delivery", "Delivery"),
            ("order", "Order"),
            ("currency", "Currency"),
            ("date", "Delivered"),
            ("reason", "What needs attention"),
            ("action", ""),
        ],
        &[],
    )
}

impl Documents {
    pub(super) async fn load_deliveries(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        let result = self
            .pages
            .read(
                db,
                scope,
                "finance.receivables.sales_delivery.page",
                json!({"page": self.delivery_list.page}),
            )
            .await?;
        self.deliveries =
            serde_json::from_value(result["records"].clone()).map_err(|_| Error::Internal)?;
        self.delivery_total = result["total"].as_u64().ok_or(Error::Internal)?;
        self.delivery_list.page = result["page"].as_u64().ok_or(Error::Internal)?;
        Ok(())
    }

    pub(super) async fn invoice_delivery_event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<Option<String>> {
        let mut redirect = None;
        let form = params::form_values_checked(v, "delivery", params::FIELD_LIMIT)
            .map_err(bilibi_database::Error::refused)?;
        let delivery = form
            .get("sales_delivery_id")
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or(Error::Invalid)?;
        let mut input = json!({"sales_delivery_id": delivery});
        if let Some(series) = form.get("series_id").and_then(|s| s.parse::<i64>().ok()) {
            input["series_id"] = json!(series);
        }
        match self
            .pages
            .write(
                db,
                scope,
                credential,
                "invoice_delivery",
                "finance.receivables.sales_delivery.invoice",
                input,
            )
            .await?
        {
            Written::Done(record) => {
                self.delivery_errors.remove(&delivery);
                let message = if record["status"] == "issued" {
                    "Invoice issued."
                } else {
                    "Invoice draft prepared."
                };
                self.flash.set(StatusKind::Success, message);
                if let Some(id) = record["id"].as_i64() {
                    redirect = Some(format!("{INVOICES}/{id}"));
                }
                self.load(db, scope).await?;
            }
            Written::Invalid(fields) => {
                self.delivery_errors.insert(delivery, Errors(fields));
            }
            Written::Refused(message) => self
                .flash
                .set(StatusKind::Error, crate::web::worded(message, DENIED)),
        }
        Ok(redirect)
    }

    pub(super) fn delivery_table(&mut self) -> Result<Html> {
        if self.deliveries.is_empty() {
            return Ok(Html::EMPTY);
        }
        let mut body = render(SectionHeading {
            title: "Deliveries waiting for invoicing",
            description: "",
            ..SectionHeading::default()
        })?;
        let mut rows = Vec::new();
        for delivery in &self.deliveries {
            let mut action = Html::EMPTY;
            if let Some(document) = delivery.document_id {
                action = render(RecordLink {
                    workspace: self.framed,
                    kind: crate::MODULE,
                    record_id: &document.to_string(),
                    href: &format!("{INVOICES}/{document}"),
                    body: Html::text("Open invoice"),
                    class: "",
                })?;
            } else if self.can_add && delivery.status == "delivered" {
                let mut fields = render(
                    Field::in_form("delivery", "sales_delivery_id")
                        .id(format!("delivery-{}-id", delivery.id))
                        .kind(InputKind::Hidden)
                        .value(delivery.id.to_string()),
                )?;
                let eligible: Vec<_> = self
                    .series
                    .iter()
                    .filter(|s| s.kind == "invoice" && s.active)
                    .collect();
                if eligible.len() != 1 {
                    fields.push(&render(
                        Field::in_form("delivery", "series_id")
                            .id(format!("delivery-{}-series", delivery.id))
                            .label("Invoice series")
                            .kind(InputKind::Select)
                            .prompt("Choose a series")
                            .options(
                                eligible
                                    .iter()
                                    .map(|s| Choice::new(&s.name, s.id.to_string()))
                                    .collect(),
                            )
                            .required()
                            .errors(
                                self.delivery_errors
                                    .get(&delivery.id)
                                    .map(|e| e.under("series_id", "Invoice series"))
                                    .unwrap_or_default(),
                            ),
                    )?);
                }
                if let Some(errors) = self.delivery_errors.get(&delivery.id) {
                    fields.push(&render(
                        errors.summary(&format!("delivery-{}-errors", delivery.id), &[]),
                    )?);
                }
                let button = render(Button {
                    button_type: "submit",
                    body: Html::text("Retry"),
                    ..Button::default()
                })?;
                action = render(Form {
                    id: &format!("delivery-{}-invoice-form", delivery.id),
                    event: "invoice_delivery",
                    body: fields,
                    actions: button,
                    ..Form::default()
                })?;
            }
            rows.push(
                FlexRow::new(delivery.id.to_string())
                    .cell(
                        "delivery",
                        Cell::text(format!("#{}", delivery.delivery_number)),
                    )
                    .cell("order", Cell::text(format!("#{}", delivery.order_number)))
                    .cell(
                        "currency",
                        Cell::text(delivery.currency_code.as_deref().unwrap_or("—")),
                    )
                    .cell(
                        "date",
                        Cell::text(dates::display_text(&delivery.issue_date)),
                    )
                    .cell("reason", Cell::text(&delivery.waiting_reason))
                    .slot("action", action),
            );
        }
        self.delivery_columns
            .load(&self.deliveries, |d| d.id.to_string());
        let mut table = FlexTable::new(
            "receivables-delivery-invoices",
            self.delivery_columns.flex_columns(),
            rows,
        );
        table.zoom = self.delivery_columns.zoom;
        table.event = "delivery_grid";
        table.suggestions = self.delivery_columns.flex_suggestions();
        table.framed = false;
        table.caption = "Sales deliveries waiting for invoicing";
        body.push(&render(table)?);
        body.push(&render(Pagination {
            page_event: "delivery_page",
            filters_event: "delivery_filter",
            ..Pagination::new(
                "receivables-deliveries-pagination",
                PageCounts::new(self.delivery_list.page, 25, self.delivery_total),
                &[25],
            )
        })?);
        Ok(body)
    }
}
