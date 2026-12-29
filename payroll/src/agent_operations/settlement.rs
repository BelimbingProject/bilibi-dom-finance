//! One decision: select the cash account or identify an existing journal.
use super::*;
use crate::{settlement::Claim, store};
use bilibi_finance_ledger::{company_input, Entry, NewEntry, NewLine, PostOptions};

pub(super) struct Options;
pub(super) struct Settle;
const KEY: &str = "finance.payroll.claim.settle";

pub(super) fn input() -> Value {
    let mut schema = object(
        &["claim_id"],
        json!({
            "company_id":identifier(),"claim_id":identifier(),
            "account_id":identifier(),"entry_id":identifier(),
            "entry_date":{"type":"string","format":"date"},"reference":string(100)
        }),
    );
    company_input::optional(&mut schema);
    schema
}

async fn load(
    tx: &tokio_postgres::Transaction<'_>,
    scope: &Scope,
    input: &Value,
    lock: bool,
) -> Result<(i64, Claim)> {
    let company = company(scope, input)?;
    for capability in [
        VIEW,
        POST_POSTINGS,
        bilibi_finance_ledger::VIEW,
        bilibi_finance_ledger::POST_ENTRIES,
    ] {
        authorize(tx, scope, company, capability).await?;
    }
    require_writable(tx, scope, company, lock)
        .await
        .map_err(write_refusal)?;
    let payroll = OWNER.get().ok_or(Error::Internal)?;
    let claim = payroll
        .settlement_claim(tx, scope, company, id(input, "claim_id")?)
        .await?;
    Ok((company, claim))
}

fn journal(e: &Entry) -> Value {
    json!({"id":e.id,"number":e.entry_number,"date":e.entry_date.to_string(),
        "description":e.description,"reference":e.reference,
        "account_id":e.lines.iter().find(|l|l.credit.is_positive()).map(|l|l.account_id)})
}

impl bilibi_agent_api::ReadHandler for Options {
    fn describes_write(&self) -> Option<&'static str> {
        Some(KEY)
    }
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_transaction(&self) -> bool {
        true
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input = company_input::resolved(scope, input)?;
            let (company, claim) = load(sql(client)?, scope, &input, false)
                .await
                .map_err(failure)?;
            let ledger = &owner()?.ledger;
            let units = ledger
                .get_book_on(client, scope, company)
                .await
                .map_err(|e| failure(e.into()))?
                .minor_units;
            let accounts = claim.accounts().cloned().collect::<Vec<_>>();
            let linked = ledger
                .bank_linked_account_ids_on(client, scope, company)
                .await
                .map_err(|e| failure(e.into()))?;
            let accounts = bilibi_finance_ledger::money_first(accounts, &linked);
            Ok(json!({"claim":claim.original.source_reference,"posting_id":claim.original.id,
                "amount":claim.amount.display(units),"currency":claim.original.currency_code,
                "paid_on":claim.paid_on,"reference":claim.reference,"payable_account_id":claim.payable,
                "accounts":accounts.into_iter().map(|a|json!({"id":a.id,"name":a.name,"code":a.code})).collect::<Vec<_>>(),
                "matches":claim.matches.iter().map(journal).collect::<Vec<_>>()}).into())
        })
    }
}

struct Prepared {
    company: i64,
    claim: Claim,
    link: Option<Entry>,
    post: Option<(NewEntry, PostOptions)>,
    review: Value,
}

async fn prepare(
    tx: &tokio_postgres::Transaction<'_>,
    scope: &Scope,
    input: &Value,
    commit: bool,
) -> bilibi_agent_api::Result<Prepared> {
    let (company, mut claim) = load(tx, scope, input, commit).await.map_err(failure)?;
    let mut review = json!({"company_id":company,"claim_id":claim.original.source_id,
        "posting_id":claim.original.id,"original_entry_id":claim.original.entry_id,
        "predecessor":claim.predecessor,"payable_account_id":claim.payable,
        "amount":claim.amount.amount().to_string(),"currency":claim.original.currency_code});
    let mut link = None;
    let mut post = None;
    if let Some(entry) = optional_id(input, "entry_id").map_err(failure)? {
        if ["account_id", "entry_date", "reference"]
            .iter()
            .any(|k| !input[*k].is_null())
        {
            return Err(bilibi_agent_api::invalid(
                "entry_id",
                "Choose a journal or enter a new payment.",
            ));
        }
        let matched = claim
            .matches
            .drain(..)
            .find(|e| e.id == entry)
            .ok_or_else(|| {
                bilibi_agent_api::invalid(
                    "entry_id",
                    "Choose an unused journal that clears this claim.",
                )
            })?;
        review["link"] = journal(&matched);
        link = Some(matched);
    } else {
        let account = optional_id(input, "account_id")
            .map_err(failure)?
            .filter(|id| claim.accounts().any(|a| a.id == *id))
            .ok_or_else(|| {
                bilibi_agent_api::invalid("account_id", "Choose the cash or bank account used.")
            })?;
        let date = optional_date(input, "entry_date")
            .map_err(failure)?
            .or_else(|| claim.paid_on.as_deref()?.parse().ok())
            .ok_or_else(|| bilibi_agent_api::invalid("entry_date", "Enter the payment date."))?;
        let reference = optional_text(input, "reference")
            .map_err(failure)?
            .or_else(|| claim.reference.clone())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if reference.is_some()
            && claim.matches.iter().any(|e| {
                e.entry_date == date
                    && e.reference == reference
                    && e.lines
                        .iter()
                        .any(|l| l.credit.is_positive() && l.account_id == account)
            })
        {
            return Err(bilibi_agent_api::invalid(
                "account_id",
                "Link the matching journal or check the payment details.",
            ));
        }
        let entry = NewEntry {
            entry_date: date,
            description: format!("Staff reimbursement {}", claim.original.source_reference),
            reference,
            lines: vec![
                NewLine::debit(claim.payable, claim.amount),
                NewLine::credit(account, claim.amount),
            ],
        };
        let options = PostOptions {
            owner: Some(claim.owner()),
            settlement_account_ids: vec![claim.payable],
            ..Default::default()
        };
        review["ledger"] = redact_ledger_preview(
            owner()?
                .ledger
                .preview_post_entry_on(tx, scope, company, &entry, &options)
                .await
                .map_err(|e| failure(e.into()))?,
        );
        post = Some((entry, options));
    }
    fence(tx, KEY, input, &review, commit).await?;
    Ok(Prepared {
        company,
        claim,
        post,
        link,
        review,
    })
}

impl WriteHandler for Settle {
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
            let input = company_input::resolved(scope, input)?;
            Ok(prepare(sql(client)?, scope, &input, false)
                .await?
                .review
                .into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input = company_input::resolved(scope, input)?;
            let Prepared {
                company,
                claim,
                post,
                link,
                ..
            } = prepare(tx.sql(), scope, &input, true).await?;
            let (kind, entry) = if let Some(entry) = link {
                ("claim_link", entry)
            } else {
                let (new, options) = post.ok_or(Error::Internal)?;
                (
                    "claim_settlement",
                    owner()?
                        .ledger
                        .post_entry_in(tx, scope, company, &new, &options)
                        .await
                        .map_err(|e| failure(e.into()))?,
                )
            };
            let source = store::Source {
                kind,
                id: claim.predecessor,
                reference: &claim.original.source_reference,
            };
            let id = store::record(
                tx,
                scope,
                company,
                source,
                store::Outcome::Settlement(&entry, claim.amount, claim.original.id),
            )
            .await
            .map_err(failure)?;
            Ok(json!({"id":id,"claim_posting_id":claim.original.id,"entry_id":entry.id,"entry_number":entry.entry_number,"linked":kind=="claim_link"}).into())
        })
    }
}
