//! The entry another Finance module already posted for a document: whether a
//! draft may name it, and the links kept with the document.
use crate::documents::SourceLink;
use crate::draft::DraftSource;
use crate::{Authority, Einvoice, EinvoiceError, FieldError};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_finance_ledger::{FiscalCharged, FiscalTax, LedgerError};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

impl Einvoice {
    /// The source a draft names, held to the ledger: the entry exists, that
    /// module and record own it, it stands unreversed and is not a reversal,
    /// and it recognises what the document bills, in the document's currency
    /// and at its exchange rate; where the record posted tax lines, its amount
    /// and tax at each rate are theirs; and no other standing document links
    /// the source. Those tax lines come back when the book is kept in the tax
    /// currency.
    /// The inner error is the `source` field's message.
    pub(crate) async fn source_link(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        environment: &str,
        source: &DraftSource,
        draft: &crate::ValidDraft,
    ) -> crate::Result<std::result::Result<(SourceLink, Option<Vec<FiscalTax>>), String>> {
        const SHAPE: &str = "names a module, a record, and a ledger entry";
        let module = source.module.as_deref().map(str::trim).unwrap_or_default();
        let record = source.record.as_deref().map(str::trim).unwrap_or_default();
        let Some(entry_id) = source.ledger_entry_id.filter(|id| *id > 0) else {
            return Ok(Err(SHAPE.into()));
        };
        if !owner_module(module) || !owner_record(record) {
            return Ok(Err(SHAPE.into()));
        }
        let entry = match self
            .ledger
            .get_entry_on(client, scope, company_id, entry_id)
            .await
        {
            Ok(entry) => entry,
            Err(LedgerError::EntryNotFound) => {
                return Ok(Err(format!(
                    "names ledger entry {entry_id}, which does not exist"
                )));
            }
            Err(LedgerError::Failed(error)) => return Err(error.into()),
            Err(error) => return Ok(Err(format!("cannot read ledger entry {entry_id}: {error}"))),
        };
        // A foreign record's entry is compared in the document's currency: what
        // it recognises in the book's is that amount at the posted rate.
        let foreign = entry.currency_code != draft.currency_code;
        let billing: Vec<_> = entry
            .lines
            .iter()
            .filter(|line| {
                !foreign
                    || (line.transaction_currency_code == draft.currency_code
                        && line.transaction_debit.is_positive())
            })
            .collect();
        let recognised: rust_decimal::Decimal = billing
            .iter()
            .map(|line| {
                if foreign {
                    line.transaction_debit.amount()
                } else {
                    line.debit.amount()
                }
            })
            .sum();
        let billed = draft.line_extension_amount + draft.tax_amount;
        let places = draft.currency_minor_units;
        let posted_rate = billing
            .first()
            .filter(|_| foreign && entry.currency_code == Self::authority().tax_currency())
            .map(|line| crate::currency::document_rate(line.exchange_rate));
        let owned = entry
            .owner
            .as_ref()
            .is_some_and(|owner| owner.module == module && owner.record == record);
        let refusal = if !owned {
            Some(format!(
                "ledger entry {} is not owned by {module} {record}",
                entry.id
            ))
        } else if entry.reverses_entry_id.is_some() {
            Some(format!("ledger entry {} is a reversal", entry.id))
        } else if let Some(by) = entry.reversed_by_entry_id {
            Some(format!(
                "ledger entry {} was reversed by entry {by}",
                entry.id
            ))
        } else if foreign && billing.is_empty() {
            Some(format!(
                "ledger entry {} is in {}, the document in {}",
                entry.id, entry.currency_code, draft.currency_code
            ))
        } else if recognised != billed {
            Some(format!(
                "ledger entry {} recognises {} {currency}, not the document's {} {currency}",
                entry.id,
                bilibi_locale::money_in_full(recognised, places),
                bilibi_locale::money(billed, places),
                currency = draft.currency_code,
            ))
        } else {
            None
        };
        if let Some(refusal) = refusal {
            return Ok(Err(refusal));
        }
        if let Some(rate) = posted_rate {
            if draft.exchange_rate.map(|rate| rate.normalize()) != Some(rate) {
                return Err(EinvoiceError::Invalid(vec![FieldError::new(
                    "exchange_rate",
                    format!("must be {rate}, the rate the record was posted at"),
                )]));
            }
        }
        let charged = self
            .ledger
            .fiscal_charged_on(client, scope, company_id, module, record)
            .await
            .map_err(|error| match error {
                LedgerError::Failed(error) => EinvoiceError::Failed(error),
                _ => EinvoiceError::Failed(Error::Internal),
            })?;
        let posted = match charged {
            FiscalCharged::Lines(posted) => {
                if let Some(message) = crate::currency::tax_mismatch(draft, &posted) {
                    return Err(EinvoiceError::Invalid(vec![FieldError::new(
                        "lines", message,
                    )]));
                }
                Some(posted)
            }
            FiscalCharged::Unrecorded => {
                let rule = bilibi_currency::Places::new(places);
                let errors: Vec<FieldError> = draft
                    .lines
                    .iter()
                    .enumerate()
                    .filter_map(|(index, line)| {
                        let message = match rule.tax(line.line_extension_amount, line.tax_rate) {
                            Some(tax) if tax == line.tax_amount => return None,
                            Some(tax) => format!(
                                "must be {}, the line's amount at {}%",
                                bilibi_locale::money(tax, places),
                                line.tax_rate.normalize()
                            ),
                            None => "is too large".to_owned(),
                        };
                        Some(FieldError::new(
                            format!("lines[{index}].tax_amount"),
                            message,
                        ))
                    })
                    .collect();
                if !errors.is_empty() {
                    return Err(EinvoiceError::Invalid(errors));
                }
                None
            }
            FiscalCharged::Hidden => {
                return Ok(Err(
                    "cannot be read to check the tax, so ask for access to \
                     view that invoice or bill"
                        .into(),
                ));
            }
        };
        if let Some(standing) = standing_source_document(
            client,
            scope.tenant(),
            company_id,
            environment,
            module,
            record,
        )
        .await?
        {
            return Ok(Err(format!(
                "is already the source of document {standing}, which stands"
            )));
        }
        let link = SourceLink {
            module: module.to_owned(),
            record: record.to_owned(),
            ledger_entry_id: entry_id,
        };
        Ok(Ok((
            link,
            posted.filter(|_| entry.currency_code == Self::authority().tax_currency()),
        )))
    }
}

/// Each document's source links, as `(document, link)` in link order.
pub(crate) async fn source_links_of(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    document_ids: &[i64],
) -> Result<Vec<(i64, SourceLink)>> {
    if document_ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            "SELECT document_id, source_module, source_record, ledger_entry_id \
             FROM finance_einvoice_source_links \
             WHERE tenant_id = $1 AND company_id = $2 AND document_id = ANY($3) ORDER BY id",
            &[&tenant, &company_id, &document_ids],
        )
        .await?
        .iter()
        .map(|row| {
            (
                row.get(0),
                SourceLink {
                    module: row.get(1),
                    record: row.get(2),
                    ledger_entry_id: row.get(3),
                },
            )
        })
        .collect())
}

/// The document that stands as the fiscal document of a source, or `None`:
/// its latest status is `submitted`, `valid`, `rejected` or `consolidated`,
/// or a submission was stored after its latest status event (an attempt the
/// authority may hold). The database's own rule, asked for a document not
/// recorded yet.
pub(crate) async fn standing_source_document(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    environment: &str,
    module: &str,
    record: &str,
) -> Result<Option<i64>> {
    Ok(client
        .query_opt(
            "SELECT finance_einvoice_standing_source_link(\
             ROW(0, $1, $2, 0, $3, $4, 1)::finance_einvoice_source_links, 0, $5)",
            &[&tenant, &company_id, &module, &record, &environment],
        )
        .await?
        .ok_or(Error::Internal)?
        .get(0))
}

/// Records a source link for the document, in the transaction that records
/// the document.
pub(crate) async fn record_source_link(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company_id: i64,
    document_id: i64,
    link: SourceLink,
) -> Result<()> {
    let tenant = scope.tenant();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let id: i64 = sql
                .query_one(
                    "INSERT INTO finance_einvoice_source_links (tenant_id, company_id, \
                     document_id, source_module, source_record, ledger_entry_id) \
                     VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
                    &[
                        &tenant,
                        &company_id,
                        &document_id,
                        &link.module,
                        &link.record,
                        &link.ledger_entry_id,
                    ],
                )
                .await?
                .get(0);
            let change = Change {
                kind: "finance.einvoice.source_link".into(),
                id,
                old: Value::Null,
                new: json!({
                    "document_id": document_id, "source_module": link.module,
                    "source_record": link.record, "ledger_entry_id": link.ledger_entry_id,
                }),
            };
            Ok(((), vec![change]))
        })
    })
    .await
}

/// A ledger owner's module: a descriptor ID (`finance/receivables`), at most
/// 100 characters.
fn owner_module(text: &str) -> bool {
    let mut parts = text.split('/');
    let segment = |part: Option<&str>| {
        part.is_some_and(|part| {
            part.starts_with(|c: char| c.is_ascii_lowercase())
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
    };
    text.len() <= 100 && segment(parts.next()) && segment(parts.next()) && parts.next().is_none()
}

/// A ledger owner's record: a kind and a positive integer (`document:17`), at
/// most 100 characters.
fn owner_record(text: &str) -> bool {
    let Some((kind, number)) = text.split_once(':') else {
        return false;
    };
    text.len() <= 100
        && kind.starts_with(|c: char| c.is_ascii_lowercase())
        && kind
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && number.starts_with(|c: char| ('1'..='9').contains(&c))
        && number.chars().all(|c| c.is_ascii_digit())
}
