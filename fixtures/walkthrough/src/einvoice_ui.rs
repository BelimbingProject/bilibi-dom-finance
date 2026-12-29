//! NE5's running proof uses the public facade, page and download contracts.
//! Only the clearance authority is a stand-in. No product seeds or unit tests.
mod linked_print;

use crate::clearance::{self, draft, save, StandIn, CLIENT_ID, CLIENT_SECRET};
use bilibi_authz::grants::Grants;
use bilibi_database::{Db, Error};
use bilibi_finance_einvoice::{
    ConsolidationRequest, DocumentQuery, Einvoice, EinvoiceError, CANCEL, SUBMIT, VIEW,
};
use bilibi_module_registry::Services;
use bilibi_party_ids::OrganisationId;
use bilibi_queue::{Config, Executor};
use bilibi_settings::Target;
use bilibi_tenancy::Scope;
use bilibi_ui::{download::*, page::*};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Command, Output, Stdio},
    sync::Arc,
    time::Duration,
};

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;
type State = Box<dyn LiveState<Scope, Error>>;
async fn event(
    db: &mut bilibi_database::Db,
    state: &mut State,
    scope: &Scope,
    value: serde_json::Value,
) -> Outcome<LiveBody> {
    // sign_in stores this token's digest as the session id.
    let token = format!("walkthrough-{}-{}", scope.tenant(), scope.user());
    Ok(state
        .update(LiveRequest {
            db,
            scope,
            credential: &token,
            input: LiveInput::Event(&value),
        })
        .await?)
}
async fn mount(
    db: &mut bilibi_database::Db,
    services: &Services,
    scope: &Scope,
    id: Option<i64>,
) -> Outcome<State> {
    let pages = services.get::<PageService<Scope, Error>>("finance/einvoice.pages")?;
    let path = id
        .map(|id| HashMap::from([("id".into(), id.to_string())]))
        .unwrap_or_default();
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation: if id.is_some() { "detail" } else { "index" },
            scope: Some(scope),
            path: &path,
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .unwrap();
    state
        .update(LiveRequest {
            db,
            scope,
            credential: "",
            input: LiveInput::Refresh,
        })
        .await?;
    Ok(state)
}
fn has(body: &LiveBody, text: &str) {
    assert!(body.html.contains(text), "missing {text}: {}", body.html);
}

fn pdf_command(program: &str, args: &[&str], input: &[u8]) -> Outcome<Output> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not start {program}: {error}"))?;
    child
        .stdin
        .take()
        .ok_or("missing command input")?
        .write_all(input)?;
    Ok(child.wait_with_output()?)
}

fn pdf_text(bytes: &[u8]) -> Outcome<String> {
    let output = pdf_command("pdftotext", &["-", "-"], bytes)?;
    assert!(
        output.status.success(),
        "pdftotext: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn printed_field<'a>(text: &'a str, label: &str) -> &'a str {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    assert!(lines.any(|line| line == label), "missing {label}: {text}");
    lines.next().unwrap_or_default()
}

fn check_pdf(bytes: &[u8], label: &str, status: &str, validation: Option<&str>) -> Outcome<()> {
    assert!(bytes.starts_with(b"%PDF-"));
    let text = pdf_text(bytes)?;
    assert_eq!(printed_field(&text, label), status);
    let mut urls = Vec::new();
    for page in 1..=text.split_terminator('\x0c').count() {
        let page = page.to_string();
        let raster = pdf_command(
            "pdftoppm",
            &[
                "-f",
                &page,
                "-l",
                &page,
                "-r",
                "150",
                "-png",
                "-singlefile",
                "-",
            ],
            bytes,
        )?;
        assert!(
            raster.status.success(),
            "pdftoppm: {}",
            String::from_utf8_lossy(&raster.stderr)
        );
        let scan = pdf_command(
            "zbarimg",
            &[
                "--quiet",
                "--raw",
                "--nodbus",
                "-Sdisable",
                "-Sqrcode.enable",
                "-",
            ],
            &raster.stdout,
        )?;
        match scan.status.code() {
            Some(0) => urls.extend(String::from_utf8(scan.stdout)?.lines().map(str::to_owned)),
            Some(4) => assert!(scan.stdout.is_empty()),
            _ => return Err(format!("zbarimg: {}", String::from_utf8_lossy(&scan.stderr)).into()),
        }
    }
    assert_eq!(urls, validation.into_iter().collect::<Vec<_>>());
    Ok(())
}

fn check_long_pdf(bytes: &[u8], malay: bool, expected: (f64, f64)) -> Outcome<()> {
    let (headings, tax_label, total_label) = if malay {
        (
            ["Klasifikasi", "Perihal", "Kuantiti"],
            "Jumlah cukai",
            "Jumlah termasuk cukai",
        )
    } else {
        (
            ["Classification", "Description", "Quantity"],
            "Total tax",
            "Total including tax",
        )
    };
    let text = pdf_text(bytes)?;
    let pages: Vec<_> = text.split_terminator('\x0c').collect();
    assert!(pages.len() > 1, "expected a multipage fiscal PDF");
    let (page_index, last_lines) = pages
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, page)| page.contains("Fiscal line 085"))
        .expect("the final seeded line must be on a continuation page");
    // Narrow columns wrap headings mid-word. Raw PDF order keeps each cell's
    // text together so the check can recognize the label across those wraps.
    let page = (page_index + 1).to_string();
    let raw_page = pdf_command(
        "pdftotext",
        &["-raw", "-f", &page, "-l", &page, "-", "-"],
        bytes,
    )?;
    assert!(
        raw_page.status.success(),
        "pdftotext: {}",
        String::from_utf8_lossy(&raw_page.stderr)
    );
    let compact = String::from_utf8(raw_page.stdout)?
        .split_whitespace()
        .collect::<String>();
    for heading in headings {
        assert!(
            compact.contains(heading),
            "missing repeated heading {heading}"
        );
    }
    for tax_fact in ["01", "6%"] {
        assert!(
            last_lines.split_whitespace().any(|word| word == tax_fact),
            "missing line tax fact {tax_fact}"
        );
    }
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        words.contains("2 Jalan Contoh") && words.contains("Buyer Two Sdn Bhd"),
        "{text}"
    );
    assert!(!words.contains("99 Jalan Baru"), "{text}");
    for (label, amount) in [(tax_label, "MYR 408.00"), (total_label, "MYR 7,208.00")] {
        assert_eq!(
            printed_field(&text, label),
            amount,
            "85 lines at MYR 80 plus 6% tax should print {label} as {amount}"
        );
    }
    let info = pdf_command(
        "pdfinfo",
        &["-f", "1", "-l", &pages.len().to_string(), "-"],
        bytes,
    )?;
    assert!(
        info.status.success(),
        "pdfinfo: {}",
        String::from_utf8_lossy(&info.stderr)
    );
    let output = String::from_utf8(info.stdout)?;
    let sizes: Vec<_> = output
        .lines()
        .filter_map(|line| {
            let (label, dimensions) = line.split_once("size:")?;
            if !label.starts_with("Page ") {
                return None;
            }
            let mut words = dimensions.split_whitespace();
            let width: f64 = words.next()?.parse().ok()?;
            if words.next()? != "x" {
                return None;
            }
            let height: f64 = words.next()?.parse().ok()?;
            Some((width, height))
        })
        .collect();
    assert_eq!(sizes.len(), pages.len(), "{output}");
    for (width, height) in sizes {
        assert!(
            (width - expected.0).abs() < 2.0 && (height - expected.1).abs() < 2.0,
            "expected {expected:?} pt, got {width} x {height} pt"
        );
    }
    Ok(())
}

pub async fn run(
    pool: &bilibi_database_pool::Pool,
    db: &mut Db,
    services: &Services,
) -> Outcome<tokio::sync::watch::Sender<bool>> {
    let manager = crate::sign_in(db, services, 1, 1).await?;
    let admin = crate::sign_in(db, services, 1, 4).await?;
    let other = crate::sign_in(db, services, 2, 5).await?;
    let facade = services.get::<Einvoice>(bilibi_finance_einvoice::SERVICE)?;
    let today = jiff::Timestamp::now().to_zoned(crate::zone()).date();
    {
        use bilibi_finance_ledger::{Ledger, NewFiscalYear};
        let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
        let mut years = ledger.list_fiscal_years(db, &manager, 1).await?;
        while years
            .last()
            .is_some_and(|latest| latest.end_date.year() < today.year())
        {
            years.push(
                ledger
                    .open_fiscal_year(db, &manager, 1, &NewFiscalYear::default())
                    .await?,
            );
        }
    }
    let grants = services.get::<Grants>("base/authz.grants")?;
    let target = Target::Company(OrganisationId::new(1)?);
    let authority = Arc::new(StandIn::default());
    let url = clearance::serve(authority.clone()).await?;
    assert_eq!(
        save(
            db,
            services,
            &admin,
            Target::Global,
            "finance.einvoice.sandbox.api_url",
            json!(url)
        )
        .await?,
        "stored"
    );
    let root = format!("/tmp/ne5-pdf-{}", std::process::id());
    std::fs::create_dir_all(&root)?;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
    crate::attachments::configure_storage(db, services, &admin, &root).await?;
    save(
        db,
        services,
        &admin,
        Target::Global,
        "pdf.chromium.binary",
        json!(std::env::var("WALKTHROUGH_CHROMIUM").unwrap_or_else(|_| "chromium".into())),
    )
    .await?;
    save(
        db,
        services,
        &admin,
        Target::Global,
        "finance.einvoice.sandbox.portal_url",
        json!("https://example.test"),
    )
    .await?;
    for (key, value) in [
        ("environment", "sandbox"),
        ("document_version", "1.0"),
        ("sandbox.client_id", CLIENT_ID),
        ("sandbox.client_secret", CLIENT_SECRET),
        ("supplier.tax_id", "C2584563222"),
        ("supplier.registration_number", "201901234567"),
        ("supplier.industry_code", "47111"),
        ("supplier.business_activity", "Retail"),
        ("supplier.phone", "+60123456789"),
        ("supplier.address_line1", "2 Jalan Contoh"),
        ("supplier.city", "Kuala Lumpur"),
        ("supplier.state_code", "14"),
        ("supplier.country_code", "MYS"),
    ] {
        assert_eq!(
            save(
                db,
                services,
                &manager,
                target,
                &format!("finance.einvoice.{key}"),
                json!(value)
            )
            .await?,
            "stored",
            "{key}"
        );
    }
    let mut ids = Vec::new();
    for n in 0..30 {
        let mut d = draft(&format!("NE5-{n:03}"), None);
        if n == 0 {
            let example = d.lines.first().ok_or("missing draft line")?.clone();
            d.lines = (1..=85).map(|number| {
                let mut line = example.clone();
                line.description = Some(format!("Fiscal line {number:03} with a longer recorded description for pagination."));
                line
            }).collect();
        }
        if n == 7 {
            d.code_number = Some("NE5-100%_\\ <invoice>".into());
            d.buyer.as_mut().unwrap().name = Some("Buyer <one> & partners".into());
        }
        ids.push(
            facade
                .issue_document(db, &manager, 1, &d)
                .await?
                .document
                .id,
        );
    }
    assert_eq!(
        save(
            db,
            services,
            &manager,
            target,
            "finance.einvoice.supplier.address_line1",
            json!("99 Jalan Baru"),
        )
        .await?,
        "stored"
    );
    let mut d = draft("NE5-SELF", None);
    d.document_type = Some("11".into());
    let mut supplier = d.buyer.take().unwrap();
    supplier.name = Some("Distinct Supplier".into());
    supplier.industry_code = Some("47111".into());
    supplier.business_activity = Some("Retail".into());
    d.supplier = Some(supplier);
    let self_billed = facade
        .issue_document(db, &manager, 1, &d)
        .await?
        .document
        .id;
    let page = facade
        .list_documents(db, &manager, 1, &DocumentQuery::default())
        .await?;
    assert_eq!(
        (page.total_entries, page.entries.len(), page.total_pages),
        (31, 25, 2)
    );
    assert_eq!(page.entries[0].id, self_billed);
    let last = facade
        .list_documents(
            db,
            &manager,
            1,
            &DocumentQuery {
                page: 999,
                ..Default::default()
            },
        )
        .await?;
    assert_eq!((last.page, last.entries.len()), (2, 6));
    for search in ["%", "_", "\\", "BUYER <ONE>"] {
        let p = facade
            .list_documents(
                db,
                &manager,
                1,
                &DocumentQuery {
                    search: search.into(),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(p.total_entries, 1, "literal search {search}");
        assert_eq!(p.entries[0].id, ids[7]);
    }
    let p = facade
        .list_documents(
            db,
            &manager,
            1,
            &DocumentQuery {
                search: "distinct supplier".into(),
                document_type: "11".into(),
                environment: "sandbox".into(),
                status: "issued".into(),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(p.entries[0].id, self_billed);
    let empty = facade
        .list_documents(
            db,
            &manager,
            1,
            &DocumentQuery {
                environment: "production".into(),
                page: 99,
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(
        (empty.page, empty.total_pages, empty.total_entries),
        (1, 0, 0)
    );
    assert!(matches!(
        facade
            .list_documents(db, &other, 1, &DocumentQuery::default())
            .await,
        Err(EinvoiceError::CompanyNotFound | EinvoiceError::Unauthorized)
    ));
    assert!(facade
        .list_documents(
            db,
            &manager,
            1,
            &DocumentQuery {
                page_size: 24,
                ..Default::default()
            }
        )
        .await
        .is_err());
    println!(
        "NE5 list: 31 documents; pages 25/6; clamp and empty; literal % _ backslash; buyer and self-billed supplier; combined filters; tenant isolation; invalid size refused"
    );
    let executor = Executor::from_services(
        services,
        pool,
        Config {
            concurrency: 2,
            poll_interval: Duration::from_millis(100),
            lease_seconds: 30,
            max_runtime: Duration::from_secs(120),
        },
    )?;
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    tokio::spawn(executor.run(shutdown));
    let mut detail = mount(db, services, &manager, Some(ids[0])).await?;
    has(
        &event(db, &mut detail, &manager, json!({"type":"submit"})).await?,
        "Submission queued.",
    );
    clearance::jobs_settle(&**db.get().await?).await?;
    let refreshed = event(db, &mut detail, &manager, json!({"type":"refresh"})).await?;
    has(&refreshed, "Status read from the authority: valid.");
    has(&refreshed, "Sandbox");
    has(&refreshed, "einvoice-document-qr");
    assert!(!refreshed.html.contains("Valid, but not in the books yet."));
    for (field, code) in [
        ("receivable_account", "1100"),
        ("revenue_account", "4000"),
        ("tax_account", "2100"),
    ] {
        assert_eq!(
            save(
                db,
                services,
                &manager,
                target,
                &format!("finance.einvoice.posting.{field}"),
                json!(code)
            )
            .await?,
            "stored"
        );
    }
    let retried = facade.retry_posting(db, &manager, 1, ids[0]).await?;
    assert!(retried.ledger_entry_id.is_none());
    assert!(retried.validated_at.is_none());
    let pdf = event(db, &mut detail, &manager, json!({"type":"generate_pdf"})).await?;
    has(&pdf, "PDF generated.");
    let d = facade.get_document(db, &manager, 1, ids[0]).await?;
    assert_eq!(d.status, "valid");
    assert_eq!(
        facade
            .list_documents(
                db,
                &manager,
                1,
                &DocumentQuery {
                    status: "valid".into(),
                    ..Default::default()
                }
            )
            .await?
            .total_entries,
        1,
        "PDF is not a status transition"
    );
    let validation_url = "https://example.test/DOCUMENT-0001/share/LONGID-0001-WALKTHROUGH";
    assert_eq!(d.validation_url.as_deref(), Some(validation_url));
    let artifact = d.pdf_artifact_id.ok_or("no rendered e-invoice artifact")?;
    assert_eq!(
        facade
            .generate_pdf(db, &manager, 1, ids[0])
            .await?
            .artifact_id,
        artifact
    );
    let downloads = services.get::<DownloadService<Scope, Error>>("finance/einvoice.files")?;
    let path = HashMap::from([
        ("id".into(), ids[0].to_string()),
        ("artifact_id".into(), artifact),
    ]);
    let file = downloads
        .0
        .serve(DownloadRequest {
            db,
            operation: "pdf",
            scope: &manager,
            path: &path,
            query: &HashMap::new(),
        })
        .await?;
    check_pdf(
        &file.bytes,
        "Document status",
        "Validated",
        Some(validation_url),
    )?;
    check_long_pdf(&file.bytes, false, (595.28, 841.89))?;
    assert_eq!(
        printed_field(&pdf_text(&file.bytes)?, "Issued at"),
        bilibi_datetime::utc_in("en", d.document.issued_at)
    );
    publish_malay_letter(db, services, &admin).await?;
    let malay = facade.generate_pdf(db, &manager, 1, ids[0]).await?;
    assert_ne!(malay.artifact_id, path["artifact_id"]);
    let translated = facade.read_pdf(db, &manager, 1, &malay.artifact_id).await?;
    check_pdf(
        &translated.bytes,
        "Status dokumen",
        "Disahkan",
        Some(validation_url),
    )?;
    check_long_pdf(&translated.bytes, true, (612.0, 792.0))?;
    assert_eq!(
        printed_field(&pdf_text(&translated.bytes)?, "Masa dikeluarkan"),
        bilibi_datetime::utc_in("ms", d.document.issued_at)
    );
    assert!(downloads
        .0
        .serve(DownloadRequest {
            db,
            operation: "pdf",
            scope: &other,
            path: &path,
            query: &HashMap::new(),
        })
        .await
        .is_err());
    assert_eq!(
        save(
            db,
            services,
            &admin,
            Target::Global,
            "finance.einvoice.sandbox.portal_url",
            json!("https://changed.example.test"),
        )
        .await?,
        "stored"
    );
    let updated = facade.generate_pdf(db, &manager, 1, ids[0]).await?;
    assert_ne!(updated.artifact_id, malay.artifact_id);
    let file = facade
        .read_pdf(db, &manager, 1, &updated.artifact_id)
        .await?;
    check_pdf(
        &file.bytes,
        "Status dokumen",
        "Disahkan",
        Some("https://changed.example.test/DOCUMENT-0001/share/LONGID-0001-WALKTHROUGH"),
    )?;
    assert_eq!(
        save(
            db,
            services,
            &admin,
            Target::Global,
            "finance.einvoice.sandbox.portal_url",
            json!("https://example.test"),
        )
        .await?,
        "stored"
    );
    let restored = event(db, &mut detail, &manager, json!({"type":"generate_pdf"})).await?;
    has(&restored, "PDF generated.");
    has(&restored, &format!("/pdf/{}", malay.artifact_id));
    assert!(!restored
        .html
        .contains(&format!("/pdf/{}", updated.artifact_id)));
    has(
        &event(db, &mut detail, &manager, json!({"type":"open_cancel"})).await?,
        "einvoice-document-cancel-modal",
    );
    let reason = "Customer changed the order – 核对";
    has(
        &event(
            db,
            &mut detail,
            &manager,
            json!({"type":"review_cancel", "cancel[reason]":reason}),
        )
        .await?,
        "einvoice-document-cancel-confirmation",
    );
    grants
        .set_direct(
            db,
            &admin,
            1,
            CANCEL,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    has(
        &event(db, &mut detail, &manager, json!({"type":"cancel"})).await?,
        "You do not have permission to cancel documents.",
    );
    assert_eq!(
        facade.get_document(db, &manager, 1, ids[0]).await?.status,
        "valid"
    );
    grants.set_direct(db, &admin, 1, CANCEL, None).await?;
    event(db, &mut detail, &manager, json!({"type":"open_cancel"})).await?;
    event(
        db,
        &mut detail,
        &manager,
        json!({"type":"review_cancel", "cancel[reason]":reason}),
    )
    .await?;
    let (entered, resume) = authority.pause_next_cancel();
    let refresh_while_cancelling = {
        let mut work = pool.open();
        let facade = facade.clone();
        let manager = manager.clone();
        let document = ids[0];
        tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(10), entered)
                .await
                .map_err(|_| Error::Internal)?
                .map_err(|_| Error::Internal)?;
            let refreshed = facade
                .refresh_status(&mut work, &manager, 1, document)
                .await
                .map_err(|_| Error::Internal)?;
            assert_eq!(refreshed.status, "valid");
            assert_eq!(
                refreshed.events.last().map(|event| event.event.as_str()),
                Some("status_checked")
            );
            assert!(refreshed.validated_at.is_none());
            resume.send(()).map_err(|_| Error::Internal)?;
            Ok::<_, Error>(())
        })
    };
    let cancelled_body = event(db, &mut detail, &manager, json!({"type":"cancel"})).await?;
    refresh_while_cancelling.await??;
    has(&cancelled_body, "The authority cancelled the document.");
    let cancelled_view = facade.get_document(db, &manager, 1, ids[0]).await?;
    assert_eq!(cancelled_view.status, "cancelled");
    assert_eq!(cancelled_view.ledger_entry_id, retried.ledger_entry_id);
    assert!(cancelled_view.reversal_entry_id.is_none());
    assert_eq!(
        cancelled_view.validated_at,
        Some("2026-11-06T09:13:00Z".parse()?)
    );
    assert!(cancelled_view
        .events
        .iter()
        .any(|e| e.event == "cancelled" && e.reason.as_deref() == Some(reason)));
    grants
        .set_direct(
            db,
            &admin,
            1,
            VIEW,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    assert!(matches!(
        downloads
            .0
            .serve(DownloadRequest {
                db,
                operation: "pdf",
                scope: &manager,
                path: &path,
                query: &HashMap::new()
            })
            .await,
        Err(Error::Forbidden)
    ));
    grants.set_direct(db, &admin, 1, VIEW, None).await?;
    let historical = downloads
        .0
        .serve(DownloadRequest {
            db,
            operation: "pdf",
            scope: &manager,
            path: &path,
            query: &HashMap::new(),
        })
        .await?;
    check_pdf(&historical.bytes, "Status dokumen", "Dibatalkan", None)?;
    assert_eq!(
        printed_field(&pdf_text(&historical.bytes)?, "Masa disahkan"),
        "6 Nov 2026, 09:13 UTC"
    );
    // Each production download has its own task and may hold one connection.
    let document_id = ids[0];
    let parallel_render = {
        let facade = facade.clone();
        let manager = manager.clone();
        let mut work = pool.open();
        tokio::spawn(async move {
            facade
                .generate_pdf(&mut work, &manager, 1, document_id)
                .await
        })
    };
    let cancelled = facade.generate_pdf(db, &manager, 1, document_id).await;
    let parallel = parallel_render.await??;
    let cancelled = cancelled?;
    assert_eq!(cancelled, parallel);
    let current = facade.get_document(db, &manager, 1, ids[0]).await?;
    assert_eq!(
        current
            .events
            .iter()
            .rev()
            .take_while(|event| event.event == "pdf_generated")
            .count(),
        1
    );
    assert_ne!(cancelled.artifact_id, updated.artifact_id);
    let file = facade
        .read_pdf(db, &manager, 1, &cancelled.artifact_id)
        .await?;
    check_pdf(&file.bytes, "Status dokumen", "Dibatalkan", None)?;
    let saved_cancelled = downloads
        .0
        .serve(DownloadRequest {
            db,
            operation: "pdf",
            scope: &manager,
            path: &path,
            query: &HashMap::new(),
        })
        .await?;
    assert_eq!(saved_cancelled.bytes, file.bytes);
    let code = "NE5-RECHECK";
    let invalid = facade
        .issue_document(db, &manager, 1, &draft(code, None))
        .await?
        .document
        .id;
    facade.submit_document(db, &manager, 1, invalid).await?;
    clearance::jobs_settle(&**db.get().await?).await?;
    let valid = facade.get_document(db, &manager, 1, invalid).await?;
    assert_eq!(valid.status, "valid");
    let valid_pdf = facade.generate_pdf(db, &manager, 1, invalid).await?;
    let file = facade
        .read_pdf(db, &manager, 1, &valid_pdf.artifact_id)
        .await?;
    check_pdf(
        &file.bytes,
        "Status dokumen",
        "Disahkan",
        Some("https://example.test/DOCUMENT-0002/share/LONGID-0002-WALKTHROUGH"),
    )?;
    assert!(valid.validated_at.is_none());
    assert!(!pdf_text(&file.bytes)?.contains("Masa disahkan"));
    authority.reveal_validation_time(code);
    let checked = facade.refresh_status(db, &manager, 1, invalid).await?;
    assert_eq!(checked.validated_at, Some("2026-11-06T09:13:00Z".parse()?));
    let file = facade
        .read_pdf(db, &manager, 1, &valid_pdf.artifact_id)
        .await?;
    assert_eq!(
        printed_field(&pdf_text(&file.bytes)?, "Masa disahkan"),
        "6 Nov 2026, 09:13 UTC"
    );
    authority.invalidate(code);
    facade.refresh_status(db, &manager, 1, invalid).await?;
    let saved_path = HashMap::from([
        ("id".into(), invalid.to_string()),
        ("artifact_id".into(), valid_pdf.artifact_id),
    ]);
    let saved = downloads
        .0
        .serve(DownloadRequest {
            db,
            operation: "pdf",
            scope: &manager,
            path: &saved_path,
            query: &HashMap::new(),
        })
        .await?;
    check_pdf(&saved.bytes, "Status dokumen", "Tidak sah", None)?;
    assert_eq!(
        facade.get_document(db, &manager, 1, invalid).await?.status,
        "invalid"
    );
    let invalid_pdf = facade.generate_pdf(db, &manager, 1, invalid).await?;
    let file = facade
        .read_pdf(db, &manager, 1, &invalid_pdf.artifact_id)
        .await?;
    check_pdf(&file.bytes, "Status dokumen", "Tidak sah", None)?;

    facade.submit_document(db, &manager, 1, invalid).await?;
    let pending = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let view = facade.get_document(db, &manager, 1, invalid).await?;
            if view.status == "submitted" {
                break Ok::<_, EinvoiceError>(view);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await??;
    let retry_uuid = "DOCUMENT-0003";
    assert_eq!(pending.document_uuid.as_deref(), Some(retry_uuid));
    assert!(
        pending.validated_at.is_none()
            && pending.long_id.is_none()
            && pending.validation_url.is_none()
    );
    let file = facade
        .read_pdf(db, &manager, 1, &invalid_pdf.artifact_id)
        .await?;
    check_pdf(&file.bytes, "Status dokumen", "Dihantar", None)?;
    let text = pdf_text(&file.bytes)?;
    assert_eq!(printed_field(&text, "UUID pihak berkuasa"), retry_uuid);
    assert!(!text.contains("Masa disahkan"), "{text}");

    authority.finish_retry(retry_uuid);
    clearance::jobs_settle(&**db.get().await?).await?;
    let file = facade
        .read_pdf(db, &manager, 1, &invalid_pdf.artifact_id)
        .await?;
    check_pdf(
        &file.bytes,
        "Status dokumen",
        "Disahkan",
        Some("https://example.test/DOCUMENT-0003/share/LONGID-0003-WALKTHROUGH"),
    )?;
    let before = facade.get_document(db, &manager, 1, invalid).await?;
    assert!(before.ledger_entry_id.is_none());
    let saved_valid = facade.generate_pdf(db, &manager, 1, invalid).await?;
    let (entered, resume) = authority.pause_next_cancel();
    let reject_while_cancelling = {
        let mut work = pool.open();
        let authority = authority.clone();
        let facade = facade.clone();
        let manager = manager.clone();
        tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(10), entered)
                .await
                .map_err(|_| Error::Internal)?
                .map_err(|_| Error::Internal)?;
            authority.request_rejection(code);
            let rejected = facade
                .refresh_status(&mut work, &manager, 1, invalid)
                .await
                .map_err(|_| Error::Internal)?;
            assert_eq!(rejected.status, "rejected");
            resume.send(()).map_err(|_| Error::Internal)?;
            Ok::<_, Error>(())
        })
    };
    facade
        .cancel_document(db, &manager, 1, invalid, "Buyer requested a correction")
        .await?;
    reject_while_cancelling.await??;
    let after = facade.get_document(db, &manager, 1, invalid).await?;
    assert_eq!(after.status, "cancelled");
    assert_eq!(after.ledger_entry_id, before.ledger_entry_id);
    assert!(after.reversal_entry_id.is_none());
    let saved_path = HashMap::from([
        ("id".into(), invalid.to_string()),
        ("artifact_id".into(), saved_valid.artifact_id),
    ]);
    let saved = downloads
        .0
        .serve(DownloadRequest {
            db,
            operation: "pdf",
            scope: &manager,
            path: &saved_path,
            query: &HashMap::new(),
        })
        .await?;
    check_pdf(&saved.bytes, "Status dokumen", "Dibatalkan", None)?;
    grants
        .set_direct(
            db,
            &admin,
            1,
            SUBMIT,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    has(
        &event(db, &mut detail, &manager, json!({"type":"submit"})).await?,
        "You do not have permission to submit documents.",
    );
    grants.set_direct(db, &admin, 1, SUBMIT, None).await?;
    println!(
        "NE5 actions: real queue submit/poll/refresh; PDF bytes; latest status ignores PDF; pending cancel revoked and refused, Unicode reason accepted; revoked PDF download and forged submit refused"
    );
    linked_print::prove(db, services, &manager, &admin).await?;
    linked_print::prove_payables(db, services, &manager, &admin).await?;
    // Leave a validated document and an issued document for the browser run.
    facade.submit_document(db, &manager, 1, ids[1]).await?;
    clearance::jobs_settle(&**db.get().await?).await?;
    // Cover two older sales with a consolidated document, without an extra UI.
    let mut covered = Vec::new();
    for n in 0..2 {
        let mut d = draft(&format!("NE5-SEPT-{n}"), None);
        d.issued_at = Some("2026-09-15T03:00:00Z".parse()?);
        covered.push(
            facade
                .issue_document(db, &manager, 1, &d)
                .await?
                .document
                .id,
        );
    }
    let consolidated = facade
        .issue_consolidated_document(
            db,
            &manager,
            1,
            &ConsolidationRequest {
                month: "2026-09-01".parse()?,
                code_number: Some("NE5-CONSOLIDATED".into()),
                document_ids: Some(covered.clone()),
            },
            "2026-10-03T03:00:00Z".parse()?,
        )
        .await?;
    assert_eq!(consolidated.sources.len(), 2);
    let pdf = facade
        .generate_pdf(db, &manager, 1, consolidated.document.id)
        .await?;
    let file = facade.read_pdf(db, &manager, 1, &pdf.artifact_id).await?;
    let text = pdf_text(&file.bytes)?;
    assert!(
        printed_field(&text, "Status dokumen") == "Dikeluarkan, menunggu penghantaran"
            && text.contains("1 Sep 2026")
            && text.contains("30 Sep 2026")
            && !text.contains("September 2026"),
        "{text}"
    );
    println!(
        "NE5 covered sources {covered:?}; consolidated document {}",
        consolidated.document.id
    );
    // Foreign-currency USD invoice: cleared, rendered in list/detail UI and printed in Malay PDF.
    let mut usd_draft = draft("NE5-USD-001", None);
    usd_draft.currency_code = clearance::text("USD");
    usd_draft.exchange_rate = Some(clearance::d("4.72"));
    usd_draft.buyer = Some(bilibi_finance_einvoice::DraftParty {
        name: clearance::text("Pacific Cloud LLC"),
        tax_id: clearance::text("EI00000000020"),
        registration_type: clearance::text("BRN"),
        registration_number: clearance::text("NA"),
        phone: clearance::text("NA"),
        address: Some(bilibi_finance_einvoice::DraftAddress {
            lines: vec!["100 Market Street".into()],
            city: clearance::text("San Francisco"),
            postcode: clearance::text("94105"),
            state_code: clearance::text("14"),
            country_code: clearance::text("USA"),
        }),
        ..clearance::buyer()
    });
    usd_draft.lines = vec![bilibi_finance_einvoice::DraftLine {
        description: clearance::text("Annual platform licence"),
        classification_code: clearance::text("022"),
        quantity: Some(clearance::d("1")),
        unit_price: Some(clearance::d("1000.00")),
        tax_type: clearance::text("01"),
        tax_rate: Some(clearance::d("6")),
        ..bilibi_finance_einvoice::DraftLine::default()
    }];
    let usd_doc = facade.issue_document(db, &manager, 1, &usd_draft).await?;
    facade
        .submit_document(db, &manager, 1, usd_doc.document.id)
        .await?;
    clearance::jobs_settle(&**db.get().await?).await?;
    let usd_view = facade
        .get_document(db, &manager, 1, usd_doc.document.id)
        .await?;
    assert_eq!(usd_view.status, "valid");
    let usd_pdf = facade
        .generate_pdf(db, &manager, 1, usd_doc.document.id)
        .await?;
    let usd_file = facade
        .read_pdf(db, &manager, 1, &usd_pdf.artifact_id)
        .await?;
    let usd_pdf_text = pdf_text(&usd_file.bytes)?;
    check_pdf(
        &usd_file.bytes,
        "Status dokumen",
        "Disahkan",
        usd_view.validation_url.as_deref(),
    )?;
    assert_eq!(printed_field(&usd_pdf_text, "Mata wang"), "USD");
    assert_eq!(
        printed_field(&usd_pdf_text, "Kadar pertukaran"),
        "1 USD = 4.72 MYR"
    );
    assert!(
        usd_pdf_text.contains("MYR 283.20") && usd_pdf_text.contains("MYR 5,003.20"),
        "missing MYR equivalents in foreign-currency PDF: {usd_pdf_text}"
    );
    let mut usd_detail = mount(db, services, &manager, Some(usd_doc.document.id)).await?;
    let usd_page = usd_detail
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: "",
            input: LiveInput::Refresh,
        })
        .await?;
    has(&usd_page, "einvoice-document-currency");
    has(&usd_page, "1 USD = 4.72 MYR");
    has(&usd_page, "283.20 MYR");
    has(&usd_page, "5,003.20 MYR");
    let mut usd_list = mount(db, services, &manager, None).await?;
    let usd_list_page = usd_list
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: "",
            input: LiveInput::Refresh,
        })
        .await?;
    has(&usd_list_page, "1,060.00 USD (5,003.20 MYR)");
    // Refused detail actions report an Error LiveBody.notice so the host
    // records `page.refused` in Base Audit without the page calling record_action.
    let mut refused_detail = mount(db, services, &manager, Some(usd_doc.document.id)).await?;
    event(
        db,
        &mut refused_detail,
        &manager,
        json!({"type":"open_cancel"}),
    )
    .await?;
    let token = format!("walkthrough-{}-{}", manager.tenant(), manager.user());
    let review_payload = json!({"type":"review_cancel","cancel[reason]":""});
    let (answer, contracts) =
        bilibi_agent_api::page::watching(refused_detail.update(LiveRequest {
            db,
            scope: &manager,
            credential: &token,
            input: LiveInput::Event(&review_payload),
        }))
        .await;
    bilibi_agent_api::page::record(
        db,
        &manager,
        "finance/einvoice.pages",
        "review_cancel",
        &answer,
        contracts,
    )
    .await;
    let refused_body = answer?;
    let Some((bilibi_ui::StatusKind::Error, refused_reason)) = &refused_body.notice else {
        return Err("expected Error LiveBody.notice on refused review_cancel".into());
    };
    assert!(
        !refused_reason.is_empty(),
        "expected non-empty refusal reason on LiveBody.notice"
    );
    let refused_count: i64 = db
        .get()
        .await?
        .query_one(
            "SELECT count(*) FROM base_audit_actions WHERE tenant_id = $1 AND event = 'page.refused' AND payload->>'page' = 'finance/einvoice.pages' AND payload->>'event' = 'review_cancel' AND payload->>'reason' = $2",
            &[&manager.tenant(), refused_reason],
        )
        .await?
        .get(0);
    assert_eq!(
        refused_count, 1,
        "expected host to record one page.refused audit row for review_cancel"
    );
    let closed_body = event(
        db,
        &mut refused_detail,
        &manager,
        json!({"type":"close_cancel"}),
    )
    .await?;
    assert!(
        closed_body.notice.is_none(),
        "unrelated close_cancel must not revive stale notice: {:?}",
        closed_body.notice
    );
    println!(
        "NE5 foreign-currency USD document {} (detail, list, Malay PDF + QR) passed",
        usd_doc.document.id
    );
    println!(
        "NE5 browser records: validated={}, issued={}, escaped={}, self-billed={self_billed}, foreign={}",
        ids[1], ids[2], ids[7], usd_doc.document.id
    );
    Ok(stop)
}

async fn publish_malay_letter(db: &mut Db, services: &Services, admin: &Scope) -> Outcome<()> {
    use bilibi_agent_api::{Handler, Registry};
    use bilibi_database::MutationBoundary;
    use bilibi_settings::Settings;
    let key = "finance.einvoice.fiscal_document";
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let current = registry
        .read(
            db,
            admin,
            "base.templates.print.get",
            &json!({"key":key,"company_id":1,"language":"ms"}),
        )
        .await?;
    let print = &current["result"]["print"];
    let mut layout: Value = serde_json::from_str(
        print["effective"]["layout"]
            .as_str()
            .ok_or("missing fiscal layout")?,
    )?;
    layout["paper"] = json!("letter");
    let input = json!({
        "key":key, "company_id":1, "language":"ms", "review":print["review"],
        "layout":layout.to_string()
    });
    let operation = "base.templates.print.publish";
    let Handler::SafeWrite(publish) = registry.operations[operation].definition.handler else {
        return Err("expected a reviewed fiscal layout write".into());
    };
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    let settings = services.get::<Settings>("base/settings.store")?;
    let client = db.get_mut().await?;
    let mut tx = boundary
        .begin(client, admin.mutation_context(operation))
        .await?;
    publish.preview(tx.sql(), admin, &input).await?;
    publish.commit(&mut tx, admin, &input).await?;
    settings
        .put(
            &mut tx,
            admin,
            Target::Company(OrganisationId::new(1)?),
            "templates.language",
            json!("ms"),
        )
        .await?;
    tx.commit().await?;
    Ok(())
}
