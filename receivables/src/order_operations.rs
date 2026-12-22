//! Reviewed AI and page contracts for copied Commerce orders, delivery invoicing, and return credit notes.
use crate::{
    agent_operations::{decimal_text, failure},
    Receivables, MANAGE_DOCUMENTS, MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, CreatedRecord, Definitions, Handler, Operation, OperationClient, OperationFuture,
    ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::bank_numbers;
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Receivables>> = OnceLock::new();
pub(super) fn bind(owner: Arc<Receivables>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate receivables order binding".into()))
}
fn owner() -> bilibi_agent_api::Result<&'static Receivables> {
    OWNER.get().map(Arc::as_ref).ok_or(Error::Internal.into())
}
fn id(input: &Value, key: &str) -> bilibi_agent_api::Result<i64> {
    input[key]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or(Error::Invalid.into())
}
fn company(scope: &Scope, input: &Value) -> bilibi_agent_api::Result<i64> {
    bilibi_finance_ledger::company_input::target(scope, input)
}
fn opt_id(input: &Value, key: &str) -> bilibi_agent_api::Result<Option<i64>> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or(Error::Invalid.into()),
    }
}
fn list_input() -> Value {
    json!({"type":"object","required": [],"properties":{"company_id":{"type":"integer","minimum":1},"after":{"type":"integer","minimum":0},"page_size":{"type":"integer","minimum":1,"maximum":100}}})
}
fn page_input() -> Value {
    json!({"type":"object","required": [],"properties":{"company_id":{"type":"integer","minimum":1},"page":{"type":"integer","minimum":1}}})
}
fn order_invoice_input() -> Value {
    json!({
        "type":"object",
        "required": [],
        "properties":{
            "company_id":{"type":"integer","minimum":1},
            "sales_order_id":{
                "type":"integer",
                "minimum":1,
                "description":"Copied Finance sales order row ID from finance.receivables.sales_order.list. Supply either sales_order_id or order_id, not both."
            },
            "order_id":{
                "type":"integer",
                "minimum":1,
                "description":"Commerce sales order ID. Supply either sales_order_id or order_id, not both."
            },
            "series_id":{"type":"integer","minimum":1},
            "exchange_rate":{"type":"string","maxLength":40},
            "rate_type":{"type":"string","maxLength":32}
        }
    })
}
fn delivery_invoice_input() -> Value {
    json!({
        "type":"object",
        "required": [],
        "properties":{
            "company_id":{"type":"integer","minimum":1},
            "sales_delivery_id":{
                "type":"integer",
                "minimum":1,
                "description":"Copied Finance sales delivery row ID from finance.receivables.sales_delivery.list or .page. Supply either sales_delivery_id or delivery_id, not both."
            },
            "delivery_id":{
                "type":"integer",
                "minimum":1,
                "description":"Commerce delivery order ID. Supply either sales_delivery_id or delivery_id, not both."
            },
            "series_id":{"type":"integer","minimum":1},
            "exchange_rate":{"type":"string","maxLength":40},
            "rate_type":{"type":"string","maxLength":32}
        }
    })
}
fn return_credit_input() -> Value {
    json!({
        "type":"object",
        "required": ["sales_return_id"],
        "properties":{
            "company_id":{"type":"integer","minimum":1},
            "sales_return_id":{"type":"integer","minimum":1},
            "series_id":{"type":"integer","minimum":1},
            "credited_document_id":{"type":"integer","minimum":1},
            "exchange_rate":{"type":"string","maxLength":40},
            "rate_type":{"type":"string","maxLength":32}
        }
    })
}
fn output() -> Value {
    json!({"type":"object"})
}

struct Orders;
impl ReadHandler for Orders {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let rows = owner()?
                .sales_orders_on(
                    client,
                    scope,
                    company(scope, input)?,
                    input["after"].as_i64().unwrap_or(0),
                    input["page_size"].as_i64().unwrap_or(100),
                )
                .await
                .map_err(|e| failure(e, "lines"))?;
            Ok(json!({"next_after_id": rows.last().map(|r| r.id), "records": rows}).into())
        })
    }
}

struct Deliveries;
impl ReadHandler for Deliveries {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let rows = owner()?
                .sales_deliveries_on(
                    client,
                    scope,
                    company(scope, input)?,
                    input["after"].as_i64().unwrap_or(0),
                    input["page_size"].as_i64().unwrap_or(100),
                )
                .await
                .map_err(|e| failure(e, "lines"))?;
            Ok(json!({"next_after_id": rows.last().map(|r| r.id), "records": rows}).into())
        })
    }
}

struct DeliveryPage;
impl ReadHandler for DeliveryPage {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            Ok(owner()?
                .sales_delivery_page(
                    client,
                    scope,
                    company(scope, input)?,
                    input["page"].as_i64().unwrap_or(1),
                )
                .await
                .map_err(|e| failure(e, "lines"))?
                .into())
        })
    }
}

struct OrderInvoice;
impl WriteHandler for OrderInvoice {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: "finance.receivables.document",
            id_pointer: "/record/id",
        })
    }
    fn in_import_picker(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let mut review = owner()?
                .order_review(
                    client,
                    scope,
                    company(scope, input)?,
                    opt_id(input, "sales_order_id")?,
                    opt_id(input, "order_id")?,
                    input,
                )
                .await
                .map_err(|e| failure(e, "lines"))?;
            decimal_text(&mut review);
            crate::agent_operations::fence(
                client,
                &json!({"action":"invoice_sales_order","input":input,"review":review}),
                false,
            )
            .await?;
            bank_numbers::mask_for(scope, &mut review);
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(scope, input)?;
            let sales_order_id = opt_id(input, "sales_order_id")?;
            let order_id = opt_id(input, "order_id")?;
            let mut review = owner()?
                .order_review(tx.sql(), scope, company, sales_order_id, order_id, input)
                .await
                .map_err(|e| failure(e, "lines"))?;
            decimal_text(&mut review);
            crate::agent_operations::fence(
                tx.sql(),
                &json!({"action":"invoice_sales_order","input":input,"review":review}),
                true,
            )
            .await?;
            let document = owner()?
                .invoice_order_on(tx, scope, company, sales_order_id, order_id, input)
                .await
                .map_err(|e| failure(e, "lines"))?;
            let path = format!("/finance/receivables/invoices/{}", document.id);
            Ok(json!({
                "record": document,
                "page": path,
                "path": path
            })
            .into())
        })
    }
}

struct DeliveryInvoice;
impl WriteHandler for DeliveryInvoice {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: "finance.receivables.document",
            id_pointer: "/record/id",
        })
    }
    fn in_import_picker(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let mut review = owner()?
                .delivery_review(
                    client,
                    scope,
                    company(scope, input)?,
                    opt_id(input, "sales_delivery_id")?,
                    opt_id(input, "delivery_id")?,
                    input,
                )
                .await
                .map_err(|e| failure(e, "lines"))?;
            decimal_text(&mut review);
            crate::agent_operations::fence(
                client,
                &json!({"action":"invoice_sales_delivery","input":input,"review":review}),
                false,
            )
            .await?;
            bank_numbers::mask_for(scope, &mut review);
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(scope, input)?;
            let sales_delivery_id = opt_id(input, "sales_delivery_id")?;
            let delivery_id = opt_id(input, "delivery_id")?;
            let mut review = owner()?
                .delivery_review(
                    tx.sql(),
                    scope,
                    company,
                    sales_delivery_id,
                    delivery_id,
                    input,
                )
                .await
                .map_err(|e| failure(e, "lines"))?;
            decimal_text(&mut review);
            crate::agent_operations::fence(
                tx.sql(),
                &json!({"action":"invoice_sales_delivery","input":input,"review":review}),
                true,
            )
            .await?;
            let document = owner()?
                .invoice_delivery_on(tx, scope, company, sales_delivery_id, delivery_id, input)
                .await
                .map_err(|e| failure(e, "lines"))?;
            let path = format!("/finance/receivables/invoices/{}", document.id);
            Ok(json!({
                "record": document,
                "page": path,
                "path": path
            })
            .into())
        })
    }
}

struct ReturnsList;
impl ReadHandler for ReturnsList {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let rows = owner()?
                .sales_returns_on(
                    client,
                    scope,
                    company(scope, input)?,
                    input["after"].as_i64().unwrap_or(0),
                    input["page_size"].as_i64().unwrap_or(100),
                )
                .await
                .map_err(|e| failure(e, "lines"))?;
            Ok(json!({"next_after_id": rows.last().map(|r| r.id), "records": rows}).into())
        })
    }
}

struct ReturnPage;
impl ReadHandler for ReturnPage {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            Ok(owner()?
                .sales_return_page(
                    client,
                    scope,
                    company(scope, input)?,
                    input["page"].as_i64().unwrap_or(1),
                )
                .await
                .map_err(|e| failure(e, "lines"))?
                .into())
        })
    }
}

struct ReturnCredit;
impl WriteHandler for ReturnCredit {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: "finance.receivables.document",
            id_pointer: "/record/id",
        })
    }
    fn in_import_picker(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let mut review = owner()?
                .return_review(
                    client,
                    scope,
                    company(scope, input)?,
                    id(input, "sales_return_id")?,
                    input,
                )
                .await
                .map_err(|e| failure(e, "lines"))?;
            crate::agent_operations::fence(
                client,
                &json!({"action":"credit_sales_return","input":input,"review":review}),
                false,
            )
            .await?;
            bank_numbers::mask_for(scope, &mut review);
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(scope, input)?;
            let ret = id(input, "sales_return_id")?;
            let review = owner()?
                .return_review(tx.sql(), scope, company, ret, input)
                .await
                .map_err(|e| failure(e, "lines"))?;
            crate::agent_operations::fence(
                tx.sql(),
                &json!({"action":"credit_sales_return","input":input,"review":review}),
                true,
            )
            .await?;
            let document = owner()?
                .credit_return_on(tx, scope, company, ret, input)
                .await
                .map_err(|e| failure(e, "lines"))?;
            Ok(json!({
                "record": document,
                "page": format!("/finance/receivables/invoices/{}", document.id)
            })
            .into())
        })
    }
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "finance/receivables.order_operations",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions {
            operations: &[
                Operation {
                    key: "finance.receivables.sales_order.list",
                    title: "List copied sales orders",
                    summary: "Read copied confirmed sales orders kept as expected-order references, including quotation_id, currency_code, and any linked invoice. Commerce need not be mounted.",
                    keywords: &["sales", "order", "invoice", "commerce", "quote"],
                    capability: VIEW,
                    input: list_input,
                    output,
                    handler: Handler::Read(&Orders),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.receivables.sales_order.invoice",
                    title: "Prepare an invoice from a sales order",
                    summary: "Create a draft invoice from all lines of a confirmed sales order at the order price and currency, preserving the source order and quotation links. Works before delivery, together with delivery in one plan, or when recorded deliveries have not been invoiced yet (settling those deliveries). Refuses only if a delivery already has an active invoice (use finance.receivables.sales_delivery.invoice per remaining delivery instead). Repeating returns the same invoice, even if discarded.",
                    keywords: &["prepare", "invoice", "draft", "sales", "order", "quote", "commerce"],
                    capability: MANAGE_DOCUMENTS,
                    input: order_invoice_input,
                    output,
                    handler: Handler::SafeWrite(&OrderInvoice),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.receivables.sales_delivery.page",
                    title: "Read deliveries waiting for invoicing",
                    summary: "Read a bounded page of held or incomplete sales deliveries without an invoice, with reasons.",
                    keywords: &["sales", "delivery", "order", "invoice", "waiting", "held"],
                    capability: VIEW,
                    input: page_input,
                    output,
                    handler: Handler::Read(&DeliveryPage),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.receivables.sales_delivery.list",
                    title: "List deliveries for invoicing",
                    summary: "Read copied sales deliveries, their order, quotation, and invoice links, and held reasons. Commerce need not be mounted.",
                    keywords: &["sales", "delivery", "order", "invoice", "commerce"],
                    capability: VIEW,
                    input: list_input,
                    output,
                    handler: Handler::Read(&Deliveries),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.receivables.sales_delivery.invoice",
                    title: "Prepare or retry an invoice from a sales delivery",
                    summary: "Create (and auto-issue when configured) an invoice from delivered quantities at the confirmed order price and currency, preserving source delivery, order, and quotation links. Accepts sales_delivery_id or delivery_id. Repeating returns the same invoice, even if discarded.",
                    keywords: &["prepare", "invoice", "draft", "sales", "delivery", "order", "quote", "retry", "commerce"],
                    capability: MANAGE_DOCUMENTS,
                    input: delivery_invoice_input,
                    output,
                    handler: Handler::SafeWrite(&DeliveryInvoice),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.receivables.sales_return.page",
                    title: "Read sales returns waiting for credit notes",
                    summary: "Read a bounded page of held or incomplete sales returns without a credit note, with reasons.",
                    keywords: &["sales", "return", "credit", "note", "waiting", "held"],
                    capability: VIEW,
                    input: page_input,
                    output,
                    handler: Handler::Read(&ReturnPage),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.receivables.sales_return.list",
                    title: "List sales returns for credit notes",
                    summary: "Read copied sales returns, their order and credit note links, and held reasons. Commerce need not be mounted.",
                    keywords: &["sales", "return", "credit", "note", "commerce"],
                    capability: VIEW,
                    input: list_input,
                    output,
                    handler: Handler::Read(&ReturnsList),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.receivables.sales_return.credit",
                    title: "Prepare or retry a draft credit note from a sales return",
                    summary: "Create a draft customer credit note against the original issued invoice for returned quantities at the return prices and currency. Repeating returns the same draft.",
                    keywords: &["prepare", "credit", "note", "draft", "sales", "return", "retry", "commerce"],
                    capability: MANAGE_DOCUMENTS,
                    input: return_credit_input,
                    output,
                    handler: Handler::SafeWrite(&ReturnCredit),
                    channels: Channels::Every,
                    step_up: &[],
                },
            ],
            guides: &[],
        },
    )
}
