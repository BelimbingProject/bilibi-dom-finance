//! A payment made outside a bank payment file is never paid again by one:
//! a direct expense, and a payment its request says was already made by
//! cheque, cash or online banking, are left out of the New batch choices and
//! refused by batch creation in the facade and in PostgreSQL.
use crate::{
    payment_batches::{post_supplier_bill, raw_refusal, submit_and_approve_payment, Outcome},
    COMPANY,
};
use bilibi_agent_api::plans::{PlanAuthority, PlannedOperation, Plans};
use bilibi_finance_ledger::{Ledger, MinorUnits, Money};
use bilibi_finance_payables::{
    AllocationInput, DocumentLineInput, NewDirectExpense, NewPayment, NewPaymentBatch, Payables,
    PayablesError, GENERIC_CSV_FORMAT,
};
use bilibi_tenancy::Scope;
use jiff::civil::date;
use serde_json::json;
use std::collections::BTreeSet;

pub struct AlreadyPaidContext<'a> {
    pub plans: &'a Plans,
    pub authority: &'a dyn PlanAuthority,
    pub live: &'a Scope,
    pub payables: &'a Payables,
    pub ledger: &'a Ledger,
    pub manager: &'a Scope,
    pub admin: &'a Scope,
    pub cash: i64,
    pub expense: i64,
    pub vendor_a: i64,
    pub vendor_b: i64,
    pub units: MinorUnits,
}

/// The newest payments the New batch form offers from the bank (at most 500).
async fn offered(
    db: &mut bilibi_database::Db,
    ctx: &AlreadyPaidContext<'_>,
) -> Outcome<Vec<(i64, Money)>> {
    Ok(ctx
        .payables
        .list_payment_batch_candidates(db, ctx.manager, COMPANY, Some(ctx.cash))
        .await?
        .iter()
        .map(|c| (c.payment_id, c.amount))
        .collect())
}

pub async fn prove(db: &mut bilibi_database::Db, ctx: AlreadyPaidContext<'_>) -> Outcome<()> {
    let money = |s: &str| Money::parse(s, ctx.units).expect("valid money");
    let before: BTreeSet<i64> = offered(db, &ctx)
        .await?
        .into_iter()
        .map(|(id, _)| id)
        .collect();

    // A supplier waiting to be paid by the next bank file: 3,000.00.
    let bill = post_supplier_bill(
        db,
        ctx.payables,
        ctx.manager,
        ctx.admin,
        ctx.vendor_a,
        ctx.expense,
        ctx.units,
        "INV-A-501",
        "3,000.00",
    )
    .await?;
    let (waiting_req, waiting) = submit_and_approve_payment(
        db,
        ctx.payables,
        ctx.manager,
        ctx.admin,
        ctx.vendor_a,
        bill.id,
        ctx.cash,
        ctx.units,
        "3,000.00",
        "PAY-A-501",
    )
    .await?;

    // A receipt paid at the counter from the same bank: a 250.00 direct
    // expense, recorded by one person with separation of duties off.
    ctx.ledger
        .set_duty_separation(db, ctx.manager, COMPANY, false, Some("Counter receipts"))
        .await?;
    let receipt = NewDirectExpense {
        vendor_id: ctx.vendor_b,
        party_document_number: "RCPT-250".into(),
        document_date: date(2026, 11, 10),
        payment_date: None,
        paid_from_account_id: ctx.cash,
        currency_code: None,
        exchange_rate: None,
        reference: None,
        description: Some("Spare parts paid at the counter".into()),
        lines: vec![DocumentLineInput {
            tariff_code: None,
            description: "Spare parts".into(),
            account_id: ctx.expense,
            amount: money("250.00"),
            tax_code_id: None,
            external_order_line_id: None,
            order_line_id: None,
            quantity: None,
            dimensions: Vec::new(),
        }],
        tax_lines: None,
    };
    let direct = ctx
        .payables
        .record_direct_expense(db, ctx.manager, COMPANY, &receipt)
        .await?;
    let corrected = upgrade(db, &ctx, receipt, waiting.id).await?;
    ctx.ledger
        .set_duty_separation(
            db,
            ctx.manager,
            COMPANY,
            true,
            Some("Second approver again"),
        )
        .await?;
    assert!(direct.payment_request.already_paid);

    // A 4,800.00 cheque already handed over, requested as already paid.
    let cheque_bill = post_supplier_bill(
        db,
        ctx.payables,
        ctx.manager,
        ctx.admin,
        ctx.vendor_a,
        ctx.expense,
        ctx.units,
        "INV-A-502",
        "4,800.00",
    )
    .await?;
    let cheque_request = ctx
        .payables
        .submit_payment(
            db,
            ctx.manager,
            COMPANY,
            &NewPayment {
                payment_date: date(2026, 11, 10),
                vendor_id: Some(ctx.vendor_a),
                supplier_key: None,
                paid_from_account_id: ctx.cash,
                exchange_rate: None,
                reference: Some("CHQ-004800".into()),
                description: Some("Cheque handed over".into()),
                allocations: vec![AllocationInput {
                    document_id: cheque_bill.id,
                    amount: money("4,800.00"),
                }],
                already_paid: true,
            },
        )
        .await?;
    assert!(cheque_request.already_paid);
    let cheque = ctx
        .payables
        .approve_payment(db, ctx.admin, COMPANY, cheque_request.id)
        .await?;
    assert!(
        ctx.payables
            .get_payment_request(db, ctx.manager, COMPANY, cheque_request.id)
            .await?
            .already_paid
    );

    // The new candidates are the ordinary payment and the expense whose paid
    // status was explicitly corrected before the upgrade.
    let after = offered(db, &ctx).await?;
    let added: Vec<(i64, Money)> = after
        .iter()
        .filter(|(id, _)| !before.contains(id))
        .copied()
        .collect();
    assert_eq!(
        added,
        vec![
            (corrected, money("250.00")),
            (waiting.id, money("3,000.00"))
        ]
    );
    assert!(!after
        .iter()
        .any(|(id, _)| *id == direct.payment.id || *id == cheque.id));
    println!(
        "PASS: New batch offers ordinary payment #{} (3,000.00) and the corrected expense (250.00). It excludes paid expense #{} (250.00) and cheque #{} (4,800.00)",
        waiting.payment_number, direct.payment.payment_number, cheque.payment_number
    );

    // Batch creation refuses either one, on the line that names it.
    for (label, paid) in [("direct expense", direct.payment.id), ("cheque", cheque.id)] {
        let refused = ctx
            .payables
            .create_payment_batch(
                db,
                ctx.admin,
                COMPANY,
                &NewPaymentBatch {
                    payment_date: date(2026, 11, 12),
                    paid_from_account_id: ctx.cash,
                    format_key: GENERIC_CSV_FORMAT.into(),
                    payment_ids: vec![waiting.id, paid],
                    reference: Some("RUN-PAID-TWICE".into()),
                    description: None,
                },
            )
            .await;
        match refused {
            Err(PayablesError::Invalid(fields))
                if fields.iter().any(|f| {
                    f.line == Some(2) && f.message.contains("already paid outside a payment file")
                }) => {}
            other => return Err(format!("{label} joined a batch: {other:?}").into()),
        }
    }
    println!("PASS: batch creation refuses the direct expense and the cheque already paid");

    // PostgreSQL refuses the batch line whatever door writes it.
    {
        let c = db.get().await?;
        raw_refusal(
            c,
            "already paid batch line",
            &format!(
                "BEGIN; SELECT id FROM companies WHERE tenant_id=1 AND id={COMPANY} FOR UPDATE; INSERT INTO finance_payables_payment_batches(id,tenant_id,company_id,payment_date,paid_from_account_id,currency_code,format_key,status,item_count,total_amount,functional_total_amount,created_by_user_id) VALUES(998,1,{COMPANY},'2026-11-12',{},'MYR','generic_csv','draft',1,4800.00,4800.00,4); INSERT INTO finance_payables_payment_batch_items(tenant_id,company_id,batch_id,line_number,request_id,payment_id,party_key,party_code,party_name,amount,currency_code,exchange_rate,functional_amount,status) VALUES(1,{COMPANY},998,1,{},{},'{}','{}','{}',4800.00,'MYR',1,4800.00,'pending'); COMMIT;",
                ctx.cash,
                cheque_request.id,
                cheque.id,
                cheque.party_key,
                cheque.party_code,
                cheque.party_name
            ),
            "already paid outside a payment file",
        )
        .await?;
    }

    // 1. Agent `payment.submit` preview surfaces `already_paid` inside `changes.payment`.
    let preview_bill = post_supplier_bill(
        db,
        ctx.payables,
        ctx.manager,
        ctx.admin,
        ctx.vendor_a,
        ctx.expense,
        ctx.units,
        "INV-A-503",
        "100.00",
    )
    .await?;
    let submit_preview = ctx
        .plans
        .preview(
            db,
            ctx.authority,
            &[PlannedOperation {
                key: "finance.payables.payment.submit".into(),
                input: json!({
                    "company_id": COMPANY,
                    "payment_date": "2026-11-12",
                    "vendor_id": ctx.vendor_a,
                    "paid_from_account_id": ctx.cash,
                    "already_paid": true,
                    "allocations": [{
                        "document_id": preview_bill.id,
                        "amount": "100.00",
                    }],
                }),
            }],
        )
        .await?;
    assert_eq!(submit_preview["valid"], true);
    assert_eq!(
        submit_preview["results"][0]["preview"]["result"]["changes"]["payment"]["already_paid"],
        true
    );

    // 2. Reversible `payment.set_already_paid` excludes and restores a candidate
    // with an audited mutation row.
    let mark_ops = vec![PlannedOperation {
        key: "finance.payables.payment.set_already_paid".into(),
        input: json!({
            "company_id": COMPANY,
            "request_id": waiting_req.id,
            "already_paid": true,
        }),
    }];
    assert_eq!(
        ctx.plans.preview(db, ctx.authority, &mark_ops).await?["valid"],
        true
    );
    ctx.plans
        .commit(db, ctx.live, ctx.authority, &mark_ops)
        .await?;
    assert!(!offered(db, &ctx)
        .await?
        .iter()
        .any(|(id, _)| *id == waiting.id));
    let audit_count: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_audit_mutations \
             WHERE tenant_id=1 AND auditable_type='finance.payables.payment_request' \
               AND auditable_id=$1 AND event='updated'",
            &[&waiting_req.id.to_string()],
        )
        .await?
        .get(0);
    assert!(audit_count >= 1);

    let unmark_ops = vec![PlannedOperation {
        key: "finance.payables.payment.set_already_paid".into(),
        input: json!({
            "company_id": COMPANY,
            "request_id": waiting_req.id,
            "already_paid": false,
        }),
    }];
    assert_eq!(
        ctx.plans.preview(db, ctx.authority, &unmark_ops).await?["valid"],
        true
    );
    ctx.plans
        .commit(db, ctx.live, ctx.authority, &unmark_ops)
        .await?;
    assert!(offered(db, &ctx)
        .await?
        .iter()
        .any(|(id, _)| *id == waiting.id));

    // 3. While a payment sits in a draft batch, `set_payment_already_paid`
    // and the DB guard refuse marking it `already_paid`.
    let guarded_batch = ctx
        .payables
        .create_payment_batch(
            db,
            ctx.admin,
            COMPANY,
            &NewPaymentBatch {
                payment_date: date(2026, 11, 12),
                paid_from_account_id: ctx.cash,
                format_key: GENERIC_CSV_FORMAT.into(),
                payment_ids: vec![waiting.id],
                reference: Some("DRAFT-MARK-GUARD".into()),
                description: None,
            },
        )
        .await?;
    assert!(matches!(
        ctx.payables
            .set_payment_already_paid(db, ctx.admin, COMPANY, waiting_req.id, true)
            .await,
        Err(PayablesError::PaymentInBatch)
    ));
    {
        let c = db.get().await?;
        raw_refusal(
            c,
            "mark already_paid while in active batch",
            &format!(
                "BEGIN; UPDATE finance_payables_payment_requests SET already_paid = true WHERE id = {}; COMMIT;",
                waiting_req.id
            ),
            "already belongs to an active or accepted payment batch",
        )
        .await?;
    }
    ctx.payables
        .cancel_payment_batch(
            db,
            ctx.admin,
            COMPANY,
            guarded_batch.id,
            "Release candidate after mark refusal proof",
        )
        .await?;
    println!("PASS: payment.submit preview flag, audited reversible payment.set_already_paid, and marking refused while in a batch");
    Ok(())
}

/// Recreate the state left by 024 on a populated company. The expenses and
/// their audit evidence come from the real one-step write.
async fn upgrade(
    db: &mut bilibi_database::Db,
    ctx: &AlreadyPaidContext<'_>,
    mut receipt: NewDirectExpense,
    waiting: i64,
) -> Outcome<i64> {
    let p = ctx.payables;
    let mut payments = Vec::new();
    for number in [
        "OLD-LOOSE",
        "OLD-DRAFT",
        "OLD-EXPORTED",
        "OLD-UNKNOWN",
        "OLD-UNKNOWN-EXPORTED",
    ] {
        receipt.party_document_number = number.into();
        let expense = p
            .record_direct_expense(db, ctx.manager, COMPANY, &receipt)
            .await?;
        db.get().await?.execute(
            "UPDATE finance_payables_payment_requests SET already_paid=false WHERE tenant_id=1 AND company_id=$1 AND id=$2",
            &[&COMPANY, &expense.payment_request.id],
        ).await?;
        payments.push(expense.payment.id);
    }
    receipt.party_document_number = "OLD-CORRECTED".into();
    let corrected = p
        .record_direct_expense(db, ctx.manager, COMPANY, &receipt)
        .await?;
    p.set_payment_already_paid(db, ctx.admin, COMPANY, corrected.payment_request.id, false)
        .await?;
    let batch = |payment_ids| NewPaymentBatch {
        payment_date: date(2026, 11, 12),
        paid_from_account_id: ctx.cash,
        format_key: GENERIC_CSV_FORMAT.into(),
        payment_ids,
        reference: None,
        description: None,
    };
    let draft = p
        .create_payment_batch(db, ctx.admin, COMPANY, &batch(vec![waiting, payments[1]]))
        .await?;
    let first_attempt = p
        .create_payment_batch(db, ctx.admin, COMPANY, &batch(vec![payments[4]]))
        .await?;
    p.export_payment_batch(db, ctx.admin, COMPANY, first_attempt.id)
        .await?;
    p.confirm_payment_batch(
        db,
        ctx.admin,
        COMPANY,
        first_attempt.id,
        &bilibi_finance_payables::BatchConfirmationInput {
            file_name: "first-return.csv".into(),
            content_type: Some("text/csv".into()),
            bytes: b"line_number,status,bank_reference\r\n1,rejected,BNK-FIRST\r\n".to_vec(),
        },
    )
    .await?;
    let old = p
        .create_payment_batch(
            db,
            ctx.admin,
            COMPANY,
            &batch(vec![payments[2], payments[4]]),
        )
        .await?;
    let exported = p
        .export_payment_batch(db, ctx.admin, COMPANY, old.id)
        .await?;
    assert!(offered(db, ctx)
        .await?
        .iter()
        .any(|(id, _)| *id == payments[0]));
    for payment_id in [payments[2], payments[4]] {
        p.reject_batch_payment(
            db,
            ctx.admin,
            COMPANY,
            old.id,
            payment_id,
            "Marked rejected before the return file arrived",
        )
        .await?;
    }
    // Simulate expiry without deleting any audit evidence.
    let sql = db.get().await?;
    sql.batch_execute(
        "CREATE TEMP VIEW base_audit_mutations AS
         SELECT * FROM public.base_audit_mutations WHERE trace_id NOT IN (
            SELECT trace_id FROM public.base_audit_mutations
            WHERE auditable_type='finance.payables.payment_request'
              AND new_values->>'reference' IN ('OLD-UNKNOWN', 'OLD-UNKNOWN-EXPORTED'));
         CREATE TEMP VIEW bilibi_migrations AS
         SELECT version,now() AS applied_at FROM public.bilibi_migrations;",
    )
    .await?;
    sql.batch_execute(include_str!(
        "../../../payables/migrations/025-paid-expenses.sql"
    ))
    .await?;
    sql.batch_execute("DROP VIEW pg_temp.bilibi_migrations, pg_temp.base_audit_mutations")
        .await?;
    let corrected_request = p
        .get_payment_request(db, ctx.admin, COMPANY, corrected.payment_request.id)
        .await?;
    assert!(!corrected_request.already_paid && !corrected_request.needs_paid_review);
    let draft_request = draft
        .items
        .iter()
        .find(|item| item.payment_id == payments[1])
        .unwrap();
    assert!(matches!(
        p.set_payment_already_paid(db, ctx.admin, COMPANY, draft_request.request_id, false)
            .await,
        Err(PayablesError::PaymentInBatch)
    ));
    assert!(matches!(
        p.undo_batch_rejection(db, ctx.admin, COMPANY, old.id, payments[2])
            .await,
        Err(PayablesError::RejectionUndoBlocked(_))
    ));
    let unknown: i64 = db.get().await?.query_one(
        "SELECT id FROM finance_payables_payment_requests
         WHERE company_id=$1 AND reference='OLD-UNKNOWN' AND NOT already_paid AND needs_paid_review",
        &[&COMPANY]
    ).await?.get(0);
    assert!(matches!(
        p.create_payment_batch(db, ctx.admin, COMPANY, &batch(vec![payments[3]]))
            .await,
        Err(PayablesError::Invalid(_))
    ));
    let reviewed = p
        .set_payment_already_paid(db, ctx.admin, COMPANY, unknown, true)
        .await?;
    assert!(reviewed.already_paid && !reviewed.needs_paid_review);
    assert!(!offered(db, ctx)
        .await?
        .iter()
        .any(|(id, _)| *id == payments[0]));
    assert!(matches!(
        p.create_payment_batch(db, ctx.admin, COMPANY, &batch(vec![payments[0]]))
            .await,
        Err(PayablesError::Invalid(_))
    ));
    assert!(matches!(
        p.export_payment_batch(db, ctx.admin, COMPANY, draft.id)
            .await,
        Err(PayablesError::Invalid(_))
    ));
    p.cancel_payment_batch(db, ctx.admin, COMPANY, draft.id, "Remove the paid expense")
        .await?;
    assert_eq!(
        p.get_payment_batch(db, ctx.admin, COMPANY, old.id)
            .await?
            .export_sha256,
        exported.export_sha256
    );
    let held_request = exported
        .items
        .iter()
        .find(|i| i.payment_id == payments[4])
        .unwrap();
    assert!(
        p.get_payment_request(db, ctx.admin, COMPANY, held_request.request_id)
            .await?
            .needs_paid_review
    );
    let paid_request = exported
        .items
        .iter()
        .find(|i| i.payment_id == payments[2])
        .unwrap();
    let answer = bilibi_finance_payables::BatchConfirmationInput {
        file_name: "bank-return.csv".into(),
        content_type: Some("text/csv".into()),
        bytes: format!(
            "line_number,status,bank_reference\r\n{},accepted,BNK-1\r\n{},rejected,BNK-2\r\n",
            paid_request.line_number, held_request.line_number,
        )
        .into_bytes(),
    };
    let confirmed = p
        .confirm_payment_batch(db, ctx.admin, COMPANY, old.id, &answer)
        .await?;
    assert_eq!(confirmed.status, "confirmed");
    assert_eq!(confirmed.accepted_count, Some(1));
    assert_eq!(confirmed.rejected_count, Some(1));
    assert_eq!(confirmed.export_sha256, exported.export_sha256);
    for (request, status, reference, paid) in [
        (paid_request, "accepted", "BNK-1", true),
        (held_request, "rejected", "BNK-2", false),
    ] {
        let item = confirmed.items.iter().find(|i| i.id == request.id).unwrap();
        assert_eq!(item.status, status);
        assert_eq!(item.bank_reference.as_deref(), Some(reference));
        assert!(item.rejected_by_user_id.is_none());
        let request = p
            .get_payment_request(db, ctx.admin, COMPANY, request.request_id)
            .await?;
        assert_eq!(request.already_paid, paid);
        assert!(!request.needs_paid_review && request.bank_review_resolved);
    }
    assert!(matches!(
        p.create_payment_batch(db, ctx.admin, COMPANY, &batch(vec![payments[4]]))
            .await,
        Err(PayablesError::Invalid(_))
    ));
    let available = offered(db, ctx).await?;
    assert!(available.iter().any(|(id, _)| *id == waiting));
    assert!(!available.iter().any(|(id, _)| payments.contains(id)));
    println!("PASS: legacy expenses excluded before and after batch cancellation, ordinary payment released");
    Ok(corrected.payment.id)
}
