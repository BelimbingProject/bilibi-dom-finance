//! Choosing the order line a bill names: what `order_line.list` leaves to bill
//! as bills are recorded and posted, and the same invoice typed twice.
use super::*;

impl Walkthrough<'_> {
    pub(super) async fn offered(&mut self, input: Value) -> Result<Vec<Value>> {
        let mut input = input;
        input["company_id"] = json!(COMPANY);
        let answer = read_op(
            self.db,
            self.services,
            self.manager,
            "finance.payables.order_line.list",
            input,
        )
        .await?;
        assert_eq!(answer["available"], json!(true));
        Ok(answer["records"].as_array().unwrap().clone())
    }

    pub(super) async fn finance_first(&mut self, vendor: i64, stranger: i64) -> Result<()> {
        let list = read_op(
            self.db,
            self.services,
            self.manager,
            "supply_chain.purchasing.supplier.list",
            json!({"company_id":COMPANY}),
        )
        .await?;
        let supplier = list["records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| {
                v["code"]
                    .as_str()
                    .is_some_and(|code| code.eq_ignore_ascii_case("RET-VEN-1"))
            })
            .ok_or("Finance supplier missing in Purchasing")?["id"]
            .as_i64()
            .unwrap();
        self.choosing(supplier, vendor, stranger).await?;
        println!("PASS supplier first recorded by Finance matches through the order snapshot");
        Ok(())
    }

    pub(super) async fn choosing(
        &mut self,
        supplier: i64,
        vendor: i64,
        stranger: i64,
    ) -> Result<()> {
        let po = write(
            self.db,
            self.services,
            self.manager,
            "supply_chain.purchasing.order.create",
            json!({"company_id": COMPANY, "supplier_id": supplier, "currency_code": "MYR", "lines": [
                {"description": "Copper Pipe", "quantity": "8", "unit": "m", "unit_price": "12.50"},
                {"description": "Copper Elbow", "quantity": "20", "unit": "pcs", "unit_price": "1.20"}
            ]}),
        )
        .await?;
        let order = po["record"]["id"].as_i64().unwrap();
        let pipe = po["record"]["lines"][0]["id"].as_i64().unwrap();
        for (step, scope) in [
            ("submit", self.manager),
            ("approve", self.admin),
            ("send", self.manager),
        ] {
            let now = read_op(
                self.db,
                self.services,
                self.manager,
                "supply_chain.purchasing.order.get",
                json!({"company_id": COMPANY, "order_id": order}),
            )
            .await?;
            let mut input = json!({"company_id": COMPANY, "order_id": order});
            if step != "submit" {
                input["expected_revision"] = now["record"]["revision"].clone();
            }
            let key = format!("supply_chain.purchasing.order.{step}");
            write(self.db, self.services, scope, &key, input).await?;
        }
        self.post_receipt(order, pipe, "6").await?;

        let of_order = json!({"vendor_id": vendor, "order_id": order});
        let lines = self.offered(of_order.clone()).await?;
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0]["order_line_id"], json!(pipe));
        assert_eq!(lines[0]["billing"], "to_bill");
        assert_eq!(lines[0]["quantity_left"], "6");
        assert_eq!(lines[0]["description"], "Copper Pipe");
        assert_eq!(lines[0]["supplier_known"], json!(true));
        assert_eq!(lines[1]["billing"], "not_received");
        assert_eq!(lines[1]["quantity_left"], "20");
        assert_eq!(lines[1]["quantity_without_hold"], "0");
        assert!(self
            .offered(json!({"vendor_id": stranger, "order_id": order}))
            .await?
            .is_empty());
        let found = self
            .offered(json!({"vendor_id": vendor, "search": "copper PIPE"}))
            .await?;
        assert_eq!(found.len(), 1);
        println!("PASS an order's lines are offered to its own supplier only: 6 of 8 received, 6 to bill");

        // A draft is waiting, so nothing is left; correcting it leaves it out.
        let line = json!({"description": "Copper Pipe", "account_id": self.account_id, "amount": "75.00", "order_line_id": pipe, "quantity": "6"});
        let typed = json!({"company_id": COMPANY, "vendor_id": vendor, "party_document_number": format!("TYPED-{order}-1"), "document_date": "2026-12-20", "lines": [line]});
        let mut wrong = typed.clone();
        wrong["vendor_id"] = json!(stranger);
        let refusal = write(
            self.db,
            self.services,
            self.manager,
            "finance.payables.bill.create",
            wrong,
        )
        .await
        .unwrap_err();
        assert!(
            refusal
                .to_string()
                .contains("Choose an order for the supplier"),
            "{refusal}"
        );
        let first = write(
            self.db,
            self.services,
            self.manager,
            "finance.payables.bill.create",
            typed.clone(),
        )
        .await?;
        let first = first["record"]["id"].as_i64().unwrap();
        let waiting = &self.offered(json!({"order_line_ids": [pipe]})).await?[0];
        assert_eq!(waiting["waiting_quantity"], "6");
        assert_eq!(waiting["quantity_left"], "2");
        assert_eq!(waiting["billing"], "not_received");
        let correcting = json!({"order_line_ids": [pipe], "except_document_id": first});
        assert_eq!(self.offered(correcting).await?[0]["quantity_left"], "6");

        // Simulate a saved draft whose supplier link no longer matches, then
        // an upgrade with neither half of the link retained by migration 022.
        let sql = "UPDATE finance_payables_order_lines SET supplier_id=$3 WHERE tenant_id=1 AND company_id=$1 AND order_id=$2";
        self.db
            .get()
            .await?
            .execute(sql, &[&COMPANY, &order, &(supplier + 1000000)])
            .await?;
        assert!(self.offered(of_order.clone()).await?.is_empty());
        let refusal = self
            .payables
            .approve_document(self.db, self.admin, COMPANY, first)
            .await
            .unwrap_err();
        assert!(matches!(
            refusal,
            bilibi_finance_payables::PayablesError::Invalid(_)
        ));
        self.db
            .get()
            .await?
            .execute(sql, &[&COMPANY, &order, &Option::<i64>::None])
            .await?;
        self.db.get().await?.execute("UPDATE finance_payables_vendors SET order_supplier_id=NULL WHERE tenant_id=1 AND company_id=$1 AND id=$2",&[&COMPANY,&vendor]).await?;
        assert!(self.offered(of_order.clone()).await?.is_empty());
        write(
            self.db,
            self.services,
            self.manager,
            "supply_chain.purchasing.order.refresh_suppliers",
            json!({"company_id":COMPANY}),
        )
        .await?;
        drain_events(self.pool, self.db, self.services, self.admin).await?;
        assert_eq!(self.offered(of_order).await?.len(), 2);
        println!("PASS wrong supplier refused, saved draft checked again, missing links restored by Purchasing");

        let posted = self
            .payables
            .approve_document(self.db, self.admin, COMPANY, first)
            .await?;
        assert_eq!(posted.status, "posted");
        assert_eq!(posted.match_status.as_deref(), Some("matched"));

        // The same goods on a second invoice number: recorded, never posted.
        let mut twice = typed;
        twice["party_document_number"] = json!(format!("TYPED-{order}-2"));
        let second = write(
            self.db,
            self.services,
            self.manager,
            "finance.payables.bill.create",
            twice,
        )
        .await?;
        let second = second["record"]["id"].as_i64().unwrap();
        let approved = self
            .payables
            .approve_document(self.db, self.admin, COMPANY, second)
            .await?;
        assert_eq!(approved.status, "approved");
        let held = self
            .payables
            .post_document(self.db, self.manager, COMPANY, second)
            .await?;
        assert_eq!(held.status, "held");
        assert!(held.document_number.is_none());
        let codes: Vec<&str> = held.match_events.last().unwrap().lines[0]
            .exceptions
            .iter()
            .map(|e| e.code.as_str())
            .collect();
        assert!(codes.contains(&"quantity_exceeds_received"), "{codes:?}");
        // On the Finance-first pass, both vendors have a real supplier ID.
        // Recreate an old cross-supplier bill without rewriting its history.
        if let Some(other) = self.db.get().await?.query_one(
            "SELECT order_supplier_id FROM finance_payables_vendors WHERE tenant_id=1 AND company_id=$1 AND id=$2",
            &[&COMPANY, &stranger],
        ).await?.get::<_, Option<i64>>(0) {
            self.db.get().await?.execute(sql, &[&COMPANY,&order,&other]).await?;
            assert!(matches!(
                self.payables.post_document(self.db,self.manager,COMPANY,second).await,
                Err(bilibi_finance_payables::PayablesError::Invalid(_))
            ));
            let issues = self.db.get().await?.query(
                "SELECT document_id FROM finance_payables_bill_supplier_issues
                 WHERE tenant_id=1 AND company_id=$1 AND order_id=$2 ORDER BY document_id",
                &[&COMPANY,&order]
            ).await?;
            assert_eq!(issues.iter().map(|r| r.get::<_,i64>(0)).collect::<Vec<_>>(), vec![first,second]);
            self.db.get().await?.execute(sql, &[&COMPANY,&order,&supplier]).await?;
            println!("PASS posting rechecks supplier ownership on a held bill and reports both affected bills");
        }
        println!("PASS the same 6 billed again on another invoice is held: {codes:?}");
        Ok(())
    }
}
