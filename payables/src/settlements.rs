//! Immutable opening-credit settlement. Every door joins this owner path and
//! rechecks dated capacity while holding the same company lock as the ledger.
use crate::*;
use bilibi_agent_api::OperationClient;
use bilibi_database::Change;
use bilibi_database::Db;
use bilibi_finance_ledger::{
    Approval, EntryOwner, MinorUnits, Money, NewEntry, NewLine, PostOptions, Preparer, Reversal,
};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::{json, Value};

fn decimal_from_json(value: &Value) -> Result<Decimal> {
    let text = value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string());
    Decimal::from_str_exact(text.trim()).map_err(|_| Error::Internal.into())
}

fn money_from_json(value: &Value, units: MinorUnits) -> Result<Money> {
    let text = value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string());
    Ok(Money::parse(text.trim(), units).map_err(|_| Error::Internal)?)
}

async fn functional_residual_at(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    document: i64,
    day: Date,
    units: MinorUnits,
) -> Result<Money> {
    let row = c
        .query_opt(
            "SELECT finance_payables_functional_residual($1,$2,$3,$4::text::date,9223372036854775807,9223372036854775807)",
            &[&tenant, &company, &document, &day.to_string()],
        )
        .await?
        .ok_or(Error::Internal)?;
    let amount: Decimal = row.get(0);
    Ok(Money::new(amount, units).map_err(|_| Error::Internal)?)
}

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
fn reversal(date: Date, reference: &str) -> Reversal {
    Reversal {
        entry_date: date,
        description: "Reverse credit settlement".into(),
        reference: Some(reference.into()),
    }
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
    let row = c.query_opt("SELECT min(finance_payables_residual($1,$2,$3,balance_day,9223372036854775807,9223372036854775807)) FROM (SELECT $4::text::date AS balance_day UNION SELECT effective_date FROM finance_payables_settlements WHERE tenant_id=$1 AND company_id=$2 AND (credit_document_id=$3 OR target_document_id=$3) AND effective_date>$4::text::date UNION SELECT document_date FROM finance_payables_documents WHERE tenant_id=$1 AND company_id=$2 AND corrects_document_id=$3 AND status='posted' AND document_date>$4::text::date
 UNION SELECT p.payment_date FROM finance_payables_payments p JOIN finance_payables_payment_allocations a ON a.payment_id=COALESCE(p.reverses_payment_id,p.id) AND a.tenant_id=$1 AND a.company_id=$2 WHERE p.tenant_id=$1 AND p.company_id=$2 AND a.document_id=$3 AND p.payment_date>$4::text::date
 UNION SELECT cs.contra_date FROM finance_payables_contra_settlements cs WHERE cs.tenant_id=$1 AND cs.company_id=$2 AND cs.document_id=$3 AND cs.contra_date>$4::text::date
 UNION SELECT cr.reversal_date FROM finance_payables_contra_reversals cr JOIN finance_payables_contra_settlements cs ON cs.id=cr.contra_settlement_id AND cs.tenant_id=$1 AND cs.company_id=$2 WHERE cr.tenant_id=$1 AND cr.company_id=$2 AND cs.document_id=$3 AND cr.reversal_date>$4::text::date
 UNION SELECT pa.allocation_date FROM finance_payables_prepayment_allocations pa JOIN finance_payables_prepayment_allocation_lines pal ON pal.allocation_id=pa.id AND pal.tenant_id=$1 AND pal.company_id=$2 WHERE pa.tenant_id=$1 AND pa.company_id=$2 AND pal.document_id=$3 AND pa.allocation_date>$4::text::date
 UNION SELECT par.reversal_date FROM finance_payables_prepayment_allocation_reversals par JOIN finance_payables_prepayment_allocation_lines pal ON pal.allocation_id=par.allocation_id AND pal.tenant_id=$1 AND pal.company_id=$2 WHERE par.tenant_id=$1 AND par.company_id=$2 AND pal.document_id=$3 AND par.reversal_date>$4::text::date) dates", &[&tenant,&company,&document,&since.to_string()]).await?.ok_or(Error::Internal)?;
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
                (SELECT COALESCE(max(id),0) FROM finance_payables_opening_batches WHERE tenant_id=$1 AND company_id=$2),
                (SELECT COALESCE(max(settlement_number),0) FROM finance_payables_settlements WHERE tenant_id=$1 AND company_id=$2)",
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
        return Err(PayablesError::InvalidOption);
    }
    if !(0..=settlement_max).contains(&pin) {
        return Err(invalid(
            "through_settlement_number",
            "is outside the company's settlement stream",
        ));
    }
    let incompatible=c.query_opt("SELECT e.id FROM finance_payables_settlements e WHERE e.tenant_id=$1 AND e.company_id=$2 AND e.effective_date<=$6::text::date AND (
     (e.entry_number IS NOT NULL AND ((e.settlement_number<=$3)<>(e.entry_number<=$4)))
     OR (e.settlement_number<=$3 AND (
       EXISTS(SELECT 1 FROM finance_payables_opening_items i WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id IN (e.credit_document_id,e.target_document_id) AND i.batch_id>$5)
       OR EXISTS(SELECT 1 FROM finance_payables_documents item WHERE item.tenant_id=$1 AND item.company_id=$2 AND item.id IN (e.credit_document_id,e.target_document_id) AND (item.entry_number IS NULL OR item.entry_number>$4))
       OR EXISTS(SELECT 1 FROM finance_payables_settlements o WHERE o.tenant_id=$1 AND o.company_id=$2 AND o.id=e.reverses_settlement_id AND o.settlement_number>$3)
       OR (e.reverses_settlement_id IS NULL AND EXISTS(SELECT 1 FROM finance_payables_opening_items i JOIN finance_payables_opening_decisions x ON x.tenant_id=$1 AND x.company_id=$2 AND x.replaces_batch_id=i.batch_id WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id IN (e.credit_document_id,e.target_document_id) AND x.batch_id<=$5 AND x.effective_date<=$6::text::date) AND NOT EXISTS(SELECT 1 FROM finance_payables_settlements r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.reverses_settlement_id=e.id AND r.effective_date<=$6::text::date AND r.settlement_number<=$3 AND (r.entry_number IS NULL OR r.entry_number<=$4)))
     ))
    ) LIMIT 1",&[&s.tenant(),&company,&pin,&entry,&batch,&day.to_string()]).await?.is_some();
    if incompatible {
        return Err(invalid("through_settlement_number","the report boundaries split a settlement from its entry, source item or original event, or leave an inactive-batch settlement unneutralized"));
    }
    Ok((entry, batch, pin))
}

impl Payables {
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
                "finance.payables.credit.settle",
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
        let row=c.query_opt("SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE",&[&s.tenant(),&company]).await?.ok_or(PayablesError::CompanyNotFound)?;
        if row.get::<_, String>(0) == "archived" {
            return Err(PayablesError::CompanyArchived);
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
        if let Some(row)=c.query_opt("SELECT to_jsonb(e) FROM finance_payables_settlements e WHERE tenant_id=$1 AND company_id=$2 AND reference=$3",&[&s.tenant(),&company,&reference]).await? {
            let event:Value=row.get(0);
            if event["review"]["input"]!=*input || event["kind"]!=action {return Err(invalid("reference","already identifies different settlement instructions"));}
            return Ok(PreparedSettlement {review:json!({"already_recorded":true,"event":event}),data:Value::Null,entry:None,options:PostOptions::default(),original:None,approval:placeholder,existing:Some(event)});
        }
        let original = if action == "reverse" {
            let number = id(input, "settlement_id")?;
            let event:Value=c.query_opt("SELECT to_jsonb(e) FROM finance_payables_settlements e WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind<>'reverse' AND NOT EXISTS(SELECT 1 FROM finance_payables_settlements r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.reverses_settlement_id=e.id)",&[&s.tenant(),&company,&number]).await?.ok_or_else(||invalid("settlement_id","was not found or has already been reversed"))?.get(0);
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
        let facts:Value=c.query_opt("SELECT to_jsonb(d)||jsonb_build_object('source',i.source_facts,'item_id',i.id,'batch',jsonb_build_object('id',b.id,'source_reference',b.source_reference,'currency_code',b.currency_code,'conversion_date',b.conversion_date,'entry_id',b.entry_id,'entry_number',b.entry_number,'recorded_by_user_id',b.recorded_by_user_id,'recorded_by_impersonator_id',b.recorded_by_impersonator_id,'recorded_at',b.recorded_at)) FROM finance_payables_documents d JOIN finance_payables_opening_items i ON i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id JOIN finance_payables_opening_batches b ON b.tenant_id=$1 AND b.company_id=$2 AND b.id=i.batch_id WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$3 AND d.document_type='opening_credit'",&[&s.tenant(),&company,&credit]).await?.ok_or_else(||invalid("credit_document_id","must identify a supplier credit of the current company"))?.get(0);
        crate::opening::settlement_date(c, s.tenant(), company, credit, day, "credit_document_id")
            .await?;
        let credit_currency = facts["currency_code"].as_str().ok_or(Error::Internal)?;
        let credit_rate = decimal_from_json(&facts["exchange_rate"])?;
        let credit_units = crate::currency::minor_units_for(c, &book, credit_currency).await?;
        let is_foreign = credit_currency != book.currency_code;
        let amount = if let Some(event) = &original {
            money_from_json(&event["amount"], credit_units)?
        } else {
            Money::parse(
                input["amount"]
                    .as_str()
                    .ok_or_else(|| invalid("amount", "must be a decimal string"))?,
                credit_units,
            )
            .map_err(|_| invalid("amount", "must be a positive currency-precision amount"))?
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
        let target = if let Some(event) = &original {
            event["target_document_id"].as_i64()
        } else if action == "apply" {
            Some(id(input, "target_document_id")?)
        } else {
            None
        };
        let mut target_facts = Value::Null;
        let mut available_target = Value::Null;
        let credit_control = facts["payable_account_id"]
            .as_i64()
            .ok_or(Error::Internal)?;
        let mut controls = vec![credit_control];
        let mut preparers = vec![Preparer {
            user_id: facts["batch"]["recorded_by_user_id"]
                .as_i64()
                .ok_or(Error::Internal)?,
            impersonator_id: facts["batch"]["recorded_by_impersonator_id"].as_i64(),
        }];
        let mut settlement_rate = if let Some(event) = &original {
            decimal_from_json(&event["exchange_rate"])?
        } else {
            credit_rate
        };
        let functional_credit_amount = if let Some(event) = &original {
            money_from_json(&event["functional_credit_amount"], book.minor_units)?
        } else if !is_foreign {
            amount
        } else if amount == available {
            let rem = functional_residual_at(c, s.tenant(), company, credit, day, book.minor_units)
                .await?;
            if rem.is_positive() {
                rem
            } else {
                crate::currency::convert_to_functional(
                    amount.amount(),
                    credit_rate,
                    book.minor_units,
                    "amount",
                )?
            }
        } else {
            crate::currency::convert_to_functional(
                amount.amount(),
                credit_rate,
                book.minor_units,
                "amount",
            )?
        };
        let mut functional_target_amount: Option<Money> = if let Some(event) = &original {
            if event["functional_target_amount"].is_null() {
                None
            } else {
                Some(money_from_json(
                    &event["functional_target_amount"],
                    book.minor_units,
                )?)
            }
        } else {
            None
        };
        let mut functional_cash_amount: Option<Money> = if let Some(event) = &original {
            if event["functional_cash_amount"].is_null() {
                None
            } else {
                Some(money_from_json(
                    &event["functional_cash_amount"],
                    book.minor_units,
                )?)
            }
        } else {
            None
        };
        let mut realized_fx = if let Some(event) = &original {
            money_from_json(&event["realized_fx_gain_loss"], book.minor_units)?
        } else {
            Money::ZERO
        };
        let chart = self.ledger.list_accounts_on(c, s, company).await?;
        let settings = crate::store::settings(c, s.tenant(), company)
            .await?
            .map(|(_, st)| st);
        let mut lines = vec![];
        if let Some(target) = target {
            target_facts=c.query_opt("SELECT to_jsonb(d) FROM finance_payables_documents d WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND document_type='bill' AND status='posted'",&[&s.tenant(),&company,&target]).await?.ok_or_else(||invalid("target_document_id","must identify an issued invoice or posted bill of the current company"))?.get(0);
            if target_facts["party_key"] != facts["party_key"]
                || target_facts["currency_code"] != facts["currency_code"]
            {
                return Err(invalid(
                    "target_document_id",
                    "must have the same linked party and currency as the credit",
                ));
            }
            if day.to_string().as_str() < target_facts["document_date"].as_str().unwrap_or("") {
                return Err(invalid(
                    "effective_date",
                    "cannot precede the target document's date",
                ));
            }
            crate::opening::settlement_date(
                c,
                s.tenant(),
                company,
                target,
                day,
                "target_document_id",
            )
            .await?;
            let control = target_facts["payable_account_id"]
                .as_i64()
                .ok_or(Error::Internal)?;
            controls.push(control);
            preparers.push(Preparer {
                user_id: target_facts["created_by_user_id"]
                    .as_i64()
                    .ok_or(Error::Internal)?,
                impersonator_id: target_facts["created_by_impersonator_id"].as_i64(),
            });
            let target_capacity = lowest(c, s.tenant(), company, target, day).await?;
            available_target = json!(target_capacity);
            if original.is_none() && target_capacity < amount {
                return Err(invalid(
                    "amount",
                    "exceeds the target's available balance at this date or a later recorded date",
                ));
            }
            let target_rate = decimal_from_json(&target_facts["exchange_rate"])?;
            let target_func = if let Some(existing) = functional_target_amount {
                existing
            } else if !is_foreign {
                amount
            } else if amount == target_capacity {
                let rem =
                    functional_residual_at(c, s.tenant(), company, target, day, book.minor_units)
                        .await?;
                if rem.is_positive() {
                    rem
                } else {
                    crate::currency::convert_to_functional(
                        amount.amount(),
                        target_rate,
                        book.minor_units,
                        "amount",
                    )?
                }
            } else {
                crate::currency::convert_to_functional(
                    amount.amount(),
                    target_rate,
                    book.minor_units,
                    "amount",
                )?
            };
            if original.is_none() {
                settlement_rate = target_rate;
                functional_target_amount = Some(target_func);
                realized_fx = target_func - functional_credit_amount;
            }
            if original.is_none() && (control != credit_control || !realized_fx.is_zero()) {
                lines = if !is_foreign {
                    vec![
                        NewLine::debit(control, amount),
                        NewLine::credit(credit_control, amount),
                    ]
                } else {
                    crate::fx_posting::credit_settlement_lines(
                        control,
                        target_rate,
                        target_func,
                        credit_control,
                        credit_rate,
                        functional_credit_amount,
                        credit_currency,
                        amount,
                        book.minor_units,
                        realized_fx,
                        settings.as_ref(),
                        &chart,
                    )?
                };
            }
        }
        let cash = if let Some(event) = &original {
            event["cash_account_id"].as_i64()
        } else if action == "refund" {
            Some(id(input, "cash_account_id")?)
        } else {
            None
        };
        if let Some(cash) = cash {
            if original.is_none()
                && !chart.iter().any(|a| {
                    a.id == cash
                        && a.postable()
                        && a.account_type == bilibi_finance_ledger::AccountType::Asset
                        && !controls.contains(&a.id)
                })
            {
                return Err(invalid(
                    "cash_account_id",
                    "must be an active posting asset account other than the settlement's controls",
                ));
            }
            if original.is_none() {
                let explicit_rate = match input["exchange_rate"].as_str() {
                    Some(raw) if !raw.trim().is_empty() => {
                        Some(crate::currency::parse_rate_text(raw, "exchange_rate")?)
                    }
                    _ => None,
                };
                let spec = crate::currency::CurrencySpec {
                    code: credit_currency.to_owned(),
                    minor_units: credit_units,
                    is_foreign,
                };
                settlement_rate = crate::currency::resolve_exchange_rate_on(
                    &self.ledger,
                    c,
                    s,
                    company,
                    &book,
                    &spec,
                    explicit_rate,
                    day,
                )
                .await?;
                let cash_func = if !is_foreign {
                    amount
                } else {
                    crate::currency::convert_to_functional(
                        amount.amount(),
                        settlement_rate,
                        book.minor_units,
                        "amount",
                    )?
                };
                functional_cash_amount = Some(cash_func);
                realized_fx = cash_func - functional_credit_amount;
                lines = if !is_foreign {
                    vec![
                        NewLine::debit(cash, amount),
                        NewLine::credit(credit_control, amount),
                    ]
                } else {
                    crate::fx_posting::credit_settlement_lines(
                        cash,
                        settlement_rate,
                        cash_func,
                        credit_control,
                        credit_rate,
                        functional_credit_amount,
                        credit_currency,
                        amount,
                        book.minor_units,
                        realized_fx,
                        settings.as_ref(),
                        &chart,
                    )?
                };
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
        let next:i64=c.query_opt("SELECT COALESCE(max(settlement_number),0)+1 FROM finance_payables_settlements WHERE tenant_id=$1 AND company_id=$2",&[&s.tenant(),&company]).await?.ok_or(Error::Internal)?.get(0);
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
                description: format!("Supplier credit {action}"),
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
        let data = json!({
            "settlement_number": next,
            "kind": action,
            "credit_item_id": facts["item_id"],
            "credit_document_id": credit,
            "target_document_id": target,
            "amount": amount,
            "currency_code": credit_currency,
            "book_currency_code": book.currency_code,
            "exchange_rate": settlement_rate.to_string(),
            "functional_credit_amount": functional_credit_amount,
            "functional_target_amount": functional_target_amount,
            "functional_cash_amount": functional_cash_amount,
            "realized_fx_gain_loss": realized_fx,
            "effective_date": day.to_string(),
            "cash_account_id": cash,
            "reference": reference,
            "reverses_settlement_id": original.as_ref().map(|e| e["id"].clone()),
        });
        let review = json!({
            "input": input,
            "action": action,
            "credit": facts,
            "target": target_facts,
            "available_credit": available,
            "available_target": available_target,
            "amount": amount,
            "currency_code": credit_currency,
            "minor_units": credit_units,
            "book_currency_code": book.currency_code,
            "book_minor_units": book.minor_units,
            "exchange_rate": settlement_rate.to_string(),
            "functional_credit_amount": functional_credit_amount,
            "functional_target_amount": functional_target_amount,
            "functional_cash_amount": functional_cash_amount,
            "realized_fx_gain_loss": realized_fx,
            "effective_date": day.to_string(),
            "controls": chart.into_iter().filter(|a| controls.contains(&a.id) || Some(a.id) == cash).collect::<Vec<_>>(),
            "posts": !posting.is_null(),
            "posting": posting,
            "approval": approval_facts,
            "original": original,
        });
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
            let row=sql.query_one("INSERT INTO finance_payables_settlements(tenant_id,company_id,settlement_number,kind,credit_item_id,credit_document_id,target_document_id,amount,currency_code,book_currency_code,exchange_rate,functional_credit_amount,functional_target_amount,functional_cash_amount,realized_fx_gain_loss,effective_date,cash_account_id,reference,reverses_settlement_id,entry_id,entry_number,review,actor_user_id,actor_impersonator_id,audit_trace_id,audit_action) SELECT $1,$2,x.settlement_number,x.kind,x.credit_item_id,x.credit_document_id,x.target_document_id,x.amount,x.currency_code,x.book_currency_code,x.exchange_rate,x.functional_credit_amount,x.functional_target_amount,x.functional_cash_amount,x.realized_fx_gain_loss,x.effective_date,x.cash_account_id,x.reference,x.reverses_settlement_id,x.entry_id,x.entry_number,x.review,x.actor_user_id,x.actor_impersonator_id,x.audit_trace_id,x.audit_action FROM jsonb_populate_record(NULL::finance_payables_settlements,$3) x RETURNING to_jsonb(finance_payables_settlements)",&[&tenant,&company,&data]).await?;
            let new:Value=row.get(0);let id=new["id"].as_i64().ok_or(Error::Internal)?;
            Ok((new.clone(),vec![Change {kind:"finance.payables.settlement".into(),id,old:Value::Null,new}]))
        })).await.map_err(Into::into)
    }
}

impl Payables {
    pub(super) async fn credit_context(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        bilibi_company::authorize_work_target(c, s, company, VIEW)
            .await
            .map_err(crate::refusal)?;
        let credit = id(input, "credit_document_id")?;
        let source:Value=c.query_opt("SELECT to_jsonb(d) FROM finance_payables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$3 AND d.document_type='opening_credit'",&[&s.tenant(),&company,&credit]).await?.ok_or_else(||invalid("credit_document_id","must identify a supplier credit"))?.get(0);
        let search = input["search"].as_str().unwrap_or("");
        let after = input["after_id"].as_i64().unwrap_or(0);
        let rows=c.query("SELECT to_jsonb(d)||jsonb_build_object('available',finance_payables_residual($1,$2,d.id,'infinity'::date,9223372036854775807,9223372036854775807)) FROM finance_payables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.party_key::text=$3 AND d.currency_code=$4 AND d.document_type='bill' AND d.status='posted' AND d.id>$5 AND (strpos(lower(COALESCE(d.party_document_number,'')),lower($6))>0) AND NOT EXISTS(SELECT 1 FROM finance_payables_opening_items i JOIN finance_payables_opening_decisions x ON x.replaces_batch_id=i.batch_id AND x.tenant_id=$1 AND x.company_id=$2 WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id) AND finance_payables_residual($1,$2,d.id,'infinity'::date,9223372036854775807,9223372036854775807)>0 ORDER BY d.id LIMIT 101",&[&s.tenant(),&company,&source["party_key"].as_str().map(str::to_owned).unwrap_or_else(||source["party_key"].to_string()),&source["currency_code"].as_str().ok_or(Error::Internal)?,&after,&search]).await?;
        let more = rows.len() > 100;
        let targets: Vec<Value> = rows.into_iter().take(100).map(|r| r.get(0)).collect();
        let next = more
            .then(|| targets.last().map(|r| r["id"].clone()))
            .flatten();
        let control = source["payable_account_id"]
            .as_i64()
            .ok_or(Error::Internal)?;
        let accounts = self
            .ledger
            .list_accounts_on(c, s, company)
            .await?
            .into_iter()
            .filter(|a| {
                a.postable()
                    && a.account_type == bilibi_finance_ledger::AccountType::Asset
                    && a.id != control
            })
            .collect::<Vec<_>>();
        let book = self.ledger.get_book_on(c, s, company).await?;
        Ok(json!({"targets":targets,"next_after_id":next,"cash_accounts":accounts,"book":book}))
    }
}

impl Payables {
    // A record drill-down replays the report tuple; its current remaining
    // amount must never replace the historical figure a person followed.
    pub(super) async fn document_at_on(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        s: &Scope,
        company: i64,
        document: i64,
        input: &Value,
    ) -> Result<(Document, Value)> {
        let day: Date = input["as_of"]
            .as_str()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| invalid("as_of", "must be YYYY-MM-DD"))?;
        bilibi_company::authorize_work_target(client, s, company, VIEW)
            .await
            .map_err(crate::refusal)?;
        let book = self.ledger.get_book_on(client, s, company).await?;
        let (entry, batch, settlement) = report_pins(
            client,
            s,
            company,
            (
                input["through_entry_number"].as_i64(),
                input["through_opening_batch_id"].as_i64(),
                input["through_settlement_number"].as_i64(),
            ),
            day,
        )
        .await?;
        let day_text = day.to_string();
        let residual_row = client.query_opt("SELECT CASE WHEN d.document_date<=$3::text::date AND d.entry_number<=$4 AND NOT EXISTS(SELECT 1 FROM finance_payables_opening_items i JOIN finance_payables_opening_batches b ON b.tenant_id=$1 AND b.company_id=$2 AND b.id=i.batch_id WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id AND (b.conversion_date>$3::text::date OR b.id>$5 OR EXISTS(SELECT 1 FROM finance_payables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.batch_id=b.id AND x.effective_date>$3::text::date) OR EXISTS(SELECT 1 FROM finance_payables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.replaces_batch_id=b.id AND x.batch_id<=$5 AND x.effective_date<=$3::text::date))) THEN finance_payables_residual($1,$2,d.id,$3::text::date,$4,$6) ELSE 0 END, CASE WHEN d.document_date<=$3::text::date AND d.entry_number<=$4 AND NOT EXISTS(SELECT 1 FROM finance_payables_opening_items i JOIN finance_payables_opening_batches b ON b.tenant_id=$1 AND b.company_id=$2 AND b.id=i.batch_id WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id AND (b.conversion_date>$3::text::date OR b.id>$5 OR EXISTS(SELECT 1 FROM finance_payables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.batch_id=b.id AND x.effective_date>$3::text::date) OR EXISTS(SELECT 1 FROM finance_payables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.replaces_batch_id=b.id AND x.batch_id<=$5 AND x.effective_date<=$3::text::date))) THEN finance_payables_functional_residual($1,$2,d.id,$3::text::date,$4,$6) ELSE 0 END FROM finance_payables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$7 AND d.document_type IN ('bill','opening_credit') AND d.status='posted' AND d.document_date<=$3::text::date AND d.entry_number<=$4 AND NOT EXISTS(SELECT 1 FROM finance_payables_opening_items i JOIN finance_payables_opening_batches b ON b.tenant_id=$1 AND b.company_id=$2 AND b.id=i.batch_id WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id AND (b.conversion_date>$3::text::date OR b.id>$5 OR EXISTS(SELECT 1 FROM finance_payables_opening_decisions x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.batch_id=b.id AND x.effective_date>$3::text::date)))",&[&s.tenant(),&company,&day_text,&entry,&batch,&settlement,&document]).await.map_err(Error::from)?.ok_or(PayablesError::DocumentNotFound)?;
        let amount: rust_decimal::Decimal = residual_row.get(0);
        let functional_amount: rust_decimal::Decimal = residual_row.get(1);
        let mut record = crate::store::document(client, s.tenant(), company, document)
            .await?
            .ok_or(PayablesError::DocumentNotFound)?;
        let doc_units =
            crate::currency::minor_units_for_client(client, &book, &record.currency_code).await?;
        let amount =
            Money::new(amount, doc_units).map_err(|e| invalid("document_id", e.to_string()))?;
        let functional_amount = Money::new(functional_amount, book.minor_units)
            .map_err(|e| invalid("document_id", e.to_string()))?;
        let events:Vec<Value>=client.query("SELECT to_jsonb(e)-'review' FROM finance_payables_settlements e WHERE e.tenant_id=$1 AND e.company_id=$2 AND (e.credit_document_id=$3 OR e.target_document_id=$3) AND e.effective_date<=$4::text::date AND e.settlement_number<=$5 AND (e.entry_number IS NULL OR e.entry_number<=$6) ORDER BY e.settlement_number",&[&s.tenant(),&company,&document,&day_text,&settlement,&entry]).await.map_err(Error::from)?.iter().map(|r|r.get(0)).collect();
        if let Some(opening) = &mut record.opening {
            let opening_batch = opening["batch_id"].as_i64();
            opening["replaced_by_batch_id"] = match opening_batch {
                Some(opening_batch) => client
                    .query_opt("SELECT batch_id FROM finance_payables_opening_decisions WHERE tenant_id=$1 AND company_id=$2 AND replaces_batch_id=$3 AND batch_id<=$4 AND effective_date<=$5::text::date", &[&s.tenant(), &company, &opening_batch, &batch, &day_text])
                    .await
                    .map_err(Error::from)?
                    .map_or(Value::Null, |row| json!(row.get::<_, i64>(0))),
                None => Value::Null,
            };
        }
        record.match_events.clear();
        record.match_status = None;
        record.settlements = events;
        record.contra_settlements = client
            .query(
                "SELECT jsonb_build_object('id',cs.id,'contra_id',cs.contra_id,'contra_number',cs.contra_number,'contra_reference',cs.contra_reference,'contra_date',cs.contra_date::text,'document_id',cs.document_id,'vendor_id',cs.vendor_id,'currency_code',cs.currency_code,'currency_minor_units',cs.currency_minor_units,'book_currency_code',cs.book_currency_code,'amount',cs.amount::text,'functional_settled_amount',cs.functional_settled_amount::text,'entry_id',cs.entry_id,'entry_number',cs.entry_number,'reversed',cr.id IS NOT NULL,'reversal_date',cr.reversal_date::text,'reversal_reason',cr.reason,'reversal_entry_id',cr.entry_id,'reversal_entry_number',cr.entry_number) FROM finance_payables_contra_settlements cs LEFT JOIN finance_payables_contra_reversals cr ON cr.contra_settlement_id=cs.id AND cr.tenant_id=$1 AND cr.company_id=$2 AND cr.reversal_date<=$4::text::date AND cr.entry_number<=$5 WHERE cs.tenant_id=$1 AND cs.company_id=$2 AND cs.document_id=$3 AND cs.contra_date<=$4::text::date AND cs.entry_number<=$5 ORDER BY cs.contra_date, cs.id",
                &[&s.tenant(), &company, &document, &day_text, &entry],
            )
            .await
            .map_err(Error::from)?
            .into_iter()
            .map(|r| serde_json::from_value(r.get(0)).map_err(|_| Error::Invalid))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        record.outstanding = Some(amount);
        record.functional_outstanding = Some(functional_amount);
        Ok((
            record,
            json!({"as_of":day_text,"through_entry_number":entry,"through_opening_batch_id":batch,"through_settlement_number":settlement}),
        ))
    }
}
