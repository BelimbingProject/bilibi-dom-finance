//! Create company or Create person from the New invoice customer field.
//! The existing `customer.create` operation does the write. The new customer
//! stays selected on the open invoice.
use super::Documents;
use crate::web::{format as f, Written};
use bilibi_database::Result;
use bilibi_finance_ledger::PartnerRight;
use bilibi_tenancy::Scope;
use serde_json::json;

impl Documents {
    pub(super) async fn add_named_customer(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        kind: &str,
        name: &str,
    ) -> Result<()> {
        if name.is_empty() {
            if let Some(form) = &mut self.create {
                form.refuse("customer_id", "can't be blank");
            }
            return Ok(());
        }
        if !self.can_add_customer {
            if let Some(form) = &mut self.create {
                let refusal = if self.needs_customer_right {
                    PartnerRight::CUSTOMER.refusal()
                } else {
                    bilibi_ui::forbidden("add a customer")
                };
                form.refuse("customer_id", &refusal);
            }
            return Ok(());
        }
        let input = if kind == "company" {
            json!({"new_company": {"name": name}, "payment_terms_days": 0})
        } else {
            json!({"new_person": {"name": name, "kind": "human"}, "payment_terms_days": 0})
        };
        match self
            .pages
            .write(
                db,
                scope,
                credential,
                "draft_change",
                "finance.receivables.customer.create",
                input,
            )
            .await?
        {
            Written::Done(record) => {
                let Some(id) = record["id"].as_i64().filter(|id| *id > 0) else {
                    if let Some(form) = &mut self.create {
                        form.refuse("customer_id", "That could not be saved. Please try again.");
                    }
                    return Ok(());
                };
                self.load_choices(db, scope).await?;
                if let Some(form) = &mut self.create {
                    form.customer = id.to_string();
                }
            }
            Written::Invalid(fields) => {
                let message = f::sentences(&fields);
                if let Some(form) = &mut self.create {
                    form.refuse("customer_id", &message);
                }
            }
            Written::Refused(message) => {
                if let Some(form) = &mut self.create {
                    form.refuse("customer_id", &message);
                }
            }
        }
        Ok(())
    }
}
