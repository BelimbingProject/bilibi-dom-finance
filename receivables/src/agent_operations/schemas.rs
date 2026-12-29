//! Input and output JSON schemas for Receivables agent operations.
use crate::Receivables;
use bilibi_finance_ledger::ListRequest;
use serde_json::{json, Value};

fn identifier() -> Value {
    json!({"type":"integer","minimum":1})
}
fn string(max: usize) -> Value {
    json!({"type":"string","maxLength":max})
}
fn boolean() -> Value {
    json!({"type":"boolean"})
}
fn day() -> Value {
    json!({"type":"string","format":"date"})
}
fn choice(values: &[&str]) -> Value {
    json!({"type":"string","enum":values})
}
fn object(required: &[&str], properties: Value) -> Value {
    json!({"type":"object","required":required,"properties":properties})
}
fn schema(required: &[&str], properties: Value) -> Value {
    let mut properties = properties.as_object().cloned().unwrap_or_default();
    properties.insert("company_id".into(), identifier());
    let required = required.to_vec();
    object(&required, Value::Object(properties))
}
fn complete_pins(value: Value) -> Value {
    value
}

pub(super) fn output() -> Value {
    json!({"type":"object","description":"Receivables record, cursor page, or deterministic review facts. Exact decimals are strings; dates are ISO. Committed path is the page of the record written, or the settings page for setup, series and tax codes."})
}
pub(super) fn target() -> Value {
    schema(&[], json!({}))
}
pub(super) fn invoicing_readiness() -> Value {
    schema(&[], json!({"as_of": day()}))
}
pub(super) fn invoicing_readiness_output() -> Value {
    object(
        &["company_id", "as_of", "ready", "items"],
        json!({
            "company_id": identifier(),
            "as_of": day(),
            "ready": boolean(),
            "items": {
                "type": "array",
                "items": object(
                    &["key", "title", "status", "detail", "href", "operation"],
                    json!({
                        "key": string(64),
                        "title": string(200),
                        "status": choice(&["ready", "missing", "optional"]),
                        "detail": string(500),
                        "href": string(200),
                        "operation": string(120)
                    })
                )
            },
            "next_fiscal_year": {"type": ["object", "null"]}
        }),
    )
}
pub(super) fn configure() -> Value {
    schema(
        &[],
        json!({
            "receivable_account_id": identifier(),
            "income_account_id": identifier(),
            "cash_discount_account_id": identifier(),
            "realized_fx_gain_account_id": identifier(),
            "realized_fx_loss_account_id": identifier(),
            "customer_deposit_account_id": identifier(),
            "counter_cash_account_id": identifier(),
            "counter_card_account_id": identifier(),
            "counter_qr_account_id": identifier(),
            "auto_issue_delivery_invoices": boolean(),
            "default_tax_code_id": identifier(),
            "clear_default_tax_code": boolean(),
            "create_default_series": {
                "type": "boolean",
                "description": "When true, also create standard numbering series (INV, CN, REC) for any kind without an active series whose code and prefix are unused."
            },
            "invoice_layout": object(&[], json!({
                "company_name": string(200),
                "registration_number": string(100),
                "tax_number": string(100),
                "payment_terms": string(2000),
                "bank_details": string(2000),
                "address": string(2000),
                "contact": string(500),
                "footer": string(4000)
            }))
        }),
    )
}
pub(super) fn series_create() -> Value {
    schema(
        &["code", "name", "kind"],
        json!({"code":string(50),"name":string(200),"kind":choice(Receivables::series_kinds()),"prefix":string(20),"number_width":{"type":"integer","minimum":1,"maximum":12},"active":boolean()}),
    )
}
pub(super) fn series_update() -> Value {
    schema(
        &["series_id"],
        json!({"series_id":identifier(),"name":string(200),"active":boolean()}),
    )
}
pub(super) fn tax_create() -> Value {
    schema(
        &["code", "name", "rate", "account_id"],
        json!({"code":string(50),"name":string(200),"rate":string(40),"account_id":identifier(),"active":boolean()}),
    )
}
pub(super) fn tax_update() -> Value {
    schema(
        &["tax_code_id"],
        json!({"tax_code_id":identifier(),"name":string(200),"account_id":identifier(),"active":boolean()}),
    )
}
fn customer_own_fields() -> Value {
    json!({"default_tax_code_id":identifier(),"clear_default_tax_code":boolean(),"payment_terms_days":{"type":"integer","minimum":0,"maximum":3650},"cash_discount_term_id":identifier(),"clear_cash_discount_term":boolean(),"active":boolean()})
}
fn company_creation() -> Value {
    object(
        &["name"],
        json!({
            "name":string(160),"code":string(255),"status":choice(&["active","pending"]),
            "legal_name":string(255),"registration_number":string(255),"tax_id":string(64),
            "email":string(254),"phone":string(64),"website":string(255),"jurisdiction":string(2),
            "parent_id":identifier(),"legal_entity_type_id":identifier(),
            "create_anyway":object(&["candidate_ids","reason"],json!({"candidate_ids":{"type":"array","items":identifier()},"reason":string(500)}))
        }),
    )
}
fn person_creation() -> Value {
    object(
        &["name", "kind"],
        json!({"name":string(160),"kind":choice(&["human","agent"]),"email":string(254),"phone":string(64)}),
    )
}
pub(super) fn customer_create() -> Value {
    let mut p = customer_own_fields();
    p["record_kind"] = choice(&["company", "person"]);
    p["record_id"] = identifier();
    p["new_company"] = company_creation();
    p["new_person"] = person_creation();
    schema(&[], p)
}
pub(super) fn customer_update() -> Value {
    let mut p = customer_own_fields();
    p["customer_id"] = identifier();
    schema(&["customer_id"], p)
}
pub(super) fn customers() -> Value {
    schema(
        &[],
        json!({
            "after":identifier(),
            "page_size":{"type":"integer","minimum":1,"maximum":100},
            "customer_ids":{"type":"array","items":identifier(),"description":"Only these customers."},
            "contacts":{"type":"boolean","description":"False leaves out email, phone, tax ID and registration number. Default true."},
            "finance_only":{"type":"boolean","description":"True answers only id, payment_terms_days, default_tax_code_id, cash_discount_term_id and active, with no Core read. Default false."}
        }),
    )
}
pub(super) fn contact_search() -> Value {
    schema(&["search"], json!({"search": {"type":"string"}}))
}
fn draft_fields() -> Value {
    json!({
        "series_id": identifier(),
        "customer_id": identifier(),
        "cash_discount_term_id": identifier(),
        "clear_cash_discount_term": boolean(),
        "credited_document_id": identifier(),
        "currency_code": string(16),
        "exchange_rate": string(40),
        "rate_type": string(32),
        "issue_date": string(10),
        "due_date": string(10),
        "description": string(500),
        "lines": {
            "type": "array",
            "items": object(&["description", "quantity", "unit_price"], json!({
                "description": string(500),
                "quantity": string(40),
                "unit_price": string(40),
                "price_includes_tax": boolean(),
                "account_id": identifier(),
                "tax_code_id": identifier(),
                "tariff_code": string(32),
                "tax_code": string(40),
                "tax_rate": string(40),
                "dimensions": {"type":"array","description":"Active analytical dimension values for this line. Checked against the account's requirement rules when the document posts.","items": object(&["dimension_id", "value_id"], json!({"dimension_id": identifier(), "value_id": identifier()}))}
            }))
        }
    })
}
pub(super) fn draft_create() -> Value {
    let mut p = draft_fields();
    p["kind"] = choice(Receivables::document_kinds());
    // series_id and customer_id stay accepted. A Commerce source may omit both:
    // the default active series is used, and customer_record_* is the Core party.
    p["source_kind"] = choice(&["commerce/quotation", "commerce/sales_order"]);
    p["source_id"] = identifier();
    p["customer_record_kind"] = choice(&["company", "person"]);
    p["customer_record_id"] = identifier();
    schema(&["kind"], p)
}
pub(super) fn draft_update() -> Value {
    let mut p = draft_fields();
    p["document_id"] = identifier();
    schema(&["document_id"], p)
}
pub(super) fn document() -> Value {
    schema(&["document_id"], json!({"document_id":identifier()}))
}
pub(super) fn document_issue() -> Value {
    schema(
        &["document_id"],
        json!({
            "document_id": identifier(),
            "exchange_rate": string(40),
            "rate_type": string(32)
        }),
    )
}
pub(super) fn dated_document() -> Value {
    let mut s = document();
    s["properties"]["as_of"] = json!({"type":"string","format":"date"});
    for key in [
        "through_entry_number",
        "through_opening_batch_id",
        "through_settlement_number",
    ] {
        s["properties"][key] = json!({"type":"integer","minimum":0});
    }
    complete_pins(s)
}
pub(super) fn payment() -> Value {
    schema(&["payment_id"], json!({"payment_id":identifier()}))
}
pub(super) fn customer() -> Value {
    schema(&["customer_id"], json!({"customer_id":identifier()}))
}
pub(super) fn payment_record() -> Value {
    schema(
        &[
            "series_id",
            "customer_id",
            "payment_date",
            "amount",
            "deposit_account_id",
            "allocations",
        ],
        json!({
            "series_id": identifier(),
            "customer_id": identifier(),
            "payment_date": day(),
            "amount": string(40),
            "currency_code": string(16),
            "exchange_rate": string(40),
            "rate_type": string(32),
            "deposit_account_id": identifier(),
            "reference": string(100),
            "description": string(500),
            "allocations": {
                "type": "array",
                "items": object(&["document_id", "amount"], json!({
                    "document_id": identifier(),
                    "amount": string(40),
                    "discount_amount": string(40),
                    "cash_discount_term_id": identifier(),
                    "apply_cash_discount": boolean()
                }))
            }
        }),
    )
}
pub(super) fn payment_reverse() -> Value {
    schema(
        &["payment_id", "reversal_date", "reason"],
        json!({"payment_id":identifier(),"reversal_date":day(),"reason":string(500)}),
    )
}
pub(super) fn write_off_submit() -> Value {
    schema(
        &[
            "document_id",
            "entry_date",
            "amount",
            "offset_account_id",
            "reason",
            "evidence",
        ],
        json!({"document_id":identifier(),"entry_date":day(),"amount":string(40),"offset_account_id":identifier(),"reason":string(500),"evidence":string(500)}),
    )
}
pub(super) fn write_off_decide() -> Value {
    schema(
        &["write_off_id", "reason"],
        json!({"write_off_id":identifier(),"reason":string(500)}),
    )
}
pub(super) fn write_off_reverse() -> Value {
    schema(
        &["write_off_id", "reason", "reversal_date"],
        json!({"write_off_id":identifier(),"reason":string(500),"reversal_date":day()}),
    )
}
pub(super) fn codes() -> Value {
    schema(
        &[],
        json!({"after_code":string(50),"page_size":{"type":"integer","minimum":1,"maximum":100}}),
    )
}
fn page_fields() -> Value {
    json!({"after":identifier(),"page_size":{"type":"integer","minimum":1,"maximum":100}})
}
pub(super) fn history() -> Value {
    schema(&[], page_fields())
}
pub(super) fn documents() -> Value {
    let mut p = page_fields();
    p["source"] = choice(&["ordinary", "opening", "sales_order"]);
    p["kind"] = choice(&["invoice", "credit_note", "opening_credit"]);
    p["status"] = choice(&["draft", "issued", "discarded"]);
    p["customer_id"] = identifier();
    schema(&[], p)
}
pub(super) fn document_page() -> Value {
    schema(
        &[],
        json!({
            "source":choice(&["ordinary","opening","sales_order"]),
            "kind":choice(&["invoice","credit_note","opening_credit"]),
            "status":{"type":"string","enum":["draft","issued","unpaid","overdue","paid","discarded"],"description":"unpaid: issued invoices still owed, overdue ones included. overdue: unpaid and due before as_of. paid: issued invoices with nothing owed."},
            "as_of":{"type":"string","format":"date","description":"The day overdue is counted against: today where the company is. Defaults to today in UTC."},
            "customer_id":identifier(),
            "search":string(255),
            "sort":choice(&["number","issue_date","due_date","total"]),
            "direction":choice(&["asc","desc"]),
            "page":{"type":"integer","minimum":1},
            "page_size":{"type":"integer","enum":[25,50,100]}
        }),
    )
}
pub(super) fn document_summary() -> Value {
    schema(
        &[],
        json!({"as_of":{"type":"string","format":"date","description":"The day overdue is counted against: today where the company is. Defaults to today in UTC."}}),
    )
}
pub(super) fn send_invoice() -> Value {
    schema(
        &["document_id", "recipient", "subject", "body"],
        json!({"document_id":identifier(), "recipient":string(254), "subject":string(200), "body":string(16000)}),
    )
}
pub(super) fn aging() -> Value {
    complete_pins(schema(
        &["as_of"],
        json!({"as_of":day(),"through_entry_number":{"type":"integer","minimum":0},"through_opening_batch_id":{"type":"integer","minimum":0},"through_settlement_number":{"type":"integer","minimum":0},"bucket_days":{"type":"array","items":{"type":"integer","minimum":1,"maximum":36500}}}),
    ))
}
pub(super) fn payments() -> Value {
    let mut p = ListRequest::schema(&["number", "payment_date", "amount"]);
    p["customer_id"] = identifier();
    p["status"] = choice(&["posted", "reversed"]);
    p["document_id"] = identifier();
    p["document_id"]["description"] = json!("Only receipts applied to this invoice.");
    p["names"] = boolean();
    p["names"]["description"] =
        json!("False leaves out customer_code and customer_name and answers faster. Default true.");
    schema(&[], p)
}
