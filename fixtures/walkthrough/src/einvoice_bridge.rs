//! The e-invoice ledger bridge section of the walkthrough (slice NE4), run
//! inside the clearance section while its stand-in authority and the real
//! submit and poll jobs are still serving. Sandbox clearance leaves both
//! companies' books alone. Production proofs start with recorded responses.
//! Company 001 keeps its book in MYR: a validation posts its one owned entry
//! once the posting accounts are set (a retry posts what failed before); a
//! cancellation reverses it; a self-billed purchase posts to the payable side;
//! a month's sales no buyer asked an invoice for are consolidated, refused,
//! released and consolidated again; a document's PDF is generated once per
//! state and read back with its validation link's QR code; documents for the
//! transactions Receivables and Payables already posted link those entries
//! and never post themselves. The evidence datasets close it. Every printed
//! line is the facade's, the jobs' or the database's answer.
use crate::clearance::{
    buyer, d, draft, jobs_settle, production_status, save, show, shown, text, Outcome, CLIENT_ID,
    CLIENT_SECRET, COMPANY,
};
use bilibi_database::{Db, Error};
use bilibi_finance_einvoice::{
    qr_code_svg, CodeOverrideChange, ConsolidationRequest, DocumentQuery, DocumentView, Draft,
    DraftLine, DraftParty, DraftSource, Einvoice, EinvoiceError, FailedDocuments, Reconciliation,
    SERVICE,
};
use bilibi_finance_ledger::{
    Entry, EntryOwner, EntryQuery, Ledger, LedgerError, Money, NewEntry, NewLine, PostOptions,
};
use bilibi_module_registry::Services;
use bilibi_party_ids::OrganisationId;
use bilibi_settings::{Settings, Target};
use bilibi_tenancy::Scope;
use jiff::civil::date;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde_json::json;

/// The company whose MYR book the documents post to, and whose Receivables
/// and Payables entries the linked documents name.
const LINKED_COMPANY: i64 = 1;

fn entry_line(entry: &Entry) -> String {
    let lines: Vec<String> = entry
        .lines
        .iter()
        .map(|line| {
            if line.debit.is_zero() {
                format!("account {} Cr {}", line.account_id, line.credit)
            } else {
                format!("account {} Dr {}", line.account_id, line.debit)
            }
        })
        .collect();
    format!(
        "entry #{} {} {:?} reference {:?} owner {} reverses {:?} [{}]",
        entry.entry_number,
        entry.entry_date,
        entry.description,
        entry.reference,
        entry
            .owner
            .as_ref()
            .map_or("none".into(), |o| format!("{} {}", o.module, o.record)),
        entry.reverses_entry_id,
        lines.join(", ")
    )
}

fn ledger_show<T: std::fmt::Debug>(step: &str, result: Result<T, LedgerError>) {
    match result {
        Ok(value) => println!("{step}: {value:?}"),
        Err(LedgerError::Invalid(errors)) => println!(
            "{step}: refused ({})",
            errors
                .iter()
                .map(|e| format!("{} {}", e.field, e.message))
                .collect::<Vec<_>>()
                .join("; ")
        ),
        Err(error) => println!("{step}: refused ({error:?}: {error})"),
    }
}

fn ledger_side(view: &DocumentView) -> String {
    format!(
        "{} status={} ledger_entry={:?} reversal_entry={:?} linked={} attention={:?}",
        view.document.code_number,
        view.status,
        view.ledger_entry_id,
        view.reversal_entry_id,
        view.recognised_by_source,
        view.attention
    )
}

fn print_reconciliation(step: &str, result: Result<Reconciliation, EinvoiceError>) {
    match result {
        Ok(reconciliation) => {
            println!(
                "{step}: {} unposted, {} unreversed",
                reconciliation.unposted.len(),
                reconciliation.unreversed.len()
            );
            for (kind, rows) in [
                ("unposted", &reconciliation.unposted),
                ("unreversed", &reconciliation.unreversed),
            ] {
                for row in rows {
                    println!(
                        "  {kind} {} ({}, {}) entry={:?} reversal={:?} reason={:?}",
                        row.document.code_number,
                        row.document.status,
                        row.document.payable_amount,
                        row.ledger_entry_id,
                        row.reversal_entry_id,
                        row.reason
                    );
                }
            }
        }
        Err(error) => show::<()>(step, Err(error)),
    }
}

async fn print_entry(
    db: &bilibi_database::Db,
    ledger: &Ledger,
    scope: &Scope,
    company: i64,
    id: Option<i64>,
) {
    if let Some(id) = id {
        match ledger.get_entry(db, scope, company, id).await {
            Ok(entry) => println!("  {}", entry_line(&entry)),
            Err(error) => println!("  entry {id}: {error:?}"),
        }
    }
}

/// A one-line document of `total` at no tax, so its total is what a source
/// entry recognised.
fn untaxed(code: &str, document_type: &str, total: Decimal) -> Draft {
    let mut draft = draft(code, None);
    draft.document_type = text(document_type);
    draft.lines = vec![DraftLine {
        tax_type: text("06"),
        tax_rate: Some(d("0")),
        unit_price: Some(total),
        quantity: Some(d("1")),
        ..draft.lines[0].clone()
    }];
    draft
}

/// A self-billed invoice: the counterparty is the supplier, the company's
/// own profile the buyer.
fn self_billed(mut draft: Draft) -> Draft {
    draft.document_type = text("11");
    draft.supplier = Some(DraftParty {
        name: text("Supplier Three Sdn Bhd"),
        industry_code: text("47111"),
        business_activity: text("Retail"),
        ..buyer()
    });
    draft.buyer = None;
    draft
}

fn issued_on(mut draft: Draft, at: &str) -> Draft {
    draft.issued_at = Some(at.parse().expect("a timestamp"));
    draft
}

async fn issue(
    db: &mut bilibi_database::Db,
    einvoice: &Einvoice,
    scope: &Scope,
    company: i64,
    draft: &Draft,
) -> Outcome<i64> {
    Ok(einvoice
        .issue_document(db, scope, company, draft)
        .await?
        .document
        .id)
}

async fn switch_environment(
    db: &mut Db,
    services: &Services,
    manager: &Scope,
    environment: &str,
) -> Outcome<()> {
    let target = Target::Company(OrganisationId::new(LINKED_COMPANY)?);
    let saved = save(
        db,
        services,
        manager,
        target,
        "finance.einvoice.environment",
        json!(environment),
    )
    .await?;
    assert_eq!(saved, "stored");
    Ok(())
}

/// Submits a document and waits for its jobs.
async fn clear(
    einvoice: &Einvoice,
    db: &mut Db,
    scope: &Scope,
    company: i64,
    id: i64,
) -> Outcome<DocumentView> {
    einvoice.submit_document(db, scope, company, id).await?;
    jobs_settle(&**db.get().await?).await?;
    Ok(einvoice.get_document(db, scope, company, id).await?)
}

/// Finance home's failed counts and the documents list's "Still to act on"
/// rows in the same environment.
async fn still_to_act(
    db: &bilibi_database::Db,
    einvoice: &Einvoice,
    scope: &Scope,
) -> Outcome<(FailedDocuments, Vec<i64>)> {
    let failed = einvoice.failed_documents(db, scope, LINKED_COMPANY).await?;
    let ids = einvoice
        .list_documents(
            db,
            scope,
            LINKED_COMPANY,
            &DocumentQuery {
                environment: failed.environment.clone(),
                needs_action: true,
                page_size: 300,
                ..DocumentQuery::default()
            },
        )
        .await?
        .entries
        .iter()
        .map(|d| d.id)
        .collect::<Vec<_>>();
    assert_eq!((failed.refused + failed.invalid) as usize, ids.len());
    Ok((failed, ids))
}

pub(crate) async fn run(
    db: &mut Db,
    services: &Services,
    manager: &Scope,
    viewer: &Scope,
) -> Outcome<()> {
    println!("\n== E-invoice ledger bridge (slice NE4)");
    let einvoice = services.get::<Einvoice>(SERVICE)?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;

    let sandbox = einvoice.reconciliation(db, manager, COMPANY).await?;
    assert!(sandbox.unposted.is_empty() && sandbox.unreversed.is_empty());
    let linked = Target::Company(OrganisationId::new(LINKED_COMPANY)?);
    for (key, value) in [
        ("finance.einvoice.environment", json!("production")),
        ("finance.einvoice.document_version", json!("1.0")),
        ("finance.einvoice.supplier.tax_id", json!("C2584563222")),
        (
            "finance.einvoice.supplier.registration_number",
            json!("201901234567"),
        ),
        ("finance.einvoice.supplier.industry_code", json!("47111")),
        (
            "finance.einvoice.supplier.business_activity",
            json!("Retail"),
        ),
        ("finance.einvoice.supplier.phone", json!("+60123456789")),
        (
            "finance.einvoice.supplier.address_line1",
            json!("1 Jalan Contoh"),
        ),
        ("finance.einvoice.supplier.city", json!("Kuala Lumpur")),
        ("finance.einvoice.supplier.state_code", json!("14")),
        ("finance.einvoice.supplier.country_code", json!("MYS")),
        ("finance.einvoice.sandbox.client_id", json!(CLIENT_ID)),
        (
            "finance.einvoice.sandbox.client_secret",
            json!(CLIENT_SECRET),
        ),
    ] {
        save(db, services, manager, linked, key, value).await?;
    }

    println!(
        "\n-- Company 001 keeps its book in MYR: a validation posts once its accounts are set"
    );
    let book = ledger.get_book(db, manager, LINKED_COMPANY).await?;
    let chart = ledger.list_accounts(db, manager, LINKED_COMPANY).await?;
    println!(
        "Company 001's book: {} {}; chart {}",
        book.currency_code,
        book.minor_units,
        chart
            .iter()
            .map(|account| format!("{} {}", account.id, account.code))
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!(
        "manager clears the receivable account: {}",
        save(
            db,
            services,
            manager,
            linked,
            "finance.einvoice.posting.receivable_account",
            serde_json::Value::Null,
        )
        .await?
    );
    let account = |code: &str| {
        chart
            .iter()
            .find(|account| account.code == code)
            .map_or(0, |account| account.id)
    };
    let first = issue(
        db,
        &einvoice,
        manager,
        LINKED_COMPANY,
        &draft("NE4-INV-0", None),
    )
    .await?;
    production_status(db, first, "valid").await?;
    assert!(matches!(
        einvoice
            .retry_posting(db, viewer, LINKED_COMPANY, first)
            .await,
        Err(EinvoiceError::Unauthorized)
    ));
    assert!(matches!(
        einvoice
            .retry_posting(db, manager, LINKED_COMPANY, first)
            .await,
        Err(EinvoiceError::LedgerFollowUpFailed(_))
    ));
    let view = einvoice
        .get_document(db, manager, LINKED_COMPANY, first)
        .await?;
    println!("NE4-INV-0 after validation: {}", ledger_side(&view));
    println!(
        "  its last event: {:?}",
        view.events
            .last()
            .map(|e| (e.event.clone(), e.reason.clone()))
    );
    save(
        db,
        services,
        manager,
        linked,
        "finance.einvoice.posting.receivable_account",
        json!("9999"),
    )
    .await?;
    show(
        "manager retries with a receivable account code the chart lacks",
        einvoice
            .retry_posting(db, manager, LINKED_COMPANY, first)
            .await
            .map(|view| ledger_side(&view)),
    );
    for (field, code) in [
        ("receivable_account", "1100"),
        ("revenue_account", "4000"),
        ("tax_account", "2100"),
        ("settlement_account", "1000"),
        ("payable_account", "2000"),
        ("expense_account", "5000"),
        ("purchase_tax_account", "2100"),
    ] {
        save(
            db,
            services,
            manager,
            linked,
            &format!("finance.einvoice.posting.{field}"),
            json!(code),
        )
        .await?;
    }
    println!(
        "manager set the posting accounts: receivable 1100, revenue 4000, tax 2100, settlement \
         1000, payable 2000, expense 5000, purchase tax 2100"
    );
    for row in einvoice
        .reconciliation(db, manager, LINKED_COMPANY)
        .await?
        .unposted
    {
        let result = einvoice
            .retry_posting(db, manager, LINKED_COMPANY, row.document.id)
            .await;
        let entry = result.as_ref().ok().and_then(|view| view.ledger_entry_id);
        show(
            &format!("retry posting {}", row.document.code_number),
            result.map(|view| ledger_side(&view)),
        );
        print_entry(db, &ledger, manager, LINKED_COMPANY, entry).await;
    }
    let again = einvoice
        .retry_posting(db, manager, LINKED_COMPANY, first)
        .await;
    show(
        "retry the first one again (posts once)",
        again.map(|view| ledger_side(&view)),
    );
    show(
        "retry a reversal of a valid document",
        einvoice
            .retry_reversal(db, manager, LINKED_COMPANY, first)
            .await
            .map(|view| ledger_side(&view)),
    );
    let posted = einvoice
        .get_document(db, manager, LINKED_COMPANY, first)
        .await?;
    assert!(posted.ledger_entry_id.is_some() && posted.reversal_entry_id.is_none());
    ledger_show(
        "the ledger refuses a second entry for the same document",
        ledger
            .post_entry(
                db,
                manager,
                LINKED_COMPANY,
                &NewEntry {
                    entry_date: date(2026, 10, 1),
                    description: "A second entry for the document".into(),
                    reference: None,
                    lines: vec![
                        NewLine::debit(account("1100"), Money::parse("1.00", book.minor_units)?),
                        NewLine::credit(account("4000"), Money::parse("1.00", book.minor_units)?),
                    ],
                },
                &PostOptions {
                    owner: Some(EntryOwner {
                        module: "finance/einvoice".into(),
                        record: format!("document:{first}"),
                    }),
                    settlement_account_ids: Vec::new(),
                    allow_withdrawn_currencies: false,
                    copied: false,
                },
            )
            .await
            .map(|entry| entry.entry_number),
    );
    ledger_show(
        "and a reversal of its entry by anyone but its owner",
        ledger
            .reverse_entry(
                db,
                manager,
                LINKED_COMPANY,
                posted.ledger_entry_id.unwrap_or_default(),
                &bilibi_finance_ledger::Reversal {
                    entry_date: date(2026, 10, 2),
                    description: "Not the owner's reversal".into(),
                    reference: None,
                },
            )
            .await
            .map(|entry| entry.entry_number),
    );
    print_reconciliation(
        "reconciliation after the retries",
        einvoice.reconciliation(db, manager, LINKED_COMPANY).await,
    );

    println!("\n-- Production validation and cancellation");
    let sale = issue(
        db,
        &einvoice,
        manager,
        LINKED_COMPANY,
        &draft("NE4-INV-1", None),
    )
    .await?;
    production_status(db, sale, "valid").await?;
    let view = einvoice
        .retry_posting(db, manager, LINKED_COMPANY, sale)
        .await?;
    shown("NE4-INV-1 after validation", Ok(view.clone()));
    println!("  {}", ledger_side(&view));
    print_entry(db, &ledger, manager, LINKED_COMPANY, view.ledger_entry_id).await;
    production_status(db, sale, "cancelled").await?;
    let view = einvoice
        .retry_reversal(db, manager, LINKED_COMPANY, sale)
        .await?;
    shown("manager cancels NE4-INV-1", Ok(view.clone()));
    println!("  {}", ledger_side(&view));
    print_entry(db, &ledger, manager, LINKED_COMPANY, view.reversal_entry_id).await;
    show(
        "retry its reversal (reverses once)",
        einvoice
            .retry_reversal(db, manager, LINKED_COMPANY, sale)
            .await
            .map(|view| ledger_side(&view)),
    );
    show(
        "retry a posting of the cancelled document",
        einvoice
            .retry_posting(db, manager, LINKED_COMPANY, sale)
            .await
            .map(|view| ledger_side(&view)),
    );
    for (label, sql) in [
        (
            "INSERT a second posted event for NE4-INV-1",
            format!(
                "INSERT INTO finance_einvoice_status_events (tenant_id, company_id, document_id, \
                 event, actor_type, actor_user_id, ledger_entry_id) \
                 VALUES (1, {LINKED_COMPANY}, {sale}, 'posted', 'user', 1, 1)"
            ),
        ),
        (
            "INSERT a second posting_reversed event for NE4-INV-1",
            format!(
                "INSERT INTO finance_einvoice_status_events (tenant_id, company_id, document_id, \
                 event, actor_type, actor_user_id, ledger_entry_id) \
                 VALUES (1, {LINKED_COMPANY}, {sale}, 'posting_reversed', 'user', 1, 1)"
            ),
        ),
    ] {
        match db.get().await?.batch_execute(&sql).await {
            Ok(()) => println!("{label}: accepted"),
            Err(error) => println!(
                "{label}: refused by database — {}",
                error.as_db_error().map_or("unavailable", |e| e.message())
            ),
        }
    }

    switch_environment(db, services, manager, "sandbox").await?;
    println!("\n-- A sandbox self-billed purchase never enters the book");
    let as_of = Timestamp::now().to_zoned(crate::zone()).date();
    let before = ledger
        .trial_balance(db, manager, LINKED_COMPANY, as_of, None)
        .await?;

    let purchase = issue(
        db,
        &einvoice,
        manager,
        LINKED_COMPANY,
        &self_billed(draft("NE4-SB-1", None)),
    )
    .await?;
    switch_environment(db, services, manager, "production").await?;
    let view = clear(&einvoice, db, manager, LINKED_COMPANY, purchase).await?;
    assert_eq!(view.status, "valid");
    assert!(view.ledger_entry_id.is_none() && view.attention.is_empty());
    let retried = einvoice
        .retry_posting(db, manager, LINKED_COMPANY, purchase)
        .await?;
    assert_eq!(retried.events, view.events);
    assert!(einvoice
        .reconciliation(db, manager, LINKED_COMPANY)
        .await?
        .unposted
        .is_empty());
    let retry = crate::commit_write_operation(
        db,
        services,
        manager,
        "finance.einvoice.posting.retry",
        &json!({"company_id":LINKED_COMPANY,"document_id":purchase}),
    )
    .await?;
    assert_eq!(retry["result"]["record"]["unchanged"], true);
    assert_eq!(
        before,
        ledger
            .trial_balance(db, manager, LINKED_COMPANY, as_of, None)
            .await?
    );

    println!(
        "NE4-SB-1 (self-billed {}, counterparty {:?}): {}",
        view.self_billed,
        view.counterparty_name,
        ledger_side(&view)
    );
    print_entry(db, &ledger, manager, LINKED_COMPANY, view.ledger_entry_id).await;

    println!("\n-- The printable document and its validation link's QR code");
    let pdf = einvoice
        .generate_pdf(db, manager, LINKED_COMPANY, purchase)
        .await;
    match &pdf {
        Ok(stored) => println!("generate NE4-SB-1's PDF: {stored:?}"),
        Err(error) => println!("generate NE4-SB-1's PDF: refused ({error:?}: {error})"),
    }
    show(
        "generate it again (unchanged since)",
        einvoice
            .generate_pdf(db, manager, LINKED_COMPANY, purchase)
            .await,
    );
    if let Ok(pdf) = &pdf {
        show(
            "viewer reads it with a session from before joining Company 001",
            einvoice
                .read_pdf(db, viewer, LINKED_COMPANY, &pdf.artifact_id)
                .await
                .map(|file| file.filename),
        );
        let viewer = crate::sign_in(db, services, 1, 2).await?;
        match einvoice
            .read_pdf(db, &viewer, LINKED_COMPANY, &pdf.artifact_id)
            .await
        {
            Ok(file) => println!(
                "viewer signs in again and reads it: {} ({} bytes, starts {:?})",
                file.filename,
                file.bytes.len(),
                String::from_utf8_lossy(&file.bytes[..8.min(file.bytes.len())])
            ),
            Err(error) => show::<()>("viewer reads it", Err(error)),
        }
        show(
            "read a PDF id that is not stored",
            einvoice
                .read_pdf(db, manager, LINKED_COMPANY, "not-an-artifact")
                .await
                .map(|file| file.filename),
        );
    }
    let refreshed = einvoice
        .refresh_status(db, manager, LINKED_COMPANY, purchase)
        .await?;
    println!(
        "after a refresh adds {:?}, generate again: {:?}",
        refreshed.events.last().map(|event| event.event.clone()),
        einvoice
            .generate_pdf(db, manager, LINKED_COMPANY, purchase)
            .await
            .map(|pdf| pdf.artifact_id)
    );
    let view = einvoice
        .get_document(db, manager, LINKED_COMPANY, purchase)
        .await?;
    println!("the view's pdf_artifact_id: {:?}", view.pdf_artifact_id);
    match view
        .validation_url
        .as_deref()
        .and_then(|url| qr_code_svg(url, 160))
    {
        Some(svg) => println!(
            "QR code of {:?}: an SVG of {} bytes, script-free {}, starts {:?}",
            view.validation_url,
            svg.len(),
            !svg.contains("<script"),
            &svg[..svg.find('>').map_or(0, |end| end + 1)]
        ),
        None => println!("no QR code: the document has no validation link"),
    }
    println!("QR code of a blank text: {:?}", qr_code_svg("", 160));

    // Re-create a pre-upgrade sandbox posting through its real ledger owner.
    // It is still valid at the authority. No cancellation or resubmission is needed.
    let old = ledger
        .post_entry(
            db,
            manager,
            LINKED_COMPANY,
            &NewEntry {
                entry_date: as_of,
                description: "Pre-upgrade sandbox purchase".into(),
                reference: None,
                lines: vec![
                    NewLine::debit(account("5000"), Money::parse("260", book.minor_units)?),
                    NewLine::debit(account("2100"), Money::parse("15.60", book.minor_units)?),
                    NewLine::credit(account("2000"), Money::parse("275.60", book.minor_units)?),
                ],
            },
            &PostOptions {
                owner: Some(EntryOwner {
                    module: "finance/einvoice".into(),
                    record: format!("document:{purchase}"),
                }),
                ..Default::default()
            },
        )
        .await?;
    db.get()
        .await?
        .execute(
            "INSERT INTO finance_einvoice_status_events
        (tenant_id, company_id, document_id, event, actor_type, actor_user_id, ledger_entry_id)
        VALUES (1,1,$1,'posted','user',1,$2)",
            &[&purchase, &old.id],
        )
        .await?;
    let correction = einvoice.reconciliation(db, manager, LINKED_COMPANY).await?;
    assert_eq!(correction.unreversed.len(), 1);
    assert_eq!(correction.unreversed[0].ledger_entry_id, Some(old.id));
    let input = json!({"company_id":LINKED_COMPANY, "document_id":purchase});
    let result = crate::commit_write_operation(
        db,
        services,
        manager,
        "finance.einvoice.reversal.retry",
        &input,
    )
    .await?;
    assert_eq!(result["result"]["record"]["unchanged"], false);
    let corrected = einvoice
        .retry_reversal(db, manager, LINKED_COMPANY, purchase)
        .await?;
    assert_eq!(corrected.status, "valid");
    assert!(corrected.attention.is_empty());
    let reversal = ledger
        .get_entry(
            db,
            manager,
            LINKED_COMPANY,
            corrected.reversal_entry_id.ok_or(Error::Internal)?,
        )
        .await?;
    assert_eq!(reversal.reverses_entry_id, Some(old.id));
    assert!(einvoice
        .reconciliation(db, manager, LINKED_COMPANY)
        .await?
        .unreversed
        .is_empty());
    let after = ledger
        .trial_balance(db, manager, LINKED_COMPANY, as_of, None)
        .await?;
    assert_eq!(after.through_entry_number, before.through_entry_number + 2);
    assert_eq!(
        (after.total_debit, after.total_credit),
        (before.total_debit, before.total_credit)
    );
    println!("Pre-upgrade sandbox posting reversed once with its clearance history intact.");

    println!("\n-- Foreign-currency e-invoices post MYR equivalents with zero penny drift and reverse cleanly");
    // 10.01 net + 0.61 tax = 10.62 USD @ 4.45: naive rounding would yield 44.54 + 2.71 = 47.25 != 47.26.
    let mut usd_sale = draft("NE4-USD-1", None);
    usd_sale.currency_code = text("USD");
    usd_sale.exchange_rate = Some(d("4.45"));
    usd_sale.buyer = Some(DraftParty {
        name: text("Pacific Buyer Inc"),
        tax_id: text("EI00000000020"),
        registration_type: text("BRN"),
        registration_number: text("NA"),
        phone: text("NA"),
        address: Some(bilibi_finance_einvoice::DraftAddress {
            lines: vec!["500 Howard St".into()],
            city: text("San Francisco"),
            postcode: text("94105"),
            state_code: text("14"),
            country_code: text("USA"),
        }),
        ..buyer()
    });
    usd_sale.lines = vec![DraftLine {
        description: text("Precision licensing"),
        classification_code: text("022"),
        quantity: Some(d("1")),
        unit_price: Some(d("10.01")),
        tax_type: text("01"),
        tax_rate: Some(d("6.09")),
        ..DraftLine::default()
    }];
    // Without a positive exchange rate, foreign-currency issuance is refused.
    assert!(einvoice
        .issue_document(
            db,
            manager,
            LINKED_COMPANY,
            &Draft {
                exchange_rate: None,
                ..usd_sale.clone()
            },
        )
        .await
        .is_err());
    let usd_id = issue(db, &einvoice, manager, LINKED_COMPANY, &usd_sale).await?;
    production_status(db, usd_id, "valid").await?;
    let usd_view = einvoice
        .retry_posting(db, manager, LINKED_COMPANY, usd_id)
        .await?;
    assert_eq!(usd_view.status, "valid");
    assert_eq!(usd_view.document.currency_code, "USD");
    assert_eq!(
        usd_view.document.exchange_rate.map(|r| r.normalize()),
        Some(d("4.45"))
    );
    let usd_entry_id = usd_view
        .ledger_entry_id
        .ok_or("foreign-currency USD e-invoice did not post to MYR ledger")?;
    let usd_entry = ledger
        .get_entry(db, manager, LINKED_COMPANY, usd_entry_id)
        .await?;
    assert_eq!(usd_entry.currency_code, "MYR");
    let usd_debits: Decimal = usd_entry.lines.iter().map(|l| l.debit.amount()).sum();
    let usd_credits: Decimal = usd_entry.lines.iter().map(|l| l.credit.amount()).sum();
    assert_eq!(usd_debits, d("47.26"));
    assert_eq!(usd_credits, d("47.26"));
    assert!(usd_entry
        .lines
        .iter()
        .any(|l| l.credit.amount() == d("44.55")));
    assert!(usd_entry
        .lines
        .iter()
        .any(|l| l.credit.amount() == d("2.71")));
    println!(
        "NE4-USD-1 MYR entry balanced exactly: {}",
        entry_line(&usd_entry)
    );
    production_status(db, usd_id, "cancelled").await?;
    let usd_cancelled = einvoice
        .retry_reversal(db, manager, LINKED_COMPANY, usd_id)
        .await?;
    let usd_rev_id = usd_cancelled
        .reversal_entry_id
        .ok_or("foreign-currency USD cancellation did not reverse MYR ledger entry")?;
    let usd_rev = ledger
        .get_entry(db, manager, LINKED_COMPANY, usd_rev_id)
        .await?;
    let rev_debits: Decimal = usd_rev.lines.iter().map(|l| l.debit.amount()).sum();
    let rev_credits: Decimal = usd_rev.lines.iter().map(|l| l.credit.amount()).sum();
    assert_eq!(rev_debits, d("47.26"));
    assert_eq!(rev_credits, d("47.26"));
    println!(
        "NE4-USD-1 reversal balanced exactly: {}",
        entry_line(&usd_rev)
    );

    let mut sgd_purchase = self_billed(draft("NE4-SB-SGD-1", None));
    sgd_purchase.currency_code = text("SGD");
    sgd_purchase.exchange_rate = Some(d("3.35"));
    if let Some(supplier) = sgd_purchase.supplier.as_mut() {
        supplier.tax_id = text("EI00000000030");
        supplier.phone = text("NA");
        supplier.industry_code = text("00000");
        supplier.business_activity = text("NOT APPLICABLE");
        if let Some(address) = supplier.address.as_mut() {
            address.city = text("Singapore");
            address.country_code = text("SGP");
        }
    }
    let sgd_id = issue(db, &einvoice, manager, LINKED_COMPANY, &sgd_purchase).await?;
    production_status(db, sgd_id, "valid").await?;
    let sgd_view = einvoice
        .retry_posting(db, manager, LINKED_COMPANY, sgd_id)
        .await?;
    assert_eq!(sgd_view.status, "valid");
    let sgd_entry = ledger
        .get_entry(
            db,
            manager,
            LINKED_COMPANY,
            sgd_view
                .ledger_entry_id
                .ok_or("self-billed SGD did not post")?,
        )
        .await?;
    assert_eq!(sgd_entry.currency_code, "MYR");
    let sgd_debits: Decimal = sgd_entry.lines.iter().map(|l| l.debit.amount()).sum();
    let sgd_credits: Decimal = sgd_entry.lines.iter().map(|l| l.credit.amount()).sum();
    assert_eq!(sgd_debits, sgd_credits);
    println!(
        "NE4-SB-SGD-1 self-billed MYR entry: {}",
        entry_line(&sgd_entry)
    );

    switch_environment(db, services, manager, "sandbox").await?;
    println!("\n-- A month's consolidated document (September 2026, judged at chosen instants)");
    let mut large = draft("NE4-SEP-LARGE", None);
    large.lines.truncate(1);
    large.lines[0].quantity = Some(d("100"));
    large.lines[0].unit_price = Some(d("200.00"));
    let mut sep_usd = draft("NE4-SEP-USD", None);
    sep_usd.currency_code = text("USD");
    sep_usd.exchange_rate = Some(d("4.45"));
    for code_draft in [
        issued_on(draft("NE4-SEP-1", None), "2026-09-05T02:00:00Z"),
        issued_on(draft("NE4-SEP-2", None), "2026-09-18T09:30:00Z"),
        issued_on(
            untaxed("NE4-SEP-3", "01", d("80.00")),
            "2026-09-30T15:59:59Z",
        ),
        issued_on(large, "2026-09-20T03:00:00Z"),
        issued_on(
            self_billed(draft("NE4-SEP-SB", None)),
            "2026-09-21T03:00:00Z",
        ),
        issued_on(sep_usd, "2026-09-22T03:00:00Z"),
        issued_on(draft("NE4-OCT-1", None), "2026-09-30T16:00:00Z"),
    ] {
        issue(db, &einvoice, manager, LINKED_COMPANY, &code_draft).await?;
    }
    let inside: Timestamp = "2026-10-03T00:00:00Z".parse()?;
    let month = date(2026, 9, 1);
    match einvoice
        .consolidation_candidates(db, manager, LINKED_COMPANY, month, inside)
        .await
    {
        Ok(candidates) => {
            println!(
                "candidates for {}: from {} until {} closes {} open {} totals {} + {} = {}",
                candidates.month,
                candidates.from,
                candidates.until,
                candidates.closes_at,
                candidates.open,
                candidates.line_extension_amount,
                candidates.tax_amount,
                candidates.payable_amount
            );
            for document in &candidates.documents {
                println!(
                    "  eligible {} issued {} {}",
                    document.code_number, document.issued_at, document.payable_amount
                );
            }
            for refused in &candidates.refused {
                println!(
                    "  refused {} {}",
                    refused.document.code_number, refused.reason
                );
            }
            assert!(
                candidates
                    .refused
                    .iter()
                    .any(|r| r.document.code_number == "NE4-SEP-USD" && r.reason == "is not in MYR"),
                "foreign-currency USD document must be refused from monthly consolidation"
            );
        }
        Err(error) => show::<()>("candidates", Err(error)),
    }
    let request = |code: &str, ids: Option<Vec<i64>>| ConsolidationRequest {
        month,
        code_number: text(code),
        document_ids: ids,
    };
    for (step, at, ids) in [
        ("issue on 29 September", "2026-09-29T00:00:00Z", None),
        (
            "issue on 8 October, after the window",
            "2026-10-08T00:00:00Z",
            None,
        ),
        (
            "issue naming a document that is not eligible",
            "2026-10-03T00:00:00Z",
            Some(vec![first]),
        ),
        (
            "issue naming no document",
            "2026-10-03T00:00:00Z",
            Some(vec![]),
        ),
    ] {
        show(
            step,
            einvoice
                .issue_consolidated_document(
                    db,
                    manager,
                    LINKED_COMPANY,
                    &request("NE4-CONS-X", ids),
                    at.parse()?,
                )
                .await
                .map(|view| view.document.code_number),
        );
    }
    show(
        "viewer issues one",
        einvoice
            .issue_consolidated_document(
                db,
                viewer,
                LINKED_COMPANY,
                &request("NE4-CONS-X", None),
                inside,
            )
            .await
            .map(|view| view.document.code_number),
    );
    show(
        "manager issues it while Company 001 has retired state code 17 (Not Applicable)",
        einvoice
            .issue_consolidated_document(
                db,
                manager,
                LINKED_COMPANY,
                &request("NE4-CONS-REFUSE-1", None),
                inside,
            )
            .await
            .map(|view| view.document.code_number),
    );
    show(
        "manager reinstates state code 17",
        einvoice
            .override_code(
                db,
                manager,
                LINKED_COMPANY,
                "state",
                "17",
                &CodeOverrideChange {
                    description: None,
                    active: Some(true),
                },
            )
            .await,
    );
    let refused = shown(
        "manager issues NE4-CONS-REFUSE-1 for September",
        einvoice
            .issue_consolidated_document(
                db,
                manager,
                LINKED_COMPANY,
                &request("NE4-CONS-REFUSE-1", None),
                inside,
            )
            .await,
    )
    .ok_or(Error::Internal)?;
    for line in &refused.document.lines {
        println!(
            "  line {} {:?} {} tax {} {:?} = {}",
            line.line_number,
            line.description,
            line.line_extension_amount,
            line.tax_type,
            line.tax_rate,
            line.tax_amount
        );
    }
    println!(
        "  totals {} + {} = {}; sources {:?}",
        refused.document.line_extension_amount,
        refused.document.tax_amount,
        refused.document.payable_amount,
        refused
            .sources
            .iter()
            .map(|source| format!(
                "{} lines {:?} ({})",
                source.document.code_number, source.line_numbers, source.document.status
            ))
            .collect::<Vec<_>>()
    );
    let source = refused.sources[0].document.id;
    let covered = einvoice
        .get_document(db, manager, LINKED_COMPANY, source)
        .await?;
    println!(
        "source {} is {} and held by {:?}",
        covered.document.code_number,
        covered.status,
        covered
            .consolidated_by
            .as_ref()
            .map(|holder| holder.code_number.clone())
    );
    show(
        "submit the held source on its own",
        einvoice
            .submit_document(db, manager, LINKED_COMPANY, source)
            .await,
    );
    show(
        "issue a second consolidated document for the month",
        einvoice
            .issue_consolidated_document(
                db,
                manager,
                LINKED_COMPANY,
                &request("NE4-CONS-X", None),
                inside,
            )
            .await
            .map(|view| view.document.code_number),
    );
    let view = clear(&einvoice, db, manager, LINKED_COMPANY, refused.document.id).await?;
    shown("NE4-CONS-REFUSE-1 after its jobs", Ok(view.clone()));
    let covered = einvoice
        .get_document(db, manager, LINKED_COMPANY, source)
        .await?;
    println!(
        "source {} is {} and held by {:?}",
        covered.document.code_number,
        covered.status,
        covered
            .consolidated_by
            .as_ref()
            .map(|holder| holder.code_number.clone())
    );
    show(
        "submit the refused consolidated document again",
        einvoice
            .submit_document(db, manager, LINKED_COMPANY, refused.document.id)
            .await,
    );
    let consolidated = einvoice
        .issue_consolidated_document(
            db,
            manager,
            LINKED_COMPANY,
            &request("NE4-CONS-1", None),
            inside,
        )
        .await?;
    let view = clear(
        &einvoice,
        db,
        manager,
        LINKED_COMPANY,
        consolidated.document.id,
    )
    .await?;
    shown(
        "NE4-CONS-1 covers the released sources again; after its jobs",
        Ok(view.clone()),
    );
    println!("  {}", ledger_side(&view));
    print_entry(db, &ledger, manager, LINKED_COMPANY, view.ledger_entry_id).await;

    println!("\n-- Company 001: documents for transactions Receivables and Payables recognised");
    let entries = ledger
        .list_entries(
            db,
            manager,
            LINKED_COMPANY,
            &EntryQuery {
                limit: Some(500),
                ..EntryQuery::default()
            },
        )
        .await?;
    let owned = |module: &str| {
        entries
            .iter()
            .find(|entry| {
                entry.owner.as_ref().is_some_and(|owner| {
                    owner.module == module && owner.record.starts_with("document:")
                }) && entry.reverses_entry_id.is_none()
                    && entry.reversed_by_entry_id.is_none()
            })
            .cloned()
    };
    let (Some(receivable), Some(payable)) =
        (owned("finance/receivables"), owned("finance/payables"))
    else {
        println!("no Receivables or Payables document entry to link");
        return Ok(());
    };
    let recognised =
        |entry: &Entry| -> Decimal { entry.lines.iter().map(|l| l.debit.amount()).sum() };
    let owner_of = |entry: &Entry| entry.owner.clone().expect("owned");
    println!("Receivables' {}", entry_line(&receivable));
    println!("Payables' {}", entry_line(&payable));
    let ar = owner_of(&receivable);
    let source = |module: &str, record: &str, entry: i64| {
        Some(DraftSource {
            module: text(module),
            record: text(record),
            ledger_entry_id: Some(entry),
        })
    };
    let total = recognised(&receivable);
    let attempts: Vec<(&str, Draft)> = vec![
        (
            "a source without a ledger entry",
            Draft {
                source: Some(DraftSource {
                    module: text(&ar.module),
                    record: text(&ar.record),
                    ledger_entry_id: None,
                }),
                ..untaxed("NE4-AR-X", "01", total)
            },
        ),
        (
            "a source module of another shape",
            Draft {
                source: source("Receivables", &ar.record, receivable.id),
                ..untaxed("NE4-AR-X", "01", total)
            },
        ),
        (
            "an entry the ledger does not hold",
            Draft {
                source: source(&ar.module, &ar.record, 999_999),
                ..untaxed("NE4-AR-X", "01", total)
            },
        ),
        (
            "Payables' entry named as a Receivables document",
            Draft {
                source: source(&ar.module, &ar.record, payable.id),
                ..untaxed("NE4-AR-X", "01", total)
            },
        ),
        (
            "an amount the entry does not recognise",
            Draft {
                source: source(&ar.module, &ar.record, receivable.id),
                ..untaxed("NE4-AR-X", "01", total + d("1.00"))
            },
        ),
    ];
    for (step, attempt) in attempts {
        show(
            step,
            einvoice
                .issue_document(db, manager, LINKED_COMPANY, &attempt)
                .await
                .map(|view| view.document.code_number),
        );
    }
    if let Some(reversed) = entries
        .iter()
        .find(|entry| entry.reversed_by_entry_id.is_some() && entry.owner.is_some())
    {
        let owner = owner_of(reversed);
        show(
            "an entry that was reversed",
            einvoice
                .issue_document(
                    db,
                    manager,
                    LINKED_COMPANY,
                    &Draft {
                        source: source(&owner.module, &owner.record, reversed.id),
                        ..untaxed("NE4-AR-X", "01", recognised(reversed))
                    },
                )
                .await
                .map(|view| view.document.code_number),
        );
    }
    let mut linked_sale = Draft {
        source: source(&ar.module, &ar.record, receivable.id),
        ..untaxed("NE4-AR-1", "01", d("1.00"))
    };
    linked_sale.lines[0].tax_type = text("01");
    linked_sale.lines[0].tax_rate = Some(d("10"));
    let view = shown(
        "manager issues NE4-AR-1 for Receivables' document",
        einvoice
            .issue_document(db, manager, LINKED_COMPANY, &linked_sale)
            .await,
    )
    .ok_or(Error::Internal)?;
    println!(
        "  source links {:?}; {}",
        view.source_links,
        ledger_side(&view)
    );
    let view = clear(&einvoice, db, manager, LINKED_COMPANY, view.document.id).await?;
    println!("NE4-AR-1 after its jobs: {}", ledger_side(&view));
    println!(
        "  its events: {:?}",
        view.events
            .iter()
            .map(|e| e.event.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(view.status, "valid");
    assert_eq!(view.document.environment, "sandbox");
    switch_environment(db, services, manager, "production").await?;
    let standing = ledger
        .fiscal_standing_on(
            &**db.get().await?,
            manager,
            LINKED_COMPANY,
            &ar.module,
            std::slice::from_ref(&ar.record),
        )
        .await?;
    assert!(standing.readable && standing.documents.is_empty());
    let live = einvoice
        .issue_document(db, manager, LINKED_COMPANY, &linked_sale)
        .await?;
    assert_eq!(live.document.environment, "production");
    production_status(db, live.document.id, "valid").await?;
    let live = einvoice
        .retry_posting(db, manager, LINKED_COMPANY, live.document.id)
        .await?;
    assert!(live.ledger_entry_id.is_none());
    assert_eq!(live.source_links, view.source_links);
    let duplicate = Draft {
        code_number: text("NE4-LIVE-2"),
        ..linked_sale.clone()
    };
    assert!(
        matches!(einvoice.issue_document(db, manager, LINKED_COMPANY, &duplicate).await,
        Err(EinvoiceError::Invalid(fields)) if fields.iter().any(|e| e.field=="source"))
    );
    let note = draft("NE4-WRONG-ENV", Some(view.document.id));
    let result = einvoice
        .issue_document(db, manager, LINKED_COMPANY, &note)
        .await;
    assert!(
        matches!(result, Err(EinvoiceError::Invalid(fields)) if fields.iter().any(|e| e.field == "original_document_id"))
    );
    println!("Sandbox clearance left the book unchanged and the same source and number cleared in production.");
    switch_environment(db, services, manager, "sandbox").await?;
    {
        let client = db.get().await?;
        let standing = ledger
            .fiscal_standing_on(
                &**client,
                manager,
                LINKED_COMPANY,
                &ar.module,
                std::slice::from_ref(&ar.record),
            )
            .await?;
        assert_eq!(
            standing.documents[0].href,
            format!("/finance/einvoice/documents/{}", live.document.id)
        );
        let link = ledger
            .fiscal_validation_url_on(
                &**client,
                &*services.get::<Settings>("base/settings.store")?,
                manager,
                LINKED_COMPANY,
                &ar.module,
                &ar.record,
            )
            .await?;
        assert!(link.is_some_and(|url| url.contains(&format!("LIVE-{}", live.document.id))));
    }

    show(
        "retry its posting (the source module's accounting)",
        einvoice
            .retry_posting(db, manager, LINKED_COMPANY, view.document.id)
            .await
            .map(|view| ledger_side(&view)),
    );
    show(
        "a second document for the same source while NE4-AR-1 stands",
        einvoice
            .issue_document(
                db,
                manager,
                LINKED_COMPANY,
                &Draft {
                    code_number: text("NE4-AR-2"),
                    ..linked_sale.clone()
                },
            )
            .await
            .map(|view| view.document.code_number),
    );
    let mut note = untaxed("NE4-AR-CN-1", "02", d("10.00"));
    note.original_document_id = Some(view.document.id);
    show(
        "a credit note against NE4-AR-1 without its own source",
        einvoice
            .issue_document(db, manager, LINKED_COMPANY, &note)
            .await
            .map(|view| view.document.code_number),
    );
    let ap = owner_of(&payable);
    let view = shown(
        "manager issues self-billed NE4-AP-1 for Payables' bill",
        einvoice
            .issue_document(
                db,
                manager,
                LINKED_COMPANY,
                &self_billed(Draft {
                    source: source(&ap.module, &ap.record, payable.id),
                    ..untaxed("NE4-AP-1", "11", recognised(&payable))
                }),
            )
            .await,
    );
    if let Some(view) = view {
        println!(
            "  source links {:?}; {}",
            view.source_links,
            ledger_side(&view)
        );
    }
    println!("\n-- Failed documents still to act on (Finance home)");
    let (before, ids) = still_to_act(db, &einvoice, manager).await?;
    for consolidated in einvoice
        .list_documents(
            db,
            manager,
            LINKED_COMPANY,
            &DocumentQuery {
                search: "NE4-CONS-REFUSE-1".into(),
                ..DocumentQuery::default()
            },
        )
        .await?
        .entries
    {
        assert!(
            !ids.contains(&consolidated.id),
            "a consolidated document is counted"
        );
    }
    let bill = |code: &str| {
        self_billed(Draft {
            source: source(&ap.module, &ap.record, payable.id),
            ..untaxed(code, "11", recognised(&payable))
        })
    };
    let first = issue(
        db,
        &einvoice,
        manager,
        LINKED_COMPANY,
        &bill("NE4-AP-REFUSE-1"),
    )
    .await?;
    let view = clear(&einvoice, db, manager, LINKED_COMPANY, first).await?;
    assert_eq!(view.status, "refused");
    let (failed, ids) = still_to_act(db, &einvoice, manager).await?;
    assert_eq!(failed.refused, before.refused + 1);
    assert!(ids.contains(&first));
    let second = issue(
        db,
        &einvoice,
        manager,
        LINKED_COMPANY,
        &bill("NE4-AP-REFUSE-2"),
    )
    .await?;
    let (failed, ids) = still_to_act(db, &einvoice, manager).await?;
    assert_eq!(failed.refused, before.refused + 1);
    assert!(ids.contains(&first) && !ids.contains(&second));
    println!("a newer issued document for the bill leaves the refused one to act on");
    let view = clear(&einvoice, db, manager, LINKED_COMPANY, second).await?;
    assert_eq!(view.status, "refused");
    let (failed, ids) = still_to_act(db, &einvoice, manager).await?;
    assert_eq!(failed.refused, before.refused + 1);
    assert!(!ids.contains(&first) && ids.contains(&second));
    println!("a newer refused document for the bill is the one to act on");
    let third = issue(db, &einvoice, manager, LINKED_COMPANY, &bill("NE4-AP-2")).await?;
    let view = clear(&einvoice, db, manager, LINKED_COMPANY, third).await?;
    assert_eq!(view.status, "valid");
    let (failed, ids) = still_to_act(db, &einvoice, manager).await?;
    assert_eq!(failed.refused, before.refused);
    assert!(!ids.contains(&first) && !ids.contains(&second));
    println!("once a newer document for the bill stands, neither refused one is left to act on");
    print_reconciliation(
        "Company 001's reconciliation (linked documents never post)",
        einvoice.reconciliation(db, manager, LINKED_COMPANY).await,
    );

    println!("\n-- Evidence for the auditor pack");
    println!("datasets: {:?}", Einvoice::evidence_datasets());
    let viewer = &crate::sign_in(db, services, 1, 2).await?;
    for (scope, company_id, dataset, limit) in [
        (manager, LINKED_COMPANY, "status_event", Some(3)),
        (viewer, LINKED_COMPANY, "source_link", None),
        (manager, LINKED_COMPANY, "consolidated_source", None),
    ] {
        match einvoice
            .evidence_page(db, scope, company_id, dataset, limit, None)
            .await
        {
            Ok(page) => println!(
                "{dataset} of Company 00{company_id}: {} fields, {} rows, next {:?}; first {}",
                page.fields.len(),
                page.rows.len(),
                page.next,
                page.rows
                    .first()
                    .map_or("none".into(), |row| row.to_string())
            ),
            Err(error) => show::<()>(dataset, Err(error)),
        }
    }
    for (step, dataset, limit) in [
        ("an unknown dataset", "credentials", None),
        ("a limit of 501", "document", Some(501)),
    ] {
        show(
            step,
            einvoice
                .evidence_page(db, manager, LINKED_COMPANY, dataset, limit, None)
                .await
                .map(|page| page.rows.len()),
        );
    }
    let secrets: i64 = db.get().await?
        .query_one(
            "SELECT count(*) FROM finance_einvoice_submissions WHERE convert_from(payload, 'UTF8') \
             LIKE '%' || $1 || '%'",
            &[&CLIENT_SECRET],
        )
        .await?
        .get(0);
    println!("submission payloads carrying the client secret: {secrets}");
    Ok(())
}
