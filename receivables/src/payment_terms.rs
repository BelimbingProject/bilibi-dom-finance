//! The order owns the agreed number of days. An undated Commerce request
//! waits for its actual issue date, just like an undated manual invoice.
use crate::{invalid, Result};
use bilibi_agent_api::OperationClient;
use jiff::civil::Date;
use serde_json::Value;

pub(super) fn due_date(issue: Date, days: i64) -> Result<String> {
    issue
        .checked_add(jiff::Span::new().days(days))
        .map(|date| date.to_string())
        .map_err(|_| invalid("due_date", "Check the issue date and payment terms."))
}

pub(super) fn order_due_date(issue: Date, facts: &Value) -> Result<Option<String>> {
    if facts["payment_term_rule_kind"] != "net_days" {
        return Ok(None);
    }
    let days = facts["payment_term_net_days"]
        .as_i64()
        .filter(|days| (0..=3650).contains(days))
        .ok_or_else(|| invalid("due_date", "Check the payment term on the sales order."))?;
    due_date(issue, days).map(Some)
}

/// Drafts requested from Sales carry the Commerce order id, not the id of
/// our copy. Only borrow terms for the same party, even after a draft edit.
pub(super) async fn source_due_date(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    data: &Value,
    customer: &Value,
    issue: Date,
) -> Result<Option<String>> {
    if data["source_kind"] != "commerce/sales_order" {
        return Ok(None);
    }
    let Some(order) = data["source_id"].as_i64() else {
        return Ok(None);
    };
    let row = client
        .query_opt(
            "SELECT facts FROM finance_receivables_sales_orders
             WHERE tenant_id=$1 AND company_id=$2 AND order_id=$3 AND status='confirmed'",
            &[&tenant, &company, &order],
        )
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let facts: Value = row.get(0);
    if facts["customer_kind"] != customer["record_kind"]
        || facts["customer_id"].as_i64()
            != customer["record_id"]
                .as_str()
                .and_then(|id| id.parse().ok())
    {
        return Ok(None);
    }
    order_due_date(issue, &facts)
}
