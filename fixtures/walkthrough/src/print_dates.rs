//! A printed invoice and credit note write every date as people do, in the
//! language of the print layout: "20 May 2026", never "2026-05-20". The proof
//! renders the PDFs and reads their text, so it needs the Chromium setting and
//! `pdftotext`. `PRINT_DATES_PROOF_DIR` keeps the PDFs for a person to look at.
use bilibi_database::{Db, MutationBoundary};
use bilibi_finance_receivables::Receivables;
use bilibi_module_registry::Services;
use bilibi_party_ids::OrganisationId;
use bilibi_settings::{Settings, Target};
use bilibi_tenancy::Scope;
use serde_json::json;
use std::{
    io::Write,
    process::{Command, Stdio},
};

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

/// The records the proof writes its invoice and credit note with.
pub struct Books<'a> {
    pub ar: &'a Receivables,
    pub admin: &'a Scope,
    pub manager: &'a Scope,
    pub customer: i64,
    pub invoices: i64,
    pub credit_notes: i64,
}

fn text(bytes: &[u8]) -> Outcome<String> {
    let mut child = Command::new("pdftotext")
        .args(["-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("missing command input")?
        .write_all(bytes)?;
    let output = child.wait_with_output()?;
    assert!(output.status.success(), "pdftotext failed");
    Ok(String::from_utf8(output.stdout)?)
}

fn has_iso_date(text: &str) -> bool {
    text.as_bytes().windows(10).any(|window| {
        window.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
    })
}

async fn print(db: &mut Db, books: &Books<'_>, id: i64, name: &str, shown: &[&str]) -> Outcome<()> {
    let pdf = books.ar.print_document(db, books.manager, 1, id).await?;
    if let Some(folder) = std::env::var_os("PRINT_DATES_PROOF_DIR") {
        std::fs::write(
            std::path::Path::new(&folder).join(format!("{name}.pdf")),
            &pdf.bytes,
        )?;
    }
    let text = text(&pdf.bytes)?;
    for date in shown {
        assert!(text.contains(date), "{name} does not print {date}:\n{text}");
    }
    assert!(!has_iso_date(&text), "{name} prints an ISO date:\n{text}");
    Ok(())
}

pub async fn prove(db: &mut Db, services: &Services, books: Books<'_>) -> Outcome<()> {
    let line = json!([{"description": "Consulting", "quantity": "1", "unit_price": "100.00"}]);
    let invoice = books
        .ar
        .create_draft(
            db,
            books.manager,
            1,
            &json!({"kind": "invoice", "series_id": books.invoices, "customer_id": books.customer,
                    "issue_date": "2026-10-01", "due_date": "2026-10-31", "lines": line}),
        )
        .await?;
    let invoice = books
        .ar
        .issue_document(db, books.manager, 1, invoice.id)
        .await?;
    let note = books
        .ar
        .create_draft(
            db,
            books.manager,
            1,
            &json!({"kind": "credit_note", "series_id": books.credit_notes, "customer_id": books.customer,
                    "credited_document_id": invoice.id, "issue_date": "2026-10-08",
                    "description": "Service credit",
                    "lines": [{"description": "Credit", "quantity": "1", "unit_price": "10.00"}]}),
        )
        .await?;
    let note = books
        .ar
        .issue_document(db, books.manager, 1, note.id)
        .await?;
    let company = OrganisationId::new(1)?;
    // The balance summary is dated today where the company works.
    let today = {
        let client = db.get().await?;
        bilibi_datetime::company_today(&**client, books.manager, Some(company)).await?
    };
    let balance = format!("As of {}", bilibi_datetime::date_in("en", today));
    print(
        db,
        &books,
        invoice.id,
        "invoice-en",
        &["1 Oct 2026", "31 Oct 2026", &balance],
    )
    .await?;
    print(
        db,
        &books,
        note.id,
        "credit-note-en",
        &["8 Oct 2026", "1 Oct 2026"],
    )
    .await?;

    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    let settings = services.get::<Settings>("base/settings.store")?;
    let client = db.get_mut().await?;
    let mut tx = boundary
        .begin(
            client,
            books.admin.mutation_context("walkthrough.print_language"),
        )
        .await?;
    settings
        .put(
            &mut tx,
            books.admin,
            Target::Company(company),
            bilibi_templates::LANGUAGE,
            json!("ms"),
        )
        .await?;
    tx.commit().await?;
    let balance = format!("Setakat {}", bilibi_datetime::date_in("ms", today));
    print(
        db,
        &books,
        invoice.id,
        "invoice-ms",
        &["1 Okt 2026", "31 Okt 2026", &balance],
    )
    .await?;
    print(
        db,
        &books,
        note.id,
        "credit-note-ms",
        &["8 Okt 2026", "1 Okt 2026"],
    )
    .await?;
    println!(
        "PASS: printed invoices and credit notes write dates as people do, in English and Malay"
    );
    Ok(())
}
