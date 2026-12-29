//! Standalone linked credit, debit and refund note issuance
//! (`finance.einvoice.note.issue`).
//!
//! When a validated e-invoice has no Receivables or Payables source, this
//! reviewed write records a credit (`02`/`12`), debit (`03`/`13`) or refund
//! (`04`/`14`) note referencing that original e-invoice, inheriting its
//! currency and counterparty snapshot and validating every rule through
//! [`Einvoice::prepare_issue`].
use crate::agent_operations::{
    company, failure, fence, id, invalid, object, owner, review, string,
};
use crate::clearance::PreparedIssue;
use crate::{authorize, documents, refusal, Authority, Draft, DraftAddress, DraftLine, DraftParty};
use crate::{Einvoice, EinvoiceError, PartySnapshot, Result, ISSUE, MODULE, VIEW};
use bilibi_agent_api::{OperationClient, OperationFuture, WriteHandler};
use bilibi_company::WriteError;
use bilibi_database::{Error, MutationTransaction};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};

pub(crate) const KEY: &str = "finance.einvoice.note.issue";

pub(crate) struct IssueNote;

fn party_from_snapshot(party: &PartySnapshot) -> DraftParty {
    DraftParty {
        name: party.name.clone(),
        tax_id: party.tax_id.clone(),
        registration_type: party.registration_type.clone(),
        registration_number: party.registration_number.clone(),
        sales_tax_registration: party.sales_tax_registration.clone(),
        email: party.email.clone(),
        phone: party.phone.clone(),
        industry_code: party.industry_code.clone(),
        business_activity: party.business_activity.clone(),
        address: Some(DraftAddress {
            lines: party.address.lines.clone(),
            city: party.address.city.clone(),
            postcode: party.address.postcode.clone(),
            state_code: party.address.state_code.clone(),
            country_code: party.address.country_code.clone(),
        }),
    }
}

fn decimal_field(value: &Value, field: &str) -> Result<Option<Decimal>> {
    if value.is_null() {
        return Ok(None);
    }
    let text = value.as_str().ok_or_else(|| invalid(field, "is invalid"))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Decimal::from_str_exact(trimmed)
        .map(Some)
        .map_err(|_| invalid(field, "is invalid"))
}

fn parse_lines(value: &Value) -> Result<Vec<DraftLine>> {
    let Some(items) = value.as_array() else {
        return Err(invalid("lines", "must be a list of lines"));
    };
    let mut lines = Vec::with_capacity(items.len());
    for (n, item) in items.iter().enumerate() {
        if !item.is_object() {
            return Err(invalid(format!("lines.{n}"), "is invalid"));
        }
        let text = |key: &str| item[key].as_str().map(str::to_owned);
        lines.push(DraftLine {
            description: text("description"),
            classification_code: text("classification_code"),
            tariff_code: text("tariff_code"),
            origin_country_code: text("origin_country_code"),
            quantity: decimal_field(&item["quantity"], &format!("lines.{n}.quantity"))?,
            unit_code: text("unit_code"),
            unit_price: decimal_field(&item["unit_price"], &format!("lines.{n}.unit_price"))?,
            discount_amount: decimal_field(
                &item["discount_amount"],
                &format!("lines.{n}.discount_amount"),
            )?,
            charge_amount: decimal_field(
                &item["charge_amount"],
                &format!("lines.{n}.charge_amount"),
            )?,
            tax_type: text("tax_type"),
            tax_rate: decimal_field(&item["tax_rate"], &format!("lines.{n}.tax_rate"))?,
            tax_exemption_reason: text("tax_exemption_reason"),
            tax_amount: None,
        });
    }
    Ok(lines)
}

fn note_draft(original: &documents::Recorded, input: &Value) -> Result<Draft> {
    if original.recognised_by_source() {
        return Err(invalid(
            "original_document_id",
            "came from another module. Issue the correction note there first.",
        ));
    }
    let authority = Einvoice::authority();
    let doc_type = input["document_type"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("document_type", "can't be blank"))?;
    if !authority.note_document_types().contains(&doc_type) {
        return Err(invalid(
            "document_type",
            "must be a credit, debit or refund note type",
        ));
    }
    let issued_at: jiff::Timestamp = input["issued_at"]
        .as_str()
        .ok_or_else(|| invalid("issued_at", "can't be blank"))?
        .parse()
        .map_err(|_| invalid("issued_at", "is invalid"))?;
    if issued_at.subsec_nanosecond() != 0 {
        return Err(invalid("issued_at", "must use whole seconds"));
    }
    let exchange_rate = decimal_field(&input["exchange_rate"], "exchange_rate")?
        .or(original.document.exchange_rate);
    let lines = parse_lines(&input["lines"])?;
    let self_billed = authority.self_billed_document_types().contains(&doc_type);
    Ok(Draft {
        document_type: Some(doc_type.to_owned()),
        code_number: input["code_number"].as_str().map(str::to_owned),
        issued_at: Some(issued_at),
        currency_code: Some(original.document.currency_code.clone()),
        exchange_rate,
        payment_means_code: None,
        payment_terms: None,
        billing_period_start: None,
        billing_period_end: None,
        billing_period_description: None,
        original_document_id: Some(original.document.id),
        buyer: (!self_billed).then(|| party_from_snapshot(&original.document.buyer)),
        supplier: self_billed.then(|| party_from_snapshot(&original.document.supplier)),
        lines,
        source: None,
    })
}

async fn prepare_note(
    service: &Einvoice,
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    input: &Value,
) -> Result<PreparedIssue> {
    let target = service
        .operation_company(client, scope, company_id, ISSUE)
        .await?;
    if target.archived {
        return Err(EinvoiceError::CompanyArchived);
    }
    let original_id = id(input, "original_document_id")
        .map_err(|_| invalid("original_document_id", "is required for a note"))?;
    let original = documents::fetch(client, scope.tenant(), company_id, original_id)
        .await?
        .ok_or_else(|| invalid("original_document_id", "is not a document of this company"))?;
    let draft = note_draft(&original, input)?;
    let (profile, environment) = service
        .issue_settings(client.sql_client().await?, scope, company_id, target.name)
        .await?;
    service
        .prepare_issue(client, scope, company_id, &draft, profile, environment)
        .await
}

impl WriteHandler for IssueNote {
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
            let company_id = company(scope, input).map_err(failure)?;
            let prepared = prepare_note(owner()?, client, scope, company_id, input)
                .await
                .map_err(failure)?;
            let reviewed = review(company_id, &prepared);
            fence(client, KEY, input, &reviewed, false).await?;
            Ok(reviewed.into())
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
            let company_id = company(scope, input).map_err(failure)?;
            authorize(tx.sql(), scope, company_id, ISSUE)
                .await
                .map_err(failure)?;
            bilibi_company::require_writable(tx.sql(), scope, company_id, true)
                .await
                .map_err(|e| {
                    failure(match e {
                        WriteError::Archived => EinvoiceError::CompanyArchived,
                        WriteError::NotFound => EinvoiceError::CompanyNotFound,
                        WriteError::Access(e) => refusal(e),
                        _ => EinvoiceError::Failed(Error::Internal),
                    })
                })?;
            let can_read = match authorize(tx.sql(), scope, company_id, VIEW).await {
                Ok(()) => true,
                Err(EinvoiceError::Unauthorized) => false,
                Err(error) => return Err(failure(error)),
            };
            let prepared = prepare_note(service, tx.sql(), scope, company_id, input)
                .await
                .map_err(failure)?;
            fence(tx.sql(), KEY, input, &review(company_id, &prepared), true).await?;
            let document = service
                .record_issue(tx, scope, company_id, prepared)
                .await
                .map_err(failure)?;
            let recorded = documents::fetch(tx.sql(), scope.tenant(), company_id, document)
                .await?
                .ok_or(Error::Internal)?;
            let record = service
                .view_on(tx.sql(), scope, company_id, recorded, "")
                .await
                .map_err(failure)?;
            Ok(json!({
                "record": record,
                "path": can_read.then(|| format!("/finance/einvoice/documents/{document}")),
            })
            .into())
        })
    }
}

pub(crate) fn schema() -> Value {
    let identifier = crate::agent_operations::identifier;
    object(
        &[
            "company_id",
            "original_document_id",
            "document_type",
            "code_number",
            "issued_at",
            "lines",
        ],
        json!({
            "company_id": identifier(),
            "original_document_id": identifier(),
            "document_type": {
                "type": "string",
                "enum": ["02", "03", "04", "12", "13", "14"],
            },
            "code_number": string(50),
            "issued_at": {"type": "string", "format": "date-time"},
            "exchange_rate": string(40),
            "lines": {
                "type": "array",
                "items": object(
                    &["description", "classification_code", "quantity", "unit_price", "tax_type", "tax_rate"],
                    json!({
                        "description": string(300),
                        "classification_code": string(16),
                        "tariff_code": string(32),
                        "origin_country_code": string(3),
                        "quantity": string(40),
                        "unit_code": string(16),
                        "unit_price": string(40),
                        "discount_amount": string(40),
                        "charge_amount": string(40),
                        "tax_type": string(8),
                        "tax_rate": string(40),
                        "tax_exemption_reason": string(300),
                    }),
                ),
            },
        }),
    )
}
