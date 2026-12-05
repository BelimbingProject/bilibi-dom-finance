//! Sales-order invoicing section on the Invoices list page.
use super::Documents;
use crate::web::{format::Errors, render, Written, DENIED, INVOICES};
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Button, Cell, Choice, Field, FlexRow, FlexTable, Form, Html, InputKind, PageCounts,
    Pagination, RecordLink, SectionHeading, StatusKind,
};
use serde_json::{json, Value};

impl Documents {
    pub(super) async fn load_orders(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        let result = self
            .pages
            .read(
                db,
                scope,
                "finance.receivables.sales_order.page",
                json!({"page":self.order_list.page}),
            )
            .await?;
        self.orders =
            serde_json::from_value(result["records"].clone()).map_err(|_| Error::Internal)?;
        self.order_total = result["total"].as_u64().ok_or(Error::Internal)?;
        self.order_list.page = result["page"].as_u64().ok_or(Error::Internal)?;
        Ok(())
    }

    pub(super) async fn invoice_order_event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<Option<String>> {
        let mut redirect = None;
        let form = params::form_values_checked(v, "order", params::FIELD_LIMIT)
            .map_err(bilibi_database::Error::refused)?;
        let order = form
            .get("sales_order_id")
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or(Error::Invalid)?;
        let mut input = json!({"sales_order_id":order});
        if let Some(series) = form.get("series_id").and_then(|s| s.parse::<i64>().ok()) {
            input["series_id"] = json!(series);
        }
        match self
            .pages
            .write(
                db,
                scope,
                credential,
                "invoice_order",
                "finance.receivables.sales_order.invoice",
                input,
            )
            .await?
        {
            Written::Done(record) => {
                self.order_errors.remove(&order);
                self.flash
                    .set(StatusKind::Success, "Invoice draft prepared.");
                if let Some(id) = record["id"].as_i64() {
                    redirect = Some(format!("{INVOICES}/{id}"));
                }
                self.load(db, scope).await?;
            }
            Written::Invalid(fields) => {
                self.order_errors.insert(order, Errors(fields));
            }
            Written::Refused(message) => self
                .flash
                .set(StatusKind::Error, crate::web::worded(message, DENIED)),
        }
        Ok(redirect)
    }

    pub(super) fn order_table(&mut self) -> Result<Html> {
        if self.orders.is_empty() {
            return Ok(Html::EMPTY);
        }
        let mut body = render(SectionHeading {
            title: "Orders waiting for invoicing",
            description: "",
            ..SectionHeading::default()
        })?;
        let mut rows = Vec::new();
        for order in &self.orders {
            let mut action = Html::EMPTY;
            if let Some(document) = order.document_id {
                action = render(RecordLink {
                    workspace: self.framed,
                    kind: crate::MODULE,
                    record_id: &document.to_string(),
                    href: &format!("{INVOICES}/{document}"),
                    body: Html::text("Open invoice"),
                    class: "",
                })?;
            } else if self.can_add && order.status == "confirmed" {
                let mut fields = render(
                    Field::in_form("order", "sales_order_id")
                        .id(format!("order-{}-id", order.id))
                        .kind(InputKind::Hidden)
                        .value(order.id.to_string()),
                )?;
                let eligible: Vec<_> = self
                    .series
                    .iter()
                    .filter(|s| s.kind == "invoice" && s.active)
                    .collect();
                if eligible.len() != 1 {
                    fields.push(&render(
                        Field::in_form("order", "series_id")
                            .id(format!("order-{}-series", order.id))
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
                                self.order_errors
                                    .get(&order.id)
                                    .map(|e| e.under("series_id", "Invoice series"))
                                    .unwrap_or_default(),
                            ),
                    )?);
                }
                let errors = self.order_errors.get(&order.id);
                if let Some(errors) = errors {
                    fields.push(&render(
                        errors.summary(&format!("order-{}-errors", order.id), &[]),
                    )?);
                }
                let button = render(Button {
                    button_type: "submit",
                    body: Html::text("Prepare invoice"),
                    ..Button::default()
                })?;
                action = render(Form {
                    id: &format!("order-{}-invoice-form", order.id),
                    event: "invoice_order",
                    body: fields,
                    actions: button,
                    ..Form::default()
                })?;
            }
            rows.push(
                FlexRow::new(order.id.to_string())
                    .cell("number", Cell::text(&order.order_number))
                    .cell(
                        "status",
                        Cell::text(if order.status == "cancelled" {
                            "Cancelled"
                        } else if order.document_id.is_some() {
                            "Draft created"
                        } else {
                            "Waiting for invoicing"
                        }),
                    )
                    .cell("reason", Cell::text(&order.waiting_reason))
                    .slot("action", action),
            );
        }
        self.order_columns.load(&self.orders, |o| o.id.to_string());
        let mut table = FlexTable::new(
            "receivables-order-invoices",
            self.order_columns.flex_columns(),
            rows,
        );
        table.zoom = self.order_columns.zoom;
        table.event = "order_grid";
        table.suggestions = self.order_columns.flex_suggestions();
        table.add_query = &self.order_columns.add_query;
        table.framed = false;
        table.caption = "Sales orders for invoicing";
        body.push(&render(table)?);
        body.push(&render(Pagination {
            page_event: "order_page",
            filters_event: "order_filter",
            ..Pagination::new(
                "receivables-orders-pagination",
                PageCounts::new(self.order_list.page, 25, self.order_total),
                &[25],
            )
        })?);
        Ok(body)
    }
}
