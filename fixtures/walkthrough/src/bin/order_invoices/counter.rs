//! Real Commerce writes, Base events, Finance workers and ledger balances.
//! Run order-invoices counter on a fresh database with both Domains mounted.
use super::*;

pub(super) async fn run(
    pool: &bilibi_database_pool::Pool,
    db: &mut Db,
    services: &Services,
    admin: &Scope,
    manager: &Scope,
    ar: &Receivables,
    bank: i64,
) -> Result<()> {
    db.get()
        .await?
        .execute(
            "DELETE FROM field_restrictions WHERE tenant_id=1 AND table_id='companies' AND field_id IN ('tax_id','email','phone')",
            &[],
        )
        .await?;
    let addresses = services.get::<AddressService>(bilibi_address::SERVICE)?;
    addresses
        .create_and_attach(
            db,
            &admin,
            PartyId::Organisation(OrganisationId::new(1).unwrap()),
            &AddressInput {
                line1: Some("10 Jalan Export".into()),
                locality: Some("Kuala Lumpur".into()),
                postcode: Some("50000".into()),
                ..AddressInput::default()
            },
            &AttachmentInput {
                is_primary: true,
                ..AttachmentInput::default()
            },
        )
        .await?;

    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let cash = ledger
        .create_account(
            db,
            manager,
            1,
            &NewAccount::new("1001", "Cash drawer", AccountType::Asset),
        )
        .await?
        .id;
    write(db,services,manager,"finance.receivables.setup.configure",json!({"company_id":1,
        "counter_cash_account_id":cash,"counter_card_account_id":bank,"create_default_series":true})).await?;
    let lines = json!([{"description":"Counter item","unit":"piece","quantity":"1","unit_price":"106.00","tax_code":"STANDARD","tax_rate":"6"}]);
    for auto in [false, true] {
        ar.configure(
            db,
            manager,
            1,
            &json!({"auto_issue_delivery_invoices":auto}),
        )
        .await?;
        let sale=write(db,services,manager,"commerce.sales.counter_sale.post",json!({
            "company_id":1,"customer_kind":"company","customer_code":"company_014",
            "currency_code":"MYR","prices_include_tax":true,"lines":lines,
            "tenders":[{"method":"cash","amount":"60.00","tendered_amount":"70.00"},{"method":"card","amount":"46.00","reference":"terminal-1"}]
        })).await?;
        let order = sale["id"].as_i64().unwrap();
        if !auto {
            drain_events_and_jobs(pool, db, services, admin).await?;
            let sale = ar
                .sales_orders(db, manager, 1, 0, 100)
                .await?
                .into_iter()
                .find(|s| s.order_id == order)
                .unwrap();
            assert_eq!(sale.invoice_ids.len(), 1, "{sale:?}");
            let doc = ar.get_document(db, manager, 1, sale.invoice_ids[0]).await?;
            assert_eq!(doc.status, "issued", "{sale:?}");
            assert_eq!(doc.total.amount(), Decimal::from(106));
            assert_eq!(doc.tax_total.amount(), Decimal::from(6));
            assert!(doc.outstanding.unwrap().is_zero(), "{sale:?}");
        }
        write(
            db,
            services,
            manager,
            "commerce.sales.counter_sale.undo",
            json!({"company_id":1,"id":order}),
        )
        .await?;
        drain_events_and_jobs(pool, db, services, admin).await?;
        let sale = ar
            .sales_orders(db, manager, 1, 0, 100)
            .await?
            .into_iter()
            .find(|s| s.order_id == order)
            .unwrap();
        assert_eq!(sale.invoice_ids.len(), 1, "{sale:?}");
        let settlement = sale.counter_settlement.as_ref().unwrap();
        assert_eq!(settlement["waiting_reason"], "", "{sale:?}");
        let id = sale.invoice_ids[0];
        let credit = ar
            .get_document(db, manager, 1, settlement["credit_id"].as_i64().unwrap())
            .await?;
        assert_eq!(credit.credited_document_id, Some(id));
        assert_eq!(credit.status, "issued");
        assert_eq!(credit.total.amount(), Decimal::from(106));
        assert_eq!(credit.tax_total.amount(), Decimal::from(6));
        assert!(ar
            .get_document(db, manager, 1, id)
            .await?
            .outstanding
            .unwrap()
            .is_zero());
        let payments = settlement["payment_ids"].as_array().unwrap();
        assert_eq!(payments.len(), 2);
        for (payment, (amount, account)) in payments.iter().zip([(60, cash), (46, bank)]) {
            let paid = ar
                .get_payment(db, manager, 1, payment.as_i64().unwrap())
                .await?;
            assert_eq!(paid.amount.amount(), Decimal::from(amount));
            assert_eq!(paid.deposit_account_id, account);
            assert!(paid.reversal.is_some());
        }
        println!(
            "PASS counter 106 inclusive, cash 70 less 10 change, card 46, Undo, auto issue {auto}"
        );
    }
    for first in [true, false] {
        let quote=write(db,services,manager,"commerce.sales.quotation.create",json!({"company_id":1,"customer_kind":"company","customer_code":"company_014",
            "currency_code":"MYR","prices_include_tax":true,"lines":lines,"valid_until":"2030-12-31"})).await?;
        let q = quote["record"]["id"].as_i64().unwrap();
        write(
            db,
            services,
            manager,
            "commerce.sales.quotation.transition",
            json!({"company_id":1,"id":q,"revision":1,"status":"accepted"}),
        )
        .await?;
        let request = json!({"company_id":1,"id":q,"kind":"quotation","revision":2});
        if first {
            write(
                db,
                services,
                manager,
                "commerce.sales.document.invoice",
                request.clone(),
            )
            .await?;
            drain_events_and_jobs(pool, db, services, admin).await?;
            let docs = ar
                .list_documents(db, manager, 1, &DocumentQuery::default())
                .await?;
            let d = docs
                .iter()
                .find(|d| {
                    d.source_kind.as_deref() == Some("commerce/quotation") && d.source_id == Some(q)
                })
                .expect("quotation draft");
            ar.issue_document(db, manager, 1, d.id).await?;
        }
        let order = write(
            db,
            services,
            manager,
            "commerce.sales.order.create",
            json!({"company_id":1,"quotation_id":q}),
        )
        .await?;
        let id = order["record"]["id"].as_i64().unwrap();
        write(
            db,
            services,
            manager,
            "commerce.sales.order.transition",
            json!({"company_id":1,"id":id,"revision":1,"status":"confirmed"}),
        )
        .await?;
        let del = write(
            db,
            services,
            manager,
            "commerce.sales.delivery.create",
            json!({"company_id":1,"order_id":id}),
        )
        .await?;
        write(
            db,
            services,
            manager,
            "commerce.sales.delivery.transition",
            json!({"company_id":1,"id":del["record"]["id"],"revision":1,"status":"delivered"}),
        )
        .await?;
        drain_events_and_jobs(pool, db, services, admin).await?;
        if !first {
            write(
                db,
                services,
                manager,
                "commerce.sales.document.invoice",
                request,
            )
            .await?;
            drain_events_and_jobs(pool, db, services, admin).await?;
        }
        let sale = ar
            .sales_orders(db, manager, 1, 0, 100)
            .await?
            .into_iter()
            .find(|s| s.order_id == id)
            .unwrap();
        assert_eq!(sale.invoice_ids.len(), 1, "{sale:?}");
        let doc = ar.get_document(db, manager, 1, sale.invoice_ids[0]).await?;
        assert_eq!(doc.status, "issued");
        assert_eq!(doc.total.amount(), Decimal::from(106));
        assert_eq!(doc.tax_total.amount(), Decimal::from(6));
        let linked = write(
            db,
            services,
            manager,
            "commerce.sales.document.invoice",
            json!({"company_id":1,"id":q,"kind":"quotation","revision":3}),
        )
        .await?;
        assert_eq!(linked["invoice"]["document_id"], doc.id);
        println!("PASS one invoice for quotation and delivery, quote first {first}");
    }
    Ok(())
}
