//! The e-invoice of a record another Finance module posted (an invoice, a
//! credit note), through the ledger's seam
//! (`bilibi_finance_ledger::FISCAL_SOURCES`, `FISCAL_DOCUMENTS`): this module
//! tells the record's own list and page where its e-invoice stands, and
//! starts one from what the record says. It never names or depends on the
//! module that posted the record, and reads it only through that module's
//! own reader, under the person's own scope.
use crate::{
    code_lists, documents, Authority, Einvoice, EinvoiceError, FieldError, Result, SourceLink,
    ISSUE, MODULE, SUBMIT, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::Db;
use bilibi_finance_ledger::{
    FiscalAdjustment, FiscalAdjustmentPreview, FiscalDocuments, FiscalDocumentsDefinition,
    FiscalFuture, FiscalLine, FiscalSourceKind, FiscalStagingResult, FiscalStanding,
    FiscalStandings, FiscalTone, FISCAL_DOCUMENTS,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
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
    environment: &str,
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
               AND l.source_record = ANY($4) AND d.tenant_id = $1 AND d.environment = $6 \
             ORDER BY l.source_record, d.id DESC",
            &[
                &tenant,
                &company_id,
                &module,
                &records,
                &&documents::STATUS_EVENTS[..],
                &environment,
            ],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect())
}

/// Each record's production e-invoice, else the current environment's: what a
/// read of the record shows. A choice uses `newest`.
pub(crate) async fn production_first(
    client: &dyn OperationClient,
    tenant: i64,
    company_id: i64,
    environment: &str,
    module: &str,
    records: &[String],
) -> std::result::Result<Vec<(String, i64, String, String)>, bilibi_database::Error> {
    let mut found = newest(client, tenant, company_id, "production", module, records).await?;
    if environment != "production" {
        let missing: Vec<String> = records
            .iter()
            .filter(|record| !found.iter().any(|(named, ..)| named == *record))
            .cloned()
            .collect();
        found.extend(newest(client, tenant, company_id, environment, module, &missing).await?);
    }
    Ok(found)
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

async fn active_environment(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
) -> bilibi_database::Result<String> {
    crate::settlement_notes::bound()
        .ok_or(bilibi_database::Error::Internal)?
        .environment(client, scope, company_id)
        .await
        .map_err(crate::settlement_notes::einvoice_to_db)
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
            let environment = active_environment(client, scope, company_id).await?;
            let records = vec![record.to_owned()];
            let Some((_, id, _, status)) = production_first(
                client,
                scope.tenant(),
                company_id,
                &environment,
                module,
                &records,
            )
            .await?
            .into_iter()
            .next() else {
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
            let environment = active_environment(client, scope, company_id).await?;
            let documents = production_first(
                client,
                scope.tenant(),
                company_id,
                &environment,
                module,
                records,
            )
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

/// Keep a quoted net price when it reproduces the posting. For an inclusive
/// price or a partial invoice, divide the net actually billed across the units.
/// Neither included tax nor a rounding remainder is a commercial allowance.
pub(crate) fn net_price(line: &FiscalLine, places: bilibi_currency::Places) -> Option<Decimal> {
    if (!line.price_includes_tax || line.tax_rate.unwrap_or_default().is_zero())
        && places.line(line.quantity, line.unit_price) == Some(line.amount)
    {
        return Some(line.unit_price);
    }
    line.amount
        .checked_div(line.quantity)
        .map(|price| bilibi_locale::round_money(price, crate::draft::PRICE_PLACES))
}

impl Einvoice {
    /// Only large quantities can multiply half a price unit into half a
    /// currency unit. Recover the exact subtotal from the posted record in
    /// that case, never from a caller-supplied amount.
    pub(crate) async fn posted_lines(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        draft: &crate::Draft,
        places: bilibi_currency::Places,
    ) -> Result<Vec<FiscalLine>> {
        let Some(source) = &draft.source else {
            return Ok(Vec::new());
        };
        let threshold =
            Decimal::from(10_u64.pow(crate::draft::PRICE_PLACES.saturating_sub(places.get())));
        if !draft
            .lines
            .iter()
            .any(|l| l.quantity.is_some_and(|q| q >= threshold))
        {
            return Ok(Vec::new());
        }
        let posted = self
            .ledger
            .fiscal_source_on(
                client,
                scope,
                company_id,
                source.module.as_deref().unwrap_or_default().trim(),
                source.record.as_deref().unwrap_or_default().trim(),
            )
            .await
            .map_err(ledger_error)?;
        Ok(posted
            .filter(|p| {
                Some(p.ledger_entry_id) == source.ledger_entry_id
                    && Some(&p.currency_code) == draft.currency_code.as_ref()
                    && p.lines.len() == draft.lines.len()
            })
            .map(|p| p.lines)
            .unwrap_or_default())
    }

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
        let environment = self.environment(client, scope, company_id).await?;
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
            let taken = newest(
                client,
                scope.tenant(),
                company_id,
                &environment,
                module,
                &records,
            )
            .await?;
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
        let target = self
            .operation_company(client, scope, company_id, VIEW)
            .await?;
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
        let environment = self.environment(client, scope, company_id).await?;
        let existing = newest(
            client,
            tenant,
            company_id,
            &environment,
            module,
            &[record.to_owned()],
        )
        .await?
        .pop()
        .map(|(record, id, number, status)| standing(record, id, number, status));
        // A credit note's e-invoice refers to the e-invoice of its invoice.
        let original = match source.corrects.as_ref().filter(|_| credit_note) {
            Some(corrected) => newest(
                client,
                tenant,
                company_id,
                &environment,
                module,
                std::slice::from_ref(corrected),
            )
            .await?
            .pop(),
            None => None,
        };
        let buyer = self
            .buyer(client, scope, company_id, &source, &authority)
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
        let places = self
            .draft_places(client, scope, Some(&source.currency_code))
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
                let mut item = json!({
                    "description": line.description,
                    "quantity": line.quantity.normalize().to_string(),
                    "unit_price": net_price(line, places).map(|price| price.normalize().to_string()),
                    "tax_rate": line.tax_rate.unwrap_or_default().normalize().to_string(),
                    "tax_type": tax_type,
                    "classification_code": memory.map(|row| row.get::<_, String>(1)),
                });
                let rate = line.tax_rate.unwrap_or_default();
                if places.tax(line.amount, rate) != Some(line.tax_amount) {
                    item["tax_amount"] = json!(line.tax_amount.normalize().to_string());
                }
                item
            })
            .collect();
        // Numbering is independent in each environment.
        let mut code_number = source.number.clone();
        for attempt in 2..10 {
            if !documents::code_number_taken(client, company_id, &environment, &code_number).await?
            {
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
        let foreign = source.currency_code != authority.tax_currency();
        // The document reports the tax the record posted, so it has no other
        // rate than the record's.
        let posted_rate = source
            .exchange_rate
            .filter(|_| foreign && source.functional_currency_code == authority.tax_currency())
            .map(crate::currency::document_rate);
        if foreign {
            let suggested = if posted_rate.is_some() {
                posted_rate
            } else if let Ok(date) = source.issue_date.parse::<jiff::civil::Date>() {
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
                    .map(|found| found.rate)
                    .filter(|rate| *rate > Decimal::ZERO)
            } else {
                None
            };
            draft["exchange_rate"] =
                json!(suggested.map(|rate| crate::currency::document_rate(rate).to_string()));
        }
        if let Some((_, id, _, _)) = &original {
            draft["original_document_id"] = json!(id);
        }
        let blocking = existing
            .as_ref()
            .filter(|doc| !doc.replaceable)
            .map(|doc| doc.number.as_str());
        let (ready, missing, readiness) = self
            .evaluate_prefill_on(
                client,
                scope,
                company_id,
                target.name,
                &draft,
                &source.lines,
                blocking,
            )
            .await?;
        Ok(json!({
            "draft": draft,
            "source": {
                "module": module, "record": record, "number": source.number,
                "kind": if credit_note { "credit_note" } else { "invoice" },
                "href": source.href,
                "party_name": source.party.name, "issue_date": source.issue_date,
                "total": source.total.to_string(), "currency_code": source.currency_code,
                "currency_minor_units": places.get(),
                "exchange_rate": posted_rate.map(|rate| rate.to_string()),
                "corrects": source.corrects,
            },
            "document": existing,
            "original": original.map(|(_, id, number, status)| json!({
                "id": id, "code_number": number, "status": status,
            })),
            "ready": ready,
            "missing": missing,
            "readiness": readiness,
        }))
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
