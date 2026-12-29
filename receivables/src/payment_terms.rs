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

/// The due date a draft's order gives for an issue date. A draft bills an
/// order when Sales asked for it (`source_kind`, carrying the Commerce order
/// id, not our copy's) or when Finance drafted it from the order or one of its
/// deliveries. Only borrow terms for the same party, even after a draft edit.
pub(super) async fn source_due_date(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    data: &Value,
    customer: &Value,
    issue: Date,
) -> Result<Option<String>> {
    let requested = data["source_id"]
        .as_i64()
        .filter(|_| data["source_kind"] == "commerce/sales_order");
    let document = data["id"].as_i64();
    let row = client
        .query_opt(
            "SELECT facts FROM finance_receivables_sales_orders
             WHERE tenant_id=$1 AND company_id=$2 AND status='confirmed' AND order_id=COALESCE(
                 $3::bigint,
                 (SELECT order_id FROM finance_receivables_sales_orders
                  WHERE tenant_id=$1 AND company_id=$2 AND document_id=$4),
                 (SELECT order_id FROM finance_receivables_sales_deliveries
                  WHERE tenant_id=$1 AND company_id=$2 AND document_id=$4 LIMIT 1))",
            &[&tenant, &company, &requested, &document],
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

/// Gives a saved draft the order's due date for its issue date, and keeps it
/// in step when the issue date changes. A due date someone typed stays.
pub(super) async fn follow_issue_date(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    data: &mut Value,
    old: Option<&Value>,
    attrs: &Value,
    customer: &Value,
) -> Result<()> {
    if attrs.get("issue_date").is_none() || attrs.get("due_date").is_some() {
        return Ok(());
    }
    let day = |value: &Value| value.as_str().and_then(|d| d.parse::<Date>().ok());
    let issue = day(&data["issue_date"]);
    if !data["due_date"].is_null() {
        let Some((old, was)) = old.and_then(|old| Some((old, day(&old["issue_date"])?))) else {
            return Ok(());
        };
        if issue == Some(was) {
            return Ok(());
        }
        let derived = source_due_date(client, tenant, company, old, customer, was).await?;
        if derived.is_none() || derived.as_deref() != old["due_date"].as_str() {
            return Ok(());
        }
    }
    data["due_date"] = match issue {
        Some(issue) => {
            serde_json::json!(
                source_due_date(client, tenant, company, data, customer, issue).await?
            )
        }
        None => Value::Null,
    };
    Ok(())
}
