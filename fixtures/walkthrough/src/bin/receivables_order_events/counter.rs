//! The return can arrive before either counter event. Only Undo can use the
//! original accounts after they have been retired.
use super::*;
use bilibi_authz::SystemAuthentication;
use bilibi_finance_ledger::{AccountChange, NewEntry, NewLine, PostOptions};
use bilibi_tenancy::Scope;

pub(super) async fn run(
    db: &mut bilibi_database::Db,
    services: &Services,
    manager: &Scope,
    sys: &SystemScope,
    mut order: Value,
) -> Outcome<()> {
    let ar = services.get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let orders = subscriber(services, "finance/receivables.sales_orders")?;
    let returns = subscriber(services, "finance/receivables.sales_returns")?;
    let counter = subscriber(services, "finance/receivables.counter_sales")?;

    let income = ledger
        .create_account(
            db,
            manager,
            COMPANY,
            &NewAccount::new("4001", "Counter sales", AccountType::Income),
        )
        .await?
        .id;
    let tax = ledger
        .create_account(
            db,
            manager,
            COMPANY,
            &NewAccount::new("2101", "Counter tax", AccountType::Liability),
        )
        .await?
        .id;
    ar.configure(db, manager, COMPANY, &json!({"income_account_id":income}))
        .await?;
    let code = ar
        .create_tax_code(
            db,
            manager,
            COMPANY,
            &json!({"code":"COUNTER","name":"Counter tax","rate":"6","account_id":tax}),
        )
        .await?;
    order["order_id"] = json!(1030);
    order["order_number"] = json!("SO-1030");
    order["lines"][0]["tax_code"] = json!("COUNTER");
    deliver_version(
        db,
        orders,
        sys,
        70,
        2,
        "commerce/sales.order_confirmed",
        "so:1030",
        order.clone(),
    )
    .await?;
    let sale = ar
        .sales_orders(db, manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|s| s.order_id == 1030)
        .unwrap();
    let draft = ar
        .invoice_sales_order(db, manager, COMPANY, sale.id, None)
        .await?;
    let invoice = ar.issue_document(db, manager, COMPANY, draft.id).await?;
    assert_eq!(invoice.lines[0].account_id, income);
    assert_eq!(invoice.tax_lines[0].account_id, tax);

    let manual = ar.create_draft(db, manager, COMPANY, &json!({
        "kind":"credit_note", "customer_id":invoice.customer_id, "credited_document_id":invoice.id,
        "description":"Manual return", "issue_date":"2026-03-10", "lines":invoice.lines
    })).await?;

    let chart = ledger.list_accounts(db, manager, COMPANY).await?;
    let account = |code: &str| chart.iter().find(|a| a.code == code).unwrap().id;
    ar.configure(
        db,
        manager,
        COMPANY,
        &json!({"income_account_id":account("4000")}),
    )
    .await?;
    ar.update_tax_code(
        db,
        manager,
        COMPANY,
        code.id,
        &json!({"account_id":account("2100")}),
    )
    .await?;

    let mut returned = order.clone();
    returned["return_id"] = json!(3030);
    returned["return_number"] = json!("SR-3030");
    returned["order_revision"] = json!(1);
    returned["status"] = json!("received");
    returned["reference"] = json!("Undo counter sale #SO-1030");
    returned["lines"][0]["order_line_number"] = json!(1);
    let (_, handoff) = deliver_version(
        db,
        returns,
        sys,
        71,
        2,
        "commerce/sales.return_received",
        "sr:3030",
        returned.clone(),
    )
    .await?;
    let undo = ar
        .sales_returns(db, manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|r| r.return_id == 3030)
        .unwrap();
    let worker = {
        let client = db.get().await?;
        let job = handoff.expect("complete return");
        let principal = SystemScope::rehydrate(&**client, 1, Some(job.principal)).await?;
        services
            .get::<bilibi_tenancy::Authentication>("base/tenancy.authentication")?
            .for_system(&**client, &principal)
            .await?
    };
    let waiting = ar
        .credit_sales_return(db, &worker, COMPANY, undo.id, None, None)
        .await;
    assert!(matches!(waiting, Err(ReceivableError::Invalid(fields))
        if fields.iter().any(|f| f.field == "sales_return_id" && f.message.contains("counter sale"))));

    let mut facts = order;
    facts["delivery_id"] = json!(2030);
    facts["tenders"] = json!([]);
    deliver(
        db,
        counter,
        sys,
        72,
        "commerce/sales.counter_sale_posted",
        "posted:1030",
        facts.clone(),
    )
    .await?;
    facts["return_id"] = json!(3030);
    deliver(
        db,
        counter,
        sys,
        73,
        "commerce/sales.counter_sale_undone",
        "undone:1030",
        facts,
    )
    .await?;

    // Even identical lines on another return do not make it this Undo.
    returned["return_id"] = json!(3031);
    returned["return_number"] = json!("SR-3031");
    returned["reference"] = Value::Null;
    deliver_version(
        db,
        returns,
        sys,
        74,
        2,
        "commerce/sales.return_received",
        "sr:3031",
        returned,
    )
    .await?;
    let other = ar
        .sales_returns(db, manager, COMPANY, 0, 100)
        .await?
        .into_iter()
        .find(|r| r.return_id == 3031)
        .unwrap();
    let ordinary = ar
        .credit_sales_return(db, manager, COMPANY, other.id, None, None)
        .await?;
    assert_eq!(ordinary.lines[0].account_id, account("4000"));
    assert_eq!(ordinary.tax_lines[0].account_id, account("2100"));
    ar.discard_draft(db, manager, COMPANY, ordinary.id).await?;

    ledger
        .post_entry(
            db,
            manager,
            COMPANY,
            &NewEntry {
                entry_date: jiff::civil::date(2026, 3, 10),
                description: "Transfer the old balances".into(),
                reference: None,
                lines: vec![
                    NewLine::debit(income, invoice.subtotal),
                    NewLine::credit(account("4000"), invoice.subtotal),
                    NewLine::debit(tax, invoice.tax_total),
                    NewLine::credit(account("2100"), invoice.tax_total),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    for id in [income, tax] {
        ledger
            .update_account(
                db,
                manager,
                COMPANY,
                id,
                &AccountChange {
                    active: Some(false),
                    ..Default::default()
                },
            )
            .await?;
    }
    let refused = ar.issue_document(db, manager, COMPANY, manual.id).await;
    assert!(matches!(refused, Err(ReceivableError::Invalid(fields))
        if fields.iter().any(|f| f.message.contains("inactive ledger account"))));
    ar.discard_draft(db, manager, COMPANY, manual.id).await?;

    let credit = ar
        .credit_sales_return(db, &worker, COMPANY, undo.id, None, None)
        .await?;
    assert_eq!(credit.lines, invoice.lines);
    assert_eq!(credit.tax_lines[0].account_id, tax);
    let issued = ar.issue_document(db, manager, COMPANY, credit.id).await?;
    let entry = ledger
        .get_entry(db, manager, COMPANY, issued.ledger_entry_id.unwrap())
        .await?;
    for (id, amount) in [(income, invoice.subtotal), (tax, invoice.tax_total)] {
        assert!(entry
            .lines
            .iter()
            .any(|l| l.account_id == id && l.debit == amount));
    }
    println!("PASS delayed Undo credits the original retired accounts only for its own return");
    Ok(())
}
