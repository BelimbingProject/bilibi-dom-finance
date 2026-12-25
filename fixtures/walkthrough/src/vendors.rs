//! Reusable linked vendor setup for disposable Finance walkthroughs.
use bilibi_database::Db;
use bilibi_finance_ledger::PartyLinks;
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use serde_json::json;

pub async fn vendor(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    company: i64,
    code: &str,
    name: &str,
) -> Result<i64, Box<dyn std::error::Error>> {
    let p = services.get::<bilibi_finance_payables::Payables>(bilibi_finance_payables::SERVICE)?;
    if let Some(v) = p
        .list_vendors(db, scope, company, 0, 500)
        .await?
        .into_iter()
        .find(|v| v.code == code)
    {
        return Ok(v.id);
    }
    let core = services.get::<bilibi_company::CompanyService>(bilibi_company::SERVICE)?;
    let name = format!("{name} ({code})");
    let existing = {
        let client = db.get_mut().await?;
        bilibi_company::list(
            client,
            scope,
            &bilibi_company::Params {
                q: name.clone(),
                ..bilibi_company::Params::default()
            },
        )
        .await?
        .rows
        .into_iter()
        .find(|c| c.name == name)
    };
    let core_company_id = if let Some(existing) = existing {
        existing.id
    } else {
        match core
            .create_company(
                db,
                scope,
                &bilibi_company::NewCompany {
                    name,
                    code: Some(code.into()),
                    status: Some("active".into()),
                    ..bilibi_company::NewCompany::default()
                },
            )
            .await?
        {
            bilibi_company::CreateOutcome::Created(c) => c.id,
            bilibi_company::CreateOutcome::Refused(e) => {
                return Err(format!("fixture company refused: {e:?}").into());
            }
        }
    };
    Ok(p.create_vendor(
        db,
        scope,
        company,
        &bilibi_finance_payables::VendorInput {
            record_kind: Some("company".into()),
            record_id: Some(core_company_id),
            new_company: None,
            new_person: None,
            payment_terms_days: 0,
            payable_account_id: None,
            expense_account_id: None,
            tax_code_id: None,
            active: true,
            ..Default::default()
        },
    )
    .await?
    .id)
}

/// More suppliers than a page holds, read back through the contract the
/// Suppliers page and an agent use: every supplier is on exactly one page and
/// with the party facts the single-record read gives, a search finds one by code
/// or by name, and only the supplier Companies does not record says so.
pub async fn prove_page(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    company: i64,
) -> Result<(), Box<dyn std::error::Error>> {
    const PAGE: &str = "finance.payables.vendor.page";
    let contracts =
        services.get::<bilibi_agent_api::page::PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let p = services.get::<bilibi_finance_payables::Payables>(bilibi_finance_payables::SERVICE)?;
    let parties = services.get::<bilibi_tenancy::PartyProofs>("base/tenancy.parties")?;
    let links = PartyLinks::new(&parties);
    for n in 1..=30 {
        vendor(
            db,
            services,
            scope,
            company,
            &format!("PAGED-{n:02}"),
            "Paged supplier",
        )
        .await?;
    }
    let every = p.list_vendors(db, scope, company, 0, 500).await?;
    let unlinked = every
        .iter()
        .find(|v| v.code == "PAGED-07")
        .ok_or("PAGED-07 is a supplier")?
        .clone();
    // Identity state: Companies no longer records this one as a supplier.
    db.get()
        .await?
        .execute(
            "UPDATE company_relationships SET unlinked_at=now() WHERE source_organisation_id=$1 AND target_organisation_id=$2",
            &[&company, &unlinked.party.id],
        )
        .await?;
    let mut codes = Vec::new();
    let mut linked_only = 0;
    for number in 1.. {
        let answer = contracts
            .read(
                db,
                scope,
                PAGE,
                &json!({"company_id": company, "page": number, "page_size": 10}),
            )
            .await?["result"]
            .take();
        let records = answer["records"].as_array().ok_or("records")?.clone();
        for record in &records {
            if record["vendor"].is_null() {
                linked_only += 1;
                continue;
            }
            let id = record["vendor"]["id"].as_i64().ok_or("vendor id")?;
            let kind = record["vendor"]["record_kind"]
                .as_str()
                .ok_or("record kind")?;
            let party = record["vendor"]["record_id"]
                .as_str()
                .ok_or("record id")?
                .parse::<i64>()?;
            let facts = {
                let client = db.get().await?;
                links.summary(&**client, scope, kind, party).await?
            };
            assert_eq!(
                record["vendor"]["party"],
                json!(facts),
                "a supplier's party is as the single-record read gives it"
            );
            assert_eq!(record["vendor"]["code"], json!(facts.code));
            assert_eq!(
                record["recorded_in_companies"],
                json!(id != unlinked.id),
                "{}",
                record["vendor"]["code"]
            );
            codes.push(record["vendor"]["code"].as_str().ok_or("code")?.to_owned());
        }
        if number * 10 >= answer["total"].as_i64().ok_or("total")? {
            break;
        }
    }
    assert_eq!(codes.len(), every.len(), "every supplier is on one page");
    assert!(codes.is_sorted(), "suppliers are in code order: {codes:?}");
    for search in ["paged-07", "supplier (PAGED-07)"] {
        let found = contracts
            .read(
                db,
                scope,
                PAGE,
                &json!({"company_id": company, "search": search}),
            )
            .await?;
        assert_eq!(found["result"]["total"], 1, "{search}");
        assert_eq!(found["result"]["records"][0]["vendor"]["id"], unlinked.id);
    }
    println!(
        "Suppliers page: {} suppliers and {linked_only} only in Companies over pages of 10, each party as its single-record read gives it; one found by code and by name; only PAGED-07 is missing from Companies",
        codes.len()
    );
    Ok(())
}
