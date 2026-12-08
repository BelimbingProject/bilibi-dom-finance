use super::types::*;
use super::*;

pub(super) const RETURN_COLUMNS: &str = "r.id,r.return_number,r.tax_type,r.registration_id,r.period_start::text,r.period_end::text,r.due_date::text,r.amends_return_id,r.reason,r.opened_by_user_id,r.opened_by_impersonator_id";
pub(super) const EVENT_COLUMNS: &str = "id,event_number,return_id,action,reason,version::bigint,through_entry_number,through_mapping_number,through_adjustment_number,currency_code,minor_units::integer,tax_payable::text,recorded_by_user_id,recorded_by_impersonator_id";
pub(super) const ADJUSTMENT_COLUMNS: &str = "id,adjustment_number,return_id,action,withdraws_adjustment_id,copied_from_adjustment_id,box,taxable_amount::text,tax_amount::text,description,reference,recorded_by_user_id,recorded_by_impersonator_id";

pub(super) fn amount(text: Option<&str>) -> bilibi_database::Result<Option<Decimal>> {
    text.map(store::decimal).transpose()
}

pub(super) fn event_row(r: &tokio_postgres::Row) -> bilibi_database::Result<(i64, ReturnEvent)> {
    Ok((
        r.get(2),
        ReturnEvent {
            id: r.get(0),
            event_number: r.get(1),
            action: r.get(3),
            reason: r.get(4),
            version: r.get(5),
            through_entry_number: r.get(6),
            through_mapping_number: r.get(7),
            through_adjustment_number: r.get(8),
            currency_code: r.get(9),
            minor_units: r
                .get::<_, Option<i32>>(10)
                .map(u8::try_from)
                .transpose()
                .map_err(|_| Error::Invalid)?,
            tax_payable: amount(r.get(11))?,
            recorded_by_user_id: r.get(12),
            recorded_by_impersonator_id: r.get(13),
            recorded_at: r.get(14),
        },
    ))
}

pub(super) fn adjustment_row(r: &tokio_postgres::Row) -> bilibi_database::Result<Adjustment> {
    Ok(Adjustment {
        id: r.get(0),
        adjustment_number: r.get(1),
        return_id: r.get(2),
        action: r.get(3),
        withdraws_adjustment_id: r.get(4),
        copied_from_adjustment_id: r.get(5),
        box_key: r.get(6),
        taxable_amount: amount(r.get(7))?,
        tax_amount: amount(r.get(8))?,
        description: r.get(9),
        reference: r.get(10),
        recorded_by_user_id: r.get(11),
        recorded_by_impersonator_id: r.get(12),
        recorded_at: r.get(13),
    })
}

/// The company's returns matching `filter` (on `r`), each with its events,
/// ordered by id.
pub(crate) async fn read_returns(
    c: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    filter: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> bilibi_database::Result<Vec<TaxReturn>> {
    let sql = format!(
        "SELECT {RETURN_COLUMNS},{} FROM finance_sst_returns r WHERE r.tenant_id=$1 AND r.company_id=$2 {filter}",
        store::stamp("r.opened_at")
    );
    let mut all: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = vec![&tenant, &company];
    all.extend_from_slice(params);
    let rows = c.query(&sql, &all).await?;
    let ids: Vec<i64> = rows.iter().map(|r| r.get(0)).collect();
    let mut events: HashMap<i64, Vec<ReturnEvent>> = HashMap::new();
    let sql = format!(
        "SELECT {EVENT_COLUMNS},{} FROM finance_sst_return_events WHERE tenant_id=$1 AND company_id=$2 AND return_id=ANY($3) ORDER BY event_number",
        store::stamp("recorded_at")
    );
    for r in c.query(&sql, &[&tenant, &company, &ids]).await? {
        let (return_id, event) = event_row(&r)?;
        events.entry(return_id).or_default().push(event);
    }
    let superseded = superseded(c, tenant, company).await?;
    rows.iter()
        .map(|r| {
            let id: i64 = r.get(0);
            let events = events.remove(&id).unwrap_or_default();
            let finalised = events.iter().find(|e| e.action == "finalised").cloned();
            let status = if finalised.is_some() {
                ReturnStatus::Finalised
            } else if events.iter().any(|e| e.action == "discarded") {
                ReturnStatus::Discarded
            } else {
                ReturnStatus::Open
            };
            Ok(TaxReturn {
                id,
                return_number: r.get(1),
                tax_type: r.get::<_, &str>(2).parse().map_err(|_| Error::Invalid)?,
                registration_id: r.get(3),
                period_start: store::date(r.get(4))?,
                period_end: store::date(r.get(5))?,
                due_date: store::date(r.get(6))?,
                amends_return_id: r.get(7),
                reason: r.get(8),
                opened_by_user_id: r.get(9),
                opened_by_impersonator_id: r.get(10),
                opened_at: r.get(11),
                status,
                version: finalised.as_ref().and_then(|e| e.version),
                tax_payable: finalised.as_ref().and_then(|e| e.tax_payable),
                currency_code: finalised.as_ref().and_then(|e| e.currency_code.clone()),
                minor_units: finalised.as_ref().and_then(|e| e.minor_units),
                superseded_by_return_id: superseded.get(&id).copied(),
                events,
            })
        })
        .collect()
}

/// `{amended return id => the finalised return that amends it}`.
pub(super) async fn superseded(
    c: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
) -> bilibi_database::Result<HashMap<i64, i64>> {
    Ok(c
        .query(
            "SELECT r.amends_return_id,r.id FROM finance_sst_returns r JOIN finance_sst_return_events e ON e.return_id=r.id AND e.company_id=r.company_id AND e.action='finalised' WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.amends_return_id IS NOT NULL",
            &[&tenant, &company],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

/// One return with its events and adjustment rows, or `None`.
pub(crate) async fn fetch(
    c: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    id: i64,
) -> bilibi_database::Result<Option<Loaded>> {
    let Some(tax_return) = read_returns(c, tenant, company, "AND r.id=$3", &[&id])
        .await?
        .pop()
    else {
        return Ok(None);
    };
    let sql = format!(
        "SELECT {ADJUSTMENT_COLUMNS},{} FROM finance_sst_return_adjustments WHERE tenant_id=$1 AND company_id=$2 AND return_id=$3 ORDER BY adjustment_number",
        store::stamp("recorded_at")
    );
    let adjustments = c
        .query(&sql, &[&tenant, &company, &id])
        .await?
        .iter()
        .map(adjustment_row)
        .collect::<bilibi_database::Result<_>>()?;
    Ok(Some(Loaded {
        tax_return,
        adjustments,
    }))
}

pub(super) async fn fetch_adjustment(
    c: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    id: i64,
) -> bilibi_database::Result<Option<Adjustment>> {
    let sql = format!(
        "SELECT {ADJUSTMENT_COLUMNS},{} FROM finance_sst_return_adjustments WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
        store::stamp("recorded_at")
    );
    c.query_opt(&sql, &[&tenant, &company, &id])
        .await?
        .as_ref()
        .map(adjustment_row)
        .transpose()
}

/// The return with `id`, or `ReturnNotFound`.
pub(super) async fn load(
    c: &(impl GenericClient + Sync),
    s: &Scope,
    company: i64,
    id: i64,
) -> Result<Loaded> {
    if id <= 0 {
        return Err(SstError::ReturnNotFound);
    }
    fetch(c, s.tenant(), company, id)
        .await?
        .ok_or(SstError::ReturnNotFound)
}

/// A finalised return's stored figures, in the form's order.
pub(super) async fn snapshot(
    c: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    loaded: &Loaded,
    registration: Option<&Registration>,
) -> Result<Figures> {
    let event = loaded.finalised().ok_or(SstError::ReturnNotFinalised)?;
    let id = loaded.tax_return.id;
    let params: [&(dyn tokio_postgres::types::ToSql + Sync); 3] = [&tenant, &company, &id];
    let stored: HashMap<String, (Option<Decimal>, Option<Decimal>)> = c
        .query("SELECT box,taxable_amount::text,tax_amount::text FROM finance_sst_return_boxes WHERE tenant_id=$1 AND company_id=$2 AND return_id=$3", &params)
        .await?
        .iter()
        .map(|r| Ok((r.get(0), (amount(r.get(1))?, amount(r.get(2))?))))
        .collect::<bilibi_database::Result<_>>()?;
    let sources = c
        .query("SELECT line_number,source,document_kind,measure,prior_period,tax_code_id,tax_code,rate::text,account_id,box,mapping_number,document_count,taxable_amount::text,tax_amount::text FROM finance_sst_return_sources WHERE tenant_id=$1 AND company_id=$2 AND return_id=$3 ORDER BY line_number", &params)
        .await?
        .iter()
        .map(|r| {
            Ok(SourceRow {
                line_number: r.get(0),
                source: r.get::<_, &str>(1).parse().map_err(|_| Error::Invalid)?,
                document_kind: r.get(2),
                measure: r.get(3),
                prior_period: r.get(4),
                tax_code_id: r.get(5),
                tax_code: r.get(6),
                rate: store::decimal(r.get(7))?,
                account_id: r.get(8),
                box_key: r.get(9),
                mapping_number: r.get(10),
                document_count: i64::from(r.get::<_, i32>(11)),
                taxable_amount: store::decimal(r.get(12))?,
                tax_amount: store::decimal(r.get(13))?,
                rate_mismatch: false,
            })
        })
        .collect::<bilibi_database::Result<_>>()?;
    let accounts = c
        .query("SELECT line_number,account_id,account_code,account_name,ledger_debits::text,ledger_credits::text,document_debits::text,document_credits::text,difference::text FROM finance_sst_return_accounts WHERE tenant_id=$1 AND company_id=$2 AND return_id=$3 ORDER BY line_number", &params)
        .await?
        .iter()
        .map(|r| {
            Ok(AccountReconciliation {
                line_number: r.get(0),
                account_id: r.get(1),
                account_code: r.get(2),
                account_name: r.get(3),
                ledger_debits: store::decimal(r.get(4))?,
                ledger_credits: store::decimal(r.get(5))?,
                document_debits: store::decimal(r.get(6))?,
                document_credits: store::decimal(r.get(7))?,
                difference: store::decimal(r.get(8))?,
            })
        })
        .collect::<bilibi_database::Result<_>>()?;
    let tax_type = loaded.tax_return.tax_type;
    Ok(Figures {
        tax_type,
        period_start: loaded.tax_return.period_start,
        period_end: loaded.tax_return.period_end,
        service_tax_basis: registration
            .filter(|_| tax_type == TaxType::ServiceTax)
            .map(|r| r.service_tax_basis.clone()),
        currency_code: event.currency_code.clone().unwrap_or_default(),
        minor_units: event.minor_units.unwrap_or_default(),
        through_entry_number: event.through_entry_number.unwrap_or_default(),
        through_mapping_number: event.through_mapping_number.unwrap_or_default(),
        through_adjustment_number: event.through_adjustment_number,
        boxes: form::boxes(tax_type)
            .iter()
            .map(|b| {
                let (taxable_amount, tax_amount) = stored.get(b.key).cloned().unwrap_or_default();
                BoxFigure {
                    key: b.key,
                    item: b.item,
                    part: b.part,
                    kind: b.kind,
                    label: b.label,
                    rate: b.rate(),
                    taxable_amount,
                    tax_amount,
                }
            })
            .collect(),
        tax_payable: event.tax_payable.unwrap_or_default(),
        sources,
        unmapped: Vec::new(),
        rate_mismatches: Vec::new(),
        accounts,
    })
}

/// Each box of `now` whose figures differ from `before`'s.
pub(super) fn box_differences(now: &[BoxFigure], before: &[BoxFigure]) -> Vec<BoxChange> {
    let difference = |now: Option<Decimal>, before: Option<Decimal>| match (now, before) {
        (None, None) => None,
        (now, before) => Some(now.unwrap_or_default() - before.unwrap_or_default()),
    };
    now.iter()
        .filter_map(|b| {
            let old = before.iter().find(|o| o.key == b.key)?;
            let taxable = difference(b.taxable_amount, old.taxable_amount);
            let tax = difference(b.tax_amount, old.tax_amount);
            let zero = |d: Option<Decimal>| d.is_none_or(|d| d.is_zero());
            (!(zero(taxable) && zero(tax))).then_some(BoxChange {
                key: b.key,
                item: b.item,
                label: b.label,
                taxable_amount: b.taxable_amount,
                tax_amount: b.tax_amount,
                taxable_change: taxable,
                tax_change: tax,
            })
        })
        .collect()
}

pub(super) fn adjustment_views(adjustments: &[Adjustment]) -> Vec<ReturnAdjustment> {
    let withdrawn: HashMap<i64, &Adjustment> = adjustments
        .iter()
        .filter(|a| a.action == "withdrawn")
        .filter_map(|a| Some((a.withdraws_adjustment_id?, a)))
        .collect();
    adjustments
        .iter()
        .filter(|a| a.action == "added")
        .map(|a| {
            let withdrawal = withdrawn.get(&a.id).map(|w| Withdrawal {
                id: w.id,
                adjustment_number: w.adjustment_number,
                description: w.description.clone(),
                recorded_by_user_id: w.recorded_by_user_id,
                recorded_by_impersonator_id: w.recorded_by_impersonator_id,
                recorded_at: w.recorded_at.clone(),
            });
            ReturnAdjustment {
                id: a.id,
                adjustment_number: a.adjustment_number,
                box_key: a.box_key.clone().unwrap_or_default(),
                taxable_amount: a.taxable_amount.unwrap_or_default(),
                tax_amount: a.tax_amount.unwrap_or_default(),
                description: a.description.clone(),
                reference: a.reference.clone(),
                copied_from_adjustment_id: a.copied_from_adjustment_id,
                recorded_by_user_id: a.recorded_by_user_id,
                recorded_by_impersonator_id: a.recorded_by_impersonator_id,
                recorded_at: a.recorded_at.clone(),
                standing: withdrawal.is_none(),
                withdrawal,
            }
        })
        .collect()
}

/// Whether two readings carry the same amounts in every box, source row and
/// account figure.
pub(super) fn same_amounts(a: &Figures, b: &Figures) -> bool {
    let boxes = |f: &Figures| {
        f.boxes
            .iter()
            .map(|b| (b.key, b.taxable_amount, b.tax_amount))
            .collect::<Vec<_>>()
    };
    let sources = |f: &Figures| {
        f.sources
            .iter()
            .map(|r| {
                (
                    r.source,
                    r.document_kind.clone(),
                    r.measure.clone(),
                    r.tax_code_id,
                    r.box_key.clone(),
                    r.document_count,
                    r.taxable_amount,
                    r.tax_amount,
                )
            })
            .collect::<Vec<_>>()
    };
    let accounts = |f: &Figures| {
        f.accounts
            .iter()
            .map(|r| {
                (
                    r.account_id,
                    r.ledger_debits,
                    r.ledger_credits,
                    r.document_debits,
                    r.document_credits,
                    r.difference,
                )
            })
            .collect::<Vec<_>>()
    };
    boxes(a) == boxes(b) && sources(a) == sources(b) && accounts(a) == accounts(b)
}

/// The column is numeric(20, 4): sixteen digits before the point.
pub(super) const AMOUNT_LIMIT: Decimal = Decimal::from_parts(0x6FC1_0000, 0x0023_86F2, 0, false, 0);

/// One adjustment amount as written: blank or left out is zero when the box
/// does not take the column, and missing otherwise.
pub(super) fn adjustment_amount(
    field: &'static str,
    text: Option<&str>,
    taken: bool,
    minor_units: u32,
    errors: &mut Vec<FieldError>,
) -> Option<Decimal> {
    let Some(text) = bilibi_ui::params::blank_to_none(text) else {
        if taken {
            errors.push(FieldError::new(field, "can't be blank"));
            return None;
        }
        return Some(Decimal::ZERO);
    };
    let Ok(amount) = Decimal::from_str_exact(&text) else {
        errors.push(FieldError::new(field, "is invalid"));
        return None;
    };
    let message = if !taken && !amount.is_zero() {
        "is not a column of this box".to_owned()
    } else if amount.is_sign_negative() && !amount.is_zero() {
        "must not be negative".to_owned()
    } else if amount >= AMOUNT_LIMIT {
        "is too large".to_owned()
    } else if amount.round_dp(minor_units) != amount {
        format!("has more than {minor_units} decimal places")
    } else {
        return Some(amount);
    };
    errors.push(FieldError::new(field, message));
    None
}

pub(super) fn length(
    field: &'static str,
    text: Option<&str>,
    max: usize,
    errors: &mut Vec<FieldError>,
) {
    if text.is_some_and(|t| t.chars().count() > max) {
        errors.push(FieldError::new(
            field,
            format!("should be at most {max} character(s)"),
        ));
    }
}
