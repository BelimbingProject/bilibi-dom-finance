//! Only a loader can supply pre-entry quantities. Deliver its Purchasing v1
//! snapshots through Base Events without depending on the publisher's crate.
use super::*;
use bilibi_base::events::{Events, NewEvent};

const LINE: i64 = 900_101;

impl Walkthrough<'_> {
    async fn snapshot(
        &mut self,
        supplier: i64,
        step: i64,
        received: &str,
        billed: Option<&str>,
        ended: Option<&str>,
    ) -> Result<()> {
        let events = self.services.get::<Events>(bilibi_base::events::SERVICE)?;
        let boundary = self
            .services
            .get::<bilibi_database::MutationBoundary>("base/database.mutations")?;
        let mut tx = boundary
            .begin(
                self.db.get_mut().await?,
                self.manager.mutation_context("walkthrough.order.snapshot"),
            )
            .await?;
        let status = ended.unwrap_or(if received == "0" {
            "sent"
        } else {
            "partially_received"
        });
        let mut line = json!({
            "id": LINE, "quantity": "10", "unit": "kg", "unit_price": "100",
            "currency_code": "MYR", "order_status": status, "received_quantity": received
        });
        if let Some(qty) = billed {
            line["already_billed_quantity"] = json!(qty);
        }
        events
            .record(
                &mut tx,
                NewEvent {
                    name: "supply_chain/purchasing.order_status_changed",
                    subject: "order:900100",
                    key: &format!("walkthrough:history:{step}"),
                    payload: json!({
                        "company_id": COMPANY, "order_id": 900100, "order_number": 900100,
                        "supplier_id": supplier, "currency_code": "MYR", "order_status": status,
                        "part_index": 1, "part_count": 1, "lines": [line]
                    }),
                },
            )
            .await?;
        tx.commit().await?;
        drain_events(self.pool, self.db, self.services, self.admin).await
    }

    pub(super) async fn billing_history(&mut self, supplier: i64, vendor: i64) -> Result<()> {
        let prior = Decimal::new(31251, 4);
        self.snapshot(supplier, 1, "0", Some("3.1251"), None)
            .await?;
        let totals = self
            .payables
            .billed_quantities(self.db, self.manager, COMPANY, &[LINE])
            .await?;
        assert_eq!(totals[&LINE], prior);

        self.snapshot(supplier, 2, "4", None, None).await?;
        let duplicate = self
            .bill(vendor, "BILL-OLD", LINE, "3.1251", "312.51")
            .await?;
        assert_eq!(duplicate.status, "held");
        let line = &duplicate.match_events.last().unwrap().lines[0];
        assert_eq!(line.received_quantity, Some(Decimal::from(4)));
        assert_eq!(line.previously_billed_quantity, prior);
        assert_eq!(line.exceptions.len(), 1);
        assert_eq!(line.exceptions[0].code, "quantity_exceeds_received");

        let remainder = self
            .bill(vendor, "BILL-REST", LINE, "0.8749", "87.49")
            .await?;
        assert_eq!(remainder.status, "posted");
        assert_eq!(remainder.match_status.as_deref(), Some("matched"));
        self.snapshot(supplier, 3, "3", Some("3.1251"), None)
            .await?;
        let flagged = self
            .payables
            .get_document(self.db, self.manager, COMPANY, remainder.id)
            .await?;
        assert_eq!(flagged.match_status.as_deref(), Some("review_needed"));
        assert_eq!(flagged.match_reviews[0].billed_quantity, Decimal::from(4));
        assert_eq!(flagged.match_reviews[0].received_quantity, Decimal::from(3));

        self.snapshot(supplier, 4, "3", None, None).await?;
        self.assert_match(remainder.id, "review_needed").await?;
        let evidence = self
            .payables
            .evidence_page(self.db, self.manager, COMPANY, "order_line", None, None)
            .await?;
        assert_eq!(evidence.fields.last(), Some(&"supplier_id"));
        let exported = evidence
            .rows
            .iter()
            .find(|r| r["order_line_id"] == json!(LINE))
            .unwrap();
        assert_eq!(exported["already_billed_quantity"], json!("3.1251"));
        assert_eq!(exported["supplier_id"], json!(supplier));

        self.snapshot(supplier, 5, "3", Some("0"), None).await?;
        self.assert_match(remainder.id, "matched").await?;
        let cleared = self
            .payables
            .billed_quantities(self.db, self.manager, COMPANY, &[LINE])
            .await?;
        assert_eq!(cleared[&LINE], Decimal::new(8749, 4));

        self.snapshot(supplier, 6, "3", None, Some("closed"))
            .await?;
        for input in [
            json!({"order_id": 900100}),
            json!({"order_line_ids": [LINE]}),
        ] {
            let short = self.offered(input).await?;
            assert_eq!(short.len(), 1, "{short:?}");
            assert_eq!(short[0]["billing"], "billed");
            assert_eq!(short[0]["quantity_left"], "0");
        }
        println!("PASS a closed, short-received order still lists its billed line");

        self.snapshot(supplier, 7, "3", None, Some("cancelled"))
            .await?;
        let closed = &self.offered(json!({"order_line_ids": [LINE]})).await?[0];
        assert_eq!(closed["billing"], "order_not_open");
        assert_eq!(closed["quantity_left"], "0");
        assert_eq!(closed["quantity_without_hold"], "0");
        println!("PASS 10 ordered, 4 received, 3.1251 billed before entry. Duplicate held, 0.8749 matched and reviewed after return.");
        Ok(())
    }
}
