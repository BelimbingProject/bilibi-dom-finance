//! A register sent in batches. Staging never creates an open item: each batch
//! is retained as sent, and reconciling reads them back as one source.
use super::{
    classification::{classifications, Classified, FIELD},
    refuse,
    source::{check_currency, csv_rows, trimmed},
    Batch, Result, Subledger,
};
use crate::{Approval, Ledger, OpeningContext, Preparer};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

const EVIDENCE: &str = "source_evidence";
/// What a batch keeps of its input, besides the field that explains its rows.
const RETAINED: &[&str] = &[
    "source_reference",
    "currency_code",
    "csv",
    "series_id",
    "replaces_batch_id",
    "reason",
    "part",
    "part_count",
];

impl Subledger {
    /// The register's own explanatory field: its account classifications, or
    /// the evidence of its rows.
    fn explained_by(&self) -> &'static str {
        if self.control.is_some() {
            FIELD
        } else {
            EVIDENCE
        }
    }

    fn stage_payload(&self, input: &Value) -> Result<Value> {
        let mut value = input.clone();
        if let Some(object) = value.as_object_mut() {
            object.retain(|key, _| key == self.explained_by() || RETAINED.contains(&key.as_str()));
        }
        value["source_reference"] = json!(trimmed(input, "source_reference"));
        if self.control.is_some() {
            value[FIELD] = json!(classifications(input)?);
        }
        Ok(value)
    }

    async fn stages(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        reference: &str,
    ) -> Result<Vec<(i64, Value)>> {
        Ok(c
            .query(
                &self.sql("SELECT part,payload FROM {t}_opening_stages WHERE tenant_id=$1 AND company_id=$2 AND source_reference=$3 ORDER BY part"),
                &[&s.tenant(), &company, &reference],
            )
            .await?
            .iter()
            .map(|row| (i64::from(row.get::<_, i32>(0)), row.get(1)))
            .collect())
    }

    /// Checks a batch against the ones already kept under its reference, and
    /// answers the review and whether this very batch is already kept.
    /// `sibling` judges each other batch of the source.
    pub async fn review_stage(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
        batch: &Batch<'_>,
        sibling: impl Fn(&Value) -> Result<()> + Send,
    ) -> Result<(Value, bool)> {
        let payload = self.stage_payload(input)?;
        if payload.to_string().len() > 262144 {
            return Err(refuse(
                "csv",
                "the encoded source batch is too large; split it into smaller batches",
            ));
        }
        let stages = self.stages(c, s, company, batch.reference).await?;
        let mut kept = false;
        for (part, existing) in &stages {
            let same = *part == batch.part;
            if stage_manifest(existing) != stage_manifest(&payload)
                || (same && *existing != payload)
            {
                return Err(refuse(
                    "source_reference",
                    "already identifies different source bytes or register instructions; use a new source reference",
                ));
            }
            if !same {
                sibling(existing)?;
            }
            kept |= same;
        }
        let parts: Vec<i64> = stages.iter().map(|(part, _)| *part).collect();
        Ok((
            json!({"state":"previewed","source_reference":batch.reference,"part":batch.part,"part_count":batch.count,"received_parts":parts,"rows":batch.rows.len()-1,"already_staged":kept,"posts":false,"settleable":false}),
            kept,
        ))
    }

    /// Checks and reviews a batch of a source that classifies its opening
    /// accounts. `header` judges the file's first row.
    pub async fn review_classified_stage(
        &self,
        ledger: &Ledger,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
        header: impl Fn(&[String]) -> bool + Send,
    ) -> Result<Value> {
        let control = self.control.ok_or(Error::Internal)?;
        let batch = Batch::read(input)?;
        batch.check_rows(batch.rows.first().is_some_and(|row| header(row)))?;
        let book = ledger.get_book_on(c, s, company).await?;
        check_currency(input, &book)?;
        let classified = classifications(input)?;
        let opening = ledger.opening_context_on(c, s, company).await?;
        let chart = ledger.list_accounts_on(c, s, company).await?;
        Classified::check(control, &classified, &opening, &chart, &book)?;
        let (review, kept) = self
            .review_stage(c, s, company, input, &batch, |_| Ok(()))
            .await?;
        if !kept {
            self.refuse_reconciled(c, s, company, batch.reference)
                .await?;
        }
        Ok(review)
    }

    /// A reference that was reconciled takes no more batches.
    pub async fn refuse_reconciled(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        reference: &str,
    ) -> Result<()> {
        if c.query_opt(
            &self.sql("SELECT id FROM {t}_opening_batches WHERE tenant_id=$1 AND company_id=$2 AND source_reference=$3"),
            &[&s.tenant(), &company, &reference],
        )
        .await?
        .is_some()
        {
            return Err(refuse(
                "source_reference",
                "has already been reconciled; use a new source reference",
            ));
        }
        Ok(())
    }

    /// Keeps the reviewed batch. An identical retry is a no-op.
    pub async fn keep_stage(
        &self,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        input: &Value,
        mut review: Value,
    ) -> Result<Value> {
        if review["already_staged"] != true {
            let (tenant, actor) = (s.tenant(), s.user());
            let imp = s.impersonator().map(|p| p.user());
            let reference = trimmed(input, "source_reference").to_owned();
            let part = input["part"].as_i64().unwrap_or(0) as i32;
            let payload = self.stage_payload(input)?;
            let insert = self.sql("INSERT INTO {t}_opening_stages(tenant_id,company_id,source_reference,part,payload,recorded_by_user_id,recorded_by_impersonator_id) VALUES($1,$2,$3,$4,$5,$6,$7) RETURNING to_jsonb({t}_opening_stages)");
            let kind = format!("{}.opening_stage", self.audit);
            tx.mutate(move |sql| {
                Box::pin(async move {
                    let new: Value = sql
                        .query_one(
                            &insert,
                            &[&tenant, &company, &reference, &part, &payload, &actor, &imp],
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
        }
        review["state"] = json!("committed");
        Ok(review)
    }

    /// The input to reconcile: as sent, or the retained batches read back as
    /// one source. A caller cannot change what the batches were kept with.
    pub async fn resolve(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<Value> {
        if input["staged"] != true {
            return Ok(input.clone());
        }
        let reference = trimmed(input, "source_reference");
        let stages = self.stages(c, s, company, reference).await?;
        let first = stages
            .first()
            .ok_or_else(|| refuse("source_reference", "has no staged batches"))?
            .1
            .clone();
        if stages.len() as i64 != first["part_count"].as_i64().unwrap_or(0)
            || stages
                .iter()
                .enumerate()
                .any(|(index, (part, _))| *part != index as i64 + 1)
        {
            return Err(refuse(
                "source_reference",
                "has missing batches; stage every batch before reconciliation",
            ));
        }
        let changed = || {
            refuse(
                "source_reference",
                "does not match the staged register instructions",
            )
        };
        for key in ["currency_code", "series_id", "replaces_batch_id", "reason"] {
            if !input[key].is_null() && input[key] != first[key] {
                return Err(changed());
            }
        }
        if self.control.is_some()
            && !input[FIELD].is_null()
            && classifications(input)? != classifications(&first)?
        {
            return Err(changed());
        }
        if input["csv"].as_str().is_some_and(|v| !v.is_empty()) {
            return Err(refuse("csv", "leave empty when reconciling staged batches"));
        }
        if self.control.is_none()
            && !input[EVIDENCE].is_null()
            && input[EVIDENCE].as_array().is_none_or(|m| !m.is_empty())
        {
            return Err(refuse(
                EVIDENCE,
                "leave empty when reconciling retained source batches",
            ));
        }
        let mut evidence = Vec::new();
        let mut combined = String::new();
        let mut header: Option<Vec<String>> = None;
        for (_, payload) in &stages {
            if let Some(items) = payload[EVIDENCE].as_array() {
                evidence.extend(items.iter().cloned());
            }
            let mut rows = csv_rows(payload["csv"].as_str().unwrap_or(""))
                .map_err(|_| refuse("csv", "cannot read retained batch"))?
                .into_iter();
            let own = rows.next().unwrap_or_default();
            match &header {
                None => {
                    append(&mut combined, &own);
                    header = Some(own);
                }
                Some(header) if *header != own => {
                    return Err(refuse("csv", self.mixed_headers));
                }
                Some(_) => {}
            }
            rows.for_each(|row| append(&mut combined, &row));
        }
        let mut resolved = first;
        resolved["csv"] = json!(combined);
        if self.control.is_none() {
            resolved[EVIDENCE] = json!(evidence);
        }
        resolved["staged"] = json!(true);
        resolved["override_reason"] = input["override_reason"].clone();
        Ok(resolved)
    }

    /// Reconciling approves the work of whoever prepared the opening entry
    /// and, for a staged source, of whoever kept a batch.
    pub async fn approval(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        opening: &OpeningContext,
        input: &Value,
    ) -> Result<Approval> {
        let mut approval = opening.approval(
            self.module,
            input["override_reason"].as_str().map(str::to_owned),
        );
        if input["staged"] == true {
            let reference = trimmed(input, "source_reference");
            for row in c
                .query(
                    &self.sql("SELECT DISTINCT recorded_by_user_id,recorded_by_impersonator_id FROM {t}_opening_stages WHERE tenant_id=$1 AND company_id=$2 AND source_reference=$3"),
                    &[&s.tenant(), &company, &reference],
                )
                .await?
            {
                approval.prepared_by.push(Preparer {
                    user_id: row.get(0),
                    impersonator_id: row.get(1),
                });
            }
        }
        Ok(approval)
    }
}

/// What every batch of one source agrees on.
fn stage_manifest(payload: &Value) -> Value {
    let mut value = payload.clone();
    if let Some(object) = value.as_object_mut() {
        for own in [EVIDENCE, "csv", "part"] {
            object.remove(own);
        }
    }
    value
}

fn append(csv: &mut String, row: &[String]) {
    for (index, cell) in row.iter().enumerate() {
        if index > 0 {
            csv.push(',');
        }
        csv.push('"');
        csv.push_str(&cell.replace('"', "\"\""));
        csv.push('"');
    }
    csv.push('\n');
}
