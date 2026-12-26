//! Immutable opening-credit settlement. Every door joins this owner path and
//! rechecks dated capacity while holding the same company lock as the ledger.
mod pinned;

use crate::*;
use bilibi_agent_api::OperationClient;
use bilibi_database::Change;
use bilibi_database::Db;
use bilibi_finance_ledger::{
    Approval, EntryOwner, Money, NewEntry, NewLine, PostOptions, Preparer, Reversal,
};
use jiff::civil::Date;
use serde_json::{json, Value};

pub(super) struct PreparedSettlement {
    pub review: Value,
    data: Value,
    entry: Option<NewEntry>,
    options: PostOptions,
    original: Option<Value>,
    approval: Approval,
    existing: Option<Value>,
}
fn id(input: &Value, key: &'static str) -> Result<i64> {
    input[key]
        .as_i64()
        .filter(|v| *v > 0)
        .ok_or_else(|| invalid(key, "must identify a record"))
}
fn owner(number: i64) -> EntryOwner {
    EntryOwner {
        module: MODULE.into(),
        record: format!("credit_settlement:{number}"),
    }
}
async fn cash_controls(c: &dyn OperationClient, s: &Scope, company: i64) -> Result<Vec<i64>> {
    Ok(c.query("SELECT receivable_account_id FROM finance_receivables_documents WHERE tenant_id=$1 AND company_id=$2 AND receivable_account_id IS NOT NULL UNION SELECT receivable_account_id FROM finance_receivables_setups WHERE tenant_id=$1 AND company_id=$2",&[&s.tenant(),&company]).await?.iter().map(|r|r.get(0)).collect())
}
fn reversal(date: Date, reference: &str) -> Reversal {
    Reversal {
        entry_date: date,
        description: "Reverse credit settlement".into(),
        reference: Some(reference.into()),
    }
}

const BALANCE_DAYS: &str = "SELECT $4::text::date AS balance_day UNION SELECT effective_date FROM finance_receivables_settlements WHERE tenant_id=$1 AND company_id=$2 AND (credit_document_id=$3 OR target_document_id=$3) AND effective_date>$4::text::date UNION SELECT issue_date FROM finance_receivables_documents WHERE tenant_id=$1 AND company_id=$2 AND credited_document_id=$3 AND status='issued' AND issue_date>$4::text::date
 UNION SELECT p.payment_date FROM finance_receivables_payments p JOIN finance_receivables_allocations a ON a.payment_id=p.id AND a.tenant_id=$1 AND a.company_id=$2 WHERE p.tenant_id=$1 AND p.company_id=$2 AND a.document_id=$3 AND p.payment_date>$4::text::date
 UNION SELECT x.reversal_date FROM finance_receivables_payment_reversals x JOIN finance_receivables_allocations a ON a.payment_id=x.payment_id AND a.tenant_id=$1 AND a.company_id=$2 WHERE x.tenant_id=$1 AND x.company_id=$2 AND a.document_id=$3 AND x.reversal_date>$4::text::date
 UNION SELECT cs.contra_date FROM finance_receivables_contra_settlements cs WHERE cs.tenant_id=$1 AND cs.company_id=$2 AND cs.document_id=$3 AND cs.contra_date>$4::text::date
 UNION SELECT cr.reversal_date FROM finance_receivables_contra_reversals cr JOIN finance_receivables_contra_settlements cs ON cs.id=cr.contra_settlement_id AND cs.tenant_id=$1 AND cs.company_id=$2 WHERE cr.tenant_id=$1 AND cr.company_id=$2 AND cs.document_id=$3 AND cr.reversal_date>$4::text::date
 UNION SELECT pa.allocation_date FROM finance_receivables_prepayment_allocations pa JOIN finance_receivables_prepayment_allocation_lines pal ON pal.allocation_id=pa.id AND pal.tenant_id=$1 AND pal.company_id=$2 WHERE pa.tenant_id=$1 AND pa.company_id=$2 AND pal.document_id=$3 AND pa.allocation_date>$4::text::date
 UNION SELECT par.reversal_date FROM finance_receivables_prepayment_allocation_reversals par JOIN finance_receivables_prepayment_allocation_lines pal ON pal.allocation_id=par.allocation_id AND pal.tenant_id=$1 AND pal.company_id=$2 WHERE par.tenant_id=$1 AND par.company_id=$2 AND pal.document_id=$3 AND par.reversal_date>$4::text::date
 UNION SELECT e.effective_date FROM finance_receivables_write_off_events e JOIN finance_receivables_write_offs w ON w.id=e.write_off_id AND w.tenant_id=$1 AND w.company_id=$2 WHERE e.tenant_id=$1 AND e.company_id=$2 AND w.document_id=$3 AND e.effective_date>$4::text::date";

/// A later reversal can release the balance a return needs. Use the first
/// day from which the full credit fits, or report what is still outstanding.
pub(super) async fn return_balance(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    invoice: i64,
    since: Date,
    credit: Money,
    units: bilibi_finance_ledger::MinorUnits,
) -> Result<(String, Money)> {
    let since = crate::write_offs::settlement_floor(c, tenant, company, invoice, since).await?;
    let sql = format!(
        "SELECT balance_day::text, available FROM (
           SELECT balance_day,
                  min(finance_receivables_residual($1,$2,$3,balance_day,9223372036854775807,9223372036854775807))
                    OVER (ORDER BY balance_day DESC) AS available
           FROM ({BALANCE_DAYS}) dates
         ) balances
         ORDER BY (available >= $5) DESC, CASE WHEN available >= $5 THEN balance_day END, balance_day DESC
         LIMIT 1"
    );
    let row = c
        .query_opt(
            &sql,
            &[
                &tenant,
                &company,
                &invoice,
                &since.to_string(),
                &credit.amount(),
            ],
        )
        .await?
        .ok_or(Error::Internal)?;
    Ok((
        row.get(0),
        Money::new(row.get(1), units).map_err(|_| Error::Internal)?,
    ))
}

/// Lowest dated available capacity, including all existing notes, receipts,
/// payments, write-offs and their restorations, and every credit event.
pub(crate) async fn lowest(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    document: i64,
    since: Date,
) -> Result<Money> {
    let sql = format!("SELECT min(finance_receivables_residual($1,$2,$3,balance_day,9223372036854775807,9223372036854775807)) FROM ({BALANCE_DAYS}) dates");
    let row = c
        .query_opt(&sql, &[&tenant, &company, &document, &since.to_string()])
        .await?
        .ok_or(Error::Internal)?;
    let amount: rust_decimal::Decimal = row.get(0);
    Ok(Money::parse(
        &amount.to_string(),
        bilibi_finance_ledger::MinorUnits::new(4).ok_or(Error::Internal)?,
    )
    .map_err(|_| Error::Internal)?)
}

pub(crate) async fn report_pins(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    requested: (Option<i64>, Option<i64>, Option<i64>),
    day: Date,
) -> Result<(i64, i64, i64)> {
    let (entry, batch, settlement) = requested;
    if !matches!(requested, (None, None, None) | (Some(_), Some(_), Some(_))) {
        return Err(invalid(
            "through_entry_number",
            "the entry, opening-batch and settlement boundaries must be supplied together",
        ));
    }
    let maxima = c
        .query_opt(
            "SELECT finance_ledger_entry_boundary($1,$2),
                (SELECT COALESCE(max(id),0) FROM finance_receivables_opening_batches WHERE tenant_id=$1 AND company_id=$2),
                (SELECT COALESCE(max(settlement_number),0) FROM finance_receivables_settlements WHERE tenant_id=$1 AND company_id=$2)",
            &[&s.tenant(), &company],
        )
        .await?
        .ok_or(Error::Internal)?;
    let entry_max: i64 = maxima.get(0);
    let batch_max: i64 = maxima.get(1);
    let settlement_max: i64 = maxima.get(2);
    let entry = entry.unwrap_or(entry_max);
    let batch = batch.unwrap_or(batch_max);
    let pin = settlement.unwrap_or(settlement_max);
    if !(0..=entry_max).contains(&entry) {
        return Err(LedgerError::InvalidOption.into());
    }
    if !(0..=batch_max).contains(&batch) {
        return Err(ReceivableError::InvalidOption);
    }
    if !(0..=settlement_max).contains(&pin) {
        return Err(invalid(
            "through_settlement_number",
            "is outside the company's settlement stream",
        ));
    }
    let incompatible=c.query_opt("SELECT e.id FROM finance_receivables_settlements e WHERE e.tenant_id=$1 AND e.company_id=$2 AND e.effective_date<=$6::text::date AND (
     (e.entry_number IS NOT NULL AND ((e.settlement_number<=$3)<>(e.entry_number<=$4)))
     OR (e.settlement_number<=$3 AND (
       EXISTS(SELECT 1 FROM finance_receivables_opening_items i WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id IN (e.credit_document_id,e.target_document_id) AND i.batch_id>$5)
       OR EXISTS(SELECT 1 FROM finance_receivables_documents item WHERE item.tenant_id=$1 AND item.company_id=$2 AND item.id IN (e.credit_document_id,e.target_document_id) AND (item.ledger_entry_number IS NULL OR item.ledger_entry_number>$4))
       OR EXISTS(SELECT 1 FROM finance_receivables_settlements o WHERE o.tenant_id=$1 AND o.company_id=$2 AND o.id=e.reverses_settlement_id AND o.settlement_number>$3)
       OR (e.reverses_settlement_id IS NULL AND EXISTS(SELECT 1 FROM finance_receivables_opening_items i JOIN finance_receivables_opening_decisions x ON x.tenant_id=$1 AND x.company_id=$2 AND x.replaces_batch_id=i.batch_id WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id IN (e.credit_document_id,e.target_document_id) AND x.batch_id<=$5 AND x.effective_date<=$6::text::date) AND NOT EXISTS(SELECT 1 FROM finance_receivables_settlements r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.reverses_settlement_id=e.id AND r.effective_date<=$6::text::date AND r.settlement_number<=$3 AND (r.entry_number IS NULL OR r.entry_number<=$4)))
     ))
    ) LIMIT 1",&[&s.tenant(),&company,&pin,&entry,&batch,&day.to_string()]).await?.is_some();
    if incompatible {
        return Err(invalid("through_settlement_number","the report boundaries split a settlement from its entry, source item or original event, or leave an inactive-batch settlement unneutralized"));
    }
    Ok((entry, batch, pin))
}

impl Receivables {
    pub async fn apply_credit(
        &self,
        db: &mut bilibi_database::Db,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        self.settle_credit(db, s, company, "apply", input).await
    }
    pub async fn refund_credit(
        &self,
        db: &mut bilibi_database::Db,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        self.settle_credit(db, s, company, "refund", input).await
    }
    pub async fn reverse_settlement(
        &self,
        db: &mut bilibi_database::Db,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        self.settle_credit(db, s, company, "reverse", input).await
    }
    async fn settle_credit(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        action: &str,
        input: &Value,
    ) -> Result<Value> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.receivables.credit.settle",
            )
            .await?;
        let result = self
            .settle_credit_on(&mut tx, s, company, action, input)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
    pub(super) async fn prepare_credit(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        action: &str,
        input: &Value,
    ) -> Result<PreparedSettlement> {
        bilibi_company::authorize_work_target(c, s, company, POST_PAYMENTS)
            .await
            .map_err(crate::refusal)?;
        // Pool-owning writes already entered Ledger::write. Preview adapters
        // retain this same company lock on their handed transaction.
        let row=c.query_opt("SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE",&[&s.tenant(),&company]).await?.ok_or(ReceivableError::CompanyNotFound)?;
        if row.get::<_, String>(0) == "archived" {
            return Err(ReceivableError::CompanyArchived);
        }
        let reference = input["reference"].as_str().unwrap_or("").trim();
        if reference.is_empty() || reference.chars().count() > 100 || reference.contains('\0') {
            return Err(invalid(
                "reference",
                "must contain 1 to 100 characters without null characters",
            ));
        }
        let day: Date = input["effective_date"]
            .as_str()
            .ok_or_else(|| invalid("effective_date", "is required"))?
            .parse()
            .map_err(|_| invalid("effective_date", "must be YYYY-MM-DD"))?;
        if day.year() < 1 {
            return Err(invalid("effective_date", "must be in year 0001 or later"));
        }
        let book = self.ledger.get_book_on(c, s, company).await?;
        let placeholder = Approval {
            source: MODULE.into(),
            action: format!("credit_{action}"),
            subject_type: "credit_settlement".into(),
            subject_id: 0,
            subject: reference.into(),
            prepared_by: vec![],
            override_reason: input["override_reason"].as_str().map(str::to_owned),
        };
        if let Some(row)=c.query_opt("SELECT to_jsonb(e) FROM finance_receivables_settlements e WHERE tenant_id=$1 AND company_id=$2 AND reference=$3",&[&s.tenant(),&company,&reference]).await? {
            let event:Value=row.get(0);
            if event["review"]["input"]!=*input || event["kind"]!=action {return Err(invalid("reference","already identifies different settlement instructions"));}
            return Ok(PreparedSettlement {review:json!({"already_recorded":true,"event":event}),data:Value::Null,entry:None,options:PostOptions::default(),original:None,approval:placeholder,existing:Some(event)});
        }
        let original = if action == "reverse" {
            let number = id(input, "settlement_id")?;
            let event:Value=c.query_opt("SELECT to_jsonb(e) FROM finance_receivables_settlements e WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind<>'reverse' AND NOT EXISTS(SELECT 1 FROM finance_receivables_settlements r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.reverses_settlement_id=e.id)",&[&s.tenant(),&company,&number]).await?.ok_or_else(||invalid("settlement_id","was not found or has already been reversed"))?.get(0);
            if day.to_string().as_str() < event["effective_date"].as_str().unwrap_or("") {
                return Err(invalid(
                    "effective_date",
                    "cannot precede the original settlement",
                ));
            }
            Some(event)
        } else {
            None
        };
        let credit = original
            .as_ref()
            .and_then(|v| v["credit_document_id"].as_i64())
            .unwrap_or(id(input, "credit_document_id").unwrap_or(0));
        let facts:Value=c.query_opt("SELECT to_jsonb(d)||jsonb_build_object('source',i.source_facts,'item_id',i.id,'batch',jsonb_build_object('id',b.id,'source_reference',b.source_reference,'currency_code',b.currency_code,'conversion_date',b.conversion_date,'entry_id',b.entry_id,'entry_number',b.entry_number,'recorded_by_user_id',b.recorded_by_user_id,'recorded_by_impersonator_id',b.recorded_by_impersonator_id,'recorded_at',b.recorded_at)) FROM finance_receivables_documents d JOIN finance_receivables_opening_items i ON i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id JOIN finance_receivables_opening_batches b ON b.tenant_id=$1 AND b.company_id=$2 AND b.id=i.batch_id WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$3 AND d.kind='opening_credit'",&[&s.tenant(),&company,&credit]).await?.ok_or_else(||invalid("credit_document_id","must identify a customer credit of the current company"))?.get(0);
        crate::opening::settlement_date(c, s, company, credit, day).await?;
        let credit_currency = facts["currency_code"].as_str().ok_or(Error::Internal)?;
        let is_book = credit_currency == book.currency_code;
        let txn_units = bilibi_finance_ledger::MinorUnits::new(
            facts["currency_minor_units"]
                .as_i64()
                .ok_or(Error::Internal)?,
        )
        .ok_or(Error::Internal)?;
        let credit_rate: rust_decimal::Decimal = if is_book {
            rust_decimal::Decimal::ONE
        } else {
            store::decode(facts["exchange_rate"].clone())?
        };
        let amount = if let Some(event) = &original {
            Money::parse(
                &event["amount"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| event["amount"].to_string()),
                txn_units,
            )
            .map_err(|_| Error::Internal)?
        } else {
            Money::parse(
                input["amount"]
                    .as_str()
                    .ok_or_else(|| invalid("amount", "must be a decimal string"))?,
                txn_units,
            )
            .map_err(|_| {
                if is_book {
                    invalid("amount", "must be a positive book-precision amount")
                } else {
                    invalid(
                        "amount",
                        format!("must be a positive {credit_currency}-precision amount"),
                    )
                }
            })?
        };
        if !amount.is_positive() {
            return Err(invalid("amount", "must be positive"));
        }
        let available = lowest(c, s.tenant(), company, credit, day).await?;
        if original.is_none() && available < amount {
            return Err(invalid(
                "amount",
                "exceeds the credit's available balance at this date or a later recorded date",
            ));
        }
        let credit_rem_row = c
            .query_opt(
                "SELECT finance_receivables_outstanding($1), finance_receivables_functional_outstanding($1)",
                &[&credit],
            )
            .await?
            .ok_or(Error::Internal)?;
        let credit_rem_txn: rust_decimal::Decimal = credit_rem_row.get(0);
        let credit_rem_func: rust_decimal::Decimal = credit_rem_row.get(1);
        let credit_func = if let Some(event) = &original {
            let dec: rust_decimal::Decimal = store::decode(event["functional_amount"].clone())?;
            Money::new(dec, book.minor_units).map_err(|_| Error::Internal)?
        } else if is_book {
            amount
        } else {
            crate::fx::cleared_functional_amount(
                amount,
                credit_rem_txn,
                credit_rem_func,
                credit_rate,
                book.minor_units,
                "amount",
            )?
        };
        let target = if let Some(event) = &original {
            event["target_document_id"].as_i64()
        } else if action == "apply" {
            Some(id(input, "target_document_id")?)
        } else {
            None
        };
        let chart = self.ledger.list_accounts_on(c, s, company).await?;
        let mut target_facts = Value::Null;
        let mut available_target = Value::Null;
        let mut target_func_opt: Option<Money> = None;
        let mut settlement_rate = credit_rate;
        let mut fx_diff = rust_decimal::Decimal::ZERO;
        let credit_control = facts["receivable_account_id"]
            .as_i64()
            .ok_or(Error::Internal)?;
        let mut controls = vec![credit_control];
        let mut preparers = vec![Preparer {
            user_id: facts["batch"]["recorded_by_user_id"]
                .as_i64()
                .ok_or(Error::Internal)?,
            impersonator_id: facts["batch"]["recorded_by_impersonator_id"].as_i64(),
        }];
        let mut lines = vec![];
        if let Some(target) = target {
            target_facts=c.query_opt("SELECT to_jsonb(d)-'print_facts' FROM finance_receivables_documents d WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind='invoice' AND status='issued'",&[&s.tenant(),&company,&target]).await?.ok_or_else(||invalid("target_document_id","must identify an issued invoice or posted bill of the current company"))?.get(0);
            if target_facts["customer_id"] != facts["customer_id"]
                || target_facts["currency_code"] != facts["currency_code"]
            {
                return Err(invalid(
                    "target_document_id",
                    "must have the same linked party and currency as the credit",
                ));
            }
            if day.to_string().as_str() < target_facts["issue_date"].as_str().unwrap_or("") {
                return Err(invalid(
                    "effective_date",
                    "cannot precede the target document's date",
                ));
            }
            crate::opening::settlement_date(c, s, company, target, day).await?;
            let control = target_facts["receivable_account_id"]
                .as_i64()
                .ok_or(Error::Internal)?;
            controls.push(control);
            preparers.push(Preparer {
                user_id: target_facts["issued_by_user_id"]
                    .as_i64()
                    .ok_or(Error::Internal)?,
                impersonator_id: target_facts["issued_by_impersonator_id"].as_i64(),
            });
            let target_capacity = lowest(c, s.tenant(), company, target, day).await?;
            available_target = json!(target_capacity);
            if original.is_none() && target_capacity < amount {
                return Err(invalid(
                    "amount",
                    "exceeds the target's available balance at this date or a later recorded date",
                ));
            }
            let target_rate: rust_decimal::Decimal = if is_book {
                rust_decimal::Decimal::ONE
            } else {
                store::decode(target_facts["exchange_rate"].clone())?
            };
            settlement_rate = target_rate;
            let target_func = if let Some(event) = &original {
                let dec: rust_decimal::Decimal =
                    store::decode(event["target_functional_amount"].clone())?;
                Money::new(dec, book.minor_units).map_err(|_| Error::Internal)?
            } else if is_book {
                amount
            } else {
                let rem_row = c
                    .query_opt(
                        "SELECT finance_receivables_outstanding($1), finance_receivables_functional_outstanding($1)",
                        &[&target],
                    )
                    .await?
                    .ok_or(Error::Internal)?;
                crate::fx::cleared_functional_amount(
                    amount,
                    rem_row.get(0),
                    rem_row.get(1),
                    target_rate,
                    book.minor_units,
                    "amount",
                )?
            };
            target_func_opt = Some(target_func);
            if let Some(event) = &original {
                let orig_fx: rust_decimal::Decimal =
                    store::decode(event["realized_fx_gain_loss"].clone())?;
                fx_diff = -orig_fx;
            } else {
                fx_diff = credit_func.amount() - target_func.amount();
                if control != credit_control || !fx_diff.is_zero() {
                    lines.extend(crate::fx::ar_control_lines(
                        credit_control,
                        false,
                        credit_currency,
                        &book.currency_code,
                        credit_rate,
                        amount,
                        credit_func,
                        book.minor_units,
                    )?);
                    lines.extend(crate::fx::ar_control_lines(
                        control,
                        true,
                        credit_currency,
                        &book.currency_code,
                        target_rate,
                        amount,
                        target_func,
                        book.minor_units,
                    )?);
                    if !fx_diff.is_zero() {
                        let setup = store::find(c, store::SETUPS, s.tenant(), company, None)
                            .await?
                            .ok_or(ReceivableError::NotConfigured)?;
                        if let Some((fx_acct, fx_money, is_gain)) =
                            crate::fx::resolve_fx_posting_account(
                                &setup,
                                &chart,
                                fx_diff,
                                book.minor_units,
                            )?
                        {
                            lines.push(if is_gain {
                                NewLine::credit(fx_acct, fx_money)
                            } else {
                                NewLine::debit(fx_acct, fx_money)
                            });
                        }
                    }
                }
            }
        }
        let cash = if let Some(event) = &original {
            event["cash_account_id"].as_i64()
        } else if action == "refund" {
            Some(id(input, "cash_account_id")?)
        } else {
            None
        };
        let cash_controls = cash_controls(c, s, company).await?;
        if let Some(cash) = cash {
            if original.is_none()
                && !chart.iter().any(|a| {
                    a.id == cash
                        && a.postable()
                        && a.account_type == bilibi_finance_ledger::AccountType::Asset
                        && !cash_controls.contains(&a.id)
                })
            {
                return Err(invalid(
                    "cash_account_id",
                    "must be an active posting asset account other than the settlement's controls",
                ));
            }
            if let Some(event) = &original {
                settlement_rate = store::decode(event["exchange_rate"].clone())?;
                let orig_fx: rust_decimal::Decimal =
                    store::decode(event["realized_fx_gain_loss"].clone())?;
                fx_diff = -orig_fx;
            } else {
                let explicit_rate =
                    crate::fx::parse_exchange_rate(input.get("exchange_rate"), "exchange_rate")?;
                let explicit_rate_type =
                    crate::fx::parse_rate_type(input.get("rate_type"), "rate_type")?;
                let refund_rate = if is_book {
                    rust_decimal::Decimal::ONE
                } else {
                    self.resolve_posting_rate(
                        c,
                        s,
                        company,
                        credit_currency,
                        &book.currency_code,
                        explicit_rate,
                        explicit_rate_type,
                        day,
                    )
                    .await?
                    .exchange_rate
                };
                settlement_rate = refund_rate;
                let cash_func = if is_book {
                    amount
                } else {
                    crate::fx::convert_positive(amount, refund_rate, book.minor_units, "amount")?
                };
                fx_diff = credit_func.amount() - cash_func.amount();
                lines.extend(crate::fx::ar_control_lines(
                    credit_control,
                    false,
                    credit_currency,
                    &book.currency_code,
                    credit_rate,
                    amount,
                    credit_func,
                    book.minor_units,
                )?);
                lines.push(if is_book {
                    NewLine::credit(cash, amount)
                } else {
                    NewLine::foreign_credit(
                        cash,
                        credit_currency,
                        refund_rate,
                        amount.amount(),
                        cash_func,
                    )
                });
                if !fx_diff.is_zero() {
                    let setup = store::find(c, store::SETUPS, s.tenant(), company, None)
                        .await?
                        .ok_or(ReceivableError::NotConfigured)?;
                    if let Some((fx_acct, fx_money, is_gain)) =
                        crate::fx::resolve_fx_posting_account(
                            &setup,
                            &chart,
                            fx_diff,
                            book.minor_units,
                        )?
                    {
                        lines.push(if is_gain {
                            NewLine::credit(fx_acct, fx_money)
                        } else {
                            NewLine::debit(fx_acct, fx_money)
                        });
                    }
                }
            }
        }
        let approval = Approval {
            subject_id: credit,
            prepared_by: preparers,
            ..placeholder
        };
        let approval_facts = self
            .ledger
            .preview_approval_on(c, s, company, &approval)
            .await?;
        let next:i64=c.query_opt("SELECT COALESCE(max(settlement_number),0)+1 FROM finance_receivables_settlements WHERE tenant_id=$1 AND company_id=$2",&[&s.tenant(),&company]).await?.ok_or(Error::Internal)?.get(0);
        let options = PostOptions {
            settlement_account_ids: controls.clone(),
            owner: Some(owner(next)),
            allow_withdrawn_currencies: true,
        };
        let entry = if lines.is_empty() {
            None
        } else {
            Some(NewEntry {
                entry_date: day,
                description: format!("Customer credit {action}"),
                reference: Some(reference.into()),
                lines,
            })
        };
        let posting = if let Some(event) = &original {
            if let Some(entry) = event["entry_id"].as_i64() {
                self.ledger
                    .preview_reverse_owned_entry_on(
                        c,
                        s,
                        company,
                        entry,
                        &owner(event["settlement_number"].as_i64().ok_or(Error::Internal)?),
                        &reversal(day, reference),
                    )
                    .await?
            } else {
                Value::Null
            }
        } else if let Some(entry) = &entry {
            self.ledger
                .preview_post_entry_on(
                    c,
                    s,
                    company,
                    entry,
                    &PostOptions {
                        owner: None,
                        ..options.clone()
                    },
                )
                .await?
        } else {
            Value::Null
        };
        let fx_money = Money::new(fx_diff, book.minor_units).map_err(|_| Error::Internal)?;
        let data = json!({"settlement_number":next,"kind":action,"credit_item_id":facts["item_id"],"credit_document_id":credit,"target_document_id":target,"currency_code":credit_currency,"exchange_rate":settlement_rate,"amount":amount,"functional_amount":credit_func,"target_functional_amount":target_func_opt,"realized_fx_gain_loss":fx_money,"effective_date":day.to_string(),"cash_account_id":cash,"reference":reference,"reverses_settlement_id":original.as_ref().map(|e|e["id"].clone())});
        let review = json!({"input":input,"action":action,"credit":facts,"target":target_facts,"available_credit":available,"available_target":available_target,"amount":amount,"functional_amount":credit_func,"target_functional_amount":target_func_opt,"realized_fx_gain_loss":fx_money,"exchange_rate":settlement_rate,"effective_date":day.to_string(),"controls":chart.into_iter().filter(|a|controls.contains(&a.id)||Some(a.id)==cash).collect::<Vec<_>>(),"currency_code":credit_currency,"minor_units":txn_units,"functional_currency_code":book.currency_code,"functional_minor_units":book.minor_units,"posts":!posting.is_null(),"posting":posting,"approval":approval_facts,"original":original});
        Ok(PreparedSettlement {
            review,
            data,
            entry,
            options,
            original,
            approval,
            existing: None,
        })
    }
    pub(super) async fn settle_credit_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        action: &str,
        input: &Value,
    ) -> Result<Value> {
        let prepared = self
            .prepare_credit(tx.sql(), s, company, action, input)
            .await?;
        if let Some(event) = prepared.existing {
            return Ok(event);
        }
        self.ledger
            .check_approval(tx, s, company, &prepared.approval)
            .await?;
        let mut data = prepared.data;
        let entry = if let Some(original) = &prepared.original {
            if let Some(entry) = original["entry_id"].as_i64() {
                Some(
                    self.ledger
                        .reverse_owned_entry(
                            tx,
                            s,
                            company,
                            entry,
                            &owner(
                                original["settlement_number"]
                                    .as_i64()
                                    .ok_or(Error::Internal)?,
                            ),
                            &reversal(
                                data["effective_date"]
                                    .as_str()
                                    .ok_or(Error::Internal)?
                                    .parse()
                                    .map_err(|_| Error::Internal)?,
                                data["reference"].as_str().ok_or(Error::Internal)?,
                            ),
                        )
                        .await?,
                )
            } else {
                None
            }
        } else if let Some(entry) = &prepared.entry {
            Some(
                self.ledger
                    .post_entry_in(tx, s, company, entry, &prepared.options)
                    .await?,
            )
        } else {
            None
        };
        data["entry_id"] = json!(entry.as_ref().map(|e| e.id));
        data["entry_number"] = json!(entry.as_ref().map(|e| e.entry_number));
        data["review"] = prepared.review;
        data["actor_user_id"] = json!(s.user());
        data["actor_impersonator_id"] = json!(s.impersonator().map(|i| i.user()));
        data["audit_trace_id"] = json!(tx.context().trace_id);
        data["audit_action"] = json!(tx.context().action);
        let tenant = s.tenant();
        tx.mutate(move|sql|Box::pin(async move {
            let row=sql.query_one("INSERT INTO finance_receivables_settlements(tenant_id,company_id,settlement_number,kind,credit_item_id,credit_document_id,target_document_id,currency_code,exchange_rate,amount,functional_amount,target_functional_amount,realized_fx_gain_loss,effective_date,cash_account_id,reference,reverses_settlement_id,entry_id,entry_number,review,actor_user_id,actor_impersonator_id,audit_trace_id,audit_action) SELECT $1,$2,x.settlement_number,x.kind,x.credit_item_id,x.credit_document_id,x.target_document_id,x.currency_code,x.exchange_rate,x.amount,x.functional_amount,x.target_functional_amount,x.realized_fx_gain_loss,x.effective_date,x.cash_account_id,x.reference,x.reverses_settlement_id,x.entry_id,x.entry_number,x.review,x.actor_user_id,x.actor_impersonator_id,x.audit_trace_id,x.audit_action FROM jsonb_populate_record(NULL::finance_receivables_settlements,$3) x RETURNING to_jsonb(finance_receivables_settlements)",&[&tenant,&company,&data]).await?;
            let new:Value=row.get(0);let id=new["id"].as_i64().ok_or(Error::Internal)?;
            Ok((new.clone(),vec![Change {kind:"finance.receivables.settlement".into(),id,old:Value::Null,new}]))
        })).await.map_err(Into::into)
    }
}
