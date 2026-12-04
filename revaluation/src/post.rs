//! Post one revaluation run and, when asked, its reversal on day 1 of the next period.
use crate::{MODULE, Result, Revaluation, RevaluationError, preview::PreviewLine, settings, store};
use bilibi_database::MutationTransaction;
use bilibi_finance_ledger::{
    EntryOwner, FieldError, Money, NewEntry, NewLine as EntryLine, PostOptions, Reversal, dates,
};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use std::collections::BTreeMap;

/// What a preview and a post share. The rate type is a code the company keeps.
#[derive(Clone, Debug)]
pub struct PostInput {
    pub valuation_date: Date,
    pub rate_type: String,
    pub auto_reverse: bool,
}

pub(crate) async fn post(
    revaluation: &Revaluation,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    input: &PostInput,
) -> Result<store::Run> {
    settings::company_lock(tx.sql(), scope, company_id).await?;
    let preview = crate::preview::prepare(revaluation, tx.sql(), scope, company_id, input).await?;
    post_prepared(revaluation, tx, scope, company_id, input, &preview).await
}

/// Posts `preview` as already read under the company lock. The caller does not read again.
pub(crate) async fn post_prepared(
    revaluation: &Revaluation,
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    input: &PostInput,
    preview: &crate::preview::Preview,
) -> Result<store::Run> {
    if !preview.postable {
        return Err(RevaluationError::Invalid(refused(preview)));
    }
    let settings = store::settings(tx.sql(), scope.tenant(), company_id)
        .await?
        .ok_or_else(|| {
            crate::invalid(
                "base",
                "Record the unrealized gain and loss accounts first.",
            )
        })?;
    let id = store::reserve(tx.sql()).await?;
    let owner = EntryOwner {
        module: MODULE.into(),
        record: format!("run:{id}"),
    };
    let when = dates::display(input.valuation_date);
    let entry = revaluation
        .ledger
        .post_entry_in(
            tx,
            scope,
            company_id,
            &NewEntry {
                entry_date: input.valuation_date,
                description: format!("Unrealized foreign currency revaluation {when}"),
                reference: None,
                lines: entry_lines(preview, settings.gain_account_id, settings.loss_account_id)?,
            },
            &PostOptions {
                owner: Some(owner.clone()),
                ..PostOptions::default()
            },
        )
        .await?;
    let reversal = if input.auto_reverse {
        let date = preview
            .reversal_date
            .as_deref()
            .and_then(crate::parse_date)
            .ok_or_else(|| crate::invalid("auto_reverse", crate::preview::NEXT_PERIOD))?;
        Some(
            revaluation
                .ledger
                .reverse_owned_entry(
                    tx,
                    scope,
                    company_id,
                    entry.id,
                    &owner,
                    &Reversal {
                        entry_date: date,
                        description: format!(
                            "Reverse unrealized foreign currency revaluation {when}"
                        ),
                        reference: None,
                    },
                )
                .await?,
        )
    } else {
        None
    };
    let recorded = store::NewRun {
        id,
        tenant: scope.tenant(),
        company: company_id,
        valuation_date: input.valuation_date.to_string(),
        rate_type: preview.rate_type.clone(),
        auto_reverse: input.auto_reverse,
        reversal_date: reversal.as_ref().map(|entry| entry.entry_date.to_string()),
        currency_code: preview.currency_code.clone(),
        minor_units: i16::from(preview.minor_units.get()),
        through_entry_number: preview.through_entry_number,
        gain_account_id: settings.gain_account_id,
        loss_account_id: settings.loss_account_id,
        functional_gain: preview.functional_gain.amount(),
        functional_loss: preview.functional_loss.amount(),
        entry_id: entry.id,
        entry_number: entry.entry_number,
        reversal_entry_id: reversal.as_ref().map(|entry| entry.id),
        reversal_entry_number: reversal.as_ref().map(|entry| entry.entry_number),
        user: scope.user(),
        impersonator: scope.impersonator().map(|actor| actor.user()),
        lines: preview
            .lines
            .iter()
            .enumerate()
            .map(|(index, line)| stored_line(index, line))
            .collect(),
    };
    let changes = store::insert(tx.sql(), &recorded).await?;
    for change in changes {
        tx.record(change).await?;
    }
    store::run(tx.sql(), scope.tenant(), company_id, id)
        .await?
        .ok_or(RevaluationError::NotFound)
}

fn stored_line(index: usize, line: &PreviewLine) -> store::NewLine {
    store::NewLine {
        line_number: (index + 1) as i32,
        source_kind: line.source_kind.clone(),
        source_id: line.source_id,
        source_label: line.source_label.clone(),
        account_id: line.account_id,
        currency_code: line.currency_code.clone(),
        foreign_amount: line.foreign_amount,
        carrying_amount: line.carrying_amount.amount(),
        closing_rate: line.closing_rate,
        rate_id: line.rate_id,
        already_booked: line.already_booked.amount(),
        gain_loss: line.gain_loss.amount(),
    }
}

fn entry_lines(preview: &crate::preview::Preview, gain: i64, loss: i64) -> Result<Vec<EntryLine>> {
    let mut nets: BTreeMap<i64, Money> = BTreeMap::new();
    for line in &preview.lines {
        let net = nets.entry(line.account_id).or_insert(Money::ZERO);
        *net = *net + line.gain_loss;
    }
    let mut lines = Vec::new();
    for (account_id, net) in nets {
        if net.is_zero() {
            continue;
        }
        lines.push(if net.is_positive() {
            EntryLine::debit(account_id, net)
        } else {
            EntryLine::credit(account_id, net.abs())
        });
    }
    if preview.functional_loss.is_positive() {
        lines.push(EntryLine::debit(loss, preview.functional_loss));
    }
    if preview.functional_gain.is_positive() {
        lines.push(EntryLine::credit(gain, preview.functional_gain));
    }
    if lines.len() < 2 {
        return Err(crate::invalid(
            "base",
            "Nothing is open in a foreign currency on this date.",
        ));
    }
    let debit: Decimal = lines.iter().map(|line| line.debit.amount()).sum();
    let credit: Decimal = lines.iter().map(|line| line.credit.amount()).sum();
    if debit != credit {
        return Err(RevaluationError::InvalidOption);
    }
    Ok(lines)
}

pub(crate) fn refused(preview: &crate::preview::Preview) -> Vec<FieldError> {
    let mut fields = preview.refusals.clone();
    for code in &preview.missing_rates {
        fields.push(FieldError::new(
            "rate_type",
            format!("Record a rate for {code} on or before this date."),
        ));
    }
    if fields.is_empty() {
        fields.push(FieldError::new(
            "valuation_date",
            "Nothing is open in a foreign currency on this date.",
        ));
    }
    fields
}
