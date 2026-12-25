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
    let direct = ctx
        .payables
        .record_direct_expense(
            db,
            ctx.manager,
            COMPANY,
            &NewDirectExpense {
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
            },
        )
        .await?;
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

    // The three are the newest payments from the bank, so the New batch form
    // would list all three first: it offers the 3,000.00 only, where the
    // unfixed form offered 8,050.00.
    let after = offered(db, &ctx).await?;
    let added: Vec<(i64, Money)> = after
        .iter()
        .filter(|(id, _)| !before.contains(id))
        .copied()
        .collect();
    assert_eq!(added, vec![(waiting.id, money("3,000.00"))]);
    assert!(!after
        .iter()
        .any(|(id, _)| *id == direct.payment.id || *id == cheque.id));
    println!(
        "PASS: New batch newly offers payment #{} 3,000.00 only; the 250.00 direct expense (payment #{}) and the 4,800.00 cheque already paid (payment #{}) are left out",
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
