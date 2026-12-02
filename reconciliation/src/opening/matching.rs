//! Opening bank bridge context reads and opening-item matching/unmatching.
use super::{invalid, FX_HEADER, HEADER};
use crate::*;
use bilibi_agent_api::OperationClient;
use bilibi_database::Change;
use rust_decimal::Decimal;
use serde_json::{json, Value};

impl Reconciliation {
    pub(crate) async fn opening_context(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        self.authorize_on(c, s, company, VIEW).await?;
        let account = input["bank_account_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or_else(|| invalid("bank_account_id", "choose a bank account"))?;
        let row = c
            .query_opt(
                "SELECT id,name,ledger_account_id,currency_code,book_currency_code,active \
                 FROM finance_reconciliation_bank_accounts \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                &[&s.tenant(), &company, &account],
            )
            .await?
            .ok_or(ReconciliationError::BankAccountNotFound)?;
        let opening = self.ledger.opening_context_on(c, s, company).await?;
        let book = self.ledger.get_book_on(c, s, company).await?;
        let currency_code: String = row.get(3);
        let book_currency_code: String = row.get(4);
        let is_foreign = currency_code != book_currency_code;
        let minor_units = currency::minor_units_for_op(c, &book, &currency_code).await?;
        let spot_rate = if is_foreign {
            match self
                .ledger
                .lookup_exchange_rate_on(
                    c,
                    s,
                    company,
                    &currency_code,
                    &book.currency_code,
                    currency::SPOT_RATE_TYPE,
                    opening.entry.entry_date,
                    None,
                )
                .await
            {
                Ok(found) => Some(json!({
                    "rate": found.rate.normalize().to_string(),
                    "effective_date": found.effective_date.to_string(),
                })),
                Err(_) => None,
            }
        } else {
            None
        };
        let bridge = self.current_opening_bridge(c, s, company, account).await?;
        let items = if let Some(id) = bridge.as_ref().and_then(|b| b["id"].as_i64()) {
            c.query(
                "SELECT to_jsonb(i) FROM finance_reconciliation_opening_items i \
                 WHERE tenant_id=$1 AND company_id=$2 AND bridge_id=$3 ORDER BY id",
                &[&s.tenant(), &company, &id],
            )
            .await?
            .iter()
            .map(|r| r.get::<_, Value>(0))
            .collect::<Vec<_>>()
        } else {
            vec![]
        };
        Ok(json!({
            "account": {
                "id": account,
                "name": row.get::<_, String>(1),
                "ledger_account_id": row.get::<_, i64>(2),
                "currency_code": currency_code,
                "book_currency_code": book_currency_code,
                "minor_units": minor_units,
                "is_foreign": is_foreign,
                "active": row.get::<_, bool>(5),
            },
            "opening": opening,
            "book": book,
            "spot_rate": spot_rate,
            "bridge": bridge,
            "items": items,
            "header": HEADER,
            "fx_header": FX_HEADER,
        }))
    }

    pub(crate) async fn opening_current(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        self.authorize_on(c, s, company, VIEW).await?;
        let account = input["bank_account_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or_else(|| invalid("bank_account_id", "choose a bank account"))?;
        if c.query_opt(
            "SELECT id FROM finance_reconciliation_bank_accounts WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&s.tenant(), &company, &account],
        )
        .await?
        .is_none()
        {
            return Err(ReconciliationError::BankAccountNotFound);
        }
        Ok(json!({
            "bridge_id": self
                .current_opening_bridge(c, s, company, account)
                .await?
                .and_then(|bridge| bridge["id"].as_i64())
        }))
    }

    pub(crate) async fn prepare_opening_match(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        self.authorize_on(c, s, company, MANAGE_MATCHES).await?;
        let tenant = s.tenant();
        let company_row = c
            .query_opt(
                "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE NOWAIT",
                &[&tenant, &company],
            )
            .await?
            .ok_or(ReconciliationError::CompanyNotFound)?;
        if company_row.get::<_, String>(0) == "archived" {
            return Err(ReconciliationError::CompanyArchived);
        }
        let account = input["bank_account_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or(ReconciliationError::InvalidOption)?;
        let item = input["opening_item_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or(ReconciliationError::InvalidOption)?;
        let line = input["statement_line_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or(ReconciliationError::InvalidOption)?;
        let item_row = c
            .query_opt(
                "SELECT i.source_id,to_char(i.item_date,'YYYY-MM-DD'),i.description,i.amount,\
                        to_char(b.conversion_date,'YYYY-MM-DD'),i.exchange_rate,i.functional_amount,\
                        b.currency_code,b.book_currency_code \
                 FROM finance_reconciliation_opening_items i \
                 JOIN finance_reconciliation_opening_bridges b ON b.id=i.bridge_id \
                 WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.id=$3 AND b.bank_account_id=$4 \
                   AND NOT EXISTS (SELECT 1 FROM finance_reconciliation_opening_bridges r WHERE r.replaces_bridge_id=b.id)",
                &[&tenant, &company, &item, &account],
            )
            .await?
            .ok_or_else(|| {
                invalid(
                    "opening_item_id",
                    "choose a current opening item for this account",
                )
            })?;
        let line_row = c
            .query_opt(
                "SELECT to_char(line_date,'YYYY-MM-DD'),description,amount \
                 FROM finance_reconciliation_statement_lines \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND bank_account_id=$4",
                &[&tenant, &company, &line, &account],
            )
            .await?
            .ok_or(ReconciliationError::StatementLineNotFound)?;
        if c.query_opt("SELECT x.id FROM finance_reconciliation_match_lines x JOIN finance_reconciliation_match_events e ON e.match_id=x.match_id AND e.action='matched' WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.statement_line_id=$3 AND NOT EXISTS (SELECT 1 FROM finance_reconciliation_match_events u WHERE u.match_id=x.match_id AND u.action='unmatched')", &[&tenant,&company,&line]).await?.is_some() {
            return Err(ReconciliationError::StatementLineMatched);
        }
        if c.query_opt("SELECT x.id FROM finance_reconciliation_match_opening_items x JOIN finance_reconciliation_match_events e ON e.match_id=x.match_id AND e.action='matched' WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.opening_item_id=$3 AND NOT EXISTS (SELECT 1 FROM finance_reconciliation_match_events u WHERE u.match_id=x.match_id AND u.action='unmatched')", &[&tenant,&company,&item]).await?.is_some() {
            return Err(invalid("opening_item_id", "is already matched"));
        }
        let source_amount = statements::stored(item_row.get(3))?;
        let line_amount = statements::stored(line_row.get(2))?;
        if source_amount != line_amount {
            return Err(ReconciliationError::Unbalanced {
                statement_side: line_amount,
                ledger_side: source_amount,
            });
        }
        let line_date: String = line_row.get(0);
        let conversion_date: String = item_row.get(4);
        if line_date < conversion_date {
            return Err(invalid(
                "statement_line_id",
                "must be on or after the conversion date",
            ));
        }
        let item_rate: Decimal = item_row.get(5);
        let func_amount = statements::stored(item_row.get(6))?;
        let currency_code: String = item_row.get(7);
        let book_currency_code: String = item_row.get(8);
        Ok(json!({
            "bank_account_id": account,
            "opening_item_id": item,
            "source_id": item_row.get::<_, String>(0),
            "item_date": item_row.get::<_, String>(1),
            "item_description": item_row.get::<_, String>(2),
            "amount": source_amount,
            "currency_code": currency_code,
            "book_currency_code": book_currency_code,
            "exchange_rate": item_rate.normalize().to_string(),
            "functional_amount": func_amount,
            "statement_line_id": line,
            "statement_date": line_date,
            "statement_description": line_row.get::<_, String>(1),
            "posts": false,
        }))
    }

    pub(crate) async fn match_opening_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Match> {
        let review = self
            .prepare_opening_match(tx.sql(), s, company, input)
            .await?;
        let account = review["bank_account_id"].as_i64().ok_or(Error::Internal)?;
        let line_id = review["statement_line_id"]
            .as_i64()
            .ok_or(Error::Internal)?;
        let item_id = review["opening_item_id"].as_i64().ok_or(Error::Internal)?;
        let line = matching::find_line(tx.sql(), s.tenant(), company, line_id)
            .await?
            .ok_or(ReconciliationError::StatementLineNotFound)?;
        let id = matching::insert(
            tx,
            s.tenant(),
            company,
            people(s),
            account,
            &[line],
            &[],
            Some("Opening item".into()),
        )
        .await?;
        let tenant = s.tenant();
        tx.mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        "INSERT INTO finance_reconciliation_match_opening_items (tenant_id,company_id,match_id,opening_item_id) VALUES ($1,$2,$3,$4) RETURNING id",
                        &[&tenant, &company, &id, &item_id],
                    )
                    .await?;
                Ok((
                    (),
                    vec![Change {
                        kind: "finance.reconciliation.match_opening_item".into(),
                        id: row.get(0),
                        old: Value::Null,
                        new: json!({"company_id":company,"match_id":id,"opening_item_id":item_id}),
                    }],
                ))
            })
        })
        .await?;
        matching::find(tx.sql(), s.tenant(), company, id)
            .await?
            .ok_or_else(|| Error::Internal.into())
    }

    pub(crate) async fn prepare_opening_unmatch(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        self.authorize_on(c, s, company, MANAGE_MATCHES).await?;
        let tenant = s.tenant();
        let row = c
            .query_opt(
                "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR UPDATE NOWAIT",
                &[&tenant, &company],
            )
            .await?
            .ok_or(ReconciliationError::CompanyNotFound)?;
        if row.get::<_, String>(0) == "archived" {
            return Err(ReconciliationError::CompanyArchived);
        }
        let id = input["match_id"]
            .as_i64()
            .filter(|v| *v > 0)
            .ok_or(ReconciliationError::InvalidOption)?;
        let reason = matching::unmatch_reason(input["reason"].as_str())
            .map_err(|e| ReconciliationError::Invalid(vec![e]))?;
        let row = c
            .query_opt(
                "SELECT m.bank_account_id,m.match_number,e.event_number \
                 FROM finance_reconciliation_matches m \
                 JOIN finance_reconciliation_match_events e ON e.match_id=m.id AND e.action='matched' \
                 WHERE m.tenant_id=$1 AND m.company_id=$2 AND m.id=$3 \
                   AND EXISTS (SELECT 1 FROM finance_reconciliation_match_opening_items x WHERE x.match_id=m.id)",
                &[&tenant, &company, &id],
            )
            .await?
            .ok_or(ReconciliationError::MatchNotFound)?;
        if c.query_opt("SELECT id FROM finance_reconciliation_match_events WHERE tenant_id=$1 AND company_id=$2 AND match_id=$3 AND action='unmatched'", &[&tenant,&company,&id]).await?.is_some() {
            return Err(ReconciliationError::MatchNotStanding);
        }
        let account: i64 = row.get(0);
        let number: i64 = row.get(1);
        let matched: i64 = row.get(2);
        if c.query_opt("SELECT e.id FROM finance_reconciliation_reconciliation_events e JOIN finance_reconciliation_reconciliations r ON r.id=e.reconciliation_id WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.bank_account_id=$3 AND e.action='finalised' AND e.through_match_event_number >= $4 LIMIT 1", &[&tenant,&company,&account,&matched]).await?.is_some() {
            return Err(ReconciliationError::MatchFinalised);
        }
        Ok(json!({
            "match_id": id,
            "match_number": number,
            "bank_account_id": account,
            "reason": reason,
            "posts": false,
        }))
    }

    pub(crate) async fn unmatch_opening_on(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Match> {
        let review = self
            .prepare_opening_unmatch(tx.sql(), s, company, input)
            .await?;
        let id = review["match_id"].as_i64().ok_or(Error::Internal)?;
        let reason = review["reason"].as_str().ok_or(Error::Internal)?.to_owned();
        matching::record_unmatch(tx, s.tenant(), company, people(s), id, reason).await?;
        matching::find(tx.sql(), s.tenant(), company, id)
            .await?
            .ok_or_else(|| Error::Internal.into())
    }
}
