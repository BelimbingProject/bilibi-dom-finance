//! JSON input and output schemas for `finance.ledger.*` agent operations.
use crate::dimensions::with_dimensions;
use serde_json::{json, Value};

fn identifier() -> Value {
    json!({"type":"integer","minimum":1})
}
fn string(max: usize) -> Value {
    json!({"type":"string","maxLength":max})
}
fn day() -> Value {
    json!({"type":"string","format":"date"})
}
fn balance() -> Value {
    json!({"type":"boolean","description":"On at most one line, instead of debit and credit: the line takes the debit or credit that balances the other lines. The preview shows the figure."})
}
fn boolean() -> Value {
    json!({"type":"boolean"})
}
fn schema(required: &[&str], properties: Value) -> Value {
    let mut properties = properties.as_object().cloned().unwrap_or_default();
    properties.insert("company_id".into(), identifier());
    let required = required.to_vec();
    json!({"type":"object","required":required,"properties":properties})
}
pub(crate) fn output() -> Value {
    json!({"type":"object","description":"Ledger records or deterministic review facts. Exact amounts are decimal strings. A write commits no page path; it answers null."})
}
pub(crate) fn book_schema() -> Value {
    schema(
        &["currency_code"],
        json!({"currency_code":{"type":"string","maxLength":3,"description":"A currency from finance.ledger.book.currencies, by its three-letter code. Permanent."},"minor_units":{"type":"integer","minimum":0,"maximum":4,"description":"Decimal places. Omit to use the currency's ISO 4217 standard, which the review shows; a different value is allowed and flagged as nonstandard. Required when the currency list is unavailable. Permanent."},"separation_required":{"type":"boolean","description":"True: someone else must approve bills, payments and other Finance records. False: the preparer may approve their own, which needs finance.ledger.duty-separation.manage. Omit for false when the opener holds that permission, else true. A company's saved setting stands."},"approval_reason":string(500)}),
    )
}
pub(crate) fn account_schema() -> Value {
    schema(
        &["code", "name", "account_type"],
        json!({"code":string(50),"name":string(200),"account_type":{"type":"string","enum":["asset","liability","equity","income","expense"]},"parent_id":identifier(),"active":boolean(),"retained_earnings":boolean()}),
    )
}
pub(crate) fn group_schema() -> Value {
    schema(
        &["code", "name", "account_type"],
        json!({"code":string(50),"name":string(200),"account_type":{"type":"string","enum":["asset","liability","equity","income","expense"]},"parent_id":identifier()}),
    )
}
pub(crate) fn group_change_schema() -> Value {
    schema(
        &["account_id"],
        json!({"account_id":identifier(),"name":string(200),"parent_id":identifier(),"clear_parent":boolean()}),
    )
}
pub(crate) fn save_template_schema() -> Value {
    schema(
        &["key", "name", "description"],
        json!({"key":string(64),"name":string(200),"description":string(1000),"optional_group_codes":{"type":"array","items":string(50)}}),
    )
}
pub(crate) fn propose_template_schema() -> Value {
    schema(
        &[],
        json!({"template":string(100),"clear":{"type":"boolean"}}),
    )
}
pub(crate) fn template_schema() -> Value {
    schema(
        &["template"],
        json!({"template":string(100),"sections":{"type":"array","items":string(100)}}),
    )
}
pub(crate) fn change_schema() -> Value {
    schema(
        &["account_id"],
        json!({"account_id":identifier(),"name":string(200),"parent_id":identifier(),"clear_parent":boolean(),"active":boolean(),"retained_earnings":boolean()}),
    )
}
fn line_schema() -> Value {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "required": ["account_id"],
            "properties": {
                "account_id": {"type":"integer","minimum":1,"description":"An active postable account. If none fits this line, propose finance.ledger.account.create (code, name, type, group) in its own review, then use its returned ID (no $ref); if the person cannot manage accounts, say who must add it."},
                "debit": string(25),
                "credit": string(25),
                "transaction_currency_code": string(3),
                "exchange_rate": string(32),
                "rate_type": string(32),
                "transaction_debit": string(25),
                "transaction_credit": string(25),
                "balance": balance(),
                "description": string(500),
                "dimensions": {"type":"array","description":"Active analytical dimension values for this line. Checked against the account's requirement rules when the journal is submitted and again when it posts.","items":{"type":"object","required":["dimension_id","value_id"],"properties":{"dimension_id":identifier(),"value_id":identifier()}}}
            }
        }
    })
}
pub(crate) fn submit_schema() -> Value {
    schema(
        &["entry_date", "description", "lines"],
        json!({"entry_date":day(),"description":string(500),"reference":string(100),"lines":line_schema()}),
    )
}
pub(crate) fn withdraw_schema() -> Value {
    schema(
        &["journal_id"],
        json!({"journal_id":identifier(),"reason":string(500)}),
    )
}
pub(crate) fn replace_schema() -> Value {
    schema(
        &["journal_id", "entry_date", "description", "lines"],
        json!({"journal_id":identifier(),"reason":string(500),"entry_date":day(),"description":string(500),"reference":string(100),"lines":line_schema()}),
    )
}
pub(crate) fn opening_schema() -> Value {
    schema(
        &[
            "conversion_date",
            "currency_code",
            "source_reference",
            "csv",
        ],
        json!({
            "conversion_date":{"type":"string","format":"date","description":"First date Bilibi owns transaction processing; use the source closing trial balance immediately before it."},
            "currency_code":{"type":"string","maxLength":3,"description":"Must match the book currency exactly; no currency conversion."},
            "source_reference":{"type":"string","maxLength":100,"description":"Permanent source export/batch identifier. Identical retries return the recorded journal."},
            "replaces_journal_id":{"type":"integer","minimum":1,"description":"Optional. The waiting opening journal you submitted, to correct: it is withdrawn and this submission becomes the book's opening, needing its own approval. Use a new source_reference. Omit for a first submission, or after the earlier opening was rejected or withdrawn."},
            "csv":{"type":"string","maxLength":131072,"description":"UTF-8 CSV with header source_id,account_code,debit,credit, then optional dimension:<dimension code> columns per analytical dimension that splits a balance (a cell holds a value code, or is blank); 2–500 nonzero rows, unique source IDs, existing active postable account codes, one positive ungrouped amount per row. At most 128 KiB."}
        }),
    )
}
pub(crate) fn journal_schema() -> Value {
    schema(&["journal_id"], json!({"journal_id":identifier()}))
}
pub(crate) fn reject_schema() -> Value {
    schema(
        &["journal_id", "reason"],
        json!({"journal_id":identifier(),"reason":string(500)}),
    )
}
pub(crate) fn reverse_schema() -> Value {
    schema(
        &["entry_id", "entry_date", "description"],
        json!({"entry_id":identifier(),"entry_date":day(),"description":string(500),"reference":string(100)}),
    )
}
pub(crate) fn open_year_schema() -> Value {
    schema(&[], json!({"start_date":day(),"end_date":day()}))
}
pub(crate) fn period_schema() -> Value {
    schema(
        &["period_id"],
        json!({"period_id":identifier(),"reason":string(500)}),
    )
}
pub(crate) fn reopen_period_schema() -> Value {
    schema(
        &["period_id", "reason"],
        json!({"period_id":identifier(),"reason":string(500)}),
    )
}
pub(crate) fn close_year_schema() -> Value {
    schema(
        &["fiscal_year_id"],
        json!({"fiscal_year_id":identifier(),"description":string(500),"reference":string(100)}),
    )
}
pub(crate) fn reopen_year_schema() -> Value {
    schema(
        &["fiscal_year_id", "reason"],
        json!({"fiscal_year_id":identifier(),"reason":string(500)}),
    )
}
pub(crate) fn lock_year_schema() -> Value {
    schema(
        &["fiscal_year_id"],
        json!({"fiscal_year_id":identifier(),"reason":string(500)}),
    )
}
pub(crate) fn target_schema() -> Value {
    schema(&[], json!({}))
}
pub(crate) fn accounts_schema() -> Value {
    schema(
        &[],
        json!({"after_code":string(50),"page_size":{"type":"integer","minimum":1,"maximum":100}}),
    )
}
pub(crate) fn journals_schema() -> Value {
    schema(
        &[],
        json!({"status":{"type":"string","enum":["submitted","approved","posted","rejected","withdrawn"]},"after":{"type":"integer","minimum":0},"page_size":{"type":"integer","minimum":1,"maximum":100}}),
    )
}
pub(crate) fn journal_list_schema() -> Value {
    schema(
        &[],
        json!({"from":day(),"to":day(),"status":string(32),"source":string(100),"recording":{"type":"string","enum":["on_time","approaching","late","unposted"]},"review":{"type":"string","enum":["pending","reviewed"]},"after_time":string(32),"after_id":identifier(),"after_kind":string(16),"account_id":identifier(),"through_entry_number":{"type":"integer","minimum":0},"search":string(100),"page_size":{"type":"integer","minimum":1,"maximum":100}}),
    )
}
pub(crate) fn late_review_schema() -> Value {
    schema(
        &["entry_id", "reason"],
        json!({"entry_id":identifier(), "reason":string(500)}),
    )
}
pub(crate) fn entry_schema() -> Value {
    schema(&["entry_id"], json!({"entry_id":identifier()}))
}
pub(crate) fn entries_schema() -> Value {
    schema(
        &[],
        with_dimensions(
            json!({"from":day(),"to":day(),"after_date":day(),"after_id":identifier(),"account_id":identifier(),"through_entry_number":{"type":"integer","minimum":0},"exclude_closing":boolean(),"page_size":{"type":"integer","minimum":1,"maximum":100}}),
            false,
        ),
    )
}
fn as_of_properties() -> Value {
    json!({"as_of":day(),"through_entry_number":{"type":"integer","minimum":0}})
}
pub(crate) fn chart_balance_schema() -> Value {
    schema(&["as_of"], as_of_properties())
}
pub(crate) fn trial_balance_schema() -> Value {
    schema(&["as_of"], with_dimensions(as_of_properties(), true))
}
pub(crate) fn currencies_schema() -> Value {
    schema(
        &[],
        json!({"search":{"type":"string","maxLength":100,"description":"Part of a currency code or name."}}),
    )
}
pub(crate) fn years_schema() -> Value {
    schema(
        &[],
        json!({"status":{"type":"string","enum":["open","closed","locked"]},"after_start_date":day(),"page_size":{"type":"integer","minimum":1,"maximum":100}}),
    )
}
pub(crate) fn year_readiness_schema() -> Value {
    schema(&[], json!({"as_of":day(),"require_period":boolean()}))
}
