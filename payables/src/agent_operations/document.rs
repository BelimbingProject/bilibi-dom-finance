//! A single document and its activity share the authorised read's snapshot.
use super::{document_value, id, owner};
use crate::{store, Date, Document, Error, Money, OperationClient, PayablesError, Result, Scope};
use serde_json::{json, Value};

pub(super) async fn get(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    input: &Value,
) -> Result<Value> {
    let document = id(input, "document_id")?;
    let pinned = [
        "as_of",
        "through_entry_number",
        "through_opening_batch_id",
        "through_settlement_number",
    ]
    .iter()
    .any(|key| !input[key].is_null());
    let mut result = if pinned {
        let (record, pins) = owner()?
            .document_at_on(
                client.transaction().ok_or(Error::Internal)?,
                scope,
                company,
                document,
                input,
            )
            .await?;
        let mut result = document_value(record);
        result["balance_pins"] = pins;
        result
    } else {
        let record = store::document_record(client, scope.tenant(), company, document)
            .await?
            .ok_or(PayablesError::DocumentNotFound)?;
        let payments = if record.status == "posted" && record.document_type == "bill" {
            Some(bill_payments(client, scope, company, &record).await?)
        } else {
            None
        };
        let supplier_issues = if record.document_type == "bill" && record.status != "voided" {
            crate::supplier_issues::for_document(
                client,
                &owner()?.parties,
                scope,
                company,
                document,
            )
            .await?
        } else {
            Vec::new()
        };
        let mut result = document_value(record);
        if let Some(payments) = payments {
            result["payment_allocations"] = json!(payments);
        }
        result["supplier_issues"] = json!(supplier_issues);
        result
    };
    result["prepayment_allocations"] = crate::prepayments::operations::applied(
        client,
        scope,
        company,
        document,
        &result["balance_pins"],
    )
    .await?;
    Ok(result)
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct BillPayment {
    pub id: i64,
    pub request_id: i64,
    pub payment_number: i64,
    #[serde(
        serialize_with = "crate::as_text",
        deserialize_with = "crate::read_date"
    )]
    pub payment_date: Date,
    pub currency_code: String,
    pub amount: Money,
    pub reversed: bool,
}

// One allocation per (payment, document) is unique. A reversal has no
// allocations of its own and marks the original payment instead.
async fn bill_payments(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    bill: &Document,
) -> Result<Vec<BillPayment>> {
    let rows = client
        .query(
            "SELECT p.id, e.request_id, p.payment_number, p.payment_date::text,
                p.currency_code, a.amount, r.id IS NOT NULL
         FROM finance_payables_payment_allocations a
         JOIN finance_payables_payments p
           ON p.tenant_id=$1 AND p.company_id=$2 AND p.id=a.payment_id AND p.party_key=$4
         LEFT JOIN finance_payables_payment_request_events e
           ON e.tenant_id=$1 AND e.company_id=$2 AND e.payment_id=p.id
         LEFT JOIN finance_payables_payments r
           ON r.tenant_id=$1 AND r.company_id=$2 AND r.reverses_payment_id=p.id
         WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.document_id=$3
         ORDER BY p.id",
            &[&scope.tenant(), &company, &bill.id, &bill.party.key],
        )
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok(BillPayment {
                id: row.get(0),
                request_id: row.get::<_, Option<i64>>(1).ok_or(Error::Internal)?,
                payment_number: row.get(2),
                payment_date: row
                    .get::<_, String>(3)
                    .parse()
                    .map_err(|_| Error::Invalid)?,
                currency_code: row.get(4),
                amount: store::money(row.get(5))?,
                reversed: row.get(6),
            })
        })
        .collect()
}
