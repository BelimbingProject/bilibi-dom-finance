//! A reconciled register: reading where conversion stands, retrying or
//! correcting an import, and recording who approved what.
use super::{
    classification::{classifications, eligible},
    merged, refuse,
    source::trimmed,
    Result, Source, Subledger,
};
use crate::{Book, EntryOwner, Ledger, Money, OpeningContext};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Refuses replacing a register whose items were settled or used since.
pub const DEPENDENTS: &str = "reverse dependent settlements, write-offs, depreciation and disposals, and cancel pending requests or notes before correcting the register";

/// What a person approves: the source in the book's currency against one
/// opening entry.
pub struct Reviewed<'a> {
    pub source: &'a Source<'a>,
    pub book: &'a Book,
    pub opening: &'a OpeningContext,
    pub input: &'a Value,
    pub approval: Value,
}

impl Reviewed<'_> {
    /// The review of a register, with the module's own `facts` about it.
    pub fn review(self, facts: Value) -> Value {
        let (input, entry) = (self.input, &self.opening.entry);
        let review = json!({
            "state": "previewed",
            "replaces_batch_id": input["replaces_batch_id"],
            "reason": input["reason"],
            "staged": input["staged"] == true,
            "conversion_date": entry.entry_date.to_string(),
            "entry_id": entry.id,
            "entry_number": entry.entry_number,
            "source_reference": self.source.reference,
            "currency_code": self.book.currency_code,
            "minor_units": self.book.minor_units,
            "posts": false,
            "approval": self.approval,
            "already_imported": false,
        });
        merged(review, [facts])
    }
}

impl Subledger {
    /// Where conversion stands: the approved opening entry, the batches kept
    /// and reconciled, the decisions, and one page of imported items.
    pub async fn context(
        &self,
        ledger: &Ledger,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        let opening = ledger.opening_context_on(c, s, company).await?;
        let book = ledger.get_book_on(c, s, company).await?;
        let after = input["items_after"].as_i64().unwrap_or(0);
        let limit = input["limit"].as_i64().unwrap_or(200).clamp(1, 500);
        let tenant = s.tenant();
        let mut items: Vec<Value> = c.query(&self.sql("SELECT to_jsonb(i) FROM {t}_opening_items i WHERE tenant_id=$1 AND company_id=$2 AND id>$3 ORDER BY id LIMIT $4"), &[&tenant, &company, &after, &(limit + 1)]).await?.iter().map(|row| row.get(0)).collect();
        let more = items.len() as i64 > limit;
        items.truncate(limit as usize);
        let next = items.last().filter(|_| more).map(|i| i["id"].clone());
        let total: i64 = c
            .query_opt(
                &self.sql(
                    "SELECT count(*) FROM {t}_opening_items WHERE tenant_id=$1 AND company_id=$2",
                ),
                &[&tenant, &company],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        let batch = c.query_opt(&self.sql("SELECT to_jsonb(b) || jsonb_build_object('state','reconciled') FROM {t}_opening_batches b WHERE tenant_id=$1 AND company_id=$2 ORDER BY id DESC LIMIT 1"), &[&tenant, &company]).await?.map(|r| r.get::<_, Value>(0));
        let stages = self.list(c, s, company, "SELECT to_jsonb(s)-'payload'||jsonb_build_object('part_count',payload->'part_count','csv_bytes',octet_length(payload->>'csv')) FROM {t}_opening_stages s WHERE tenant_id=$1 AND company_id=$2 ORDER BY id").await?;
        let decisions = self.list(c, s, company, "SELECT to_jsonb(d) FROM {t}_opening_decisions d WHERE tenant_id=$1 AND company_id=$2 ORDER BY id").await?;
        let mut context = json!({"opening":opening,"book":book,"batch":batch,"stages":stages,"decisions":decisions,"items":items,"item_count":total,"items_next":next});
        if self.control.is_some() {
            context["opening_accounts"] = ledger
                .list_accounts_on(c, s, company)
                .await?
                .into_iter()
                .filter(eligible)
                .map(|account| json!({"id":account.id,"code":account.code,"name":account.name,"account_type":account.account_type,"opening_balance":opening.balance(account.id)}))
                .collect();
            context["stage_sources"] = json!(self.list(c, s, company, "SELECT jsonb_build_object('source_reference',source_reference,'opening_account_classifications',payload->'opening_account_classifications') FROM (SELECT DISTINCT ON (source_reference) source_reference,payload,id FROM {t}_opening_stages WHERE tenant_id=$1 AND company_id=$2 ORDER BY source_reference,id DESC) source ORDER BY id").await?);
        }
        Ok(context)
    }

    async fn list(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        text: &str,
    ) -> Result<Vec<Value>> {
        Ok(c.query(&self.sql(text), &[&s.tenant(), &company])
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect())
    }

    /// The batch already reconciled under this reference, when the call is an
    /// exact retry of it. `same_batch` and `same_review` compare what only the
    /// module's register carries.
    pub async fn retried(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        source: &Source<'_>,
        input: &Value,
        same_batch: impl Fn(&Value) -> bool + Send,
        same_review: impl Fn(&Value) -> bool + Send,
    ) -> Result<Option<Value>> {
        let Some(row) = c.query_opt(&self.sql("SELECT to_jsonb(b) || jsonb_build_object('state','reconciled') FROM {t}_opening_batches b WHERE tenant_id=$1 AND company_id=$2 AND source_reference=$3"), &[&s.tenant(), &company, &source.reference]).await? else {
            return Ok(None);
        };
        let batch: Value = row.get(0);
        if batch["source_reference"] != source.reference
            || batch["source_csv"] != source.csv
            || !same_batch(&batch)
        {
            return Err(refuse("source_reference", self.already_imported));
        }
        let id = batch["id"].as_i64().ok_or(Error::Invalid)?;
        if let Some(row) = c.query_opt(&self.sql("SELECT review FROM {t}_opening_decisions WHERE tenant_id=$1 AND company_id=$2 AND batch_id=$3"), &[&s.tenant(), &company, &id]).await? {
            let review: Value = row.get(0);
            if review["replaces_batch_id"] != input["replaces_batch_id"]
                || review["reason"] != input["reason"]
                || !same_review(&review)
                || (self.control.is_some() && classifications(&review)? != classifications(input)?)
            {
                return Err(refuse("source_reference", self.other_instructions));
            }
        }
        Ok(Some(batch))
    }

    /// The register this import replaces: none for a first import, else the
    /// current one, named with a reason and staged for someone else's
    /// approval. The module then refuses it if its items were used.
    pub async fn replacement(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Option<Value>> {
        let current = c
            .query_opt(
                &self.sql("SELECT to_jsonb(b) FROM {t}_opening_batches b WHERE tenant_id=$1 AND company_id=$2 ORDER BY id DESC LIMIT 1"),
                &[&s.tenant(), &company],
            )
            .await?
            .map(|r| r.get::<_, Value>(0));
        match (current, input["replaces_batch_id"].as_i64()) {
            (None, None) => Ok(None),
            (Some(batch), Some(id)) if batch["id"] == id => {
                if input["staged"] != true {
                    return Err(refuse(
                        "source_reference",
                        "stage the correction for independent approval before reconciliation",
                    ));
                }
                let reason = trimmed(input, "reason");
                if reason.is_empty() || reason.chars().count() > 500 || reason.contains('\0') {
                    return Err(refuse(
                        "reason",
                        "must contain 1 to 500 characters without null characters",
                    ));
                }
                Ok(Some(batch))
            }
            _ => Err(refuse(
                "replaces_batch_id",
                "must name the current register when correcting an import; retain the prior source and use a new source reference",
            )),
        }
    }

    /// Each source row belongs to one current register.
    pub async fn refuse_reused_rows(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        rows: &[Value],
        input: &Value,
    ) -> Result<()> {
        let source_ids: Vec<&str> = rows
            .iter()
            .filter_map(|r| r["source_id"].as_str())
            .collect();
        if c.query_opt(&self.sql("SELECT i.id FROM {t}_opening_items i WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.source_id=ANY($3::text[]) AND i.batch_id<>COALESCE($4::bigint,0::bigint) AND NOT EXISTS(SELECT 1 FROM {t}_opening_decisions d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.replaces_batch_id=i.batch_id) LIMIT 1"), &[&s.tenant(), &company, &source_ids, &input["replaces_batch_id"].as_i64()]).await?.is_some() {
            return Err(refuse(
                "csv",
                "a source ID is already used by another opening register",
            ));
        }
        Ok(())
    }

    /// The controls the replaced register recognized; the correction must
    /// recognize every one of them again.
    pub async fn replaced_controls(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        replaced: Option<&Value>,
        balances: &BTreeMap<i64, Money>,
    ) -> Result<BTreeSet<i64>> {
        let Some(batch) = replaced else {
            return Ok(BTreeSet::new());
        };
        let id = batch["id"].as_i64().ok_or(Error::Invalid)?;
        let controls: BTreeSet<i64> = c.query(&self.sql("SELECT (r->>'account_id')::bigint FROM {t}_opening_decisions d CROSS JOIN LATERAL jsonb_array_elements(d.review->'reconciliation') r WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.batch_id=$3"), &[&s.tenant(), &company, &id]).await?.iter().map(|row| row.get(0)).collect();
        if controls.iter().any(|id| !balances.contains_key(id)) {
            return Err(refuse(
                "csv",
                "a correction must retain every previously recognized opening account and its balance",
            ));
        }
        Ok(controls)
    }

    /// Recognizes each opening account as explained by this batch, taking over
    /// from the batch it replaces on the `replaced` accounts.
    #[allow(clippy::too_many_arguments)]
    pub async fn recognize(
        &self,
        ledger: &Ledger,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        batch: &Value,
        input: &Value,
        balances: BTreeMap<i64, Money>,
        replaced: &BTreeSet<i64>,
    ) -> Result<()> {
        let owner = EntryOwner {
            module: self.module.into(),
            record: format!("opening:{}", batch["id"]),
        };
        let previous = input["replaces_batch_id"]
            .as_i64()
            .map(|id| format!("opening:{id}"));
        for (account, balance) in balances {
            let previous = previous.as_deref().filter(|_| replaced.contains(&account));
            ledger
                .replace_opening_recognition_on(tx, s, company, &owner, previous, account, balance)
                .await?;
        }
        Ok(())
    }

    /// Keeps what was approved, by whom and why, and answers the reconciled
    /// batch.
    pub async fn record_decision(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        mut batch: Value,
        input: &Value,
        mut review: Value,
    ) -> Result<Value> {
        let (tenant, actor) = (s.tenant(), s.user());
        let imp = s.impersonator().map(|p| p.user());
        let batch_id = batch["id"].as_i64().ok_or(Error::Invalid)?;
        let replaces = input["replaces_batch_id"].as_i64();
        let reason = input["reason"].as_str().map(str::trim).map(str::to_owned);
        let effective = batch["conversion_date"].as_str().unwrap_or("").to_owned();
        if let Some(rows) = review.as_object_mut().and_then(|r| r.remove("rows")) {
            review["row_count"] = json!(rows.as_array().map_or(0, Vec::len));
        }
        let approval = review["approval"].clone();
        let insert = self.sql("INSERT INTO {t}_opening_decisions(tenant_id,company_id,batch_id,replaces_batch_id,reason,review,approval,recorded_by_user_id,recorded_by_impersonator_id,effective_date) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10::text::date) RETURNING to_jsonb({t}_opening_decisions)");
        let kind = format!("{}.opening_decision", self.audit);
        tx.mutate(move |sql| {
            Box::pin(async move {
                let new: Value = sql
                    .query_one(
                        &insert,
                        &[
                            &tenant, &company, &batch_id, &replaces, &reason, &review, &approval,
                            &actor, &imp, &effective,
                        ],
                    )
                    .await?
                    .get(0);
                let id = new["id"].as_i64().ok_or(Error::Invalid)?;
                Ok((
                    (),
                    vec![Change {
                        kind,
                        id,
                        old: Value::Null,
                        new,
                    }],
                ))
            })
        })
        .await?;
        batch["state"] = json!("reconciled");
        Ok(batch)
    }

    /// Refuse settlement before Bilibi owns processing, independently of the
    /// original historical document date retained for aging.
    pub async fn check_settlement_date(
        &self,
        c: &dyn OperationClient,
        tenant: i64,
        company: i64,
        document: i64,
        date: Date,
        field: &'static str,
    ) -> Result<()> {
        if c.query_opt(&self.sql("SELECT i.id FROM {t}_opening_items i JOIN {t}_opening_decisions d ON d.replaces_batch_id=i.batch_id AND d.tenant_id=$1 AND d.company_id=$2 WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=$3"), &[&tenant, &company, &document]).await?.is_some() {
            return Err(refuse(
                field,
                "belongs to a replaced opening register; use the replacement record",
            ));
        }
        if c.query_opt(&self.sql("SELECT i.id FROM {t}_opening_items i JOIN {t}_opening_batches b ON b.id=i.batch_id AND b.tenant_id=$1 AND b.company_id=$2 WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=$3 AND b.conversion_date>$4::text::date"), &[&tenant, &company, &document, &date.to_string()]).await?.is_some() {
            return Err(refuse(
                field,
                "cannot be settled before the conversion date",
            ));
        }
        Ok(())
    }
}
