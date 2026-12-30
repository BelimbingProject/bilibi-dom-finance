//! Settling an opening credit: applied to an open document, refunded, or a
//! settlement reversed. Events are append-only and post, when they post, in
//! the transaction that records them.
use super::{merged, refuse, source, Refusal, Result, Subledger};
use crate::{
    Account, Approval, EntryOwner, Ledger, LedgerError, NewEntry, NewLine, PostOptions, Preparer,
    Reversal,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};

/// A subledger whose register can hold credits, and what its settlement
/// records are called. Every value is a constant of the module, never input.
#[derive(Debug)]
pub struct CreditSubledger {
    pub register: &'static Subledger,
    /// The document column that says `opening_credit`.
    pub kind: &'static str,
    /// The document column that holds its ledger entry number.
    pub entry_number: &'static str,
    /// Whose credit it is: `supplier` or `customer`.
    pub party: &'static str,
    /// The amounts a settlement row keeps, besides what every module's does.
    pub amounts: &'static [&'static str],
}

/// What every settlement row keeps, whichever module's it is.
const COLUMNS: &[&str] = &[
    "settlement_number",
    "kind",
    "credit_item_id",
    "credit_document_id",
    "target_document_id",
    "effective_date",
    "cash_account_id",
    "reference",
    "reverses_settlement_id",
    "entry_id",
    "entry_number",
    "review",
    "actor_user_id",
    "actor_impersonator_id",
    "audit_trace_id",
    "audit_action",
];

/// The record an input names under `key`.
pub fn record_id(input: &Value, key: &'static str) -> Result<i64> {
    input[key]
        .as_i64()
        .filter(|v| *v > 0)
        .ok_or_else(|| refuse(key, "must identify a record"))
}

/// The reference and date a settlement is recorded under.
pub struct Instructions<'a> {
    /// `apply`, `refund` or `reverse`.
    pub action: &'a str,
    pub reference: &'a str,
    pub day: Date,
    pub input: &'a Value,
}

impl<'a> Instructions<'a> {
    pub fn read(action: &'a str, input: &'a Value) -> Result<Self> {
        let reference = source::reference(input, "reference")?;
        let day: Date = input["effective_date"]
            .as_str()
            .ok_or_else(|| refuse("effective_date", "is required"))?
            .parse()
            .map_err(|_| refuse("effective_date", "must be YYYY-MM-DD"))?;
        if day.year() < 1 {
            return Err(refuse("effective_date", "must be in year 0001 or later"));
        }
        Ok(Self {
            action,
            reference,
            day,
            input,
        })
    }

    fn approval(&self, module: &str) -> Approval {
        Approval {
            source: module.into(),
            action: format!("credit_{}", self.action),
            subject_type: "credit_settlement".into(),
            subject_id: 0,
            subject: self.reference.into(),
            prepared_by: vec![],
            override_reason: self.input["override_reason"].as_str().map(str::to_owned),
        }
    }
}

/// What the instructions turn out to be: an exact retry, or a new event.
pub enum Opened<'a> {
    Recorded(Box<PreparedSettlement>),
    New(CreditEvent<'a>),
}

/// A new event: the credit it draws on, and the settlement it reverses.
pub struct CreditEvent<'a> {
    pub instructions: Instructions<'a>,
    pub original: Option<Value>,
    pub credit: i64,
    /// The credit document with its `source` facts, item and batch.
    pub facts: Value,
}

impl CreditEvent<'_> {
    /// The person who imported the credit, whose work the settlement approves.
    pub fn importer(&self) -> Result<Preparer> {
        Ok(Preparer {
            user_id: self.facts["batch"]["recorded_by_user_id"]
                .as_i64()
                .ok_or(Error::Internal)?,
            impersonator_id: self.facts["batch"]["recorded_by_impersonator_id"].as_i64(),
        })
    }

    /// The document the credit is applied to, when it is applied.
    pub fn target(&self) -> Result<Option<i64>> {
        self.party_to("target_document_id", "apply")
    }

    /// The account a refund moves through, when it is refunded.
    pub fn cash(&self) -> Result<Option<i64>> {
        self.party_to("cash_account_id", "refund")
    }

    fn party_to(&self, key: &'static str, action: &str) -> Result<Option<i64>> {
        match &self.original {
            Some(event) => Ok(event[key].as_i64()),
            None if self.instructions.action == action => {
                record_id(self.instructions.input, key).map(Some)
            }
            None => Ok(None),
        }
    }
}

/// What the module decided about a new event.
pub struct SettlementDraft {
    pub target: Option<i64>,
    pub cash: Option<i64>,
    /// The control accounts it settles, which may be inactive by now.
    pub controls: Vec<i64>,
    pub preparers: Vec<Preparer>,
    /// The entry's lines; none when nothing moves between accounts.
    pub lines: Vec<NewLine>,
    pub chart: Vec<Account>,
    /// The amounts recorded with the event and shown in its review.
    pub amounts: Value,
    /// What only the review shows.
    pub review: Value,
}

/// A checked settlement, ready to review and to record.
pub struct PreparedSettlement {
    pub review: Value,
    data: Value,
    entry: Option<NewEntry>,
    options: PostOptions,
    original: Option<Value>,
    approval: Approval,
    existing: Option<Value>,
}

impl CreditSubledger {
    fn owner(&self, number: i64) -> EntryOwner {
        EntryOwner {
            module: self.register.module.into(),
            record: format!("credit_settlement:{number}"),
        }
    }

    fn original_owner(&self, event: &Value) -> Result<EntryOwner> {
        Ok(self.owner(event["settlement_number"].as_i64().ok_or(Error::Internal)?))
    }

    /// Finds the credit the instructions draw on. The reference identifies one
    /// set of instructions for good.
    pub async fn open<'a>(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        instructions: Instructions<'a>,
    ) -> Result<Opened<'a>> {
        let t = self.register;
        let Instructions {
            action,
            reference,
            day,
            input,
        } = instructions;
        if let Some(row) = c.query_opt(&t.sql("SELECT to_jsonb(e) FROM {t}_settlements e WHERE tenant_id=$1 AND company_id=$2 AND reference=$3"), &[&s.tenant(), &company, &reference]).await? {
            let event: Value = row.get(0);
            if event["review"]["input"] != *input || event["kind"] != action {
                return Err(refuse(
                    "reference",
                    "already identifies different settlement instructions",
                ));
            }
            return Ok(Opened::Recorded(Box::new(PreparedSettlement {
                review: json!({"already_recorded":true,"event":event}),
                data: Value::Null,
                entry: None,
                options: PostOptions::default(),
                original: None,
                approval: instructions.approval(t.module),
                existing: Some(event),
            })));
        }
        let original = if action == "reverse" {
            let number = record_id(input, "settlement_id")?;
            let event: Value = c.query_opt(&t.sql("SELECT to_jsonb(e) FROM {t}_settlements e WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind<>'reverse' AND NOT EXISTS(SELECT 1 FROM {t}_settlements r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.reverses_settlement_id=e.id)"), &[&s.tenant(), &company, &number]).await?.ok_or_else(|| refuse("settlement_id", "was not found or has already been reversed"))?.get(0);
            if day.to_string().as_str() < event["effective_date"].as_str().unwrap_or("") {
                return Err(refuse(
                    "effective_date",
                    "cannot precede the original settlement",
                ));
            }
            Some(event)
        } else {
            None
        };
        let credit = original
            .as_ref()
            .and_then(|event| event["credit_document_id"].as_i64())
            .unwrap_or_else(|| record_id(input, "credit_document_id").unwrap_or(0));
        let facts = c
            .query_opt(
                &format!("{} AND d.{}='opening_credit'", t.sql("SELECT to_jsonb(d)||jsonb_build_object('source',i.source_facts,'item_id',i.id,'batch',jsonb_build_object('id',b.id,'source_reference',b.source_reference,'currency_code',b.currency_code,'conversion_date',b.conversion_date,'entry_id',b.entry_id,'entry_number',b.entry_number,'recorded_by_user_id',b.recorded_by_user_id,'recorded_by_impersonator_id',b.recorded_by_impersonator_id,'recorded_at',b.recorded_at)) FROM {t}_documents d JOIN {t}_opening_items i ON i.tenant_id=$1 AND i.company_id=$2 AND i.document_id=d.id JOIN {t}_opening_batches b ON b.tenant_id=$1 AND b.company_id=$2 AND b.id=i.batch_id WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$3"), self.kind),
                &[&s.tenant(), &company, &credit],
            )
            .await?
            .ok_or_else(|| {
                refuse(
                    "credit_document_id",
                    format!("must identify a {} credit of the current company", self.party),
                )
            })?
            .get(0);
        Ok(Opened::New(CreditEvent {
            instructions,
            original,
            credit,
            facts,
        }))
    }

    /// Previews the approval and the posting of a new event, and completes
    /// its review and its record.
    pub async fn prepare(
        &self,
        ledger: &Ledger,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        event: CreditEvent<'_>,
        draft: SettlementDraft,
    ) -> Result<PreparedSettlement> {
        let CreditEvent {
            instructions,
            original,
            credit,
            facts,
        } = event;
        let SettlementDraft {
            target,
            cash,
            controls,
            preparers,
            lines,
            chart,
            amounts,
            review,
        } = draft;
        let approval = Approval {
            subject_id: credit,
            prepared_by: preparers,
            ..instructions.approval(self.register.module)
        };
        let approval_facts = ledger.preview_approval_on(c, s, company, &approval).await?;
        let next: i64 = c
            .query_opt(
                &self.register.sql("SELECT COALESCE(max(settlement_number),0)+1 FROM {t}_settlements WHERE tenant_id=$1 AND company_id=$2"),
                &[&s.tenant(), &company],
            )
            .await?
            .ok_or(Error::Internal)?
            .get(0);
        let options = PostOptions {
            settlement_account_ids: controls.clone(),
            owner: Some(self.owner(next)),
            allow_withdrawn_currencies: true,
            copied: false,
        };
        let entry = (!lines.is_empty()).then(|| NewEntry {
            entry_date: instructions.day,
            description: format!("{} credit {}", capitalized(self.party), instructions.action),
            reference: Some(instructions.reference.into()),
            lines,
        });
        let posting = match (&original, &entry) {
            (Some(event), _) => match event["entry_id"].as_i64() {
                Some(entry) => {
                    ledger
                        .preview_reverse_owned_entry_on(
                            c,
                            s,
                            company,
                            entry,
                            &self.original_owner(event)?,
                            &reversal(instructions.day, instructions.reference),
                        )
                        .await?
                }
                None => Value::Null,
            },
            (None, Some(entry)) => {
                let unowned = PostOptions {
                    owner: None,
                    ..options.clone()
                };
                ledger
                    .preview_post_entry_on(c, s, company, entry, &unowned)
                    .await?
            }
            (None, None) => Value::Null,
        };
        let day = instructions.day.to_string();
        let data = merged(
            json!({
                "settlement_number": next,
                "kind": instructions.action,
                "credit_item_id": facts["item_id"],
                "credit_document_id": credit,
                "target_document_id": target,
                "effective_date": day,
                "cash_account_id": cash,
                "reference": instructions.reference,
                "reverses_settlement_id": original.as_ref().map(|e| e["id"].clone()),
            }),
            [amounts.clone()],
        );
        let review = merged(
            json!({
                "input": instructions.input,
                "action": instructions.action,
                "credit": facts,
                "effective_date": day,
                "controls": chart.into_iter().filter(|a| controls.contains(&a.id) || Some(a.id) == cash).collect::<Vec<_>>(),
                "posts": !posting.is_null(),
                "posting": posting,
                "approval": approval_facts,
                "original": original,
            }),
            [amounts, review],
        );
        Ok(PreparedSettlement {
            review,
            data,
            entry,
            options,
            original,
            approval,
            existing: None,
        })
    }

    /// Records a prepared settlement with its entry, on the write's own
    /// transaction. An exact retry answers the recorded event.
    pub async fn record(
        &self,
        ledger: &Ledger,
        tx: &mut MutationTransaction<'_>,
        s: &Scope,
        company: i64,
        prepared: PreparedSettlement,
    ) -> Result<Value> {
        if let Some(event) = prepared.existing {
            return Ok(event);
        }
        ledger
            .check_approval(tx, s, company, &prepared.approval)
            .await?;
        let mut data = prepared.data;
        let entry = match (&prepared.original, &prepared.entry) {
            (Some(original), _) => match original["entry_id"].as_i64() {
                Some(entry) => {
                    let day = data["effective_date"]
                        .as_str()
                        .and_then(|day| day.parse().ok())
                        .ok_or(Error::Internal)?;
                    let reference = data["reference"].as_str().ok_or(Error::Internal)?;
                    Some(
                        ledger
                            .reverse_owned_entry(
                                tx,
                                s,
                                company,
                                entry,
                                &self.original_owner(original)?,
                                &reversal(day, reference),
                            )
                            .await?,
                    )
                }
                None => None,
            },
            (None, Some(entry)) => Some(
                ledger
                    .post_entry_in(tx, s, company, entry, &prepared.options)
                    .await?,
            ),
            (None, None) => None,
        };
        data["entry_id"] = json!(entry.as_ref().map(|e| e.id));
        data["entry_number"] = json!(entry.as_ref().map(|e| e.entry_number));
        data["review"] = prepared.review;
        data["actor_user_id"] = json!(s.user());
        data["actor_impersonator_id"] = json!(s.impersonator().map(|i| i.user()));
        data["audit_trace_id"] = json!(tx.context().trace_id);
        data["audit_action"] = json!(tx.context().action);
        let tenant = s.tenant();
        let columns: Vec<&str> = COLUMNS.iter().chain(self.amounts).copied().collect();
        let insert = self
            .register
            .sql("INSERT INTO {t}_settlements(tenant_id,company_id,{c}) SELECT $1,$2,x.{x} FROM jsonb_populate_record(NULL::{t}_settlements,$3) x RETURNING to_jsonb({t}_settlements)")
            .replace("{c}", &columns.join(","))
            .replace("{x}", &columns.join(",x."));
        let kind = format!("{}.settlement", self.register.audit);
        Ok(tx
            .mutate(move |sql| {
                Box::pin(async move {
                    let new: Value = sql
                        .query_one(&insert, &[&tenant, &company, &data])
                        .await?
                        .get(0);
                    let id = new["id"].as_i64().ok_or(Error::Internal)?;
                    Ok((
                        new.clone(),
                        vec![Change {
                            kind,
                            id,
                            old: Value::Null,
                            new,
                        }],
                    ))
                })
            })
            .await?)
    }

    /// The entry, opening batch and settlement a report reads up to: the
    /// latest of each, or the three a saved report names together. Refuses
    /// boundaries that would show half of a settlement.
    pub async fn report_pins(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        requested: (Option<i64>, Option<i64>, Option<i64>),
        day: Date,
    ) -> Result<(i64, i64, i64)> {
        let t = self.register;
        let (entry, batch, settlement) = requested;
        if !matches!(requested, (None, None, None) | (Some(_), Some(_), Some(_))) {
            return Err(refuse(
                "through_entry_number",
                "the entry, opening-batch and settlement boundaries must be supplied together",
            ));
        }
        let maxima = c
            .query_opt(
                &t.sql(
                    "SELECT finance_ledger_entry_boundary($1,$2),
                (SELECT COALESCE(max(id),0) FROM {t}_opening_batches WHERE tenant_id=$1 AND company_id=$2),
                (SELECT COALESCE(max(settlement_number),0) FROM {t}_settlements WHERE tenant_id=$1 AND company_id=$2)",
                ),
                &[&s.tenant(), &company],
            )
            .await?
            .ok_or(Error::Internal)?;
        let entry_max: i64 = maxima.get(0);
        let batch_max: i64 = maxima.get(1);
        let settlement_max: i64 = maxima.get(2);
        let entry = entry.unwrap_or(entry_max);
        let batch = batch.unwrap_or(batch_max);
        let pin = settlement.unwrap_or(settlement_max);
        if !(0..=entry_max).contains(&entry) {
            return Err(LedgerError::InvalidOption.into());
        }
        if !(0..=batch_max).contains(&batch) {
            return Err(Refusal::InvalidOption);
        }
        if !(0..=settlement_max).contains(&pin) {
            return Err(refuse(
                "through_settlement_number",
                "is outside the company's settlement stream",
            ));
        }
        let incompatible = c
            .query_opt(
                &t.sql(
                    "SELECT e.id FROM {t}_settlements e WHERE e.tenant_id=$1 AND e.company_id=$2 AND e.effective_date<=$6::text::date AND (
     (e.entry_number IS NOT NULL AND ((e.settlement_number<=$3)<>(e.entry_number<=$4)))
     OR (e.settlement_number<=$3 AND (
       EXISTS(SELECT 1 FROM {t}_opening_items i WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id IN (e.credit_document_id,e.target_document_id) AND i.batch_id>$5)
       OR EXISTS(SELECT 1 FROM {t}_documents item WHERE item.tenant_id=$1 AND item.company_id=$2 AND item.id IN (e.credit_document_id,e.target_document_id) AND (item.{n} IS NULL OR item.{n}>$4))
       OR EXISTS(SELECT 1 FROM {t}_settlements o WHERE o.tenant_id=$1 AND o.company_id=$2 AND o.id=e.reverses_settlement_id AND o.settlement_number>$3)
       OR (e.reverses_settlement_id IS NULL AND EXISTS(SELECT 1 FROM {t}_opening_items i JOIN {t}_opening_decisions x ON x.tenant_id=$1 AND x.company_id=$2 AND x.replaces_batch_id=i.batch_id WHERE i.tenant_id=$1 AND i.company_id=$2 AND i.document_id IN (e.credit_document_id,e.target_document_id) AND x.batch_id<=$5 AND x.effective_date<=$6::text::date) AND NOT EXISTS(SELECT 1 FROM {t}_settlements r WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.reverses_settlement_id=e.id AND r.effective_date<=$6::text::date AND r.settlement_number<=$3 AND (r.entry_number IS NULL OR r.entry_number<=$4)))
     ))
    ) LIMIT 1",
                )
                .replace("{n}", self.entry_number),
                &[&s.tenant(), &company, &pin, &entry, &batch, &day.to_string()],
            )
            .await?
            .is_some();
        if incompatible {
            return Err(refuse(
                "through_settlement_number",
                "the report boundaries split a settlement from its entry, source item or original event, or leave an inactive-batch settlement unneutralized",
            ));
        }
        Ok((entry, batch, pin))
    }

    /// A register whose items took part in a settlement still standing cannot
    /// be replaced.
    pub async fn refuse_settled(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        batch: i64,
    ) -> Result<()> {
        if c.query_opt(&self.register.sql("SELECT e.id FROM {t}_settlements e JOIN {t}_opening_items i ON i.tenant_id=$1 AND i.company_id=$2 AND (i.document_id=e.credit_document_id OR i.document_id=e.target_document_id) WHERE e.tenant_id=$1 AND e.company_id=$2 AND i.batch_id=$3 AND e.kind<>'reverse' AND NOT EXISTS(SELECT 1 FROM {t}_settlements x WHERE x.tenant_id=$1 AND x.company_id=$2 AND x.reverses_settlement_id=e.id) LIMIT 1"), &[&s.tenant(), &company, &batch]).await?.is_some() {
            return Err(refuse(
                "replaces_batch_id",
                "reverse dependent credit applications and refunds through their settlement operation before replacing the register",
            ));
        }
        Ok(())
    }
}

fn reversal(date: Date, reference: &str) -> Reversal {
    Reversal {
        entry_date: date,
        description: "Reverse credit settlement".into(),
        reference: Some(reference.into()),
    }
}

fn capitalized(word: &str) -> String {
    let mut letters = word.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}
