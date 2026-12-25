//! Core company and billing-address lookup and 3-tier buyer merging for
//! e-invoice prefill (`document.prefill`, `party.prefill`) and readiness checks.
use crate::authority::Authority;
use crate::{DraftAddress, DraftParty, Einvoice, EinvoiceError, PartySnapshot, Result};
use bilibi_agent_api::OperationClient;
use bilibi_database::Error;
use bilibi_finance_ledger::FiscalSource;
use bilibi_party::{CalendarDate, OrganisationId, PartyId};
use bilibi_tenancy::Scope;

/// Non-restricted Core company and billing address facts pulled for a buyer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CorePartyFacts {
    pub name: Option<String>,
    pub tax_id: Option<String>,
    pub registration_number: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address: Option<DraftAddress>,
}

fn blank(value: &Option<String>) -> bool {
    value.as_deref().is_none_or(|text| text.trim().is_empty())
}

fn non_blank(raw: Option<String>) -> Option<String> {
    raw.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

/// Today where the person's company is, as Core dates a new address.
pub(crate) async fn today_calendar_date(
    client: &dyn OperationClient,
    scope: &Scope,
) -> Result<CalendarDate> {
    let today = bilibi_datetime::company_today(client, scope, scope.current_company()).await?;
    CalendarDate::try_from(today.to_string()).map_err(|_| Error::Internal.into())
}

/// Reads the active billing/primary address for a Core company under the
/// caller's `core.address.view` permission. Returns `(None, None)` when absent
/// or the caller cannot view Addresses.
pub(crate) async fn core_billing_address_on(
    client: &dyn OperationClient,
    scope: &Scope,
    core_company_id: i64,
    as_of: &CalendarDate,
    authority: &impl Authority,
) -> Result<(Option<DraftAddress>, Option<String>)> {
    let Ok(org_id) = OrganisationId::new(core_company_id) else {
        return Ok((None, None));
    };
    let owner = PartyId::Organisation(org_id);
    let attached = match bilibi_address::billing_address(client, scope, owner, as_of).await {
        Ok(Some(attached)) => attached,
        Ok(None) => {
            // An address added in Core after an older invoice was issued starts
            // on the day it is added by default; fall back to today's active billing
            // address when none was effective on the invoice date.
            let today = today_calendar_date(client, scope).await?;
            if as_of == &today {
                return Ok((None, None));
            }
            match bilibi_address::billing_address(client, scope, owner, &today).await {
                Ok(Some(attached)) => attached,
                Ok(None) | Err(Error::Forbidden | Error::Unauthorized | Error::NotFound) => {
                    return Ok((None, None));
                }
                Err(other) => return Err(EinvoiceError::Failed(other)),
            }
        }
        Err(Error::Forbidden | Error::Unauthorized | Error::NotFound) => {
            return Ok((None, None));
        }
        Err(other) => return Err(EinvoiceError::Failed(other)),
    };
    let addr = attached.address.address;
    let lines: Vec<String> = [addr.line1, addr.line2, addr.line3]
        .into_iter()
        .filter_map(non_blank)
        .collect();
    let city = non_blank(addr.locality);
    let postcode = non_blank(addr.postcode);
    let country_code =
        non_blank(addr.country_iso).and_then(|iso| authority.country_code(&iso).map(str::to_owned));
    let state_code = non_blank(addr.admin1_code)
        .and_then(|code| authority.state_code(&code).map(str::to_owned))
        .or_else(|| {
            country_code
                .as_deref()
                .filter(|code| *code != "MYS")
                .map(|_| "17".to_owned())
        });
    let phone = if attached.address.restricted.iter().any(|f| f == "phone")
        || attached.address.masked.iter().any(|f| f == "phone")
    {
        None
    } else {
        non_blank(addr.phone)
    };
    let has_any = !lines.is_empty()
        || city.is_some()
        || postcode.is_some()
        || state_code.is_some()
        || country_code.is_some();
    let draft = has_any.then_some(DraftAddress {
        lines,
        city,
        postcode,
        state_code,
        country_code,
    });
    Ok((draft, phone))
}

/// Reads visible Core company facts (TIN, registration number, email, phone)
/// and active billing address under the caller's Core permissions. When
/// `strict` is true, missing/inaccessible companies refuse with `CompanyNotFound`
/// or `Unauthorized`; when false, they degrade cleanly to `Ok(None)`.
pub(crate) async fn core_company_facts_on(
    client: &dyn OperationClient,
    scope: &Scope,
    core_company_id: i64,
    as_of: &CalendarDate,
    authority: &impl Authority,
    strict: bool,
) -> Result<Option<CorePartyFacts>> {
    let (company, masked) = match bilibi_company::detail(client, scope, core_company_id).await {
        Ok(found) => found,
        Err(Error::NotFound) => {
            return if strict {
                Err(EinvoiceError::CompanyNotFound)
            } else {
                Ok(None)
            };
        }
        Err(Error::Forbidden | Error::Unauthorized) => {
            return if strict {
                Err(EinvoiceError::Unauthorized)
            } else {
                Ok(None)
            };
        }
        Err(other) => return Err(EinvoiceError::Failed(other)),
    };
    let unmasked = |field: &str, value: Option<String>| -> Option<String> {
        if masked.contains(field) {
            None
        } else {
            non_blank(value)
        }
    };
    let name = if masked.contains("name") || masked.contains("legal_name") {
        None
    } else {
        non_blank(Some(company.display_name()))
    };
    let (address, address_phone) =
        core_billing_address_on(client, scope, core_company_id, as_of, authority).await?;
    let phone = unmasked("phone", Some(company.phone)).or(address_phone);
    Ok(Some(CorePartyFacts {
        name,
        tax_id: unmasked("tax_id", Some(company.tax_id)),
        registration_number: unmasked("registration_number", company.registration_number),
        email: unmasked("email", Some(company.email)),
        phone,
        address,
    }))
}

impl Einvoice {
    async fn last_buyer_snapshot(
        client: &dyn OperationClient,
        tenant: i64,
        company_id: i64,
        environment: &str,
        tax_id: &Option<String>,
        name: &Option<String>,
        authority: &impl Authority,
    ) -> Result<PartySnapshot> {
        let self_billed: Vec<&str> = authority.self_billed_document_types();
        Ok(client
            .query_opt(
                "SELECT d.buyer FROM finance_einvoice_documents d \
                 WHERE d.tenant_id = $1 AND d.company_id = $2 AND d.environment = $6 AND NOT (d.document_type = ANY($5)) \
                   AND CASE WHEN $3::text IS NULL THEN d.buyer->>'name' = $4 \
                            ELSE d.buyer->>'tax_id' = $3 END \
                 ORDER BY d.id DESC LIMIT 1",
                &[&tenant, &company_id, tax_id, name, &self_billed, &environment],
            )
            .await?
            .and_then(|row| serde_json::from_value::<PartySnapshot>(row.get(0)).ok())
            .unwrap_or_default())
    }

    /// The buyer as the record froze it, filling any blank fields from the
    /// linked Core company and active billing address (under the caller's Core
    /// permissions), then from the last e-invoice this company issued to the
    /// same tax ID or name. Explicit source fields are never overwritten.
    pub(crate) async fn buyer(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        company_id: i64,
        environment: &str,
        source: &FiscalSource,
        authority: &impl Authority,
    ) -> Result<DraftParty> {
        let party = &source.party;
        let is_core_company = party.party_kind.as_deref() == Some("company");
        let core = if is_core_company {
            if let Some(core_id) = party.party_id {
                let as_of = match CalendarDate::try_from(source.issue_date.trim().to_owned()) {
                    Ok(day) => day,
                    Err(_) => today_calendar_date(client, scope).await?,
                };
                core_company_facts_on(client, scope, core_id, &as_of, authority, false).await?
            } else {
                None
            }
        } else {
            None
        };
        let pick = |own: &Option<String>, core_val: Option<String>, last: Option<String>| {
            if !blank(own) {
                own.clone()
            } else if !blank(&core_val) {
                core_val
            } else {
                last
            }
        };
        let lookup_tax_id = if !blank(&party.tax_id) {
            party.tax_id.clone()
        } else {
            core.as_ref().and_then(|c| c.tax_id.clone())
        };
        let lookup_name = if !blank(&party.name) {
            party.name.clone()
        } else {
            core.as_ref().and_then(|c| c.name.clone())
        };
        let last = Self::last_buyer_snapshot(
            client,
            scope.tenant(),
            company_id,
            environment,
            &lookup_tax_id,
            &lookup_name,
            authority,
        )
        .await?;
        let core_addr = core.as_ref().and_then(|c| c.address.as_ref());
        let registration_number = pick(
            &party.registration_number,
            core.as_ref().and_then(|c| c.registration_number.clone()),
            last.registration_number,
        );
        let registration_type = last
            .registration_type
            .or_else(|| (is_core_company && !blank(&registration_number)).then(|| "BRN".into()));
        let lines = if !party.address_lines.is_empty() {
            party.address_lines.clone()
        } else if let Some(addr) = core_addr.filter(|a| !a.lines.is_empty()) {
            addr.lines.clone()
        } else {
            last.address.lines
        };
        let country_code = party
            .country
            .as_deref()
            .and_then(|iso| authority.country_code(iso))
            .map(str::to_owned)
            .or_else(|| core_addr.and_then(|a| a.country_code.clone()))
            .or(last.address.country_code);
        let state_code = party
            .state
            .as_deref()
            .and_then(|code| authority.state_code(code))
            .map(str::to_owned)
            .or_else(|| core_addr.and_then(|a| a.state_code.clone()))
            .or(last.address.state_code)
            .or_else(|| {
                country_code
                    .as_deref()
                    .filter(|code| *code != "MYS")
                    .map(|_| "17".to_owned())
            });
        Ok(DraftParty {
            name: pick(
                &party.name,
                core.as_ref().and_then(|c| c.name.clone()),
                None,
            ),
            tax_id: pick(
                &party.tax_id,
                core.as_ref().and_then(|c| c.tax_id.clone()),
                last.tax_id,
            ),
            registration_type,
            registration_number,
            sales_tax_registration: last.sales_tax_registration,
            email: pick(
                &party.email,
                core.as_ref().and_then(|c| c.email.clone()),
                last.email,
            ),
            // A phone as people write it ("+60 3-5555 0102") is sent bare.
            phone: pick(
                &party.phone,
                core.as_ref().and_then(|c| c.phone.clone()),
                last.phone,
            )
            .map(|phone| authority.dialable(&phone)),
            industry_code: None,
            business_activity: None,
            address: Some(DraftAddress {
                lines,
                city: pick(
                    &party.city,
                    core_addr.and_then(|a| a.city.clone()),
                    last.address.city,
                ),
                postcode: pick(
                    &party.postcode,
                    core_addr.and_then(|a| a.postcode.clone()),
                    last.address.postcode,
                ),
                state_code,
                country_code,
            }),
        })
    }

    /// Builds a buyer draft directly from Core company + billing address facts
    /// plus remembered e-invoice facts (for `finance.einvoice.readiness`).
    pub(crate) async fn buyer_from_core(
        &self,
        client: &dyn OperationClient,
        tenant: i64,
        company_id: i64,
        environment: &str,
        core: CorePartyFacts,
        authority: &impl Authority,
    ) -> Result<DraftParty> {
        let last = Self::last_buyer_snapshot(
            client,
            tenant,
            company_id,
            environment,
            &core.tax_id,
            &core.name,
            authority,
        )
        .await?;
        let registration_number = core.registration_number.or(last.registration_number);
        let registration_type = last
            .registration_type
            .or_else(|| (!blank(&registration_number)).then(|| "BRN".into()));
        let core_addr = core.address;
        let lines = match core_addr.as_ref().filter(|a| !a.lines.is_empty()) {
            Some(addr) => addr.lines.clone(),
            None => last.address.lines,
        };
        let country_code = core_addr
            .as_ref()
            .and_then(|a| a.country_code.clone())
            .or(last.address.country_code);
        let state_code = core_addr
            .as_ref()
            .and_then(|a| a.state_code.clone())
            .or(last.address.state_code)
            .or_else(|| {
                country_code
                    .as_deref()
                    .filter(|code| *code != "MYS")
                    .map(|_| "17".to_owned())
            });
        Ok(DraftParty {
            name: core.name,
            tax_id: core.tax_id.or(last.tax_id),
            registration_type,
            registration_number,
            sales_tax_registration: last.sales_tax_registration,
            email: core.email.or(last.email),
            phone: core
                .phone
                .or(last.phone)
                .map(|phone| authority.dialable(&phone)),
            industry_code: None,
            business_activity: None,
            address: Some(DraftAddress {
                lines,
                city: core_addr
                    .as_ref()
                    .and_then(|a| a.city.clone())
                    .or(last.address.city),
                postcode: core_addr
                    .as_ref()
                    .and_then(|a| a.postcode.clone())
                    .or(last.address.postcode),
                state_code,
                country_code,
            }),
        })
    }
}
