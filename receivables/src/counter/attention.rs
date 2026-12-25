use crate::{ReceivableError as R, VIEW};
use bilibi_database::{Db, Error};
use bilibi_notifications::{TodoFuture, TodoItem, TodoList, TodoSource};
use bilibi_tenancy::Scope;

pub(super) fn reason(error: &R) -> String {
    match error {
        R::Invalid(fields) => fields
            .first()
            .map(|f| f.message.clone())
            .unwrap_or_default(),
        R::Ledger(bilibi_finance_ledger::LedgerError::Invalid(fields)) => fields
            .first()
            .map(|f| f.message.clone())
            .unwrap_or_default(),
        R::Unauthorized | R::Ledger(bilibi_finance_ledger::LedgerError::Unauthorized) => {
            "Check automation access for sales invoices and payments.".into()
        }
        R::NotConfigured => "Set up Receivables for this company.".into(),
        R::Failed(Error::NotFound) => "Check the order, delivery and return in Events.".into(),
        _ => {
            "The sale was not settled. Check its invoice, receipts and credit note in Receivables."
                .into()
        }
    }
}

/// The bell reads only the selected company, as its current reader.
pub(crate) struct CounterTodos;
impl TodoSource for CounterTodos {
    fn label(&self) -> &'static str {
        "Counter sales"
    }
    fn read<'a>(&'a self, db: &'a mut Db, scope: &'a Scope) -> TodoFuture<'a> {
        Box::pin(async move {
            let Some(company) = scope.current_company().map(|id| id.get()) else {
                return Ok(Default::default());
            };
            let client = db.get().await?;
            match bilibi_company::authorize_work_target(&**client, scope, company, VIEW).await {
                Ok(_) => {}
                Err(Error::Unauthorized | Error::Forbidden | Error::NotFound) => {
                    return Ok(Default::default())
                }
                Err(e) => return Err(e),
            }
            let rows=client.query(
                "SELECT COALESCE(posted->>'order_number',undone->>'order_number',order_id::text),
                    waiting_reason,COALESCE(invoice_id,(SELECT min(document_id)
                        FROM finance_receivables_sale_invoices i WHERE i.tenant_id=s.tenant_id
                        AND i.company_id=s.company_id AND i.order_id=s.order_id))
                 FROM finance_receivables_counter_sales s
                 WHERE tenant_id=$1 AND company_id=$2 AND waiting_reason<>''
                 ORDER BY attempted_at NULLS FIRST,id LIMIT 100",
                &[&scope.tenant(),&company]).await?;
            Ok(TodoList {
                label: self.label().into(),
                count: rows.len().min(99),
                more: rows.len() > 99,
                items: rows
                    .into_iter()
                    .take(5)
                    .map(|r| {
                        let number: String = r.get(0);
                        let reason: String = r.get(1);
                        let url = match r.get::<_, Option<i64>>(2) {
                            _ if reason.contains("Events") => "/system/events".into(),
                            _ if reason.contains("automation access") => "/authz/automation".into(),
                            Some(id) if !reason.contains("settings") => {
                                format!("/finance/receivables/invoices/{id}")
                            }
                            _ => "/finance/receivables/settings".into(),
                        };
                        TodoItem {
                            title: format!("Sale #{number} · {reason}"),
                            url,
                            overdue: false,
                        }
                    })
                    .collect(),
                see_all: None,
            })
        })
    }
}
