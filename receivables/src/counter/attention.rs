use crate::{ReceivableError as R, VIEW};
use bilibi_database::{Db, Error};
use bilibi_notifications::{TodoBatch, TodoFuture, TodoItem, TodoQuery, TodoRole, TodoSource};
use bilibi_tenancy::Scope;
use std::time::SystemTime;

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

/// The bell reads the requested or selected company, as its current reader.
pub(crate) struct CounterTodos;
impl TodoSource for CounterTodos {
    fn key(&self) -> &'static str {
        super::SALES.kind
    }
    fn role(&self) -> TodoRole {
        TodoRole::Do
    }
    fn label(&self) -> &'static str {
        "Counter sales"
    }
    fn read<'a>(&'a self, db: &'a mut Db, scope: &'a Scope, query: TodoQuery) -> TodoFuture<'a> {
        Box::pin(async move {
            let Some(company) = query
                .company_id
                .or_else(|| scope.current_company().map(|id| id.get()))
            else {
                return Ok(Default::default());
            };
            let client = db.get().await?;
            match bilibi_company::authorize_work_target(&**client, scope, company, VIEW).await {
                Ok(_) => {}
                Err(Error::Unauthorized | Error::Forbidden | Error::NotFound) => {
                    return Err(Error::Forbidden)
                }
                Err(e) => return Err(e),
            }
            // The event is stored to the company day. Retries move attempted_at.
            const WAITING: &str = "WITH sales AS (
                SELECT *, COALESCE(undo_date,sale_date)::timestamp
                    AT TIME ZONE base_company_zone($1,$2) AS since
                FROM finance_receivables_counter_sales
                WHERE tenant_id=$1 AND company_id=$2 AND waiting_reason<>''
            ), waiting AS (
                SELECT * FROM sales WHERE $3::timestamptz IS NULL OR since >= $3
            )";
            let since = query.since.map(SystemTime::from);
            if query.counts_only {
                let count: i64 = client.query_one(
                    &format!("{WAITING} SELECT count(*) FROM (SELECT 1 FROM waiting LIMIT 100) counted"),
                    &[&scope.tenant(), &company, &since],
                ).await?.get(0);
                return Ok(TodoBatch {
                    count: count.min(99) as usize,
                    more: count > 99,
                    ..Default::default()
                });
            }
            let rows = client
                .query(
                    &format!(
                        "{WAITING}
                 SELECT COALESCE(posted->>'order_number',undone->>'order_number',order_id::text),
                    waiting_reason,COALESCE(invoice_id,(SELECT min(document_id)
                        FROM finance_receivables_sale_invoices i WHERE i.tenant_id=s.tenant_id
                        AND i.company_id=s.company_id AND i.order_id=s.order_id)), id, since
                 FROM waiting s ORDER BY attempted_at NULLS FIRST,id LIMIT 100"
                    ),
                    &[&scope.tenant(), &company, &since],
                )
                .await?;
            Ok(TodoBatch {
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
                        Ok(TodoItem {
                            title: format!("Sale #{number} · {reason}"),
                            url,
                            record_kind: super::SALES.kind.into(),
                            record_id: r.get::<_, i64>(3).to_string(),
                            company_id: Some(company),
                            reason,
                            amount: None,
                            due_at: None,
                            since: jiff::Timestamp::try_from(r.get::<_, SystemTime>(4))
                                .map_err(|_| Error::Invalid)?,
                            next: None,
                        })
                    })
                    .collect::<Result<_, Error>>()?,
                oldest_due: None,
                see_all: None,
            })
        })
    }
}
