//! Upfront missing-field evaluation shared by `finance.einvoice.readiness` and
//! `finance.einvoice.document.prefill`, backed by `Draft::validate`.
use crate::authority::{
    Authority, FormatKind, Original, Supplier, SupplierField, ValidationContext,
};
use crate::code_lists::Codes;
use crate::myinvois::TAX_PLACES;
use crate::readiness::{MissingField, PrefillReadiness};
use crate::{
    configuration, documents, Draft, DraftLine, DraftParty, Einvoice, EinvoiceError, FieldError,
    Result,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::Error;
use bilibi_tenancy::Scope;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

pub(crate) fn missing_entry(
    scope: &str,
    field: impl Into<String>,
    label: impl Into<String>,
    setting: Option<String>,
    message: impl Into<String>,
) -> MissingField {
    MissingField {
        scope: scope.into(),
        field: field.into(),
        label: label.into(),
        setting,
        message: message.into(),
    }
}

pub(crate) fn dedup_missing(items: Vec<MissingField>) -> Vec<MissingField> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert((item.field.clone(), item.message.clone())) {
            out.push(item);
        }
    }
    out
}

pub(crate) fn supplier_issues(
    authority: &impl Authority,
    profile: &Supplier,
    codes: &BTreeMap<String, Codes>,
) -> (Vec<MissingField>, Vec<String>) {
    let mut missing = Vec::new();
    let mut fields = Vec::new();
    for field in authority.supplier_missing(profile) {
        let key = field.field();
        fields.push(key.to_owned());
        missing.push(missing_entry(
            "supplier",
            format!("supplier.{key}"),
            field.label(),
            Some(configuration::supplier_key(key)),
            "can't be blank",
        ));
    }
    let known = |list: &str, code: &str| {
        codes
            .get(list)
            .is_some_and(|entries| entries.contains_key(code))
    };
    for (field, list, value) in [
        (
            SupplierField::IndustryCode,
            "industry",
            profile.industry_code.as_deref(),
        ),
        (
            SupplierField::StateCode,
            "state",
            profile.state_code.as_deref(),
        ),
        (
            SupplierField::CountryCode,
            "country",
            profile.country_code.as_deref(),
        ),
    ] {
        if let Some(code) = value {
            if !known(list, code) {
                let key = field.field();
                if !fields.iter().any(|f| f == key) {
                    fields.push(key.to_owned());
                }
                missing.push(missing_entry(
                    "supplier",
                    format!("supplier.{key}"),
                    field.label(),
                    Some(configuration::supplier_key(key)),
                    "is not a known code",
                ));
            }
        }
    }
    (missing, fields)
}

fn field_label(field: &str) -> String {
    match field {
        "buyer" => "Buyer details".into(),
        "buyer.name" => "Buyer name".into(),
        "buyer.tax_id" => "Buyer TIN".into(),
        "buyer.registration_type" => "Buyer registration type".into(),
        "buyer.registration_number" => "Buyer registration number".into(),
        "buyer.phone" => "Buyer phone".into(),
        "buyer.email" => "Buyer email".into(),
        "buyer.address" => "Buyer address".into(),
        "buyer.address.lines" => "Buyer address line 1".into(),
        "buyer.address.city" => "Buyer city".into(),
        "buyer.address.postcode" => "Buyer postcode".into(),
        "buyer.address.state_code" => "Buyer state code".into(),
        "buyer.address.country_code" => "Buyer country code".into(),
        "exchange_rate" => "Exchange rate".into(),
        "original_document_id" => "Original validated e-invoice".into(),
        "currency_code" => "Currency code".into(),
        "code_number" => "Document number".into(),
        "document_type" => "Document type".into(),
        "source" => "Source document".into(),
        other => {
            if let Some(rest) = other.strip_prefix("lines[") {
                if let Some((idx, tail)) = rest.split_once("].") {
                    if let Ok(n) = idx.parse::<usize>() {
                        let line_no = n + 1;
                        let part = match tail {
                            "classification_code" => "classification code",
                            "tax_type" => "tax type",
                            "tax_rate" => "tax rate",
                            "tax_exemption_reason" => "tax exemption reason",
                            "description" => "description",
                            "quantity" => "quantity",
                            "unit_price" => "unit price",
                            "unit_code" => "unit code",
                            _ => tail,
                        };
                        return format!("Line {line_no} {part}");
                    }
                }
            }
            other.to_owned()
        }
    }
}

pub(crate) fn validate_buyer_only(
    buyer: &DraftParty,
    authority: &impl Authority,
    codes: &BTreeMap<String, Codes>,
) -> Vec<MissingField> {
    let now =
        Timestamp::from_second(Timestamp::now().as_second()).unwrap_or_else(|_| Timestamp::now());
    let dummy_supplier = Supplier {
        name: Some("Supplier".into()),
        tax_id: Some("C10000000000".into()),
        registration_type: Some("BRN".into()),
        registration_number: Some("202001000001".into()),
        industry_code: Some(
            codes
                .get("industry")
                .and_then(|c| c.keys().next().cloned())
                .unwrap_or_else(|| "62010".into()),
        ),
        business_activity: Some("Business".into()),
        phone: Some("+60312345678".into()),
        address_line1: Some("1 Street".into()),
        city: Some("Kuala Lumpur".into()),
        state_code: Some("14".into()),
        country_code: Some("MYS".into()),
        ..Supplier::default()
    };
    let sample_classification = codes
        .get("classification")
        .and_then(|c| c.keys().find(|k| k.as_str() != "004").cloned())
        .unwrap_or_else(|| "022".into());
    let draft = Draft {
        document_type: Some("01".into()),
        code_number: Some("CHECK-1".into()),
        issued_at: Some(now),
        currency_code: Some(authority.tax_currency().into()),
        buyer: Some(buyer.clone()),
        lines: vec![DraftLine {
            description: Some("Item".into()),
            classification_code: Some(sample_classification),
            quantity: Some(Decimal::ONE),
            unit_price: Some(Decimal::ONE),
            tax_type: Some("06".into()),
            tax_rate: Some(Decimal::ZERO),
            ..DraftLine::default()
        }],
        ..Draft::default()
    };
    let context = ValidationContext {
        supplier: &dummy_supplier,
        codes,
        original: None,
        consolidated: false,
        places: bilibi_currency::Places::new(TAX_PLACES),
    };
    let errors = match draft.validate(now, authority, &context) {
        Ok(_) => Vec::new(),
        Err(errs) => errs,
    };
    let mut missing: Vec<MissingField> = errors
        .into_iter()
        .filter(|e| e.field == "buyer" || e.field.starts_with("buyer."))
        .map(|e| {
            let label = field_label(&e.field);
            missing_entry("buyer", e.field, label, None, e.message)
        })
        .collect();
    if let Some(tax_id) = buyer
        .tax_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !authority.valid_format(FormatKind::TaxId, tax_id)
            && !missing.iter().any(|m| m.field == "buyer.tax_id")
        {
            missing.push(missing_entry(
                "buyer",
                "buyer.tax_id",
                "Buyer TIN",
                None,
                authority.format_message(FormatKind::TaxId),
            ));
        }
    }
    dedup_missing(missing)
}

impl Einvoice {
    /// Evaluates a prefilled `document.prefill` draft upfront against the exact
    /// supplier, buyer, document, and line rules of `document.issue`, plus
    /// active-environment submission readiness.
    pub(crate) async fn evaluate_prefill_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        company_name: String,
        draft_json: &Value,
        posted: &[bilibi_finance_ledger::FiscalLine],
        blocking_document: Option<&str>,
    ) -> Result<(bool, Vec<MissingField>, PrefillReadiness)> {
        let authority = Self::authority();
        let snap = self
            .company_snapshot_on(client, scope, company_id, company_name)
            .await?;
        let now = Timestamp::from_second(Timestamp::now().as_second())
            .unwrap_or_else(|_| Timestamp::now());
        let mut for_check = draft_json.clone();
        for_check["issued_at"] = json!(now.to_string());
        let parsed: Draft = serde_json::from_value(for_check)
            .map_err(|_| EinvoiceError::Failed(Error::Internal))?;
        let original = match parsed.original_document_id {
            Some(id) if id > 0 => documents::fetch(client, scope.tenant(), company_id, id).await?,
            _ => None,
        };
        let original_rules = original.as_ref().map(|orig| Original {
            document_type: orig.document.document_type.clone(),
            currency_code: orig.document.currency_code.clone(),
            status: orig.status().to_owned(),
            document_uuid: orig.document_uuid().map(str::to_owned),
        });
        let context = ValidationContext {
            supplier: &snap.profile,
            codes: &snap.codes,
            original: original_rules.as_ref(),
            consolidated: false,
            places: self
                .draft_places(client, scope, parsed.currency_code.as_deref())
                .await?,
        };
        let validation_errors: Vec<FieldError> =
            match parsed.validate_taxed(now, &authority, &context, false, posted) {
                Ok(_) => Vec::new(),
                Err(errs) => errs,
            };
        let mut missing = snap.supplier_missing.clone();
        for err in validation_errors {
            if err.field == "supplier" {
                continue;
            }
            let scope_name = if err.field == "buyer" || err.field.starts_with("buyer.") {
                "buyer"
            } else if err.field == "lines" || err.field.starts_with("lines[") {
                "line"
            } else {
                "document"
            };
            let label = field_label(&err.field);
            missing.push(missing_entry(
                scope_name,
                err.field,
                label,
                None,
                err.message,
            ));
        }
        if let Some(existing_number) = blocking_document {
            missing.push(missing_entry(
                "document",
                "source",
                "Source document",
                None,
                format!("already has an active e-invoice ({existing_number})"),
            ));
        }
        let missing = dedup_missing(missing);
        let count = |name: &str| missing.iter().filter(|m| m.scope == name).count();
        let active_env = if snap.environment == "production" {
            &snap.environments.production
        } else {
            &snap.environments.sandbox
        };
        let ready_to_issue = missing.is_empty();
        let ready_to_submit =
            ready_to_issue && active_env.credentials_configured && snap.signing.ready;
        let summary = PrefillReadiness {
            ready_to_issue,
            ready_to_submit,
            environment: snap.environment,
            document_version: snap.document_version,
            credentials_configured: active_env.credentials_configured,
            signing_ready: snap.signing.ready,
            supplier_missing_count: count("supplier"),
            buyer_missing_count: count("buyer"),
            document_missing_count: count("document"),
            line_missing_count: count("line"),
        };
        Ok((ready_to_issue, missing, summary))
    }
}
