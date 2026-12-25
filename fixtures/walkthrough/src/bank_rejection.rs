//! "Rejected by the bank" on one payment of an exported batch, for
//! `payment-batches`: what it releases, what it refuses, and what happens when
//! it meets a bank confirmation file, before, after and at the same time.
use crate::{
    payment_batches::{
        post_supplier_bill, raw_refusal, submit_and_approve_payment, Browser, Outcome,
    },
    COMPANY,
};
use bilibi_agent_api::plans::{PlannedOperation, Plans};
use bilibi_database::Db;
use bilibi_finance_ledger::MinorUnits;
use bilibi_finance_payables::{
    BatchConfirmationInput, NewPaymentBatch, Payables, PayablesError, Payment, PaymentBatch,
    GENERIC_CSV_FORMAT,
};
use bilibi_tenancy::Scope;
use jiff::civil::date;
use serde_json::json;
use std::{sync::Arc, time::Instant};

const REJECT: &str = "finance.payables.payment_batch.reject_payment";
const UNDO: &str = "finance.payables.payment_batch.undo_rejection";
const RACES: usize = 8;

pub struct RejectionContext<'a, 'b> {
    pub pool: &'a bilibi_database_pool::Pool,
    pub plans: &'a Plans,
    pub browser: &'a Browser<'b>,
    pub live: &'a Scope,
    pub payables: &'a Arc<Payables>,
    pub manager: &'a Scope,
    pub admin: &'a Scope,
    pub viewer: &'a Scope,
    pub cash: i64,
    pub expense: i64,
    pub vendors: [i64; 2],
    pub units: MinorUnits,
}

fn file(rows: &[(i32, &str)]) -> BatchConfirmationInput {
    let mut csv = "line_number,status,bank_reference\r\n".to_owned();
    for (line, status) in rows {
        csv.push_str(&format!("{line},{status},BNK-{line}\r\n"));
    }
    BatchConfirmationInput {
        file_name: "bank-return.csv".into(),
        content_type: Some("text/csv".into()),
        bytes: csv.into_bytes(),
    }
}

fn statuses(batch: &PaymentBatch) -> Vec<&str> {
    batch.items.iter().map(|i| i.status.as_str()).collect()
}

async fn exported(
    db: &mut Db,
    ctx: &RejectionContext<'_, '_>,
    name: &str,
    count: usize,
) -> Outcome<(PaymentBatch, Vec<Payment>)> {
    let mut payments = Vec::new();
    for n in 1..=count {
        let vendor = ctx.vendors[n % 2];
        let amount = format!("{}.50", 200 + n);
        let bill = post_supplier_bill(
            db,
            ctx.payables,
            ctx.manager,
            ctx.admin,
            vendor,
            ctx.expense,
            ctx.units,
            &format!("{name}-{n}"),
            &amount,
        )
        .await?;
        let (_, payment) = submit_and_approve_payment(
            db,
            ctx.payables,
            ctx.manager,
            ctx.admin,
            vendor,
            bill.id,
            ctx.cash,
            ctx.units,
            &amount,
            &format!("PAY-{name}-{n}"),
        )
        .await?;
        payments.push(payment);
    }
    let batch = create(db, ctx, name, payments.iter().map(|p| p.id).collect()).await?;
    assert!(matches!(
        ctx.payables
            .reject_batch_payment(db, ctx.admin, COMPANY, batch.id, payments[0].id, "Closed")
            .await,
        Err(PayablesError::PaymentBatchNotExportedYet)
    ));
    let batch = ctx
        .payables
        .export_payment_batch(db, ctx.admin, COMPANY, batch.id)
        .await?;
    Ok((batch, payments))
}

async fn create(
    db: &mut Db,
    ctx: &RejectionContext<'_, '_>,
    name: &str,
    payment_ids: Vec<i64>,
) -> Outcome<PaymentBatch> {
    Ok(ctx
        .payables
        .create_payment_batch(
            db,
            ctx.admin,
            COMPANY,
            &NewPaymentBatch {
                payment_date: date(2026, 11, 20),
                paid_from_account_id: ctx.cash,
                format_key: GENERIC_CSV_FORMAT.into(),
                payment_ids,
                reference: Some(name.into()),
                description: None,
            },
        )
        .await?)
}

fn why(result: Result<PaymentBatch, PayablesError>) -> Outcome<String> {
    match result {
        Err(PayablesError::Invalid(fields)) => Ok(fields[0].message.clone()),
        Err(other) => Ok(other.to_string()),
        Ok(_) => Err("the write was not refused".into()),
    }
}

async fn verify_undo(db: &mut Db, ctx: &RejectionContext<'_, '_>) -> Outcome<()> {
    let payables = ctx.payables;
    let (batch, payments) = exported(db, ctx, "UNDO", 2).await?;
    let (first, second) = (payments[0].id, payments[1].id);
    let reject = |id| (batch.id, id);

    // Undo, then the bank's file that says it paid the line imports.
    let (batch_id, payment_id) = reject(first);
    payables
        .reject_batch_payment(db, ctx.admin, COMPANY, batch_id, payment_id, "Wrong line")
        .await?;
    assert!(why(payables
        .confirm_payment_batch(db, ctx.admin, COMPANY, batch_id, &file(&[(1, "accepted")]))
        .await)?
    .contains("Undo rejection"));
    assert!(matches!(
        payables
            .undo_batch_rejection(db, ctx.viewer, COMPANY, batch_id, first)
            .await,
        Err(PayablesError::Unauthorized)
    ));
    let op = vec![PlannedOperation {
        key: UNDO.into(),
        input: json!({"batch_id": batch_id, "payment_id": first, "company_id": COMPANY}),
    }];
    assert_eq!(
        ctx.plans.preview(db, ctx.browser, &op).await?["valid"],
        true
    );
    ctx.plans.commit(db, ctx.live, ctx.browser, &op).await?;
    let open = payables
        .get_payment_batch(db, ctx.viewer, COMPANY, batch_id)
        .await?;
    assert_eq!(statuses(&open), ["exported", "exported"]);
    assert_eq!((open.accepted_count, open.rejected_count), (None, None));
    assert_eq!(open.items[0].rejected_by_user_id, None);
    assert_eq!(open.items[0].confirmation_detail, None);
    let audited: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_audit_mutations \
             WHERE auditable_type='finance.payables.payment_batch_item' AND auditable_id=$1 \
               AND old_values::text LIKE '%Wrong line%'",
            &[&open.items[0].id.to_string()],
        )
        .await?
        .get(0);
    assert_eq!(audited, 1);
    assert!(matches!(
        payables
            .undo_batch_rejection(db, ctx.admin, COMPANY, batch_id, first)
            .await,
        Err(PayablesError::PaymentNotRejected)
    ));
    payables
        .confirm_payment_batch(db, ctx.admin, COMPANY, batch_id, &file(&[(1, "accepted")]))
        .await?;

    // The last line marked by hand confirms the batch; undo opens it again,
    // and the line can be rejected again.
    let closed = payables
        .reject_batch_payment(db, ctx.admin, COMPANY, batch_id, second, "Closed")
        .await?;
    assert_eq!(closed.status, "confirmed");
    assert!(matches!(
        payables
            .confirm_payment_batch(db, ctx.admin, COMPANY, batch_id, &file(&[(2, "accepted")]))
            .await,
        Err(PayablesError::PaymentBatchConfirmedByHand)
    ));
    let open = payables
        .undo_batch_rejection(db, ctx.admin, COMPANY, batch_id, second)
        .await?;
    assert_eq!(open.status, "exported");
    assert_eq!(open.confirmed_at, None);
    assert_eq!(
        (open.accepted_count, open.rejected_count),
        (Some(1), Some(0))
    );
    payables
        .reject_batch_payment(db, ctx.admin, COMPANY, batch_id, second, "Closed again")
        .await?;

    // A newer draft batch blocks the undo until it is cancelled.
    let draft = create(db, ctx, "UNDO-AGAIN", vec![second]).await?;
    assert!(why(payables
        .undo_batch_rejection(db, ctx.admin, COMPANY, batch_id, second)
        .await)?
    .contains("Cancel that batch first"));
    assert!(why(payables
        .confirm_payment_batch(db, ctx.admin, COMPANY, batch_id, &file(&[(2, "accepted")]))
        .await)?
    .contains("Undo rejection"));
    payables
        .cancel_payment_batch(db, ctx.admin, COMPANY, draft.id, "Marked by mistake")
        .await?;
    payables
        .undo_batch_rejection(db, ctx.admin, COMPANY, batch_id, second)
        .await?;

    // A bank file's own rejection stays, and so does one whose payment was
    // reversed.
    let (settled, others) = exported(db, ctx, "UNDO-FILE", 2).await?;
    payables
        .confirm_payment_batch(
            db,
            ctx.admin,
            COMPANY,
            settled.id,
            &file(&[(1, "rejected")]),
        )
        .await?;
    assert!(matches!(
        payables
            .undo_batch_rejection(db, ctx.admin, COMPANY, settled.id, others[0].id)
            .await,
        Err(PayablesError::RejectionFromBankFile)
    ));
    payables
        .reject_batch_payment(db, ctx.admin, COMPANY, settled.id, others[1].id, "Closed")
        .await?;
    payables
        .reverse_payment(
            db,
            ctx.admin,
            COMPANY,
            others[1].id,
            date(2026, 11, 25),
            None,
        )
        .await?;
    assert!(why(payables
        .undo_batch_rejection(db, ctx.admin, COMPANY, settled.id, others[1].id)
        .await)?
    .contains("has been reversed"));
    println!("PASS: undo reopens a hand rejection, and is refused for a file's, a newer batch's and a reversed payment's");

    // Paid by cheque after the bank rejected it: the undo would put it back
    // into the file, so it is refused, by PostgreSQL too.
    let (bounced, paid) = exported(db, ctx, "UNDO-PAID", 1).await?;
    let marked = payables
        .reject_batch_payment(db, ctx.admin, COMPANY, bounced.id, paid[0].id, "Closed")
        .await?;
    let item = &marked.items[0];
    payables
        .set_payment_already_paid(db, ctx.admin, COMPANY, item.request_id, true)
        .await?;
    assert!(why(payables
        .undo_batch_rejection(db, ctx.admin, COMPANY, bounced.id, paid[0].id)
        .await)?
    .contains("already paid outside a payment file"));
    raw_refusal(
        db.get().await?,
        "undo an already paid line",
        &format!(
            "BEGIN; UPDATE finance_payables_payment_batch_items SET status='exported' WHERE id={}; COMMIT;",
            item.id
        ),
        "already paid outside a payment file",
    )
    .await?;
    println!("PASS: a rejected payment since paid outside the file cannot be undone into it");

    // Undo and a new batch for the same payment at once: one of them wins.
    let (race, racing) = exported(db, ctx, "UNDO-RACE", RACES).await?;
    for payment in &racing {
        payables
            .reject_batch_payment(db, ctx.admin, COMPANY, race.id, payment.id, "Bounced")
            .await?;
    }
    for (n, payment) in racing.iter().enumerate() {
        let (batch_id, payment_id) = (race.id, payment.id);
        let undo = tokio::spawn({
            let (mut db, payables, admin) =
                (ctx.pool.open(), Arc::clone(payables), ctx.admin.clone());
            async move {
                payables
                    .undo_batch_rejection(&mut db, &admin, COMPANY, batch_id, payment_id)
                    .await
            }
        });
        let batched = tokio::spawn({
            let (mut db, payables, manager) =
                (ctx.pool.open(), Arc::clone(payables), ctx.manager.clone());
            let input = NewPaymentBatch {
                payment_date: date(2026, 11, 20),
                paid_from_account_id: ctx.cash,
                format_key: GENERIC_CSV_FORMAT.into(),
                payment_ids: vec![payment_id],
                reference: Some(format!("UNDO-RACE-{n}")),
                description: None,
            };
            async move {
                payables
                    .create_payment_batch(&mut db, &manager, COMPANY, &input)
                    .await
            }
        });
        let (undo, batched) = (undo.await?, batched.await?);
        assert!(
            undo.is_ok() != batched.is_ok(),
            "undo {:?}, batch {:?}",
            undo.err(),
            batched.err()
        );
    }
    println!("PASS: an undo and a new batch never both take one payment");
    Ok(())
}

/// Returns an exported batch left waiting for the bank, for `--serve`.
pub async fn verify_bank_rejection(db: &mut Db, ctx: RejectionContext<'_, '_>) -> Outcome<i64> {
    let payables = ctx.payables;
    let (batch, payments) = exported(db, &ctx, "REJ", 4).await?;
    let [first, second, third, _] = payments.as_slice() else {
        return Err("four payments".into());
    };
    assert!(matches!(
        payables
            .reject_batch_payment(db, ctx.viewer, COMPANY, batch.id, first.id, "Closed")
            .await,
        Err(PayablesError::Unauthorized)
    ));
    for (payment, reason) in [(first.id, "  "), (i64::MAX, "Closed")] {
        assert!(matches!(
            payables
                .reject_batch_payment(db, ctx.admin, COMPANY, batch.id, payment, reason)
                .await,
            Err(PayablesError::Invalid(_))
        ));
    }

    // The AI operation: same contract the page's dialog submits.
    let op = |payment_id: i64| {
        vec![PlannedOperation {
            key: REJECT.into(),
            input: json!({"batch_id": batch.id, "payment_id": payment_id, "company_id": COMPANY,
                "reason": "Beneficiary account closed"}),
        }]
    };
    assert_eq!(
        ctx.plans.preview(db, ctx.browser, &op(first.id)).await?["valid"],
        true
    );
    ctx.plans
        .commit(db, ctx.live, ctx.browser, &op(first.id))
        .await?;
    let after = payables
        .get_payment_batch(db, ctx.viewer, COMPANY, batch.id)
        .await?;
    assert_eq!(after.status, "exported");
    assert_eq!(
        statuses(&after),
        ["rejected", "exported", "exported", "exported"]
    );
    assert_eq!(
        (after.accepted_count, after.rejected_count),
        (Some(0), Some(1))
    );
    assert_eq!(
        after.items[0].confirmation_detail.as_deref(),
        Some("Beneficiary account closed")
    );
    assert_eq!(after.items[0].rejected_by_user_id, Some(ctx.admin.user()));
    assert!(after.confirmations.is_empty() && after.confirmation.is_none());
    assert!(matches!(
        payables
            .cancel_payment_batch(db, ctx.admin, COMPANY, batch.id, "Too late")
            .await,
        Err(PayablesError::PaymentBatchPartiallyConfirmed)
    ));
    assert!(matches!(
        payables
            .reject_batch_payment(db, ctx.admin, COMPANY, batch.id, first.id, "Again")
            .await,
        Err(PayablesError::PaymentRejectedByBank)
    ));
    let audited: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_audit_mutations \
             WHERE (auditable_type='finance.payables.payment_batch_item' AND auditable_id=$1 \
                    AND new_values::text LIKE '%Beneficiary account closed%') \
                OR (auditable_type='finance.payables.payment_batch_confirmation' \
                    AND new_values->>'rejected_item_id'=$1)",
            &[&after.items[0].id.to_string()],
        )
        .await?
        .get(0);
    assert_eq!(audited, 2);

    // Released: the same payment joins a new batch, and the old line stays.
    let again = create(db, &ctx, "REJ-AGAIN", vec![first.id]).await?;
    assert_eq!(statuses(&again), ["pending"]);
    println!("PASS: rejected by the bank releases one payment, audited, and it joins a new batch");

    // The bank's file arrives later. One that says it paid the rejected line
    // is refused; one that agrees settles the lines it names, and the line it
    // leaves out still waits.
    let refused = payables
        .confirm_payment_batch(
            db,
            ctx.admin,
            COMPANY,
            batch.id,
            &file(&[(1, "accepted"), (2, "accepted")]),
        )
        .await;
    let Err(PayablesError::Invalid(why)) = refused else {
        return Err("a file paying a rejected line was accepted".into());
    };
    println!("refused: {}", why[0].message);
    assert!(matches!(
        payables
            .confirm_payment_batch(db, ctx.admin, COMPANY, batch.id, &file(&[(1, "rejected")]))
            .await,
        Err(PayablesError::Invalid(_))
    ));
    let settled = payables
        .confirm_payment_batch(
            db,
            ctx.admin,
            COMPANY,
            batch.id,
            &file(&[(1, "rejected"), (2, "accepted")]),
        )
        .await?;
    assert_eq!(
        statuses(&settled),
        ["rejected", "accepted", "exported", "exported"]
    );
    assert_eq!(settled.confirmations.len(), 1);
    assert_eq!(settled.confirmations[0].rejected_count, 0);
    assert!(matches!(
        payables
            .reject_batch_payment(db, ctx.admin, COMPANY, batch.id, second.id, "Stale page")
            .await,
        Err(PayablesError::PaymentAcceptedByBank)
    ));
    assert_eq!(
        ctx.plans.preview(db, ctx.browser, &op(second.id)).await?["valid"],
        false
    );
    {
        let c = db.get().await?;
        raw_refusal(
            c,
            "reject an accepted line",
            &format!(
                "BEGIN; INSERT INTO finance_payables_payment_batch_confirmations(tenant_id,company_id,batch_id,format_key,accepted_count,rejected_count,imported_by_user_id,rejected_item_id) VALUES(1,{COMPANY},{},'generic_csv',0,1,4,{}); COMMIT;",
                batch.id, settled.items[1].id
            ),
            "is not waiting for the bank",
        )
        .await?;
        raw_refusal(
            c,
            "confirmation without a file",
            &format!(
                "BEGIN; INSERT INTO finance_payables_payment_batch_confirmations(tenant_id,company_id,batch_id,format_key,accepted_count,rejected_count,imported_by_user_id) VALUES(1,{COMPANY},{},'generic_csv',0,1,4); COMMIT;",
                batch.id
            ),
            "file_or_item",
        )
        .await?;
    }
    println!("PASS: bank files agree, conflict and leave lines out as expected");

    // The same line rejected by a person and accepted by a file at once: one
    // of them wins, the other is refused, and the counts always add up.
    let (race, racing) = exported(db, &ctx, "RACE", RACES).await?;
    // How long an import takes here, so the starts spread from "the person is
    // first" to "the file is first".
    let started = Instant::now();
    payables
        .confirm_payment_batch(db, ctx.admin, COMPANY, race.id, &file(&[(1, "accepted")]))
        .await?;
    let import_time = started.elapsed();
    let mut by_hand = 0;
    for (n, payment) in racing.iter().enumerate().skip(1) {
        let line = n as i32 + 1;
        let accepted = file(&[(line, "accepted")]);
        let (batch_id, payment_id) = (race.id, payment.id);
        // Two tasks, as two requests are: each holds its own unit of work.
        let reject = tokio::spawn({
            let (mut db, payables, admin) =
                (ctx.pool.open(), Arc::clone(payables), ctx.admin.clone());
            async move {
                tokio::time::sleep(import_time * (n as u32 - 1) / 3).await;
                payables
                    .reject_batch_payment(&mut db, &admin, COMPANY, batch_id, payment_id, "Bounced")
                    .await
            }
        });
        let import = tokio::spawn({
            let (mut db, payables, manager) =
                (ctx.pool.open(), Arc::clone(payables), ctx.manager.clone());
            async move {
                payables
                    .confirm_payment_batch(&mut db, &manager, COMPANY, batch_id, &accepted)
                    .await
            }
        });
        let (reject, import) = (reject.await?, import.await?);
        assert!(
            reject.is_ok() != import.is_ok(),
            "line {line}: reject {:?}, import {:?}",
            reject.err(),
            import.err()
        );
        assert!(
            matches!(reject, Ok(_) | Err(PayablesError::PaymentAcceptedByBank))
                && matches!(
                    import,
                    Ok(_) | Err(PayablesError::Invalid(_) | PayablesError::PaymentBatchConfirmed)
                ),
            "line {line}: the loser hears why"
        );
        let expected = if reject.is_ok() {
            by_hand += 1;
            "rejected"
        } else {
            "accepted"
        };
        let now = payables
            .get_payment_batch(db, ctx.viewer, COMPANY, race.id)
            .await?;
        assert_eq!(now.items[n].status, expected);
    }
    let done = payables
        .get_payment_batch(db, ctx.viewer, COMPANY, race.id)
        .await?;
    assert_eq!(done.status, "confirmed");
    assert_eq!(done.rejected_count, Some(by_hand));
    assert!(
        (1..RACES as i32 - 1).contains(&by_hand),
        "each side should win some: {by_hand}"
    );
    println!("PASS: {} races between a rejection and an import: {by_hand} rejected, the rest accepted, never both", RACES - 1);

    verify_undo(db, &ctx).await?;

    let last = payables
        .reject_batch_payment(db, ctx.admin, COMPANY, batch.id, third.id, "Name mismatch")
        .await?;
    assert_eq!(last.status, "exported");
    let (open, _) = exported(db, &ctx, "NOV-20", 4).await?;
    Ok(open.id)
}
