//! Split receipts and split bills must both come to the order total.
use super::*;
use bilibi_finance_payables::{AllocationInput, MatchApproval, NewPayment};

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
                          {"description": "Adhesive", "quantity": "3", "unit": "kg", "unit_price": "0.33"}]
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
        let p = self.payables;
        // A one-cent exception cannot authorize two cents on retry.
        let pending = self
            .bill(vendor_id, "BILL-PENDING", line_id, "1.5", "0.51")
            .await?;
        let approval = |bill: &bilibi_finance_payables::Document| MatchApproval {
            held_event_id: bill.match_events.last().unwrap().id,
            reason: "Supplier agreed this price for this delivery".into(),
        };
        p.approve_match_exception(self.db, admin, COMPANY, pending.id, &approval(&pending))
            .await?;
        let exact = self
            .bill(vendor_id, "BILL-ROUND", line_id, "1.5", "0.50")
            .await?;
        assert_eq!(exact.match_status.as_deref(), Some("matched"));

        let retry = p
            .post_document(self.db, manager, COMPANY, pending.id)
            .await?;
        assert_eq!(retry.match_status.as_deref(), Some("held"));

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
        // The first bill's agreed discount belongs to it alone.
        self.post_receipt(po_id, adhesive, "3").await?;
        let discounted = self
            .bill(vendor_id, "BILL-DISCOUNT", adhesive, "1.5", "0.40")
            .await?;
        p.approve_match_exception(
            self.db,
            admin,
            COMPANY,
            discounted.id,
            &approval(&discounted),
        )
        .await?;
        let posted = p
            .post_document(self.db, manager, COMPANY, discounted.id)
            .await?;
        assert_eq!(posted.status, "posted");
        let rest = self
            .bill(vendor_id, "BILL-AFTER-DISCOUNT", adhesive, "1.5", "0.49")
            .await?;
        assert_eq!(rest.match_status.as_deref(), Some("matched"));
        println!("PASS approval covers only the original price difference and leaves later bills at the order price");
        println!("PASS split bills 0.50 + 0.49, payment reversal, debit and rebill, split receipts billed at 0.99");
        Ok(())
    }
}
