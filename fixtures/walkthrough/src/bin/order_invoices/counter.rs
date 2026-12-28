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
            admin,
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
    write(
        db,
        services,
        manager,
        "finance.receivables.setup.configure",
        json!({"company_id":1,
        "counter_cash_account_id":cash,"create_default_series":true}),
    )
    .await?;
    let lines = json!([{"description":"Counter item","unit":"piece","quantity":"1","unit_price":"106.00","tax_code":"STANDARD","tax_rate":"6"}]);
    let replacement_income = ledger
        .create_account(
            db,
            manager,
            1,
            &NewAccount::new("4001", "New sales income", AccountType::Income),
        )
        .await?
        .id;
    let replacement_tax = ledger
        .create_account(
            db,
            manager,
            1,
            &NewAccount::new("2101", "New sales tax payable", AccountType::Liability),
        )
        .await?
        .id;
    let pair = json!([
        {"description":"First item","unit":"piece","quantity":"1","unit_price":"53.00","tax_code":"STANDARD","tax_rate":"6"},
        {"description":"Second item","unit":"piece","quantity":"1","unit_price":"53.00","tax_code":"STANDARD","tax_rate":"6"}
    ]);
    for (auto, reorder) in [(false, true), (false, false), (true, false)] {
        let lines = if reorder { &pair } else { &lines };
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
        drain_events_and_jobs(pool, db, services, admin).await?;
        let posted = ar
            .sales_orders(db, manager, 1, 0, 100)
            .await?
            .into_iter()
            .find(|s| s.order_id == order)
            .unwrap();
        assert_eq!(posted.invoice_ids.len(), 1);
        let original = ar
            .get_document(db, manager, 1, posted.invoice_ids[0])
            .await?;
        // The missing card account leaves a delivery draft that staff can rearrange.
        let original = if reorder {
            assert_eq!(original.status, "draft");
            let mut reversed = json!(original.lines);
            reversed.as_array_mut().unwrap().reverse();
            ar.update_draft(db, manager, 1, original.id, &json!({"lines":reversed}))
                .await?;
            let invoice = ar.issue_document(db, manager, 1, original.id).await?;
            assert_eq!(invoice.lines[0].description, "Second item");
            ar.configure(db, manager, 1, &json!({"counter_card_account_id":bank}))
                .await?;
            invoice
        } else {
            assert!(original.outstanding.unwrap().is_zero());
            original
        };
        assert_eq!(original.status, "issued");
        assert_eq!(original.total.amount(), Decimal::from(106));
        assert_eq!(original.tax_total.amount(), Decimal::from(6));
        let income = original.lines[0].account_id;
        let tax = &original.tax_lines[0];
        ar.configure(
            db,
            manager,
            1,
            &json!({"income_account_id":replacement_income}),
        )
        .await?;
        ar.update_tax_code(
            db,
            manager,
            1,
            tax.tax_code_id,
            &json!({"account_id":replacement_tax}),
        )
        .await?;
        write(
            db,
            services,
            manager,
            "commerce.sales.counter_sale.undo",
            json!({"company_id":1,"id":order,"reason":"Customer returned the sale"}),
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
        assert_eq!(credit.lines, original.lines);
        assert_eq!(credit.lines[0].account_id, income);
        assert_eq!(credit.tax_lines[0].account_id, tax.account_id);
        ar.configure(db, manager, 1, &json!({"income_account_id":income}))
            .await?;
        ar.update_tax_code(
            db,
            manager,
            1,
            tax.tax_code_id,
            &json!({"account_id":tax.account_id}),
        )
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
            "PASS counter 106 inclusive, cash 70 less 10 change, card 46, Undo, auto issue {auto}, reordered {reorder}"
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
        if first {
            let delivery: i64 = {
                let client = db.get().await?;
                client.execute(
                    "WITH prior AS (
                       INSERT INTO finance_receivables_sales_orders
                         (tenant_id, company_id, order_id, order_number, revision, status, part_count, facts, issue_date)
                       SELECT tenant_id, company_id, copy.id, copy.number, 2, copy.status,
                              part_count, facts, issue_date
                       FROM finance_receivables_sales_orders
                       CROSS JOIN (VALUES (90001, 'old', 'cancelled'),
                                          (90002, 'replacement', 'confirmed')) copy(id, number, status)
                       WHERE tenant_id=1 AND company_id=1 AND order_id=$1
                       RETURNING tenant_id,company_id,order_id
                     ) INSERT INTO finance_receivables_conversions(tenant_id,company_id,order_id,quotation_id)
                       SELECT tenant_id,company_id,order_id,$2 FROM prior", &[&id,&q],
                ).await?;
                client
                    .query_one(
                        "SELECT id FROM finance_receivables_sales_deliveries
                     WHERE tenant_id=1 AND company_id=1 AND order_id=$1",
                        &[&id],
                    )
                    .await?
                    .get(0)
            };
            let credit = ar.create_draft(db,manager,1,&json!({
                "kind":"credit_note","customer_id":doc.customer_id,"credited_document_id":doc.id,
                "issue_date":doc.issue_date,"description":"Cancelled sale",
                "lines":[{"description":"Counter item","quantity":"1","unit_price":"100.00",
                          "tax_code_id":doc.lines[0].tax_code_id}]
            })).await?;
            assert!(ar
                .invoice_sales_delivery(db, manager, 1, delivery, None)
                .await
                .is_err());
            ar.issue_document(db, manager, 1, credit.id).await?;
            let request = json!({
                "kind":"invoice", "customer_id":doc.customer_id,
                "source_kind":"commerce/quotation", "source_id":q,
                "lines":[{"description":"Counter item","quantity":"1","unit_price":"100.00",
                          "tax_code_id":doc.lines[0].tax_code_id}]
            });
            assert!(ar.create_draft(db, manager, 1, &request).await.is_err());
            assert!(ar
                .invoice_sales_delivery(db, manager, 1, delivery, None)
                .await
                .is_err());
            db.get()
                .await?
                .execute(
                    "UPDATE finance_receivables_sales_orders
                     SET status='cancelled'
                     WHERE tenant_id=1 AND company_id=1 AND order_id=$1",
                    &[&id],
                )
                .await?;
            assert!(ar.create_draft(db, manager, 1, &request).await.is_err());
            let mut replacement_request = request;
            replacement_request["source_kind"] = json!("commerce/sales_order");
            replacement_request["source_id"] = json!(90002);
            let replacement = ar
                .create_draft(db, manager, 1, &replacement_request)
                .await?;
            let replacement = ar.issue_document(db, manager, 1, replacement.id).await?;
            assert_ne!(replacement.id, doc.id);
            assert_eq!(replacement.total, doc.total);
            assert_eq!(replacement.tax_total, doc.tax_total);
            assert!(ar
                .create_draft(db, manager, 1, &replacement_request)
                .await
                .is_err());
            let history = ar.sales_orders(db, manager, 1, 0, 100).await?;
            for (order, invoice) in [(id, doc.id), (90002, replacement.id)] {
                assert_eq!(
                    history
                        .iter()
                        .find(|s| s.order_id == order)
                        .unwrap()
                        .invoice_ids,
                    vec![invoice]
                );
            }
            println!("PASS full credit releases coverage only after the billed order is cancelled");
        }
    }

    let history = ar.sales_orders(db, manager, 1, 0, 100).await?;
    let datasets = Receivables::evidence_datasets();
    assert_eq!(datasets.len(), 36);
    for (name, count) in [("setup", 1), ("conversion", 4), ("counter_sale", 3)] {
        assert!(datasets.contains(&name));
        let page = ar.evidence_page(db, manager, 1, name, None, None).await?;
        assert_eq!(page.rows.len(), count);
        if name == "counter_sale" {
            assert!(!page.fields.contains(&"posted"));
            assert!(!page.fields.contains(&"undone"));
        }
        for row in page.rows {
            let field = |key: &str| &row[page.fields.iter().position(|&f| f == key).unwrap()];
            assert_eq!(field("tenant_id"), 1);
            assert_eq!(field("company_id"), 1);
            match name {
                "setup" => {
                    assert_eq!(field("counter_cash_account_id"), cash);
                    assert_eq!(field("counter_card_account_id"), bank);
                    assert!(field("counter_qr_account_id").is_null());
                }
                "conversion" => {
                    assert!(field("order_id").is_number());
                    let order = history
                        .iter()
                        .find(|s| field("order_id") == s.order_id)
                        .unwrap();
                    assert_eq!(field("quotation_id"), order.quotation_id.unwrap());
                }
                _ => {
                    let sale = history
                        .iter()
                        .find(|s| field("order_id") == s.order_id)
                        .unwrap();
                    let settlement = sale.counter_settlement.as_ref().unwrap();
                    for key in ["payment_ids", "invoice_id", "credit_id"] {
                        assert_eq!(field(key), &settlement[key]);
                    }
                }
            }
        }
    }
    println!(
        "PASS auditor evidence includes converted orders, posting accounts and settlement links"
    );
    Ok(())
}
