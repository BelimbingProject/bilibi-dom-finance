//! Shared "Needs supplier check" alert card for bill and payment pages.
use super::{render, INDEX};
use crate::supplier_issues::BillSupplierIssue;
use askama::Template;
use bilibi_database::Result;
use bilibi_ui::{Button, Html};
use std::collections::BTreeSet;

const VENDORS: &str = "/finance/payables/vendors";

struct Item {
    dom_id: String,
    bill_href: Option<String>,
    bill_label: String,
    line_number: i32,
    order_ref: String,
    bill_vendor: String,
    order_vendor: String,
}

#[derive(Template)]
#[template(path = "supplier_issues.html")]
struct CardView<'a> {
    id: &'a str,
    heading_id: &'a str,
    summary: &'a str,
    items: Vec<Item>,
    actions: Html,
}

fn order_ref(issue: &BillSupplierIssue) -> String {
    match (issue.order_number, issue.order_line_number) {
        (Some(order), Some(line)) => format!("PO #{order} line {line}"),
        (Some(order), None) => format!("PO #{order}"),
        (None, Some(line)) => format!("Order line {line}"),
        (None, None) => format!("Order line #{}", issue.order_line_id),
    }
}

fn order_vendor_text(issue: &BillSupplierIssue) -> String {
    match (&issue.order_vendor_name, issue.order_vendor_id) {
        (Some(name), _) => format!("order is for {name}"),
        (None, Some(id)) => format!("order is for Supplier #{id}"),
        (None, None) => "Unlinked order supplier".into(),
    }
}

fn bill_label(document_id: i64, document_number: Option<i64>) -> String {
    match document_number {
        Some(number) => format!("Bill #{number}"),
        None => format!("Bill #{document_id}"),
    }
}

/// The "Needs supplier check" card shown on `/finance/payables/bills/{id}`.
pub(super) fn bill_card(
    issues: &[BillSupplierIssue],
    document_id: i64,
    document_status: &str,
    can_replace_draft: bool,
) -> Result<Option<Html>> {
    if issues.is_empty() {
        return Ok(None);
    }
    let all_unlinked = issues.iter().all(|i| i.order_vendor_id.is_none());
    let any_unlinked = issues.iter().any(|i| i.order_vendor_id.is_none());
    let summary = if all_unlinked {
        "This purchase order supplier is not linked in Suppliers yet. Check Suppliers or ask your administrator to refresh order suppliers."
    } else if any_unlinked {
        "Some purchase order lines do not match this bill's supplier. Check Suppliers and correct the bill before settling it."
    } else {
        match document_status {
            "draft" => "This bill's supplier does not match its purchase order. Replace the draft with the right supplier or order line.",
            "approved" | "held" => "This bill's supplier does not match its purchase order. Void it and record a new bill for the right supplier.",
            _ => "This bill's supplier does not match its purchase order, so it cannot be settled or batched. Record a debit note and a new bill for the right supplier.",
        }
    };
    let items = issues
        .iter()
        .map(|issue| Item {
            dom_id: format!(
                "payables-bill-supplier-issue-{}-{}",
                issue.line_number, issue.order_line_id
            ),
            bill_href: None,
            bill_label: String::new(),
            line_number: issue.line_number,
            order_ref: order_ref(issue),
            bill_vendor: issue.bill_party_name.clone(),
            order_vendor: order_vendor_text(issue),
        })
        .collect();
    let mut actions = Html::EMPTY;
    if document_status == "draft" && can_replace_draft {
        actions.push(&render(Button {
            id: "payables-bill-supplier-check-replace",
            href: &format!("{INDEX}?correct={document_id}"),
            body: Html::text("Replace draft"),
            ..Button::default()
        })?);
    }
    actions.push(&render(Button {
        id: "payables-bill-supplier-check-vendors",
        href: VENDORS,
        body: Html::text("Suppliers"),
        ..Button::default()
    })?);
    Ok(Some(render(CardView {
        id: "payables-bill-supplier-check",
        heading_id: "payables-bill-supplier-check-heading",
        summary,
        items,
        actions,
    })?))
}

/// The "Needs supplier check" card shown on `/finance/payables/payments/{id}`.
pub(super) fn payment_card(issues: &[BillSupplierIssue]) -> Result<Option<Html>> {
    if issues.is_empty() {
        return Ok(None);
    }
    let all_unlinked = issues.iter().all(|i| i.order_vendor_id.is_none());
    let summary = if all_unlinked {
        "A bill on this payment has an unlinked purchase order supplier, so it cannot go into a payment batch. Open the bill or check Suppliers."
    } else {
        "A bill on this payment does not match its purchase order supplier, so it cannot go into a payment batch. Open the affected bill or check Suppliers."
    };
    let items = issues
        .iter()
        .map(|issue| Item {
            dom_id: format!(
                "payables-payment-supplier-issue-{}-{}-{}",
                issue.document_id, issue.line_number, issue.order_line_id
            ),
            bill_href: Some(format!("{INDEX}/{}", issue.document_id)),
            bill_label: bill_label(issue.document_id, issue.document_number),
            line_number: issue.line_number,
            order_ref: order_ref(issue),
            bill_vendor: issue.bill_party_name.clone(),
            order_vendor: order_vendor_text(issue),
        })
        .collect();
    let mut actions = Html::EMPTY;
    let unique_bills: Vec<(i64, Option<i64>)> = issues
        .iter()
        .map(|i| (i.document_id, i.document_number))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if let [(doc_id, doc_number)] = unique_bills.as_slice() {
        let label = format!("Open {}", bill_label(*doc_id, *doc_number));
        actions.push(&render(Button {
            id: "payables-payment-supplier-check-bill",
            href: &format!("{INDEX}/{doc_id}"),
            body: Html::text(&label),
            ..Button::default()
        })?);
    }
    actions.push(&render(Button {
        id: "payables-payment-supplier-check-vendors",
        href: VENDORS,
        body: Html::text("Suppliers"),
        ..Button::default()
    })?);
    Ok(Some(render(CardView {
        id: "payables-payment-supplier-check",
        heading_id: "payables-payment-supplier-check-heading",
        summary,
        items,
        actions,
    })?))
}
