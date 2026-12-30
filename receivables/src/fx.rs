//! Multi-currency resolution, exchange-rate lookup, functional-currency
//! conversion, and realized FX gain/loss posting helpers for Receivables.
use crate::{invalid, FieldError, ReceivableError as R, Receivables, Result};
use bilibi_agent_api::OperationClient;
use bilibi_currency::{normalize, Currency, Unusable};
use bilibi_database::{Error, MutationTransaction};
use bilibi_finance_ledger::{
    Account, AccountType, LedgerError, LineDimensionTag, MinorUnits, Money, NewLine,
};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::Value;

pub(crate) const DEFAULT_RATE_TYPE: &str = "spot";

#[derive(Clone, Debug)]
pub(crate) struct ResolvedCurrency {
    pub code: String,
    pub minor_units: MinorUnits,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedRate {
    pub exchange_rate: Option<Decimal>,
    pub rate_type: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct PostingRate {
    pub exchange_rate: Decimal,
    pub rate_type: Option<String>,
    pub effective_rate_id: Option<i64>,
}

const CURRENCY_COLUMNS: &str =
    "c.code,c.numeric_code,c.name,c.common_names,c.minor_units,c.withdrawn,(u.code IS NOT NULL) AS used";
const CURRENCY_FROM: &str =
    "FROM currencies c LEFT JOIN currency_tenant_used u ON u.tenant_id=$1 AND u.code=c.code";

pub(crate) async fn catalog_installed(
    client: &dyn OperationClient,
) -> std::result::Result<bool, Error> {
    Ok(client
        .query_opt("SELECT 1 FROM currencies LIMIT 1", &[])
        .await?
        .is_some())
}

async fn find_currency(
    client: &dyn OperationClient,
    scope: &Scope,
    code: &str,
) -> std::result::Result<Option<Currency>, Error> {
    Ok(client
        .query_opt(
            &format!("SELECT {CURRENCY_COLUMNS} {CURRENCY_FROM} WHERE c.code=$2"),
            &[&scope.tenant(), &code],
        )
        .await?
        .map(|row| Currency {
            code: row.get("code"),
            numeric_code: row.get("numeric_code"),
            name: row.get("name"),
            common_names: row.get("common_names"),
            minor_units: row.get::<_, i16>("minor_units") as u32,
            withdrawn: row.get("withdrawn"),
            used: row.get("used"),
        }))
}

pub(crate) fn parse_exchange_rate(raw: Option<&Value>, field: &str) -> Result<Option<Decimal>> {
    let Some(value) = raw else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let text = match value {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            Money::ungrouped(trimmed).ok_or_else(|| {
                invalid(
                    field,
                    "must be a positive number with up to 12 decimal places",
                )
            })?
        }
        Value::Number(n) => n.to_string(),
        _ => {
            return Err(invalid(
                field,
                "must be a positive number with up to 12 decimal places",
            ))
        }
    };
    let rate: Decimal = text.parse().map_err(|_| {
        invalid(
            field,
            "must be a positive number with up to 12 decimal places",
        )
    })?;
    let normalized = rate.normalize();
    let max_rate = Decimal::from(1_000_000_000_000_000_000_i64);
    if normalized <= Decimal::ZERO || normalized >= max_rate || normalized.scale() > 12 {
        return Err(invalid(
            field,
            "must be greater than zero, less than 1E+18, and have at most 12 decimal places",
        ));
    }
    Ok(Some(normalized))
}

pub(crate) fn parse_rate_type(raw: Option<&Value>, field: &str) -> Result<Option<String>> {
    let Some(value) = raw else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(s) = value.as_str() else {
        return Err(invalid(field, "must be a rate type code"));
    };
    let trimmed = s.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 32
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err(invalid(
            field,
            "must be 1 to 32 lowercase letters, digits, underscores or hyphens",
        ));
    }
    Ok(Some(trimmed))
}

/// Validates that `id` is a postable active income or expense account in `chart`.
pub(crate) fn validate_fx_account(chart: &[Account], id: i64, field: &str) -> Result<()> {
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

/// Resolves the configured realized FX gain (`fx_diff > 0`, credit) or loss
/// (`fx_diff < 0`, debit) account when a settlement has a non-zero functional
/// difference.
pub(crate) fn resolve_fx_posting_account(
    setup: &Value,
    chart: &[Account],
    fx_diff: Decimal,
    book_units: MinorUnits,
) -> Result<Option<(i64, Money, bool)>> {
    if fx_diff.is_zero() {
        return Ok(None);
    }
    let (is_gain, field, missing_msg, abs_amount) = if fx_diff > Decimal::ZERO {
        (
            true,
            "realized_fx_gain_account_id",
            "configure a realized FX gain account in Receivables settings before posting a foreign-exchange gain",
            fx_diff,
        )
    } else {
        (
            false,
            "realized_fx_loss_account_id",
            "configure a realized FX loss account in Receivables settings before posting a foreign-exchange loss",
            -fx_diff,
        )
    };
    let account_id = setup[field]
        .as_i64()
        .ok_or_else(|| invalid(field, missing_msg))?;
    validate_fx_account(chart, account_id, field)?;
    let money =
        Money::new(abs_amount, book_units).map_err(|e| invalid("exchange_rate", e.to_string()))?;
    Ok(Some((account_id, money, is_gain)))
}

pub(crate) fn convert_positive(
    txn: Money,
    rate: Decimal,
    book_units: MinorUnits,
    field: &str,
) -> Result<Money> {
    let converted = Money::convert(txn.amount(), rate, book_units)
        .map_err(|e| invalid(field, e.to_string()))?;
    if txn.is_positive() && !converted.is_positive() {
        return Err(invalid(
            field,
            "converts to zero in the book's currency; enter a larger amount or verify the exchange rate",
        ));
    }
    Ok(converted)
}

/// Derives consistent `(functional_subtotal, functional_tax_total, functional_total)`
/// where `func_tax` is the sum of per-tax-line converted functional tax amounts and
/// `func_sub = func_tot - func_tax`, guaranteeing `func_sub + func_tax == func_tot`.
pub(crate) fn convert_document_totals(
    subtotal: Money,
    total: Money,
    func_tax: Money,
    rate: Decimal,
    book_units: MinorUnits,
) -> Result<(Money, Money, Money)> {
    let func_tot = convert_positive(total, rate, book_units, "exchange_rate")?;
    let sub_dec = func_tot.amount() - func_tax.amount();
    if sub_dec < Decimal::ZERO || (subtotal.is_positive() && sub_dec <= Decimal::ZERO) {
        return Err(invalid(
            "exchange_rate",
            "subtotal converts to zero in the book's currency; enter a larger amount or verify the exchange rate",
        ));
    }
    let func_sub =
        Money::new(sub_dec, book_units).map_err(|e| invalid("exchange_rate", e.to_string()))?;
    Ok((func_sub, func_tax, func_tot))
}

/// Distributes `target - sum(current)` in 1-minor-unit steps across `current`,
/// keeping every element `>= min_allowed` and preferring elements with the
/// largest rounding discrepancy against `exact`.
pub(crate) fn distribute_rounding_residual(
    current: &mut [Decimal],
    exact: &[Decimal],
    target: Decimal,
    min_allowed: Decimal,
    book_units: MinorUnits,
    field: &str,
    min_error_msg: &'static str,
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
                .filter(|&i| current[i] - step >= min_allowed)
                .max_by(|&a, &b| {
                    (current[a] - exact[a])
                        .cmp(&(current[b] - exact[b]))
                        .then_with(|| current[a].cmp(&current[b]))
                        .then_with(|| a.cmp(&b))
                })
                .ok_or_else(|| invalid(field, min_error_msg))?;
            current[best] -= step;
            diff += step;
        }
    }
    Ok(())
}

/// Computes the functional-currency amount cleared on a document's AR control
/// account. When `settled_txn` clears the entire remaining transaction balance
/// (`rem_txn`), returns `rem_func` so the document's functional AR balance
/// clears to exact `0.00`.
pub(crate) fn cleared_functional_amount(
    settled_txn: Money,
    rem_txn: Decimal,
    rem_func: Decimal,
    doc_rate: Decimal,
    book_units: MinorUnits,
    field: &str,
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

/// Builds the AR control line(s) for clearing `settled_txn` (`cleared_func` in
/// book currency) at `doc_rate`. Emits a foreign line matching
/// `Money::convert(settled_txn, doc_rate, book_units)` when positive, plus a
/// book-currency balancing line when `cleared_func != converted`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ar_control_lines(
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
    let converted = Money::convert(settled_txn.amount(), doc_rate, book_units)
        .map_err(|e| invalid("exchange_rate", e.to_string()))?;
    let mut lines = Vec::new();
    if converted.is_positive() {
        lines.push(if is_credit {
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
        });
    }
    let diff = cleared_func.amount() - converted.amount();
    if diff > Decimal::ZERO {
        let adj = Money::new(diff, book_units).map_err(|_| Error::Internal)?;
        lines.push(if is_credit {
            NewLine::credit(account_id, adj)
        } else {
            NewLine::debit(account_id, adj)
        });
    } else if diff < Decimal::ZERO {
        let adj = Money::new(-diff, book_units).map_err(|_| Error::Internal)?;
        lines.push(if is_credit {
            NewLine::debit(account_id, adj)
        } else {
            NewLine::credit(account_id, adj)
        });
    }
    Ok(lines)
}

fn map_lookup_error(
    err: LedgerError,
    from_currency: &str,
    to_currency: &str,
    rate_type: &str,
    as_of: Date,
) -> R {
    match err {
        LedgerError::ExchangeRateNotFound => invalid(
            "exchange_rate",
            format!(
                "no {rate_type} exchange rate is recorded for {from_currency} to {to_currency} on or before {as_of}; record an exchange rate or enter an override rate"
            ),
        ),
        LedgerError::ExchangeRateTypeNotFound => invalid(
            "rate_type",
            format!("exchange rate type '{rate_type}' does not exist for this company"),
        ),
        LedgerError::Invalid(fields) => R::Invalid(
            fields
                .into_iter()
                .map(|f| FieldError {
                    field: if f.field == "rate_type" {
                        "rate_type".into()
                    } else {
                        "exchange_rate".into()
                    },
                    line: f.line,
                    message: f.message,
                })
                .collect(),
        ),
        other => R::Ledger(other),
    }
}

impl Receivables {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn resolve_currency_with_saved(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        raw: Option<&Value>,
        default_code: &str,
        book_code: &str,
        book_units: MinorUnits,
        field: &str,
        saved: Option<(&str, i64)>,
    ) -> Result<ResolvedCurrency> {
        let candidate = match raw {
            None | Some(Value::Null) => default_code.to_owned(),
            Some(Value::String(s)) if s.trim().is_empty() => default_code.to_owned(),
            Some(Value::String(s)) => normalize(s)
                .ok_or_else(|| invalid(field, "must be a three-letter ISO 4217 currency code"))?,
            _ => {
                return Err(invalid(
                    field,
                    "must be a three-letter ISO 4217 currency code",
                ))
            }
        };
        if candidate == book_code {
            return Ok(ResolvedCurrency {
                code: book_code.to_owned(),
                minor_units: book_units,
            });
        }
        if let Some((saved_code, saved_units)) = saved.filter(|(code, _)| *code == candidate) {
            let minor_units = MinorUnits::new(saved_units).ok_or(Error::Internal)?;
            return Ok(ResolvedCurrency {
                code: saved_code.to_owned(),
                minor_units,
            });
        }
        let has_catalog = catalog_installed(client).await?;
        self.resolve_foreign_currency_code(client, scope, &candidate, field, false, has_catalog)
            .await
    }

    pub(crate) async fn resolve_foreign_currency_code(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        candidate: &str,
        field: &str,
        allow_withdrawn: bool,
        has_catalog: bool,
    ) -> Result<ResolvedCurrency> {
        if !has_catalog {
            return Err(invalid(
                field,
                "needs the Core Currency catalog; choose the book's currency",
            ));
        }
        let Some(currency) = find_currency(client, scope, candidate).await? else {
            return Err(invalid(field, Unusable::Unknown.message()));
        };
        if currency.withdrawn && !allow_withdrawn {
            return Err(invalid(field, Unusable::Withdrawn.message()));
        }
        let minor_units = MinorUnits::new(i64::from(currency.minor_units)).ok_or_else(|| {
            invalid(
                field,
                "has more than 4 decimal places and cannot be posted in Finance",
            )
        })?;
        Ok(ResolvedCurrency {
            code: currency.code,
            minor_units,
        })
    }

    pub(crate) async fn mark_currency_used(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        code: &str,
        book_code: &str,
    ) -> Result<()> {
        if code != book_code {
            let _ = self.currencies.check(tx, scope, code).await?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn resolve_draft_rate(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        currency_code: &str,
        book_code: &str,
        explicit_rate: Option<Decimal>,
        explicit_rate_type: Option<String>,
        issue_date: Option<Date>,
    ) -> Result<ResolvedRate> {
        if explicit_rate.is_some() && explicit_rate_type.is_some() {
            return Err(invalid(
                "exchange_rate",
                "provide either an override exchange_rate or a rate_type, not both",
            ));
        }
        if currency_code == book_code {
            if let Some(rate) = explicit_rate {
                if rate != Decimal::ONE {
                    return Err(invalid(
                        "exchange_rate",
                        "must be 1 when the currency matches the book currency",
                    ));
                }
            }
            if explicit_rate_type.is_some() {
                return Err(invalid(
                    "rate_type",
                    "cannot be set when the currency matches the book currency",
                ));
            }
            return Ok(ResolvedRate {
                exchange_rate: Some(Decimal::ONE),
                rate_type: None,
            });
        }
        if let Some(rate) = explicit_rate {
            return Ok(ResolvedRate {
                exchange_rate: Some(rate),
                rate_type: None,
            });
        }
        let rate_type = explicit_rate_type.unwrap_or_else(|| DEFAULT_RATE_TYPE.to_owned());
        let Some(date) = issue_date else {
            return Ok(ResolvedRate {
                exchange_rate: None,
                rate_type: Some(rate_type),
            });
        };
        match self
            .ledger
            .lookup_exchange_rate_on(
                client,
                scope,
                company,
                currency_code,
                book_code,
                &rate_type,
                date,
                None,
            )
            .await
        {
            Ok(found) => Ok(ResolvedRate {
                exchange_rate: Some(found.rate),
                rate_type: Some(rate_type),
            }),
            Err(LedgerError::ExchangeRateNotFound | LedgerError::Unauthorized) => {
                Ok(ResolvedRate {
                    exchange_rate: None,
                    rate_type: Some(rate_type),
                })
            }
            Err(err) => Err(map_lookup_error(
                err,
                currency_code,
                book_code,
                &rate_type,
                date,
            )),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn resolve_posting_rate(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company: i64,
        currency_code: &str,
        book_code: &str,
        explicit_rate: Option<Decimal>,
        explicit_rate_type: Option<String>,
        on_date: Date,
    ) -> Result<PostingRate> {
        if explicit_rate.is_some() && explicit_rate_type.is_some() {
            return Err(invalid(
                "exchange_rate",
                "provide either an override exchange_rate or a rate_type, not both",
            ));
        }
        if currency_code == book_code {
            if let Some(rate) = explicit_rate {
                if rate != Decimal::ONE {
                    return Err(invalid(
                        "exchange_rate",
                        "must be 1 when the currency matches the book currency",
                    ));
                }
            }
            if explicit_rate_type.is_some() {
                return Err(invalid(
                    "rate_type",
                    "cannot be set when the currency matches the book currency",
                ));
            }
            return Ok(PostingRate {
                exchange_rate: Decimal::ONE,
                rate_type: None,
                effective_rate_id: None,
            });
        }
        if let Some(rate) = explicit_rate {
            return Ok(PostingRate {
                exchange_rate: rate,
                rate_type: None,
                effective_rate_id: None,
            });
        }
        let rate_type = explicit_rate_type.unwrap_or_else(|| DEFAULT_RATE_TYPE.to_owned());
        let found = self
            .ledger
            .lookup_exchange_rate_on(
                client,
                scope,
                company,
                currency_code,
                book_code,
                &rate_type,
                on_date,
                None,
            )
            .await
            .map_err(|err| map_lookup_error(err, currency_code, book_code, &rate_type, on_date))?;
        Ok(PostingRate {
            exchange_rate: found.rate,
            rate_type: Some(rate_type),
            effective_rate_id: found.rate_id,
        })
    }
}

struct IncomeGroup {
    account_id: i64,
    key: Vec<(i64, i64)>,
    tags: Vec<LineDimensionTag>,
    amount: Money,
}

fn income_groups(lines: &[crate::DocumentLine]) -> Vec<(i64, Vec<LineDimensionTag>, Money)> {
    let mut groups: Vec<IncomeGroup> = Vec::new();
    for line in lines {
        if line.amount.is_zero() {
            continue;
        }
        let mut key: Vec<(i64, i64)> = line
            .dimensions
            .iter()
            .map(|tag| (tag.dimension_id, tag.value_id))
            .collect();
        key.sort_unstable();
        if let Some(group) = groups
            .iter_mut()
            .find(|group| group.account_id == line.account_id && group.key == key)
        {
            group.amount = group.amount + line.amount;
        } else {
            groups.push(IncomeGroup {
                account_id: line.account_id,
                key,
                tags: line.dimensions.clone(),
                amount: line.amount,
            });
        }
    }
    groups
        .into_iter()
        .map(|group| (group.account_id, group.tags, group.amount))
        .collect()
}

pub(crate) fn build_revenue_tax_lines(
    lines: &mut Vec<NewLine>,
    draft: &crate::Document,
    credit: bool,
    is_book: bool,
    rate: Decimal,
    func_tot: Money,
    book_units: MinorUnits,
) -> Result<()> {
    let mut sum_func = Decimal::ZERO;
    let mut primary_income: Option<(i64, Vec<LineDimensionTag>, Decimal, Decimal)> = None;
    for (account, tags, amount) in income_groups(&draft.lines) {
        if is_book {
            sum_func += amount.amount();
            let line = if credit {
                NewLine::debit(account, amount)
            } else {
                NewLine::credit(account, amount)
            };
            lines.push(line.tagged(tags));
        } else {
            let func_amount = Money::convert(amount.amount(), rate, book_units)
                .map_err(|e| invalid("exchange_rate", e.to_string()))?;
            let candidate = (account, tags.clone(), func_amount.amount(), amount.amount());
            if primary_income
                .as_ref()
                .is_none_or(|(_, _, best_f, best_t)| {
                    (candidate.2, candidate.3) > (*best_f, *best_t)
                })
            {
                primary_income = Some(candidate);
            }
            if !func_amount.is_zero() {
                sum_func += func_amount.amount();
                let line = if credit {
                    NewLine::foreign_debit(
                        account,
                        &draft.currency_code,
                        rate,
                        amount.amount(),
                        func_amount,
                    )
                } else {
                    NewLine::foreign_credit(
                        account,
                        &draft.currency_code,
                        rate,
                        amount.amount(),
                        func_amount,
                    )
                };
                lines.push(line.tagged(tags));
            }
        }
    }
    if is_book {
        for (account, amount) in
            crate::posting::group(draft.tax_lines.iter().map(|l| (l.account_id, l.tax_amount)))
        {
            if amount.is_zero() {
                continue;
            }
            sum_func += amount.amount();
            lines.push(if credit {
                NewLine::debit(account, amount)
            } else {
                NewLine::credit(account, amount)
            });
        }
    } else {
        for tax_line in &draft.tax_lines {
            if tax_line.tax_amount.is_zero() {
                continue;
            }
            let func_amount = Money::convert(tax_line.tax_amount.amount(), rate, book_units)
                .map_err(|e| invalid("exchange_rate", e.to_string()))?;
            if func_amount.is_zero() {
                continue;
            }
            sum_func += func_amount.amount();
            lines.push(if credit {
                NewLine::foreign_debit(
                    tax_line.account_id,
                    &draft.currency_code,
                    rate,
                    tax_line.tax_amount.amount(),
                    func_amount,
                )
            } else {
                NewLine::foreign_credit(
                    tax_line.account_id,
                    &draft.currency_code,
                    rate,
                    tax_line.tax_amount.amount(),
                    func_amount,
                )
            });
        }
        let diff = func_tot.amount() - sum_func;
        if !diff.is_zero() {
            let (income_acct, income_tags) = match primary_income {
                Some((id, tags, _, _)) => (id, tags),
                None => (draft.lines[0].account_id, draft.lines[0].dimensions.clone()),
            };
            let adj = Money::new(diff.abs(), book_units).map_err(|_| Error::Internal)?;
            let line = if (diff > Decimal::ZERO) == credit {
                NewLine::debit(income_acct, adj)
            } else {
                NewLine::credit(income_acct, adj)
            };
            lines.push(line.tagged(income_tags));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cents() -> MinorUnits {
        MinorUnits::new(2).unwrap()
    }

    fn money(text: &str) -> Money {
        Money::parse(text, cents()).unwrap()
    }

    fn amount(text: &str) -> Decimal {
        text.parse().unwrap()
    }

    #[test]
    fn a_gain_and_a_loss_go_to_their_own_accounts() {
        let account = |id, account_type| Account {
            id,
            code: id.to_string(),
            name: String::new(),
            account_type,
            parent_id: None,
            is_group: false,
            active: true,
            retained_earnings: false,
        };
        let chart = [
            account(1, AccountType::Income),
            account(2, AccountType::Expense),
        ];
        let setup = serde_json::json!({
            "realized_fx_gain_account_id": 1,
            "realized_fx_loss_account_id": 2,
        });
        let posted =
            |difference| resolve_fx_posting_account(&setup, &chart, amount(difference), cents());
        assert_eq!(posted("0.03").unwrap(), Some((1, money("0.03"), true)));
        assert_eq!(posted("-0.03").unwrap(), Some((2, money("0.03"), false)));
        assert_eq!(posted("0.00").unwrap(), None);
        let unset = serde_json::json!({});
        assert!(resolve_fx_posting_account(&unset, &chart, amount("1"), cents()).is_err());
    }

    #[test]
    fn part_payments_clear_a_foreign_invoice_to_exactly_nothing() {
        // USD 100.00 issued at 4.725 is carried at 472.50.
        let rate = amount("4.725");
        let (mut owed, mut carried) = (amount("100.00"), amount("472.50"));
        for paid in ["33.33", "33.33", "33.34"] {
            let paid = money(paid);
            let cleared =
                cleared_functional_amount(paid, owed, carried, rate, cents(), "amount").unwrap();
            let lines =
                ar_control_lines(1, true, "USD", "MYR", rate, paid, cleared, cents()).unwrap();
            let credits: Money = lines.iter().map(|line| line.credit).sum();
            let debits: Money = lines.iter().map(|line| line.debit).sum();
            assert_eq!(credits - debits, cleared);
            owed -= paid.amount();
            carried -= cleared.amount();
        }
        assert_eq!((owed, carried), (Decimal::ZERO, Decimal::ZERO));
    }

    #[test]
    fn a_part_payment_leaves_something_owed_in_the_book_currency() {
        let cleared = |owed, carried| {
            let paid = money("0.99");
            cleared_functional_amount(
                paid,
                amount(owed),
                amount(carried),
                Decimal::ONE,
                cents(),
                "",
            )
        };
        assert_eq!(cleared("1.00", "0.99").unwrap(), money("0.98"));
        assert!(cleared("1.00", "0.01").is_err());
    }

    #[test]
    fn a_converted_invoice_adds_up_to_its_converted_total() {
        // Converting 10.01 and 0.60 one by one gives 50.14, not the total's 50.13.
        let (subtotal, tax, total) = convert_document_totals(
            money("10.01"),
            money("10.61"),
            money("2.84"),
            amount("4.725"),
            cents(),
        )
        .unwrap();
        assert_eq!((tax, total), (money("2.84"), money("50.13")));
        assert_eq!(subtotal + tax, total);
    }

    #[test]
    fn rounding_leftovers_are_shared_without_taking_a_part_below_its_floor() {
        let parts = |current: [&str; 3], exact: [&str; 3], target| {
            let mut current = current.map(amount);
            distribute_rounding_residual(
                &mut current,
                &exact.map(amount),
                amount(target),
                Decimal::ZERO,
                cents(),
                "discount_amount",
                "too small",
            )
            .map(|()| current.to_vec())
        };
        let thirds = ["0.333", "0.333", "0.333"];
        assert_eq!(
            parts(["0.33", "0.33", "0.33"], thirds, "1.00").unwrap(),
            ["0.34", "0.33", "0.33"].map(amount)
        );
        assert_eq!(
            parts(["0.00", "0.01", "0.01"], ["0", "0.006", "0.006"], "0.01").unwrap(),
            ["0.00", "0.01", "0.00"].map(amount)
        );
        assert!(parts(["0", "0", "0"], thirds, "-0.01").is_err());
    }
}
