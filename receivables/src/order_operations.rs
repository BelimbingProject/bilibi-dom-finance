//! Reviewed AI and page contracts for copied Commerce orders, delivery invoicing, and return credit notes.
use crate::{agent_operations::failure, Receivables, MANAGE_DOCUMENTS, MODULE, VIEW};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, ReadHandler,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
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
fn list_input() -> Value {
    json!({"type":"object","required":["company_id"],"properties":{"company_id":{"type":"integer","minimum":1},"after":{"type":"integer","minimum":0},"page_size":{"type":"integer","minimum":1,"maximum":100}}})
}
fn page_input() -> Value {
    json!({"type":"object","required":["company_id"],"properties":{"company_id":{"type":"integer","minimum":1},"page":{"type":"integer","minimum":1}}})
}
fn delivery_invoice_input() -> Value {
    json!({
        "type":"object",
        "required":["company_id","sales_delivery_id"],
        "properties":{
            "company_id":{"type":"integer","minimum":1},
            "sales_delivery_id":{"type":"integer","minimum":1},
            "series_id":{"type":"integer","minimum":1},
            "exchange_rate":{"type":"string","maxLength":40},
            "rate_type":{"type":"string","maxLength":32}
        }
    })
}
fn return_credit_input() -> Value {
    json!({
        "type":"object",
        "required":["company_id","sales_return_id"],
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
                    id(input, "company_id")?,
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
                    id(input, "company_id")?,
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
                    id(input, "company_id")?,
                    input["page"].as_i64().unwrap_or(1),
                )
                .await
                .map_err(|e| failure(e, "lines"))?
                .into())
        })
    }
}

struct DeliveryInvoice;
impl WriteHandler for DeliveryInvoice {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let review = owner()?
                .delivery_review(
                    client,
                    scope,
                    id(input, "company_id")?,
                    id(input, "sales_delivery_id")?,
                    input,
                )
                .await
                .map_err(|e| failure(e, "lines"))?;
            crate::agent_operations::fence(
                client,
                &json!({"action":"invoice_sales_delivery","input":input,"review":review}),
                false,
            )
            .await?;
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
            let company = id(input, "company_id")?;
            let delivery = id(input, "sales_delivery_id")?;
            let review = owner()?
                .delivery_review(tx.sql(), scope, company, delivery, input)
                .await
                .map_err(|e| failure(e, "lines"))?;
            crate::agent_operations::fence(
                tx.sql(),
                &json!({"action":"invoice_sales_delivery","input":input,"review":review}),
                true,
            )
            .await?;
            let document = owner()?
                .invoice_delivery_on(tx, scope, company, delivery, input)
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
                    id(input, "company_id")?,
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
                    id(input, "company_id")?,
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
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let review = owner()?
                .return_review(
                    client,
                    scope,
                    id(input, "company_id")?,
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
            let company = id(input, "company_id")?;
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
                    summary: "Read copied confirmed sales orders kept as expected-order references. Commerce need not be mounted.",
                    keywords: &[],
                    capability: VIEW,
                    input: list_input,
                    output,
                    handler: Handler::Read(&Orders),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: "finance.receivables.sales_delivery.page",
                    title: "Read deliveries waiting for invoicing",
                    summary: "Read a bounded page of held or incomplete sales deliveries without an invoice, with reasons.",
                    keywords: &[],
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
                    summary: "Read copied sales deliveries, their order and invoice links, and held reasons. Commerce need not be mounted.",
                    keywords: &[],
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
                    summary: "Create (and auto-issue when configured) an invoice from delivered quantities at the confirmed order price and currency. Repeating returns the same invoice, even if discarded.",
                    keywords: &[],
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
                    keywords: &[],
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
                    keywords: &[],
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
                    keywords: &[],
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
