//! A usual tax code is a suggestion for new invoice lines. Saved lines and
//! tax agreed on a sale never follow later changes to the suggestion.
use crate::{invalid, store, validation, Result};
use bilibi_agent_api::OperationClient;
use serde_json::Value;

pub(super) async fn validate(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    attrs: &Value,
    data: &mut Value,
) -> Result<()> {
    let key = "default_tax_code_id";
    if attrs["clear_default_tax_code"] == true {
        if !attrs[key].is_null() {
            return Err(invalid(key, "Choose a tax code or clear it."));
        }
        data[key] = Value::Null;
    } else if attrs.get(key).is_some() {
        if let Some(id) = validation::integer(data, key, false)? {
            let row = store::find(client, store::TAX, tenant, company, Some(id)).await?;
            if !row.is_some_and(|code| code["active"] == true) {
                return Err(invalid(key, "Choose an active tax code."));
            }
        }
    }
    Ok(())
}

pub(super) fn usual(
    customer: Option<i64>,
    company: Option<i64>,
    active: impl Fn(i64) -> bool,
) -> Option<i64> {
    // An inactive customer choice must not silently switch to another rate.
    customer.or(company).filter(|id| active(*id))
}
