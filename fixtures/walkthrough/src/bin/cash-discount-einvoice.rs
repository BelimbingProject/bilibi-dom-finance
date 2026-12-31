//! Disposable end-to-end proof for Finance cash discounts slice 2:
//! automatic, idempotent fiscal e-invoice credit note (Type 02) staging on
//! cash-discount settlement and debit note (Type 03) staging on reversal,
//! including MYR and foreign-currency (USD) invoices, multi-invoice and partial
//! settlements, catch-up/retry staging, replacement after cancellation,
//! permission isolation, no-orphan-DN guard, reviewed agent plans, UI page
//! rendering, and auditor evidence exports.
use bilibi_agent_api::plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_authz::Reach;
use bilibi_database::{Db, Error};
use bilibi_finance_einvoice::{
    DocumentQuery, Draft, DraftLine, DraftSource, Einvoice, SERVICE as EINVOICE_SERVICE,
};
use bilibi_finance_ledger::{
    AccountType, EntryQuery, Ledger, NewAccount, NewBook, NewExchangeRate, NewExchangeRateType,
    NewFiscalYear,
};
use bilibi_finance_receivables::Receivables;
use bilibi_finance_walkthrough_fixture::clearance::{
    buyer, certificate, jobs_settle, production_status, save, serve, StandIn, CLIENT_ID,
    CLIENT_SECRET,
};
use bilibi_finance_walkthrough_fixture::{sign_in, CHART, CURRENCY, MINOR_UNITS};
use bilibi_party_ids::OrganisationId;
use bilibi_queue::{Config, Executor};
use bilibi_settings::Target;
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::civil::date;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_einvoice_roles!();

struct PlanAuth(Arc<Authentication>, i64);
impl PlanAuthority for PlanAuth {
    fn verify<'a>(
        &'a self,
        tx: &'a tokio_postgres::Transaction<'_>,
    ) -> ProofFuture<'a, PlanIdentity> {
        let user_id = self.1;
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self
                    .0
                    .authenticate_session(tx, 1, user_id, None, Some(1), String::new())
                    .await?,
                credential_binding: format!("cash-discount-einvoice:{user_id}"),
            })
        })
    }
}

fn dec(s: &str) -> Decimal {
    Decimal::from_str_exact(s).expect("decimal")
}

async fn run_plan(
    plans: &Plans,
    auth: &PlanAuth,
    db: &mut Db,
    scope: &Scope,
    key: &str,
    input: Value,
) -> Result<(Value, Value), Box<dyn std::error::Error>> {
    let ops = vec![PlannedOperation {
        key: key.to_owned(),
        input,
    }];
    let preview = plans.preview(db, auth, &ops).await?;
    assert_eq!(
        preview["valid"], true,
        "plan preview for {key} failed: {preview}"
    );
    let review = preview["results"][0]["preview"]["result"].clone();
    let committed = plans.commit(db, scope, auth, &ops).await?;
    let result = committed["results"][0]["result"]["result"].clone();
    Ok((review, result))
}

fn invoice_draft(
    doc: &bilibi_finance_receivables::Document,
    exchange_rate: Option<Decimal>,
) -> Draft {
    let now = Timestamp::now();
    let issued_at = Timestamp::from_second(now.as_second()).unwrap_or(now);
    let code_number = doc
        .document_reference
        .clone()
        .expect("issued document reference");
    Draft {
        document_type: Some("01".into()),
        code_number: Some(code_number),
        issued_at: Some(issued_at),
        currency_code: Some(doc.currency_code.clone()),
        exchange_rate,
        buyer: Some(buyer()),
        lines: doc
            .lines
            .iter()
            .map(|l| DraftLine {
                description: Some(l.description.clone()),
                classification_code: Some("022".into()),
                quantity: Some(l.quantity),
                unit_code: Some("C62".into()),
                unit_price: Some(l.unit_price),
                tax_type: Some(
                    if l.tax_rate.is_some_and(|r| !r.is_zero()) {
                        "02"
                    } else {
                        "06"
                    }
                    .into(),
                ),
                tax_rate: Some(l.tax_rate.unwrap_or_default()),
                ..DraftLine::default()
            })
            .collect(),
        source: Some(DraftSource {
            module: Some("finance/receivables".into()),
            record: Some(format!("document:{}", doc.id)),
            ledger_entry_id: doc.ledger_entry_id,
        }),
        ..Draft::default()
    }
}

async fn issue_and_validate_invoice_einvoice(
    db: &mut Db,
    einvoice: &Einvoice,
    scope: &Scope,
    company: i64,
    doc: &bilibi_finance_receivables::Document,
    exchange_rate: Option<Decimal>,
) -> Result<bilibi_finance_einvoice::DocumentView, Box<dyn std::error::Error>> {
    let draft = invoice_draft(doc, exchange_rate);
    let issued = einvoice.issue_document(db, scope, company, &draft).await?;
    einvoice
        .submit_document(db, scope, company, issued.document.id)
        .await?;
    let client = db.get().await?;
    jobs_settle(client).await?;
    let view = einvoice
        .get_document(db, scope, company, issued.document.id)
        .await?;
    assert_eq!(
        view.status, "valid",
        "expected validated Type 01 e-invoice, got {}",
        view.status
    );
    assert!(view.document_uuid.is_some());
    Ok(view)
}

async fn render_page(
    services: &bilibi_module_registry::Services,
    db: &mut Db,
    scope: &Scope,
    service_id: &str,
    operation: &'static str,
    path: HashMap<String, String>,
) -> Result<String, Box<dyn std::error::Error>> {
    let pages = services.get::<PageService<Scope, Error>>(service_id)?;
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path: &path,
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await
        .map_err(|e| format!("mount {service_id}/{operation}: {e:?}"))?
        .expect("live state");
    let body = state
        .update(LiveRequest {
            db,
            scope,
            credential: "",
            input: LiveInput::Refresh,
        })
        .await
        .map_err(|e| format!("refresh {service_id}/{operation}: {e:?}"))?;
    Ok(body.html)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:3192".into());
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_database::seeds::run(db, &modules, app.services.catalog()?, &app.services).await?;
    let services = &app.services;
    bilibi_finance_walkthrough_fixture::without_step_up(services)?;
    bilibi_finance_walkthrough_fixture::install_platform(db).await?;
    bilibi_finance_walkthrough_fixture::install_staff(db).await?;
    services
        .get::<Grants>("base/authz.grants")?
        .reconcile(db)
        .await?;

    let grants = services.get::<Grants>("base/authz.grants")?;
    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let admin = sign_in(db, services, 1, 4).await?;
    let mut full_caps: Vec<&str> = Vec::new();
    full_caps.extend(bilibi_finance_ledger::CAPABILITIES);
    full_caps.extend(bilibi_finance_attachments::CAPABILITIES);
    full_caps.extend(bilibi_finance_receivables::CAPABILITIES);
    full_caps.extend(bilibi_finance_einvoice::CAPABILITIES);
    full_caps.extend([
        bilibi_company::VIEW,
        bilibi_company::UPDATE,
        "admin.person.view",
        "admin.address.view",
        "base.settings.global.manage",
    ]);
    for user in [1, 4] {
        for cap in &full_caps {
            grants
                .set_direct(db, &admin, user, cap, Some(Direct::Allow(Reach::All)))
                .await?;
        }
    }

    // User 2 (clerk): Receivables + Ledger posting/view ONLY, NO finance.einvoice.documents.issue!
    let clerk_caps: Vec<&str> = vec![
        bilibi_finance_receivables::VIEW,
        bilibi_finance_receivables::POST_PAYMENTS,
        bilibi_finance_ledger::VIEW,
        bilibi_finance_ledger::POST_ENTRIES,
        bilibi_finance_einvoice::VIEW,
    ];
    for cap in &clerk_caps {
        grants
            .set_direct(db, &admin, 2, cap, Some(Direct::Allow(Reach::All)))
            .await?;
    }

    let manager = sign_in(db, services, 1, 1).await?;
    let clerk = sign_in(db, services, 1, 2).await?;
    let company = 1;

    // Open Company 1 MYR book, chart, fiscal year, and USD exchange rates.
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let _ = bilibi_finance_walkthrough_fixture::open_book_alone(&ledger, db,
            &manager,
            company,
            &NewBook {
                currency_code: CURRENCY.into(),
                minor_units: MINOR_UNITS,
            },
        )
        .await?;
    let mut by_code = HashMap::new();
    for (code, name, account_type, retained_earnings) in CHART {
        let mut new = NewAccount::new(code, name, account_type);
        new.retained_earnings = retained_earnings;
        let acct = ledger.create_account(db, &manager, company, &new).await?;
        by_code.insert(code.to_owned(), acct.id);
    }
    for (code, name, kind) in [
        ("4100", "Cash discounts allowed", AccountType::Income),
        ("4900", "Realized FX gain", AccountType::Income),
        ("6900", "Realized FX loss", AccountType::Expense),
    ] {
        let acct = ledger
            .create_account(db, &manager, company, &NewAccount::new(code, name, kind))
            .await?;
        by_code.insert(code.to_owned(), acct.id);
    }
    ledger
        .open_fiscal_year(
            db,
            &manager,
            company,
            &NewFiscalYear {
                start_date: Some(date(2026, 1, 1)),
                end_date: Some(date(2026, 12, 31)),
            },
        )
        .await?;
    ledger
        .create_exchange_rate_type(
            db,
            &manager,
            company,
            &NewExchangeRateType::new("spot", "Spot"),
        )
        .await?;
    ledger
        .record_exchange_rate(
            db,
            &manager,
            company,
            &NewExchangeRate {
                rate_type: "spot".into(),
                from_currency: "USD".into(),
                to_currency: "MYR".into(),
                effective_date: date(2026, 1, 1),
                rate: dec("4.500000"),
                source: Some("walkthrough".into()),
                note: None,
            },
        )
        .await?;
    ledger
        .record_exchange_rate(
            db,
            &manager,
            company,
            &NewExchangeRate {
                rate_type: "spot".into(),
                from_currency: "USD".into(),
                to_currency: "MYR".into(),
                effective_date: date(2026, 2, 1),
                rate: dec("4.400000"),
                source: Some("walkthrough".into()),
                note: None,
            },
        )
        .await?;

    // Configure Receivables setup, series, cash-discount term, and customer.
    let receivables = services.get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    let bank_id = by_code["1000"];
    let ar_id = by_code["1100"];
    let sales_id = by_code["4000"];
    let disc_id = by_code["4100"];
    let fx_gain_id = by_code["4900"];
    let fx_loss_id = by_code["6900"];
    receivables
        .configure(
            db,
            &manager,
            company,
            &json!({
                "receivable_account_id": ar_id,
                "income_account_id": sales_id,
                "cash_discount_account_id": disc_id,
                "realized_fx_gain_account_id": fx_gain_id,
                "realized_fx_loss_account_id": fx_loss_id,
                "invoice_layout": {"address": "12 Market Way, Kuala Lumpur"},
            }),
        )
        .await?;
    let inv_series = receivables
        .create_series(
            db,
            &manager,
            company,
            &json!({"kind": "invoice", "code": "INV", "name": "Invoices", "prefix": "INV-", "number_width": 5}),
        )
        .await?;
    let rcp_series = receivables
        .create_series(
            db,
            &manager,
            company,
            &json!({"kind": "payment", "code": "RCP", "name": "Receipts", "prefix": "RCP-", "number_width": 5}),
        )
        .await?;
    let term_2_10 = receivables
        .create_cash_discount_term(
            db,
            &manager,
            company,
            &json!({
                "code": "2_10",
                "name": "2% within 10 days",
                "discount_days": 10,
                "rate": "2",
                "account_id": disc_id,
            }),
        )
        .await?;
    let customer = receivables
        .create_customer(
            db,
            &manager,
            company,
            &json!({
                "record_kind": "company",
                "record_id": 2,
                "payment_terms_days": 30,
                "cash_discount_term_id": term_2_10.id,
            }),
        )
        .await?;

    // Configure E-invoice supplier profile, credentials, certificate, and loopback StandIn authority.
    let standin = Arc::new(StandIn::default());
    let api_url = serve(standin.clone()).await?;
    let (cert_pem, key_pem) = certificate()?;
    let target = Target::Company(OrganisationId::new(company)?);
    save(
        db,
        services,
        &admin,
        Target::Global,
        "finance.einvoice.sandbox.api_url",
        json!(api_url),
    )
    .await?;
    save(
        db,
        services,
        &admin,
        Target::Global,
        "finance.einvoice.sandbox.portal_url",
        json!("https://preprod.myinvois.hasil.gov.my"),
    )
    .await?;
    for (key, value) in [
        ("finance.einvoice.environment", json!("sandbox")),
        ("finance.einvoice.document_version", json!("1.1")),
        ("finance.einvoice.sandbox.client_id", json!(CLIENT_ID)),
        (
            "finance.einvoice.sandbox.client_secret",
            json!(CLIENT_SECRET),
        ),
        ("finance.einvoice.certificate_pem", json!(cert_pem)),
        ("finance.einvoice.private_key_pem", json!(key_pem)),
        (
            "finance.einvoice.supplier.name",
            json!("Walkthrough One Sdn Bhd"),
        ),
        ("finance.einvoice.supplier.tax_id", json!("C2584563222")),
        ("finance.einvoice.supplier.registration_type", json!("BRN")),
        (
            "finance.einvoice.supplier.registration_number",
            json!("201901234567"),
        ),
        ("finance.einvoice.supplier.industry_code", json!("46510")),
        (
            "finance.einvoice.supplier.business_activity",
            json!("Wholesale trade"),
        ),
        ("finance.einvoice.supplier.phone", json!("+60355550101")),
        (
            "finance.einvoice.supplier.email",
            json!("billing@example.test"),
        ),
        (
            "finance.einvoice.supplier.address_line1",
            json!("10 Jalan Utama"),
        ),
        ("finance.einvoice.supplier.city", json!("Kuala Lumpur")),
        ("finance.einvoice.supplier.postcode", json!("50000")),
        ("finance.einvoice.supplier.state_code", json!("14")),
        ("finance.einvoice.supplier.country_code", json!("MYS")),
    ] {
        let saved = save(db, services, &admin, target, key, value).await?;
        assert_eq!(saved, "stored", "setting {key} failed: {saved}");
    }

    // Start the real Base Queue executor for e-invoice submit & poll workers.
    let executor = Executor::from_services(
        services,
        &pool,
        Config {
            concurrency: 2,
            poll_interval: Duration::from_millis(50),
            lease_seconds: 30,
            max_runtime: Duration::from_secs(120),
        },
    )?;
    let (stop_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(executor.run(shutdown_rx));

    let einvoice = services.get::<Einvoice>(EINVOICE_SERVICE)?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let manager_auth = PlanAuth(auth.clone(), 1);

    struct Issuer {
        receivables: Arc<Receivables>,
        scope: Scope,
        company: i64,
        series_id: i64,
        customer_id: i64,
        sales_id: i64,
        term_id: i64,
    }
    impl Issuer {
        async fn issue(
            &self,
            db: &mut Db,
            date_str: &str,
            currency: &str,
            price: &str,
            desc: &str,
            with_term: bool,
        ) -> Result<bilibi_finance_receivables::Document, Box<dyn std::error::Error>> {
            let mut body = json!({
                "kind": "invoice",
                "series_id": self.series_id,
                "customer_id": self.customer_id,
                "currency_code": currency,
                "issue_date": date_str,
                "lines": [{
                    "description": desc,
                    "quantity": "1",
                    "unit_price": price,
                    "account_id": self.sales_id,
                }]
            });
            if with_term {
                body["cash_discount_term_id"] = json!(self.term_id);
            } else {
                body["clear_cash_discount_term"] = json!(true);
            }
            let draft = self
                .receivables
                .create_draft(db, &self.scope, self.company, &body)
                .await?;
            let issued = self
                .receivables
                .issue_document(db, &self.scope, self.company, draft.id)
                .await?;
            Ok(issued)
        }
    }
    let issuer = Issuer {
        receivables: receivables.clone(),
        scope: manager.clone(),
        company,
        series_id: inv_series.id,
        customer_id: customer.id,
        sales_id,
        term_id: term_2_10.id,
    };

    // =========================================================================
    // Scenario 1: MYR cash-discount settlement -> automatic Type 02 Credit Note
    // =========================================================================
    println!("Scenario 1: MYR cash-discount settlement stages Type 02 Credit Note");
    let inv1 = issuer
        .issue(
            db,
            "2026-01-10",
            "MYR",
            "1000.00",
            "Consulting services",
            true,
        )
        .await?;
    let einv1 =
        issue_and_validate_invoice_einvoice(db, &einvoice, &manager, company, &inv1, None).await?;

    // Record receipt via reviewed agent plan and verify review preview includes fiscal_notes.
    let (pay1_review, pay1_res) = run_plan(
        &plans,
        &manager_auth,
        db,
        &manager,
        "finance.receivables.payment.record",
        json!({
            "company_id": company,
            "series_id": rcp_series.id,
            "customer_id": customer.id,
            "payment_date": "2026-01-15",
            "amount": "980.00",
            "deposit_account_id": bank_id,
            "allocations": [{
                "document_id": inv1.id,
                "amount": "1000.00",
                "apply_cash_discount": true,
            }]
        }),
    )
    .await?;
    let preview_notes = pay1_review["changes"]["facts"]["fiscal_notes"]
        .as_array()
        .expect("fiscal_notes in payment.record preview");
    assert_eq!(preview_notes.len(), 1);
    assert_eq!(preview_notes[0]["will_stage"], json!(true));
    assert_eq!(preview_notes[0]["document_type"], json!("02"));
    assert_eq!(preview_notes[0]["amount"], json!("20.00"));
    assert_eq!(
        preview_notes[0]["original_document_id"],
        json!(einv1.document.id)
    );

    let pay1_id = pay1_res["record"]["id"].as_i64().expect("payment id");
    let pay1 = receivables
        .get_payment(db, &manager, company, pay1_id)
        .await?;
    assert_eq!(pay1.allocations.len(), 1);
    let cn1_standing = pay1.allocations[0]
        .fiscal_credit_note
        .as_ref()
        .expect("staged Type 02 credit note on allocation");
    assert_eq!(cn1_standing.status, "issued");
    assert_eq!(cn1_standing.number, "CN-RCP-00001-INV-00001");
    let cn1_id: i64 = cn1_standing.href.rsplit('/').next().unwrap().parse()?;
    let cn1 = einvoice.get_document(db, &manager, company, cn1_id).await?;
    assert_eq!(cn1.document.document_type, "02");
    assert_eq!(cn1.document.currency_code, "MYR");
    assert_eq!(cn1.document.payable_amount, dec("20.00"));
    assert_eq!(cn1.document.original_document_id, Some(einv1.document.id));
    assert_eq!(
        cn1.document.details.original_document_uuid,
        einv1.document_uuid
    );
    assert_eq!(cn1.document.buyer, einv1.document.buyer);
    assert!(cn1.recognised_by_source);
    assert_eq!(cn1.source_links.len(), 1);
    assert_eq!(
        cn1.source_links[0].record,
        format!("cash_discount:{}", pay1.allocations[0].id)
    );
    assert_eq!(cn1.source_links[0].ledger_entry_id, pay1.ledger_entry_id);
    let cn1_refs = einvoice
        .source_records(db, &manager, company, &cn1.source_links)
        .await?;
    assert_eq!(
        cn1_refs[0]
            .as_ref()
            .map(|r| (r.name.as_str(), r.href.as_str())),
        Some((
            "Cash discount · RCP-00001 (INV-00001)",
            format!("/finance/receivables/receipts/{pay1_id}").as_str()
        ))
    );

    // Submit & validate CN1 through StandIn -> verify valid + NO duplicate ledger posting!
    let entries_before = ledger
        .list_entries(db, &manager, company, &EntryQuery::default())
        .await?
        .len();
    einvoice
        .submit_document(db, &manager, company, cn1_id)
        .await?;
    {
        let client = db.get().await?;
        jobs_settle(client).await?;
    }
    let cn1_valid = einvoice.get_document(db, &manager, company, cn1_id).await?;
    assert_eq!(cn1_valid.status, "valid");
    assert!(cn1_valid.ledger_entry_id.is_none());
    let entries_after = ledger
        .list_entries(db, &manager, company, &EntryQuery::default())
        .await?
        .len();
    assert_eq!(
        entries_before, entries_after,
        "linked CN must not post duplicate GL entry"
    );

    // =========================================================================
    // Scenario 2: Reversal of cash-discount receipt -> automatic Type 03 Debit Note
    // =========================================================================
    println!("Scenario 2: Receipt reversal stages Type 03 Debit Note");
    let (rev1_review, _) = run_plan(
        &plans,
        &manager_auth,
        db,
        &manager,
        "finance.receivables.payment.reverse",
        json!({
            "company_id": company,
            "payment_id": pay1_id,
            "reversal_date": "2026-01-16",
            "reason": "Cheque bounced",
        }),
    )
    .await?;
    let rev_preview = rev1_review["changes"]["fiscal_notes"]
        .as_array()
        .expect("fiscal_notes in payment.reverse preview");
    assert_eq!(rev_preview.len(), 1);
    assert_eq!(rev_preview[0]["will_stage"], json!(true));
    assert_eq!(rev_preview[0]["document_type"], json!("03"));
    assert_eq!(rev_preview[0]["amount"], json!("20.00"));
    assert_eq!(
        rev_preview[0]["original_document_id"],
        json!(einv1.document.id)
    );

    let pay1_rev = receivables
        .get_payment(db, &manager, company, pay1_id)
        .await?;
    let dn1_standing = pay1_rev.allocations[0]
        .fiscal_debit_note
        .as_ref()
        .expect("staged Type 03 debit note on reversed allocation");
    assert_eq!(dn1_standing.status, "issued");
    assert_eq!(dn1_standing.number, "DN-RCP-00001-INV-00001");
    let dn1_id: i64 = dn1_standing.href.rsplit('/').next().unwrap().parse()?;
    let dn1 = einvoice.get_document(db, &manager, company, dn1_id).await?;
    assert_eq!(dn1.document.document_type, "03");
    assert_eq!(dn1.document.payable_amount, dec("20.00"));
    assert_eq!(dn1.document.original_document_id, Some(einv1.document.id));
    assert_eq!(
        dn1.source_links[0].record,
        format!("cash_discount_reversal:{}", pay1.allocations[0].id)
    );
    assert_eq!(
        dn1.source_links[0].ledger_entry_id,
        pay1_rev.reversal.as_ref().unwrap().ledger_entry_id
    );
    let dn1_refs = einvoice
        .source_records(db, &manager, company, &dn1.source_links)
        .await?;
    assert_eq!(
        dn1_refs[0].as_ref().map(|r| r.name.as_str()),
        Some("Cash discount reversal · RCP-00001 (INV-00001)")
    );
    // Submit & validate DN1 -> valid, no duplicate ledger posting.
    let entries_before_dn = ledger
        .list_entries(db, &manager, company, &EntryQuery::default())
        .await?
        .len();
    einvoice
        .submit_document(db, &manager, company, dn1_id)
        .await?;
    {
        let client = db.get().await?;
        jobs_settle(client).await?;
    }
    let dn1_valid = einvoice.get_document(db, &manager, company, dn1_id).await?;
    assert_eq!(dn1_valid.status, "valid");
    assert!(dn1_valid.ledger_entry_id.is_none());
    assert_eq!(
        entries_before_dn,
        ledger
            .list_entries(db, &manager, company, &EntryQuery::default())
            .await?
            .len()
    );

    // =========================================================================
    // Scenario 3: Idempotency — re-running or retrying NEVER issues a second note
    // =========================================================================
    println!("Scenario 3: Idempotency on facade and reviewed agent operation");
    let count_before = einvoice
        .list_documents(db, &manager, company, &DocumentQuery::default())
        .await?
        .total_entries;
    let retry1 = einvoice
        .stage_settlement_notes(db, &manager, company, None)
        .await?;
    assert!(retry1.staged.iter().all(|n| !n.created));
    assert_eq!(retry1.staged.len(), 2);
    let (_, retry2_res) = run_plan(
        &plans,
        &manager_auth,
        db,
        &manager,
        "finance.einvoice.settlement_note.stage",
        json!({"company_id": company}),
    )
    .await?;
    let staged_rows = retry2_res["record"]["staged"].as_array().unwrap();
    assert!(staged_rows.iter().all(|r| r["created"] == json!(false)));
    let count_after = einvoice
        .list_documents(db, &manager, company, &DocumentQuery::default())
        .await?
        .total_entries;
    assert_eq!(
        count_before, count_after,
        "idempotent retry must create zero new notes"
    );

    // =========================================================================
    // Scenario 4: Multi-invoice receipt + partial settlements
    // =========================================================================
    println!("Scenario 4: Multi-invoice receipt & partial settlements");
    let inv2 = issuer
        .issue(db, "2026-01-12", "MYR", "500.00", "Hardware supply", true)
        .await?;
    let einv2 =
        issue_and_validate_invoice_einvoice(db, &einvoice, &manager, company, &inv2, None).await?;
    let inv3 = issuer
        .issue(db, "2026-01-12", "MYR", "400.00", "Support retainer", true)
        .await?;
    let inv4 = issuer
        .issue(db, "2026-01-12", "MYR", "300.00", "Training", false)
        .await?;
    let _einv4 =
        issue_and_validate_invoice_einvoice(db, &einvoice, &manager, company, &inv4, None).await?;

    // Receipt RCP-00002: inv2 partial (250, disc 5), inv3 full (400, disc 8, NO e-invoice yet), inv4 (300, no disc).
    let pay2 = receivables
        .record_payment(
            db,
            &manager,
            company,
            &json!({
                "series_id": rcp_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-01-18",
                "amount": "937.00",
                "deposit_account_id": bank_id,
                "allocations": [
                    {"document_id": inv2.id, "amount": "250.00", "apply_cash_discount": true},
                    {"document_id": inv3.id, "amount": "400.00", "apply_cash_discount": true},
                    {"document_id": inv4.id, "amount": "300.00"},
                ]
            }),
        )
        .await?;
    let alloc2_a = pay2
        .allocations
        .iter()
        .find(|a| a.document_id == inv2.id)
        .unwrap();
    let alloc3 = pay2
        .allocations
        .iter()
        .find(|a| a.document_id == inv3.id)
        .unwrap();
    let alloc4 = pay2
        .allocations
        .iter()
        .find(|a| a.document_id == inv4.id)
        .unwrap();
    assert_eq!(
        alloc2_a
            .fiscal_credit_note
            .as_ref()
            .map(|s| s.number.as_str()),
        Some("CN-RCP-00002-INV-00002")
    );
    assert!(
        alloc3.fiscal_credit_note.is_none(),
        "inv3 has no validated e-invoice yet"
    );
    assert!(alloc4.fiscal_credit_note.is_none(), "inv4 has no discount");

    // Second partial receipt RCP-00003 settling remaining 250.00 of inv2 with 5.00 discount.
    let pay3 = receivables
        .record_payment(
            db,
            &manager,
            company,
            &json!({
                "series_id": rcp_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-01-19",
                "amount": "245.00",
                "deposit_account_id": bank_id,
                "allocations": [
                    {"document_id": inv2.id, "amount": "250.00", "apply_cash_discount": true},
                ]
            }),
        )
        .await?;
    assert_eq!(
        pay3.allocations[0]
            .fiscal_credit_note
            .as_ref()
            .map(|s| s.number.as_str()),
        Some("CN-RCP-00003-INV-00002")
    );
    let cn2_b_id: i64 = pay3.allocations[0]
        .fiscal_credit_note
        .as_ref()
        .unwrap()
        .href
        .rsplit('/')
        .next()
        .unwrap()
        .parse()?;
    let cn2_b = einvoice
        .get_document(db, &manager, company, cn2_b_id)
        .await?;
    assert_eq!(cn2_b.document.original_document_id, Some(einv2.document.id));
    assert_eq!(cn2_b.document.payable_amount, dec("5.00"));

    // =========================================================================
    // Scenario 5: Catch-up staging after late e-invoice validation + UI banner
    // =========================================================================
    println!("Scenario 5: Catch-up staging via agent operation & UI check");
    let einv3 =
        issue_and_validate_invoice_einvoice(db, &einvoice, &manager, company, &inv3, None).await?;
    let pending = einvoice
        .pending_settlement_notes(db, &manager, company)
        .await?;
    let pending_alloc3 = pending
        .iter()
        .find(|n| n.record == format!("cash_discount:{}", alloc3.id))
        .expect("alloc3 should be pending now that inv3 is validated");
    assert!(pending_alloc3.ready);
    assert_eq!(pending_alloc3.original_document_id, Some(einv3.document.id));

    // Verify E-invoices list renders the pending banner before staging.
    let index_before = render_page(
        services,
        db,
        &manager,
        "finance/einvoice.pages",
        "index",
        HashMap::new(),
    )
    .await?;
    assert!(
        index_before.contains("einvoice-stage-settlement-notes"),
        "expected pending cash-discount banner on E-invoices list"
    );

    // Stage through reviewed agent plan for the specific record.
    let alloc3_record = format!("cash_discount:{}", alloc3.id);
    let (_, staged3_res) = run_plan(
        &plans,
        &manager_auth,
        db,
        &manager,
        "finance.einvoice.settlement_note.stage",
        json!({"company_id": company, "record": alloc3_record}),
    )
    .await?;
    let cn3_id = staged3_res["record"]["staged"][0]["document_id"]
        .as_i64()
        .unwrap();
    assert_eq!(staged3_res["record"]["staged"][0]["created"], json!(true));
    assert_eq!(
        staged3_res["record"]["staged"][0]["code_number"],
        json!("CN-RCP-00002-INV-00003")
    );

    // Re-running for the same record is idempotent.
    let (_, staged3_again) = run_plan(
        &plans,
        &manager_auth,
        db,
        &manager,
        "finance.einvoice.settlement_note.stage",
        json!({"company_id": company, "record": alloc3_record}),
    )
    .await?;
    assert_eq!(
        staged3_again["record"]["staged"][0]["created"],
        json!(false)
    );
    assert_eq!(
        staged3_again["record"]["staged"][0]["document_id"],
        json!(cn3_id)
    );

    // =========================================================================
    // Scenario 6: Replacement after cancellation + No-orphan-DN guard
    // =========================================================================
    println!("Scenario 6: Replacement after cancellation & no-orphan-DN guard");
    einvoice
        .submit_document(db, &manager, company, cn3_id)
        .await?;
    {
        let client = db.get().await?;
        jobs_settle(client).await?;
    }
    einvoice
        .cancel_document(
            db,
            &manager,
            company,
            cn3_id,
            "Reissue with updated details",
        )
        .await?;
    let replaced = einvoice
        .stage_settlement_notes(db, &manager, company, Some(&alloc3_record))
        .await?;
    assert_eq!(replaced.staged.len(), 1);
    assert!(replaced.staged[0].created);
    assert_eq!(replaced.staged[0].code_number, "CN-RCP-00002-INV-00003-2");
    assert_ne!(replaced.staged[0].document_id, cn3_id);
    // Retrying replacement is idempotent.
    let replaced_again = einvoice
        .stage_settlement_notes(db, &manager, company, Some(&alloc3_record))
        .await?;
    assert!(!replaced_again.staged[0].created);
    assert_eq!(
        replaced_again.staged[0].document_id,
        replaced.staged[0].document_id
    );

    // No-orphan-DN guard: settle inv5 without e-invoice, validate inv5 later, reverse WITHOUT staging CN.
    let inv5 = issuer
        .issue(db, "2026-01-20", "MYR", "200.00", "Audit check", true)
        .await?;
    let pay4 = receivables
        .record_payment(
            db,
            &manager,
            company,
            &json!({
                "series_id": rcp_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-01-21",
                "amount": "196.00",
                "deposit_account_id": bank_id,
                "allocations": [{"document_id": inv5.id, "amount": "200.00", "apply_cash_discount": true}]
            }),
        )
        .await?;
    assert!(pay4.allocations[0].fiscal_credit_note.is_none());
    let _einv5 =
        issue_and_validate_invoice_einvoice(db, &einvoice, &manager, company, &inv5, None).await?;
    let pay4_rev = receivables
        .reverse_payment(
            db,
            &manager,
            company,
            pay4.id,
            &json!({"reversal_date": "2026-01-22", "reason": "Entered in error"}),
        )
        .await?;
    assert!(
        pay4_rev.allocations[0].fiscal_debit_note.is_none(),
        "reversing a cash discount that never had a CN must not stage an orphan DN"
    );

    // =========================================================================
    // Scenario 7: Foreign-currency (USD) cash-discount CN + reversal DN
    // =========================================================================
    println!("Scenario 7: Foreign-currency (USD) cash-discount CN & reversal DN");
    let inv6 = issuer
        .issue(db, "2026-01-25", "USD", "1000.00", "Export license", true)
        .await?;
    let einv6 = issue_and_validate_invoice_einvoice(
        db,
        &einvoice,
        &manager,
        company,
        &inv6,
        Some(dec("4.500000")),
    )
    .await?;
    let pay5 = receivables
        .record_payment(
            db,
            &manager,
            company,
            &json!({
                "series_id": rcp_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-02-02",
                "currency_code": "USD",
                "amount": "980.00",
                "deposit_account_id": bank_id,
                "allocations": [{"document_id": inv6.id, "amount": "1000.00", "apply_cash_discount": true}]
            }),
        )
        .await?;
    let usd_cn_standing = pay5.allocations[0]
        .fiscal_credit_note
        .as_ref()
        .expect("USD Type 02 CN staged");
    let usd_cn_id: i64 = usd_cn_standing.href.rsplit('/').next().unwrap().parse()?;
    let usd_cn = einvoice
        .get_document(db, &manager, company, usd_cn_id)
        .await?;
    assert_eq!(usd_cn.document.document_type, "02");
    assert_eq!(usd_cn.document.currency_code, "USD");
    assert_eq!(usd_cn.document.payable_amount, dec("20.00"));
    assert_eq!(usd_cn.document.exchange_rate, Some(dec("4.400000")));
    assert_eq!(
        usd_cn.document.original_document_id,
        Some(einv6.document.id)
    );
    einvoice
        .submit_document(db, &manager, company, usd_cn_id)
        .await?;
    {
        let client = db.get().await?;
        jobs_settle(client).await?;
    }
    assert_eq!(
        einvoice
            .get_document(db, &manager, company, usd_cn_id)
            .await?
            .status,
        "valid"
    );

    let pay5_rev = receivables
        .reverse_payment(
            db,
            &manager,
            company,
            pay5.id,
            &json!({"reversal_date": "2026-02-03", "reason": "Wire recall"}),
        )
        .await?;
    let usd_dn_standing = pay5_rev.allocations[0]
        .fiscal_debit_note
        .as_ref()
        .expect("USD Type 03 DN staged");
    let usd_dn_id: i64 = usd_dn_standing.href.rsplit('/').next().unwrap().parse()?;
    let usd_dn = einvoice
        .get_document(db, &manager, company, usd_dn_id)
        .await?;
    assert_eq!(usd_dn.document.document_type, "03");
    assert_eq!(usd_dn.document.currency_code, "USD");
    assert_eq!(usd_dn.document.payable_amount, dec("20.00"));
    assert_eq!(usd_dn.document.exchange_rate, Some(dec("4.400000")));
    assert_eq!(
        usd_dn.document.original_document_id,
        Some(einv6.document.id)
    );
    einvoice
        .submit_document(db, &manager, company, usd_dn_id)
        .await?;
    {
        let client = db.get().await?;
        jobs_settle(client).await?;
    }
    assert_eq!(
        einvoice
            .get_document(db, &manager, company, usd_dn_id)
            .await?
            .status,
        "valid"
    );

    // =========================================================================
    // Scenario 8: Permission isolation (cashier without einvoice.documents.issue)
    // =========================================================================
    println!("Scenario 8: Permission isolation & page rendering");
    let inv7 = issuer
        .issue(db, "2026-02-05", "MYR", "500.00", "Maintenance", true)
        .await?;
    let _einv7 =
        issue_and_validate_invoice_einvoice(db, &einvoice, &manager, company, &inv7, None).await?;
    let pay6 = receivables
        .record_payment(
            db,
            &clerk,
            company,
            &json!({
                "series_id": rcp_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-02-06",
                "amount": "490.00",
                "deposit_account_id": bank_id,
                "allocations": [{"document_id": inv7.id, "amount": "500.00", "apply_cash_discount": true}]
            }),
        )
        .await?;
    assert!(
        pay6.allocations[0].fiscal_credit_note.is_none(),
        "cashier without einvoice issue grant records receipt cleanly without staging"
    );
    // Clerk cannot call stage_settlement_notes (Unauthorized).
    assert!(matches!(
        einvoice
            .stage_settlement_notes(db, &clerk, company, None)
            .await,
        Err(bilibi_finance_einvoice::EinvoiceError::Unauthorized)
    ));
    // Manager stages it cleanly via catch-up.
    let alloc6_rec = format!("cash_discount:{}", pay6.allocations[0].id);
    let caught_up = einvoice
        .stage_settlement_notes(db, &manager, company, Some(&alloc6_rec))
        .await?;
    assert_eq!(caught_up.staged.len(), 1);
    assert!(caught_up.staged[0].created);

    // Verify rendered HTML of Receipt page and E-invoice detail pages.
    let receipt_html = render_page(
        services,
        db,
        &manager,
        "finance/receivables.pages",
        "receipt",
        HashMap::from([("id".into(), pay1_id.to_string())]),
    )
    .await?;
    assert!(receipt_html.contains("receivables-receipt-fiscal-notes"));
    assert!(receipt_html.contains("CN-RCP-00001-INV-00001"));
    assert!(receipt_html.contains("DN-RCP-00001-INV-00001"));

    let cn1_html = render_page(
        services,
        db,
        &manager,
        "finance/einvoice.pages",
        "detail",
        HashMap::from([("id".into(), cn1_id.to_string())]),
    )
    .await?;
    assert!(cn1_html.contains("einvoice-document-original"));
    assert!(cn1_html.contains("INV-00001"));
    assert!(cn1_html.contains("Cash discount · RCP-00001 (INV-00001)"));

    // Verify Auditor Pack evidence exports include staged notes and source links.
    let docs_ev = einvoice
        .evidence_page(db, &manager, company, "document", None, None)
        .await?;
    let links_ev = einvoice
        .evidence_page(db, &manager, company, "source_link", None, None)
        .await?;
    assert!(docs_ev
        .rows
        .iter()
        .any(|r| r["code_number"] == json!("CN-RCP-00001-INV-00001")));
    assert!(docs_ev
        .rows
        .iter()
        .any(|r| r["code_number"] == json!("DN-RCP-00001-INV-00001")));
    assert!(links_ev
        .rows
        .iter()
        .any(|r| r["source_record"] == json!(format!("cash_discount:{}", pay1.allocations[0].id))));
    assert!(links_ev.rows.iter().any(|r| r["source_record"]
        == json!(format!("cash_discount_reversal:{}", pay1.allocations[0].id))));

    println!("Taxed invoice: the notes carry the SST the receipt reversed");
    let tax_account = ledger
        .create_account(
            db,
            &manager,
            company,
            &NewAccount::new("2150", "Service tax payable", AccountType::Liability),
        )
        .await?;
    let st8 = receivables
        .create_tax_code(
            db,
            &manager,
            company,
            &json!({"code": "ST8", "name": "Service tax 8%", "rate": "8", "account_id": tax_account.id}),
        )
        .await?;
    let draft = receivables
        .create_draft(
            db,
            &manager,
            company,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": customer.id,
                "issue_date": "2026-02-02",
                "cash_discount_term_id": term_2_10.id,
                "lines": [
                    {"description": "Taxed service", "quantity": "1", "unit_price": "1000.00", "account_id": sales_id, "tax_code_id": st8.id, "tariff_code": "9901"},
                    {"description": "Untaxed disbursement", "quantity": "1", "unit_price": "500.00", "account_id": sales_id},
                ],
            }),
        )
        .await?;
    let taxed = receivables
        .issue_document(db, &manager, company, draft.id)
        .await?;
    issue_and_validate_invoice_einvoice(db, &einvoice, &manager, company, &taxed, None).await?;
    let taxed_payment = receivables
        .record_payment(
            db,
            &manager,
            company,
            &json!({
                "series_id": rcp_series.id,
                "customer_id": customer.id,
                "payment_date": "2026-02-05",
                "amount": "1548.40",
                "deposit_account_id": bank_id,
                "allocations": [{"document_id": taxed.id, "amount": "1580.00", "apply_cash_discount": true}],
            }),
        )
        .await?;
    let reversed = receivables
        .reverse_payment(
            db,
            &manager,
            company,
            taxed_payment.id,
            &json!({"reversal_date": "2026-02-06", "reason": "Cheque returned"}),
        )
        .await?;
    for standing in [
        &reversed.allocations[0].fiscal_credit_note,
        &reversed.allocations[0].fiscal_debit_note,
    ] {
        let standing = standing.as_ref().expect("staged note");
        let id: i64 = standing.href.rsplit('/').next().unwrap().parse()?;
        let note = einvoice.get_document(db, &manager, company, id).await?;
        assert_eq!(note.document.payable_amount, dec("31.60"));
        let lines: Vec<(&str, Decimal, Decimal, Decimal, Option<&str>)> = note
            .document
            .lines
            .iter()
            .map(|l| {
                (
                    l.tax_type.as_str(),
                    l.tax_rate.unwrap_or_default(),
                    l.line_extension_amount,
                    l.tax_amount,
                    l.tariff_code.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            lines,
            [
                ("02", dec("8"), dec("20.00"), dec("1.60"), Some("9901")),
                ("06", dec("0"), dec("10.00"), dec("0.00"), None),
            ]
        );
    }

    println!("Currency-only update keeps tariffs; a small foreign discount balances");
    let draft = receivables
        .create_draft(
            db,
            &manager,
            company,
            &json!({
                "kind": "invoice",
                "series_id": inv_series.id,
                "customer_id": customer.id,
                "issue_date": "2026-02-10",
                "cash_discount_term_id": term_2_10.id,
                "lines": [{"description": "Foreign service", "quantity": "1", "unit_price": "100.00", "account_id": sales_id, "tax_code_id": st8.id, "tariff_code": "9901"}],
            }),
        )
        .await?;
    let draft = receivables
        .update_draft(
            db,
            &manager,
            company,
            draft.id,
            &json!({"currency_code": "USD"}),
        )
        .await?;
    assert_eq!(draft.currency_code, "USD");
    assert_eq!(draft.lines[0].tariff_code, "9901");
    assert_eq!(draft.tax_lines[0].tariff_code, "9901");
    let foreign = receivables
        .issue_document(db, &manager, company, draft.id)
        .await?;
    let small = receivables
        .record_payment(
            db,
            &manager,
            company,
            &json!({
                "series_id": rcp_series.id,
                "customer_id": customer.id,
                "currency_code": "USD",
                "payment_date": "2026-02-12",
                "amount": "6.37",
                "deposit_account_id": bank_id,
                "allocations": [{"document_id": foreign.id, "amount": "6.50", "apply_cash_discount": true}],
            }),
        )
        .await?;
    let page = receivables
        .evidence_page(db, &manager, company, "cash_discount_tax_line", None, None)
        .await?;
    let at = |key: &str| {
        page.fields
            .iter()
            .position(|f| *f == key)
            .expect("evidence field")
    };
    let row = page
        .rows
        .iter()
        .find(|r| r[at("payment_id")] == json!(small.id))
        .expect("discount tax evidence");
    let figure = |key: &str| dec(row[at(key)].to_string().trim_matches('"'));
    assert_eq!(figure("txn_tax_amount"), dec("0.01"));
    assert_eq!(figure("txn_taxable_amount"), dec("0.12"));
    assert_eq!(figure("tax_amount"), dec("0.04"));
    assert_eq!(row[at("tariff_code")], json!("9901"));
    let posted_tax = ledger
        .get_entry(db, &manager, company, small.ledger_entry_id)
        .await?
        .lines
        .iter()
        .filter(|l| l.account_id == tax_account.id)
        .fold(Decimal::ZERO, |sum, l| sum + l.debit.amount());
    assert_eq!(posted_tax, dec("0.04"));

    println!("Back in sandbox, the note list shows the production note");
    let sandbox_note = replaced.staged[0].document_id;
    einvoice
        .submit_document(db, &manager, company, sandbox_note)
        .await?;
    jobs_settle(db.get().await?).await?;
    einvoice
        .cancel_document(db, &manager, company, sandbox_note, "Test finished")
        .await?;
    let environment = "finance.einvoice.environment";
    save(
        db,
        services,
        &admin,
        target,
        environment,
        json!("production"),
    )
    .await?;
    let original = einvoice
        .issue_document(db, &manager, company, &invoice_draft(&inv3, None))
        .await?;
    production_status(db, original.document.id, "valid").await?;
    let live = einvoice
        .stage_settlement_notes(db, &manager, company, Some(&alloc3_record))
        .await?;
    assert!(live.staged[0].created);
    save(db, services, &admin, target, environment, json!("sandbox")).await?;
    let pending = einvoice
        .pending_settlement_notes(db, &manager, company)
        .await?;
    let note = pending
        .iter()
        .find(|n| n.record == alloc3_record)
        .expect("sandbox can still stage a test note");
    assert!(note.ready);
    assert_eq!(
        note.document.as_ref().map(|d| d.href.as_str()),
        Some(live.staged[0].href.as_str())
    );

    let _ = stop_tx.send(true);
    let _ = worker.await;
    println!("PASS: cash-discount-einvoice walkthrough completed cleanly!");
    Ok(())
}
