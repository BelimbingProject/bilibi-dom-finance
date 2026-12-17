//! The company a company-scoped agent operation acts on.
//!
//! A company-scoped operation's `company_id` is optional: when the caller
//! omits it, the operation acts in the connection's active work company
//! ([`Scope::current_company`]), the same company the Platform decides its
//! capability against. An operation that genuinely cannot use the work
//! company keeps `company_id` required and says why in its own error.
//!
//! Shared helper for every Finance module's operation handlers:
//! `let input = &bilibi_finance_ledger::company_input::resolved(scope, input)?;`
//! and, in its input schema, `company_input::optional(&mut schema);`.

use bilibi_tenancy::Scope;
use serde_json::{json, Value};

/// The acting company named by `input`, else the scope's active work company.
///
/// The refusal says both ways to supply one, so a caller with no work company
/// is not left guessing why an omitted `company_id` failed.
pub fn target(scope: &Scope, input: &Value) -> Result<i64, bilibi_agent_api::Error> {
    input
        .get("company_id")
        .and_then(Value::as_i64)
        .or_else(|| scope.current_company().map(|company| company.get()))
        .ok_or_else(|| {
            bilibi_agent_api::invalid(
                "company_id",
                "Pass company_id, or switch to a company with core.agent.company.switch.",
            )
        })
}

/// `input` with `company_id` filled from the scope's active work company when
/// the caller omitted it. An explicit `company_id` is kept as given.
pub fn resolved(scope: &Scope, input: &Value) -> Result<Value, bilibi_agent_api::Error> {
    let mut input = input.clone();
    input["company_id"] = json!(target(scope, &input)?);
    Ok(input)
}

/// Makes `company_id` optional in a company-scoped input schema. The
/// property and its type stay documented; only the requirement goes, and the
/// property says what an omitted id means.
pub fn optional(schema: &mut Value) {
    if let Some(required) = schema.get_mut("required").and_then(Value::as_array_mut) {
        required.retain(|field| field != "company_id");
    }
    if let Some(company) = schema
        .get_mut("properties")
        .and_then(|properties| properties.get_mut("company_id"))
        .filter(|company| company.is_object())
    {
        if company.get("description").is_none() {
            company["description"] =
                json!("The company to act in. Omit it to use your active work company.");
        }
    }
}

/// [`target`] as a ledger-owned operation reports it: the ledger's own field
/// refusal, in the same words as the agent door.
pub fn ledger_target(scope: &Scope, input: &Value) -> crate::Result<i64> {
    target(scope, input).map_err(|_| {
        crate::LedgerError::Invalid(vec![crate::FieldError::new(
            "company_id",
            "Pass company_id, or switch to a company with core.agent.company.switch.",
        )])
    })
}
