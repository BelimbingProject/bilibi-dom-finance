//! Immutable opening-credit settlement. Every door joins this owner path and
//! rechecks dated capacity while holding the same company lock as the ledger.
mod pinned;

use crate::opening_operations::Conversion;
use crate::*;
use bilibi_agent_api::OperationClient;
use bilibi_database::Db;
use bilibi_finance_ledger::subledger::{
    self, CreditDesk, CreditSubledger, Instructions, Opened, PreparedSettlement, SettlementDraft,
};
use bilibi_finance_ledger::{Money, NewLine, Preparer};
use jiff::civil::Date;
use serde_json::{json, Value};

pub(crate) static CREDITS: CreditSubledger = CreditSubledger {
    register: &crate::opening::REGISTER,
    kind: "kind",
    entry_number: "ledger_entry_number",
    party: "customer",
    amounts: &[
        "amount",
        "currency_code",
        "exchange_rate",
        "functional_amount",
        "target_functional_amount",
        "realized_fx_gain_loss",
    ],
};

async fn cash_controls(c: &dyn OperationClient, s: &Scope, company: i64) -> Result<Vec<i64>> {
    Ok(c.query("SELECT receivable_account_id FROM finance_receivables_documents WHERE tenant_id=$1 AND company_id=$2 AND receivable_account_id IS NOT NULL UNION SELECT receivable_account_id FROM finance_receivables_setups WHERE tenant_id=$1 AND company_id=$2",&[&s.tenant(),&company]).await?.iter().map(|r|r.get(0)).collect())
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
    let row = c.query_opt("SELECT min(finance_receivables_residual($1,$2,$3,balance_day,9223372036854775807,9223372036854775807)) FROM (SELECT $4::text::date AS balance_day UNION SELECT effective_date FROM finance_receivables_settlements WHERE tenant_id=$1 AND company_id=$2 AND (credit_document_id=$3 OR target_document_id=$3) AND effective_date>$4::text::date UNION SELECT issue_date FROM finance_receivables_documents WHERE tenant_id=$1 AND company_id=$2 AND credited_document_id=$3 AND status='issued' AND issue_date>$4::text::date
 UNION SELECT p.payment_date FROM finance_receivables_payments p JOIN finance_receivables_allocations a ON a.payment_id=p.id AND a.tenant_id=$1 AND a.company_id=$2 WHERE p.tenant_id=$1 AND p.company_id=$2 AND a.document_id=$3 AND p.payment_date>$4::text::date
 UNION SELECT x.reversal_date FROM finance_receivables_payment_reversals x JOIN finance_receivables_allocations a ON a.payment_id=x.payment_id AND a.tenant_id=$1 AND a.company_id=$2 WHERE x.tenant_id=$1 AND x.company_id=$2 AND a.document_id=$3 AND x.reversal_date>$4::text::date
 UNION SELECT cs.contra_date FROM finance_receivables_contra_settlements cs WHERE cs.tenant_id=$1 AND cs.company_id=$2 AND cs.document_id=$3 AND cs.contra_date>$4::text::date
 UNION SELECT cr.reversal_date FROM finance_receivables_contra_reversals cr JOIN finance_receivables_contra_settlements cs ON cs.id=cr.contra_settlement_id AND cs.tenant_id=$1 AND cs.company_id=$2 WHERE cr.tenant_id=$1 AND cr.company_id=$2 AND cs.document_id=$3 AND cr.reversal_date>$4::text::date
 UNION SELECT pa.allocation_date FROM finance_receivables_prepayment_allocations pa JOIN finance_receivables_prepayment_allocation_lines pal ON pal.allocation_id=pa.id AND pal.tenant_id=$1 AND pal.company_id=$2 WHERE pa.tenant_id=$1 AND pa.company_id=$2 AND pal.document_id=$3 AND pa.allocation_date>$4::text::date
 UNION SELECT par.reversal_date FROM finance_receivables_prepayment_allocation_reversals par JOIN finance_receivables_prepayment_allocation_lines pal ON pal.allocation_id=par.allocation_id AND pal.tenant_id=$1 AND pal.company_id=$2 WHERE par.tenant_id=$1 AND par.company_id=$2 AND pal.document_id=$3 AND par.reversal_date>$4::text::date
 UNION SELECT e.effective_date FROM finance_receivables_write_off_events e JOIN finance_receivables_write_offs w ON w.id=e.write_off_id AND w.tenant_id=$1 AND w.company_id=$2 WHERE e.tenant_id=$1 AND e.company_id=$2 AND w.document_id=$3 AND e.effective_date>$4::text::date) dates", &[&tenant,&company,&document,&since.to_string()]).await?.ok_or(Error::Internal)?;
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
    Ok(CREDITS.report_pins(c, s, company, requested, day).await?)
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
        let row=c.query_opt("SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE",&[&s.tenant(),&company]).await?.ok_or(ReceivableError::CompanyNotFound)?;
        if row.get::<_, String>(0) == "archived" {
            return Err(ReceivableError::CompanyArchived);
        }
        let instructions = Instructions::read(action, input)?;
        let book = self.ledger.get_book_on(c, s, company).await?;
        let event = match CREDITS.open(c, s, company, instructions).await? {
            Opened::Recorded(settlement) => return Ok(*settlement),
            Opened::New(event) => event,
        };
        let (day, credit) = (event.instructions.day, event.credit);
        let (original, facts) = (&event.original, &event.facts);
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
        let amount = if let Some(event) = original {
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
        let credit_func = if let Some(event) = original {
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
        let target = event.target()?;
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
        let mut preparers = vec![event.importer()?];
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
            let target_func = if let Some(event) = original {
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
            if let Some(event) = original {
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
        let cash = event.cash()?;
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
            if let Some(event) = original {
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
        let fx_money = Money::new(fx_diff, book.minor_units).map_err(|_| Error::Internal)?;
        let amounts = json!({
            "amount": amount,
            "currency_code": credit_currency,
            "exchange_rate": settlement_rate,
            "functional_amount": credit_func,
            "target_functional_amount": target_func_opt,
            "realized_fx_gain_loss": fx_money,
        });
        let review = json!({
            "target": target_facts,
            "available_credit": available,
            "available_target": available_target,
            "minor_units": txn_units,
            "functional_currency_code": book.currency_code,
            "functional_minor_units": book.minor_units,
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
        let source: Value = c
            .query_opt(
                "SELECT to_jsonb(d) FROM finance_receivables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$3 AND d.kind='opening_credit'",
                &[&s.tenant(), &company, &credit],
            )
            .await?
            .ok_or_else(|| invalid("credit_document_id", "must identify a customer credit"))?
            .get(0);
        let search = input["search"].as_str().unwrap_or("");
        let after = input["after_id"].as_i64().unwrap_or(0);
        let rows = c
            .query(
                "SELECT (to_jsonb(d)-'print_facts')||jsonb_build_object('available',finance_receivables_residual($1,$2,d.id,'infinity'::date,9223372036854775807,9223372036854775807)) FROM finance_receivables_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.customer_id::text=$3 AND d.currency_code=$4 AND d.kind='invoice' AND d.status='issued' AND d.id>$5 AND (strpos(lower(COALESCE(d.document_reference,'')),lower($6))>0) AND NOT EXISTS(SELECT 1 FROM finance_receivables_opening_items i JOIN finance_receivables_opening_decisions x ON x.replaces_batch_id=i.batch_id AND x.tenant_id=$1 AND x.company_id=$2 WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id) AND finance_receivables_residual($1,$2,d.id,'infinity'::date,9223372036854775807,9223372036854775807)>0 ORDER BY d.id LIMIT 101",
                &[
                    &s.tenant(),
                    &company,
                    &source["customer_id"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| source["customer_id"].to_string()),
                    &source["currency_code"].as_str().ok_or(Error::Internal)?,
                    &after,
                    &search,
                ],
            )
            .await?;
        let more = rows.len() > 100;
        let targets: Vec<Value> = rows.into_iter().take(100).map(|r| r.get(0)).collect();
        let next = more
            .then(|| targets.last().map(|r| r["id"].clone()))
            .flatten();
        let control = source["receivable_account_id"]
            .as_i64()
            .ok_or(Error::Internal)?;
        let cash_controls = cash_controls(c, s, company).await?;
        let accounts = self
            .ledger
            .list_accounts_on(c, s, company)
            .await?
            .into_iter()
            .filter(|a| {
                a.postable()
                    && a.account_type == bilibi_finance_ledger::AccountType::Asset
                    && a.id != control
                    && !cash_controls.contains(&a.id)
            })
            .collect::<Vec<_>>();
        let book = self.ledger.get_book_on(c, s, company).await?;
        Ok(
            json!({"source":source,"targets":targets,"next_after_id":next,"cash_accounts":accounts,"book":book}),
        )
    }
}
