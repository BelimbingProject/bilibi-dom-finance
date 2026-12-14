//! Held and waiting Commerce sales returns section on the Invoices list page.
use super::Documents;
use crate::web::{format as f, format::Errors, render, Written, DENIED, INVOICES};
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{dates, Money};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Button, Cell, Choice, Combobox, Field, FlexRow, FlexTable, Form, Html, InputKind,
    ListColumns, PageCounts, Pagination, SectionHeading, StatusKind,
};
use serde::Deserialize;
use serde_json::{json, Value};

pub(super) fn columns() -> Result<ListColumns> {
    f::columns(
        "receivables-return-credits",
        &[
            ("return_doc", "Return"),
            ("order", "Order"),
            ("currency", "Currency"),
            ("date", "Received"),
            ("reason", "What needs attention"),
            ("action", ""),
        ],
        &[],
    )
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct ReturnCandidateInvoice {
    pub id: i64,
    pub document_reference: Option<String>,
    pub issue_date: Option<String>,
    pub currency_code: String,
    pub currency_minor_units: i16,
    #[serde(deserialize_with = "crate::records::money")]
    pub total: Money,
    pub order_id: i64,
    pub delivery_number: Option<String>,
}

impl Documents {
    pub(super) async fn load_returns(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<()> {
        let result = self
            .pages
            .read(
                db,
                scope,
                "finance.receivables.sales_return.page",
                json!({"page": self.return_list.page}),
            )
            .await?;
        self.returns =
            serde_json::from_value(result["records"].clone()).map_err(|_| Error::Internal)?;
        self.return_total = result["total"].as_u64().ok_or(Error::Internal)?;
        self.return_list.page = result["page"].as_u64().ok_or(Error::Internal)?;
        self.return_invoices =
            serde_json::from_value(result["invoices"].clone()).unwrap_or_default();
        Ok(())
    }

    pub(super) async fn credit_return_event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<Option<String>> {
        let mut redirect = None;
        let form = params::form_values_checked(v, "sales_return", params::FIELD_LIMIT)
            .map_err(bilibi_database::Error::refused)?;
        let ret_id = form
            .get("sales_return_id")
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or(Error::Invalid)?;
        let mut input = json!({"sales_return_id": ret_id});
        if let Some(series) = form.get("series_id").and_then(|s| s.parse::<i64>().ok()) {
            input["series_id"] = json!(series);
        }
        if let Some(doc_id) = form
            .get("credited_document_id")
            .and_then(|s| s.parse::<i64>().ok())
        {
            input["credited_document_id"] = json!(doc_id);
        }
        match self
            .pages
            .write(
                db,
                scope,
                credential,
                "credit_return",
                "finance.receivables.sales_return.credit",
                input,
            )
            .await?
        {
            Written::Done(record) => {
                self.return_errors.remove(&ret_id);
                self.flash
                    .set(StatusKind::Success, "Credit note draft prepared.");
                if let Some(id) = record["id"].as_i64() {
                    redirect = Some(format!("{INVOICES}/{id}"));
                }
                self.load(db, scope).await?;
            }
            Written::Invalid(fields) => {
                self.return_errors.insert(ret_id, Errors(fields));
            }
            Written::Refused(message) => self
                .flash
                .set(StatusKind::Error, crate::web::worded(message, DENIED)),
        }
        Ok(redirect)
    }

    pub(super) fn return_table(&mut self) -> Result<Html> {
        if self.returns.is_empty() {
            return Ok(Html::EMPTY);
        }
        let mut body = render(SectionHeading {
            title: "Sales returns waiting for credit notes",
            description: "",
            ..SectionHeading::default()
        })?;
        let mut rows = Vec::new();
        for ret in &self.returns {
            let mut action = Html::EMPTY;
            if self.can_add && ret.status == "received" {
                let mut fields = render(
                    Field::in_form("sales_return", "sales_return_id")
                        .id(format!("sales-return-{}-id", ret.id))
                        .kind(InputKind::Hidden)
                        .value(ret.id.to_string()),
                )?;
                let eligible: Vec<_> = self
                    .series
                    .iter()
                    .filter(|s| s.kind == "credit_note" && s.active)
                    .collect();
                if eligible.len() != 1 {
                    fields.push(&render(
                        Field::in_form("sales_return", "series_id")
                            .id(format!("sales-return-{}-series", ret.id))
                            .label("Credit note series")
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
                                self.return_errors
                                    .get(&ret.id)
                                    .map(|e| e.under("series_id", "Credit note series"))
                                    .unwrap_or_default(),
                            ),
                    )?);
                }
                let order_invoices: Vec<_> = self
                    .return_invoices
                    .iter()
                    .filter(|inv| inv.order_id == ret.order_id)
                    .collect();
                if order_invoices.len() > 1 {
                    let options = order_invoices
                        .iter()
                        .map(|inv| {
                            let label = inv
                                .document_reference
                                .clone()
                                .unwrap_or_else(|| format!("Invoice #{}", inv.id));
                            let mut detail = f::Figures::for_currency(
                                &inv.currency_code,
                                inv.currency_minor_units,
                            )
                            .with_currency(inv.total, &inv.currency_code);
                            if let Some(del) = inv.delivery_number.as_deref() {
                                detail.push_str(&format!(" · Delivery {del}"));
                            }
                            if let Some(date) = inv.issue_date.as_deref() {
                                detail.push_str(&format!(" · {}", dates::display_text(date)));
                            }
                            Choice::new(label, inv.id.to_string()).detail(detail)
                        })
                        .collect();
                    fields.push(&render(
                        Combobox::new(
                            format!("sales-return-{}-invoice", ret.id),
                            "sales_return[credited_document_id]",
                        )
                        .label("Credited invoice")
                        .placeholder("Search issued invoices")
                        .options(options)
                        .errors(
                            self.return_errors
                                .get(&ret.id)
                                .map(|e| e.under("credited_document_id", "Credited invoice"))
                                .unwrap_or_default(),
                        ),
                    )?);
                }
                if let Some(errors) = self.return_errors.get(&ret.id) {
                    fields.push(&render(
                        errors.summary(&format!("sales-return-{}-errors", ret.id), &[]),
                    )?);
                }
                let button = render(Button {
                    button_type: "submit",
                    body: Html::text("Retry"),
                    ..Button::default()
                })?;
                action = render(Form {
                    id: &format!("sales-return-{}-credit-form", ret.id),
                    event: "credit_return",
                    body: fields,
                    actions: button,
                    ..Form::default()
                })?;
            }
            rows.push(
                FlexRow::new(ret.id.to_string())
                    .cell("return_doc", Cell::text(&ret.return_number))
                    .cell("order", Cell::text(&ret.order_number))
                    .cell(
                        "currency",
                        Cell::text(ret.currency_code.as_deref().unwrap_or("—")),
                    )
                    .cell("date", Cell::text(dates::display_text(&ret.issue_date)))
                    .cell("reason", Cell::text(&ret.waiting_reason))
                    .slot("action", action),
            );
        }
        self.return_columns
            .load(&self.returns, |r| r.id.to_string());
        let mut table = FlexTable::new(
            "receivables-return-credits",
            self.return_columns.flex_columns(),
            rows,
        );
        table.zoom = self.return_columns.zoom;
        table.event = "return_grid";
        table.suggestions = self.return_columns.flex_suggestions();
        table.add_query = &self.return_columns.add_query;
        table.framed = false;
        table.caption = "Sales returns waiting for credit notes";
        body.push(&render(table)?);
        body.push(&render(Pagination {
            page_event: "return_page",
            filters_event: "return_filter",
            ..Pagination::new(
                "receivables-returns-pagination",
                PageCounts::new(self.return_list.page, 25, self.return_total),
                &[25],
            )
        })?);
        Ok(body)
    }
}
