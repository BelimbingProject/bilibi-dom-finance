//! Immutable opening-credit settlement. Every door joins this owner path and
//! rechecks dated capacity while holding the same company lock as the ledger.
use crate::opening_operations::Conversion;
use crate::*;
use bilibi_agent_api::OperationClient;
use bilibi_database::Db;
use bilibi_finance_ledger::subledger::{
    self, CreditDesk, CreditSubledger, Instructions, Opened, PreparedSettlement, SettlementDraft,
};
use bilibi_finance_ledger::{MinorUnits, Money, NewLine, Preparer};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::{json, Value};

pub(crate) static CREDITS: CreditSubledger = CreditSubledger {
    register: &crate::opening::REGISTER,
    kind: "document_type",
    entry_number: "entry_number",
    party: "supplier",
    amounts: &[
        "amount",
        "currency_code",
        "book_currency_code",
        "exchange_rate",
        "functional_credit_amount",
        "functional_target_amount",
        "functional_cash_amount",
        "realized_fx_gain_loss",
    ],
};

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

/// Lowest dated available capacity, including all existing notes, receipts,
/// payments, write-offs and their restorations, and every credit event.
pub(crate) async fn lowest(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    document: i64,
    since: Date,
) -> Result<(Money, Money)> {
    let row = c.query_opt("SELECT min(finance_payables_residual($1,$2,$3,balance_day,9223372036854775807,9223372036854775807)), min(finance_payables_functional_residual($1,$2,$3,balance_day,9223372036854775807,9223372036854775807)) FROM (SELECT $4::text::date AS balance_day UNION SELECT effective_date FROM finance_payables_settlements WHERE tenant_id=$1 AND company_id=$2 AND (credit_document_id=$3 OR target_document_id=$3) AND effective_date>$4::text::date UNION SELECT document_date FROM finance_payables_documents WHERE tenant_id=$1 AND company_id=$2 AND corrects_document_id=$3 AND status='posted' AND document_date>$4::text::date
 UNION SELECT p.payment_date FROM finance_payables_payments p JOIN finance_payables_payment_allocations a ON a.payment_id=COALESCE(p.reverses_payment_id,p.id) AND a.tenant_id=$1 AND a.company_id=$2 WHERE p.tenant_id=$1 AND p.company_id=$2 AND a.document_id=$3 AND p.payment_date>$4::text::date
 UNION SELECT cs.contra_date FROM finance_payables_contra_settlements cs WHERE cs.tenant_id=$1 AND cs.company_id=$2 AND cs.document_id=$3 AND cs.contra_date>$4::text::date
 UNION SELECT cr.reversal_date FROM finance_payables_contra_reversals cr JOIN finance_payables_contra_settlements cs ON cs.id=cr.contra_settlement_id AND cs.tenant_id=$1 AND cs.company_id=$2 WHERE cr.tenant_id=$1 AND cr.company_id=$2 AND cs.document_id=$3 AND cr.reversal_date>$4::text::date
 UNION SELECT pa.allocation_date FROM finance_payables_prepayment_allocations pa JOIN finance_payables_prepayment_allocation_lines pal ON pal.allocation_id=pa.id AND pal.tenant_id=$1 AND pal.company_id=$2 WHERE pa.tenant_id=$1 AND pa.company_id=$2 AND pal.document_id=$3 AND pa.allocation_date>$4::text::date
 UNION SELECT par.reversal_date FROM finance_payables_prepayment_allocation_reversals par JOIN finance_payables_prepayment_allocation_lines pal ON pal.allocation_id=par.allocation_id AND pal.tenant_id=$1 AND pal.company_id=$2 WHERE par.tenant_id=$1 AND par.company_id=$2 AND pal.document_id=$3 AND par.reversal_date>$4::text::date) dates", &[&tenant,&company,&document,&since.to_string()]).await?.ok_or(Error::Internal)?;
    Ok((store::money(row.get(0))?, store::money(row.get(1))?))
}

pub(crate) async fn report_pins(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    requested: (Option<i64>, Option<i64>, Option<i64>),
    day: Date,
) -> Result<(i64, i64, i64)> {
    Ok(CREDITS.report_pins(c, s, company, requested, day).await?)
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
        let result = Conversion(self)
            .settle_credit_on(&mut tx, s, company, action, input)
            .await?;
        tx.commit().await?;
        Ok(result)
    }
}

impl CreditDesk for Conversion<'_> {
    const CREDITS: &'static CreditSubledger = &CREDITS;

    async fn prepare_credit(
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
        let instructions = Instructions::read(action, input)?;
        let book = self.ledger.get_book_on(c, s, company).await?;
        let event = match CREDITS.open(c, s, company, instructions).await? {
            Opened::Recorded(settlement) => return Ok(*settlement),
            Opened::New(event) => event,
        };
        let (day, credit) = (event.instructions.day, event.credit);
        let (original, facts) = (&event.original, &event.facts);
        crate::opening::settlement_date(c, s.tenant(), company, credit, day, "credit_document_id")
            .await?;
        let credit_currency = facts["currency_code"].as_str().ok_or(Error::Internal)?;
        let credit_rate = decimal_from_json(&facts["exchange_rate"])?;
        let credit_units = book.units_of(c, credit_currency).await?;
        let is_foreign = credit_currency != book.currency_code;
        let amount = if let Some(event) = original {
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
        let (available, credit_book) = lowest(c, s.tenant(), company, credit, day).await?;
        if original.is_none() && available < amount {
            return Err(invalid(
                "amount",
                "exceeds the credit's available balance at this date or a later recorded date",
            ));
        }
        let target = event.target()?;
        let mut target_facts = Value::Null;
        let mut available_target = Value::Null;
        let credit_control = facts["payable_account_id"]
            .as_i64()
            .ok_or(Error::Internal)?;
        let mut controls = vec![credit_control];
        let mut preparers = vec![event.importer()?];
        let mut settlement_rate = if let Some(event) = original {
            decimal_from_json(&event["exchange_rate"])?
        } else {
            credit_rate
        };
        let functional_credit_amount = if let Some(event) = original {
            money_from_json(&event["functional_credit_amount"], book.minor_units)?
        } else if !is_foreign {
            amount
        } else {
            crate::currency::cleared_functional(
                amount,
                available,
                credit_book,
                credit_rate,
                book.minor_units,
                "amount",
            )?
        };
        let mut functional_target_amount: Option<Money> = if let Some(event) = original {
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
        let mut functional_cash_amount: Option<Money> = if let Some(event) = original {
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
        let mut realized_fx = if let Some(event) = original {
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
            if original.is_none() {
                crate::orders::check_settlement_supplier(
                    c,
                    s.tenant(),
                    company,
                    target,
                    "target_document_id",
                )
                .await?;
            }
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
            let (target_capacity, target_book) =
                lowest(c, s.tenant(), company, target, day).await?;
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
            } else {
                crate::currency::cleared_functional(
                    amount,
                    target_capacity,
                    target_book,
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
        let cash = event.cash()?;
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
                let spec = bilibi_finance_ledger::TransactionCurrency {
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
                    &spec.code,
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
        let amounts = json!({
            "amount": amount,
            "currency_code": credit_currency,
            "book_currency_code": book.currency_code,
            "exchange_rate": settlement_rate.to_string(),
            "functional_credit_amount": functional_credit_amount,
            "functional_target_amount": functional_target_amount,
            "functional_cash_amount": functional_cash_amount,
            "realized_fx_gain_loss": realized_fx,
        });
        let review = json!({
            "target": target_facts,
            "available_credit": available,
            "available_target": available_target,
            "minor_units": credit_units,
            "book_minor_units": book.minor_units,
        });
        let draft = SettlementDraft {
            target,
            cash,
            controls,
            preparers,
            lines,
            chart,
            amounts,
            review,
        };
        Ok(CREDITS
            .prepare(&self.ledger, c, s, company, event, draft)
            .await?)
    }

    async fn tie_out_controls(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        as_of: Date,
        pins: (Option<i64>, Option<i64>, Option<i64>),
    ) -> Result<Value> {
        let (through_entry_number, through_opening_batch_id, through_settlement_number) = pins;
        let pins = BalancePins {
            through_entry_number,
            through_opening_batch_id,
            through_settlement_number,
        };
        let tx = c.transaction().ok_or(Error::Internal)?;
        let report = self
            .tie_out_control_accounts_on(tx, s, company, as_of, &pins)
            .await?;
        Ok(serde_json::to_value(report).map_err(|_| Error::Internal)?)
    }

    async fn credit_context(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        bilibi_company::authorize_work_target(c, s, company, VIEW)
            .await
            .map_err(crate::refusal)?;
        let credit = subledger::record_id(input, "credit_document_id")?;
        let source:Value=c.query_opt("SELECT to_jsonb(d) FROM finance_payables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$3 AND d.document_type='opening_credit'",&[&s.tenant(),&company,&credit]).await?.ok_or_else(||invalid("credit_document_id","must identify a supplier credit"))?.get(0);
        let search = input["search"].as_str().unwrap_or("");
        let after = input["after_id"].as_i64().unwrap_or(0);
        let rows=c.query("SELECT to_jsonb(d)||jsonb_build_object('available',finance_payables_residual($1,$2,d.id,'infinity'::date,9223372036854775807,9223372036854775807)) FROM finance_payables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.party_key::text=$3 AND d.currency_code=$4 AND d.document_type='bill' AND d.status='posted' AND d.id>$5 AND NOT EXISTS(
            SELECT 1 FROM finance_payables_bill_supplier_issues x
            WHERE x.tenant_id=d.tenant_id AND x.company_id=d.company_id AND x.document_id=d.id
        ) AND (strpos(lower(COALESCE(d.party_document_number,'')),lower($6))>0) AND NOT EXISTS(SELECT 1 FROM finance_payables_opening_items i JOIN finance_payables_opening_decisions x ON x.replaces_batch_id=i.batch_id AND x.tenant_id=$1 AND x.company_id=$2 WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id) AND finance_payables_residual($1,$2,d.id,'infinity'::date,9223372036854775807,9223372036854775807)>0 ORDER BY d.id LIMIT 101",&[&s.tenant(),&company,&source["party_key"].as_str().map(str::to_owned).unwrap_or_else(||source["party_key"].to_string()),&source["currency_code"].as_str().ok_or(Error::Internal)?,&after,&search]).await?;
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
