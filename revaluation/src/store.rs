//! Private reads and the one insert of a run. Runs and lines never update.
use crate::Result;
use bilibi_database::{Change, Error};
use bilibi_finance_ledger::{MinorUnits, Money};
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::{json, Value};
use tokio_postgres::GenericClient;

#[derive(Clone, Debug, Serialize)]
pub struct Settings {
    pub id: i64,
    pub gain_account_id: i64,
    pub loss_account_id: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct RunLine {
    pub line_number: i32,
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

#[derive(Clone, Debug, Serialize)]
pub struct Run {
    pub id: i64,
    pub valuation_date: String,
    pub rate_type: String,
    pub auto_reverse: bool,
    pub reversal_date: Option<String>,
    pub currency_code: String,
    pub minor_units: MinorUnits,
    pub through_entry_number: i64,
    pub gain_account_id: i64,
    pub loss_account_id: i64,
    pub functional_gain: Money,
    pub functional_loss: Money,
    pub entry_id: i64,
    pub entry_number: i64,
    pub reversal_entry_id: Option<i64>,
    pub reversal_entry_number: Option<i64>,
    pub recorded_by_user_id: i64,
    pub recorded_by_impersonator_id: Option<i64>,
    pub recorded_at: String,
    pub lines: Vec<RunLine>,
}

pub(crate) async fn settings(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
) -> Result<Option<Settings>> {
    Ok(client
        .query_opt(
            "SELECT id, gain_account_id, loss_account_id FROM finance_revaluation_settings \
             WHERE tenant_id=$1 AND company_id=$2",
            &[&tenant, &company],
        )
        .await?
        .map(|row| Settings {
            id: row.get(0),
            gain_account_id: row.get(1),
            loss_account_id: row.get(2),
        }))
}

pub(crate) async fn save_settings(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    gain: i64,
    loss: i64,
    user: i64,
    impersonator: Option<i64>,
    previous: Option<Settings>,
) -> Result<(Settings, Change)> {
    let row = if let Some(previous) = &previous {
        client
            .query_one(
                "UPDATE finance_revaluation_settings \
                 SET gain_account_id=$4, loss_account_id=$5, updated_by_user_id=$6, \
                   updated_by_impersonator_id=$7, updated_at=clock_timestamp() AT TIME ZONE 'UTC' \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 \
                 RETURNING id, gain_account_id, loss_account_id",
                &[
                    &tenant,
                    &company,
                    &previous.id,
                    &gain,
                    &loss,
                    &user,
                    &impersonator,
                ],
            )
            .await?
    } else {
        client
            .query_one(
                "INSERT INTO finance_revaluation_settings \
                   (tenant_id, company_id, gain_account_id, loss_account_id, updated_by_user_id, \
                    updated_by_impersonator_id, updated_at) \
                 VALUES ($1,$2,$3,$4,$5,$6, clock_timestamp() AT TIME ZONE 'UTC') \
                 RETURNING id, gain_account_id, loss_account_id",
                &[&tenant, &company, &gain, &loss, &user, &impersonator],
            )
            .await?
    };
    let saved = Settings {
        id: row.get(0),
        gain_account_id: row.get(1),
        loss_account_id: row.get(2),
    };
    let saved_id = saved.id;
    let new = json!({"id": saved_id, "gain_account_id": saved.gain_account_id, "loss_account_id": saved.loss_account_id});
    let old = previous
        .map(|row| json!({"id": row.id, "gain_account_id": row.gain_account_id, "loss_account_id": row.loss_account_id}))
        .unwrap_or(Value::Null);
    Ok((
        saved,
        Change {
            kind: "finance.revaluation.settings".into(),
            id: saved_id,
            old,
            new,
        },
    ))
}

const RUN_COLUMNS: &str = "id, to_char(valuation_date,'YYYY-MM-DD'), rate_type, auto_reverse, \
    to_char(reversal_date,'YYYY-MM-DD'), currency_code, minor_units, through_entry_number, \
    gain_account_id, loss_account_id, functional_gain, functional_loss, entry_id, entry_number, \
    reversal_entry_id, reversal_entry_number, recorded_by_user_id, recorded_by_impersonator_id, \
    to_char(recorded_at,'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')";

fn run_header(row: &tokio_postgres::Row) -> Result<Run> {
    let units = MinorUnits::new(row.get::<_, i16>(6) as i64).ok_or(Error::Internal)?;
    Ok(Run {
        id: row.get(0),
        valuation_date: row.get(1),
        rate_type: row.get(2),
        auto_reverse: row.get(3),
        reversal_date: row.get(4),
        currency_code: row.get(5),
        minor_units: units,
        through_entry_number: row.get(7),
        gain_account_id: row.get(8),
        loss_account_id: row.get(9),
        functional_gain: crate::money_of(row.get(10), units)?,
        functional_loss: crate::money_of(row.get(11), units)?,
        entry_id: row.get(12),
        entry_number: row.get(13),
        reversal_entry_id: row.get(14),
        reversal_entry_number: row.get(15),
        recorded_by_user_id: row.get(16),
        recorded_by_impersonator_id: row.get(17),
        recorded_at: row.get(18),
        lines: Vec::new(),
    })
}

pub(crate) async fn list_runs(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
) -> Result<Vec<Run>> {
    let rows = client
        .query(
            &format!(
                "SELECT {RUN_COLUMNS} FROM finance_revaluation_runs \
                 WHERE tenant_id=$1 AND company_id=$2 ORDER BY valuation_date DESC, id DESC"
            ),
            &[&tenant, &company],
        )
        .await?;
    rows.iter().map(run_header).collect()
}

pub(crate) async fn run(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<Option<Run>> {
    let Some(row) = client
        .query_opt(
            &format!(
                "SELECT {RUN_COLUMNS} FROM finance_revaluation_runs \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3"
            ),
            &[&tenant, &company, &id],
        )
        .await?
    else {
        return Ok(None);
    };
    let mut run = run_header(&row)?;
    let lines = client
        .query(
            "SELECT line_number, source_kind, source_id, source_label, account_id, currency_code, \
               foreign_amount, carrying_amount, closing_rate, rate_id, already_booked, gain_loss \
             FROM finance_revaluation_run_lines WHERE run_id=$1 ORDER BY line_number",
            &[&id],
        )
        .await?;
    let units = run.minor_units;
    run.lines = lines
        .iter()
        .map(|row| -> Result<RunLine> {
            Ok(RunLine {
                line_number: row.get(0),
                source_kind: row.get(1),
                source_id: row.get(2),
                source_label: row.get(3),
                account_id: row.get(4),
                currency_code: row.get(5),
                foreign_amount: row.get(6),
                carrying_amount: crate::money_of(row.get(7), units)?,
                closing_rate: row.get(8),
                rate_id: row.get(9),
                already_booked: crate::money_of(row.get(10), units)?,
                gain_loss: crate::money_of(row.get(11), units)?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Some(run))
}

pub(crate) async fn taken(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    valuation_date: &str,
) -> Result<bool> {
    Ok(client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM finance_revaluation_runs \
             WHERE tenant_id=$1 AND company_id=$2 AND valuation_date=$3::text::date)",
            &[&tenant, &company, &valuation_date],
        )
        .await?
        .get(0))
}

/// A later run still open on `reverses_on`. `None` means this run never reverses,
/// so any later valuation date overlaps it.
pub(crate) async fn overlaps_later_run(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    valuation_date: &str,
    reverses_on: Option<&str>,
) -> Result<bool> {
    Ok(client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM finance_revaluation_runs \
             WHERE tenant_id=$1 AND company_id=$2 AND valuation_date > $3::text::date \
               AND ($4::text IS NULL OR valuation_date < $4::text::date))",
            &[&tenant, &company, &valuation_date, &reverses_on],
        )
        .await?
        .get(0))
}

/// An earlier run whose reversal is still after this valuation date.
pub(crate) async fn earlier_run_still_open(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    valuation_date: &str,
) -> Result<bool> {
    Ok(client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM finance_revaluation_runs \
             WHERE tenant_id=$1 AND company_id=$2 AND valuation_date < $3::text::date \
               AND reversal_date IS NOT NULL AND reversal_date > $3::text::date)",
            &[&tenant, &company, &valuation_date],
        )
        .await?
        .get(0))
}

pub(crate) struct Prior {
    pub amount: Decimal,
    pub label: String,
    pub account_id: i64,
    pub currency: String,
    pub rate: Decimal,
    pub rate_id: Option<i64>,
}

pub(crate) type Booked = std::collections::BTreeMap<(String, i64), Prior>;

pub(crate) async fn already_booked(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    as_of: &str,
) -> Result<Booked> {
    let rows = client
        .query(
            "SELECT DISTINCT ON (l.source_kind, l.source_id) l.source_kind, l.source_id, \
              sum(l.gain_loss) OVER (PARTITION BY l.source_kind, l.source_id), \
              l.source_label, l.account_id, l.currency_code, l.closing_rate, l.rate_id \
             FROM finance_revaluation_run_lines l \
             JOIN finance_revaluation_runs r ON r.id = l.run_id \
             WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.valuation_date <= $3::text::date \
               AND (r.reversal_date IS NULL OR r.reversal_date > $3::text::date) \
             ORDER BY l.source_kind, l.source_id, r.valuation_date DESC",
            &[&tenant, &company, &as_of],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| {
            (
                (row.get(0), row.get(1)),
                Prior {
                    amount: row.get(2),
                    label: row.get(3),
                    account_id: row.get(4),
                    currency: row.get(5),
                    rate: row.get(6),
                    rate_id: row.get(7),
                },
            )
        })
        .collect())
}

pub(crate) struct NewRun {
    pub id: i64,
    pub tenant: i64,
    pub company: i64,
    pub valuation_date: String,
    pub rate_type: String,
    pub auto_reverse: bool,
    pub reversal_date: Option<String>,
    pub currency_code: String,
    pub minor_units: i16,
    pub through_entry_number: i64,
    pub gain_account_id: i64,
    pub loss_account_id: i64,
    pub functional_gain: Decimal,
    pub functional_loss: Decimal,
    pub entry_id: i64,
    pub entry_number: i64,
    pub reversal_entry_id: Option<i64>,
    pub reversal_entry_number: Option<i64>,
    pub user: i64,
    pub impersonator: Option<i64>,
    pub lines: Vec<NewLine>,
}

pub(crate) struct NewLine {
    pub line_number: i32,
    pub source_kind: String,
    pub source_id: i64,
    pub source_label: String,
    pub account_id: i64,
    pub currency_code: String,
    pub foreign_amount: Decimal,
    pub carrying_amount: Decimal,
    pub closing_rate: Decimal,
    pub rate_id: Option<i64>,
    pub already_booked: Decimal,
    pub gain_loss: Decimal,
}

pub(crate) async fn reserve(client: &(impl GenericClient + Sync)) -> Result<i64> {
    Ok(client
        .query_one("SELECT nextval('finance_revaluation_runs_id_seq')", &[])
        .await?
        .get(0))
}

pub(crate) async fn insert(
    client: &(impl GenericClient + Sync),
    run: &NewRun,
) -> Result<Vec<Change>> {
    if let Err(error) = client
        .execute(
            "INSERT INTO finance_revaluation_runs (id, tenant_id, company_id, valuation_date, rate_type, \
               auto_reverse, reversal_date, currency_code, minor_units, through_entry_number, \
               gain_account_id, loss_account_id, functional_gain, functional_loss, entry_id, entry_number, \
               reversal_entry_id, reversal_entry_number, recorded_by_user_id, recorded_by_impersonator_id, recorded_at) \
             VALUES ($1,$2,$3,$4::text::date,$5,$6,$7::text::date,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20, \
               clock_timestamp() AT TIME ZONE 'UTC')",
            &[
                &run.id, &run.tenant, &run.company, &run.valuation_date, &run.rate_type, &run.auto_reverse,
                &run.reversal_date, &run.currency_code, &run.minor_units, &run.through_entry_number,
                &run.gain_account_id, &run.loss_account_id, &run.functional_gain, &run.functional_loss,
                &run.entry_id, &run.entry_number, &run.reversal_entry_id, &run.reversal_entry_number,
                &run.user, &run.impersonator,
            ],
        )
        .await
    {
        if error.code().is_some_and(|code| code.code() == "23505") {
            return Err(crate::invalid(
                "valuation_date",
                "A revaluation is already posted for this date.",
            ));
        }
        return Err(error.into());
    }
    let mut changes = vec![Change {
        kind: "finance.revaluation.run".into(),
        id: run.id,
        old: Value::Null,
        new: json!({"id": run.id, "valuation_date": run.valuation_date, "entry_id": run.entry_id}),
    }];
    for line in &run.lines {
        let id: i64 = client
            .query_one(
                "INSERT INTO finance_revaluation_run_lines (tenant_id, company_id, run_id, line_number, \
                   source_kind, source_id, source_label, account_id, currency_code, foreign_amount, \
                   carrying_amount, closing_rate, rate_id, already_booked, gain_loss) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15) RETURNING id",
                &[
                    &run.tenant, &run.company, &run.id, &line.line_number, &line.source_kind, &line.source_id,
                    &line.source_label, &line.account_id, &line.currency_code, &line.foreign_amount,
                    &line.carrying_amount, &line.closing_rate, &line.rate_id, &line.already_booked, &line.gain_loss,
                ],
            )
            .await?
            .get(0);
        changes.push(Change {
            kind: "finance.revaluation.run_line".into(),
            id,
            old: Value::Null,
            new: json!({"id": id, "run_id": run.id, "source_kind": line.source_kind, "source_id": line.source_id}),
        });
    }
    Ok(changes)
}
