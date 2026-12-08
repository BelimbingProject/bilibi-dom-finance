use super::*;

#[derive(Clone, Copy)]
pub(super) enum SourcePost {
    Run,
    Claim,
}

impl SourcePost {
    fn key(self) -> &'static str {
        match self {
            Self::Run => "finance.payroll.run.post",
            Self::Claim => "finance.payroll.claim.post",
        }
    }
    fn id_field(self) -> &'static str {
        match self {
            Self::Run => "run_id",
            Self::Claim => "claim_id",
        }
    }
    async fn load(
        self,
        service: &Payroll,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
        source_id: i64,
        can_read: bool,
    ) -> Result<Document> {
        service.require_source()?;
        match self {
            Self::Run => {
                let run = source::run(client, scope, company, source_id).await?;
                if !run.finalised {
                    return Err(if can_read {
                        PayrollError::NotFinalised
                    } else {
                        PayrollError::SourceNotFound
                    });
                }
                Ok(Document::Run(run))
            }
            Self::Claim => {
                let claim = source::claims(client, scope, company)
                    .await?
                    .into_iter()
                    .find(|c| c.id == source_id)
                    .ok_or(PayrollError::SourceNotFound)?;
                Ok(Document::Claim(claim))
            }
        }
    }
}

impl WriteHandler for SourcePost {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, POST_POSTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let source_id = id(input, self.id_field()).map_err(failure)?;
            if !can_read {
                authorize(tx_sql, scope, company, bilibi_finance_ledger::POST_ENTRIES)
                    .await
                    .map_err(failure)?;
                authorize(tx_sql, scope, company, bilibi_finance_ledger::VIEW)
                    .await
                    .map_err(failure)?;
            }
            let doc = self
                .load(service, tx_sql, scope, company, source_id, can_read)
                .await
                .map_err(failure)?;
            let prepared = service
                .prepare_post_on(tx_sql, scope, company, doc, can_read)
                .await
                .map_err(failure)?;
            let ledger_review = service
                .ledger
                .preview_post_entry_on(
                    client,
                    scope,
                    company,
                    &prepared.entry,
                    &bilibi_finance_ledger::PostOptions {
                        owner: Some(prepared.owner.clone()),
                        ..Default::default()
                    },
                )
                .await
                .map_err(|e| {
                    failure(hide_ledger_error(e, PayrollError::SourceNotFound, can_read))
                })?;
            let identity = prepared.document.source();
            let review = json!({
                "company_id": company,
                "source_kind": identity.kind,
                "source_id": identity.id,
                "source_reference": identity.reference,
                "total": prepared.total.to_string(),
                "ledger": ledger_review,
            });
            fence(client, self.key(), input, &review, false).await?;
            let review = if can_read {
                let mut out = review;
                out["ledger"] = redact_ledger_preview(out["ledger"].take());
                out
            } else {
                json!({
                    "company_id": company,
                    self.id_field(): source_id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            authorize(tx.sql(), scope, company, POST_POSTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let source_id = id(input, self.id_field()).map_err(failure)?;
            if !can_read {
                authorize(
                    tx.sql(),
                    scope,
                    company,
                    bilibi_finance_ledger::POST_ENTRIES,
                )
                .await
                .map_err(failure)?;
                authorize(tx.sql(), scope, company, bilibi_finance_ledger::VIEW)
                    .await
                    .map_err(failure)?;
            }
            let doc = self
                .load(service, tx.sql(), scope, company, source_id, can_read)
                .await
                .map_err(failure)?;
            let prepared = service
                .prepare_post_on(tx.sql(), scope, company, doc, can_read)
                .await
                .map_err(failure)?;
            let ledger_review = service
                .ledger
                .preview_post_entry_on(
                    tx.sql(),
                    scope,
                    company,
                    &prepared.entry,
                    &bilibi_finance_ledger::PostOptions {
                        owner: Some(prepared.owner.clone()),
                        ..Default::default()
                    },
                )
                .await
                .map_err(|e| {
                    failure(hide_ledger_error(e, PayrollError::SourceNotFound, can_read))
                })?;
            let identity = prepared.document.source();
            let review = json!({
                "company_id": company,
                "source_kind": identity.kind,
                "source_id": identity.id,
                "source_reference": identity.reference,
                "total": prepared.total.to_string(),
                "ledger": ledger_review,
            });
            fence(tx.sql(), self.key(), input, &review, true).await?;
            let posting = service
                .post_prepared_on(tx, scope, company, prepared)
                .await
                .map_err(|e| {
                    failure(hide_payroll_error(
                        e,
                        PayrollError::SourceNotFound,
                        can_read,
                    ))
                })?;
            let posting = if can_read {
                posting_view(&posting)
            } else {
                json!({ "id": posting.id, "outcome": "posted" })
            };
            Ok(json!({
                "posting": posting,
                "path": can_read.then_some("/finance/payroll"),
            })
            .into())
        })
    }
}

pub(super) struct ReversePosting;

impl WriteHandler for ReversePosting {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            let tx_sql = sql(client)?;
            authorize(tx_sql, scope, company, POST_POSTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx_sql, scope, company, false)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx_sql, scope, company).await?;
            let posting_id = id(input, "posting_id").map_err(failure)?;
            let why = reason(Some(text(input, "reason").map_err(failure)?), true)
                .map_err(failure)?
                .expect("required reason");
            let entry_date = optional_date(input, "entry_date").map_err(failure)?;
            if !can_read {
                authorize(tx_sql, scope, company, bilibi_finance_ledger::POST_ENTRIES)
                    .await
                    .map_err(failure)?;
            }
            let prepared = service
                .prepare_reverse_on(
                    tx_sql, scope, company, posting_id, entry_date, &why, can_read,
                )
                .await
                .map_err(failure)?;
            let ledger_review = service
                .ledger
                .preview_reverse_owned_entry_on(
                    client,
                    scope,
                    company,
                    prepared.entry_id,
                    &prepared.owner,
                    &prepared.ledger_reversal,
                )
                .await
                .map_err(|e| {
                    failure(hide_ledger_error(
                        e,
                        PayrollError::PostingNotFound,
                        can_read,
                    ))
                })?;
            let review = json!({
                "company_id": company,
                "posting_id": prepared.posting.id,
                "source_kind": prepared.posting.source_kind,
                "source_id": prepared.posting.source_id,
                "source_reference": prepared.posting.source_reference,
                "entry_number": prepared.posting.entry_number,
                "reason": prepared.reason,
                "ledger": ledger_review,
            });
            fence(
                client,
                "finance.payroll.posting.reverse",
                input,
                &review,
                false,
            )
            .await?;
            let review = if can_read {
                let mut out = review;
                out["ledger"] = redact_ledger_preview(out["ledger"].take());
                out
            } else {
                json!({
                    "company_id": company,
                    "posting_id": posting_id,
                })
            };
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company = id(input, "company_id").map_err(failure)?;
            authorize(tx.sql(), scope, company, POST_POSTINGS)
                .await
                .map_err(failure)?;
            require_writable(tx.sql(), scope, company, true)
                .await
                .map_err(|e| failure(write_refusal(e)))?;
            let can_read = can_read_view(tx.sql(), scope, company).await?;
            let posting_id = id(input, "posting_id").map_err(failure)?;
            let why = reason(Some(text(input, "reason").map_err(failure)?), true)
                .map_err(failure)?
                .expect("required reason");
            let entry_date = optional_date(input, "entry_date").map_err(failure)?;
            if !can_read {
                authorize(
                    tx.sql(),
                    scope,
                    company,
                    bilibi_finance_ledger::POST_ENTRIES,
                )
                .await
                .map_err(failure)?;
            }
            let prepared = service
                .prepare_reverse_on(
                    tx.sql(),
                    scope,
                    company,
                    posting_id,
                    entry_date,
                    &why,
                    can_read,
                )
                .await
                .map_err(failure)?;
            let ledger_review = service
                .ledger
                .preview_reverse_owned_entry_on(
                    tx.sql(),
                    scope,
                    company,
                    prepared.entry_id,
                    &prepared.owner,
                    &prepared.ledger_reversal,
                )
                .await
                .map_err(|e| {
                    failure(hide_ledger_error(
                        e,
                        PayrollError::PostingNotFound,
                        can_read,
                    ))
                })?;
            let review = json!({
                "company_id": company,
                "posting_id": prepared.posting.id,
                "source_kind": prepared.posting.source_kind,
                "source_id": prepared.posting.source_id,
                "source_reference": prepared.posting.source_reference,
                "entry_number": prepared.posting.entry_number,
                "reason": prepared.reason,
                "ledger": ledger_review,
            });
            fence(
                tx.sql(),
                "finance.payroll.posting.reverse",
                input,
                &review,
                true,
            )
            .await?;
            let posting = service
                .reverse_prepared_on(tx, scope, company, prepared)
                .await
                .map_err(|e| {
                    failure(hide_payroll_error(
                        e,
                        PayrollError::PostingNotFound,
                        can_read,
                    ))
                })?;
            let posting = if can_read {
                posting_view(&posting)
            } else {
                json!({ "id": posting.id, "outcome": "reversed" })
            };
            Ok(json!({
                "posting": posting,
                "path": can_read.then_some("/finance/payroll"),
            })
            .into())
        })
    }
}
