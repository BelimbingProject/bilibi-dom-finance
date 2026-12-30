//! Ordinary customer prepayment deposits and their subsequent multi-currency
//! allocations to issued invoices.
mod allocate;
pub(crate) mod operations;

use crate::{
    authorize, invalid,
    posting::{input_money, owner, required_date},
    records::{money, optional_money},
    store::{self, Table, CUSTOMERS, SETUPS},
    validation as v, ReceivableError as R, Receivables, Result, MODULE, POST_PAYMENTS, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_ledger::{
    AccountType, EntryOwner, ListPage, ListRequest, MinorUnits, Money, NewEntry, NewLine,
    PostOptions, Reversal,
};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub(crate) const PREPAYMENT_SOURCE: &str = "finance/receivables/prepayment";

pub(super) const PREPAYMENTS: Table = Table {
    name: "finance_receivables_prepayments",
    kind: "finance.receivables.prepayment",
    columns: &[
        "id",
        "customer_id",
        "prepayment_number",
        "prepayment_reference",
        "deposit_date",
        "currency_code",
        "currency_minor_units",
        "functional_currency_code",
        "exchange_rate",
        "rate_type",
        "amount",
        "functional_amount",
        "deposit_account_id",
        "prepayment_account_id",
        "reference",
        "description",
        "ledger_entry_id",
        "ledger_entry_number",
        "recorded_by_user_id",
        "recorded_by_impersonator_id",
    ],
    timestamps: false,
};

const PREPAYMENT_REVERSALS: Table = Table {
    name: "finance_receivables_prepayment_reversals",
    kind: "finance.receivables.prepayment_reversal",
    columns: &[
        "prepayment_id",
        "reversal_date",
        "reason",
        "ledger_entry_id",
        "ledger_entry_number",
        "reversed_by_user_id",
        "reversed_by_impersonator_id",
    ],
    timestamps: false,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepaymentReversal {
    pub reversal_date: String,
    pub reason: String,
    pub ledger_entry_id: i64,
    pub ledger_entry_number: i64,
    pub reversed_by_user_id: i64,
    pub reversed_by_impersonator_id: Option<i64>,
    pub reversed_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepaymentAllocationLine {
    pub line_number: i32,
    pub document_id: i64,
    pub currency_code: String,
    pub deposit_exchange_rate: Decimal,
    pub invoice_exchange_rate: Decimal,
    #[serde(deserialize_with = "money")]
    pub amount: Money,
    #[serde(deserialize_with = "money")]
    pub functional_deposit_amount: Money,
    #[serde(deserialize_with = "money")]
    pub functional_settled_amount: Money,
    #[serde(deserialize_with = "money")]
    pub realized_fx_gain_loss: Money,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepaymentAllocationReversal {
    pub reversal_date: String,
    pub reason: String,
    pub ledger_entry_id: i64,
    pub ledger_entry_number: i64,
    pub reversed_by_user_id: i64,
    pub reversed_by_impersonator_id: Option<i64>,
    pub reversed_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepaymentAllocation {
    pub id: i64,
    pub prepayment_id: i64,
    pub allocation_number: i64,
    pub allocation_date: String,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub functional_currency_code: String,
    #[serde(deserialize_with = "money")]
    pub amount: Money,
    #[serde(deserialize_with = "money")]
    pub functional_deposit_amount: Money,
    #[serde(deserialize_with = "money")]
    pub functional_settled_amount: Money,
    #[serde(deserialize_with = "money")]
    pub realized_fx_gain_loss: Money,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub ledger_entry_id: i64,
    pub ledger_entry_number: i64,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    pub recorded_at: String,
    pub lines: Vec<PrepaymentAllocationLine>,
    pub reversal: Option<PrepaymentAllocationReversal>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prepayment {
    pub id: i64,
    pub customer_id: i64,
    pub prepayment_number: i64,
    pub prepayment_reference: String,
    pub deposit_date: String,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub functional_currency_code: String,
    pub exchange_rate: Decimal,
    pub rate_type: Option<String>,
    #[serde(deserialize_with = "money")]
    pub amount: Money,
    #[serde(deserialize_with = "money")]
    pub functional_amount: Money,
    #[serde(deserialize_with = "money")]
    pub remaining_amount: Money,
    #[serde(deserialize_with = "money")]
    pub functional_remaining_amount: Money,
    pub status: String,
    pub deposit_account_id: i64,
    pub prepayment_account_id: i64,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub ledger_entry_id: i64,
    pub ledger_entry_number: i64,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    pub recorded_at: String,
    pub reversal: Option<PrepaymentReversal>,
    pub allocations: Vec<PrepaymentAllocation>,
}

#[derive(Clone, Debug, Default)]
pub struct PrepaymentQuery {
    pub list: ListRequest,
    pub customer_id: Option<i64>,
    pub currency_code: Option<String>,
    /// `open`, `partially_allocated`, `allocated`, `reversed`, or `unallocated`
    /// (open + partially allocated, i.e. remaining > 0).
    pub status: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPrepaymentPartySummary {
    pub customer_id: i64,
    pub customer_code: String,
    pub customer_name: String,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub open_count: i64,
    #[serde(deserialize_with = "money")]
    pub original_amount: Money,
    #[serde(deserialize_with = "money")]
    pub remaining_amount: Money,
    #[serde(deserialize_with = "money")]
    pub functional_remaining_amount: Money,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPrepaymentSummary {
    pub company_id: i64,
    pub as_of: Option<String>,
    pub functional_currency_code: String,
    pub functional_minor_units: i16,
    #[serde(deserialize_with = "optional_money")]
    pub total_functional_remaining: Option<Money>,
    pub parties: Vec<OpenPrepaymentPartySummary>,
}

pub(super) const ALLOCATION_READ: &str = "SELECT to_jsonb(a) || jsonb_build_object(
 'lines',COALESCE((SELECT jsonb_agg(to_jsonb(l) ORDER BY l.line_number) FROM finance_receivables_prepayment_allocation_lines l WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.allocation_id=a.id),'[]'::jsonb),
 'reversal',(SELECT to_jsonb(r) FROM finance_receivables_prepayment_allocation_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.allocation_id=a.id))
 FROM finance_receivables_prepayment_allocations a WHERE a.tenant_id=$1 AND a.company_id=$2";

pub(super) const PREPAYMENT_READ: &str = "SELECT to_jsonb(p) || jsonb_build_object(
 'remaining_amount',finance_receivables_prepayment_remaining(p.id),
 'functional_remaining_amount',finance_receivables_prepayment_functional_remaining(p.id),
 'status',CASE
   WHEN EXISTS(SELECT 1 FROM finance_receivables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id) THEN 'reversed'
   WHEN finance_receivables_prepayment_remaining(p.id)=0 THEN 'allocated'
   WHEN finance_receivables_prepayment_remaining(p.id)<p.amount THEN 'partially_allocated'
   ELSE 'open'
 END,
 'reversal',(SELECT to_jsonb(r) FROM finance_receivables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id),
 'allocations',COALESCE((SELECT jsonb_agg(
   to_jsonb(a) || jsonb_build_object(
     'lines',COALESCE((SELECT jsonb_agg(to_jsonb(l) ORDER BY l.line_number) FROM finance_receivables_prepayment_allocation_lines l WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.allocation_id=a.id),'[]'::jsonb),
     'reversal',(SELECT to_jsonb(ar) FROM finance_receivables_prepayment_allocation_reversals ar WHERE ar.tenant_id=$1 AND ar.company_id=$2 AND ar.allocation_id=a.id)
   ) ORDER BY a.allocation_number
 ) FROM finance_receivables_prepayment_allocations a WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.prepayment_id=p.id),'[]'::jsonb))
 FROM finance_receivables_prepayments p WHERE p.tenant_id=$1 AND p.company_id=$2";

pub(super) struct PreparedPrepayment {
    pub after: Value,
    pub entry: NewEntry,
    pub options: PostOptions,
    pub facts: Value,
    pub currency_code: String,
    pub book_currency_code: String,
}

pub(super) struct PreparedPrepaymentReversal {
    pub before: Prepayment,
    pub after: Value,
    pub owner: EntryOwner,
    pub reversal: Reversal,
}

pub(super) async fn read_prepayment(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<Prepayment> {
    let row = client
        .query_opt(
            &format!("{PREPAYMENT_READ} AND p.id=$3"),
            &[&tenant, &company, &id],
        )
        .await?
        .ok_or(R::PrepaymentNotFound)?;
    Ok(store::decode(row.get(0))?)
}

pub(super) async fn read_allocation(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<PrepaymentAllocation> {
    let row = client
        .query_opt(
            &format!("{ALLOCATION_READ} AND a.id=$3"),
            &[&tenant, &company, &id],
        )
        .await?
        .ok_or(R::PrepaymentAllocationNotFound)?;
    Ok(store::decode(row.get(0))?)
}

/// Minimum available balance of a customer deposit from `since` across all later
/// allocation and allocation-reversal dates.
pub(super) async fn lowest_prepayment(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    prepayment_id: i64,
    since: Date,
) -> Result<Money> {
    let row = client
        .query_opt(
            "SELECT min(finance_receivables_prepayment_residual($1,$2,$3,balance_day,9223372036854775807)) \
             FROM ( \
               SELECT $4::text::date AS balance_day \
               UNION SELECT allocation_date FROM finance_receivables_prepayment_allocations \
                 WHERE tenant_id=$1 AND company_id=$2 AND prepayment_id=$3 AND allocation_date>$4::text::date \
               UNION SELECT r.reversal_date FROM finance_receivables_prepayment_allocation_reversals r \
                 JOIN finance_receivables_prepayment_allocations a ON a.id=r.allocation_id \
                   AND a.tenant_id=$1 AND a.company_id=$2 \
                 WHERE r.tenant_id=$1 AND r.company_id=$2 AND a.prepayment_id=$3 AND r.reversal_date>$4::text::date \
             ) dates",
            &[&tenant, &company, &prepayment_id, &since.to_string()],
        )
        .await?
        .ok_or(Error::Internal)?;
    let amount: Decimal = row.get(0);
    Ok(Money::parse(
        &amount.to_string(),
        MinorUnits::new(4).ok_or(Error::Internal)?,
    )
    .map_err(|_| Error::Internal)?)
}

async fn historical_controls(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
) -> Result<Vec<i64>> {
    Ok(client
        .query(
            "SELECT receivable_account_id FROM finance_receivables_documents \
             WHERE tenant_id=$1 AND company_id=$2 AND receivable_account_id IS NOT NULL \
             UNION SELECT receivable_account_id FROM finance_receivables_setups \
             WHERE tenant_id=$1 AND company_id=$2",
            &[&tenant, &company],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

impl Receivables {
    /// Record an unallocated customer prepayment deposit, posting cash against
    /// a customer-deposit liability account.
    pub async fn record_prepayment(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        attrs: &Value,
    ) -> Result<Prepayment> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                POST_PAYMENTS,
                "finance.receivables.record_prepayment",
            )
            .await?;
        let result = self
            .record_prepayment_on(&mut tx, scope, company, attrs)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(crate) async fn prepare_prepayment(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        attrs: &Value,
    ) -> Result<PreparedPrepayment> {
        self.join(client, scope, company, POST_PAYMENTS).await?;
        let tenant = scope.tenant();
        let book = self.ledger.get_book_on(client, scope, company).await?;
        let setup = store::find(client, SETUPS, tenant, company, None)
            .await?
            .ok_or(R::NotConfigured)?;
        let chart = self.ledger.list_accounts_on(client, scope, company).await?;
        let mut data = v::merge(
            None,
            attrs,
            &[
                "customer_id",
                "deposit_date",
                "amount",
                "currency_code",
                "exchange_rate",
                "rate_type",
                "deposit_account_id",
                "prepayment_account_id",
                "reference",
                "description",
            ],
        )?;
        v::integer(&mut data, "customer_id", true)?;
        v::integer(&mut data, "deposit_account_id", true)?;
        let explicit_prep_acct = v::integer(&mut data, "prepayment_account_id", false)?;
        let prep_account_id = explicit_prep_acct
            .or_else(|| setup["customer_deposit_account_id"].as_i64())
            .ok_or_else(|| {
                invalid(
                    "prepayment_account_id",
                    "configure a customer deposit account in Receivables settings or choose a liability account",
                )
            })?;
        data["prepayment_account_id"] = json!(prep_account_id);

        let date = required_date(&mut data, "deposit_date")?;
        let resolved_currency = self
            .resolve_currency_with_saved(
                client,
                scope,
                attrs.get("currency_code"),
                &book.currency_code,
                &book.currency_code,
                book.minor_units,
                "currency_code",
                None,
            )
            .await?;
        let txn_units = resolved_currency.minor_units;
        let is_book = resolved_currency.code == book.currency_code;
        let amount = input_money(&mut data, txn_units)?;
        let explicit_rate =
            crate::fx::parse_exchange_rate(attrs.get("exchange_rate"), "exchange_rate")?;
        let explicit_rate_type = crate::fx::parse_rate_type(attrs.get("rate_type"), "rate_type")?;
        let posting_rate = self
            .resolve_posting_rate(
                client,
                scope,
                company,
                &resolved_currency.code,
                &book.currency_code,
                explicit_rate,
                explicit_rate_type,
                date,
            )
            .await?;
        let rate = posting_rate.exchange_rate;
        let func_amount = if is_book {
            amount
        } else {
            crate::fx::convert_positive(amount, rate, book.minor_units, "amount")?
        };

        v::text(&mut data, "reference", false, 100)?;
        v::text(&mut data, "description", false, 500)?;
        v::account(&mut data, "deposit_account_id", &chart, AccountType::Asset)?;
        v::account(
            &mut data,
            "prepayment_account_id",
            &chart,
            AccountType::Liability,
        )?;
        let deposit_account_id = data["deposit_account_id"].as_i64().ok_or(Error::Internal)?;
        let controls = historical_controls(client, tenant, company).await?;
        if controls.contains(&deposit_account_id) {
            return Err(invalid(
                "deposit_account_id",
                "is an account that records amounts customers owe; choose the bank or cash account deposits are paid into",
            ));
        }

        let customer_row = store::find(
            client,
            CUSTOMERS,
            tenant,
            company,
            data["customer_id"].as_i64(),
        )
        .await?
        .ok_or_else(|| invalid("customer_id", "is not a customer of this company"))?;
        let customer = self.customer(client, scope, customer_row).await?;
        if !customer.active {
            return Err(invalid(
                "customer_id",
                "This customer is inactive, so a deposit cannot be recorded for it",
            ));
        }
        if !customer.party.active() {
            let what = if customer.party.kind == "person" {
                "person"
            } else {
                "company"
            };
            return Err(invalid(
                "customer_id",
                format!(
                    "This {what} is {}, so a deposit cannot be recorded for it",
                    customer.party.status
                ),
            ));
        }

        let number: i64 = client
            .query_opt(
                "SELECT COALESCE(max(prepayment_number),0)+1 FROM finance_receivables_prepayments WHERE tenant_id=$1 AND company_id=$2",
                &[&tenant, &company],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        let prepayment_reference = format!("DEP-{number:04}");
        let lines = if is_book {
            vec![
                NewLine::debit(deposit_account_id, amount),
                NewLine::credit(prep_account_id, amount),
            ]
        } else {
            vec![
                NewLine::foreign_debit(
                    deposit_account_id,
                    &resolved_currency.code,
                    rate,
                    amount.amount(),
                    func_amount,
                ),
                NewLine::foreign_credit(
                    prep_account_id,
                    &resolved_currency.code,
                    rate,
                    amount.amount(),
                    func_amount,
                ),
            ]
        };
        let entry = NewEntry {
            entry_date: date,
            description: format!(
                "Customer deposit {prepayment_reference} · {}",
                customer.name
            ),
            reference: Some(prepayment_reference.clone()),
            lines,
        };
        let options = PostOptions {
            owner: None,
            settlement_account_ids: vec![],
            allow_withdrawn_currencies: false,
            copied: false,
        };
        data["prepayment_number"] = json!(number);
        data["prepayment_reference"] = json!(prepayment_reference);
        data["currency_code"] = json!(resolved_currency.code);
        data["currency_minor_units"] = json!(i16::from(txn_units.get()));
        data["functional_currency_code"] = json!(book.currency_code);
        data["exchange_rate"] = json!(rate);
        data["rate_type"] = json!(posting_rate.rate_type);
        data["functional_amount"] = json!(func_amount);
        data["recorded_by_user_id"] = json!(scope.user());
        data["recorded_by_impersonator_id"] = json!(scope.impersonator().map(|s| s.user()));
        let deposit_acct = chart.iter().find(|a| a.id == deposit_account_id).cloned();
        let liability_acct = chart.iter().find(|a| a.id == prep_account_id).cloned();
        Ok(PreparedPrepayment {
            after: data,
            entry,
            options,
            currency_code: resolved_currency.code,
            book_currency_code: book.currency_code.clone(),
            facts: json!({
                "book": book,
                "customer": customer,
                "deposit_account": deposit_acct,
                "prepayment_account": liability_acct,
                "effective_rate_id": posting_rate.effective_rate_id,
                "owner": {"module": MODULE, "record": "prepayment:<allocated at commit>"},
            }),
        })
    }

    pub(crate) async fn record_prepayment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        attrs: &Value,
    ) -> Result<Prepayment> {
        let PreparedPrepayment {
            after: mut data,
            entry,
            mut options,
            currency_code,
            book_currency_code,
            ..
        } = self
            .prepare_prepayment(tx.sql(), scope, company, attrs)
            .await?;
        self.mark_currency_used(tx, scope, &currency_code, &book_currency_code)
            .await?;
        let tenant = scope.tenant();
        let id: i64 = tx
            .sql()
            .query_one(
                "SELECT nextval(pg_get_serial_sequence('finance_receivables_prepayments','id'))",
                &[],
            )
            .await
            .map_err(Error::from)?
            .get(0);
        options.owner = Some(owner("prepayment", id));
        let posted = self
            .ledger
            .post_entry_in(tx, scope, company, &entry, &options)
            .await?;
        data["id"] = json!(id);
        data["ledger_entry_id"] = json!(posted.id);
        data["ledger_entry_number"] = json!(posted.entry_number);
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                store::save(sql, PREPAYMENTS, tenant, company, None, data, &mut changes).await?;
                Ok(((), changes))
            })
        })
        .await?;
        read_prepayment(tx.sql(), tenant, company, id).await
    }

    /// Reverse an unallocated customer prepayment deposit.
    pub async fn reverse_prepayment(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<Prepayment> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                POST_PAYMENTS,
                "finance.receivables.reverse_prepayment",
            )
            .await?;
        let result = self
            .reverse_prepayment_on(&mut tx, scope, company, id, attrs)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(crate) async fn prepare_prepayment_reversal(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<PreparedPrepaymentReversal> {
        self.join(client, scope, company, POST_PAYMENTS).await?;
        let prepayment = read_prepayment(client, scope.tenant(), company, id).await?;
        if prepayment.reversal.is_some() {
            return Err(R::AlreadyReversed);
        }
        if prepayment.allocations.iter().any(|a| a.reversal.is_none()) {
            return Err(invalid(
                "prepayment_id",
                "has active allocations; reverse all allocations before reversing this deposit",
            ));
        }
        let mut data = v::merge(None, attrs, &["reversal_date", "reason"])?;
        let date = required_date(&mut data, "reversal_date")?;
        v::text(&mut data, "reason", true, 500)?;
        let date_str = date.to_string();
        if date_str < prepayment.deposit_date {
            return Err(invalid(
                "reversal_date",
                "cannot be before the deposit date",
            ));
        }
        for alloc in &prepayment.allocations {
            if let Some(rev) = &alloc.reversal {
                if date_str < rev.reversal_date {
                    return Err(invalid(
                        "reversal_date",
                        "cannot be before the latest allocation reversal date",
                    ));
                }
            }
        }
        let reversal = Reversal {
            entry_date: date,
            description: format!(
                "Reversal of customer deposit {}",
                prepayment.prepayment_reference
            ),
            reference: None,
        };
        Ok(PreparedPrepaymentReversal {
            before: prepayment,
            after: data,
            owner: owner("prepayment", id),
            reversal,
        })
    }

    pub(crate) async fn reverse_prepayment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
        attrs: &Value,
    ) -> Result<Prepayment> {
        let PreparedPrepaymentReversal {
            before: prepayment,
            after: mut data,
            owner,
            reversal,
        } = self
            .prepare_prepayment_reversal(tx.sql(), scope, company, id, attrs)
            .await?;
        let tenant = scope.tenant();
        let entry = self
            .ledger
            .reverse_owned_entry(
                tx,
                scope,
                company,
                prepayment.ledger_entry_id,
                &owner,
                &reversal,
            )
            .await?;
        data["prepayment_id"] = json!(id);
        data["ledger_entry_id"] = json!(entry.id);
        data["ledger_entry_number"] = json!(entry.entry_number);
        data["reversed_by_user_id"] = json!(scope.user());
        data["reversed_by_impersonator_id"] = json!(scope.impersonator().map(|s| s.user()));
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                store::save(
                    sql,
                    PREPAYMENT_REVERSALS,
                    tenant,
                    company,
                    None,
                    data,
                    &mut changes,
                )
                .await?;
                Ok(((), changes))
            })
        })
        .await?;
        read_prepayment(tx.sql(), tenant, company, id).await
    }

    pub async fn get_prepayment(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Prepayment> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company, VIEW).await?;
        read_prepayment(&**client, scope.tenant(), company, id).await
    }

    /// One page of customer deposits, searched by number, reference,
    /// currency or customer, newest first unless asked otherwise.
    pub async fn page_prepayments(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        query: &PrepaymentQuery,
    ) -> Result<ListPage<Prepayment>> {
        let client = db.get().await.map_err(Error::from)?;
        self.page_prepayments_on(&**client, scope, company, query)
            .await
    }

    pub(crate) async fn page_prepayments_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        query: &PrepaymentQuery,
    ) -> Result<ListPage<Prepayment>> {
        self.authorize_on(client, scope, company, VIEW).await?;
        let order = query.list.order_by(
            &[
                ("number", "p.prepayment_number"),
                ("payment_date", "p.deposit_date"),
                ("amount", "p.functional_amount"),
            ],
            "p.id",
        );
        let (true, Some(order)) = (query.list.valid(), order) else {
            return Err(R::InvalidOption);
        };
        if query.customer_id.is_some_and(|id| id <= 0) {
            return Err(R::InvalidOption);
        }
        let currency = query
            .currency_code
            .as_deref()
            .map(|c| c.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty());
        if let Some(status) = query.status.as_deref() {
            if !matches!(
                status,
                "open" | "partially_allocated" | "allocated" | "reversed" | "unallocated"
            ) {
                return Err(R::InvalidOption);
            }
        }
        let status_filter = match query.status.as_deref() {
            Some("open") => " AND NOT EXISTS(SELECT 1 FROM finance_receivables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id) AND finance_receivables_prepayment_remaining(p.id)=p.amount",
            Some("partially_allocated") => " AND NOT EXISTS(SELECT 1 FROM finance_receivables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id) AND finance_receivables_prepayment_remaining(p.id)>0 AND finance_receivables_prepayment_remaining(p.id)<p.amount",
            Some("unallocated") => " AND NOT EXISTS(SELECT 1 FROM finance_receivables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id) AND finance_receivables_prepayment_remaining(p.id)>0",
            Some("allocated") => " AND NOT EXISTS(SELECT 1 FROM finance_receivables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id) AND finance_receivables_prepayment_remaining(p.id)=0",
            Some("reversed") => " AND EXISTS(SELECT 1 FROM finance_receivables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id)",
            _ => "",
        };
        let tenant = scope.tenant();
        let search = query.list.search.as_str();
        let named = self
            .customers_named(
                client,
                scope,
                company,
                "finance_receivables_prepayments",
                search,
            )
            .await?;
        let filter = format!(
            " FROM finance_receivables_prepayments p WHERE p.tenant_id=$1 AND p.company_id=$2 \
             AND ($3::bigint IS NULL OR p.customer_id=$3) AND ($4::text IS NULL OR p.currency_code=$4) \
             AND ($5='' OR strpos(lower(p.prepayment_reference),lower($5))>0 OR strpos(lower(COALESCE(p.reference,'')),lower($5))>0 OR strpos(lower(p.currency_code),lower($5))>0 OR p.customer_id=ANY($6::bigint[])){status_filter}"
        );
        let total: i64 = client
            .query_opt(
                &format!("SELECT count(*){filter}"),
                &[
                    &tenant,
                    &company,
                    &query.customer_id,
                    &currency,
                    &search,
                    &named,
                ],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        let (page, offset) = query.list.window(total);
        // Pick the page's keys first, then read only those deposits in full.
        let ids: Vec<i64> = client
            .query(
                &format!("SELECT p.id{filter} ORDER BY {order} LIMIT $7 OFFSET $8"),
                &[
                    &tenant,
                    &company,
                    &query.customer_id,
                    &currency,
                    &search,
                    &named,
                    &query.list.page_size,
                    &offset,
                ],
            )
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect();
        let records = client
            .query(
                &format!("{PREPAYMENT_READ} AND p.id=ANY($3) ORDER BY {order}"),
                &[&tenant, &company, &ids],
            )
            .await?
            .into_iter()
            .map(|r| store::decode(r.get(0)).map_err(R::from))
            .collect::<Result<_>>()?;
        Ok(ListPage {
            records,
            total,
            page,
            page_size: query.list.page_size,
        })
    }

    /// Open (unallocated) customer deposits grouped by customer and currency.
    pub async fn open_prepayment_summary(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        customer_id: Option<i64>,
        currency_code: Option<&str>,
        as_of: Option<Date>,
    ) -> Result<OpenPrepaymentSummary> {
        let client = db.get().await.map_err(Error::from)?;
        self.open_prepayment_summary_on(
            &**client,
            scope,
            company,
            customer_id,
            currency_code,
            as_of.map(|day| (day, i64::MAX)),
        )
        .await
    }

    pub(crate) async fn open_prepayment_summary_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        customer_id: Option<i64>,
        currency_code: Option<&str>,
        at: Option<(Date, i64)>,
    ) -> Result<OpenPrepaymentSummary> {
        self.authorize_on(client, scope, company, VIEW).await?;
        if customer_id.is_some_and(|id| id <= 0) {
            return Err(R::InvalidOption);
        }
        let currency = currency_code
            .map(|c| c.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty());
        let book = self.ledger.get_book_on(client, scope, company).await?;
        let day_text = at.map(|(day, _)| day.to_string());
        let posting = at.map_or(i64::MAX, |(_, entry)| entry);
        let rows = client
            .query(
                "WITH open_rows AS ( \
                   SELECT p.customer_id, p.currency_code, p.currency_minor_units, p.amount, \
                     CASE WHEN $5::text IS NULL THEN finance_receivables_prepayment_remaining(p.id) \
                          ELSE finance_receivables_prepayment_residual($1,$2,p.id,$5::text::date,$6) END AS rem, \
                     CASE WHEN $5::text IS NULL THEN finance_receivables_prepayment_functional_remaining(p.id) \
                          ELSE finance_receivables_prepayment_functional_residual($1,$2,p.id,$5::text::date,$6) END AS func_rem \
                   FROM finance_receivables_prepayments p \
                   WHERE p.tenant_id=$1 AND p.company_id=$2 \
                     AND ($3::bigint IS NULL OR p.customer_id=$3) \
                     AND ($4::text IS NULL OR p.currency_code=$4) \
                     AND p.ledger_entry_number <= $6 AND ($5::text IS NULL OR p.deposit_date<=$5::text::date) \
                 ) \
                 SELECT customer_id, currency_code, max(currency_minor_units)::smallint, \
                        count(*)::bigint, sum(amount), sum(rem), sum(func_rem) \
                 FROM open_rows \
                 WHERE rem > 0 OR func_rem > 0 \
                 GROUP BY customer_id, currency_code \
                 ORDER BY customer_id, currency_code",
                &[&scope.tenant(), &company, &customer_id, &currency, &day_text, &posting],
            )
            .await?;

        // Name only the customers with an open deposit: reading every
        // customer's full record made this take seconds per thousand.
        let ids: Vec<i64> = rows.iter().map(|row| row.get(0)).collect();
        let labels = self.customer_names(client, scope, company, &ids).await?;

        let mut parties = Vec::with_capacity(rows.len());
        let mut total_func = Decimal::ZERO;
        for row in rows {
            let cid: i64 = row.get(0);
            let ccy: String = row.get(1);
            let units_i16: i16 = row.get(2);
            let txn_units = MinorUnits::new(i64::from(units_i16)).ok_or(Error::Internal)?;
            let orig_dec: Decimal = row.get(4);
            let rem_dec: Decimal = row.get(5);
            let func_dec: Decimal = row.get(6);
            total_func += func_dec;
            let (code, name) = labels
                .get(&cid)
                .cloned()
                .unwrap_or_else(|| (format!("#{cid}"), format!("Customer #{cid}")));
            parties.push(OpenPrepaymentPartySummary {
                customer_id: cid,
                customer_code: code,
                customer_name: name,
                currency_code: ccy,
                currency_minor_units: units_i16,
                open_count: row.get(3),
                original_amount: Money::new(orig_dec, txn_units).map_err(|_| Error::Internal)?,
                remaining_amount: Money::new(rem_dec, txn_units).map_err(|_| Error::Internal)?,
                functional_remaining_amount: Money::new(func_dec, book.minor_units)
                    .map_err(|_| Error::Internal)?,
            });
        }
        parties.sort_by(|a, b| {
            (&a.customer_code, &a.currency_code).cmp(&(&b.customer_code, &b.currency_code))
        });
        let total_functional_remaining =
            Some(Money::new(total_func, book.minor_units).map_err(|_| Error::Internal)?);
        Ok(OpenPrepaymentSummary {
            company_id: company,
            as_of: day_text,
            functional_currency_code: book.currency_code,
            functional_minor_units: i16::from(book.minor_units.get()),
            total_functional_remaining,
            parties,
        })
    }
}
