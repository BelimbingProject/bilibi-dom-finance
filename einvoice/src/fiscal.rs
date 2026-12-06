//! The e-invoice of a record another Finance module posted (an invoice, a
//! credit note), through the ledger's seam
//! (`bilibi_finance_ledger::FISCAL_SOURCES`, `FISCAL_DOCUMENTS`): this module
//! tells the record's own list and page where its e-invoice stands, and
//! starts one from what the record says. It never names or depends on the
//! module that posted the record, and reads it only through that module's
//! own reader, under the person's own scope.
use crate::{
    code_lists, documents, Authority, DraftAddress, DraftParty, Einvoice, EinvoiceError,
    FieldError, PartySnapshot, Result, SourceLink, ISSUE, MODULE, SUBMIT, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::Db;
use bilibi_finance_ledger::{
    FiscalAdjustment, FiscalAdjustmentPreview, FiscalDocuments, FiscalDocumentsDefinition,
    FiscalFuture, FiscalSource, FiscalSourceKind, FiscalStagingResult, FiscalStanding,
    FiscalStandings, FiscalTone, FISCAL_DOCUMENTS,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

/// The page that starts an e-invoice (`FiscalStart::href`) and lists them.
pub(crate) const START: &str = "/finance/einvoice/documents";

/// A status as a person reads it, on every page that shows one.
pub(crate) fn status_label(status: &str) -> &'static str {
    match status {
        "issued" | "released" => "Not sent",
        // Queued for the authority; the page's own word, never a stored status.
        "sending" => "Sending",
        "submitted" => "Sent",
        "valid" => "Valid",
        "refused" => "Refused",
        "invalid" => "Invalid",
        "cancelled" => "Cancelled",
        "rejected" => "Rejection requested",
        "consolidated" => "Consolidated",
        _ => "Unknown",
    }
}

fn tone(status: &str) -> FiscalTone {
    match status {
        "valid" => FiscalTone::Good,
        "refused" | "invalid" => FiscalTone::Problem,
        "cancelled" | "rejected" => FiscalTone::Ended,
        _ => FiscalTone::Waiting,
    }
}

/// A document the authority turned back or that was cancelled no longer
/// stands, so another may be issued for the same record.
pub(crate) fn replaceable(status: &str) -> bool {
    matches!(status, "refused" | "invalid" | "cancelled")
}

pub(crate) async fn may(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    capability: &str,
) -> std::result::Result<bool, bilibi_database::Error> {
    match bilibi_company::authorize_work_target(client, scope, company_id, capability).await {
        Ok(_) => Ok(true),
        Err(
            bilibi_database::Error::Forbidden
            | bilibi_database::Error::Unauthorized
            | bilibi_database::Error::NotFound,
        ) => Ok(false),
        Err(other) => Err(other),
    }
}

/// The newest e-invoice of each record: `(record, document id, number, status)`.
pub(crate) async fn newest(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    module: &str,
    records: &[String],
) -> std::result::Result<Vec<(String, i64, String, String)>, bilibi_database::Error> {
    if records.is_empty() {
        return Ok(Vec::new());
    }
    let rows = client
        .query(
            "SELECT DISTINCT ON (l.source_record) l.source_record, d.id, d.code_number, \
               COALESCE((SELECT e.event FROM finance_einvoice_status_events e \
                 WHERE e.document_id = d.id AND e.event = ANY($5) \
                 ORDER BY e.sequence DESC LIMIT 1), 'issued') \
             FROM finance_einvoice_source_links l \
             JOIN finance_einvoice_documents d ON d.id = l.document_id AND d.company_id = l.company_id \
             WHERE l.tenant_id = $1 AND l.company_id = $2 AND l.source_module = $3 \
               AND l.source_record = ANY($4) \
             ORDER BY l.source_record, d.id DESC",
            &[
                &tenant,
                &company_id,
                &module,
                &records,
                &&documents::STATUS_EVENTS[..],
            ],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect())
}

pub(crate) fn standing(record: String, id: i64, number: String, status: String) -> FiscalStanding {
    FiscalStanding {
        record,
        label: status_label(&status).to_owned(),
        tone: tone(&status),
        replaceable: replaceable(&status),
        status,
        number,
        href: format!("{START}/{id}"),
    }
}

struct Issued;

inventory::submit! {
    Contribution::new(FISCAL_DOCUMENTS, "finance/einvoice/fiscal_documents",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &FiscalDocumentsDefinition { documents: &Issued })
}

impl FiscalDocuments for Issued {
    fn validation_url<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        settings: &'a bilibi_settings::Settings,
        scope: &'a Scope,
        company_id: i64,
        module: &'a str,
        record: &'a str,
    ) -> FiscalFuture<'a, Option<String>> {
        Box::pin(async move {
            if !may(client, scope, company_id, VIEW).await? {
                return Ok(None);
            }
            let records = vec![record.to_owned()];
            let Some((_, id, _, status)) =
                newest(client, scope.tenant(), company_id, module, &records)
                    .await?
                    .into_iter()
                    .next()
            else {
                return Ok(None);
            };
            if status != "valid" {
                return Ok(None);
            }
            let Some(doc) = documents::fetch(client, scope.tenant(), company_id, id)
                .await
                .map_err(|_| bilibi_database::Error::Internal)?
            else {
                return Ok(None);
            };
            let portal = settings
                .get_global(
                    client,
                    &format!("finance.einvoice.{}.portal_url", doc.document.environment),
                )
                .await?;
            let view = doc.view(
                &Einvoice::authority(),
                portal.as_str().unwrap_or_default(),
                false,
            );
            Ok(view.validation_url)
        })
    }
    fn standing<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        module: &'a str,
        records: &'a [String],
    ) -> FiscalFuture<'a, FiscalStandings> {
        Box::pin(async move {
            if !may(client, scope, company_id, VIEW).await? {
                return Ok(FiscalStandings::default());
            }
            let documents = newest(client, scope.tenant(), company_id, module, records)
                .await?
                .into_iter()
                .map(|(record, id, number, status)| standing(record, id, number, status))
                .collect();
            // Starting one records it against the record's journal entry
            // and sends it, so it takes all three grants.
            let start = may(client, scope, company_id, ISSUE).await?
                && may(client, scope, company_id, SUBMIT).await?
                && may(client, scope, company_id, bilibi_finance_ledger::VIEW).await?;
            Ok(FiscalStandings {
                readable: true,
                documents,
                start: start.then(|| START.to_owned()),
            })
        })
    }

    fn preview_adjustments<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        adjustments: &'a [FiscalAdjustment],
    ) -> FiscalFuture<'a, Vec<FiscalAdjustmentPreview>> {
        Box::pin(async move {
            let Some(service) = crate::settlement_notes::bound() else {
                return Ok(Vec::new());
            };
            service
                .preview_adjustments_on(client, scope, company_id, adjustments)
                .await
        })
    }

    fn stage_adjustments<'a, 'c>(
        &'a self,
        tx: &'a mut bilibi_database::MutationTransaction<'c>,
        scope: &'a Scope,
        company_id: i64,
        adjustments: &'a [FiscalAdjustment],
    ) -> FiscalFuture<'a, FiscalStagingResult> {
        Box::pin(async move {
            let Some(service) = crate::settlement_notes::bound() else {
                return Ok(FiscalStagingResult::default());
            };
            service
                .stage_adjustments_on(tx, scope, company_id, adjustments)
                .await
        })
    }
}

fn invalid(field: &str, message: &str) -> EinvoiceError {
    EinvoiceError::Invalid(vec![FieldError::new(field, message)])
}

fn blank(value: &Option<String>) -> bool {
    value.as_deref().is_none_or(|text| text.trim().is_empty())
}

/// A record an e-invoice was made for, as a person reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRecord {
    /// What it is and its number ("Invoice INV-00004").
    pub name: String,
    /// The record's own page.
    pub href: String,
}

/// More source links than this are not named one by one (a consolidated
/// document covers a month of them).
pub(crate) const NAMED_SOURCES: usize = 5;
/// How many records of a module "+ E-invoice" looks among: the readers' own
/// cap.
const SOURCES_READ: i64 = 500;
/// How many records of a module "+ E-invoice" offers.
const SOURCES_SHOWN: usize = 100;

impl Einvoice {
    /// The records a document's source links name (`finance.einvoice.view`),
    /// each as the module that posted it describes it, in the links' order;
    /// `None` for one that module does not show this person or that is not
    /// mounted. Nothing is named past the first few links.
    pub async fn source_records(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        links: &[SourceLink],
    ) -> Result<Vec<Option<SourceRecord>>> {
        let client = db.get().await.map_err(bilibi_database::Error::from)?;
        bilibi_company::authorize_work_target(&**client, scope, company_id, VIEW)
            .await
            .map_err(crate::refusal)?;
        self.source_records_on(
            &**client,
            scope,
            company_id,
            &links[..links.len().min(NAMED_SOURCES)],
        )
        .await
    }

    pub(crate) async fn source_records_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        links: &[SourceLink],
    ) -> Result<Vec<Option<SourceRecord>>> {
        let mut by_module = std::collections::BTreeMap::<&str, Vec<String>>::new();
        for link in links {
            by_module
                .entry(&link.module)
                .or_default()
                .push(link.record.clone());
        }
        let mut by_record = std::collections::BTreeMap::<
            &str,
            std::collections::BTreeMap<String, SourceRecord>,
        >::new();
        for (module, records) in by_module {
            for source in self
                .ledger
                .fiscal_references_on(client, scope, company_id, module, &records)
                .await
                .map_err(ledger_error)?
            {
                by_record.entry(module).or_default().insert(
                    source.record,
                    SourceRecord {
                        name: source.label,
                        href: source.href,
                    },
                );
            }
        }
        Ok(links
            .iter()
            .map(|link| {
                by_record
                    .get(link.module.as_str())
                    .and_then(|records| records.get(&link.record))
                    .cloned()
            })
            .collect())
    }

    /// The posted records an e-invoice can be started for
    /// (`finance.einvoice.view`), newest first: those with no e-invoice, or
    /// whose e-invoice no longer stands, at most `SOURCES_SHOWN` a module,
    /// looked for among its `SOURCES_READ` newest; `complete` is false when a
    /// module may have older records than were read.
    pub(crate) async fn sources_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Value> {
        bilibi_company::authorize_work_target(client, scope, company_id, VIEW)
            .await
            .map_err(crate::refusal)?;
        let choices = self
            .ledger
            .fiscal_sources_on(client, scope, company_id, SOURCES_READ)
            .await
            .map_err(ledger_error)?;
        let mut open = Vec::new();
        let mut complete = true;
        let mut modules: Vec<&str> = choices.iter().map(|(module, _)| *module).collect();
        modules.dedup();
        for module in modules {
            let records: Vec<String> = choices
                .iter()
                .filter(|(owner, _)| *owner == module)
                .map(|(_, choice)| choice.record.clone())
                .collect();
            complete &= records.len() < SOURCES_READ as usize;
            let taken = newest(client, scope.tenant(), company_id, module, &records).await?;
            let mut shown = 0;
            for (_, choice) in choices.iter().filter(|(owner, _)| *owner == module) {
                let stands = taken
                    .iter()
                    .any(|(record, _, _, status)| *record == choice.record && !replaceable(status));
                if !stands && shown < SOURCES_SHOWN {
                    shown += 1;
                    open.push(json!({
                        "module": module, "record": choice.record, "number": choice.number,
                        "party_name": choice.party_name, "issue_date": choice.issue_date,
                    }));
                }
            }
        }
        Ok(json!({ "records": open, "complete": complete }))
    }

    /// The draft an e-invoice of one posted record starts from
    /// (`finance.einvoice.view`, and the record's own view capability): what
    /// the record says, then what this company last sent for the same buyer
    /// and the same line descriptions, since the record does not hold the
    /// authority's codes. Nothing is recorded; the answer's `draft` is the
    /// input of `finance.einvoice.document.issue` once its gaps are filled.
    pub(crate) async fn source_draft_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        module: &str,
        record: &str,
    ) -> Result<Value> {
        bilibi_company::authorize_work_target(client, scope, company_id, VIEW)
            .await
            .map_err(crate::refusal)?;
        let Some(source) = self
            .ledger
            .fiscal_source_on(client, scope, company_id, module, record)
            .await
            .map_err(ledger_error)?
        else {
            return Err(invalid(
                "source",
                "is not an issued invoice or credit note you can read",
            ));
        };
        let authority = Self::authority();
        let tenant = scope.tenant();
        let credit_note = source.kind == FiscalSourceKind::CreditNote;
        let existing = newest(client, tenant, company_id, module, &[record.to_owned()])
            .await?
            .pop()
            .map(|(record, id, number, status)| standing(record, id, number, status));
        // A credit note's e-invoice refers to the e-invoice of its invoice.
        let original = match source.corrects.as_ref().filter(|_| credit_note) {
            Some(corrected) => newest(
                client,
                tenant,
                company_id,
                module,
                std::slice::from_ref(corrected),
            )
            .await?
            .pop(),
            None => None,
        };
        let buyer = self
            .buyer(client, tenant, company_id, &source, &authority)
            .await?;
        let descriptions: Vec<String> = source
            .lines
            .iter()
            .map(|line| line.description.clone())
            .collect();
        let remembered = client
            .query(
                "SELECT DISTINCT ON (l.description) l.description, l.classification_code, l.tax_type \
                 FROM finance_einvoice_document_lines l \
                 WHERE l.tenant_id = $1 AND l.company_id = $2 AND l.description = ANY($3) \
                 ORDER BY l.description, l.document_id DESC",
                &[&tenant, &company_id, &descriptions],
            )
            .await?;
        let lines: Vec<Value> = source
            .lines
            .iter()
            .map(|line| {
                let memory = remembered
                    .iter()
                    .find(|row| row.get::<_, String>(0) == line.description);
                let taxed = line.tax_rate.is_some_and(|rate| !rate.is_zero());
                // A remembered tax type only when it suits the rate.
                let tax_type = authority
                    .tax_type_for(line.tax_rate)
                    .map(str::to_owned)
                    .or_else(|| {
                        memory
                            .map(|row| row.get::<_, String>(2))
                            .filter(|code| !(taxed && authority.untaxed(code)))
                    });
                json!({
                    "description": line.description,
                    "quantity": line.quantity.normalize().to_string(),
                    "unit_price": line.unit_price.normalize().to_string(),
                    "tax_rate": line.tax_rate.unwrap_or_default().normalize().to_string(),
                    "tax_type": tax_type,
                    "classification_code": memory.map(|row| row.get::<_, String>(1)),
                })
            })
            .collect();
        // A number this company already used, in either environment, cannot
        // be issued again: propose the next free one.
        let mut code_number = source.number.clone();
        for attempt in 2..10 {
            let taken: bool = client
                .query_opt(
                    "SELECT EXISTS (SELECT 1 FROM finance_einvoice_documents \
                     WHERE tenant_id = $1 AND company_id = $2 AND code_number = $3)",
                    &[&tenant, &company_id, &code_number],
                )
                .await?
                .is_some_and(|row| row.get(0));
            if !taken {
                break;
            }
            code_number = format!("{}-{attempt}", source.number);
        }
        // What is optional and unknown is left out, so every null that
        // remains is a gap the caller must fill before issuing.
        let mut buyer = json!(buyer);
        for optional in [
            "sales_tax_registration",
            "email",
            "industry_code",
            "business_activity",
        ] {
            if buyer[optional].is_null() {
                buyer.as_object_mut().map(|party| party.remove(optional));
            }
        }
        if buyer["address"]["postcode"].is_null() {
            buyer["address"]
                .as_object_mut()
                .map(|address| address.remove("postcode"));
        }
        let mut draft = json!({
            "document_type": authority.source_document_type(credit_note),
            "code_number": code_number,
            "currency_code": source.currency_code,
            "buyer": buyer,
            "lines": lines,
            "source": {"module": module, "record": record, "ledger_entry_id": source.ledger_entry_id},
        });
        if source.currency_code != authority.tax_currency() {
            let suggested = if let Ok(date) = source.issue_date.parse::<jiff::civil::Date>() {
                self.ledger
                    .lookup_exchange_rate_on(
                        client,
                        scope,
                        company_id,
                        &source.currency_code,
                        authority.tax_currency(),
                        "spot",
                        date,
                        None,
                    )
                    .await
                    .ok()
                    .filter(|found| found.rate > rust_decimal::Decimal::ZERO)
                    .map(|found| {
                        crate::currency::round_money(found.rate, 6)
                            .normalize()
                            .to_string()
                    })
            } else {
                None
            };
            draft["exchange_rate"] = json!(suggested);
        }
        if let Some((_, id, _, _)) = &original {
            draft["original_document_id"] = json!(id);
        }
        Ok(json!({
            "draft": draft,
            "source": {
                "module": module, "record": record, "number": source.number,
                "kind": if credit_note { "credit_note" } else { "invoice" },
                "href": source.href,
                "party_name": source.party.name, "issue_date": source.issue_date,
                "total": source.total.to_string(), "currency_code": source.currency_code,
                "corrects": source.corrects,
            },
            "document": existing,
            "original": original.map(|(_, id, number, status)| json!({
                "id": id, "code_number": number, "status": status,
            })),
        }))
    }

    /// The buyer as the record froze it, with the gaps filled from the last
    /// e-invoice this company issued to the same tax ID (or, without one, the
    /// same name).
    async fn buyer(
        &self,
        client: &dyn OperationClient,
        tenant: i64,
        company_id: i64,
        source: &FiscalSource,
        authority: &impl Authority,
    ) -> Result<DraftParty> {
        let party = &source.party;
        let self_billed: Vec<&str> = authority.self_billed_document_types();
        let last = client
            .query_opt(
                "SELECT d.buyer FROM finance_einvoice_documents d \
                 WHERE d.tenant_id = $1 AND d.company_id = $2 AND NOT (d.document_type = ANY($5)) \
                   AND CASE WHEN $3::text IS NULL THEN d.buyer->>'name' = $4 \
                            ELSE d.buyer->>'tax_id' = $3 END \
                 ORDER BY d.id DESC LIMIT 1",
                &[
                    &tenant,
                    &company_id,
                    &party.tax_id,
                    &party.name,
                    &self_billed,
                ],
            )
            .await?
            .and_then(|row| serde_json::from_value::<PartySnapshot>(row.get(0)).ok())
            .unwrap_or_default();
        let or = |own: &Option<String>, last: Option<String>| {
            if blank(own) {
                last
            } else {
                own.clone()
            }
        };
        let own_address = !party.address_lines.is_empty();
        Ok(DraftParty {
            name: party.name.clone(),
            tax_id: or(&party.tax_id, last.tax_id),
            registration_type: last.registration_type,
            registration_number: or(&party.registration_number, last.registration_number),
            sales_tax_registration: last.sales_tax_registration,
            email: or(&party.email, last.email),
            // A phone as people write it ("+60 3-5555 0102") is sent bare.
            phone: or(&party.phone, last.phone).map(|phone| authority.dialable(&phone)),
            industry_code: None,
            business_activity: None,
            address: Some(DraftAddress {
                lines: if own_address {
                    party.address_lines.clone()
                } else {
                    last.address.lines
                },
                city: or(&party.city, last.address.city),
                postcode: or(&party.postcode, last.address.postcode),
                // The record holds no authority state code; the last one
                // sent for this buyer is the best guess.
                state_code: last.address.state_code,
                country_code: party
                    .country
                    .as_deref()
                    .and_then(|iso| authority.country_code(iso))
                    .map(str::to_owned)
                    .or(last.address.country_code),
            }),
        })
    }

    /// The codes of the lists a person chooses from when starting an
    /// e-invoice (`finance.einvoice.view`): each list as `{code, name}` in
    /// the order to offer them.
    pub(crate) async fn choice_codes_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
    ) -> Result<Value> {
        bilibi_company::authorize_work_target(client, scope, company_id, VIEW)
            .await
            .map_err(crate::refusal)?;
        let authority = Self::authority();
        let mut lists = serde_json::Map::new();
        for list in ["classification", "state", "country", "tax_type"] {
            let codes =
                code_lists::codes(client, scope.tenant(), company_id, authority.id(), list).await?;
            lists.insert(
                list.to_owned(),
                codes
                    .iter()
                    .map(|(code, name)| json!({"code": code, "name": name}))
                    .collect(),
            );
        }
        lists.insert(
            "registration_type".into(),
            authority
                .registration_types()
                .into_iter()
                .map(|(code, name)| json!({"code": code, "name": name}))
                .collect(),
        );
        Ok(Value::Object(lists))
    }
}

pub(crate) fn ledger_error(error: bilibi_finance_ledger::LedgerError) -> EinvoiceError {
    use bilibi_finance_ledger::LedgerError;
    match error {
        LedgerError::Failed(error) => EinvoiceError::Failed(error),
        LedgerError::Unauthorized => EinvoiceError::Unauthorized,
        LedgerError::CompanyNotFound => EinvoiceError::CompanyNotFound,
        _ => EinvoiceError::Failed(bilibi_database::Error::Internal),
    }
}
