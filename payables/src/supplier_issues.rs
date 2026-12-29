//! Live purchase-order supplier mismatches from `finance_payables_bill_supplier_issues`,
//! with verified order vendor names resolved in one batched Core read.
use crate::{vendors, OperationClient, Result};
use bilibi_finance_ledger::{PartyLinks, PartyRef};
use bilibi_tenancy::{PartyProofs, Scope};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

/// One bill line whose purchase order supplier is unlinked or belongs to another vendor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BillSupplierIssue {
    pub document_id: i64,
    pub document_number: Option<i64>,
    pub document_status: String,
    pub bill_party_name: String,
    pub line_number: i32,
    pub order_line_id: i64,
    pub order_id: Option<i64>,
    pub order_number: Option<i64>,
    pub order_line_number: Option<i32>,
    pub order_vendor_id: Option<i64>,
    pub order_vendor_name: Option<String>,
}

/// Affected purchase-order lines on one bill.
pub(crate) async fn for_document(
    client: &dyn OperationClient,
    parties: &PartyProofs,
    scope: &Scope,
    company: i64,
    document_id: i64,
) -> Result<Vec<BillSupplierIssue>> {
    let rows = client
        .query(
            "SELECT i.document_id, d.document_number, d.status, d.party_name,
                    i.line_number, i.order_line_id, i.order_id, l.order_number,
                    l.line_number, i.order_vendor_id
             FROM finance_payables_bill_supplier_issues i
             JOIN finance_payables_documents d
               ON d.tenant_id = i.tenant_id
              AND d.company_id = i.company_id
              AND d.id = i.document_id
             LEFT JOIN finance_payables_order_lines l
               ON l.tenant_id = i.tenant_id
              AND l.company_id = i.company_id
              AND l.order_line_id = i.order_line_id
             WHERE i.tenant_id = $1 AND i.company_id = $2 AND i.document_id = $3
             ORDER BY i.line_number, i.order_line_id",
            &[&scope.tenant(), &company, &document_id],
        )
        .await?;
    hydrate(client, parties, scope, company, rows).await
}

/// Affected purchase-order lines across the bills allocated to one payment request.
pub(crate) async fn for_request(
    client: &dyn OperationClient,
    parties: &PartyProofs,
    scope: &Scope,
    company: i64,
    request_id: i64,
) -> Result<Vec<BillSupplierIssue>> {
    let rows = client
        .query(
            "SELECT i.document_id, d.document_number, d.status, d.party_name,
                    i.line_number, i.order_line_id, i.order_id, l.order_number,
                    l.line_number, i.order_vendor_id
             FROM finance_payables_payment_request_allocations a
             JOIN finance_payables_bill_supplier_issues i
               ON i.tenant_id = a.tenant_id
              AND i.company_id = a.company_id
              AND i.document_id = a.document_id
             JOIN finance_payables_documents d
               ON d.tenant_id = i.tenant_id
              AND d.company_id = i.company_id
              AND d.id = i.document_id
             LEFT JOIN finance_payables_order_lines l
               ON l.tenant_id = i.tenant_id
              AND l.company_id = i.company_id
              AND l.order_line_id = i.order_line_id
             WHERE a.tenant_id = $1 AND a.company_id = $2 AND a.request_id = $3
             ORDER BY a.line_number, i.document_id, i.line_number, i.order_line_id",
            &[&scope.tenant(), &company, &request_id],
        )
        .await?;
    hydrate(client, parties, scope, company, rows).await
}

async fn hydrate(
    client: &dyn OperationClient,
    parties: &PartyProofs,
    scope: &Scope,
    company: i64,
    rows: Vec<tokio_postgres::Row>,
) -> Result<Vec<BillSupplierIssue>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut issues: Vec<BillSupplierIssue> = rows
        .into_iter()
        .map(|row| BillSupplierIssue {
            document_id: row.get(0),
            document_number: row.get(1),
            document_status: row.get(2),
            bill_party_name: row.get(3),
            line_number: row.get(4),
            order_line_id: row.get(5),
            order_id: row.get(6),
            order_number: row.get(7),
            order_line_number: row.get(8),
            order_vendor_id: row.get(9),
            order_vendor_name: None,
        })
        .collect();
    let vendor_ids: Vec<i64> = issues
        .iter()
        .filter_map(|issue| issue.order_vendor_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if vendor_ids.is_empty() {
        return Ok(issues);
    }
    let vendor_rows = client
        .query(
            "SELECT id, record_kind, record_id
             FROM finance_payables_vendors
             WHERE tenant_id = $1 AND company_id = $2 AND id = ANY($3)",
            &[&scope.tenant(), &company, &vendor_ids],
        )
        .await?;
    let mut by_vendor: Vec<(i64, PartyRef)> = Vec::with_capacity(vendor_rows.len());
    for row in vendor_rows {
        let id: i64 = row.get(0);
        let kind: String = row.get(1);
        let record_id: String = row.get(2);
        if let Ok(party) = vendors::party(Some(&kind), Some(&record_id)) {
            by_vendor.push((id, party));
        }
    }
    if by_vendor.is_empty() {
        return Ok(issues);
    }
    let party_refs: Vec<PartyRef> = by_vendor.iter().map(|(_, party)| party.clone()).collect();
    let names: HashMap<i64, String> = match PartyLinks::new(parties)
        .identities(client, scope, &party_refs)
        .await
    {
        Ok(identities) => by_vendor
            .into_iter()
            .filter_map(|(id, party)| Some((id, identities.get(&party)?.name.clone())))
            .collect(),
        Err(_) => HashMap::new(),
    };
    for issue in &mut issues {
        if let Some(vid) = issue.order_vendor_id {
            issue.order_vendor_name = names.get(&vid).cloned();
        }
    }
    Ok(issues)
}
