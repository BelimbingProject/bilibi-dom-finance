//! The input and output schemas of the Payables operations.
use super::*;

pub(super) fn identifier() -> Value {
    json!({"type":"integer","minimum":1})
}
pub(super) fn string(max: usize) -> Value {
    json!({"type":"string","maxLength":max})
}
pub(super) fn day() -> Value {
    json!({"type":"string","format":"date"})
}
pub(super) fn boolean() -> Value {
    json!({"type":"boolean"})
}
fn object(required: &[&str], props: Value) -> Value {
    json!({"type":"object","required":required,"properties":props})
}
pub(super) fn company(scope: &Scope, input: &Value) -> Result<i64> {
    bilibi_finance_ledger::company_input::target(scope, input)
        .map_err(|_| PayablesError::InvalidOption)
}
pub(super) fn schema(required: &[&str], props: Value) -> Value {
    let mut props = props.as_object().cloned().unwrap_or_default();
    props.insert("company_id".into(), identifier());
    let required = required.to_vec();
    object(&required, json!(props))
}
fn complete_pins(value: Value) -> Value {
    // The operation schema dialect has no cross-field combinators. The facade
    // validates that callers supply all three accounting pins or none.
    value
}
pub(super) fn aging() -> Value {
    complete_pins(schema(
        &["as_of"],
        json!({"as_of":day(),"through_entry_number":{"type":"integer","minimum":0},"through_opening_batch_id":{"type":"integer","minimum":0},"through_settlement_number":{"type":"integer","minimum":0},"bucket_days":{"type":"array","items":{"type":"integer","minimum":1,"maximum":36500}}}),
    ))
}
pub(super) fn output() -> Value {
    json!({"type":"object","description":"Payables records or normalized review facts. Amounts and rates are exact decimal strings; dates are ISO dates. Generated IDs, numbers and timestamps exist only after commit. No Payables page is added by these operations; committed path is null."})
}
pub(super) fn settings_schema() -> Value {
    let t = object(
        &["kind", "value"],
        json!({"kind":{"type":"string","enum":["percent","amount"]},"value":string(25)}),
    );
    schema(
        &[],
        json!({
            "payable_account_id": identifier(),
            "quantity_tolerance": t,
            "price_tolerance": t,
            "clear_quantity_tolerance": boolean(),
            "clear_price_tolerance": boolean(),
            "realized_fx_gain_account_id": identifier(),
            "realized_fx_loss_account_id": identifier(),
            "clear_realized_fx_gain_account": boolean(),
            "clear_realized_fx_loss_account": boolean(),
            "supplier_advance_account_id": identifier(),
            "clear_supplier_advance_account": boolean(),
            "reason": string(500),
        }),
    )
}
pub(super) fn bank_account_schema() -> Value {
    schema(
        &["ledger_account_id"],
        json!({
            "ledger_account_id": identifier(),
            "bank_account_number": string(64),
            "bank_code": string(32),
            "payer_id": string(64),
            "clear_bank_account_number": boolean(),
            "clear_bank_code": boolean(),
            "clear_payer_id": boolean(),
        }),
    )
}
pub(super) fn tax_schema(update: bool) -> Value {
    if update {
        schema(
            &["tax_code_id"],
            json!({"tax_code_id":identifier(),"name":string(200),"rate":string(25),"account_id":identifier(),"active":boolean(),"reason":string(500)}),
        )
    } else {
        schema(
            &["code", "name", "rate", "account_id"],
            json!({"code":string(50),"name":string(200),"rate":string(25),"account_id":identifier(),"active":boolean(),"reason":string(500)}),
        )
    }
}
pub(super) fn document_schema(note: bool) -> Value {
    let line = object(
        &["description", "account_id", "amount"],
        json!({"description":string(500),"account_id":{"type":"integer","minimum":1,"description":"An active postable account. If none fits this line, propose finance.ledger.account.create (code, name, type, group) in its own review, then use its returned ID (no $ref); if the person cannot manage accounts, say who must add it."},"amount":string(25),"tax_code_id":identifier(),"external_order_line_id":string(100),"order_line_id":identifier(),"quantity":string(25),"tariff_code":string(32),"dimensions":{"type":"array","description":"Active analytical dimension values for this expense line. Checked against the account's requirement rules when the document posts.","items":{"type":"object","required":["dimension_id","value_id"],"properties":{"dimension_id":identifier(),"value_id":identifier()}}}}),
    );
    let tax = object(
        &["tax_code_id", "tax_amount"],
        json!({"tax_code_id":identifier(),"tax_amount":string(25)}),
    );
    let mut props = json!({
        "party_document_number": string(100),
        "document_date": day(),
        "due_date": day(),
        "currency_code": {
            "type": "string",
            "maxLength": 3,
            "description": if note {
                "Optional 3-letter currency code. Omit to inherit the corrected bill's currency; if supplied, must match the corrected bill's currency."
            } else {
                "Optional 3-letter ISO currency code; defaults to the company's book currency."
            },
        },
        "exchange_rate": {
            "type": "string",
            "maxLength": 32,
            "description": if note {
                "Optional positive decimal string. Omit to inherit the corrected bill's exchange rate; if supplied, must match the corrected bill's exchange rate."
            } else {
                "Optional positive decimal string (1 currency = rate book currency). Omit on foreign-currency bills to use the company's Ledger spot rate on or before document_date."
            },
        },
        "description": string(500),
        "lines": {"type":"array","items":line},
        "tax_lines": {"type":"array","items":tax},
    });
    if note {
        props["bill_id"] = identifier();
        schema(&["bill_id", "document_date", "lines"], props)
    } else {
        props["vendor_id"] = identifier();
        schema(
            &[
                "vendor_id",
                "party_document_number",
                "document_date",
                "lines",
            ],
            props,
        )
    }
}
pub(super) fn bill_create_schema() -> Value {
    let mut schema = document_schema(false);
    schema["properties"]["attachments"] = bill_attachments::schema_property();
    schema["properties"]["request_key"] = bill_attachments::request_key_property();
    schema
}
pub(super) fn replace_schema() -> Value {
    let mut schema = document_schema(false);
    schema["properties"]["document_id"] = identifier();
    schema["required"]
        .as_array_mut()
        .expect("required list")
        .push(json!("document_id"));
    schema
}
pub(super) fn payment_schema() -> Value {
    schema(
        &["payment_date", "paid_from_account_id", "allocations"],
        json!({
            "payment_date": day(),
            "vendor_id": identifier(),
            "supplier_key": string(100),
            "paid_from_account_id": identifier(),
            "exchange_rate": string(32),
            "reference": string(100),
            "description": string(500),
            "allocations": {"type":"array","items":object(&["document_id","amount"],json!({"document_id":identifier(),"amount":string(25)}))},
            "already_paid": {"type":"boolean","description":"True when the supplier was already paid by cheque, cash or online banking, so the payment never joins a payment batch. Defaults to false."},
        }),
    )
}
pub(super) fn document_id() -> Value {
    schema(&["document_id"], json!({"document_id":identifier()}))
}
pub(super) fn request_id() -> Value {
    schema(&["request_id"], json!({"request_id":identifier()}))
}
pub(super) fn payment_id() -> Value {
    schema(&["payment_id"], json!({"payment_id":identifier()}))
}
pub(super) fn document_page_schema() -> Value {
    schema(&[], crate::document_page::page_schema_props())
}
pub(super) fn document_summary_schema() -> Value {
    schema(
        &[],
        json!({"as_of":{"type":"string","format":"date","description":"The day overdue is counted against: today where the company is. Defaults to today in UTC."}}),
    )
}
pub(super) fn vendor_schema(update: bool) -> Value {
    let mut props = json!({
        "payment_terms_days": {"type":"integer","minimum":0,"maximum":3650},
        "payable_account_id": identifier(),
        "expense_account_id": identifier(),
        "tax_code_id": identifier(),
        "clear_payable_account": boolean(),
        "clear_expense_account": boolean(),
        "clear_tax_code": boolean(),
        "bank_account_number": string(64),
        "bank_code": string(32),
        "payee_id": string(64),
        "national_id": string(64),
        "clear_bank_account_number": boolean(),
        "clear_bank_code": boolean(),
        "clear_payee_id": boolean(),
        "clear_national_id": boolean(),
        "active": boolean(),
    });
    let mut required = vec![];
    if !update {
        props["record_kind"] = json!({"type":"string","enum":["company","person"]});
        props["record_id"] = identifier();
        props["new_company"] = json!({"type":"object","required":["name"],"properties":{"name":string(160),"registration_number":string(255),"tax_id":string(64),"email":string(254),"phone":string(64),"create_anyway":{"type":"object"}}});
        props["new_person"] = json!({"type":"object","required":["name","kind"],"properties":{"name":string(160),"kind":json!({"type":"string","enum":["human","agent"]}),"email":string(254),"phone":string(64)}});
    }
    if update {
        props["vendor_id"] = identifier();
        required.push("vendor_id");
    }
    schema(&required, props)
}
pub(super) fn vendor_page_schema() -> Value {
    schema(
        &[],
        json!({
            "search": {"type":"string","description":"Matches anywhere in the code or name, ignoring case, across every supplier."},
            "page": identifier(),
            "page_size": {"type":"integer","minimum":1,"maximum":100},
            "as_of": {"type":"string","format":"date","description":"The day billing addresses are read for. Default today."},
        }),
    )
}
pub(super) fn list_schema(kind: &str) -> Value {
    let mut props = json!({"after_id":{"type":"integer","minimum":0},"page_size":{"type":"integer","minimum":1,"maximum":100}});
    if kind == "vendor" {
        props["contacts"] = json!({"type":"boolean","description":"False leaves out email, phone, tax ID and registration number. Default true."});
    }
    if kind != "tax" && kind != "vendor" {
        props["party_key"] = string(100);
        props["vendor_id"] = identifier();
    }
    if kind == "document" {
        props["status"] =
            json!({"type":"string","enum":["draft","approved","held","posted","voided"]});
        props["document_type"] =
            json!({"type":"string","enum":["bill","debit_note","opening_credit"]});
        props["corrects_document_id"] = identifier();
        props["source"] = json!({"type":"string","enum":["ordinary","opening"]});
    }
    if kind == "request" {
        props["status"] = json!({"type":"string","enum":["submitted","posted","rejected"]});
    }
    if kind == "request" || kind == "payment" {
        props["newest_first"] = boolean();
    }
    schema(&[], props)
}

pub(super) fn dated_document() -> Value {
    let mut s = document_id();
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
