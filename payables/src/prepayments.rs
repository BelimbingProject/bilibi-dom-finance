//! Ordinary supplier prepayment advances and their subsequent multi-currency
//! allocations to posted supplier bills.
mod allocate;
pub(crate) mod operations;

use crate::{
    authorize, currency, invalid, join,
    settings::{account, optional, string},
    store::{self, Table},
    vendors, Payables, PayablesError, Result, MODULE, POST_PAYMENTS, VIEW,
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
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};

pub(crate) const PREPAYMENT_SOURCE: &str = "finance/payables/prepayment";

#[derive(Clone, Debug)]
pub struct NewPrepayment {
    pub vendor_id: i64,
    pub payment_date: Date,
    pub amount: Money,
    pub currency_code: Option<String>,
    pub exchange_rate: Option<Decimal>,
    pub paid_from_account_id: i64,
    pub prepayment_account_id: Option<i64>,
    pub reference: Option<String>,
    pub description: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PrepaymentAllocationInput {
    pub document_id: i64,
    pub amount: Money,
}

#[derive(Clone, Debug)]
pub struct NewPrepaymentAllocation {
    pub allocation_date: Date,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub allocations: Vec<PrepaymentAllocationInput>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepaymentReversal {
    pub reversal_date: String,
    pub reason: String,
    pub entry_id: i64,
    pub entry_number: i64,
    pub reversed_by_user_id: i64,
    pub reversed_by_impersonator_id: Option<i64>,
    pub reversed_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepaymentAllocationLine {
    pub line_number: i32,
    pub document_id: i64,
    pub currency_code: String,
    #[serde(serialize_with = "bilibi_finance_ledger::as_decimal_text")]
    pub advance_exchange_rate: Decimal,
    #[serde(serialize_with = "bilibi_finance_ledger::as_decimal_text")]
    pub bill_exchange_rate: Decimal,
    #[serde(deserialize_with = "read_money")]
    pub amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_advance_amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_settled_amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub realized_fx_gain_loss: Money,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepaymentAllocationReversal {
    pub reversal_date: String,
    pub reason: String,
    pub entry_id: i64,
    pub entry_number: i64,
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
    pub book_currency_code: String,
    #[serde(deserialize_with = "read_money")]
    pub amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_advance_amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_settled_amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub realized_fx_gain_loss: Money,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub entry_id: i64,
    pub entry_number: i64,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    pub recorded_at: String,
    pub lines: Vec<PrepaymentAllocationLine>,
    pub reversal: Option<PrepaymentAllocationReversal>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prepayment {
    pub id: i64,
    pub vendor_id: i64,
    pub party_key: String,
    pub party_code: String,
    pub party_name: String,
    pub prepayment_number: i64,
    pub prepayment_reference: String,
    pub payment_date: String,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub book_currency_code: String,
    #[serde(serialize_with = "bilibi_finance_ledger::as_decimal_text")]
    pub exchange_rate: Decimal,
    #[serde(deserialize_with = "read_money")]
    pub amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub remaining_amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_remaining_amount: Money,
    pub status: String,
    pub paid_from_account_id: i64,
    pub prepayment_account_id: i64,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub entry_id: i64,
    pub entry_number: i64,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    pub recorded_at: String,
    pub reversal: Option<PrepaymentReversal>,
    pub allocations: Vec<PrepaymentAllocation>,
}

#[derive(Clone, Debug, Default)]
pub struct PrepaymentQuery {
    pub list: ListRequest,
    pub vendor_id: Option<i64>,
    pub currency_code: Option<String>,
    pub status: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPrepaymentPartySummary {
    pub vendor_id: i64,
    pub party_code: String,
    pub party_name: String,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub open_count: i64,
    #[serde(deserialize_with = "read_money")]
    pub original_amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub remaining_amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_remaining_amount: Money,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPrepaymentSummary {
    pub company_id: i64,
    pub as_of: Option<String>,
    pub book_currency_code: String,
    pub book_minor_units: i16,
    #[serde(deserialize_with = "read_money")]
    pub total_functional_remaining: Money,
    pub parties: Vec<OpenPrepaymentPartySummary>,
}

fn read_money<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Money, D::Error> {
    let val = Value::deserialize(d)?;
    let text = match &val {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return Err(serde::de::Error::custom("expected decimal")),
    };
    Money::parse(text.trim(), MinorUnits::new(4).expect("storage scale"))
        .map_err(serde::de::Error::custom)
}

fn normalize_decimal_json(value: &mut Value) {
    match value {
        Value::Array(items) => {
            for item in items {
                normalize_decimal_json(item);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if matches!(
                    k.as_str(),
                    "exchange_rate"
                        | "advance_exchange_rate"
                        | "bill_exchange_rate"
                        | "amount"
                        | "functional_amount"
                        | "remaining_amount"
                        | "functional_remaining_amount"
                        | "functional_advance_amount"
                        | "functional_settled_amount"
                        | "realized_fx_gain_loss"
                        | "original_amount"
                        | "total_functional_remaining"
                ) && v.is_number()
                {
                    *v = Value::String(v.to_string());
                } else {
                    normalize_decimal_json(v);
                }
            }
        }
        _ => (),
    }
}

pub(super) fn owner(kind: &str, id: i64) -> EntryOwner {
    EntryOwner {
        module: MODULE.into(),
        record: format!("{kind}:{id}"),
    }
}

pub(super) const ALLOCATION_READ: &str = "SELECT to_jsonb(a) || jsonb_build_object(
 'lines',COALESCE((SELECT jsonb_agg(to_jsonb(l) ORDER BY l.line_number) FROM finance_payables_prepayment_allocation_lines l WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.allocation_id=a.id),'[]'::jsonb),
 'reversal',(SELECT to_jsonb(r) FROM finance_payables_prepayment_allocation_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.allocation_id=a.id))
 FROM finance_payables_prepayment_allocations a WHERE a.tenant_id=$1 AND a.company_id=$2";

pub(super) const PREPAYMENT_READ: &str = "SELECT to_jsonb(p) || jsonb_build_object(
 'remaining_amount',finance_payables_prepayment_remaining(p.id),
 'functional_remaining_amount',finance_payables_prepayment_functional_remaining(p.id),
 'status',CASE
   WHEN EXISTS(SELECT 1 FROM finance_payables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id) THEN 'reversed'
   WHEN finance_payables_prepayment_remaining(p.id)=0 THEN 'allocated'
   WHEN finance_payables_prepayment_remaining(p.id)<p.amount THEN 'partially_allocated'
   ELSE 'open'
 END,
 'reversal',(SELECT to_jsonb(r) FROM finance_payables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id),
 'allocations',COALESCE((SELECT jsonb_agg(
   to_jsonb(a) || jsonb_build_object(
     'lines',COALESCE((SELECT jsonb_agg(to_jsonb(l) ORDER BY l.line_number) FROM finance_payables_prepayment_allocation_lines l WHERE l.tenant_id=$1 AND l.company_id=$2 AND l.allocation_id=a.id),'[]'::jsonb),
     'reversal',(SELECT to_jsonb(ar) FROM finance_payables_prepayment_allocation_reversals ar WHERE ar.tenant_id=$1 AND ar.company_id=$2 AND ar.allocation_id=a.id)
   ) ORDER BY a.allocation_number
 ) FROM finance_payables_prepayment_allocations a WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.prepayment_id=p.id),'[]'::jsonb))
 FROM finance_payables_prepayments p WHERE p.tenant_id=$1 AND p.company_id=$2";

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
    pub reversal_date: Date,
    pub reason: String,
    pub owner: EntryOwner,
    pub reversal: Reversal,
}

pub(super) async fn read_prepayment(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<Prepayment> {
    let row = c
        .query_opt(
            &format!("{PREPAYMENT_READ} AND p.id=$3"),
            &[&tenant, &company, &id],
        )
        .await?
        .ok_or(PayablesError::PrepaymentNotFound)?;
    let mut val: Value = row.get(0);
    normalize_decimal_json(&mut val);
    serde_json::from_value(val).map_err(|_| Error::Internal.into())
}

pub(super) async fn read_allocation(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<PrepaymentAllocation> {
    let row = c
        .query_opt(
            &format!("{ALLOCATION_READ} AND a.id=$3"),
            &[&tenant, &company, &id],
        )
        .await?
        .ok_or(PayablesError::PrepaymentAllocationNotFound)?;
    let mut val: Value = row.get(0);
    normalize_decimal_json(&mut val);
    serde_json::from_value(val).map_err(|_| Error::Internal.into())
}

pub(super) async fn lowest_prepayment(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    prepayment_id: i64,
    since: Date,
) -> Result<Money> {
    let row = c
        .query_opt(
            "SELECT min(finance_payables_prepayment_residual($1,$2,$3,balance_day,9223372036854775807)) \
             FROM ( \
               SELECT $4::text::date AS balance_day \
               UNION SELECT allocation_date FROM finance_payables_prepayment_allocations \
                 WHERE tenant_id=$1 AND company_id=$2 AND prepayment_id=$3 AND allocation_date>$4::text::date \
               UNION SELECT r.reversal_date FROM finance_payables_prepayment_allocation_reversals r \
                 JOIN finance_payables_prepayment_allocations a ON a.id=r.allocation_id \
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

impl Payables {
    /// Record an ordinary supplier prepayment advance, debiting the supplier
    /// advance asset account and crediting the paid-from bank/cash account.
    pub async fn record_prepayment(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        input: &NewPrepayment,
    ) -> Result<Prepayment> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.record_prepayment",
            )
            .await?;
        let result = self
            .record_prepayment_on(&mut tx, s, company, input)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(super) async fn prepare_prepayment(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &NewPrepayment,
    ) -> Result<PreparedPrepayment> {
        let tenant = s.tenant();
        let book = self.ledger.get_book_on(c, s, company).await?;
        let accounts = self.ledger.list_accounts_on(c, s, company).await?;
        let settings = store::settings(c, tenant, company).await?.map(|(_, st)| st);
        let vendor = self.vendor_read_on(c, s, company, input.vendor_id).await?;
        if !vendor.active {
            return Err(invalid(
                "vendor_id",
                "This supplier is inactive, so an advance cannot be recorded for it",
            ));
        }
        if !vendor.party.active() {
            let what = if vendor.party.kind == "person" {
                "person"
            } else {
                "company"
            };
            return Err(invalid(
                "vendor_id",
                format!(
                    "This {what} is {}, so an advance cannot be recorded for it",
                    vendor.party.status
                ),
            ));
        }

        account(
            &accounts,
            input.paid_from_account_id,
            "paid_from_account_id",
            &[AccountType::Asset, AccountType::Liability],
        )?;
        let prep_account_id = input
            .prepayment_account_id
            .or_else(|| settings.as_ref().and_then(|st| st.supplier_advance_account_id))
            .ok_or_else(|| {
                invalid(
                    "prepayment_account_id",
                    "configure a supplier advance account in Payables settings or choose an asset account",
                )
            })?;
        account(
            &accounts,
            prep_account_id,
            "prepayment_account_id",
            &[AccountType::Asset],
        )?;
        if input.paid_from_account_id == prep_account_id {
            return Err(invalid(
                "prepayment_account_id",
                "must differ from the paid-from account",
            ));
        }
        if settings
            .as_ref()
            .is_some_and(|st| st.payable_account_id == input.paid_from_account_id)
        {
            return Err(invalid(
                "paid_from_account_id",
                "cannot be the payables control account",
            ));
        }

        let spec = currency::resolve_currency_on(
            c,
            s,
            &book,
            input.currency_code.as_deref(),
            "currency_code",
        )
        .await?;
        let amount = Money::new(input.amount.amount(), spec.minor_units)
            .map_err(|e| invalid("amount", e.to_string()))?;
        if !amount.is_positive() {
            return Err(invalid("amount", "must be greater than 0"));
        }
        let exchange_rate = currency::resolve_exchange_rate_on(
            &self.ledger,
            c,
            s,
            company,
            &book,
            &spec.code,
            input.exchange_rate,
            input.payment_date,
        )
        .await?;
        let functional_amount = if spec.is_foreign {
            let converted = currency::convert_to_functional(
                amount.amount(),
                exchange_rate,
                book.minor_units,
                "amount",
            )?;
            if !converted.is_positive() {
                return Err(invalid(
                    "amount",
                    "converts to zero in the book currency at this exchange rate",
                ));
            }
            converted
        } else {
            amount
        };

        let reference = optional(&input.reference, "reference", 100)?;
        let description = optional(&input.description, "description", 500)?;
        let number: i64 = c
            .query_opt(
                "SELECT COALESCE(max(prepayment_number),0)+1 FROM finance_payables_prepayments WHERE tenant_id=$1 AND company_id=$2",
                &[&tenant, &company],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        let prepayment_reference = format!("ADV-{number:04}");
        let lines = if spec.is_foreign {
            vec![
                NewLine::foreign_debit(
                    prep_account_id,
                    &spec.code,
                    exchange_rate,
                    amount.amount(),
                    functional_amount,
                ),
                NewLine::foreign_credit(
                    input.paid_from_account_id,
                    &spec.code,
                    exchange_rate,
                    amount.amount(),
                    functional_amount,
                ),
            ]
        } else {
            vec![
                NewLine::debit(prep_account_id, amount),
                NewLine::credit(input.paid_from_account_id, amount),
            ]
        };
        let entry = NewEntry {
            entry_date: input.payment_date,
            description: format!(
                "Supplier advance {prepayment_reference} · {}",
                vendor.party.name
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
        let party_key = vendors::key(vendor.id);
        let after = json!({
            "tenant_id": tenant,
            "company_id": company,
            "vendor_id": vendor.id,
            "party_key": party_key,
            "party_code": vendor.code,
            "party_name": vendor.party.name,
            "prepayment_number": number,
            "prepayment_reference": prepayment_reference,
            "payment_date": input.payment_date.to_string(),
            "currency_code": spec.code,
            "currency_minor_units": i16::from(spec.minor_units.get()),
            "book_currency_code": book.currency_code,
            "exchange_rate": exchange_rate.normalize().to_string(),
            "amount": amount,
            "functional_amount": functional_amount,
            "paid_from_account_id": input.paid_from_account_id,
            "prepayment_account_id": prep_account_id,
            "reference": reference,
            "description": description,
            "recorded_by_user_id": s.user(),
            "recorded_by_impersonator_id": s.impersonator().map(|p| p.user()),
        });
        let paid_from_acct = accounts
            .iter()
            .find(|a| a.id == input.paid_from_account_id)
            .cloned();
        let adv_acct = accounts.iter().find(|a| a.id == prep_account_id).cloned();
        Ok(PreparedPrepayment {
            after,
            entry,
            options,
            currency_code: spec.code,
            book_currency_code: book.currency_code.clone(),
            facts: json!({
                "book": book,
                "vendor": vendor,
                "paid_from_account": paid_from_acct,
                "prepayment_account": adv_acct,
                "owner": {"module": MODULE, "record": "prepayment:<allocated at commit>"},
            }),
        })
    }

    pub(super) async fn record_prepayment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &NewPrepayment,
    ) -> Result<Prepayment> {
        join(tx, s, company, POST_PAYMENTS).await?;
        let PreparedPrepayment {
            after: mut data,
            entry,
            mut options,
            currency_code,
            book_currency_code,
            ..
        } = self.prepare_prepayment(tx.sql(), s, company, input).await?;
        currency::mark_used_on(
            &self.ledger,
            tx,
            s,
            &book_currency_code,
            &currency_code,
            "currency_code",
        )
        .await?;
        let tenant = s.tenant();
        let id: i64 = tx
            .sql()
            .query_one(
                "SELECT nextval(pg_get_serial_sequence('finance_payables_prepayments','id'))",
                &[],
            )
            .await?
            .get(0);
        options.owner = Some(owner("prepayment", id));
        let posted = self
            .ledger
            .post_entry_in(tx, s, company, &entry, &options)
            .await?;
        data["id"] = json!(id);
        data["entry_id"] = json!(posted.id);
        data["entry_number"] = json!(posted.entry_number);
        tx.mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        "INSERT INTO finance_payables_prepayments \
                         SELECT (jsonb_populate_record(NULL::finance_payables_prepayments, \
                                 $1::jsonb || jsonb_build_object('recorded_at', timezone('UTC', clock_timestamp())))).* \
                         RETURNING to_jsonb(finance_payables_prepayments)",
                        &[&data],
                    )
                    .await?;
                let new: Value = row.get(0);
                let change = bilibi_database::Change {
                    kind: Table::Prepayments.kind().into(),
                    id,
                    old: Value::Null,
                    new,
                };
                Ok(((), vec![change]))
            })
        })
        .await?;
        read_prepayment(tx.sql(), tenant, company, id).await
    }

    /// Reverse an unallocated supplier prepayment advance.
    pub async fn reverse_prepayment(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        id: i64,
        reversal_date: Date,
        reason: &str,
    ) -> Result<Prepayment> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.reverse_prepayment",
            )
            .await?;
        let result = self
            .reverse_prepayment_on(&mut tx, s, company, id, reversal_date, reason)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(super) async fn prepare_prepayment_reversal(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        id: i64,
        reversal_date: Date,
        reason: &str,
    ) -> Result<PreparedPrepaymentReversal> {
        let prepayment = read_prepayment(c, s.tenant(), company, id).await?;
        if prepayment.reversal.is_some() {
            return Err(PayablesError::AlreadyReversed);
        }
        if prepayment.allocations.iter().any(|a| a.reversal.is_none()) {
            return Err(invalid(
                "prepayment_id",
                "has active allocations; reverse all allocations before reversing this advance",
            ));
        }
        let reason = string(reason, "reason", 500, true)?.ok_or(PayablesError::InvalidOption)?;
        let date_str = reversal_date.to_string();
        if date_str < prepayment.payment_date {
            return Err(invalid(
                "reversal_date",
                "cannot be before the advance payment date",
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
            entry_date: reversal_date,
            description: format!(
                "Reversal of supplier advance {}",
                prepayment.prepayment_reference
            ),
            reference: None,
        };
        Ok(PreparedPrepaymentReversal {
            before: prepayment,
            reversal_date,
            reason,
            owner: owner("prepayment", id),
            reversal,
        })
    }

    pub(super) async fn reverse_prepayment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        id: i64,
        reversal_date: Date,
        reason: &str,
    ) -> Result<Prepayment> {
        join(tx, s, company, POST_PAYMENTS).await?;
        let PreparedPrepaymentReversal {
            before: prepayment,
            reversal_date,
            reason,
            owner,
            reversal,
        } = self
            .prepare_prepayment_reversal(tx.sql(), s, company, id, reversal_date, reason)
            .await?;
        let tenant = s.tenant();
        let entry = self
            .ledger
            .reverse_owned_entry(tx, s, company, prepayment.entry_id, &owner, &reversal)
            .await?;
        let data = json!({
            "tenant_id": tenant,
            "company_id": company,
            "prepayment_id": id,
            "reversal_date": reversal_date.to_string(),
            "reason": reason,
            "entry_id": entry.id,
            "entry_number": entry.entry_number,
            "reversed_by_user_id": s.user(),
            "reversed_by_impersonator_id": s.impersonator().map(|p| p.user()),
        });
        tx.mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        "INSERT INTO finance_payables_prepayment_reversals \
                         SELECT (jsonb_populate_record(NULL::finance_payables_prepayment_reversals, \
                                 $1::jsonb || jsonb_build_object('id', nextval(pg_get_serial_sequence('finance_payables_prepayment_reversals','id')), 'reversed_at', timezone('UTC', clock_timestamp())))).* \
                         RETURNING to_jsonb(finance_payables_prepayment_reversals)",
                        &[&data],
                    )
                    .await?;
                let new: Value = row.get(0);
                let rev_id = new["id"].as_i64().ok_or(Error::Invalid)?;
                let change = bilibi_database::Change {
                    kind: Table::PrepaymentReversals.kind().into(),
                    id: rev_id,
                    old: Value::Null,
                    new,
                };
                Ok(((), vec![change]))
            })
        })
        .await?;
        read_prepayment(tx.sql(), tenant, company, id).await
    }

    pub async fn get_prepayment(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Prepayment> {
        let c = db.get().await.map_err(Error::from)?;
        authorize(&**c, s, company, VIEW).await?;
        read_prepayment(&**c, s.tenant(), company, id).await
    }

    /// One page of supplier advances, searched by number, reference,
    /// description, currency or supplier, newest first unless asked otherwise.
    pub async fn page_prepayments(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        q: &PrepaymentQuery,
    ) -> Result<ListPage<Prepayment>> {
        let c = db.get().await.map_err(Error::from)?;
        self.page_prepayments_on(&**c, s, company, q).await
    }

    pub(crate) async fn page_prepayments_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        q: &PrepaymentQuery,
    ) -> Result<ListPage<Prepayment>> {
        crate::agent_operations::authorize_on(c, s, company, VIEW).await?;
        let order = q.list.order_by(
            &[
                ("number", "p.prepayment_number"),
                ("payment_date", "p.payment_date"),
                ("amount", "p.functional_amount"),
            ],
            "p.id",
        );
        let (true, Some(order)) = (q.list.valid(), order) else {
            return Err(PayablesError::InvalidOption);
        };
        if q.vendor_id.is_some_and(|id| id <= 0) {
            return Err(PayablesError::InvalidOption);
        }
        let currency = q
            .currency_code
            .as_deref()
            .map(|x| x.trim().to_ascii_uppercase())
            .filter(|x| !x.is_empty());
        if let Some(status) = q.status.as_deref() {
            if !matches!(
                status,
                "open" | "partially_allocated" | "allocated" | "reversed" | "unallocated"
            ) {
                return Err(PayablesError::InvalidOption);
            }
        }
        let status_filter = match q.status.as_deref() {
            Some("open") => " AND NOT EXISTS(SELECT 1 FROM finance_payables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id) AND finance_payables_prepayment_remaining(p.id)=p.amount",
            Some("partially_allocated") => " AND NOT EXISTS(SELECT 1 FROM finance_payables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id) AND finance_payables_prepayment_remaining(p.id)>0 AND finance_payables_prepayment_remaining(p.id)<p.amount",
            Some("unallocated") => " AND NOT EXISTS(SELECT 1 FROM finance_payables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id) AND finance_payables_prepayment_remaining(p.id)>0",
            Some("allocated") => " AND NOT EXISTS(SELECT 1 FROM finance_payables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id) AND finance_payables_prepayment_remaining(p.id)=0",
            Some("reversed") => " AND EXISTS(SELECT 1 FROM finance_payables_prepayment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.prepayment_id=p.id)",
            _ => "",
        };
        let tenant = s.tenant();
        let search = q.list.search.as_str();
        let filter = format!(
            " FROM finance_payables_prepayments p WHERE p.tenant_id=$1 AND p.company_id=$2 \
             AND ($3::bigint IS NULL OR p.vendor_id=$3) AND ($4::text IS NULL OR p.currency_code=$4) \
             AND ($5='' OR strpos(lower(p.party_name),lower($5))>0 OR strpos(lower(p.party_code),lower($5))>0 \
                  OR strpos(lower(p.prepayment_reference),lower($5))>0 OR strpos(lower(p.currency_code),lower($5))>0 \
                  OR strpos('#'||p.prepayment_number,lower($5))>0 OR strpos(lower(COALESCE(p.reference,'')),lower($5))>0 \
                  OR strpos(lower(COALESCE(p.description,'')),lower($5))>0){status_filter}"
        );
        let total: i64 = c
            .query_opt(
                &format!("SELECT count(*){filter}"),
                &[&tenant, &company, &q.vendor_id, &currency, &search],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        let (page, offset) = q.list.window(total);
        // Pick the page's keys first, then read only those advances in full.
        let ids: Vec<i64> = c
            .query(
                &format!("SELECT p.id{filter} ORDER BY {order} LIMIT $6 OFFSET $7"),
                &[
                    &tenant,
                    &company,
                    &q.vendor_id,
                    &currency,
                    &search,
                    &q.list.page_size,
                    &offset,
                ],
            )
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect();
        let rows = c
            .query(
                &format!("{PREPAYMENT_READ} AND p.id=ANY($3) ORDER BY {order}"),
                &[&tenant, &company, &ids],
            )
            .await?;
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let mut val: Value = row.get(0);
            normalize_decimal_json(&mut val);
            records.push(serde_json::from_value(val).map_err(|_| Error::Internal)?);
        }
        Ok(ListPage {
            records,
            total,
            page,
            page_size: q.list.page_size,
        })
    }

    /// Open (unallocated) supplier advances grouped by supplier and currency.
    pub async fn open_prepayment_summary(
        &self,
        db: &Db,
        s: &Scope,
        company: i64,
        vendor_id: Option<i64>,
        currency_code: Option<&str>,
        as_of: Option<Date>,
    ) -> Result<OpenPrepaymentSummary> {
        let c = db.get().await.map_err(Error::from)?;
        self.open_prepayment_summary_on(&**c, s, company, vendor_id, currency_code, as_of)
            .await
    }

    pub(crate) async fn open_prepayment_summary_on(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        vendor_id: Option<i64>,
        currency_code: Option<&str>,
        as_of: Option<Date>,
    ) -> Result<OpenPrepaymentSummary> {
        crate::agent_operations::authorize_on(c, s, company, VIEW).await?;
        if vendor_id.is_some_and(|id| id <= 0) {
            return Err(PayablesError::InvalidOption);
        }
        let currency = currency_code
            .map(|x| x.trim().to_ascii_uppercase())
            .filter(|x| !x.is_empty());
        let book = self.ledger.get_book_on(c, s, company).await?;
        let day_text = as_of.map(|d| d.to_string());
        let rows = c
            .query(
                "WITH open_rows AS ( \
                   SELECT p.vendor_id, p.party_code, p.party_name, p.currency_code, p.currency_minor_units, p.amount, \
                     CASE WHEN $5::text IS NULL THEN finance_payables_prepayment_remaining(p.id) \
                          ELSE finance_payables_prepayment_residual($1,$2,p.id,$5::text::date,9223372036854775807) END AS rem, \
                     CASE WHEN $5::text IS NULL THEN finance_payables_prepayment_functional_remaining(p.id) \
                          ELSE finance_payables_prepayment_functional_residual($1,$2,p.id,$5::text::date,9223372036854775807) END AS func_rem \
                   FROM finance_payables_prepayments p \
                   WHERE p.tenant_id=$1 AND p.company_id=$2 \
                     AND ($3::bigint IS NULL OR p.vendor_id=$3) \
                     AND ($4::text IS NULL OR p.currency_code=$4) \
                     AND ($5::text IS NULL OR p.payment_date<=$5::text::date) \
                 ) \
                 SELECT vendor_id, max(party_code), max(party_name), currency_code, max(currency_minor_units)::smallint, \
                        count(*)::bigint, sum(amount), sum(rem), sum(func_rem) \
                 FROM open_rows \
                 WHERE rem > 0 OR func_rem > 0 \
                 GROUP BY vendor_id, currency_code \
                 ORDER BY max(party_code), currency_code",
                &[&s.tenant(), &company, &vendor_id, &currency, &day_text],
            )
            .await?;

        let mut parties = Vec::with_capacity(rows.len());
        let mut total_func = Decimal::ZERO;
        for row in rows {
            let units_i16: i16 = row.get(4);
            let txn_units = MinorUnits::new(i64::from(units_i16)).ok_or(Error::Internal)?;
            let orig_dec: Decimal = row.get(6);
            let rem_dec: Decimal = row.get(7);
            let func_dec: Decimal = row.get(8);
            total_func += func_dec;
            parties.push(OpenPrepaymentPartySummary {
                vendor_id: row.get(0),
                party_code: row.get(1),
                party_name: row.get(2),
                currency_code: row.get(3),
                currency_minor_units: units_i16,
                open_count: row.get(5),
                original_amount: Money::new(orig_dec, txn_units).map_err(|_| Error::Internal)?,
                remaining_amount: Money::new(rem_dec, txn_units).map_err(|_| Error::Internal)?,
                functional_remaining_amount: Money::new(func_dec, book.minor_units)
                    .map_err(|_| Error::Internal)?,
            });
        }
        let total_functional_remaining =
            Money::new(total_func, book.minor_units).map_err(|_| Error::Internal)?;
        Ok(OpenPrepaymentSummary {
            company_id: company,
            as_of: day_text,
            book_currency_code: book.currency_code,
            book_minor_units: i16::from(book.minor_units.get()),
            total_functional_remaining,
            parties,
        })
    }
}
