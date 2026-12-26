//! Rule compilation, set-based SQL classification, and dry-run summarisation
//! for staged Factory inventory cost events.
use super::{
    mappings, HeldSummary, InventoryAccountRole, InventoryCounterpartRole, InventoryMapping,
    InventoryPostPreview, PlannedInventoryBatch, PlannedInventoryLine, UnmappedRolePair,
};
use crate::{
    accounts, dimensions, periods, Account, AccountType, Book, LedgerError, Money, Result,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::Error;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use std::collections::BTreeMap;

pub(super) struct RoleRule {
    pub account_role: String,
    pub counterpart_role: String,
    pub inv_account_id: i64,
    pub cp_account_id: i64,
    pub accounts_valid: bool,
    pub accounts_err: String,
    pub inv_attach_cc: bool,
    pub cp_attach_cc: bool,
    pub no_cc_err: Option<String>,
    pub has_cc_err: Option<String>,
}

pub(super) struct PostingContext {
    pub book: Book,
    pub accounts: BTreeMap<i64, Account>,
    pub cc_dim_id: Option<i64>,
    pub cc_values: Vec<(String, i64, String)>,
    pub rules: Vec<RoleRule>,
    pub bad_dates: Vec<(String, String)>,
}

#[derive(Clone)]
pub(super) struct OwnedRuleParams {
    pub r0: Vec<String>,
    pub r1: Vec<String>,
    pub r2: Vec<i64>,
    pub r3: Vec<i64>,
    pub r4: Vec<bool>,
    pub r5: Vec<String>,
    pub r6: Vec<bool>,
    pub r7: Vec<bool>,
    pub r8: Vec<Option<String>>,
    pub r9: Vec<Option<String>>,
    pub c0: Vec<String>,
    pub c1: Vec<i64>,
    pub c2: Vec<String>,
    pub d0: Vec<String>,
    pub d1: Vec<String>,
}

impl PostingContext {
    pub(super) async fn load(
        client: &dyn OperationClient,
        tenant: i64,
        company_id: i64,
        book: Book,
        period_filter: Option<&str>,
    ) -> Result<Self> {
        let all_accounts = accounts::list(client, tenant, company_id).await?;
        let accounts: BTreeMap<i64, Account> =
            all_accounts.into_iter().map(|a| (a.id, a)).collect();
        let mappings: Vec<InventoryMapping> = mappings::list(client, tenant, company_id).await?;
        let dims = dimensions::list_dimensions(client, tenant, company_id, false).await?;
        let dim_rules = dimensions::list_rules(client, tenant, company_id, None).await?;
        let cc_dim = dims
            .iter()
            .find(|d| d.is_active && d.code == "cost_center")
            .cloned();
        let cc_dim_id = cc_dim.as_ref().map(|d| d.id);
        let cc_values = if let Some(dim_id) = cc_dim_id {
            dimensions::list_values(client, tenant, company_id, dim_id, true)
                .await?
                .into_iter()
                .map(|v| (v.code.to_ascii_lowercase(), v.id, v.code))
                .collect()
        } else {
            Vec::new()
        };

        let mut rules = Vec::with_capacity(mappings.len());
        for m in &mappings {
            let inv = accounts.get(&m.inventory_account_id);
            let cp = accounts.get(&m.counterpart_account_id);
            let (accounts_valid, accounts_err) = match (inv, cp) {
                (Some(ia), _) if !ia.active => (
                    false,
                    format!("Mapped inventory account {} is inactive.", ia.code),
                ),
                (Some(ia), _) if ia.is_group => (
                    false,
                    format!("Mapped inventory account {} is an account group.", ia.code),
                ),
                (Some(ia), _) if ia.account_type != AccountType::Asset => (
                    false,
                    format!(
                        "Mapped inventory account {} is not an asset account.",
                        ia.code
                    ),
                ),
                (_, Some(ca)) if !ca.active => (
                    false,
                    format!("Mapped counterpart account {} is inactive.", ca.code),
                ),
                (_, Some(ca)) if ca.is_group => (
                    false,
                    format!(
                        "Mapped counterpart account {} is an account group.",
                        ca.code
                    ),
                ),
                (None, _) | (_, None) => (
                    false,
                    "Mapped ledger account is missing from this company.".to_owned(),
                ),
                (Some(_), Some(_)) => (true, String::new()),
            };

            let (inv_attach_cc, cp_attach_cc, no_cc_err, has_cc_err) = if let (Some(ia), Some(ca)) =
                (inv, cp)
            {
                let inv_reqs = dimensions::evaluate_account_rules(
                    &dims,
                    &dim_rules,
                    &ia.code,
                    ia.account_type,
                );
                let cp_reqs = dimensions::evaluate_account_rules(
                    &dims,
                    &dim_rules,
                    &ca.code,
                    ca.account_type,
                );
                let is_forbidden = |reqs: &[crate::AccountDimensionRequirement]| {
                    cc_dim_id.is_some_and(|did| {
                        reqs.iter().any(|r| {
                            r.dimension_id == did
                                && r.requirement == crate::DimensionRequirement::Forbidden
                        })
                    })
                };
                let required_other = |reqs: &[crate::AccountDimensionRequirement],
                                      acc: &Account| {
                    reqs.iter()
                        .find(|r| {
                            Some(r.dimension_id) != cc_dim_id
                                && r.requirement == crate::DimensionRequirement::Required
                        })
                        .map(|r| {
                            format!(
                                "Analytical dimension {} is required for account {}.",
                                r.dimension_code, acc.code
                            )
                        })
                };
                let required_cc = |reqs: &[crate::AccountDimensionRequirement], acc: &Account| {
                    cc_dim_id.and_then(|did| {
                        reqs.iter()
                            .find(|r| {
                                r.dimension_id == did
                                    && r.requirement == crate::DimensionRequirement::Required
                            })
                            .map(|_| {
                                format!(
                                    "Cost center analytical dimension is required for account {}.",
                                    acc.code
                                )
                            })
                    })
                };
                let other_err =
                    required_other(&inv_reqs, ia).or_else(|| required_other(&cp_reqs, ca));
                let cc_req_err = required_cc(&inv_reqs, ia).or_else(|| required_cc(&cp_reqs, ca));
                let no_cc_err = other_err.clone().or(cc_req_err);
                (
                    !is_forbidden(&inv_reqs),
                    !is_forbidden(&cp_reqs),
                    no_cc_err,
                    other_err,
                )
            } else {
                (false, false, None, None)
            };

            rules.push(RoleRule {
                account_role: m.account_role.as_str().to_owned(),
                counterpart_role: m.counterpart_role.as_str().to_owned(),
                inv_account_id: m.inventory_account_id,
                cp_account_id: m.counterpart_account_id,
                accounts_valid,
                accounts_err,
                inv_attach_cc,
                cp_attach_cc,
                no_cc_err,
                has_cc_err,
            });
        }

        let date_rows = client
            .query(
                &format!(
                    "{RELIEF_REDIRECTS_CTE}, {STAGED_EVENTS_CTE}
                     SELECT DISTINCT effective_date::text AS dt FROM staged_events"
                ),
                &[&tenant, &company_id, &period_filter],
            )
            .await?;
        let mut bad_dates = Vec::new();
        for row in date_rows {
            let dt_str: String = row.get("dt");
            let date: Date = dt_str
                .parse()
                .map_err(|_| LedgerError::Failed(Error::Internal))?;
            if let Some(msg) = periods::date_refusal(client, tenant, company_id, date).await? {
                bad_dates.push((dt_str, format!("Entry date {msg}.")));
            }
        }

        Ok(Self {
            book,
            accounts,
            cc_dim_id,
            cc_values,
            rules,
            bad_dates,
        })
    }

    pub(super) fn params(&self) -> OwnedRuleParams {
        OwnedRuleParams {
            r0: self.rules.iter().map(|r| r.account_role.clone()).collect(),
            r1: self
                .rules
                .iter()
                .map(|r| r.counterpart_role.clone())
                .collect(),
            r2: self.rules.iter().map(|r| r.inv_account_id).collect(),
            r3: self.rules.iter().map(|r| r.cp_account_id).collect(),
            r4: self.rules.iter().map(|r| r.accounts_valid).collect(),
            r5: self.rules.iter().map(|r| r.accounts_err.clone()).collect(),
            r6: self.rules.iter().map(|r| r.inv_attach_cc).collect(),
            r7: self.rules.iter().map(|r| r.cp_attach_cc).collect(),
            r8: self.rules.iter().map(|r| r.no_cc_err.clone()).collect(),
            r9: self.rules.iter().map(|r| r.has_cc_err.clone()).collect(),
            c0: self.cc_values.iter().map(|(l, _, _)| l.clone()).collect(),
            c1: self.cc_values.iter().map(|(_, id, _)| *id).collect(),
            c2: self.cc_values.iter().map(|(_, _, c)| c.clone()).collect(),
            d0: self.bad_dates.iter().map(|(d, _)| d.clone()).collect(),
            d1: self.bad_dates.iter().map(|(_, m)| m.clone()).collect(),
        }
    }
}

pub(super) const RELIEF_REDIRECTS_CTE: &str = "
WITH company_periods AS (
  SELECT start_date, end_date, finance_ledger_period_status(id) AS status
  FROM finance_ledger_periods
  WHERE tenant_id = $1 AND company_id = $2
),
period_destinations AS (
  SELECT start_date, end_date, status,
    min(start_date) FILTER (WHERE status = 'open') OVER (
      ORDER BY start_date ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING
    ) AS redirect_date
  FROM company_periods
),
relief_redirects AS (
  SELECT start_date, end_date, redirect_date
  FROM period_destinations
  WHERE status = 'locked' AND redirect_date IS NOT NULL
)";

pub(super) const STAGED_EVENTS_CTE: &str = "
staged_events AS (
  SELECT
    'inventory'::text AS source_kind,
    id,
    period,
    effective_date,
    account_role,
    counterpart_role,
    amount,
    currency_code,
    cost_center,
    status,
    hold_code,
    hold_message
  FROM finance_ledger_inventory_events
  WHERE tenant_id = $1 AND company_id = $2
    AND status IN ('pending', 'held')
    AND ($3::text IS NULL OR period = $3)
  UNION ALL
  SELECT
    'wip_relief'::text AS source_kind,
    id,
    COALESCE(to_char(r.redirect_date, 'YYYY-MM'), w.period) AS period,
    COALESCE(r.redirect_date, w.effective_date) AS effective_date,
    account_role,
    counterpart_role,
    amount,
    currency_code,
    cost_center,
    status,
    hold_code,
    hold_message
  FROM finance_ledger_wip_relief_events w
  LEFT JOIN relief_redirects r ON w.effective_date BETWEEN r.start_date AND r.end_date
  WHERE w.tenant_id = $1 AND w.company_id = $2
    AND status IN ('pending', 'held')
    AND ($3::text IS NULL OR COALESCE(to_char(r.redirect_date, 'YYYY-MM'), w.period) = $3)
)";

/// Shared classification CTE classifying all `status IN ('pending', 'held')`
/// events for `(tenant, company_id, period_filter)`.
pub(super) const CLASSIFY_CTE: &str = "
rules AS (
  SELECT * FROM unnest(
    $6::text[], $7::text[], $8::bigint[], $9::bigint[], $10::boolean[],
    $11::text[], $12::boolean[], $13::boolean[], $14::text[], $15::text[]
  ) AS r(account_role, counterpart_role, inv_acc_id, cp_acc_id, accounts_valid,
         accounts_err, inv_attach_cc, cp_attach_cc, no_cc_err, has_cc_err)
),
cc_vals AS (
  SELECT * FROM unnest($16::text[], $17::bigint[], $18::text[]) AS c(lower_code, value_id, canon_code)
),
bad_dates AS (
  SELECT * FROM unnest($19::text[], $20::text[]) AS b(dt, msg)
),
classified AS (
  SELECT
    e.source_kind,
    e.id AS event_id,
    e.period,
    e.effective_date,
    e.account_role,
    e.counterpart_role,
    e.amount,
    e.status AS orig_status,
    e.hold_code AS orig_hold_code,
    e.hold_message AS orig_hold_message,
    r.inv_acc_id,
    r.cp_acc_id,
    cv.canon_code AS norm_cc,
    CASE WHEN r.inv_attach_cc THEN cv.value_id ELSE NULL END AS inv_dim_val_id,
    CASE WHEN r.cp_attach_cc THEN cv.value_id ELSE NULL END AS cp_dim_val_id,
    CASE
      WHEN e.currency_code <> $4 THEN 'currency_mismatch'
      WHEN r.account_role IS NULL THEN 'unmapped_roles'
      WHEN NOT r.accounts_valid THEN 'account_inactive'
      WHEN e.cost_center IS NOT NULL AND btrim(e.cost_center) <> ''
           AND ($5::bigint IS NULL OR cv.value_id IS NULL) THEN 'unmapped_cost_center'
      WHEN (e.cost_center IS NULL OR btrim(e.cost_center) = '')
           AND r.no_cc_err IS NOT NULL THEN 'dimension_rule_refused'
      WHEN e.cost_center IS NOT NULL AND btrim(e.cost_center) <> ''
           AND r.has_cc_err IS NOT NULL THEN 'dimension_rule_refused'
      WHEN bd.dt IS NOT NULL THEN 'period_closed'
      ELSE NULL
    END AS new_hold_code,
    CASE
      WHEN e.currency_code <> $4
        THEN format('Currency %s does not match book currency %s.', e.currency_code, $4)
      WHEN r.account_role IS NULL
        THEN format('No account mapping for %s / %s.', e.account_role, e.counterpart_role)
      WHEN NOT r.accounts_valid
        THEN r.accounts_err
      WHEN e.cost_center IS NOT NULL AND btrim(e.cost_center) <> '' AND $5::bigint IS NULL
        THEN format('Cost center %s has no active cost_center analytical dimension.', btrim(e.cost_center))
      WHEN e.cost_center IS NOT NULL AND btrim(e.cost_center) <> '' AND cv.value_id IS NULL
        THEN format('Cost center %s has no active value in the cost_center dimension.', btrim(e.cost_center))
      WHEN (e.cost_center IS NULL OR btrim(e.cost_center) = '') AND r.no_cc_err IS NOT NULL
        THEN r.no_cc_err
      WHEN e.cost_center IS NOT NULL AND btrim(e.cost_center) <> '' AND r.has_cc_err IS NOT NULL
        THEN r.has_cc_err
      WHEN bd.dt IS NOT NULL
        THEN bd.msg
      ELSE NULL
    END AS new_hold_message
  FROM staged_events e
  LEFT JOIN rules r
    ON r.account_role = e.account_role AND r.counterpart_role = e.counterpart_role
  LEFT JOIN cc_vals cv
    ON e.cost_center IS NOT NULL AND btrim(e.cost_center) <> ''
   AND cv.lower_code = lower(btrim(e.cost_center))
  LEFT JOIN bad_dates bd
    ON bd.dt = e.effective_date::text
)";

const SUMMARISE_LINES_SQL: &str = "
ready AS (
  SELECT * FROM classified WHERE new_hold_code IS NULL
),
batch_counts AS (
  SELECT period, effective_date, count(*)::bigint AS batch_event_count
  FROM ready
  GROUP BY period, effective_date
),
pairs AS (
  SELECT
    period,
    effective_date,
    inv_acc_id,
    cp_acc_id,
    norm_cc,
    inv_dim_val_id,
    cp_dim_val_id,
    round(sum(amount), $21::integer) AS pair_net,
    sum(amount) AS raw_sum,
    count(*)::bigint AS pair_events
  FROM ready
  GROUP BY period, effective_date, inv_acc_id, cp_acc_id, norm_cc, inv_dim_val_id, cp_dim_val_id
),
legs AS (
  SELECT period, effective_date, inv_acc_id AS account_id, norm_cc, inv_dim_val_id AS dim_val_id,
         pair_net AS signed_net, raw_sum AS raw_signed, pair_events
  FROM pairs
  UNION ALL
  SELECT period, effective_date, cp_acc_id AS account_id, norm_cc, cp_dim_val_id AS dim_val_id,
         -pair_net AS signed_net, -raw_sum AS raw_signed,
         CASE WHEN cp_acc_id = inv_acc_id THEN 0::bigint ELSE pair_events END AS pair_events
  FROM pairs
),
line_agg AS (
  SELECT
    l.period,
    l.effective_date,
    l.account_id,
    l.norm_cc,
    l.dim_val_id,
    sum(l.signed_net) AS net_amount,
    sum(l.raw_signed) AS raw_net_amount,
    sum(l.pair_events)::bigint AS leg_event_count
  FROM legs l
  GROUP BY l.period, l.effective_date, l.account_id, l.norm_cc, l.dim_val_id
)
SELECT
  la.period,
  la.effective_date::text AS entry_date,
  bc.batch_event_count,
  la.account_id,
  la.norm_cc,
  la.dim_val_id,
  CASE WHEN la.net_amount > 0 THEN la.net_amount ELSE 0::numeric(20,4) END AS debit,
  CASE WHEN la.net_amount < 0 THEN -la.net_amount ELSE 0::numeric(20,4) END AS credit,
  la.raw_net_amount::text AS raw_net_amount,
  la.leg_event_count
FROM line_agg la
JOIN batch_counts bc
  ON bc.period = la.period AND bc.effective_date = la.effective_date
ORDER BY la.period, la.effective_date, la.account_id, la.norm_cc NULLS FIRST
";

pub(super) struct SummaryLineRow {
    pub period: String,
    pub entry_date: Date,
    pub batch_event_count: i64,
    pub account_id: i64,
    pub cost_center: Option<String>,
    pub dim_val_id: Option<i64>,
    pub debit: Money,
    pub credit: Money,
    pub raw_net_amount: String,
    pub leg_event_count: i64,
}

pub(super) async fn query_summary_lines(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    period_filter: Option<&str>,
    ctx: &PostingContext,
    p: &OwnedRuleParams,
) -> Result<Vec<SummaryLineRow>> {
    let units = i32::from(ctx.book.minor_units.get());
    let sql = format!(
        "{RELIEF_REDIRECTS_CTE}, {STAGED_EVENTS_CTE}, {CLASSIFY_CTE}, {SUMMARISE_LINES_SQL}"
    );
    let rows = client
        .query(
            &sql,
            &[
                &tenant,
                &company_id,
                &period_filter,
                &ctx.book.currency_code,
                &ctx.cc_dim_id,
                &p.r0,
                &p.r1,
                &p.r2,
                &p.r3,
                &p.r4,
                &p.r5,
                &p.r6,
                &p.r7,
                &p.r8,
                &p.r9,
                &p.c0,
                &p.c1,
                &p.c2,
                &p.d0,
                &p.d1,
                &units,
            ],
        )
        .await?;
    rows.into_iter()
        .map(|row| {
            let entry_date: Date = row
                .get::<_, String>("entry_date")
                .parse()
                .map_err(|_| LedgerError::Failed(Error::Internal))?;
            Ok(SummaryLineRow {
                period: row.get("period"),
                entry_date,
                batch_event_count: row.get("batch_event_count"),
                account_id: row.get("account_id"),
                cost_center: row.get("norm_cc"),
                dim_val_id: row.get("dim_val_id"),
                debit: Money::stored(row.get::<_, Decimal>("debit")),
                credit: Money::stored(row.get::<_, Decimal>("credit")),
                raw_net_amount: row.get("raw_net_amount"),
                leg_event_count: row.get("leg_event_count"),
            })
        })
        .collect()
}

/// Read-only dry-run preview for `period_filter` (or all open/ready periods).
pub(crate) async fn preview_company_on(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    period_filter: Option<&str>,
) -> Result<InventoryPostPreview> {
    let tenant = scope.tenant();
    let book = crate::books::find(client, tenant, company_id)
        .await?
        .ok_or(LedgerError::BookNotOpen)?;
    let ctx = PostingContext::load(client, tenant, company_id, book, period_filter).await?;
    let p = ctx.params();

    let held_sql = format!(
        "{RELIEF_REDIRECTS_CTE}, {STAGED_EVENTS_CTE}, {CLASSIFY_CTE}
         SELECT new_hold_code, min(new_hold_message) AS msg, count(*)::bigint AS cnt
         FROM classified
         WHERE new_hold_code IS NOT NULL
         GROUP BY new_hold_code
         ORDER BY cnt DESC, new_hold_code ASC"
    );
    let held_rows = client
        .query(
            &held_sql,
            &[
                &tenant,
                &company_id,
                &period_filter,
                &ctx.book.currency_code,
                &ctx.cc_dim_id,
                &p.r0,
                &p.r1,
                &p.r2,
                &p.r3,
                &p.r4,
                &p.r5,
                &p.r6,
                &p.r7,
                &p.r8,
                &p.r9,
                &p.c0,
                &p.c1,
                &p.c2,
                &p.d0,
                &p.d1,
            ],
        )
        .await?;
    let mut held_count = 0_i64;
    let held_groups: Vec<HeldSummary> = held_rows
        .into_iter()
        .map(|row| {
            let count: i64 = row.get("cnt");
            held_count += count;
            HeldSummary {
                hold_code: row.get("new_hold_code"),
                hold_message: row.get("msg"),
                count,
            }
        })
        .collect();

    let unmapped_sql = format!(
        "{RELIEF_REDIRECTS_CTE}, {STAGED_EVENTS_CTE}, {CLASSIFY_CTE}
         SELECT account_role, counterpart_role, count(*)::bigint AS cnt
         FROM classified
         WHERE new_hold_code = 'unmapped_roles'
         GROUP BY account_role, counterpart_role
         ORDER BY account_role, counterpart_role"
    );
    let unmapped_rows = client
        .query(
            &unmapped_sql,
            &[
                &tenant,
                &company_id,
                &period_filter,
                &ctx.book.currency_code,
                &ctx.cc_dim_id,
                &p.r0,
                &p.r1,
                &p.r2,
                &p.r3,
                &p.r4,
                &p.r5,
                &p.r6,
                &p.r7,
                &p.r8,
                &p.r9,
                &p.c0,
                &p.c1,
                &p.c2,
                &p.d0,
                &p.d1,
            ],
        )
        .await?;
    let mut unmapped_pairs = Vec::with_capacity(unmapped_rows.len());
    for row in unmapped_rows {
        unmapped_pairs.push(UnmappedRolePair {
            account_role: InventoryAccountRole::parse(row.get("account_role"))
                .ok_or(LedgerError::Failed(Error::Internal))?,
            counterpart_role: InventoryCounterpartRole::parse(row.get("counterpart_role"))
                .ok_or(LedgerError::Failed(Error::Internal))?,
            count: row.get("cnt"),
        });
    }

    let lines = query_summary_lines(client, tenant, company_id, period_filter, &ctx, &p).await?;
    let mut grouped: BTreeMap<(String, Date), Vec<SummaryLineRow>> = BTreeMap::new();
    for line in lines {
        grouped
            .entry((line.period.clone(), line.entry_date))
            .or_default()
            .push(line);
    }

    let mut to_post_count = 0_i64;
    let mut batches = Vec::with_capacity(grouped.len());
    for ((period, entry_date), group_lines) in grouped {
        let event_count = group_lines.first().map_or(0, |l| l.batch_event_count);
        to_post_count += event_count;
        let mut total_debit = Money::ZERO;
        let mut total_credit = Money::ZERO;
        let mut planned_lines = Vec::new();
        for l in group_lines {
            total_debit = total_debit + l.debit;
            total_credit = total_credit + l.credit;
            let acc = ctx.accounts.get(&l.account_id);
            planned_lines.push(PlannedInventoryLine {
                account_id: l.account_id,
                account_code: acc.map_or_else(String::new, |a| a.code.clone()),
                account_name: acc.map_or_else(String::new, |a| a.name.clone()),
                cost_center: l.cost_center,
                dimension_id: l.dim_val_id.and(ctx.cc_dim_id),
                dimension_value_id: l.dim_val_id,
                debit: l.debit,
                credit: l.credit,
                raw_net_amount: l.raw_net_amount,
                event_count: l.leg_event_count,
            });
        }
        let net_zero = total_debit.is_zero() && total_credit.is_zero();
        batches.push(PlannedInventoryBatch {
            period,
            entry_date,
            event_count,
            total_debit,
            total_credit,
            net_zero,
            lines: planned_lines,
        });
    }

    Ok(InventoryPostPreview {
        candidate_count: to_post_count + held_count,
        to_post_count,
        held_count,
        batches,
        held_groups,
        unmapped_pairs,
    })
}

/// Dry-run preview for a single `YYYY-MM` period during period/year close.
pub(crate) async fn preview_period_on(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    period: &str,
) -> Result<InventoryPostPreview> {
    preview_company_on(client, scope, company_id, Some(period)).await
}
