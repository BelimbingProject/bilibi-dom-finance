//! Company-scoped early-payment cash-discount terms, settlement rebate math,
//! settlement facts and domain event emission.
mod operations;

pub(super) use operations::bind;

use crate::{
    authorize, invalid,
    store::{self, CASH_DISCOUNT_TERMS},
    validation as v, Customer, Document, ReceivableError as R, Receivables, Result, MANAGE_SETUP,
    MODULE, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_events::{EventType, NewEvent, EVENTS};
use bilibi_finance_ledger::{Account, AccountType, MinorUnits, Money};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;

/// Domain event recorded in the payment transaction when a receipt settles one
/// or more invoices with an early-payment cash discount.
pub const EVENT_SETTLED: &str = "finance/receivables.cash_discount_settled";
/// Domain event recorded in the reversal transaction when a discounted receipt
/// is reversed.
pub const EVENT_REVERSED: &str = "finance/receivables.cash_discount_reversed";

inventory::submit! {
    Contribution::new(
        EVENTS,
        EVENT_SETTLED,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &EventType { version: 1 }
    )
}
inventory::submit! {
    Contribution::new(
        EVENTS,
        EVENT_REVERSED,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &EventType { version: 1 }
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashDiscountTerm {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub discount_days: i32,
    pub rate: Decimal,
    pub account_id: Option<i64>,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashDiscountAllocationFact {
    pub document_id: i64,
    pub document_reference: Option<String>,
    #[serde(default = "default_one")]
    pub invoice_exchange_rate: Decimal,
    #[serde(deserialize_with = "crate::records::money")]
    pub settled_amount: Money,
    #[serde(deserialize_with = "crate::records::money")]
    pub cash_received: Money,
    #[serde(deserialize_with = "crate::records::money")]
    pub discount_amount: Money,
    #[serde(default, deserialize_with = "crate::records::money")]
    pub functional_settled_amount: Money,
    #[serde(default, deserialize_with = "crate::records::money")]
    pub functional_cash_received: Money,
    #[serde(default, deserialize_with = "crate::records::money")]
    pub functional_discount_amount: Money,
    #[serde(default, deserialize_with = "crate::records::money")]
    pub realized_fx_gain_loss: Money,
    pub cash_discount_term_id: Option<i64>,
    pub discount_account_id: i64,
}

fn default_one() -> Decimal {
    Decimal::ONE
}

/// Immutable settlement fact for a receipt that granted an early-payment cash
/// discount, ordered by posting entry number for downstream consumers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashDiscountSettlement {
    pub payment_id: i64,
    pub payment_reference: String,
    pub payment_date: String,
    pub customer_id: i64,
    pub currency_code: String,
    #[serde(default)]
    pub functional_currency_code: String,
    #[serde(default = "default_one")]
    pub exchange_rate: Decimal,
    #[serde(deserialize_with = "crate::records::money")]
    pub cash_received: Money,
    #[serde(deserialize_with = "crate::records::money")]
    pub discount_total: Money,
    #[serde(default, deserialize_with = "crate::records::money")]
    pub functional_cash_received: Money,
    #[serde(default, deserialize_with = "crate::records::money")]
    pub functional_discount_total: Money,
    #[serde(default, deserialize_with = "crate::records::money")]
    pub realized_fx_gain_loss: Money,
    pub ledger_entry_id: i64,
    pub ledger_entry_number: i64,
    pub reversed: bool,
    pub reversal_date: Option<String>,
    pub reversal_ledger_entry_id: Option<i64>,
    pub reversal_ledger_entry_number: Option<i64>,
    pub allocations: Vec<CashDiscountAllocationFact>,
}

pub(crate) struct PreparedTerm {
    pub before: Option<Value>,
    pub after: Value,
    pub accounts: Vec<Account>,
}

pub(crate) struct ResolvedDiscount {
    pub settled_amount: Money,
    pub cash_received: Money,
    pub discount_amount: Money,
    pub cash_discount_term_id: Option<i64>,
    pub discount_account_id: Option<i64>,
}

/// Dated, unreversed allocation history row for cumulative discount capping.
pub(crate) struct PriorAllocation {
    pub payment_date: Date,
    pub settled_amount: Money,
    pub discount_amount: Money,
}

/// Agreed cash-discount term ID for `invoice`: ordinary invoices use only the
/// term saved when the invoice was issued; opening invoices may fall back to
/// the customer's default term.
pub(crate) fn agreed_term_id(invoice: &Document, customer: &Customer) -> Option<i64> {
    if invoice.opening.is_some() {
        invoice
            .cash_discount_term_id
            .or(customer.cash_discount_term_id)
    } else {
        invoice.cash_discount_term_id
    }
}

/// Batch-loads all cash-discount terms of `(tenant, company)` in one query.
pub(crate) async fn load_terms_map(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
) -> Result<HashMap<i64, CashDiscountTerm>> {
    let mut map = HashMap::new();
    for row in store::list(client, CASH_DISCOUNT_TERMS, tenant, company).await? {
        let term: CashDiscountTerm = store::decode(row)?;
        map.insert(term.id, term);
    }
    Ok(map)
}

/// Batch-loads dated, unreversed allocation history for `document_ids` in `currency_code`.
pub(crate) async fn load_prior_allocations(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    document_ids: &[i64],
    currency_code: &str,
    units: MinorUnits,
) -> Result<HashMap<i64, Vec<PriorAllocation>>> {
    let mut map: HashMap<i64, Vec<PriorAllocation>> = HashMap::new();
    if document_ids.is_empty() {
        return Ok(map);
    }
    let rows = client
        .query(
            "SELECT a.document_id, p.payment_date::text, a.settled_amount::text, a.discount_amount::text \
             FROM finance_receivables_allocations a \
             JOIN finance_receivables_payments p ON p.id = a.payment_id AND p.tenant_id = $1 AND p.company_id = $2 \
             WHERE a.tenant_id = $1 AND a.company_id = $2 AND a.document_id = ANY($3::bigint[]) AND p.currency_code = $4 \
               AND NOT EXISTS (SELECT 1 FROM finance_receivables_payment_reversals r WHERE r.tenant_id = $1 AND r.company_id = $2 AND r.payment_id = p.id)",
            &[&tenant, &company, &document_ids, &currency_code],
        )
        .await?;
    for row in rows {
        let payment_date: Date = row
            .get::<_, String>(1)
            .parse()
            .map_err(|_| Error::Internal)?;
        let settled_amount =
            Money::parse(row.get::<_, &str>(2), units).map_err(|_| Error::Internal)?;
        let discount_amount =
            Money::parse(row.get::<_, &str>(3), units).map_err(|_| Error::Internal)?;
        map.entry(row.get(0)).or_default().push(PriorAllocation {
            payment_date,
            settled_amount,
            discount_amount,
        });
    }
    Ok(map)
}

/// Last date (inclusive) on which an early-payment discount term applies.
pub(crate) fn cutoff_date(issue_date: Date, discount_days: i32) -> Option<Date> {
    issue_date
        .checked_add(jiff::SignedDuration::from_hours(
            i64::from(discount_days) * 24,
        ))
        .ok()
}

/// Percentage discount rounded half up to the book's minor units.
pub(crate) fn compute_discount(settled: Money, rate: Decimal, units: MinorUnits) -> Result<Money> {
    let raw = settled
        .amount()
        .checked_mul(rate)
        .and_then(|v| v.checked_div(Decimal::from(100)))
        .ok_or_else(|| invalid("discount_amount", "is out of range"))?;
    let rounded = raw.round_dp_with_strategy(
        u32::from(units.get()),
        RoundingStrategy::MidpointAwayFromZero,
    );
    Money::new(rounded, units).map_err(|e| invalid("discount_amount", e.to_string()))
}

/// Validates that `id` is a postable active income (contra-revenue) or expense
/// account in `chart`.
pub(crate) fn validate_discount_account(chart: &[Account], id: i64, field: &str) -> Result<()> {
    let Some(account) = chart.iter().find(|a| a.id == id) else {
        return Err(invalid(field, "is not a ledger account of this company"));
    };
    if account.is_group {
        return Err(invalid(
            field,
            "is a ledger account group; choose an account under it",
        ));
    }
    if !account.active {
        return Err(invalid(field, "is an inactive ledger account"));
    }
    if !matches!(
        account.account_type,
        AccountType::Income | AccountType::Expense
    ) {
        return Err(invalid(field, "must be a ledger income or expense account"));
    }
    Ok(())
}

pub(crate) async fn validate_active_term(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    term_id: i64,
    field: &str,
) -> Result<CashDiscountTerm> {
    let row = store::find(client, CASH_DISCOUNT_TERMS, tenant, company, Some(term_id))
        .await?
        .ok_or_else(|| invalid(field, "is not a cash discount term of this company"))?;
    let term: CashDiscountTerm = store::decode(row)?;
    if !term.active {
        return Err(invalid(field, "is an inactive cash discount term"));
    }
    Ok(term)
}

fn lookup_active_term<'a>(
    terms: &'a HashMap<i64, CashDiscountTerm>,
    term_id: i64,
    field: &str,
) -> Result<&'a CashDiscountTerm> {
    let term = terms
        .get(&term_id)
        .ok_or_else(|| invalid(field, "is not a cash discount term of this company"))?;
    if !term.active {
        return Err(invalid(field, "is an inactive cash discount term"));
    }
    Ok(term)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_allocation_discount(
    input: &Value,
    settled: Money,
    invoice: &Document,
    customer: &Customer,
    setup: &Value,
    chart: &[Account],
    payment_date: Date,
    units: MinorUnits,
    terms: &HashMap<i64, CashDiscountTerm>,
    prior_allocations: &[PriorAllocation],
) -> Result<ResolvedDiscount> {
    let apply_cash_discount = match input.get("apply_cash_discount") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(v)) => *v,
        Some(Value::String(s)) if s == "true" || s == "1" => true,
        Some(Value::String(s)) if s == "false" || s == "0" => false,
        Some(_) => return Err(invalid("apply_cash_discount", "is invalid")),
    };
    let mut tmp = v::merge(None, input, &["cash_discount_term_id", "discount_amount"])?;
    let explicit_term_id = v::integer(&mut tmp, "cash_discount_term_id", false)?;
    let explicit_discount = match tmp.get("discount_amount") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(_) => {
            let dec = v::decimal(
                &mut tmp,
                "discount_amount",
                false,
                Decimal::from(10_000_000_000_000_000_i64),
                units.get(),
            )?;
            Some(Money::new(dec, units).map_err(|e| invalid("discount_amount", e.to_string()))?)
        }
    };

    let requested = explicit_term_id.is_some()
        || apply_cash_discount
        || explicit_discount.is_some_and(|d| d.is_positive());
    if requested && (!invoice.tax_lines.is_empty() || invoice.tax_total.is_positive()) {
        let field = if explicit_term_id.is_some() || apply_cash_discount {
            "cash_discount_term_id"
        } else {
            "discount_amount"
        };
        return Err(invalid(
            field,
            "early-payment cash discounts are not supported on taxable invoices; issue a tax-adjusting credit note instead",
        ));
    }

    let agreed_id = agreed_term_id(invoice, customer);
    let term = if let Some(tid) = explicit_term_id {
        let expected = agreed_id.ok_or_else(|| {
            invalid(
                "cash_discount_term_id",
                "this invoice was issued without an early-payment cash discount term",
            )
        })?;
        if expected != tid {
            return Err(invalid(
                "cash_discount_term_id",
                "must match the early-payment cash discount term agreed on this invoice",
            ));
        }
        Some(lookup_active_term(terms, tid, "cash_discount_term_id")?)
    } else if apply_cash_discount {
        let tid = agreed_id.ok_or_else(|| {
            invalid(
                "apply_cash_discount",
                "no early-payment cash discount term is configured for this invoice",
            )
        })?;
        Some(lookup_active_term(terms, tid, "cash_discount_term_id")?)
    } else {
        None
    };

    let discount_amount = if let Some(t) = term {
        let issue_date: Date = invoice
            .issue_date
            .as_deref()
            .ok_or(Error::Internal)?
            .parse()
            .map_err(|_| Error::Internal)?;
        let cutoff = cutoff_date(issue_date, t.discount_days)
            .ok_or_else(|| invalid("payment_date", "is invalid"))?;
        if payment_date > cutoff {
            return Err(invalid(
                "cash_discount_term_id",
                format!(
                    "the early-payment discount window ended on {}",
                    bilibi_finance_ledger::dates::display(cutoff)
                ),
            ));
        }
        let mut prior_gross = Money::ZERO;
        let mut prior_discount = Money::ZERO;
        for prior in prior_allocations {
            if prior.payment_date <= cutoff {
                prior_gross = prior_gross + prior.settled_amount;
            }
            prior_discount = prior_discount + prior.discount_amount;
        }
        let single_max = compute_discount(settled, t.rate, units)?;
        let cumulative_max = compute_discount(prior_gross + settled, t.rate, units)?;
        let remaining_cumulative = if cumulative_max > prior_discount {
            cumulative_max - prior_discount
        } else {
            Money::ZERO
        };
        let max_discount = if single_max < remaining_cumulative {
            single_max
        } else {
            remaining_cumulative
        };
        if let Some(explicit) = explicit_discount {
            if !explicit.is_positive() {
                return Err(invalid(
                    "discount_amount",
                    "must be greater than 0 when a cash discount term is applied",
                ));
            }
            if explicit > max_discount {
                return Err(invalid(
                    "discount_amount",
                    format!(
                        "exceeds the maximum early-payment discount of {} for this term",
                        max_discount.display(units)
                    ),
                ));
            }
            explicit
        } else {
            if !max_discount.is_positive() {
                return Err(invalid(
                    "cash_discount_term_id",
                    "produces a zero remaining early-payment discount for this settled amount",
                ));
            }
            max_discount
        }
    } else {
        if explicit_discount.is_some_and(|d| d.is_positive()) {
            return Err(invalid(
                "discount_amount",
                "needs an early-payment cash discount term; choose one or apply the invoice's term",
            ));
        }
        Money::ZERO
    };

    if !discount_amount.is_positive() {
        return Ok(ResolvedDiscount {
            settled_amount: settled,
            cash_received: settled,
            discount_amount: Money::ZERO,
            cash_discount_term_id: None,
            discount_account_id: None,
        });
    }
    if discount_amount >= settled {
        return Err(invalid(
            "discount_amount",
            "must be less than the settled amount",
        ));
    }
    let account_id = term
        .and_then(|t| t.account_id)
        .or_else(|| setup["cash_discount_account_id"].as_i64())
        .ok_or_else(|| {
            invalid(
                "discount_amount",
                "Configure a cash discount account on this discount term or in Receivables settings before applying a cash discount.",
            )
        })?;
    validate_discount_account(chart, account_id, "discount_amount")?;
    let cash_received = settled - discount_amount;
    Ok(ResolvedDiscount {
        settled_amount: settled,
        cash_received,
        discount_amount,
        cash_discount_term_id: term.map(|t| t.id),
        discount_account_id: Some(account_id),
    })
}

const SETTLEMENT_FACT_SQL: &str = "SELECT jsonb_build_object(
 'payment_id',p.id,'payment_reference',p.payment_reference,'payment_date',p.payment_date::text,
 'customer_id',p.customer_id,'currency_code',p.currency_code,
 'functional_currency_code',p.functional_currency_code,'exchange_rate',p.exchange_rate,
 'cash_received',p.amount,'discount_total',p.discount_total,
 'functional_cash_received',p.functional_amount,'functional_discount_total',p.functional_discount_total,
 'realized_fx_gain_loss',p.realized_fx_gain_loss,
 'ledger_entry_id',p.ledger_entry_id,'ledger_entry_number',p.ledger_entry_number,
 'reversed',r.id IS NOT NULL,'reversal_date',r.reversal_date::text,
 'reversal_ledger_entry_id',r.ledger_entry_id,'reversal_ledger_entry_number',r.ledger_entry_number,
 'allocations',COALESCE((SELECT jsonb_agg(jsonb_build_object(
   'document_id',a.document_id,'document_reference',d.document_reference,
   'invoice_exchange_rate',a.invoice_exchange_rate,
   'settled_amount',a.settled_amount,'cash_received',a.cash_received,
   'discount_amount',a.discount_amount,
   'functional_settled_amount',a.functional_settled_amount,
   'functional_cash_received',a.functional_cash_received,
   'functional_discount_amount',a.functional_discount_amount,
   'realized_fx_gain_loss',a.realized_fx_gain_loss,
   'cash_discount_term_id',a.cash_discount_term_id,
   'discount_account_id',a.discount_account_id) ORDER BY a.id)
  FROM finance_receivables_allocations a
  JOIN finance_receivables_documents d ON d.id=a.document_id AND d.tenant_id=$1 AND d.company_id=$2
  WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.payment_id=p.id AND a.discount_amount>0),'[]'::jsonb))
 FROM finance_receivables_payments p
 LEFT JOIN finance_receivables_payment_reversals r ON r.tenant_id=$1 AND r.company_id=$2 AND r.payment_id=p.id
 WHERE p.tenant_id=$1 AND p.company_id=$2 AND p.discount_total>0";

impl Receivables {
    pub async fn list_cash_discount_terms(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
    ) -> Result<Vec<CashDiscountTerm>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company, VIEW).await?;
        store::list(&**client, CASH_DISCOUNT_TERMS, scope.tenant(), company)
            .await?
            .into_iter()
            .map(|v| store::decode(v).map_err(R::from))
            .collect()
    }

    pub async fn create_cash_discount_term(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        attrs: &Value,
    ) -> Result<CashDiscountTerm> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                MANAGE_SETUP,
                "finance.receivables.create_cash_discount_term",
            )
            .await?;
        let record = self
            .save_cash_discount_term_on(&mut tx, scope, company, None, attrs)
            .await?;
        tx.commit().await?;
        Ok(record)
    }

    pub async fn update_cash_discount_term(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<CashDiscountTerm> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                MANAGE_SETUP,
                "finance.receivables.update_cash_discount_term",
            )
            .await?;
        let record = self
            .save_cash_discount_term_on(&mut tx, scope, company, Some(id), attrs)
            .await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Follow receipts with early-payment cash discounts in posting order, for
    /// downstream consumers such as fiscal credit/debit note automation.
    pub async fn list_cash_discount_settlements(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        limit: Option<i64>,
        after_entry_number: Option<i64>,
    ) -> Result<Vec<CashDiscountSettlement>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company, VIEW).await?;
        self.list_cash_discount_settlements_on(&**client, scope, company, limit, after_entry_number)
            .await
    }

    pub(crate) async fn list_cash_discount_settlements_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        limit: Option<i64>,
        after_entry_number: Option<i64>,
    ) -> Result<Vec<CashDiscountSettlement>> {
        let limit = limit.unwrap_or(100);
        let after = after_entry_number.unwrap_or(0);
        if !(1..=500).contains(&limit) || after < 0 {
            return Err(R::InvalidOption);
        }
        client
            .query(
                &format!(
                    "{SETTLEMENT_FACT_SQL} AND p.ledger_entry_number>$3 ORDER BY p.ledger_entry_number LIMIT $4"
                ),
                &[&scope.tenant(), &company, &after, &limit],
            )
            .await?
            .into_iter()
            .map(|r| store::decode(r.get(0)).map_err(R::from))
            .collect()
    }

    pub(crate) async fn record_cash_discount_event(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        payment_id: i64,
        reversed: bool,
    ) -> Result<()> {
        let Some(row) = tx
            .sql()
            .query_opt(
                &format!("{SETTLEMENT_FACT_SQL} AND p.id=$3"),
                &[&scope.tenant(), &company, &payment_id],
            )
            .await
            .map_err(Error::from)?
        else {
            return Ok(());
        };
        let fact: CashDiscountSettlement = store::decode(row.get(0))?;
        let mut payload = json!({
            "company_id": company,
            "payment_id": fact.payment_id,
            "payment_reference": fact.payment_reference,
            "payment_date": fact.payment_date,
            "customer_id": fact.customer_id,
            "currency_code": fact.currency_code,
            "functional_currency_code": fact.functional_currency_code,
            "exchange_rate": fact.exchange_rate,
            "cash_received": fact.cash_received,
            "discount_total": fact.discount_total,
            "functional_cash_received": fact.functional_cash_received,
            "functional_discount_total": fact.functional_discount_total,
            "realized_fx_gain_loss": fact.realized_fx_gain_loss,
            "ledger_entry_id": fact.ledger_entry_id,
            "ledger_entry_number": fact.ledger_entry_number,
            "allocations": fact.allocations,
        });
        let (name, suffix) = if reversed {
            payload["reversal_date"] = json!(fact.reversal_date);
            payload["reversal_ledger_entry_id"] = json!(fact.reversal_ledger_entry_id);
            payload["reversal_ledger_entry_number"] = json!(fact.reversal_ledger_entry_number);
            (EVENT_REVERSED, "cash_discount_reversed")
        } else {
            (EVENT_SETTLED, "cash_discount_settled")
        };
        let subject = format!("payment:{payment_id}");
        let key = format!("company:{company}:payment:{payment_id}:{suffix}");
        self.events
            .record(
                tx,
                NewEvent {
                    name,
                    subject: &subject,
                    key: &key,
                    payload,
                },
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn prepare_cash_discount_term(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        id: Option<i64>,
        attrs: &Value,
    ) -> Result<PreparedTerm> {
        self.join(client, scope, company, MANAGE_SETUP).await?;
        let tenant = scope.tenant();
        let old = if let Some(id) = id {
            Some(
                store::find(client, CASH_DISCOUNT_TERMS, tenant, company, Some(id))
                    .await?
                    .ok_or(R::CashDiscountTermNotFound)?,
            )
        } else {
            None
        };
        let editable: Vec<_> = if id.is_some() {
            vec!["name", "account_id", "active"]
        } else {
            vec![
                "code",
                "name",
                "discount_days",
                "rate",
                "account_id",
                "active",
            ]
        };
        let defaults = json!({"active": true, "account_id": null});
        let mut data = v::merge(Some(old.as_ref().unwrap_or(&defaults)), attrs, &editable)?;
        if attrs
            .get("clear_account")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            if attrs.get("account_id").is_some_and(|v| !v.is_null()) {
                return Err(invalid(
                    "account_id",
                    "cannot be set when clear_account is true",
                ));
            }
            data["account_id"] = Value::Null;
        }
        for field in &editable {
            if attrs[*field].as_str().is_some_and(|s| s.trim().is_empty()) {
                if let Some(default) = defaults.get(*field) {
                    data[*field] = default.clone();
                }
            }
        }
        v::text(&mut data, "code", true, 50)?;
        v::text(&mut data, "name", true, 200)?;
        v::flag(&mut data, "active")?;
        v::range(&mut data, "discount_days", 0, 3650)?;
        v::decimal(&mut data, "rate", true, Decimal::from(100), 4)?;
        let account_id = v::integer(&mut data, "account_id", false)?;
        let mut accounts = Vec::new();
        if let Some(acc_id) = account_id {
            let chart = self.ledger.list_accounts_on(client, scope, company).await?;
            if old.as_ref().and_then(|o| o["account_id"].as_i64()) != Some(acc_id) {
                validate_discount_account(&chart, acc_id, "account_id")?;
            }
            accounts = chart.into_iter().filter(|a| a.id == acc_id).collect();
        }
        if id.is_none()
            && store::taken(
                client,
                CASH_DISCOUNT_TERMS,
                tenant,
                company,
                "code",
                &data["code"],
            )
            .await?
        {
            return Err(invalid("code", "has already been taken"));
        }
        Ok(PreparedTerm {
            before: old,
            after: data,
            accounts,
        })
    }

    pub(crate) async fn save_cash_discount_term_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: Option<i64>,
        attrs: &Value,
    ) -> Result<CashDiscountTerm> {
        let PreparedTerm {
            before: old,
            after: data,
            ..
        } = self
            .prepare_cash_discount_term(tx.sql(), scope, company, id, attrs)
            .await?;
        let tenant = scope.tenant();
        let new = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let mut changes = Vec::new();
                    let new = store::save(
                        sql,
                        CASH_DISCOUNT_TERMS,
                        tenant,
                        company,
                        old,
                        data,
                        &mut changes,
                    )
                    .await?;
                    Ok((new, changes))
                })
            })
            .await?;
        Ok(store::decode(new)?)
    }
}
