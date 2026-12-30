//! Customer receipts, multi-currency allocations, cash discounts, and realized
//! FX gain/loss posting.
use super::{
    group, input_money, next_number, owner, posting_account, required_date, reversal::read_payment,
};
use crate::{
    documents, invalid,
    store::{self, Table, CUSTOMERS, SERIES, SETUPS},
    validation as v, Payment, ReceivableError as R, Receivables, Result, MODULE, POST_PAYMENTS,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_ledger::{Account, AccountType, Money, NewEntry, NewLine, PostOptions};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(in crate::posting) const PAYMENTS: Table = Table {
    name: "finance_receivables_payments",
    kind: "finance.receivables.payment",
    columns: &[
        "id",
        "series_id",
        "customer_id",
        "payment_number",
        "payment_reference",
        "payment_date",
        "amount",
        "discount_total",
        "functional_amount",
        "functional_discount_total",
        "realized_fx_gain_loss",
        "currency_code",
        "currency_minor_units",
        "functional_currency_code",
        "exchange_rate",
        "rate_type",
        "deposit_account_id",
        "reference",
        "description",
        "ledger_entry_id",
        "ledger_entry_number",
        "recorded_by_user_id",
        "recorded_by_impersonator_id",
    ],
    timestamps: false,
};

const ALLOCATIONS: Table = Table {
    name: "finance_receivables_allocations",
    kind: "finance.receivables.allocation",
    columns: &[
        "payment_id",
        "document_id",
        "currency_code",
        "invoice_exchange_rate",
        "exchange_rate",
        "amount",
        "settled_amount",
        "cash_received",
        "discount_amount",
        "functional_settled_amount",
        "functional_cash_received",
        "functional_discount_amount",
        "realized_fx_gain_loss",
        "cash_discount_term_id",
        "discount_account_id",
    ],
    timestamps: false,
};

pub(crate) const PAYMENT_READ: &str = "SELECT to_jsonb(p) || jsonb_build_object(
 'allocations',COALESCE((SELECT jsonb_agg(to_jsonb(a) ORDER BY a.id) FROM finance_receivables_allocations a WHERE a.tenant_id=$1 AND a.company_id=$2 AND a.payment_id=p.id),'[]'::jsonb),
 'reversal',(SELECT to_jsonb(r) FROM finance_receivables_payment_reversals r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.payment_id=p.id))
 FROM finance_receivables_payments p WHERE p.tenant_id=$1 AND p.company_id=$2";

pub(crate) struct PreparedPayment {
    pub after: Value,
    pub allocations: Vec<Value>,
    pub tax_lines: Vec<Value>,
    pub entry: NewEntry,
    pub options: PostOptions,
    pub facts: Value,
}

pub(super) const CASH_DISCOUNT_TAX: Table = Table {
    name: "finance_receivables_cash_discount_tax_lines",
    kind: "finance.receivables.cash_discount_tax_line",
    columns: &[
        "payment_id",
        "document_id",
        "tax_code_id",
        "tax_code",
        "tax_rate",
        "account_id",
        "tariff_code",
        "txn_taxable_amount",
        "txn_tax_amount",
        "direction",
        "taxable_amount",
        "tax_amount",
        "entry_date",
        "ledger_entry_number",
    ],
    timestamps: false,
};

struct DraftedAllocation {
    json: Value,
    control: i64,
    inv_rate: Decimal,
    settled_txn: Money,
    cash_txn: Money,
    disc_txn: Money,
    disc_account: Option<i64>,
    func_settled: Money,
    func_cash: Money,
    func_disc: Money,
}

impl Receivables {
    /// Immutable receipt, allocated in full to distinct invoices at record time.
    pub async fn record_payment(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        attrs: &Value,
    ) -> Result<Payment> {
        let client = db.get_mut().await.map_err(Error::from)?;
        let mut tx = self
            .write(
                client,
                scope,
                company,
                POST_PAYMENTS,
                "finance.receivables.record_payment",
            )
            .await?;
        let result = self
            .record_payment_on(&mut tx, scope, company, attrs)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(crate) async fn prepare_payment(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        attrs: &Value,
    ) -> Result<PreparedPayment> {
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
                "series_id",
                "customer_id",
                "payment_date",
                "amount",
                "currency_code",
                "exchange_rate",
                "rate_type",
                "deposit_account_id",
                "reference",
                "description",
            ],
        )?;
        for field in ["series_id", "customer_id", "deposit_account_id"] {
            v::integer(&mut data, field, true)?;
        }
        let customer_id = data["customer_id"].as_i64().ok_or(Error::Internal)?;
        let date = required_date(&mut data, "payment_date")?;
        let inputs = match &attrs["allocations"] {
            Value::Null => &[][..],
            Value::Array(rows) => rows.as_slice(),
            singleton => std::slice::from_ref(singleton),
        };
        if inputs.is_empty() {
            return Err(invalid("allocations", "needs at least one invoice"));
        }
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
        let saved_currency = if let Some(document_id) = requested_doc_ids.first() {
            client
                .query_opt(
                    "SELECT currency_code,currency_minor_units FROM finance_receivables_documents WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind='invoice' AND status='issued' AND customer_id=$4",
                    &[&tenant, &company, document_id, &customer_id],
                )
                .await?
                .map(|row| (row.get::<_, String>(0), row.get::<_, i16>(1)))
        } else {
            None
        };
        let default_currency = saved_currency
            .as_ref()
            .map_or(book.currency_code.as_str(), |(code, _)| code.as_str());
        let resolved_currency = self
            .resolve_currency_with_saved(
                client,
                scope,
                attrs.get("currency_code"),
                default_currency,
                &book.currency_code,
                book.minor_units,
                "currency_code",
                saved_currency
                    .as_ref()
                    .map(|(code, units)| (code.as_str(), i64::from(*units))),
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
        let payment_func_amount = if is_book {
            amount
        } else {
            crate::fx::convert_positive(amount, rate, book.minor_units, "amount")?
        };

        v::text(&mut data, "reference", false, 100)?;
        v::text(&mut data, "description", false, 500)?;
        v::account(&mut data, "deposit_account_id", &chart, AccountType::Asset)?;
        let customer = store::find(
            client,
            CUSTOMERS,
            tenant,
            company,
            data["customer_id"].as_i64(),
        )
        .await?
        .ok_or_else(|| invalid("customer_id", "is not a customer of this company"))?;
        let customer = self.customer(client, scope, customer).await?;
        let series = store::find(client, SERIES, tenant, company, data["series_id"].as_i64())
            .await?
            .ok_or_else(|| invalid("series_id", "is not a series of this company"))?;
        if series["kind"] != "payment" {
            return Err(invalid("series_id", "does not number payments"));
        }
        if series["active"] != true {
            return Err(invalid("series_id", "is an inactive series"));
        }
        let requests_discount = |input: &Value| {
            let apply = matches!(
                input.get("apply_cash_discount"),
                Some(Value::Bool(true)) | Some(Value::String(_))
            );
            let has_term = input
                .get("cash_discount_term_id")
                .is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()));
            let has_amount = input
                .get("discount_amount")
                .is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()));
            apply || has_term || has_amount
        };
        let any_discount = inputs.iter().any(requests_discount);
        let discount_terms = if any_discount {
            crate::cash_discounts::load_terms_map(client, tenant, company).await?
        } else {
            std::collections::HashMap::new()
        };
        let discounted_doc_ids: Vec<i64> = if any_discount {
            inputs
                .iter()
                .filter(|input| requests_discount(input))
                .filter_map(|input| {
                    input.get("document_id").and_then(|v| {
                        v.as_i64()
                            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
                    })
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        let prior_allocations = crate::cash_discounts::load_prior_allocations(
            client,
            tenant,
            company,
            &discounted_doc_ids,
            &resolved_currency.code,
            txn_units,
        )
        .await?;

        let mut outstanding_by_doc: std::collections::HashMap<i64, (Decimal, Decimal)> =
            std::collections::HashMap::with_capacity(requested_doc_ids.len());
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
        let mut drafted: Vec<DraftedAllocation> = Vec::new();
        let mut invoices = Vec::new();
        let mut total_cash = Money::ZERO;
        let mut total_discount = Money::ZERO;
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
                    || invoice.customer_id != data["customer_id"].as_i64().ok_or(Error::Internal)?
                {
                    return Err(invalid(
                        "document_id",
                        "is not an issued invoice of this customer",
                    ));
                }
                if invoice.currency_code != resolved_currency.code {
                    return Err(invalid(
                        "document_id",
                        format!(
                            "invoice currency ({}) does not match the receipt currency ({})",
                            invoice.currency_code, resolved_currency.code
                        ),
                    ));
                }
                if invoice
                    .issue_date
                    .as_deref()
                    .is_some_and(|d| d > date.to_string().as_str())
                {
                    return Err(invalid("document_id", "was issued after the payment date"));
                }
                crate::write_offs::settlement_date(client, scope, company, id, date, "document_id")
                    .await?;
                if crate::settlements::lowest(client, scope.tenant(), company, id, date).await?
                    < allocated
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
                let resolved = crate::cash_discounts::resolve_allocation_discount(
                    input,
                    allocated,
                    &invoice,
                    &customer,
                    &setup,
                    &chart,
                    date,
                    txn_units,
                    &discount_terms,
                    prior_allocations.get(&id).map(Vec::as_slice).unwrap_or(&[]),
                )?;
                let inv_rate = invoice.exchange_rate.ok_or(Error::Internal)?;
                let &(rem_txn, rem_func) = outstanding_by_doc.get(&id).ok_or(Error::Internal)?;
                let func_settled = if is_book {
                    resolved.settled_amount
                } else {
                    crate::fx::cleared_functional_amount(
                        resolved.settled_amount,
                        rem_txn,
                        rem_func,
                        inv_rate,
                        book.minor_units,
                        "amount",
                    )?
                };
                let func_cash = if is_book {
                    resolved.cash_received
                } else {
                    crate::fx::convert_positive(
                        resolved.cash_received,
                        rate,
                        book.minor_units,
                        "amount",
                    )?
                };
                let func_disc = if is_book || resolved.discount_amount.is_zero() {
                    resolved.discount_amount
                } else {
                    Money::convert(resolved.discount_amount.amount(), rate, book.minor_units)
                        .map_err(|e| invalid("discount_amount", e.to_string()))?
                };
                a["settled_amount"] = json!(resolved.settled_amount);
                a["cash_received"] = json!(resolved.cash_received);
                a["discount_amount"] = json!(resolved.discount_amount);
                a["cash_discount_term_id"] = json!(resolved.cash_discount_term_id);
                a["discount_account_id"] = json!(resolved.discount_account_id);
                Ok((
                    DraftedAllocation {
                        json: a,
                        control,
                        inv_rate,
                        settled_txn: resolved.settled_amount,
                        cash_txn: resolved.cash_received,
                        disc_txn: resolved.discount_amount,
                        disc_account: resolved.discount_account_id,
                        func_settled,
                        func_cash,
                        func_disc,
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
            total_cash = total_cash + item.0.cash_txn;
            total_discount = total_discount + item.0.disc_txn;
            drafted.push(item.0);
            invoices.push(item.1);
        }
        if total_cash != amount {
            return Err(invalid(
                "allocations",
                "do not add up to the payment amount",
            ));
        }
        let deposit = data["deposit_account_id"].as_i64().ok_or(Error::Internal)?;
        if setup["receivable_account_id"].as_i64() == Some(deposit)
            || drafted.iter().any(|d| d.control == deposit)
        {
            return Err(invalid(
                "deposit_account_id",
                "is an account that records amounts customers owe; choose the bank or cash account receipts are paid into",
            ));
        }

        if !is_book {
            let step = Decimal::new(1, u32::from(book.minor_units.get()));
            let mut cash_vals: Vec<Decimal> =
                drafted.iter().map(|d| d.func_cash.amount()).collect();
            let cash_exact: Vec<Decimal> = drafted
                .iter()
                .map(|d| {
                    d.cash_txn
                        .amount()
                        .checked_mul(rate)
                        .ok_or_else(|| invalid("exchange_rate", "converted amount overflows"))
                })
                .collect::<Result<Vec<_>>>()?;
            crate::fx::distribute_rounding_residual(
                &mut cash_vals,
                &cash_exact,
                payment_func_amount.amount(),
                step,
                book.minor_units,
                "exchange_rate",
                "converts an allocation's cash amount to zero in the book's currency",
            )?;
            for (d, val) in drafted.iter_mut().zip(cash_vals) {
                d.func_cash = Money::new(val, book.minor_units)
                    .map_err(|e| invalid("exchange_rate", e.to_string()))?;
            }

            let disc_groups = group(
                drafted
                    .iter()
                    .filter_map(|d| d.disc_account.map(|acct| (acct, d.disc_txn))),
            );
            for (disc_acct, group_disc_txn) in &disc_groups {
                if group_disc_txn.is_zero() {
                    continue;
                }
                let target_func = Money::convert(group_disc_txn.amount(), rate, book.minor_units)
                    .map_err(|e| invalid("discount_amount", e.to_string()))?;
                let member_indices: Vec<usize> = drafted
                    .iter()
                    .enumerate()
                    .filter_map(|(i, d)| (d.disc_account == Some(*disc_acct)).then_some(i))
                    .collect();
                let mut group_vals: Vec<Decimal> = member_indices
                    .iter()
                    .map(|&i| drafted[i].func_disc.amount())
                    .collect();
                let group_exact: Vec<Decimal> = member_indices
                    .iter()
                    .map(|&i| {
                        drafted[i]
                            .disc_txn
                            .amount()
                            .checked_mul(rate)
                            .ok_or_else(|| invalid("discount_amount", "converted amount overflows"))
                    })
                    .collect::<Result<Vec<_>>>()?;
                crate::fx::distribute_rounding_residual(
                    &mut group_vals,
                    &group_exact,
                    target_func.amount(),
                    Decimal::ZERO,
                    book.minor_units,
                    "discount_amount",
                    "discount converts below zero in the book's currency",
                )?;
                for (idx, val) in member_indices.into_iter().zip(group_vals) {
                    drafted[idx].func_disc = Money::new(val, book.minor_units)
                        .map_err(|e| invalid("discount_amount", e.to_string()))?;
                }
            }
        }

        let mut allocations = Vec::with_capacity(drafted.len());
        let mut total_func_discount = Money::ZERO;
        let mut net_fx = Decimal::ZERO;
        let mut gross_fx_gain = Decimal::ZERO;
        let mut gross_fx_loss = Decimal::ZERO;
        let mut control_groups: BTreeMap<(i64, Decimal), (Money, Money)> = BTreeMap::new();
        let mut settlement_account_set = BTreeSet::new();
        let mut discount_debits = Vec::new();
        let mut tax_lines = Vec::new();
        let mut fiscal_items = Vec::new();

        for (mut d, invoice) in drafted.into_iter().zip(&invoices) {
            let taxes = crate::cash_discounts::discount_taxes(
                invoice,
                d.disc_txn,
                d.func_disc,
                txn_units,
                book.minor_units,
            )?;
            if d.disc_txn.is_positive() {
                let note_taxes = taxes
                    .iter()
                    .map(|t| bilibi_finance_ledger::FiscalTax {
                        tax_rate: t.rate,
                        tariff_code: t.tariff_code.clone(),
                        taxable_amount: t.taxable_txn.amount(),
                        tax_amount: t.tax_txn.amount(),
                        functional_tax_amount: t.tax_func.amount(),
                    })
                    .collect();
                fiscal_items.push((invoice, d.disc_txn, d.func_disc, note_taxes));
            }
            let tax_txn: Decimal = taxes.iter().map(|t| t.tax_txn.amount()).sum();
            let tax_func: Decimal = taxes.iter().map(|t| t.tax_func.amount()).sum();
            let fx_diff = (d.func_cash + d.func_disc).amount() - d.func_settled.amount();
            let fx_money = Money::new(fx_diff, book.minor_units).map_err(|_| Error::Internal)?;
            if fx_diff > Decimal::ZERO {
                gross_fx_gain += fx_diff;
            } else if fx_diff < Decimal::ZERO {
                gross_fx_loss += -fx_diff;
            }
            net_fx += fx_diff;
            total_func_discount = total_func_discount + d.func_disc;
            settlement_account_set.insert(d.control);
            let group_entry = control_groups
                .entry((d.control, d.inv_rate))
                .or_insert((Money::ZERO, Money::ZERO));
            group_entry.0 = group_entry.0 + d.settled_txn;
            group_entry.1 = group_entry.1 + d.func_settled;
            if let Some(disc_acct) = d.disc_account {
                discount_debits.push((
                    disc_acct,
                    d.disc_txn
                        - Money::new(tax_txn, txn_units)
                            .map_err(|e| invalid("discount_amount", e.to_string()))?,
                    d.func_disc
                        - Money::new(tax_func, book.minor_units)
                            .map_err(|e| invalid("discount_amount", e.to_string()))?,
                ));
            }
            for t in taxes {
                discount_debits.push((t.account_id, t.tax_txn, t.tax_func));
                tax_lines.push(json!({
                    "document_id": invoice.id,
                    "tax_code_id": t.tax_code_id,
                    "tax_code": t.tax_code,
                    "tax_rate": t.rate,
                    "account_id": t.account_id,
                    "tariff_code": t.tariff_code,
                    "txn_taxable_amount": t.taxable_txn,
                    "txn_tax_amount": t.tax_txn,
                    "direction": "reversal",
                    "taxable_amount": t.taxable_func,
                    "tax_amount": t.tax_func,
                    "entry_date": date.to_string(),
                }));
            }
            d.json["currency_code"] = json!(resolved_currency.code);
            d.json["invoice_exchange_rate"] = json!(d.inv_rate);
            d.json["exchange_rate"] = json!(rate);
            d.json["functional_settled_amount"] = json!(d.func_settled);
            d.json["functional_cash_received"] = json!(d.func_cash);
            d.json["functional_discount_amount"] = json!(d.func_disc);
            d.json["realized_fx_gain_loss"] = json!(fx_money);
            allocations.push(d.json);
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

        let (number, reference) = next_number(client, tenant, company, &series, true).await?;
        let fiscal_notes = self
            .preview_draft_payment_adjustments_on(
                client,
                scope,
                company,
                &reference,
                &date.to_string(),
                &resolved_currency.code,
                &book.currency_code,
                rate,
                &fiscal_items,
            )
            .await?;
        let mut lines = vec![if is_book {
            NewLine::debit(deposit, amount)
        } else {
            NewLine::foreign_debit(
                deposit,
                &resolved_currency.code,
                rate,
                amount.amount(),
                payment_func_amount,
            )
        }];

        let mut grouped_discounts: BTreeMap<i64, (Money, Money)> = BTreeMap::new();
        for (acct, txn_amt, func_amt) in discount_debits {
            let entry = grouped_discounts
                .entry(acct)
                .or_insert((Money::ZERO, Money::ZERO));
            entry.0 = entry.0 + txn_amt;
            entry.1 = entry.1 + func_amt;
        }
        for (acct, (txn_amt, func_amt)) in grouped_discounts {
            if txn_amt.is_zero() || (!is_book && func_amt.is_zero()) {
                continue;
            }
            lines.push(if is_book {
                NewLine::debit(acct, txn_amt)
            } else {
                NewLine::foreign_debit(
                    acct,
                    &resolved_currency.code,
                    rate,
                    txn_amt.amount(),
                    func_amt,
                )
            });
        }
        if let Some((loss_acct, loss_money, _)) = loss_line {
            lines.push(NewLine::debit(loss_acct, loss_money));
        }

        for ((control, inv_rate), (settled_txn, settled_func)) in control_groups {
            lines.extend(crate::fx::ar_control_lines(
                control,
                true,
                &resolved_currency.code,
                &book.currency_code,
                inv_rate,
                settled_txn,
                settled_func,
                book.minor_units,
            )?);
        }
        if let Some((gain_acct, gain_money, _)) = gain_line {
            lines.push(NewLine::credit(gain_acct, gain_money));
        }

        let entry = NewEntry {
            entry_date: date,
            description: format!("Receipt {reference} · {}", customer.name),
            reference: Some(reference.clone()),
            lines,
        };
        let options = PostOptions {
            owner: None,
            settlement_account_ids: settlement_account_set.into_iter().collect(),
            allow_withdrawn_currencies: true,
            copied: false,
        };
        let net_fx_money = Money::new(net_fx, book.minor_units).map_err(|_| Error::Internal)?;
        data["discount_total"] = json!(total_discount);
        data["functional_amount"] = json!(payment_func_amount);
        data["functional_discount_total"] = json!(total_func_discount);
        data["realized_fx_gain_loss"] = json!(net_fx_money);
        data["payment_number"] = json!(number);
        data["payment_reference"] = json!(reference);
        data["currency_code"] = json!(resolved_currency.code);
        data["currency_minor_units"] = json!(i16::from(txn_units.get()));
        data["functional_currency_code"] = json!(book.currency_code);
        data["exchange_rate"] = json!(rate);
        data["rate_type"] = json!(posting_rate.rate_type);
        data["recorded_by_user_id"] = json!(scope.user());
        data["recorded_by_impersonator_id"] = json!(scope.impersonator().map(|s| s.user()));
        let mut facts = json!({
            "book": book,
            "customer": customer,
            "series": series,
            "invoices": invoices,
            "effective_rate_id": posting_rate.effective_rate_id,
            "fx_accounts": fx_accounts,
            "owner": {"module": MODULE, "record": "payment:<allocated at commit>"},
        });
        if !fiscal_notes.is_empty() {
            facts["fiscal_notes"] = json!(fiscal_notes);
        }
        Ok(PreparedPayment {
            after: data,
            allocations,
            tax_lines,
            entry,
            options,
            facts,
        })
    }

    pub(crate) async fn record_payment_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        attrs: &Value,
    ) -> Result<Payment> {
        let PreparedPayment {
            after: mut data,
            allocations,
            tax_lines,
            entry,
            mut options,
            ..
        } = self
            .prepare_payment(tx.sql(), scope, company, attrs)
            .await?;
        let tenant = scope.tenant();
        let id: i64 = tx
            .sql()
            .query_one(
                "SELECT nextval(pg_get_serial_sequence('finance_receivables_payments','id'))",
                &[],
            )
            .await
            .map_err(Error::from)?
            .get(0);
        options.owner = Some(owner("payment", id));
        let entry = self
            .ledger
            .post_entry_in(tx, scope, company, &entry, &options)
            .await?;
        data["id"] = json!(id);
        data["ledger_entry_id"] = json!(entry.id);
        data["ledger_entry_number"] = json!(entry.entry_number);
        let tax_lines: Vec<Value> = tax_lines
            .into_iter()
            .map(|mut line| {
                line["payment_id"] = json!(id);
                line["ledger_entry_number"] = json!(entry.entry_number);
                line
            })
            .collect();
        tx.mutate(move |sql| {
            Box::pin(async move {
                let mut changes = Vec::new();
                store::save(sql, PAYMENTS, tenant, company, None, data, &mut changes).await?;
                for mut allocation in allocations {
                    allocation["payment_id"] = json!(id);
                    store::save(
                        sql,
                        ALLOCATIONS,
                        tenant,
                        company,
                        None,
                        allocation,
                        &mut changes,
                    )
                    .await?;
                }
                for tax_line in tax_lines {
                    store::save(
                        sql,
                        CASH_DISCOUNT_TAX,
                        tenant,
                        company,
                        None,
                        tax_line,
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
            self.record_cash_discount_event(tx, scope, company, id, false)
                .await?;
            let adjustments = self
                .payment_adjustments_on(tx.sql(), tenant, company, &result, false, None)
                .await?;
            self.ledger
                .fiscal_stage_adjustments_on(tx, scope, company, &adjustments)
                .await?;
            self.payment_fiscal_on(tx.sql(), scope, company, &mut result)
                .await?;
        }
        Ok(result)
    }
}
