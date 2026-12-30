//! Customer deposit allocation to issued invoices, realized FX calculation,
//! and allocation reversal.
use super::{
    lowest_prepayment, read_allocation, read_prepayment, Prepayment, PrepaymentAllocation,
};
use crate::{
    documents, invalid,
    posting::{input_money, owner, posting_account, required_date},
    store::{self, Table, SETUPS},
    validation as v, ReceivableError as R, Receivables, Result, MODULE, POST_PAYMENTS,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_ledger::{
    Account, AccountType, EntryOwner, MinorUnits, Money, NewEntry, NewLine, PostOptions, Reversal,
};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const ALLOCATIONS: Table = Table {
    name: "finance_receivables_prepayment_allocations",
    kind: "finance.receivables.prepayment_allocation",
    columns: &[
        "id",
        "prepayment_id",
        "allocation_number",
        "allocation_date",
        "currency_code",
        "currency_minor_units",
        "functional_currency_code",
        "amount",
        "functional_deposit_amount",
        "functional_settled_amount",
        "realized_fx_gain_loss",
        "reference",
        "description",
        "ledger_entry_id",
        "ledger_entry_number",
        "recorded_by_user_id",
        "recorded_by_impersonator_id",
    ],
    timestamps: false,
};

const ALLOCATION_LINES: Table = Table {
    name: "finance_receivables_prepayment_allocation_lines",
    kind: "finance.receivables.prepayment_allocation_line",
    columns: &[
        "allocation_id",
        "line_number",
        "document_id",
        "currency_code",
        "deposit_exchange_rate",
        "invoice_exchange_rate",
        "amount",
        "functional_deposit_amount",
        "functional_settled_amount",
        "realized_fx_gain_loss",
    ],
    timestamps: false,
};

const ALLOCATION_REVERSALS: Table = Table {
    name: "finance_receivables_prepayment_allocation_reversals",
    kind: "finance.receivables.prepayment_allocation_reversal",
    columns: &[
        "allocation_id",
        "reversal_date",
        "reason",
        "ledger_entry_id",
        "ledger_entry_number",
        "reversed_by_user_id",
        "reversed_by_impersonator_id",
    ],
    timestamps: false,
};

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
    pub after: Value,
    pub owner: EntryOwner,
    pub reversal: Reversal,
}

struct DraftLine {
    line_number: i32,
    document_id: i64,
    control: i64,
    inv_rate: Decimal,
    amount: Money,
    func_deposit: Money,
    func_settled: Money,
}

impl Receivables {
    /// Allocate part or all of an open customer deposit to one or more issued
    /// invoices of the same customer and currency.
    pub async fn allocate_prepayment(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        prepayment_id: i64,
        attrs: &Value,
    ) -> Result<(PrepaymentAllocation, Prepayment)> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                POST_PAYMENTS,
                "finance.receivables.allocate_prepayment",
            )
            .await?;
        let result = self
            .allocate_prepayment_on(&mut tx, scope, company, prepayment_id, attrs)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(crate) async fn prepare_prepayment_allocation(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        prepayment_id: i64,
        attrs: &Value,
    ) -> Result<PreparedAllocation> {
        self.join(client, scope, company, POST_PAYMENTS).await?;
        let tenant = scope.tenant();
        let book = self.ledger.get_book_on(client, scope, company).await?;
        let setup = store::find(client, SETUPS, tenant, company, None)
            .await?
            .ok_or(R::NotConfigured)?;
        let chart = self.ledger.list_accounts_on(client, scope, company).await?;
        let prepayment = read_prepayment(client, tenant, company, prepayment_id).await?;
        if prepayment.reversal.is_some() {
            return Err(invalid(
                "prepayment_id",
                "is reversed and cannot be allocated",
            ));
        }
        let mut data = v::merge(
            None,
            attrs,
            &["allocation_date", "reference", "description"],
        )?;
        let date = required_date(&mut data, "allocation_date")?;
        v::text(&mut data, "reference", false, 100)?;
        v::text(&mut data, "description", false, 500)?;
        let date_str = date.to_string();
        if date_str < prepayment.deposit_date {
            return Err(invalid(
                "allocation_date",
                "cannot be before the deposit date",
            ));
        }

        let inputs = match &attrs["allocations"] {
            Value::Null => return Err(invalid("allocations", "needs at least one invoice")),
            Value::Array(rows) => rows.as_slice(),
            _ => return Err(invalid("allocations", "must be an array")),
        };
        if inputs.is_empty() {
            return Err(invalid("allocations", "needs at least one invoice"));
        }
        if inputs.len() > 500 {
            return Err(invalid("allocations", "should have at most 500 item(s)"));
        }

        let txn_units =
            MinorUnits::new(i64::from(prepayment.currency_minor_units)).ok_or(Error::Internal)?;
        let is_book = prepayment.currency_code == book.currency_code;
        let dep_rate = prepayment.exchange_rate;

        posting_account(
            &chart,
            prepayment.prepayment_account_id,
            AccountType::Liability,
            false,
        )
        .map_err(|p| {
            invalid(
                "prepayment_id",
                format!(
                    "{} cannot be allocated: its customer deposit account {p}",
                    prepayment.prepayment_reference
                ),
            )
        })?;

        let requested_doc_ids: Vec<i64> = inputs
            .iter()
            .filter_map(|input| {
                input.get("document_id").and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
                })
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut outstanding_by_doc: HashMap<i64, (Decimal, Decimal)> =
            HashMap::with_capacity(requested_doc_ids.len());
        if !requested_doc_ids.is_empty() {
            for row in client
                .query(
                    "SELECT d.id, finance_receivables_outstanding(d.id), finance_receivables_functional_outstanding(d.id) \
                     FROM finance_receivables_documents d \
                     WHERE d.tenant_id = $1 AND d.company_id = $2 AND d.id = ANY($3)",
                    &[&tenant, &company, &requested_doc_ids],
                )
                .await?
            {
                outstanding_by_doc.insert(row.get(0), (row.get(1), row.get(2)));
            }
        }

        let mut seen = BTreeSet::new();
        let mut drafted: Vec<DraftLine> = Vec::with_capacity(inputs.len());
        let mut invoices = Vec::with_capacity(inputs.len());
        let mut total_txn = Money::ZERO;

        for (index, input) in inputs.iter().enumerate() {
            let item = async {
                let mut a = v::merge(None, input, &["document_id", "amount"])?;
                let id = v::integer(&mut a, "document_id", true)?.ok_or(Error::Internal)?;
                let allocated = input_money(&mut a, txn_units)?;
                if !seen.insert(id) {
                    return Err(invalid("document_id", "is allocated twice"));
                }
                let invoice = match documents::read(client, tenant, company, id).await {
                    Err(R::DocumentNotFound) => {
                        return Err(invalid(
                            "document_id",
                            "is not an issued invoice of this customer",
                        ));
                    }
                    other => other?,
                };
                if invoice.kind != "invoice"
                    || invoice.status != "issued"
                    || invoice.customer_id != prepayment.customer_id
                {
                    return Err(invalid(
                        "document_id",
                        "is not an issued invoice of this customer",
                    ));
                }
                if invoice.currency_code != prepayment.currency_code {
                    return Err(invalid(
                        "document_id",
                        format!(
                            "invoice currency ({}) does not match the deposit currency ({})",
                            invoice.currency_code, prepayment.currency_code
                        ),
                    ));
                }
                if invoice
                    .issue_date
                    .as_deref()
                    .is_some_and(|d| d > date_str.as_str())
                {
                    return Err(invalid(
                        "document_id",
                        "was issued after the allocation date",
                    ));
                }
                crate::opening::settlement_date(client, scope, company, id, date).await?;
                crate::write_offs::settlement_date(client, scope, company, id, date, "document_id")
                    .await?;
                if crate::settlements::lowest(client, tenant, company, id, date).await? < allocated
                {
                    return Err(invalid(
                        "document_id",
                        "owes less than the allocated amount",
                    ));
                }
                let control = invoice.receivable_account_id.ok_or(Error::Internal)?;
                posting_account(&chart, control, AccountType::Asset, false).map_err(|p| {
                    invalid(
                        "document_id",
                        format!(
                            "{} cannot be settled: its receivable account {p}",
                            invoice.document_reference.as_deref().unwrap_or_default()
                        ),
                    )
                })?;
                let inv_rate = invoice.exchange_rate.ok_or(Error::Internal)?;
                let &(rem_txn, rem_func) = outstanding_by_doc.get(&id).ok_or(Error::Internal)?;
                let func_settled = if is_book {
                    allocated
                } else {
                    crate::fx::cleared_functional_amount(
                        allocated,
                        rem_txn,
                        rem_func,
                        inv_rate,
                        book.minor_units,
                        "amount",
                    )?
                };
                let func_deposit = if is_book {
                    allocated
                } else {
                    crate::fx::convert_positive(allocated, dep_rate, book.minor_units, "amount")?
                };
                Ok((
                    DraftLine {
                        line_number: (index + 1) as i32,
                        document_id: id,
                        control,
                        inv_rate,
                        amount: allocated,
                        func_deposit,
                        func_settled,
                    },
                    invoice,
                ))
            }
            .await
            .map_err(|e| match e {
                R::Invalid(mut errors) => {
                    for e in &mut errors {
                        e.line = Some(index + 1);
                    }
                    R::Invalid(errors)
                }
                other => other,
            })?;
            total_txn = total_txn + item.0.amount;
            drafted.push(item.0);
            invoices.push(item.1);
        }

        let dep_available = lowest_prepayment(client, tenant, company, prepayment_id, date).await?;
        if total_txn > dep_available {
            return Err(invalid(
                "allocations",
                "exceed the deposit's remaining unallocated balance",
            ));
        }

        let dep_rem_txn = prepayment.remaining_amount.amount();
        let dep_rem_func = prepayment.functional_remaining_amount.amount();
        let total_func_deposit = if is_book {
            total_txn
        } else {
            crate::fx::cleared_functional_amount(
                total_txn,
                dep_rem_txn,
                dep_rem_func,
                dep_rate,
                book.minor_units,
                "allocations",
            )?
        };

        if !is_book {
            let step = Decimal::new(1, u32::from(book.minor_units.get()));
            let mut dep_vals: Vec<Decimal> =
                drafted.iter().map(|d| d.func_deposit.amount()).collect();
            let dep_exact: Vec<Decimal> = drafted
                .iter()
                .map(|d| {
                    d.amount
                        .amount()
                        .checked_mul(dep_rate)
                        .ok_or_else(|| invalid("allocations", "converted amount overflows"))
                })
                .collect::<Result<Vec<_>>>()?;
            crate::fx::distribute_rounding_residual(
                &mut dep_vals,
                &dep_exact,
                total_func_deposit.amount(),
                step,
                book.minor_units,
                "allocations",
                "converts an allocation's deposit amount to zero in the book's currency",
            )?;
            for (d, val) in drafted.iter_mut().zip(dep_vals) {
                d.func_deposit = Money::new(val, book.minor_units)
                    .map_err(|e| invalid("allocations", e.to_string()))?;
            }
        }

        let mut lines_json = Vec::with_capacity(drafted.len());
        let mut total_func_settled = Money::ZERO;
        let mut net_fx = Decimal::ZERO;
        let mut gross_fx_gain = Decimal::ZERO;
        let mut gross_fx_loss = Decimal::ZERO;
        let mut control_groups: BTreeMap<(i64, Decimal), (Money, Money)> = BTreeMap::new();
        let mut settlement_account_set = BTreeSet::new();
        settlement_account_set.insert(prepayment.prepayment_account_id);

        for d in drafted {
            let fx_diff = d.func_deposit.amount() - d.func_settled.amount();
            let fx_money = Money::new(fx_diff, book.minor_units).map_err(|_| Error::Internal)?;
            if fx_diff > Decimal::ZERO {
                gross_fx_gain += fx_diff;
            } else if fx_diff < Decimal::ZERO {
                gross_fx_loss += -fx_diff;
            }
            net_fx += fx_diff;
            total_func_settled = total_func_settled + d.func_settled;
            settlement_account_set.insert(d.control);
            let group_entry = control_groups
                .entry((d.control, d.inv_rate))
                .or_insert((Money::ZERO, Money::ZERO));
            group_entry.0 = group_entry.0 + d.amount;
            group_entry.1 = group_entry.1 + d.func_settled;
            lines_json.push(json!({
                "line_number": d.line_number,
                "document_id": d.document_id,
                "currency_code": prepayment.currency_code,
                "deposit_exchange_rate": dep_rate,
                "invoice_exchange_rate": d.inv_rate,
                "amount": d.amount,
                "functional_deposit_amount": d.func_deposit,
                "functional_settled_amount": d.func_settled,
                "realized_fx_gain_loss": fx_money,
            }));
        }

        let mut fx_accounts: Vec<Account> = Vec::new();
        let gain_line =
            crate::fx::resolve_fx_posting_account(&setup, &chart, gross_fx_gain, book.minor_units)?;
        if let Some((acct_id, _, _)) = gain_line {
            if let Some(acct) = chart.iter().find(|a| a.id == acct_id) {
                fx_accounts.push(acct.clone());
            }
        }
        let loss_line = crate::fx::resolve_fx_posting_account(
            &setup,
            &chart,
            -gross_fx_loss,
            book.minor_units,
        )?;
        if let Some((acct_id, _, _)) = loss_line {
            if !fx_accounts.iter().any(|a| a.id == acct_id) {
                if let Some(acct) = chart.iter().find(|a| a.id == acct_id) {
                    fx_accounts.push(acct.clone());
                }
            }
        }

        let mut entry_lines = crate::fx::ar_control_lines(
            prepayment.prepayment_account_id,
            false,
            &prepayment.currency_code,
            &book.currency_code,
            dep_rate,
            total_txn,
            total_func_deposit,
            book.minor_units,
        )?;
        if let Some((loss_acct, loss_money, _)) = loss_line {
            entry_lines.push(NewLine::debit(loss_acct, loss_money));
        }
        for ((control, inv_rate), (settled_txn, settled_func)) in control_groups {
            entry_lines.extend(crate::fx::ar_control_lines(
                control,
                true,
                &prepayment.currency_code,
                &book.currency_code,
                inv_rate,
                settled_txn,
                settled_func,
                book.minor_units,
            )?);
        }
        if let Some((gain_acct, gain_money, _)) = gain_line {
            entry_lines.push(NewLine::credit(gain_acct, gain_money));
        }

        let allocation_number: i64 = client
            .query_opt(
                "SELECT COALESCE(max(allocation_number),0)+1 FROM finance_receivables_prepayment_allocations WHERE tenant_id=$1 AND company_id=$2",
                &[&tenant, &company],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        let entry = NewEntry {
            entry_date: date,
            description: format!(
                "Allocate customer deposit {} (#{allocation_number})",
                prepayment.prepayment_reference
            ),
            reference: data["reference"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| Some(prepayment.prepayment_reference.clone())),
            lines: entry_lines,
        };
        let options = PostOptions {
            owner: None,
            settlement_account_ids: settlement_account_set.into_iter().collect(),
            allow_withdrawn_currencies: true,
            copied: false,
        };
        let net_fx_money = Money::new(net_fx, book.minor_units).map_err(|_| Error::Internal)?;
        data["prepayment_id"] = json!(prepayment_id);
        data["allocation_number"] = json!(allocation_number);
        data["currency_code"] = json!(prepayment.currency_code);
        data["currency_minor_units"] = json!(prepayment.currency_minor_units);
        data["functional_currency_code"] = json!(book.currency_code);
        data["amount"] = json!(total_txn);
        data["functional_deposit_amount"] = json!(total_func_deposit);
        data["functional_settled_amount"] = json!(total_func_settled);
        data["realized_fx_gain_loss"] = json!(net_fx_money);
        data["recorded_by_user_id"] = json!(scope.user());
        data["recorded_by_impersonator_id"] = json!(scope.impersonator().map(|s| s.user()));
        Ok(PreparedAllocation {
            after: data,
            lines: lines_json,
            entry,
            options,
            facts: json!({
                "book": book,
                "prepayment": prepayment,
                "invoices": invoices,
                "fx_accounts": fx_accounts,
                "owner": {"module": MODULE, "record": "prepayment_allocation:<allocated at commit>"},
            }),
        })
    }

    pub(crate) async fn allocate_prepayment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        prepayment_id: i64,
        attrs: &Value,
    ) -> Result<(PrepaymentAllocation, Prepayment)> {
        let PreparedAllocation {
            after: mut data,
            lines,
            entry,
            mut options,
            ..
        } = self
            .prepare_prepayment_allocation(tx.sql(), scope, company, prepayment_id, attrs)
            .await?;
        let tenant = scope.tenant();
        let id: i64 = tx
            .sql()
            .query_one(
                "SELECT nextval(pg_get_serial_sequence('finance_receivables_prepayment_allocations','id'))",
                &[],
            )
            .await
            .map_err(Error::from)?
            .get(0);
        options.owner = Some(owner("prepayment_allocation", id));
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
                store::save(sql, ALLOCATIONS, tenant, company, None, data, &mut changes).await?;
                for mut line in lines {
                    line["allocation_id"] = json!(id);
                    store::save(
                        sql,
                        ALLOCATION_LINES,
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
        let allocation = read_allocation(tx.sql(), tenant, company, id).await?;
        let updated = read_prepayment(tx.sql(), tenant, company, prepayment_id).await?;
        Ok((allocation, updated))
    }

    /// Reverse a customer deposit allocation, restoring both the deposit's open
    /// balance and every allocated invoice's unpaid balance atomically.
    pub async fn reverse_prepayment_allocation(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        allocation_id: i64,
        attrs: &Value,
    ) -> Result<(PrepaymentAllocation, Prepayment)> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                POST_PAYMENTS,
                "finance.receivables.reverse_prepayment_allocation",
            )
            .await?;
        let result = self
            .reverse_prepayment_allocation_on(&mut tx, scope, company, allocation_id, attrs)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(crate) async fn prepare_prepayment_allocation_reversal(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        allocation_id: i64,
        attrs: &Value,
    ) -> Result<PreparedAllocationReversal> {
        self.join(client, scope, company, POST_PAYMENTS).await?;
        let tenant = scope.tenant();
        let allocation = read_allocation(client, tenant, company, allocation_id).await?;
        if allocation.reversal.is_some() {
            return Err(R::AlreadyReversed);
        }
        let prepayment = read_prepayment(client, tenant, company, allocation.prepayment_id).await?;
        let mut data = v::merge(None, attrs, &["reversal_date", "reason"])?;
        let date = required_date(&mut data, "reversal_date")?;
        v::text(&mut data, "reason", true, 500)?;
        if date.to_string() < allocation.allocation_date {
            return Err(invalid(
                "reversal_date",
                "cannot be before the allocation date",
            ));
        }
        let reversal = Reversal {
            entry_date: date,
            description: format!(
                "Reversal of deposit allocation #{} ({})",
                allocation.allocation_number, prepayment.prepayment_reference
            ),
            reference: None,
        };
        Ok(PreparedAllocationReversal {
            before: allocation,
            prepayment,
            after: data,
            owner: owner("prepayment_allocation", allocation_id),
            reversal,
        })
    }

    pub(crate) async fn reverse_prepayment_allocation_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        allocation_id: i64,
        attrs: &Value,
    ) -> Result<(PrepaymentAllocation, Prepayment)> {
        let PreparedAllocationReversal {
            before: allocation,
            prepayment,
            after: mut data,
            owner,
            reversal,
        } = self
            .prepare_prepayment_allocation_reversal(tx.sql(), scope, company, allocation_id, attrs)
            .await?;
        let tenant = scope.tenant();
        let entry = self
            .ledger
            .reverse_owned_entry(
                tx,
                scope,
                company,
                allocation.ledger_entry_id,
                &owner,
                &reversal,
            )
            .await?;
        data["allocation_id"] = json!(allocation_id);
        data["ledger_entry_id"] = json!(entry.id);
        data["ledger_entry_number"] = json!(entry.entry_number);
        data["reversed_by_user_id"] = json!(scope.user());
        data["reversed_by_impersonator_id"] = json!(scope.impersonator().map(|s| s.user()));
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                store::save(
                    sql,
                    ALLOCATION_REVERSALS,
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
        let updated_alloc = read_allocation(tx.sql(), tenant, company, allocation_id).await?;
        let updated_prep = read_prepayment(tx.sql(), tenant, company, prepayment.id).await?;
        Ok((updated_alloc, updated_prep))
    }
}
