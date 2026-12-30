//! What a run would post. A preview writes nothing. A missing rate, a closed
//! period or accounts that are not set are named here and also refuse a post.
use crate::{post::PostInput, settings, store, Result, Revaluation};
use bilibi_agent_api::OperationClient;
use bilibi_finance_ledger::{
    EffectiveExchangeRate, FieldError, ForeignAccountPosition, LedgerError, MinorUnits, Money,
    PeriodStatus,
};
use bilibi_finance_payables::AgingQuery;
use bilibi_finance_receivables::AgingOptions;
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use tokio_postgres::GenericClient;

/// Shown when a reversal cannot fall on day 1 of the next open period.
pub(crate) const NEXT_PERIOD: &str =
    "Open the next period before reversing on its first day, or post without a reversal.";
/// Shown when the date is before the first fiscal year.
const BEFORE_FIRST_YEAR: &str = "is before the first fiscal year";
/// Shown when a later valuation is already posted and this run would still be open then.
pub(crate) const LATER_RUN: &str = "A revaluation is already posted after this date. Post this date only when it reverses on or before that later date.";
/// Shown when this run would keep an increment after an earlier run reverses.
pub(crate) const EARLIER_OPEN: &str = "An earlier revaluation is still open on this date. Reverse this one as well, or wait until that earlier run has reversed.";

/// One open foreign balance the run would restate.
#[derive(Clone, Debug, Serialize)]
pub struct PreviewLine {
    pub source_kind: String,
    pub source_id: i64,
    pub source_label: String,
    pub account_id: i64,
    pub currency_code: String,
    pub foreign_amount: Decimal,
    pub carrying_amount: Money,
    pub closing_rate: Decimal,
    pub rate_id: Option<i64>,
    pub already_booked: Money,
    pub gain_loss: Money,
}

/// The functional adjustment a post would record, and why it might refuse.
#[derive(Clone, Debug, Serialize)]
pub struct Preview {
    pub valuation_date: String,
    pub rate_type: String,
    pub auto_reverse: bool,
    pub reversal_date: Option<String>,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub through_entry_number: i64,
    pub lines: Vec<PreviewLine>,
    pub missing_rates: Vec<String>,
    pub functional_gain: Money,
    pub functional_loss: Money,
    pub refusals: Vec<FieldError>,
    pub postable: bool,
}

struct Priced {
    rate: Decimal,
    rate_id: Option<i64>,
}

pub(crate) async fn prepare(
    revaluation: &Revaluation,
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
    input: &PostInput,
) -> Result<Preview> {
    crate::authorize(client, scope, company_id, crate::VIEW).await?;
    let op = client as &dyn OperationClient;
    let book = revaluation
        .ledger
        .get_book_on(op, scope, company_id)
        .await?;
    let accounts = revaluation
        .ledger
        .list_accounts_on(op, scope, company_id)
        .await?;
    let mut refusals = Vec::new();
    let chosen = store::settings(client, scope.tenant(), company_id).await?;
    match &chosen {
        Some(settings) => refusals.extend(settings::account_errors(
            &accounts,
            settings.gain_account_id,
            settings.loss_account_id,
        )),
        None => {
            refusals.push(FieldError::new(
                "gain_account_id",
                "Choose an income account for unrealized gains.",
            ));
            refusals.push(FieldError::new(
                "loss_account_id",
                "Choose an expense account for unrealized losses.",
            ));
        }
    }
    let rate_type = match rate_type(revaluation, op, scope, company_id, &input.rate_type).await? {
        Ok(code) => code,
        Err(error) => {
            refusals.push(error);
            String::new()
        }
    };
    let controlled = revaluation
        .ledger
        .get_controlled_bookkeeping_on(client, scope, company_id)
        .await?
        .controlled;
    let years = revaluation
        .ledger
        .list_fiscal_years_on(op, scope, company_id)
        .await?;
    let valuation_period = period_message(&years, input.valuation_date, controlled);
    let reversal_date = if input.auto_reverse {
        match next_period_day_one(&years, input.valuation_date) {
            Some(date) => Some(date),
            None => {
                if valuation_period != Some(BEFORE_FIRST_YEAR) {
                    refusals.push(FieldError::new("auto_reverse", NEXT_PERIOD));
                }
                None
            }
        }
    } else {
        None
    };
    if let Some(message) = valuation_period {
        refusals.push(FieldError::new("valuation_date", message));
    }
    if let Some(date) = reversal_date {
        if let Some(message) = period_message(&years, date, controlled) {
            let message = if message == BEFORE_FIRST_YEAR {
                BEFORE_FIRST_YEAR
            } else {
                NEXT_PERIOD
            };
            refusals.push(FieldError::new("auto_reverse", message));
        }
    }
    let as_of = input.valuation_date.to_string();
    if store::taken(client, scope.tenant(), company_id, &as_of).await? {
        refusals.push(FieldError::new(
            "valuation_date",
            "A revaluation is already posted for this date.",
        ));
    }
    let overlaps = if input.auto_reverse {
        match reversal_date {
            Some(date) => {
                store::overlaps_later_run(
                    client,
                    scope.tenant(),
                    company_id,
                    &as_of,
                    Some(&date.to_string()),
                )
                .await?
            }
            None => false,
        }
    } else {
        store::overlaps_later_run(client, scope.tenant(), company_id, &as_of, None).await?
    };
    if overlaps {
        refusals.push(FieldError::new("valuation_date", LATER_RUN));
    }
    if !input.auto_reverse
        && store::earlier_run_still_open(client, scope.tenant(), company_id, &as_of).await?
    {
        refusals.push(FieldError::new("valuation_date", EARLIER_OPEN));
    }
    let banks = revaluation
        .reconciliation
        .list_bank_accounts_on(client, scope, company_id)
        .await?;
    let foreign_banks: Vec<_> = banks
        .iter()
        .filter(|bank| bank.currency_code != book.currency_code)
        .collect();
    let account_ids: Vec<i64> = foreign_banks
        .iter()
        .map(|bank| bank.ledger_account_id)
        .collect();
    let currencies: Vec<String> = foreign_banks
        .iter()
        .map(|bank| bank.currency_code.clone())
        .collect();
    let positions = revaluation
        .ledger
        .foreign_account_positions_on(
            client,
            scope,
            company_id,
            &account_ids,
            &currencies,
            input.valuation_date,
            None,
        )
        .await?;
    // A post locks the company before this read and then posts these lines.
    // A preview reports the open items it sees. A single entry pin is refused:
    // those reports take the entry, opening-batch and settlement boundaries
    // together or not at all.
    let receivables = revaluation
        .receivables
        .aged_receivables_on(
            client,
            scope,
            company_id,
            input.valuation_date,
            &AgingOptions::default(),
        )
        .await?;
    let payables = revaluation
        .payables
        .aged_payables_on(
            client,
            scope,
            company_id,
            input.valuation_date,
            &AgingQuery::default(),
        )
        .await?;
    let mut booked = store::already_booked(client, scope.tenant(), company_id, &as_of).await?;
    let mut rates: BTreeMap<String, Option<Priced>> = BTreeMap::new();
    let mut missing = BTreeSet::new();
    let mut lines = Vec::new();
    if !rate_type.is_empty() {
        for customer in &receivables.customers {
            for document in &customer.documents {
                push_document(
                    revaluation,
                    op,
                    scope,
                    company_id,
                    input,
                    &book,
                    &rate_type,
                    &mut booked,
                    &mut rates,
                    &mut missing,
                    &mut refusals,
                    &mut lines,
                    "receivable",
                    document.document_id,
                    &format!("{} {}", customer.name, document.document_reference),
                    document.control_account_id,
                    &document.currency_code,
                    document.outstanding,
                    document.functional_outstanding,
                    true,
                )
                .await?;
            }
            for document in &customer.credits {
                push_document(
                    revaluation,
                    op,
                    scope,
                    company_id,
                    input,
                    &book,
                    &rate_type,
                    &mut booked,
                    &mut rates,
                    &mut missing,
                    &mut refusals,
                    &mut lines,
                    "receivable",
                    document.document_id,
                    &format!("{} {}", customer.name, document.document_reference),
                    document.control_account_id,
                    &document.currency_code,
                    document.outstanding,
                    document.functional_outstanding,
                    false,
                )
                .await?;
            }
        }
        for party in &payables.parties {
            for document in &party.documents {
                let name = format!("{} {}", party.party_name, document.document_number);
                push_money(
                    revaluation,
                    op,
                    scope,
                    company_id,
                    input,
                    &book,
                    &rate_type,
                    &mut booked,
                    &mut rates,
                    &mut missing,
                    &mut refusals,
                    &mut lines,
                    "payable",
                    document.id,
                    &name,
                    document.control_account_id,
                    &document.currency_code,
                    document.outstanding.amount(),
                    document.functional_outstanding,
                    false,
                )
                .await?;
            }
            for document in &party.credits {
                let name = format!("{} {}", party.party_name, document.document_number);
                push_money(
                    revaluation,
                    op,
                    scope,
                    company_id,
                    input,
                    &book,
                    &rate_type,
                    &mut booked,
                    &mut rates,
                    &mut missing,
                    &mut refusals,
                    &mut lines,
                    "payable",
                    document.id,
                    &name,
                    document.control_account_id,
                    &document.currency_code,
                    document.outstanding.amount(),
                    document.functional_outstanding,
                    true,
                )
                .await?;
            }
        }
        for document in &payables.exceptions {
            push_money(
                revaluation,
                op,
                scope,
                company_id,
                input,
                &book,
                &rate_type,
                &mut booked,
                &mut rates,
                &mut missing,
                &mut refusals,
                &mut lines,
                "payable",
                document.id,
                &format!("{} {}", document.party_name, document.document_number),
                document.control_account_id,
                &document.currency_code,
                document.outstanding.amount(),
                document.functional_outstanding,
                document.kind == "opening_credit",
            )
            .await?;
        }
        // Ageing omits settled documents. Unwind each unexpired adjustment
        // left over after processing the open items, on its original control.
        // No foreign balance remains to price, so retain the last rate as evidence.
        for ((kind, id), prior) in &booked {
            if kind == "bank" || prior.amount.is_zero() {
                continue;
            }
            let amount = crate::money_of(prior.amount, book.minor_units)?;
            lines.push(PreviewLine {
                source_kind: kind.clone(),
                source_id: *id,
                source_label: prior.label.clone(),
                account_id: prior.account_id,
                currency_code: prior.currency.clone(),
                foreign_amount: Decimal::ZERO,
                carrying_amount: Money::ZERO,
                closing_rate: prior.rate,
                rate_id: prior.rate_id,
                already_booked: amount,
                gain_loss: -amount,
            });
        }
        let by_pair: BTreeMap<(i64, &str), &ForeignAccountPosition> = positions
            .rows
            .iter()
            .map(|row| ((row.account_id, row.currency_code.as_str()), row))
            .collect();
        for bank in &foreign_banks {
            let Some(position) =
                by_pair.get(&(bank.ledger_account_id, bank.currency_code.as_str()))
            else {
                continue;
            };
            push_bank(
                revaluation,
                op,
                scope,
                company_id,
                input,
                &book,
                &rate_type,
                &booked,
                &mut rates,
                &mut missing,
                &mut refusals,
                &mut lines,
                bank.id,
                &bank.name,
                bank.ledger_account_id,
                &bank.currency_code,
                position,
            )
            .await?;
        }
    }
    let functional_gain = lines
        .iter()
        .map(|line| line.gain_loss)
        .filter(|amount| amount.is_positive())
        .fold(Money::ZERO, |total, amount| total + amount);
    let functional_loss = lines
        .iter()
        .map(|line| line.gain_loss)
        .filter(|amount| !amount.is_positive() && !amount.is_zero())
        .fold(Money::ZERO, |total, amount| total + amount.abs());
    let missing_rates: Vec<_> = missing.into_iter().collect();
    let postable = refusals.is_empty() && missing_rates.is_empty() && !lines.is_empty();
    Ok(Preview {
        valuation_date: as_of,
        rate_type,
        auto_reverse: input.auto_reverse,
        reversal_date: reversal_date.map(|date| date.to_string()),
        currency_code: book.currency_code,
        minor_units: book.minor_units,
        through_entry_number: positions.through_entry_number,
        lines,
        missing_rates,
        functional_gain,
        functional_loss,
        refusals,
        postable,
    })
}

#[allow(clippy::too_many_arguments)]
async fn push_document(
    revaluation: &Revaluation,
    op: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    input: &PostInput,
    book: &bilibi_finance_ledger::Book,
    rate_type: &str,
    booked: &mut store::Booked,
    rates: &mut BTreeMap<String, Option<Priced>>,
    missing: &mut BTreeSet<String>,
    refusals: &mut Vec<FieldError>,
    lines: &mut Vec<PreviewLine>,
    kind: &str,
    source_id: i64,
    source_label: &str,
    account_id: i64,
    currency: &str,
    outstanding: Decimal,
    functional: Decimal,
    asset_side: bool,
) -> Result<()> {
    let Ok(carrying) = crate::money_of(functional, book.minor_units) else {
        refusals.push(FieldError::new(
            "base",
            "An amount is finer than the book's currency allows.",
        ));
        return Ok(());
    };
    push_money(
        revaluation,
        op,
        scope,
        company_id,
        input,
        book,
        rate_type,
        booked,
        rates,
        missing,
        refusals,
        lines,
        kind,
        source_id,
        source_label,
        account_id,
        currency,
        outstanding,
        carrying,
        asset_side,
    )
    .await
}

/// An open item's foreign and carried amounts on the debit side, and the
/// difference still to book.
struct Restated {
    foreign: Decimal,
    carrying: Money,
    gain_loss: Money,
}

/// What an open item is worth at `rate`, less what the books carry for it and
/// what earlier runs booked. `None` when the worth is out of range.
fn restate(
    outstanding: Decimal,
    carrying: Money,
    prior: Money,
    rate: Decimal,
    asset_side: bool,
    units: MinorUnits,
) -> Option<Restated> {
    // Apply the normal side once. A negative residual reverses that
    // side, even when the other currency has already cleared.
    let foreign = if asset_side {
        outstanding
    } else {
        -outstanding
    };
    let carrying = if asset_side { carrying } else { -carrying };
    let revalued = Money::convert(foreign, rate, units).ok()?;
    Some(Restated {
        foreign,
        carrying,
        gain_loss: revalued - carrying - prior,
    })
}

#[allow(clippy::too_many_arguments)]
async fn push_money(
    revaluation: &Revaluation,
    op: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    input: &PostInput,
    book: &bilibi_finance_ledger::Book,
    rate_type: &str,
    booked: &mut store::Booked,
    rates: &mut BTreeMap<String, Option<Priced>>,
    missing: &mut BTreeSet<String>,
    refusals: &mut Vec<FieldError>,
    lines: &mut Vec<PreviewLine>,
    kind: &str,
    source_id: i64,
    source_label: &str,
    account_id: i64,
    currency: &str,
    outstanding: Decimal,
    carrying: Money,
    asset_side: bool,
) -> Result<()> {
    if currency.eq_ignore_ascii_case(&book.currency_code)
        || outstanding.is_zero() && carrying.is_zero()
    {
        return Ok(());
    }
    let prior = booked
        .remove(&(kind.to_string(), source_id))
        .map_or(Decimal::ZERO, |prior| prior.amount);
    let Some(priced) = price(
        revaluation,
        op,
        scope,
        company_id,
        input,
        book,
        rate_type,
        currency,
        rates,
        missing,
        refusals,
    )
    .await?
    else {
        return Ok(());
    };
    let Ok(prior) = crate::money_of(prior, book.minor_units) else {
        refusals.push(FieldError::new(
            "base",
            "An amount is finer than the book's currency allows.",
        ));
        return Ok(());
    };
    let Some(Restated {
        foreign,
        carrying,
        gain_loss,
    }) = restate(
        outstanding,
        carrying,
        prior,
        priced.rate,
        asset_side,
        book.minor_units,
    )
    else {
        refusals.push(FieldError::new(
            "base",
            "An amount is finer than the book's currency allows.",
        ));
        return Ok(());
    };
    if gain_loss.is_zero() {
        return Ok(());
    }
    lines.push(PreviewLine {
        source_kind: kind.into(),
        source_id,
        source_label: clip(source_label),
        account_id,
        currency_code: currency.to_string(),
        foreign_amount: foreign,
        carrying_amount: carrying,
        closing_rate: priced.rate,
        rate_id: priced.rate_id,
        already_booked: prior,
        gain_loss,
    });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn push_bank(
    revaluation: &Revaluation,
    op: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    input: &PostInput,
    book: &bilibi_finance_ledger::Book,
    rate_type: &str,
    booked: &store::Booked,
    rates: &mut BTreeMap<String, Option<Priced>>,
    missing: &mut BTreeSet<String>,
    refusals: &mut Vec<FieldError>,
    lines: &mut Vec<PreviewLine>,
    source_id: i64,
    source_label: &str,
    account_id: i64,
    currency: &str,
    position: &ForeignAccountPosition,
) -> Result<()> {
    let carrying = position.foreign_functional;
    let prior_amount = booked
        .get(&("bank".to_string(), source_id))
        .map_or(Decimal::ZERO, |prior| prior.amount);
    if position.foreign_net.is_zero() && carrying.is_zero() && prior_amount.is_zero() {
        return Ok(());
    }
    let Ok(prior) = crate::money_of(prior_amount, book.minor_units) else {
        refusals.push(FieldError::new(
            "base",
            "An amount is finer than the book's currency allows.",
        ));
        return Ok(());
    };
    let Some(priced) = price(
        revaluation,
        op,
        scope,
        company_id,
        input,
        book,
        rate_type,
        currency,
        rates,
        missing,
        refusals,
    )
    .await?
    else {
        return Ok(());
    };
    let Ok(revalued) = Money::convert(position.foreign_net, priced.rate, book.minor_units) else {
        refusals.push(FieldError::new(
            "base",
            "An amount is finer than the book's currency allows.",
        ));
        return Ok(());
    };
    let gain_loss = revalued - carrying - prior;
    if gain_loss.is_zero() {
        return Ok(());
    }
    lines.push(PreviewLine {
        source_kind: "bank".into(),
        source_id,
        source_label: clip(source_label),
        account_id,
        currency_code: currency.to_string(),
        foreign_amount: position.foreign_net,
        carrying_amount: carrying,
        closing_rate: priced.rate,
        rate_id: priced.rate_id,
        already_booked: prior,
        gain_loss,
    });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn price<'a>(
    revaluation: &Revaluation,
    op: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    input: &PostInput,
    book: &bilibi_finance_ledger::Book,
    rate_type: &str,
    currency: &str,
    rates: &'a mut BTreeMap<String, Option<Priced>>,
    missing: &mut BTreeSet<String>,
    refusals: &mut Vec<FieldError>,
) -> Result<Option<&'a Priced>> {
    if !rates.contains_key(currency) {
        let found = match revaluation
            .ledger
            .lookup_exchange_rate_on(
                op,
                scope,
                company_id,
                currency,
                &book.currency_code,
                rate_type,
                input.valuation_date,
                None,
            )
            .await
        {
            Ok(rate) => classify(rate, currency, refusals),
            Err(LedgerError::ExchangeRateNotFound) => {
                missing.insert(currency.to_string());
                None
            }
            Err(error) => return Err(error.into()),
        };
        rates.insert(currency.to_string(), found);
    }
    Ok(rates.get(currency).and_then(Option::as_ref))
}

fn classify(
    rate: EffectiveExchangeRate,
    currency: &str,
    refusals: &mut Vec<FieldError>,
) -> Option<Priced> {
    if rate.rate <= Decimal::ZERO {
        refusals.push(FieldError::new(
            "rate_type",
            format!("Record a rate for {currency} on or before this date."),
        ));
        return None;
    }
    Some(Priced {
        rate: rate.rate,
        rate_id: rate.rate_id,
    })
}

async fn rate_type(
    revaluation: &Revaluation,
    op: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    requested: &str,
) -> Result<std::result::Result<String, FieldError>> {
    let requested = requested.trim();
    if requested.is_empty() {
        return Ok(Err(FieldError::new(
            "rate_type",
            "Choose an exchange rate type.",
        )));
    }
    let types = revaluation
        .ledger
        .list_exchange_rate_types_on(op, scope, company_id)
        .await?;
    Ok(types
        .into_iter()
        .find(|kind| kind.active && kind.code == requested)
        .map(|kind| kind.code)
        .ok_or_else(|| FieldError::new("rate_type", "Choose an exchange rate type.")))
}

/// Day 1 of the period after the one that contains `valuation`.
fn next_period_day_one(
    years: &[bilibi_finance_ledger::FiscalYear],
    valuation: jiff::civil::Date,
) -> Option<jiff::civil::Date> {
    let period = years
        .iter()
        .flat_map(|year| year.periods.iter())
        .find(|period| period.start_date <= valuation && valuation <= period.end_date)?;
    period.end_date.tomorrow().ok()
}

fn period_message(
    years: &[bilibi_finance_ledger::FiscalYear],
    date: jiff::civil::Date,
    controlled: bool,
) -> Option<&'static str> {
    let mut covering = None;
    let mut later = false;
    for period in years.iter().flat_map(|year| year.periods.iter()) {
        if period.start_date <= date && date <= period.end_date {
            covering = Some(period);
        } else if period.start_date > date {
            later = true;
        }
    }
    match covering {
        Some(period) if period.status == PeriodStatus::Open => None,
        Some(period) if period.status == PeriodStatus::Locked => {
            Some("That date is in a locked period. Open it, or choose a date in an open period.")
        }
        Some(_) => {
            Some("That date is in a closed period. Open it, or choose a date in an open period.")
        }
        None if later => Some(BEFORE_FIRST_YEAR),
        None if controlled => Some("Open a fiscal period that covers this date."),
        None => None,
    }
}

fn clip(text: &str) -> String {
    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = text.chars().take(200).collect();
    if short.is_empty() {
        "Open balance".into()
    } else {
        short
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_weaker_book_currency_gains_on_money_owed_to_us_and_loses_on_money_we_owe() {
        let units = MinorUnits::new(2).unwrap();
        let money = |text: &str| Money::parse(text, units).unwrap();
        // USD 100 carried at 4.50 is worth 4.70 today.
        let gain_loss = |prior, asset_side| {
            let rate = Decimal::new(470, 2);
            restate(
                Decimal::from(100),
                money("450"),
                money(prior),
                rate,
                asset_side,
                units,
            )
            .unwrap()
            .gain_loss
        };
        assert_eq!(gain_loss("0", true), money("20"));
        assert_eq!(gain_loss("0", false), money("-20"));
        // Only what an earlier run has not already booked.
        assert_eq!(gain_loss("12", true), money("8"));
        assert_eq!(gain_loss("-20", false), money("0"));
    }
}
