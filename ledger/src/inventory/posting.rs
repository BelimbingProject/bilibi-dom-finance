//! Transactional GL posting of classified, summarised inventory batches.
use super::{
    classify::{
        query_summary_lines, PostingContext, SummaryLineRow, CLASSIFY_CTE, RELIEF_REDIRECTS_CTE,
        STAGED_EVENTS_CTE,
    },
    queries, InventoryPostResult, OWNER_MODULE,
};
use crate::{
    authorize,
    entries::{self, ValidEntry, ValidLine},
    entry_changes, people, Book, EntryOwner, LedgerError, LineDimensionTag, Money, Result,
    POST_ENTRIES,
};
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

const WIP_TRANSITION: &str = "
  jsonb_build_object(
    'id', e.id,
    'old', jsonb_build_object(
      'status', prior.status, 'hold_code', prior.hold_code, 'hold_message', prior.hold_message,
      'batch_id', prior.batch_id, 'inventory_batch_line_id', prior.inventory_batch_line_id,
      'counterpart_batch_line_id', prior.counterpart_batch_line_id, 'posted_at', prior.posted_at
    ),
    'new', jsonb_build_object(
      'status', e.status, 'hold_code', e.hold_code, 'hold_message', e.hold_message,
      'batch_id', e.batch_id, 'inventory_batch_line_id', e.inventory_batch_line_id,
      'counterpart_batch_line_id', e.counterpart_batch_line_id, 'posted_at', e.posted_at
    )
  ) AS transition";

fn append_wip_changes(
    changes: &mut Vec<Change>,
    transitions: Vec<Value>,
) -> bilibi_database::Result<()> {
    for mut transition in transitions {
        changes.push(Change {
            kind: "finance.ledger.wip_relief_event".into(),
            id: transition["id"].as_i64().ok_or(Error::Internal)?,
            old: transition["old"].take(),
            new: transition["new"].take(),
        });
    }
    Ok(())
}

/// Posts all ready unposted events for `(company_id, period_filter)` inside the
/// caller's `MutationTransaction`, and updates invalid events to `held`.
pub(crate) async fn post_company_on(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    period_filter: Option<&str>,
) -> Result<InventoryPostResult> {
    let tenant = scope.tenant();
    let book = crate::books::find(tx.sql(), tenant, company_id)
        .await?
        .ok_or(LedgerError::BookNotOpen)?;
    post_with_book_on(tx, scope, company_id, book, period_filter, false).await
}

/// Period-close sweep: posts every mapped ready event for `period` first
/// (requiring `POST_ENTRIES` only if mapped ready events exist), then refuses
/// with [`LedgerError::UnpostedInventoryEvents`] if any held/unmapped events
/// remain for that period.
pub(crate) async fn post_period_on(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    period: &str,
    month_label: &str,
) -> Result<InventoryPostResult> {
    let tenant = scope.tenant();
    let Some(book) = crate::books::find(tx.sql(), tenant, company_id).await? else {
        return Ok(InventoryPostResult {
            posted_batches: Vec::new(),
            posted_events: 0,
            held_events: 0,
        });
    };
    let result = post_with_book_on(tx, scope, company_id, book, Some(period), true).await?;
    if result.held_events > 0 {
        return Err(LedgerError::UnpostedInventoryEvents {
            period: period.to_owned(),
            count: result.held_events,
            month_label: month_label.to_owned(),
        });
    }
    Ok(result)
}

async fn post_with_book_on(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    book: Book,
    period_filter: Option<&str>,
    check_post_cap_when_ready: bool,
) -> Result<InventoryPostResult> {
    let tenant = scope.tenant();
    let ctx = PostingContext::load(tx.sql(), tenant, company_id, book, period_filter).await?;
    let p = ctx.params();
    let lines = query_summary_lines(tx.sql(), tenant, company_id, period_filter, &ctx, &p).await?;
    if check_post_cap_when_ready && !lines.is_empty() {
        authorize(tx.sql(), scope, company_id, POST_ENTRIES).await?;
    }

    let period_owned = period_filter.map(str::to_owned);
    let book_currency = ctx.book.currency_code.clone();
    let cc_dim_id = ctx.cc_dim_id;

    let (held_events, need_hold_update): (i64, i64) = {
        let count_sql = format!(
            "{RELIEF_REDIRECTS_CTE}, {STAGED_EVENTS_CTE}, {CLASSIFY_CTE}
             SELECT
               count(*) FILTER (WHERE classified.new_hold_code IS NOT NULL)::bigint AS total_held,
               count(*) FILTER (
                 WHERE classified.new_hold_code IS NOT NULL
                   AND (classified.orig_status IS DISTINCT FROM 'held'
                        OR classified.orig_hold_code IS DISTINCT FROM classified.new_hold_code
                        OR classified.orig_hold_message IS DISTINCT FROM classified.new_hold_message)
               )::bigint AS need_update
             FROM classified"
        );
        let row = tx
            .sql()
            .query_one(
                &count_sql,
                &[
                    &tenant,
                    &company_id,
                    &period_filter,
                    &book_currency,
                    &cc_dim_id,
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
            .await
            .map_err(Error::from)?;
        (row.get("total_held"), row.get("need_update"))
    };

    if need_hold_update > 0 {
        let p_hold = p.clone();
        let pf = period_owned.clone();
        let bc = book_currency.clone();
        tx.mutate(move |sql| {
            Box::pin(async move {
                let hold_sql = format!(
                    "{RELIEF_REDIRECTS_CTE}, {STAGED_EVENTS_CTE}, {CLASSIFY_CTE},
                     upd_inv AS (
                       UPDATE finance_ledger_inventory_events e
                       SET status = 'held',
                           hold_code = c.new_hold_code,
                           hold_message = c.new_hold_message
                       FROM classified c
                       WHERE c.source_kind = 'inventory'
                         AND e.id = c.event_id
                         AND c.new_hold_code IS NOT NULL
                         AND (e.status IS DISTINCT FROM 'held'
                              OR e.hold_code IS DISTINCT FROM c.new_hold_code
                              OR e.hold_message IS DISTINCT FROM c.new_hold_message)
                       RETURNING c.new_hold_code
                     ),
                     upd_wip AS (
                       UPDATE finance_ledger_wip_relief_events e
                       SET status = 'held',
                           hold_code = c.new_hold_code,
                           hold_message = c.new_hold_message
                       FROM classified c, finance_ledger_wip_relief_events prior
                       WHERE c.source_kind = 'wip_relief'
                         AND e.id = c.event_id AND prior.id = e.id
                         AND c.new_hold_code IS NOT NULL
                         AND (e.status IS DISTINCT FROM 'held'
                              OR e.hold_code IS DISTINCT FROM c.new_hold_code
                              OR e.hold_message IS DISTINCT FROM c.new_hold_message)
                       RETURNING {WIP_TRANSITION}
                     )
                     SELECT
                       (SELECT count(*)::bigint FROM classified WHERE new_hold_code IS NOT NULL) AS total_held,
                       ((SELECT count(*)::bigint FROM upd_inv) + (SELECT count(*)::bigint FROM upd_wip)) AS updated_held,
                       ARRAY(SELECT transition FROM upd_wip) AS wip_transitions"
                );
                let row = sql
                    .query_one(
                        &hold_sql,
                        &[
                            &tenant,
                            &company_id,
                            &pf,
                            &bc,
                            &cc_dim_id,
                            &p_hold.r0,
                            &p_hold.r1,
                            &p_hold.r2,
                            &p_hold.r3,
                            &p_hold.r4,
                            &p_hold.r5,
                            &p_hold.r6,
                            &p_hold.r7,
                            &p_hold.r8,
                            &p_hold.r9,
                            &p_hold.c0,
                            &p_hold.c1,
                            &p_hold.c2,
                            &p_hold.d0,
                            &p_hold.d1,
                        ],
                    )
                    .await
                    .map_err(Error::from)?;
                let total_held: i64 = row.get("total_held");
                let updated_held: i64 = row.get("updated_held");
                let mut changes = vec![Change {
                    kind: "finance.ledger.inventory_events_held".into(),
                    id: company_id,
                    old: Value::Null,
                    new: json!({
                        "company_id": company_id,
                        "period": pf,
                        "updated_held": updated_held,
                        "total_held": total_held,
                    }),
                }];
                append_wip_changes(&mut changes, row.get("wip_transitions"))?;
                Ok(((), changes))
            })
        })
        .await?;
    }

    if lines.is_empty() {
        return Ok(InventoryPostResult {
            posted_batches: Vec::new(),
            posted_events: 0,
            held_events,
        });
    }

    let mut grouped: BTreeMap<(String, Date), Vec<SummaryLineRow>> = BTreeMap::new();
    for line in lines {
        grouped
            .entry((line.period.clone(), line.entry_date))
            .or_default()
            .push(line);
    }

    let (actor, impersonator) = people(scope);
    let mut posted_batch_ids = Vec::with_capacity(grouped.len());
    let mut posted_events = 0_i64;

    for ((period, entry_date), group_lines) in grouped {
        let batch_event_count = group_lines.first().map_or(0, |l| l.batch_event_count);
        posted_events += batch_event_count;

        let mut total_debit = Money::ZERO;
        let mut total_credit = Money::ZERO;
        let mut valid_lines = Vec::new();
        let mut non_zero_indices = Vec::new();
        for (idx, l) in group_lines.iter().enumerate() {
            total_debit = total_debit + l.debit;
            total_credit = total_credit + l.credit;
            if !l.debit.is_zero() || !l.credit.is_zero() {
                let dims = match (cc_dim_id, l.dim_val_id) {
                    (Some(dim_id), Some(val_id)) => vec![LineDimensionTag {
                        dimension_id: dim_id,
                        value_id: val_id,
                    }],
                    _ => Vec::new(),
                };
                let desc = match &l.cost_center {
                    Some(cc) => format!(
                        "Inventory movements ({cc}, {} {})",
                        l.leg_event_count,
                        if l.leg_event_count == 1 {
                            "event"
                        } else {
                            "events"
                        }
                    ),
                    None => format!(
                        "Inventory movements ({} {})",
                        l.leg_event_count,
                        if l.leg_event_count == 1 {
                            "event"
                        } else {
                            "events"
                        }
                    ),
                };
                valid_lines.push(ValidLine {
                    account_id: l.account_id,
                    debit: l.debit,
                    credit: l.credit,
                    transaction_currency_code: book_currency.clone(),
                    exchange_rate: Decimal::ONE,
                    transaction_debit: l.debit,
                    transaction_credit: l.credit,
                    description: Some(desc),
                    dimensions: dims,
                });
                non_zero_indices.push(idx);
            }
        }

        if !valid_lines.is_empty() && total_debit != total_credit {
            return Err(LedgerError::Failed(Error::Internal));
        }

        let p_batch = p.clone();
        let bc = book_currency.clone();
        let date_str = entry_date.to_string();
        let period_str = period.clone();

        let batch_id = tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let mut changes = Vec::new();
                    let batch_id: i64 = sql
                        .query_one(
                            "SELECT nextval('finance_ledger_inventory_batches_id_seq')",
                            &[],
                        )
                        .await?
                        .get(0);

                    let mut entry_id: Option<i64> = None;
                    let mut entry_line_map: HashMap<usize, (i64, i32)> = HashMap::new();
                    if !valid_lines.is_empty() {
                        let owner = EntryOwner {
                            module: OWNER_MODULE.to_owned(),
                            record: format!("inventory_batch:{batch_id}"),
                        };
                        let valid_entry = ValidEntry::new_owned(
                            entry_date,
                            format!(
                                "Inventory accounting summary ({}, {batch_event_count} {})",
                                crate::dates::display(entry_date),
                                if batch_event_count == 1 {
                                    "event"
                                } else {
                                    "events"
                                }
                            ),
                            Some(format!("INV-{entry_date}")),
                            owner,
                            valid_lines,
                        );
                        let posted = entries::insert(
                            sql,
                            tenant,
                            company_id,
                            &bc,
                            actor,
                            impersonator,
                            &valid_entry,
                        )
                        .await?;
                        entry_id = Some(posted.entry.id);
                        for (line_pos, orig_idx) in non_zero_indices.iter().enumerate() {
                            let (entry_line_id, _) = posted.lines[line_pos];
                            let line_number = i32::try_from(line_pos + 1).unwrap_or(i32::MAX);
                            entry_line_map.insert(*orig_idx, (entry_line_id, line_number));
                        }
                        changes.extend(entry_changes(posted));
                    }

                    let status = if entry_id.is_some() {
                        "posted"
                    } else {
                        "net_zero"
                    };
                    let event_count_i32 = i32::try_from(batch_event_count).unwrap_or(i32::MAX);
                    sql.execute(
                        "INSERT INTO finance_ledger_inventory_batches (
                           id, tenant_id, company_id, period, entry_date, currency_code,
                           entry_id, status, event_count, total_debit, total_credit,
                           posted_by_user_id, posted_by_impersonator_id
                         )
                         VALUES ($1, $2, $3, $4, $5::text::date, $6, $7, $8, $9, $10, $11, $12, $13)",
                        &[
                            &batch_id,
                            &tenant,
                            &company_id,
                            &period_str,
                            &date_str,
                            &bc,
                            &entry_id,
                            &status,
                            &event_count_i32,
                            &total_debit.amount(),
                            &total_credit.amount(),
                            &actor,
                            &impersonator,
                        ],
                    )
                    .await
            .map_err(Error::from)?;
                    changes.push(Change {
                        kind: "finance.ledger.inventory_batch".into(),
                        id: batch_id,
                        old: Value::Null,
                        new: json!({
                            "company_id": company_id,
                            "period": period_str,
                            "entry_date": date_str,
                            "entry_id": entry_id,
                            "status": status,
                            "event_count": batch_event_count,
                            "total_debit": total_debit.amount().to_string(),
                            "total_credit": total_credit.amount().to_string(),
                        }),
                    });

                    let mut bl_entry_line_ids = Vec::with_capacity(group_lines.len());
                    let mut bl_line_numbers = Vec::with_capacity(group_lines.len());
                    let mut bl_account_ids = Vec::with_capacity(group_lines.len());
                    let mut bl_cost_centers = Vec::with_capacity(group_lines.len());
                    let mut bl_dim_ids = Vec::with_capacity(group_lines.len());
                    let mut bl_dim_val_ids = Vec::with_capacity(group_lines.len());
                    let mut bl_debits = Vec::with_capacity(group_lines.len());
                    let mut bl_credits = Vec::with_capacity(group_lines.len());
                    let mut bl_raw_nets = Vec::with_capacity(group_lines.len());
                    let mut bl_counts = Vec::with_capacity(group_lines.len());

                    for (idx, l) in group_lines.iter().enumerate() {
                        let (el_id, l_num) = match entry_line_map.get(&idx) {
                            Some((id, num)) => (Some(*id), Some(*num)),
                            None => (None, None),
                        };
                        let dim_id = l.dim_val_id.and(cc_dim_id);
                        bl_entry_line_ids.push(el_id);
                        bl_line_numbers.push(l_num);
                        bl_account_ids.push(l.account_id);
                        bl_cost_centers.push(l.cost_center.clone());
                        bl_dim_ids.push(dim_id);
                        bl_dim_val_ids.push(l.dim_val_id);
                        bl_debits.push(l.debit.amount());
                        bl_credits.push(l.credit.amount());
                        bl_raw_nets.push(l.raw_net_amount.clone());
                        bl_counts.push(i32::try_from(l.leg_event_count).unwrap_or(i32::MAX));
                    }

                    let inserted_lines = sql
                        .query(
                            "INSERT INTO finance_ledger_inventory_batch_lines (
                               tenant_id, company_id, batch_id, entry_id, entry_line_id,
                               line_number, account_id, cost_center, dimension_id,
                               dimension_value_id, debit, credit, raw_net_amount, event_count
                             )
                             SELECT $1, $2, $3, $4, u.el_id, u.l_num, u.acc_id, u.cc, u.d_id,
                                    u.dv_id, u.deb, u.cred, u.raw_net::numeric, u.cnt
                             FROM unnest(
                               $5::bigint[], $6::integer[], $7::bigint[], $8::text[],
                               $9::bigint[], $10::bigint[], $11::numeric[], $12::numeric[],
                               $13::text[], $14::integer[]
                             ) AS u(el_id, l_num, acc_id, cc, d_id, dv_id, deb, cred, raw_net, cnt)
                             RETURNING id, account_id, cost_center, debit::text AS debit, credit::text AS credit",
                            &[
                                &tenant,
                                &company_id,
                                &batch_id,
                                &entry_id,
                                &bl_entry_line_ids,
                                &bl_line_numbers,
                                &bl_account_ids,
                                &bl_cost_centers,
                                &bl_dim_ids,
                                &bl_dim_val_ids,
                                &bl_debits,
                                &bl_credits,
                                &bl_raw_nets,
                                &bl_counts,
                            ],
                        )
                        .await
            .map_err(Error::from)?;
                    for row in inserted_lines {
                        let line_id: i64 = row.get("id");
                        changes.push(Change {
                            kind: "finance.ledger.inventory_batch_line".into(),
                            id: line_id,
                            old: Value::Null,
                            new: json!({
                                "batch_id": batch_id,
                                "account_id": row.get::<_, i64>("account_id"),
                                "cost_center": row.get::<_, Option<String>>("cost_center"),
                                "debit": row.get::<_, String>("debit"),
                                "credit": row.get::<_, String>("credit"),
                            }),
                        });
                    }

                    let link_sql = format!(
                        "{RELIEF_REDIRECTS_CTE}, {STAGED_EVENTS_CTE}, {CLASSIFY_CTE},
                         linked AS (
                           SELECT
                             c.source_kind,
                             c.event_id,
                             inv_bl.id AS inv_line_id,
                             cp_bl.id AS cp_line_id
                           FROM classified c
                           JOIN finance_ledger_inventory_batch_lines inv_bl
                             ON inv_bl.batch_id = $21
                            AND inv_bl.account_id = c.inv_acc_id
                            AND inv_bl.cost_center IS NOT DISTINCT FROM c.norm_cc
                           JOIN finance_ledger_inventory_batch_lines cp_bl
                             ON cp_bl.batch_id = $21
                            AND cp_bl.account_id = c.cp_acc_id
                            AND cp_bl.cost_center IS NOT DISTINCT FROM c.norm_cc
                           WHERE c.new_hold_code IS NULL
                             AND c.effective_date = $22::text::date
                         ),
                         upd_inv AS (
                           UPDATE finance_ledger_inventory_events e
                           SET status = 'posted',
                               hold_code = NULL,
                               hold_message = NULL,
                               batch_id = $21,
                               inventory_batch_line_id = l.inv_line_id,
                               counterpart_batch_line_id = l.cp_line_id,
                               posted_at = clock_timestamp()
                           FROM linked l
                           WHERE l.source_kind = 'inventory' AND e.id = l.event_id
                           RETURNING e.id
                         ),
                         upd_wip AS (
                           UPDATE finance_ledger_wip_relief_events e
                           SET status = 'posted',
                               hold_code = NULL,
                               hold_message = NULL,
                               batch_id = $21,
                               inventory_batch_line_id = l.inv_line_id,
                               counterpart_batch_line_id = l.cp_line_id,
                               posted_at = clock_timestamp()
                           FROM linked l, finance_ledger_wip_relief_events prior
                           WHERE l.source_kind = 'wip_relief' AND e.id = l.event_id AND prior.id = e.id
                           RETURNING {WIP_TRANSITION}
                         )
                         SELECT ((SELECT count(*)::bigint FROM upd_inv) + (SELECT count(*)::bigint FROM upd_wip)) AS linked_count,
                                ARRAY(SELECT transition FROM upd_wip) AS wip_transitions"
                    );
                    let period_opt = Some(period_str.clone());
                    let linked_row = sql
                        .query_one(
                            &link_sql,
                            &[
                                &tenant,
                                &company_id,
                                &period_opt,
                                &bc,
                                &cc_dim_id,
                                &p_batch.r0,
                                &p_batch.r1,
                                &p_batch.r2,
                                &p_batch.r3,
                                &p_batch.r4,
                                &p_batch.r5,
                                &p_batch.r6,
                                &p_batch.r7,
                                &p_batch.r8,
                                &p_batch.r9,
                                &p_batch.c0,
                                &p_batch.c1,
                                &p_batch.c2,
                                &p_batch.d0,
                                &p_batch.d1,
                                &batch_id,
                                &date_str,
                            ],
                        )
                        .await
                        .map_err(Error::from)?;
                    let linked_count: i64 = linked_row.get("linked_count");
                    if linked_count != batch_event_count {
                        return Err(Error::Internal);
                    }

                    append_wip_changes(&mut changes, linked_row.get("wip_transitions"))?;
                    Ok((batch_id, changes))
                })
            })
            .await?;

        posted_batch_ids.push(batch_id);
    }

    let mut posted_batches = Vec::with_capacity(posted_batch_ids.len());
    for batch_id in posted_batch_ids {
        if let Some(detail) = queries::get_batch(tx.sql(), tenant, company_id, batch_id).await? {
            posted_batches.push(detail.batch);
        }
    }

    Ok(InventoryPostResult {
        posted_batches,
        posted_events,
        held_events,
    })
}
