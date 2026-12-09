//! Customer receipt reads, listing, and owned-entry reversal (`reverse_payment`).
use super::payments::CASH_DISCOUNT_TAX;
use super::{owner, payments::PAYMENT_READ, required_date};
use crate::{
    authorize, invalid,
    store::{self, Table},
    validation as v, Payment, PaymentQuery, ReceivableError as R, Receivables, Result,
    POST_PAYMENTS, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_ledger::{EntryOwner, Reversal};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};

const REVERSALS: Table = Table {
    name: "finance_receivables_payment_reversals",
    kind: "finance.receivables.payment_reversal",
    columns: &[
        "payment_id",
        "reversal_date",
        "reason",
        "ledger_entry_id",
        "ledger_entry_number",
        "reversed_by_user_id",
        "reversed_by_impersonator_id",
    ],
    timestamps: false,
};

pub(crate) struct PreparedReversal {
    pub before: Payment,
    pub after: Value,
    pub owner: EntryOwner,
    pub reversal: Reversal,
    pub fiscal_notes: Vec<bilibi_finance_ledger::FiscalAdjustmentPreview>,
}

impl Receivables {
    pub async fn reverse_payment(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<Payment> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                POST_PAYMENTS,
                "finance.receivables.reverse_payment",
            )
            .await?;
        let result = self
            .reverse_payment_on(&mut tx, scope, company, id, attrs)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(crate) async fn prepare_reversal(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<PreparedReversal> {
        self.join(client, scope, company, POST_PAYMENTS).await?;
        let payment = read_payment(client, scope.tenant(), company, id).await?;
        if payment.reversal.is_some() {
            return Err(R::AlreadyReversed);
        }
        let mut data = v::merge(None, attrs, &["reversal_date", "reason"])?;
        let date = required_date(&mut data, "reversal_date")?;
        v::text(&mut data, "reason", true, 500)?;
        if date.to_string() < payment.payment_date {
            return Err(invalid(
                "reversal_date",
                "cannot be before the payment date",
            ));
        }
        let reversal = Reversal {
            entry_date: date,
            description: format!("Reversal of receipt {}", payment.payment_reference),
            reference: None,
        };
        let fiscal_notes = if payment.discount_total.is_positive() {
            let preview_date = date.to_string();
            let adjustments = self
                .payment_adjustments_on(
                    client,
                    scope.tenant(),
                    company,
                    &payment,
                    true,
                    Some(&preview_date),
                )
                .await?;
            self.ledger
                .fiscal_preview_adjustments_on(client, scope, company, &adjustments)
                .await?
        } else {
            Vec::new()
        };
        Ok(PreparedReversal {
            before: payment,
            after: data,
            owner: owner("payment", id),
            reversal,
            fiscal_notes,
        })
    }

    pub(crate) async fn reverse_payment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<Payment> {
        let PreparedReversal {
            before: payment,
            after: mut data,
            owner,
            reversal,
            ..
        } = self
            .prepare_reversal(tx.sql(), scope, company, id, attrs)
            .await?;
        let tenant = scope.tenant();
        let entry = self
            .ledger
            .reverse_owned_entry(
                tx,
                scope,
                company,
                payment.ledger_entry_id,
                &owner,
                &reversal,
            )
            .await?;
        data["payment_id"] = json!(id);
        data["ledger_entry_id"] = json!(entry.id);
        data["ledger_entry_number"] = json!(entry.entry_number);
        data["reversed_by_user_id"] = json!(scope.user());
        data["reversed_by_impersonator_id"] = json!(scope.impersonator().map(|s| s.user()));
        let restoration: Vec<Value> = tx
            .sql()
            .query(
                "SELECT document_id,tax_code_id,tax_code,tax_rate,account_id,taxable_amount,tax_amount,tariff_code,txn_taxable_amount,txn_tax_amount FROM finance_receivables_cash_discount_tax_lines WHERE tenant_id=$1 AND company_id=$2 AND payment_id=$3 AND direction='reversal' ORDER BY id",
                &[&tenant, &company, &id],
            )
            .await
            .map_err(Error::from)?
            .iter()
            .map(|r| {
                json!({
                    "payment_id": id,
                    "document_id": r.get::<_, i64>(0),
                    "tax_code_id": r.get::<_, i64>(1),
                    "tax_code": r.get::<_, String>(2),
                    "tax_rate": r.get::<_, Decimal>(3),
                    "account_id": r.get::<_, i64>(4),
                    "direction": "restoration",
                    "taxable_amount": r.get::<_, Decimal>(5),
                    "tax_amount": r.get::<_, Decimal>(6),
                    "tariff_code": r.get::<_, String>(7),
                    "txn_taxable_amount": r.get::<_, Decimal>(8),
                    "txn_tax_amount": r.get::<_, Decimal>(9),
                    "entry_date": data["reversal_date"].clone(),
                    "ledger_entry_number": entry.entry_number,
                })
            })
            .collect();
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                store::save(sql, REVERSALS, tenant, company, None, data, &mut changes).await?;
                for line in restoration {
                    store::save(
                        sql,
                        CASH_DISCOUNT_TAX,
                        tenant,
                        company,
                        None,
                        line,
                        &mut changes,
                    )
                    .await?;
                }
                Ok(((), changes))
            })
        })
        .await?;
        let mut result = read_payment(tx.sql(), tenant, company, id).await?;
        if result.discount_total.is_positive() {
            self.record_cash_discount_event(tx, scope, company, id, true)
                .await?;
            let adjustments = self
                .payment_adjustments_on(tx.sql(), tenant, company, &result, true, None)
                .await?;
            self.ledger
                .fiscal_stage_adjustments_on(tx, scope, company, &adjustments)
                .await?;
            self.payment_fiscal_on(tx.sql(), scope, company, &mut result)
                .await?;
        }
        Ok(result)
    }

    pub async fn get_payment(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Payment> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company, VIEW).await?;
        let mut payment = read_payment(&**client, scope.tenant(), company, id).await?;
        self.payment_fiscal_on(&**client, scope, company, &mut payment)
            .await?;
        Ok(payment)
    }

    pub async fn list_payments(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        query: &PaymentQuery,
    ) -> Result<Vec<Payment>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company, VIEW).await?;
        let (limit, after) = query.page.bounds()?;
        if query.customer_id.is_some_and(|id| id <= 0) {
            return Err(R::InvalidOption);
        }
        client
            .query(
                &format!(
                    "{PAYMENT_READ} AND p.id>$3 AND ($4::bigint IS NULL OR p.customer_id=$4) ORDER BY p.id LIMIT $5"
                ),
                &[&scope.tenant(), &company, &after, &query.customer_id, &limit],
            )
            .await
            .map_err(Error::from)?
            .into_iter()
            .map(|r| store::decode(r.get(0)).map_err(R::from))
            .collect()
    }
}

pub(crate) async fn read_payment(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<Payment> {
    let row = client
        .query_opt(
            &format!("{PAYMENT_READ} AND p.id=$3"),
            &[&tenant, &company, &id],
        )
        .await?
        .ok_or(R::PaymentNotFound)?;
    Ok(store::decode(row.get(0))?)
}
