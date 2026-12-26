//! Supplier advance allocation to posted bills, realized FX calculation,
//! and allocation reversal.
use super::{
    lowest_prepayment, owner, read_allocation, read_prepayment, NewPrepaymentAllocation,
    Prepayment, PrepaymentAllocation,
};
use crate::{
    balances, currency, invalid, join,
    settings::{account, optional, string},
    store::{self, Table},
    Payables, PayablesError, Result, MODULE, POST_PAYMENTS,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Db, Error, MutationTransaction};
use bilibi_finance_ledger::{
    Account, AccountType, EntryOwner, MinorUnits, Money, NewEntry, NewLine, PostOptions, Reversal,
};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) struct PreparedAllocation {
    pub after: Value,
    pub lines: Vec<Value>,
    pub entry: NewEntry,
    pub options: PostOptions,
    pub facts: Value,
}

pub(crate) struct PreparedAllocationReversal {
    pub before: PrepaymentAllocation,
    pub prepayment: Prepayment,
    pub reversal_date: Date,
    pub reason: String,
    pub owner: EntryOwner,
    pub reversal: Reversal,
}

struct DraftLine {
    line_number: i32,
    document_id: i64,
    control: i64,
    bill_rate: Decimal,
    amount: Money,
    func_advance: Money,
    func_settled: Money,
}

fn cleared_functional(
    alloc_txn: Money,
    rem_txn: Money,
    rem_func: Money,
    rate: Decimal,
    book_units: MinorUnits,
    field: &'static str,
) -> Result<Money> {
    if alloc_txn == rem_txn {
        if !rem_func.is_positive() {
            return Err(invalid(field, "exceeds remaining functional balance"));
        }
        return Ok(rem_func);
    }
    let converted = currency::convert_to_functional(alloc_txn.amount(), rate, book_units, field)?;
    if !converted.is_positive() {
        return Err(invalid(
            field,
            "converts to zero in the book currency at this exchange rate",
        ));
    }
    let step = Decimal::new(1, u32::from(book_units.get()));
    if converted.amount() >= rem_func.amount() {
        let clamped = rem_func.amount() - step;
        if clamped <= Decimal::ZERO {
            return Err(invalid(
                field,
                "remaining book-currency balance is too small for a partial allocation; allocate the full remaining balance",
            ));
        }
        return Money::new(clamped, book_units).map_err(|e| invalid(field, e.to_string()));
    }
    Ok(converted)
}

fn distribute_residual(
    current: &mut [Decimal],
    exact: &[Decimal],
    target: Decimal,
    book_units: MinorUnits,
    field: &'static str,
) -> Result<()> {
    if current.is_empty() {
        return Ok(());
    }
    let step = Decimal::new(1, u32::from(book_units.get()));
    let sum: Decimal = current.iter().copied().sum();
    let mut diff = target - sum;
    if diff.is_zero() {
        return Ok(());
    }
    if diff > Decimal::ZERO {
        let mut order: Vec<usize> = (0..current.len()).collect();
        order.sort_by(|&a, &b| {
            (exact[b] - current[b])
                .cmp(&(exact[a] - current[a]))
                .then_with(|| current[b].cmp(&current[a]))
                .then_with(|| a.cmp(&b))
        });
        let mut idx = 0;
        while diff > Decimal::ZERO {
            let pos = order[idx % order.len()];
            current[pos] += step;
            diff -= step;
            idx += 1;
        }
    } else {
        while diff < Decimal::ZERO {
            let best = (0..current.len())
                .filter(|&i| current[i] - step >= step)
                .max_by(|&a, &b| {
                    (current[a] - exact[a])
                        .cmp(&(current[b] - exact[b]))
                        .then_with(|| current[a].cmp(&current[b]))
                        .then_with(|| a.cmp(&b))
                })
                .ok_or_else(|| {
                    invalid(
                        field,
                        "converts an allocation's advance amount to zero in the book currency",
                    )
                })?;
            current[best] -= step;
            diff += step;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn foreign_control_lines(
    account_id: i64,
    is_credit: bool,
    currency_code: &str,
    book_currency: &str,
    rate: Decimal,
    txn_amount: Money,
    cleared_func: Money,
    book_units: MinorUnits,
) -> Result<Vec<NewLine>> {
    if currency_code == book_currency {
        return Ok(vec![if is_credit {
            NewLine::credit(account_id, cleared_func)
        } else {
            NewLine::debit(account_id, cleared_func)
        }]);
    }
    let converted =
        currency::convert_to_functional(txn_amount.amount(), rate, book_units, "amount")?;
    let mut lines = Vec::new();
    if converted.is_positive() {
        lines.push(if is_credit {
            NewLine::foreign_credit(
                account_id,
                currency_code,
                rate,
                txn_amount.amount(),
                converted,
            )
        } else {
            NewLine::foreign_debit(
                account_id,
                currency_code,
                rate,
                txn_amount.amount(),
                converted,
            )
        });
    }
    let diff = cleared_func.amount() - converted.amount();
    if diff > Decimal::ZERO {
        let adj = Money::new(diff, book_units).map_err(|_| Error::Internal)?;
        let line = if is_credit {
            NewLine::credit(account_id, adj)
        } else {
            NewLine::debit(account_id, adj)
        };
        lines.push(line.described("Currency conversion rounding"));
    } else if diff < Decimal::ZERO {
        let adj = Money::new(-diff, book_units).map_err(|_| Error::Internal)?;
        let line = if is_credit {
            NewLine::debit(account_id, adj)
        } else {
            NewLine::credit(account_id, adj)
        };
        lines.push(line.described("Currency conversion rounding"));
    }
    Ok(lines)
}

fn check_historical_account(
    accounts: &[Account],
    id: i64,
    field: &'static str,
    kind: AccountType,
) -> Result<()> {
    let a = accounts
        .iter()
        .find(|a| a.id == id)
        .ok_or_else(|| invalid(field, "is not an account of this company"))?;
    if a.is_group {
        return Err(invalid(
            field,
            "is an account group; choose an account under it",
        ));
    }
    if a.account_type != kind {
        return Err(invalid(
            field,
            format!("must be an account of type {}", kind.as_str()),
        ));
    }
    Ok(())
}

impl Payables {
    /// Allocate part or all of an open supplier advance to one or more posted
    /// bills of the same supplier and currency.
    pub async fn allocate_prepayment(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        prepayment_id: i64,
        input: &NewPrepaymentAllocation,
    ) -> Result<(PrepaymentAllocation, Prepayment)> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.allocate_prepayment",
            )
            .await?;
        let result = self
            .allocate_prepayment_on(&mut tx, s, company, prepayment_id, input)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(super) async fn prepare_prepayment_allocation(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        prepayment_id: i64,
        input: &NewPrepaymentAllocation,
    ) -> Result<PreparedAllocation> {
        let tenant = s.tenant();
        let book = self.ledger.get_book_on(c, s, company).await?;
        let accounts = self.ledger.list_accounts_on(c, s, company).await?;
        let settings = store::settings(c, tenant, company).await?.map(|(_, st)| st);
        let prepayment = read_prepayment(c, tenant, company, prepayment_id).await?;
        if prepayment.reversal.is_some() {
            return Err(invalid(
                "prepayment_id",
                "is reversed and cannot be allocated",
            ));
        }
        let date_str = input.allocation_date.to_string();
        if date_str < prepayment.payment_date {
            return Err(invalid(
                "allocation_date",
                "cannot be before the advance payment date",
            ));
        }
        if input.allocations.is_empty() {
            return Err(invalid("allocations", "needs at least one bill"));
        }
        if input.allocations.len() > 500 {
            return Err(invalid("allocations", "should have at most 500 item(s)"));
        }
        let reference = optional(&input.reference, "reference", 100)?;
        let description = optional(&input.description, "description", 500)?;

        let txn_units =
            MinorUnits::new(i64::from(prepayment.currency_minor_units)).ok_or(Error::Internal)?;
        let is_foreign = prepayment.currency_code != book.currency_code;
        let adv_rate = prepayment.exchange_rate;

        check_historical_account(
            &accounts,
            prepayment.prepayment_account_id,
            "prepayment_id",
            AccountType::Asset,
        )?;

        let mut seen = BTreeSet::new();
        let mut drafted: Vec<DraftLine> = Vec::with_capacity(input.allocations.len());
        let mut bills = Vec::with_capacity(input.allocations.len());
        let mut total_txn = Money::ZERO;

        for (i, a) in input.allocations.iter().enumerate() {
            let checked = async {
                if !seen.insert(a.document_id) {
                    return Err(invalid("document_id", "is allocated twice"));
                }
                let b = store::document(c, tenant, company, a.document_id)
                    .await?
                    .ok_or_else(|| invalid("document_id", "is not a document of this company"))?;
                if b.document_type != "bill" || b.status != "posted" {
                    return Err(invalid("document_id", "is not a posted bill"));
                }
                crate::orders::check_settlement_supplier(c, tenant, company, b.id, "document_id")
                    .await?;
                if b.party.key != prepayment.party_key {
                    return Err(invalid(
                        "document_id",
                        "belongs to another supplier; allocate to bills of the same supplier",
                    ));
                }
                if b.currency_code != prepayment.currency_code {
                    return Err(invalid(
                        "document_id",
                        format!(
                            "bill currency ({}) does not match the advance currency ({})",
                            b.currency_code, prepayment.currency_code
                        ),
                    ));
                }
                crate::opening::settlement_date(
                    c,
                    tenant,
                    company,
                    b.id,
                    input.allocation_date,
                    "document_id",
                )
                .await?;
                if b.document_date > input.allocation_date {
                    return Err(invalid("document_id", "is dated after the allocation"));
                }
                let amount = Money::new(a.amount.amount(), txn_units)
                    .map_err(|e| invalid("amount", e.to_string()))?;
                if !amount.is_positive() {
                    return Err(invalid("amount", "must be greater than 0"));
                }
                if amount
                    > balances::lowest(c, tenant, company, b.id, input.allocation_date).await?
                {
                    return Err(invalid("amount", "exceeds what is owed on the bill"));
                }
                let control = b.payable_account_id.ok_or(PayablesError::NotPostedBill)?;
                check_historical_account(
                    &accounts,
                    control,
                    "document_id",
                    AccountType::Liability,
                )?;
                let (txn_rem, func_rem) = store::outstanding_both(c, tenant, company, b.id).await?;
                let func_settled = if is_foreign {
                    cleared_functional(
                        amount,
                        txn_rem,
                        func_rem,
                        b.exchange_rate,
                        book.minor_units,
                        "amount",
                    )?
                } else {
                    amount
                };
                let func_advance = if is_foreign {
                    let conv = currency::convert_to_functional(
                        amount.amount(),
                        adv_rate,
                        book.minor_units,
                        "amount",
                    )?;
                    if !conv.is_positive() {
                        return Err(invalid(
                            "amount",
                            "converts to zero in the book currency at the advance's exchange rate",
                        ));
                    }
                    conv
                } else {
                    amount
                };
                Ok((
                    DraftLine {
                        line_number: (i + 1) as i32,
                        document_id: b.id,
                        control,
                        bill_rate: b.exchange_rate,
                        amount,
                        func_advance,
                        func_settled,
                    },
                    b,
                ))
            }
            .await
            .map_err(|e| match e {
                PayablesError::Invalid(mut es) => {
                    for err in &mut es {
                        err.line = Some(i + 1);
                    }
                    PayablesError::Invalid(es)
                }
                other => other,
            })?;
            total_txn = total_txn + checked.0.amount;
            drafted.push(checked.0);
            bills.push(checked.1);
        }

        let adv_available =
            lowest_prepayment(c, tenant, company, prepayment_id, input.allocation_date).await?;
        if total_txn > adv_available {
            return Err(invalid(
                "allocations",
                "exceed the advance's remaining unallocated balance",
            ));
        }

        let total_func_advance = if is_foreign {
            cleared_functional(
                total_txn,
                prepayment.remaining_amount,
                prepayment.functional_remaining_amount,
                adv_rate,
                book.minor_units,
                "allocations",
            )?
        } else {
            total_txn
        };

        if is_foreign {
            let mut adv_vals: Vec<Decimal> =
                drafted.iter().map(|d| d.func_advance.amount()).collect();
            let adv_exact: Vec<Decimal> = drafted
                .iter()
                .map(|d| {
                    d.amount
                        .amount()
                        .checked_mul(adv_rate)
                        .ok_or_else(|| invalid("allocations", "converted amount overflows"))
                })
                .collect::<Result<Vec<_>>>()?;
            distribute_residual(
                &mut adv_vals,
                &adv_exact,
                total_func_advance.amount(),
                book.minor_units,
                "allocations",
            )?;
            for (d, val) in drafted.iter_mut().zip(adv_vals) {
                d.func_advance = Money::new(val, book.minor_units)
                    .map_err(|e| invalid("allocations", e.to_string()))?;
            }
        }

        let mut lines_json = Vec::with_capacity(drafted.len());
        let mut total_func_settled = Money::ZERO;
        let mut net_fx = Decimal::ZERO;
        let mut gross_fx_gain = Decimal::ZERO;
        let mut gross_fx_loss = Decimal::ZERO;
        let mut control_groups: BTreeMap<(i64, Decimal), (Money, Money)> = BTreeMap::new();
        let mut settlement_accounts = BTreeSet::new();
        settlement_accounts.insert(prepayment.prepayment_account_id);

        for d in drafted {
            // Payables FX sign: positive when AP control relieved > advance carrying value.
            let fx_diff = d.func_settled.amount() - d.func_advance.amount();
            let fx_money = Money::new(fx_diff, book.minor_units).map_err(|_| Error::Internal)?;
            if fx_diff > Decimal::ZERO {
                gross_fx_gain += fx_diff;
            } else if fx_diff < Decimal::ZERO {
                gross_fx_loss += -fx_diff;
            }
            net_fx += fx_diff;
            total_func_settled = total_func_settled + d.func_settled;
            settlement_accounts.insert(d.control);
            let slot = control_groups
                .entry((d.control, d.bill_rate))
                .or_insert((Money::ZERO, Money::ZERO));
            slot.0 = slot.0 + d.amount;
            slot.1 = slot.1 + d.func_settled;
            lines_json.push(json!({
                "tenant_id": tenant,
                "company_id": company,
                "line_number": d.line_number,
                "document_id": d.document_id,
                "currency_code": prepayment.currency_code,
                "advance_exchange_rate": adv_rate.normalize().to_string(),
                "bill_exchange_rate": d.bill_rate.normalize().to_string(),
                "amount": d.amount,
                "functional_advance_amount": d.func_advance,
                "functional_settled_amount": d.func_settled,
                "realized_fx_gain_loss": fx_money,
            }));
        }

        let mut fx_accounts: Vec<Account> = Vec::new();
        let gain_acct_id = if gross_fx_gain > Decimal::ZERO {
            let id = settings
                .as_ref()
                .and_then(|st| st.realized_fx_gain_account_id)
                .ok_or_else(|| {
                    invalid(
                        "realized_fx_gain_account_id",
                        "Set the realized FX gain account in Payables settings before allocating foreign-currency advances with a gain.",
                    )
                })?;
            account(
                &accounts,
                id,
                "realized_fx_gain_account_id",
                &[AccountType::Income, AccountType::Expense],
            )?;
            if let Some(a) = accounts.iter().find(|a| a.id == id) {
                fx_accounts.push(a.clone());
            }
            Some(id)
        } else {
            None
        };
        let loss_acct_id = if gross_fx_loss > Decimal::ZERO {
            let id = settings
                .as_ref()
                .and_then(|st| st.realized_fx_loss_account_id)
                .ok_or_else(|| {
                    invalid(
                        "realized_fx_loss_account_id",
                        "Set the realized FX loss account in Payables settings before allocating foreign-currency advances with a loss.",
                    )
                })?;
            account(
                &accounts,
                id,
                "realized_fx_loss_account_id",
                &[AccountType::Income, AccountType::Expense],
            )?;
            if !fx_accounts.iter().any(|a| a.id == id) {
                if let Some(a) = accounts.iter().find(|a| a.id == id) {
                    fx_accounts.push(a.clone());
                }
            }
            Some(id)
        } else {
            None
        };

        let mut entry_lines = Vec::new();
        for ((control, bill_rate), (settled_txn, settled_func)) in control_groups {
            entry_lines.extend(foreign_control_lines(
                control,
                false,
                &prepayment.currency_code,
                &book.currency_code,
                bill_rate,
                settled_txn,
                settled_func,
                book.minor_units,
            )?);
        }
        if let Some(loss_id) = loss_acct_id {
            let loss_money =
                Money::new(gross_fx_loss, book.minor_units).map_err(|_| Error::Internal)?;
            entry_lines.push(
                NewLine::debit(loss_id, loss_money).described("Realized foreign exchange loss"),
            );
        }
        entry_lines.extend(foreign_control_lines(
            prepayment.prepayment_account_id,
            true,
            &prepayment.currency_code,
            &book.currency_code,
            adv_rate,
            total_txn,
            total_func_advance,
            book.minor_units,
        )?);
        if let Some(gain_id) = gain_acct_id {
            let gain_money =
                Money::new(gross_fx_gain, book.minor_units).map_err(|_| Error::Internal)?;
            entry_lines.push(
                NewLine::credit(gain_id, gain_money).described("Realized foreign exchange gain"),
            );
        }

        let allocation_number: i64 = c
            .query_opt(
                "SELECT COALESCE(max(allocation_number),0)+1 FROM finance_payables_prepayment_allocations WHERE tenant_id=$1 AND company_id=$2",
                &[&tenant, &company],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        let entry = NewEntry {
            entry_date: input.allocation_date,
            description: format!(
                "Allocate supplier advance {} (#{allocation_number})",
                prepayment.prepayment_reference
            ),
            reference: reference
                .clone()
                .or_else(|| Some(prepayment.prepayment_reference.clone())),
            lines: entry_lines,
        };
        let options = PostOptions {
            owner: None,
            settlement_account_ids: settlement_accounts.into_iter().collect(),
            allow_withdrawn_currencies: true,
        };
        let net_fx_money = Money::new(net_fx, book.minor_units).map_err(|_| Error::Internal)?;
        let after = json!({
            "tenant_id": tenant,
            "company_id": company,
            "prepayment_id": prepayment_id,
            "allocation_number": allocation_number,
            "allocation_date": date_str,
            "currency_code": prepayment.currency_code,
            "currency_minor_units": prepayment.currency_minor_units,
            "book_currency_code": book.currency_code,
            "amount": total_txn,
            "functional_advance_amount": total_func_advance,
            "functional_settled_amount": total_func_settled,
            "realized_fx_gain_loss": net_fx_money,
            "reference": reference,
            "description": description,
            "recorded_by_user_id": s.user(),
            "recorded_by_impersonator_id": s.impersonator().map(|p| p.user()),
        });
        Ok(PreparedAllocation {
            after,
            lines: lines_json,
            entry,
            options,
            facts: json!({
                "book": book,
                "prepayment": prepayment,
                "bills": bills,
                "fx_accounts": fx_accounts,
                "owner": {"module": MODULE, "record": "prepayment_allocation:<allocated at commit>"},
            }),
        })
    }

    pub(super) async fn allocate_prepayment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        prepayment_id: i64,
        input: &NewPrepaymentAllocation,
    ) -> Result<(PrepaymentAllocation, Prepayment)> {
        join(tx, s, company, POST_PAYMENTS).await?;
        let PreparedAllocation {
            after: mut data,
            lines,
            entry,
            mut options,
            ..
        } = self
            .prepare_prepayment_allocation(tx.sql(), s, company, prepayment_id, input)
            .await?;
        let tenant = s.tenant();
        let id: i64 = tx
            .sql()
            .query_one(
                "SELECT nextval(pg_get_serial_sequence('finance_payables_prepayment_allocations','id'))",
                &[],
            )
            .await?
            .get(0);
        options.owner = Some(owner("prepayment_allocation", id));
        let posted = self
            .ledger
            .post_entry_in(tx, s, company, &entry, &options)
            .await?;
        data["id"] = json!(id);
        data["entry_id"] = json!(posted.id);
        data["entry_number"] = json!(posted.entry_number);
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                let row = sql
                    .query_one(
                        "INSERT INTO finance_payables_prepayment_allocations \
                         SELECT (jsonb_populate_record(NULL::finance_payables_prepayment_allocations, \
                                 $1::jsonb || jsonb_build_object('recorded_at', timezone('UTC', clock_timestamp())))).* \
                         RETURNING to_jsonb(finance_payables_prepayment_allocations)",
                        &[&data],
                    )
                    .await?;
                let new: Value = row.get(0);
                changes.push(Change {
                    kind: Table::PrepaymentAllocations.kind().into(),
                    id,
                    old: Value::Null,
                    new,
                });
                for mut line in lines {
                    line["allocation_id"] = json!(id);
                    let lrow = sql
                        .query_one(
                            "INSERT INTO finance_payables_prepayment_allocation_lines \
                             SELECT (jsonb_populate_record(NULL::finance_payables_prepayment_allocation_lines, \
                                     $1::jsonb || jsonb_build_object('id', nextval(pg_get_serial_sequence('finance_payables_prepayment_allocation_lines','id'))))).* \
                             RETURNING to_jsonb(finance_payables_prepayment_allocation_lines)",
                            &[&line],
                        )
                        .await?;
                    let lnew: Value = lrow.get(0);
                    let lid = lnew["id"].as_i64().ok_or(Error::Invalid)?;
                    changes.push(Change {
                        kind: Table::PrepaymentAllocationLines.kind().into(),
                        id: lid,
                        old: Value::Null,
                        new: lnew,
                    });
                }
                Ok(((), changes))
            })
        })
        .await?;
        let alloc = read_allocation(tx.sql(), tenant, company, id).await?;
        let updated = read_prepayment(tx.sql(), tenant, company, prepayment_id).await?;
        Ok((alloc, updated))
    }

    /// Reverse a supplier advance allocation, restoring both the advance's open
    /// balance and every allocated bill's unpaid balance atomically.
    pub async fn reverse_prepayment_allocation(
        &self,
        db: &mut Db,
        s: &Scope,
        company: i64,
        allocation_id: i64,
        reversal_date: Date,
        reason: &str,
    ) -> Result<(PrepaymentAllocation, Prepayment)> {
        let c = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                c,
                s,
                company,
                POST_PAYMENTS,
                "finance.payables.reverse_prepayment_allocation",
            )
            .await?;
        let result = self
            .reverse_prepayment_allocation_on(
                &mut tx,
                s,
                company,
                allocation_id,
                reversal_date,
                reason,
            )
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(super) async fn prepare_prepayment_allocation_reversal(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        allocation_id: i64,
        reversal_date: Date,
        reason: &str,
    ) -> Result<PreparedAllocationReversal> {
        let tenant = s.tenant();
        let allocation = read_allocation(c, tenant, company, allocation_id).await?;
        if allocation.reversal.is_some() {
            return Err(PayablesError::AlreadyReversed);
        }
        let prepayment = read_prepayment(c, tenant, company, allocation.prepayment_id).await?;
        let reason = string(reason, "reason", 500, true)?.ok_or(PayablesError::InvalidOption)?;
        if reversal_date.to_string() < allocation.allocation_date {
            return Err(invalid(
                "reversal_date",
                "cannot be before the allocation date",
            ));
        }
        let reversal = Reversal {
            entry_date: reversal_date,
            description: format!(
                "Reversal of supplier advance allocation #{} ({})",
                allocation.allocation_number, prepayment.prepayment_reference
            ),
            reference: None,
        };
        Ok(PreparedAllocationReversal {
            before: allocation,
            prepayment,
            reversal_date,
            reason,
            owner: owner("prepayment_allocation", allocation_id),
            reversal,
        })
    }

    pub(super) async fn reverse_prepayment_allocation_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        allocation_id: i64,
        reversal_date: Date,
        reason: &str,
    ) -> Result<(PrepaymentAllocation, Prepayment)> {
        join(tx, s, company, POST_PAYMENTS).await?;
        let PreparedAllocationReversal {
            before: allocation,
            prepayment,
            reversal_date,
            reason,
            owner,
            reversal,
        } = self
            .prepare_prepayment_allocation_reversal(
                tx.sql(),
                s,
                company,
                allocation_id,
                reversal_date,
                reason,
            )
            .await?;
        let tenant = s.tenant();
        let entry = self
            .ledger
            .reverse_owned_entry(tx, s, company, allocation.entry_id, &owner, &reversal)
            .await?;
        let data = json!({
            "tenant_id": tenant,
            "company_id": company,
            "allocation_id": allocation_id,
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
                        "INSERT INTO finance_payables_prepayment_allocation_reversals \
                         SELECT (jsonb_populate_record(NULL::finance_payables_prepayment_allocation_reversals, \
                                 $1::jsonb || jsonb_build_object('id', nextval(pg_get_serial_sequence('finance_payables_prepayment_allocation_reversals','id')), 'reversed_at', timezone('UTC', clock_timestamp())))).* \
                         RETURNING to_jsonb(finance_payables_prepayment_allocation_reversals)",
                        &[&data],
                    )
                    .await?;
                let new: Value = row.get(0);
                let rid = new["id"].as_i64().ok_or(Error::Invalid)?;
                let change = Change {
                    kind: Table::PrepaymentAllocationReversals.kind().into(),
                    id: rid,
                    old: Value::Null,
                    new,
                };
                Ok(((), vec![change]))
            })
        })
        .await?;
        let updated_alloc = read_allocation(tx.sql(), tenant, company, allocation_id).await?;
        let updated_prep = read_prepayment(tx.sql(), tenant, company, prepayment.id).await?;
        Ok((updated_alloc, updated_prep))
    }
}
