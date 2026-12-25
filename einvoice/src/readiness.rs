//! Single-pass e-invoice readiness check (`finance.einvoice.readiness`)
//! across supplier profile, sandbox/production credential presence (booleans
//! only, never secret values), signing certificate setup, and optional buyer
//! or source document readiness.
use crate::agent_operations::{company, failure, id, identifier, invalid, object, owner, string};
use crate::authority::{Authority, Supplier};
use crate::buyer_prefill::{core_company_facts_on, today_calendar_date};
use crate::code_lists::{self, Codes};
use crate::prefill_check::{dedup_missing, missing_entry, supplier_issues, validate_buyer_only};
use crate::{
    authorize, configuration, supplier_profile, text, Certificate, DraftParty, Einvoice,
    EinvoiceError, PrivateKey, Result, MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, ReadHandler,
    DEFINITIONS,
};
use bilibi_database::{Db, Error};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_party::OrganisationId;
use bilibi_settings::{Resolved, Target};
use bilibi_tenancy::Scope;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const SETUP_HREF: &str = "/finance/einvoice/setup";

/// Whether a readiness prerequisite is satisfied, missing, or optional.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStatus {
    Ready,
    Missing,
    Optional,
}

/// One checklist item in [`EinvoiceReadiness`], mirroring Receivables' readiness shape.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessItem {
    pub key: String,
    pub title: String,
    pub status: ReadinessStatus,
    pub detail: String,
    pub href: String,
}

/// One missing or invalid required field reported upfront by readiness or prefill.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingField {
    pub scope: String,
    pub field: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setting: Option<String>,
    pub message: String,
}

/// Supplier profile readiness (non-secret company e-invoice profile).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SupplierReadiness {
    pub ready: bool,
    pub missing: Vec<String>,
    pub profile: Supplier,
}

/// Per-environment authority credential presence (booleans only; never values).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentCredentialsReadiness {
    pub active: bool,
    pub client_id_set: bool,
    pub client_secret_set: bool,
    pub credentials_configured: bool,
    pub secret_expires_on: Option<String>,
    pub missing: Vec<String>,
}

/// Credential presence for both sandbox and production environments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentsReadiness {
    pub sandbox: EnvironmentCredentialsReadiness,
    pub production: EnvironmentCredentialsReadiness,
}

/// Signing certificate and private key readiness (booleans only; never PEM bytes).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningReadiness {
    pub document_version: String,
    pub signing_required: bool,
    pub certificate_set: bool,
    pub private_key_set: bool,
    pub certificate_valid: bool,
    pub private_key_matches: bool,
    pub ready: bool,
    pub missing: Vec<String>,
}

/// Optional buyer readiness for a named source document or Core company.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuyerReadiness {
    pub ready: bool,
    pub company_id: Option<i64>,
    pub party_name: Option<String>,
    pub missing: Vec<MissingField>,
    pub buyer: DraftParty,
}

/// Complete e-invoice readiness for a company (and optional buyer/source) in one read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EinvoiceReadiness {
    pub company_id: i64,
    pub authority: String,
    pub environment: String,
    pub document_version: String,
    pub ready: bool,
    pub ready_to_issue: bool,
    pub ready_to_submit: bool,
    pub missing: Vec<MissingField>,
    pub items: Vec<ReadinessItem>,
    pub supplier: SupplierReadiness,
    pub environments: EnvironmentsReadiness,
    pub signing: SigningReadiness,
    pub buyer: Option<BuyerReadiness>,
}

/// Compact readiness summary included alongside `missing` in `document.prefill`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrefillReadiness {
    pub ready_to_issue: bool,
    pub ready_to_submit: bool,
    pub environment: String,
    pub document_version: String,
    pub credentials_configured: bool,
    pub signing_ready: bool,
    pub supplier_missing_count: usize,
    pub buyer_missing_count: usize,
    pub document_missing_count: usize,
    pub line_missing_count: usize,
}

/// Optional buyer/source selectors for [`Einvoice::readiness`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadinessQuery {
    pub source: Option<(String, String)>,
    pub customer_company_id: Option<i64>,
}

pub(crate) struct CompanySnapshot {
    pub environment: String,
    pub document_version: String,
    pub profile: Supplier,
    pub codes: BTreeMap<String, Codes>,
    pub supplier_missing: Vec<MissingField>,
    pub supplier_missing_fields: Vec<String>,
    pub environments: EnvironmentsReadiness,
    pub signing: SigningReadiness,
}

fn item(
    key: &str,
    title: &str,
    status: ReadinessStatus,
    detail: impl Into<String>,
) -> ReadinessItem {
    ReadinessItem {
        key: key.into(),
        title: title.into(),
        status,
        detail: detail.into(),
        href: SETUP_HREF.into(),
    }
}

impl Einvoice {
    pub(crate) async fn company_snapshot_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        company_name: String,
    ) -> Result<CompanySnapshot> {
        let authority = Self::authority();
        let target = Target::Company(
            OrganisationId::new(company_id).map_err(|_| EinvoiceError::CompanyNotFound)?,
        );
        let supplier_keys: Vec<String> = configuration::SUPPLIER_FIELDS
            .iter()
            .map(|field| configuration::supplier_key(field))
            .collect();
        let mut keys: Vec<&str> = vec![
            "finance.einvoice.environment",
            "finance.einvoice.document_version",
            "finance.einvoice.sandbox.client_id",
            "finance.einvoice.sandbox.secret_expires_on",
            "finance.einvoice.production.client_id",
            "finance.einvoice.production.secret_expires_on",
        ];
        keys.extend(supplier_keys.iter().map(String::as_str));
        let sql = client.sql_client().await?;
        let values = self
            .settings
            .resolve_many(sql, scope, target, &keys)
            .await?;
        // Never return secret values; masked resolution reports only presence.
        let masked = self
            .settings
            .resolve_masked(
                sql,
                scope,
                target,
                &[
                    "finance.einvoice.sandbox.client_secret",
                    "finance.einvoice.production.client_secret",
                    "finance.einvoice.certificate_pem",
                    "finance.einvoice.private_key_pem",
                ],
            )
            .await?;
        let val = |key: &str| values.get(key).and_then(|r| text(&r.value));
        let is_secret_set = |key: &str| {
            masked
                .get(key)
                .is_some_and(|r: &Resolved| r.source.is_some())
        };
        let environment = val("finance.einvoice.environment").unwrap_or_else(|| "sandbox".into());
        let document_version = val("finance.einvoice.document_version")
            .unwrap_or_else(|| crate::myinvois::VERSION.into());
        let env_check = |env: &str| {
            let client_id_set = val(&format!("finance.einvoice.{env}.client_id")).is_some();
            let client_secret_set = is_secret_set(&format!("finance.einvoice.{env}.client_secret"));
            let secret_expires_on = val(&format!("finance.einvoice.{env}.secret_expires_on"))
                .filter(|d| d.parse::<jiff::civil::Date>().is_ok());
            let mut missing = Vec::new();
            if !client_id_set {
                missing.push("client_id".into());
            }
            if !client_secret_set {
                missing.push("client_secret".into());
            }
            EnvironmentCredentialsReadiness {
                active: environment == env,
                client_id_set,
                client_secret_set,
                credentials_configured: client_id_set && client_secret_set,
                secret_expires_on,
                missing,
            }
        };
        let environments = EnvironmentsReadiness {
            sandbox: env_check("sandbox"),
            production: env_check("production"),
        };

        let signing_required = authority
            .document_versions()
            .iter()
            .find(|v| v.version == document_version)
            .is_some_and(|v| v.signed);
        let cert_key = "finance.einvoice.certificate_pem";
        let priv_key = "finance.einvoice.private_key_pem";
        let certificate_set = is_secret_set(cert_key);
        let private_key_set = is_secret_set(priv_key);
        let (certificate_valid, private_key_matches) =
            if certificate_set && self.settings.encryption_available() {
                let pem = self.settings.get(sql, scope, target, cert_key).await?;
                match text(&pem.value).as_deref().map(Certificate::parse) {
                    Some(Ok(cert)) => {
                        let key_matches = if private_key_set {
                            let key_pem = self.settings.get(sql, scope, target, priv_key).await?;
                            text(&key_pem.value)
                                .and_then(|p| PrivateKey::parse(&p).ok())
                                .is_some_and(|k| cert.key_matches(&k))
                        } else {
                            false
                        };
                        (true, key_matches)
                    }
                    _ => (false, false),
                }
            } else {
                (false, false)
            };
        let mut signing_missing = Vec::new();
        if signing_required {
            if !certificate_set || !certificate_valid {
                signing_missing.push("certificate_pem".into());
            }
            if !private_key_set || (certificate_valid && !private_key_matches) {
                signing_missing.push("private_key_pem".into());
            }
        }
        let signing_ready = !signing_required
            || (certificate_set && private_key_set && certificate_valid && private_key_matches);
        let signing = SigningReadiness {
            document_version: document_version.clone(),
            signing_required,
            certificate_set,
            private_key_set,
            certificate_valid,
            private_key_matches,
            ready: signing_ready,
            missing: signing_missing,
        };

        let mut codes = BTreeMap::new();
        for list in code_lists::lists(authority.id()) {
            codes.insert(
                list.to_owned(),
                code_lists::codes(client, scope.tenant(), company_id, authority.id(), list).await?,
            );
        }
        let profile = supplier_profile(&values, company_name);
        let (supplier_missing, supplier_missing_fields) =
            supplier_issues(&authority, &profile, &codes);
        Ok(CompanySnapshot {
            environment,
            document_version,
            profile,
            codes,
            supplier_missing,
            supplier_missing_fields,
            environments,
            signing,
        })
    }

    /// Evaluates supplier settings, per-environment credentials, signing key
    /// setup, and optional buyer/source readiness in one read (`finance.einvoice.view`).
    pub async fn readiness(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        query: &ReadinessQuery,
    ) -> Result<EinvoiceReadiness> {
        let client = db.get().await.map_err(Error::from)?;
        self.readiness_on(&**client, scope, company_id, query).await
    }

    pub(crate) async fn readiness_on(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        query: &ReadinessQuery,
    ) -> Result<EinvoiceReadiness> {
        let target = self
            .operation_company(client, scope, company_id, VIEW)
            .await?;
        let snap = self
            .company_snapshot_on(client, scope, company_id, target.name)
            .await?;
        let authority = Self::authority();
        let active_env = if snap.environment == "production" {
            &snap.environments.production
        } else {
            &snap.environments.sandbox
        };

        let mut missing = snap.supplier_missing.clone();
        let env_title = if snap.environment == "production" {
            "Production"
        } else {
            "Sandbox"
        };
        if !active_env.client_id_set {
            missing.push(missing_entry(
                "credentials",
                format!("{}.client_id", snap.environment),
                format!("{env_title} client ID"),
                Some(format!("finance.einvoice.{}.client_id", snap.environment)),
                "is not configured",
            ));
        }
        if !active_env.client_secret_set {
            missing.push(missing_entry(
                "credentials",
                format!("{}.client_secret", snap.environment),
                format!("{env_title} client secret"),
                Some(format!(
                    "finance.einvoice.{}.client_secret",
                    snap.environment
                )),
                "is not configured",
            ));
        }
        if snap.signing.signing_required {
            if !snap.signing.certificate_set {
                missing.push(missing_entry(
                    "signing",
                    "signing.certificate_pem",
                    "Signing certificate (PEM)",
                    Some("finance.einvoice.certificate_pem".into()),
                    "is not configured",
                ));
            } else if !snap.signing.certificate_valid {
                missing.push(missing_entry(
                    "signing",
                    "signing.certificate_pem",
                    "Signing certificate (PEM)",
                    Some("finance.einvoice.certificate_pem".into()),
                    "is unreadable or invalid",
                ));
            }
            if !snap.signing.private_key_set {
                missing.push(missing_entry(
                    "signing",
                    "signing.private_key_pem",
                    "Signing private key (PEM)",
                    Some("finance.einvoice.private_key_pem".into()),
                    "is not configured",
                ));
            } else if snap.signing.certificate_valid && !snap.signing.private_key_matches {
                missing.push(missing_entry(
                    "signing",
                    "signing.private_key_pem",
                    "Signing private key (PEM)",
                    Some("finance.einvoice.private_key_pem".into()),
                    "does not match the signing certificate",
                ));
            }
        }

        let buyer = if let Some((ref module, ref record)) = query.source {
            let Some(source) = self
                .ledger
                .fiscal_source_on(client, scope, company_id, module, record)
                .await
                .map_err(crate::fiscal::ledger_error)?
            else {
                return Err(invalid(
                    "source",
                    "is not an issued invoice or credit note you can read",
                ));
            };
            let draft_party = self
                .buyer(
                    client,
                    scope,
                    company_id,
                    &snap.environment,
                    &source,
                    &authority,
                )
                .await?;
            let buyer_missing = validate_buyer_only(&draft_party, &authority, &snap.codes);
            let core_id = source
                .party
                .party_id
                .filter(|_| source.party.party_kind.as_deref() == Some("company"));
            Some(BuyerReadiness {
                ready: buyer_missing.is_empty(),
                company_id: core_id,
                party_name: draft_party.name.clone(),
                missing: buyer_missing,
                buyer: draft_party,
            })
        } else if let Some(customer_company_id) = query.customer_company_id {
            let as_of = today_calendar_date(client, scope).await?;
            let core =
                core_company_facts_on(client, scope, customer_company_id, &as_of, &authority, true)
                    .await?
                    .ok_or(EinvoiceError::CompanyNotFound)?;
            let draft_party = self
                .buyer_from_core(
                    client,
                    scope.tenant(),
                    company_id,
                    &snap.environment,
                    core,
                    &authority,
                )
                .await?;
            let buyer_missing = validate_buyer_only(&draft_party, &authority, &snap.codes);
            Some(BuyerReadiness {
                ready: buyer_missing.is_empty(),
                company_id: Some(customer_company_id),
                party_name: draft_party.name.clone(),
                missing: buyer_missing,
                buyer: draft_party,
            })
        } else {
            None
        };
        if let Some(ref b) = buyer {
            missing.extend(b.missing.clone());
        }
        let missing = dedup_missing(missing);

        let supplier_ready = snap.supplier_missing.is_empty();
        let buyer_ready = buyer.as_ref().is_none_or(|b| b.ready);
        let ready_to_issue = supplier_ready && buyer_ready;
        let ready_to_submit =
            ready_to_issue && active_env.credentials_configured && snap.signing.ready;
        let ready = ready_to_submit;

        let mut items = vec![
            if supplier_ready {
                item(
                    "supplier_profile",
                    "Supplier profile",
                    ReadinessStatus::Ready,
                    "All required supplier TIN, registration, industry, contact and address settings are configured.",
                )
            } else {
                item(
                    "supplier_profile",
                    "Supplier profile",
                    ReadinessStatus::Missing,
                    format!(
                        "Set {} in E-invoice settings.",
                        snap.supplier_missing_fields.join(", ")
                    ),
                )
            },
            if active_env.credentials_configured {
                item(
                    "credentials",
                    &format!("{env_title} API credentials"),
                    ReadinessStatus::Ready,
                    format!("{env_title} client ID and client secret are configured."),
                )
            } else {
                item(
                    "credentials",
                    &format!("{env_title} API credentials"),
                    ReadinessStatus::Missing,
                    format!(
                        "Configure {} for the active {} environment.",
                        active_env.missing.join(" and "),
                        snap.environment
                    ),
                )
            },
            if !snap.signing.signing_required {
                item(
                    "signing",
                    "Signing certificate and key",
                    ReadinessStatus::Optional,
                    format!(
                        "Document version {} is unsigned; signing certificate is optional.",
                        snap.document_version
                    ),
                )
            } else if snap.signing.ready {
                item(
                    "signing",
                    "Signing certificate and key",
                    ReadinessStatus::Ready,
                    "Signing certificate and matching private key are configured.",
                )
            } else {
                item(
                    "signing",
                    "Signing certificate and key",
                    ReadinessStatus::Missing,
                    format!(
                        "Document version {} requires a valid signing certificate and matching private key.",
                        snap.document_version
                    ),
                )
            },
        ];
        if let Some(ref b) = buyer {
            items.push(if b.ready {
                item(
                    "buyer",
                    "Buyer facts",
                    ReadinessStatus::Ready,
                    "All required buyer identification, contact and address fields are ready.",
                )
            } else {
                let names: Vec<&str> = b.missing.iter().map(|m| m.field.as_str()).collect();
                item(
                    "buyer",
                    "Buyer facts",
                    ReadinessStatus::Missing,
                    format!("Missing or invalid buyer fields: {}.", names.join(", ")),
                )
            });
        }

        Ok(EinvoiceReadiness {
            company_id,
            authority: authority.id().into(),
            environment: snap.environment,
            document_version: snap.document_version,
            ready,
            ready_to_issue,
            ready_to_submit,
            missing,
            items,
            supplier: SupplierReadiness {
                ready: supplier_ready,
                missing: snap.supplier_missing_fields,
                profile: snap.profile,
            },
            environments: snap.environments,
            signing: snap.signing,
            buyer,
        })
    }
}

fn parse_readiness_query(input: &Value) -> Result<ReadinessQuery> {
    let has_source_obj = input.get("source").is_some_and(|v| !v.is_null());
    let has_source_kind = input.get("source_kind").is_some_and(|v| !v.is_null());
    let has_source_id = input.get("source_id").is_some_and(|v| !v.is_null());
    if has_source_obj && (has_source_kind || has_source_id) {
        return Err(invalid(
            "source",
            "cannot be combined with source_kind/source_id",
        ));
    }
    let source = if has_source_obj {
        let text = |key: &str| {
            input["source"][key]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty() && t.len() <= 100)
                .map(str::to_owned)
                .ok_or_else(|| invalid("source", "names a module and a record"))
        };
        Some((text("module")?, text("record")?))
    } else if has_source_kind || has_source_id {
        let kind = input["source_kind"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("source_kind", "is required with source_id"))?;
        let module = match kind {
            "invoice" | "credit_note" | "finance/receivables" => "finance/receivables",
            _ => return Err(invalid("source_kind", "must be invoice or credit_note")),
        };
        let source_id = id(input, "source_id")
            .map_err(|_| invalid("source_id", "must be a positive integer"))?;
        Some((module.to_owned(), format!("document:{source_id}")))
    } else {
        None
    };
    let customer_company_id = match input.get("customer_company_id") {
        None | Some(Value::Null) => None,
        Some(_) => Some(
            id(input, "customer_company_id")
                .map_err(|_| invalid("customer_company_id", "must be a positive integer"))?,
        ),
    };
    if source.is_some() && customer_company_id.is_some() {
        return Err(invalid(
            "customer_company_id",
            "cannot be combined with source",
        ));
    }
    Ok(ReadinessQuery {
        source,
        customer_company_id,
    })
}

struct ReadinessOp;
impl ReadHandler for ReadinessOp {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = owner()?;
            let company_id = company(scope, input).map_err(failure)?;
            let query = parse_readiness_query(input).map_err(failure)?;
            authorize(client.sql_client().await?, scope, company_id, VIEW)
                .await
                .map_err(failure)?;
            let result = service
                .readiness_on(client, scope, company_id, &query)
                .await
                .map_err(failure)?;
            Ok(json!(result).into())
        })
    }
}

fn readiness_input() -> Value {
    object(
        &["company_id"],
        json!({
            "company_id": identifier(),
            "source": object(
                &["module", "record"],
                json!({"module": string(100), "record": string(100)}),
            ),
            "source_kind": {
                "type": "string",
                "enum": ["invoice", "credit_note"],
                "description": "Optional Receivables source kind to pair with source_id when checking buyer readiness."
            },
            "source_id": {
                "type": "integer",
                "minimum": 1,
                "maximum": i64::MAX,
                "description": "Optional Receivables invoice or credit note ID to pair with source_kind."
            },
            "customer_company_id": {
                "type": "integer",
                "minimum": 1,
                "maximum": i64::MAX,
                "description": "Optional Core company ID to check buyer TIN, registration and address readiness for."
            }
        }),
    )
}

fn readiness_output() -> Value {
    json!({
        "type": "object",
        "description": "Structured e-invoice readiness across supplier profile, sandbox/production credential presence (booleans only, never secrets), signing key status, and optional buyer facts, with a flat missing-fields list."
    })
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "finance/einvoice.readiness_operation",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions {
            operations: &[Operation {
                key: "finance.einvoice.readiness",
                title: "Check e-invoice setup and buyer readiness",
                summary: "Check supplier e-invoice settings, sandbox and production credential presence (booleans only, never secrets), signing certificate readiness, and optional source or customer Core company buyer facts in one read.",
                keywords: &["readiness", "checklist", "setup", "credentials", "supplier", "buyer", "prefill"],
                capability: VIEW,
                input: readiness_input,
                output: readiness_output,
                handler: Handler::Read(&ReadinessOp),
                channels: Channels::Every,
                step_up: &[],
            }],
            guides: &[],
        },
    )
}
