//! Split receipts and split bills must both come to the order total.
use super::*;
use bilibi_finance_payables::{AllocationInput, NewPayment};

impl Walkthrough<'_> {
    pub(super) async fn rounding(
        &mut self,
        supplier_id: i64,
        vendor_id: i64,
        bank: i64,
    ) -> Result<()> {
        let (services, manager, admin) = (self.services, self.manager, self.admin);
        let po = write(
            self.db,
            services,
            manager,
            "supply_chain.purchasing.order.create",
            json!({
                "company_id": COMPANY, "supplier_id": supplier_id, "currency_code": "MYR",
                "lines": [{"description": "Sealant", "quantity": "3", "unit": "kg", "unit_price": "0.33"},
                          {"description": "Resin", "quantity": "3", "unit": "kg", "unit_price": "0.33"},
                          {"description": "Adhesive", "quantity": "6", "unit": "kg", "unit_price": "0.33"}]
            }),
        )
        .await?;
        let other = po["record"]["lines"][1]["id"].as_i64().unwrap();
        let adhesive = po["record"]["lines"][2]["id"].as_i64().unwrap();
        let po_id = po["record"]["id"].as_i64().unwrap();
        let line_id = po["record"]["lines"][0]["id"].as_i64().unwrap();
        for (step, scope) in [("submit", manager), ("approve", admin), ("send", manager)] {
            let order = read_op(
                self.db,
                services,
                manager,
                "supply_chain.purchasing.order.get",
                json!({"company_id": COMPANY, "order_id": po_id}),
            )
            .await?;
            let mut input = json!({"company_id": COMPANY, "order_id": po_id});
            if step != "submit" {
                input["expected_revision"] = order["record"]["revision"].clone();
            }
            let key = format!("supply_chain.purchasing.order.{step}");
            write(self.db, services, scope, &key, input).await?;
        }
        self.post_receipt(po_id, line_id, "3").await?;
        let exact = self
            .bill(vendor_id, "BILL-ROUND", line_id, "1.5", "0.50")
            .await?;
        assert_eq!(exact.match_status.as_deref(), Some("matched"));

        // Rounding each bill independently would charge a cent too much.
        let over = self
            .bill(vendor_id, "BILL-CENT", line_id, "1.5", "0.50")
            .await?;
        assert_eq!(over.match_status.as_deref(), Some("held"));
        let held = &over.match_events.last().unwrap().lines[0].exceptions;
        assert!(
            held.len() == 1 && held[0].code == "price_differs",
            "{held:?}"
        );
        let balance = self
            .bill(vendor_id, "BILL-BALANCE", line_id, "1.5", "0.49")
            .await?;
        assert_eq!(balance.match_status.as_deref(), Some("matched"));

        let payment = NewPayment {
            payment_date: date(2026, 12, 20),
            vendor_id: Some(vendor_id),
            supplier_key: None,
            paid_from_account_id: bank,
            exchange_rate: None,
            reference: Some("Split bill".into()),
            description: None,
            allocations: vec![
                AllocationInput {
                    document_id: exact.id,
                    amount: Money::parse("0.50", self.units)?,
                },
                AllocationInput {
                    document_id: balance.id,
                    amount: Money::parse("0.49", self.units)?,
                },
            ],
            already_paid: true,
        };
        let p = self.payables;
        let request = p
            .submit_payment(self.db, manager, COMPANY, &payment)
            .await?;
        let paid = p
            .approve_payment(self.db, admin, COMPANY, request.id)
            .await?;
        p.reverse_payment(self.db, manager, COMPANY, paid.id, date(2026, 12, 21), None)
            .await?;
        for allocation in &payment.allocations {
            let bill = p
                .get_document(self.db, manager, COMPANY, allocation.document_id)
                .await?;
            assert_eq!(bill.outstanding, Some(allocation.amount));
        }
        self.post_debit_note(
            balance.id,
            line_id,
            "DN-BALANCE",
            Decimal::new(15, 1),
            "0.49",
        )
        .await?;
        let replacement = self
            .bill(vendor_id, "BILL-AGAIN", line_id, "1.5", "0.49")
            .await?;
        assert_eq!(replacement.match_status.as_deref(), Some("matched"));

        // Undo the first half out of order. The remaining bill took 0.49.
        self.post_debit_note(exact.id, line_id, "DN-FIRST", Decimal::new(15, 1), "0.50")
            .await?;
        let first = self
            .bill(vendor_id, "BILL-FIRST-AGAIN", line_id, "1.5", "0.50")
            .await?;
        assert_eq!(first.match_status.as_deref(), Some("matched"));

        self.post_receipt(po_id, other, "1.5").await?;
        self.post_receipt(po_id, other, "1.5").await?;
        let whole = self
            .bill(vendor_id, "BILL-WHOLE", other, "3", "0.99")
            .await?;
        assert_eq!(whole.match_status.as_deref(), Some("matched"));
        self.post_debit_note(whole.id, other, "DN-HALF", Decimal::new(15, 1), "0.49")
            .await?;
        let reopened = self.offered(json!({"order_line_ids":[other]})).await?;
        assert_eq!(reopened[0]["quantity_left"], "1.5");

        self.post_receipt(po_id, adhesive, "6").await?;
        let mut first_and_third = Vec::new();
        for (number, amount) in [
            ("BILL-ADHESIVE-1", "0.50"),
            ("BILL-ADHESIVE-2", "0.49"),
            ("BILL-ADHESIVE-3", "0.50"),
            ("BILL-ADHESIVE-4", "0.49"),
        ] {
            let bill = self
                .bill(vendor_id, number, adhesive, "1.5", amount)
                .await?;
            assert_eq!(bill.match_status.as_deref(), Some("matched"));
            if amount == "0.50" {
                first_and_third.push(bill.id);
            }
        }
        for (bill, number) in first_and_third
            .into_iter()
            .zip(["DN-ADHESIVE-1", "DN-ADHESIVE-3"])
        {
            self.post_debit_note(bill, adhesive, number, Decimal::new(15, 1), "0.50")
                .await?;
        }
        let reopened = self.offered(json!({"order_line_ids":[adhesive]})).await?;
        assert_eq!(reopened[0]["quantity_left"], "3");
        assert_eq!(reopened[0]["price_carry"], "0.01");
        let short = self
            .bill(vendor_id, "BILL-ADHESIVE-SHORT", adhesive, "3", "0.99")
            .await?;
        assert_eq!(short.match_status.as_deref(), Some("held"));
        let held = &short.match_events.last().unwrap().lines[0].exceptions;
        assert!(
            held.len() == 1 && held[0].code == "price_differs",
            "{held:?}"
        );
        let replacement = self
            .bill(vendor_id, "BILL-ADHESIVE-AGAIN", adhesive, "3", "1.00")
            .await?;
        assert_eq!(replacement.match_status.as_deref(), Some("matched"));
        println!("PASS split bills 0.50 + 0.49, payment reversal, debit and rebill, accumulated rounding credits, split receipts billed at 0.99");
        Ok(())
    }
}
