//! Validation, ledger line construction, preview and atomic commit for contra
//! settlements and their reversals.
use super::{
    contra_owner, decode_contra, format_contra_reference, sides, Contra, ContraSideDocument,
    NewContra, RecordContraReversal, RecordContraSide, ReverseContra, CONTRA_SELECT,
};
use crate::{
    authorize, invalid, lock, preview_lock, Account, AccountType, Ledger, MinorUnits, Money,
    MutationTransaction, NewEntry, NewLine, PostOptions, Result, Reversal, POST_ENTRIES, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Error};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{json, Value};

pub(crate) struct PreparedContra {
    pub party_kind: String,
    pub party_id: i64,
    pub party_code: String,
    pub party_name: String,
    pub contra_date: Date,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub functional_currency_code: String,
    pub amount: Money,
    pub func_ar: Money,
    pub func_ap: Money,
    pub realized_fx: Money,
    pub ar: ContraSideDocument,
    pub ap: ContraSideDocument,
    pub reference: Option<String>,
    pub description: Option<String>,
    pub entry: NewEntry,
    pub options: PostOptions,
    pub facts: Value,
}

pub(crate) struct PreparedContraReversal {
    pub before: Contra,
    pub reversal_date: Date,
    pub reason: String,
    pub owner: crate::EntryOwner,
    pub reversal: Reversal,
}

fn opt_text(raw: Option<&str>, field: &'static str, max: usize) -> Result<Option<String>> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.contains('\0') {
        return Err(invalid(field, "cannot contain null characters"));
    }
    if s.chars().count() > max {
        return Err(invalid(field, format!("must be at most {max} characters")));
    }
    Ok(Some(s.to_owned()))
}

fn convert_positive(
    amount: Money,
    rate: Decimal,
    book_units: MinorUnits,
    field: &'static str,
) -> Result<Money> {
    let scaled = amount
        .amount()
        .checked_mul(rate)
        .ok_or_else(|| invalid(field, "converted amount overflows"))?;
    let rounded = scaled.round_dp_with_strategy(
        u32::from(book_units.get()),
        RoundingStrategy::MidpointAwayFromZero,
    );
    let converted = Money::new(rounded, book_units).map_err(|e| invalid(field, e.to_string()))?;
    if !converted.is_positive() {
        return Err(invalid(
            field,
            "converts to zero in the book's currency at this exchange rate",
        ));
    }
    Ok(converted)
}

fn cleared_functional(
    settled_txn: Money,
    rem_txn: Decimal,
    rem_func: Decimal,
    doc_rate: Decimal,
    book_units: MinorUnits,
    field: &'static str,
) -> Result<Money> {
    if settled_txn.amount() == rem_txn {
        let cleared =
            Money::new(rem_func, book_units).map_err(|e| invalid(field, e.to_string()))?;
        if !cleared.is_positive() {
            return Err(invalid(field, "exceeds remaining functional balance"));
        }
        return Ok(cleared);
    }
    let converted = convert_positive(settled_txn, doc_rate, book_units, field)?;
    let step = Decimal::new(1, u32::from(book_units.get()));
    if converted.amount() >= rem_func {
        let clamped = rem_func - step;
        if clamped <= Decimal::ZERO {
            return Err(invalid(
                field,
                "remaining book-currency balance is too small for a partial settlement; settle the full remaining balance",
            ));
        }
        return Money::new(clamped, book_units).map_err(|e| invalid(field, e.to_string()));
    }
    Ok(converted)
}

#[allow(clippy::too_many_arguments)]
fn control_lines(
    account_id: i64,
    is_credit: bool,
    currency_code: &str,
    book_currency: &str,
    doc_rate: Decimal,
    settled_txn: Money,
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
    let converted = convert_positive(settled_txn, doc_rate, book_units, "amount")?;
    let mut lines = vec![if is_credit {
        NewLine::foreign_credit(
            account_id,
            currency_code,
            doc_rate,
            settled_txn.amount(),
            converted,
        )
    } else {
        NewLine::foreign_debit(
            account_id,
            currency_code,
            doc_rate,
            settled_txn.amount(),
            converted,
        )
    }];
    let diff = cleared_func.amount() - converted.amount();
    if diff > Decimal::ZERO {
        let adj = Money::new(diff, book_units).map_err(|_| Error::Internal)?;
        lines.push(
            if is_credit {
                NewLine::credit(account_id, adj)
            } else {
                NewLine::debit(account_id, adj)
            }
            .described("Currency conversion rounding"),
        );
    } else if diff < Decimal::ZERO {
        let adj = Money::new(-diff, book_units).map_err(|_| Error::Internal)?;
        lines.push(
            if is_credit {
                NewLine::debit(account_id, adj)
            } else {
                NewLine::credit(account_id, adj)
            }
            .described("Currency conversion rounding"),
        );
    }
    Ok(lines)
}

fn find_fx_account(
    chart: &[Account],
    preferred: [Option<i64>; 2],
    expected_type: AccountType,
    field: &'static str,
    label: &str,
) -> Result<i64> {
    let account_id = preferred
        .into_iter()
        .flatten()
        .find(|id| {
            chart
                .iter()
                .any(|a| a.id == *id && a.postable() && a.account_type == expected_type)
        })
        .ok_or_else(|| {
            invalid(
                field,
                format!(
                    "configure an active {label} account in Payables or Receivables settings before settling foreign-currency documents with different exchange rates"
                ),
            )
        })?;
    Ok(account_id)
}

impl Ledger {
    pub(crate) async fn prepare_contra(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        input: &NewContra,
    ) -> Result<PreparedContra> {
        preview_lock(client, scope, company_id, POST_ENTRIES).await?;
        crate::agent_operations::authorize_on(client, scope, company_id, VIEW).await?;
        let (ar_side, ap_side) = sides()?;
        ar_side.authorize_post(client, scope, company_id).await?;
        ap_side.authorize_post(client, scope, company_id).await?;

        if input.contra_date.year() < 1 {
            return Err(invalid("contra_date", "must be in year 0001 or later"));
        }
        let book = self.get_book_on(client, scope, company_id).await?;
        let chart = self.list_accounts_on(client, scope, company_id).await?;
        let reference = opt_text(input.reference.as_deref(), "reference", 100)?;
        let description = opt_text(input.description.as_deref(), "description", 500)?;

        let ar = ar_side
            .inspect_invoice(
                client,
                scope,
                company_id,
                input.receivable_document_id,
                input.contra_date,
            )
            .await?;
        let ap = ap_side
            .inspect_bill(
                client,
                scope,
                company_id,
                input.payable_document_id,
                input.contra_date,
            )
            .await?;

        if (ar.party_kind.as_str(), ar.party_id) != (ap.party_kind.as_str(), ap.party_id) {
            return Err(invalid(
                "payable_document_id",
                "must belong to the same Core party as the receivable invoice",
            ));
        }
        if let Some(kind) = input.party_kind.as_deref() {
            if kind != ar.party_kind {
                return Err(invalid("party_kind", "does not match the chosen party"));
            }
        }
        if let Some(pid) = input.party_id {
            if pid != ar.party_id {
                return Err(invalid(
                    "party_id",
                    "does not match the chosen invoice and bill party",
                ));
            }
        }
        if ar.currency_code != ap.currency_code {
            return Err(invalid(
                "payable_document_id",
                format!(
                    "uses {}, which differs from the invoice's {}; cross-currency contra settlements are not supported yet",
                    ap.currency_code, ar.currency_code
                ),
            ));
        }

        let txn_units =
            MinorUnits::new(i64::from(ar.currency_minor_units)).ok_or(Error::Internal)?;
        let amount = Money::parse(input.amount.trim(), txn_units).map_err(|_| {
            invalid(
                "amount",
                format!("must be a positive {}-precision amount", ar.currency_code),
            )
        })?;
        if !amount.is_positive() {
            return Err(invalid("amount", "must be greater than zero"));
        }
        if amount > ar.available_at_date {
            return Err(invalid(
                "amount",
                "exceeds the invoice's open balance at this date or a later recorded date",
            ));
        }
        if amount > ap.available_at_date {
            return Err(invalid(
                "amount",
                "exceeds the bill's open balance at this date or a later recorded date",
            ));
        }

        let is_book = ar.currency_code == book.currency_code;
        let func_ar = if is_book {
            amount
        } else {
            cleared_functional(
                amount,
                ar.current_txn_outstanding,
                ar.current_func_outstanding,
                ar.exchange_rate,
                book.minor_units,
                "amount",
            )?
        };
        let func_ap = if is_book {
            amount
        } else {
            cleared_functional(
                amount,
                ap.current_txn_outstanding,
                ap.current_func_outstanding,
                ap.exchange_rate,
                book.minor_units,
                "amount",
            )?
        };
        let fx_diff = func_ap.amount() - func_ar.amount();
        let realized_fx = Money::new(fx_diff, book.minor_units).map_err(|_| Error::Internal)?;

        let mut lines = Vec::new();
        lines.extend(control_lines(
            ap.account_id,
            false,
            &ar.currency_code,
            &book.currency_code,
            ap.exchange_rate,
            amount,
            func_ap,
            book.minor_units,
        )?);
        lines.extend(control_lines(
            ar.account_id,
            true,
            &ar.currency_code,
            &book.currency_code,
            ar.exchange_rate,
            amount,
            func_ar,
            book.minor_units,
        )?);
        if fx_diff > Decimal::ZERO {
            let gain_acct = find_fx_account(
                &chart,
                [
                    ap.realized_fx_gain_account_id,
                    ar.realized_fx_gain_account_id,
                ],
                AccountType::Income,
                "amount",
                "realized FX gain",
            )?;
            let gain_money = Money::new(fx_diff, book.minor_units).map_err(|_| Error::Internal)?;
            lines.push(NewLine::credit(gain_acct, gain_money));
        } else if fx_diff < Decimal::ZERO {
            let loss_acct = find_fx_account(
                &chart,
                [
                    ap.realized_fx_loss_account_id,
                    ar.realized_fx_loss_account_id,
                ],
                AccountType::Expense,
                "amount",
                "realized FX loss",
            )?;
            let loss_money = Money::new(-fx_diff, book.minor_units).map_err(|_| Error::Internal)?;
            lines.push(NewLine::debit(loss_acct, loss_money));
        }

        let party_code = if ar.party_code.is_empty() {
            ap.party_code.clone()
        } else {
            ar.party_code.clone()
        };
        let party_name = if ar.party_name.is_empty() {
            ap.party_name.clone()
        } else {
            ar.party_name.clone()
        };
        let entry_desc = description.clone().unwrap_or_else(|| {
            format!(
                "Contra settlement: {} vs {} ({})",
                ar.reference, ap.reference, party_name
            )
        });
        let entry = NewEntry {
            entry_date: input.contra_date,
            description: entry_desc,
            reference: reference.clone(),
            lines,
        };
        let options = PostOptions {
            settlement_account_ids: vec![ap.account_id, ar.account_id],
            owner: None,
            allow_withdrawn_currencies: true,
            copied: false,
        };

        let ar_after = Money::new(
            (ar.available_at_date.amount() - amount.amount()).max(Decimal::ZERO),
            txn_units,
        )
        .map_err(|_| Error::Internal)?;
        let ap_after = Money::new(
            (ap.available_at_date.amount() - amount.amount()).max(Decimal::ZERO),
            txn_units,
        )
        .map_err(|_| Error::Internal)?;
        let facts = json!({
            "party_kind": ar.party_kind,
            "party_id": ar.party_id,
            "party_code": party_code,
            "party_name": party_name,
            "contra_date": input.contra_date.to_string(),
            "currency_code": ar.currency_code,
            "currency_minor_units": ar.currency_minor_units,
            "functional_currency_code": book.currency_code,
            "functional_minor_units": book.minor_units.get(),
            "amount": amount,
            "functional_receivable_amount": func_ar,
            "functional_payable_amount": func_ap,
            "realized_fx_gain_loss": realized_fx,
            "invoice": {
                "id": ar.id,
                "reference": ar.reference,
                "account_id": ar.account_id,
                "open_before": ar.available_at_date,
                "open_after": ar_after,
            },
            "bill": {
                "id": ap.id,
                "reference": ap.reference,
                "account_id": ap.account_id,
                "open_before": ap.available_at_date,
                "open_after": ap_after,
            },
        });
        Ok(PreparedContra {
            party_kind: ar.party_kind.clone(),
            party_id: ar.party_id,
            party_code,
            party_name,
            contra_date: input.contra_date,
            currency_code: ar.currency_code.clone(),
            currency_minor_units: ar.currency_minor_units,
            functional_currency_code: book.currency_code,
            amount,
            func_ar,
            func_ap,
            realized_fx,
            ar,
            ap,
            reference,
            description,
            entry,
            options,
            facts,
        })
    }

    pub(crate) async fn post_contra_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        input: &NewContra,
    ) -> Result<Contra> {
        authorize(tx.sql(), scope, company_id, POST_ENTRIES).await?;
        lock(tx, scope, company_id).await?;
        let prepared = self
            .prepare_contra(tx.sql(), scope, company_id, input)
            .await?;
        let (ar_side, ap_side) = sides()?;

        let contra_id: i64 = tx
            .sql()
            .query_one(
                "SELECT nextval(pg_get_serial_sequence('finance_ledger_contras', 'id'))",
                &[],
            )
            .await
            .map_err(Error::from)?
            .get(0);
        let contra_number: i64 = tx
            .sql()
            .query_one(
                "SELECT COALESCE(max(contra_number), 0) + 1 FROM finance_ledger_contras WHERE tenant_id=$1 AND company_id=$2",
                &[&scope.tenant(), &company_id],
            )
            .await
            .map_err(Error::from)?
            .get(0);
        let contra_reference = format_contra_reference(contra_number);
        let mut entry = prepared.entry;
        if entry.reference.is_none() {
            entry.reference = Some(contra_reference.clone());
        }
        let options = PostOptions {
            owner: Some(contra_owner(contra_id)),
            ..prepared.options
        };
        let posted = self
            .post_entry_in(tx, scope, company_id, &entry, &options)
            .await?;

        let tenant = scope.tenant();
        let user_id = scope.user();
        let imp_id = scope.impersonator().map(|i| i.user());
        let data = json!({
            "id": contra_id,
            "contra_number": contra_number,
            "contra_reference": contra_reference,
            "contra_date": prepared.contra_date.to_string(),
            "party_kind": prepared.party_kind,
            "party_id": prepared.party_id,
            "party_code": prepared.party_code,
            "party_name": prepared.party_name,
            "customer_id": prepared.ar.subledger_party_id,
            "vendor_id": prepared.ap.subledger_party_id,
            "receivable_document_id": prepared.ar.id,
            "receivable_document_reference": prepared.ar.reference,
            "payable_document_id": prepared.ap.id,
            "payable_document_reference": prepared.ap.reference,
            "receivable_account_id": prepared.ar.account_id,
            "payable_account_id": prepared.ap.account_id,
            "currency_code": prepared.currency_code,
            "currency_minor_units": prepared.currency_minor_units,
            "functional_currency_code": prepared.functional_currency_code,
            "amount": prepared.amount,
            "functional_receivable_amount": prepared.func_ar,
            "functional_payable_amount": prepared.func_ap,
            "realized_fx_gain_loss": prepared.realized_fx,
            "reference": prepared.reference,
            "description": prepared.description,
            "ledger_entry_id": posted.id,
            "ledger_entry_number": posted.entry_number,
            "recorded_by_user_id": user_id,
            "recorded_by_impersonator_id": imp_id,
        });
        tx.mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        "INSERT INTO finance_ledger_contras(id,tenant_id,company_id,contra_number,contra_reference,contra_date,party_kind,party_id,party_code,party_name,customer_id,vendor_id,receivable_document_id,receivable_document_reference,payable_document_id,payable_document_reference,receivable_account_id,payable_account_id,currency_code,currency_minor_units,functional_currency_code,amount,functional_receivable_amount,functional_payable_amount,realized_fx_gain_loss,reference,description,ledger_entry_id,ledger_entry_number,recorded_by_user_id,recorded_by_impersonator_id) \
                         SELECT x.id,$1,$2,x.contra_number,x.contra_reference,x.contra_date,x.party_kind,x.party_id,x.party_code,x.party_name,x.customer_id,x.vendor_id,x.receivable_document_id,x.receivable_document_reference,x.payable_document_id,x.payable_document_reference,x.receivable_account_id,x.payable_account_id,x.currency_code,x.currency_minor_units,x.functional_currency_code,x.amount,x.functional_receivable_amount,x.functional_payable_amount,x.realized_fx_gain_loss,x.reference,x.description,x.ledger_entry_id,x.ledger_entry_number,x.recorded_by_user_id,x.recorded_by_impersonator_id \
                         FROM jsonb_populate_record(NULL::finance_ledger_contras,$3) x \
                         RETURNING to_jsonb(finance_ledger_contras)",
                        &[&tenant, &company_id, &data],
                    )
                    .await?;
                let new: Value = row.get(0);
                Ok((
                    (),
                    vec![Change {
                        kind: "finance.ledger.contra".into(),
                        id: contra_id,
                        old: Value::Null,
                        new,
                    }],
                ))
            })
        })
        .await?;

        ar_side
            .record_contra(
                tx,
                scope,
                company_id,
                RecordContraSide {
                    contra_id,
                    contra_number,
                    contra_reference: contra_reference.clone(),
                    contra_date: prepared.contra_date,
                    document_id: prepared.ar.id,
                    subledger_party_id: prepared.ar.subledger_party_id,
                    currency_code: prepared.currency_code.clone(),
                    currency_minor_units: prepared.currency_minor_units,
                    functional_currency_code: prepared.functional_currency_code.clone(),
                    exchange_rate: prepared.ar.exchange_rate,
                    amount: prepared.amount,
                    functional_settled_amount: prepared.func_ar,
                    ledger_entry_id: posted.id,
                    ledger_entry_number: posted.entry_number,
                },
            )
            .await?;
        ap_side
            .record_contra(
                tx,
                scope,
                company_id,
                RecordContraSide {
                    contra_id,
                    contra_number,
                    contra_reference: contra_reference.clone(),
                    contra_date: prepared.contra_date,
                    document_id: prepared.ap.id,
                    subledger_party_id: prepared.ap.subledger_party_id,
                    currency_code: prepared.currency_code.clone(),
                    currency_minor_units: prepared.currency_minor_units,
                    functional_currency_code: prepared.functional_currency_code.clone(),
                    exchange_rate: prepared.ap.exchange_rate,
                    amount: prepared.amount,
                    functional_settled_amount: prepared.func_ap,
                    ledger_entry_id: posted.id,
                    ledger_entry_number: posted.entry_number,
                },
            )
            .await?;

        let row = tx
            .sql()
            .query_one(
                &format!("{CONTRA_SELECT} WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.id=$3"),
                &[&scope.tenant(), &company_id, &contra_id],
            )
            .await
            .map_err(Error::from)?;
        decode_contra(&row)
    }

    pub(crate) async fn prepare_reverse_contra(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        input: &ReverseContra,
    ) -> Result<PreparedContraReversal> {
        preview_lock(client, scope, company_id, POST_ENTRIES).await?;
        let (ar_side, ap_side) = sides()?;
        ar_side.authorize_post(client, scope, company_id).await?;
        ap_side.authorize_post(client, scope, company_id).await?;

        if input.reversal_date.year() < 1 {
            return Err(invalid("reversal_date", "must be in year 0001 or later"));
        }
        let reason = opt_text(Some(&input.reason), "reason", 500)?
            .ok_or_else(|| invalid("reason", "is required"))?;
        let row = client
            .query_opt(
                &format!("{CONTRA_SELECT} WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.id=$3"),
                &[&scope.tenant(), &company_id, &input.contra_id],
            )
            .await?
            .ok_or_else(|| invalid("contra_id", "was not found in this company"))?;
        let before = decode_contra(&row)?;
        if before.reversal.is_some() {
            return Err(invalid("contra_id", "has already been reversed"));
        }
        if input.reversal_date.to_string().as_str() < before.contra_date.as_str() {
            return Err(invalid("reversal_date", "cannot precede the contra date"));
        }
        let owner = contra_owner(before.id);
        let reversal = Reversal {
            entry_date: input.reversal_date,
            description: format!("Reverse contra {}: {reason}", before.contra_reference),
            reference: Some(before.contra_reference.clone()),
        };
        Ok(PreparedContraReversal {
            before,
            reversal_date: input.reversal_date,
            reason,
            owner,
            reversal,
        })
    }

    pub(crate) async fn reverse_contra_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        input: &ReverseContra,
    ) -> Result<Contra> {
        authorize(tx.sql(), scope, company_id, POST_ENTRIES).await?;
        lock(tx, scope, company_id).await?;
        let prepared = self
            .prepare_reverse_contra(tx.sql(), scope, company_id, input)
            .await?;
        let (ar_side, ap_side) = sides()?;

        let reversed_entry = self
            .reverse_owned_entry(
                tx,
                scope,
                company_id,
                prepared.before.ledger_entry_id,
                &prepared.owner,
                &prepared.reversal,
            )
            .await?;

        let tenant = scope.tenant();
        let contra_id = prepared.before.id;
        let user_id = scope.user();
        let imp_id = scope.impersonator().map(|i| i.user());
        let data = json!({
            "contra_id": contra_id,
            "reversal_date": prepared.reversal_date.to_string(),
            "reason": prepared.reason,
            "ledger_entry_id": reversed_entry.id,
            "ledger_entry_number": reversed_entry.entry_number,
            "reversed_by_user_id": user_id,
            "reversed_by_impersonator_id": imp_id,
        });
        tx.mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        "INSERT INTO finance_ledger_contra_reversals(tenant_id,company_id,contra_id,reversal_date,reason,ledger_entry_id,ledger_entry_number,reversed_by_user_id,reversed_by_impersonator_id) \
                         SELECT $1,$2,x.contra_id,x.reversal_date,x.reason,x.ledger_entry_id,x.ledger_entry_number,x.reversed_by_user_id,x.reversed_by_impersonator_id \
                         FROM jsonb_populate_record(NULL::finance_ledger_contra_reversals,$3) x \
                         RETURNING id, to_jsonb(finance_ledger_contra_reversals)",
                        &[&tenant, &company_id, &data],
                    )
                    .await?;
                let id: i64 = row.get(0);
                let new: Value = row.get(1);
                Ok((
                    (),
                    vec![Change {
                        kind: "finance.ledger.contra_reversal".into(),
                        id,
                        old: Value::Null,
                        new,
                    }],
                ))
            })
        })
        .await?;

        let rev = RecordContraReversal {
            contra_id,
            reversal_date: prepared.reversal_date,
            reason: prepared.reason,
            ledger_entry_id: reversed_entry.id,
            ledger_entry_number: reversed_entry.entry_number,
        };
        ar_side
            .record_reversal(tx, scope, company_id, rev.clone())
            .await?;
        ap_side.record_reversal(tx, scope, company_id, rev).await?;

        let row = tx
            .sql()
            .query_one(
                &format!("{CONTRA_SELECT} WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.id=$3"),
                &[&scope.tenant(), &company_id, &contra_id],
            )
            .await
            .map_err(Error::from)?;
        decode_contra(&row)
    }
}
