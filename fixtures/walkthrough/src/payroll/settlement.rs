//! Exercise the registered v1 subscriber out of order, then the shared write
//! with a retained claim posting, even on CI's Finance-only composition.
use super::*;
use bilibi_authz::SystemScope;
use bilibi_base::events::{Event, Subscriber, SUBSCRIBERS};
use bilibi_finance_ledger::TotalsQuery;
use serde_json::json;

const SETTLE: &str = "finance.payroll.claim.settle";

async fn deliver(db: &mut Db, services: &Services, paid: bool) -> Outcome<usize> {
    let subscriber = services
        .catalog()?
        .entries::<Subscriber>(SUBSCRIBERS)?
        .iter()
        .find(|e| e.id == "finance/payroll.people")
        .unwrap()
        .get::<Subscriber>()?;
    let mut payload = json!({"company_id":1,"claim_id":9401,"reference":"CLM-9401","currency":"MYR",
        "approved_amount":"80.00","approval_date":"2027-02-15","category_code":"travel"});
    let state = if paid {
        payload["reimbursed_at"] = json!("2027-02-16T08:00:00Z");
        payload["payment_reference"] = json!("TRANSFER-9401");
        "reimbursed"
    } else {
        "approved"
    };
    let event = Event {
        id: if paid { 2 } else { 1 },
        tenant: 1,
        name: format!("people/claims.request_{state}"),
        version: 1,
        subject: "claim:9401".into(),
        key: format!("claim:9401:{state}"),
        payload,
        recorded_at: "2027-02-16T08:00:00Z".into(),
        attempt: 1,
        cause: None,
    };
    let client = db.get_mut().await?;
    let scope = SystemScope::rehydrate(&**client, 1, Some("domain-events")).await?;
    let sql = (**client).transaction().await?;
    let changes = subscriber.handler.handle(&sql, &scope, &event).await?;
    sql.commit().await?;
    Ok(changes.len())
}

pub(super) async fn run(db: &mut Db, services: &Services) -> Outcome<()> {
    let payroll = services.get::<Payroll>(bilibi_finance_payroll::SERVICE)?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let manager = sign_in(db, services, 1, 1).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let chart = ledger.list_accounts(db, &manager, 1).await?;
    let account = |code: &str| chart.iter().find(|a| a.code == code).unwrap().id;
    let (expense, payable, cash) = (account("5000"), account("2100"), account("1000"));
    let payload = json!({"company_id":1,"claim_id":9401,"account_id":cash});
    assert_eq!(deliver(db, services, true).await?, 1);
    assert_eq!(deliver(db, services, false).await?, 0);
    assert!(
        crate::commit_write_operation(db, services, &manager, SETTLE, &payload)
            .await
            .is_err()
    );

    // As in the historical payroll run, keep the real owner and event. No
    // publisher needs to be installed to clear a previously posted expense.
    let day = date(2027, 2, 15);
    let amount = Money::parse("80.00", ledger.get_book(db, &manager, 1).await?.minor_units)?;
    let client = db.get_mut().await?;
    let mut tx = ledger
        .write(
            client,
            &manager,
            1,
            &[bilibi_finance_payroll::POST_POSTINGS],
            "fixture.payroll.claim",
        )
        .await?;
    let original = ledger
        .post_entry_in(
            &mut tx,
            &manager,
            1,
            &NewEntry {
                entry_date: day,
                description: "Staff CLM-9401".into(),
                reference: None,
                lines: vec![
                    NewLine::debit(expense, amount),
                    NewLine::credit(payable, amount),
                ],
            },
            &PostOptions {
                owner: Some(EntryOwner {
                    module: "finance/payroll".into(),
                    record: "claim:9401".into(),
                }),
                ..Default::default()
            },
        )
        .await?;
    let claim=tx.mutate(move |sql|Box::pin(async move{
        let new:Value=sql.query_one("INSERT INTO finance_payroll_posting_events AS p
            (tenant_id,company_id,source_kind,source_id,source_reference,event,entry_id,entry_number,entry_date,total,currency_code,actor_user_id)
            VALUES(1,1,'claim',9401,'CLM-9401','posted',$1,$2,'2027-02-15',80,'MYR',1) RETURNING to_jsonb(p)",
            &[&original.id,&original.entry_number]).await?.get(0);
        let id=new["id"].as_i64().unwrap();
        Ok((id,vec![Change{kind:"finance.payroll.posting_event".into(),id,old:Value::Null,new}]))
    })).await?;
    tx.commit().await?;
    assert!(
        crate::commit_write_operation(db, services, &viewer, SETTLE, &payload)
            .await
            .is_err()
    );
    let mut invalid = payload.clone();
    invalid["account_id"] = json!(expense);
    assert!(
        crate::commit_write_operation(db, services, &manager, SETTLE, &invalid)
            .await
            .is_err()
    );
    let result = crate::commit_write_operation(db, services, &manager, SETTLE, &payload).await?;
    let id = result["result"]["id"].as_i64().unwrap();
    let post = payroll.get_posting(db, &manager, 1, id).await?;
    assert_eq!(post.claim_posting_id, Some(claim));
    let entry = ledger.get_entry(db, &manager, 1, post.entry_id).await?;
    assert_eq!(entry.reference.as_deref(), Some("TRANSFER-9401"));
    assert!(entry
        .lines
        .iter()
        .any(|l| l.account_id == cash && l.credit == amount));
    assert_eq!(deliver(db, services, true).await?, 0);
    assert_eq!(deliver(db, services, false).await?, 0);
    assert!(
        crate::commit_write_operation(db, services, &manager, SETTLE, &payload)
            .await
            .is_err()
    );
    let totals = ledger
        .account_totals(
            db,
            &manager,
            1,
            &TotalsQuery {
                from: Some(day),
                to: Some(date(2027, 2, 17)),
                ..Default::default()
            },
        )
        .await?;
    let amounts = |id| totals.rows.iter().find(|r| r.account.id == id).unwrap();
    assert_eq!(amounts(expense).debits, amount);
    assert_eq!(amounts(payable).credits, amount);
    assert_eq!(amounts(payable).debits, amount);

    let reverse = Reversal {
        entry_date: Some(date(2027, 2, 18)),
        reason: "Correct payment account".into(),
    };
    assert!(payroll
        .reverse_posting(db, &manager, 1, claim, &reverse)
        .await
        .is_err());
    let reversed = payroll
        .reverse_posting(db, &manager, 1, id, &reverse)
        .await?;
    assert_eq!(reversed.claim_posting_id, Some(claim));
    assert!(reversed.reversal.is_some());
    let manual = ledger
        .post_entry(
            db,
            &manager,
            1,
            &NewEntry {
                entry_date: date(2027, 2, 18),
                description: "Reimbursement".into(),
                reference: Some("TRANSFER-9401".into()),
                lines: vec![
                    NewLine::debit(payable, amount),
                    NewLine::credit(cash, amount),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let link = json!({"company_id":1,"claim_id":9401,"entry_id":manual.id});
    let linked = crate::commit_write_operation(db, services, &manager, SETTLE, &link).await?;
    assert_eq!(linked["result"]["entry_id"], manual.id);
    assert_eq!(
        ledger
            .account_totals(db, &manager, 1, &TotalsQuery::default())
            .await?
            .through_entry_number,
        manual.entry_number
    );
    assert!(
        crate::commit_write_operation(db, services, &manager, SETTLE, &payload)
            .await
            .is_err()
    );
    ledger
        .reverse_entry(
            db,
            &manager,
            1,
            manual.id,
            &bilibi_finance_ledger::Reversal {
                entry_date: date(2027, 2, 18),
                description: "Correct reimbursement".into(),
                reference: None,
            },
        )
        .await?;
    assert!(
        crate::commit_write_operation(db, services, &manager, SETTLE, &link)
            .await
            .is_err()
    );
    payroll
        .reverse_posting(db, &manager, 1, claim, &reverse)
        .await?;
    assert!(
        crate::commit_write_operation(db, services, &manager, SETTLE, &payload)
            .await
            .is_err()
    );
    println!("Reimbursement first, one expense, zero staff balance, replay, reversal and manual journal link passed.");
    Ok(())
}
