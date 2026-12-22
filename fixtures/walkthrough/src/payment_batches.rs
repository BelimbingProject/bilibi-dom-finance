//! Shared stand-in format adapter and fixture builders for `payment-batches`.
use crate::{bank_numbers, COMPANY};
use bilibi_agent_api::plans::{PlanAuthority, PlanIdentity};
use bilibi_database::Error;
use bilibi_finance_ledger::{Ledger, MinorUnits, Money, NewBook};
use bilibi_finance_payables::{
    AllocationInput, BatchConfirmationContext, BatchConfirmationInput, BatchConfirmationOutcome,
    BatchConfirmationRow, BatchExportContext, Document, DocumentLineInput, ExportedPaymentFile,
    NewDocument, NewPayment, NewPaymentBatch, Payables, PayablesError, Payment,
    PaymentBatchPageQuery, PaymentFileFormat, PaymentFormatError, PaymentFormatFuture,
    PaymentFormatReader, PaymentRequest, GENERIC_CSV_FORMAT,
};
use bilibi_finance_reports::Reports;
use bilibi_module_registry::Services;
use bilibi_tenancy::{ProofFuture, Scope};
use bilibi_ui::page::{PageRequest, PageService};
use jiff::civil::date;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{Cursor, Read},
};
use tokio_postgres::Transaction;

pub type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

pub struct Browser<'a> {
    pub app: &'a bilibi_web::App,
    pub token: &'a str,
}

impl PlanAuthority for Browser<'_> {
    fn verify<'a>(&'a self, tx: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            let scope = self.app.security.sessions.hold(tx, self.token).await?;
            Ok(PlanIdentity {
                scope,
                credential_binding: format!("browser:{}", self.token),
            })
        })
    }
}

pub const PIPE_FORMAT_TAG_SETTING: &str = "finance.payables.pipe_summary.tag";

/// Stand-in extension adapter proving `PaymentFileFormat` is pluggable without
/// changing Payables, reads company settings via `PaymentFormatReader`, carries
/// paying & supplier bank/statutory fields, and supports partial/reference matches.
pub struct PipeSummaryFormat;

impl PaymentFileFormat for PipeSummaryFormat {
    fn format_key(&self) -> &str {
        "pipe_summary_v1"
    }
    fn display_name(&self) -> &str {
        "Pipe-Delimited Summary"
    }
    fn generate_export<'a>(
        &'a self,
        reader: &'a PaymentFormatReader<'a>,
        ctx: &'a BatchExportContext,
    ) -> PaymentFormatFuture<'a, ExportedPaymentFile> {
        Box::pin(async move {
            let target = reader.company_target(ctx.company_id)?;
            let tag = reader
                .settings
                .get(reader.client, reader.scope, target, PIPE_FORMAT_TAG_SETTING)
                .await
                .map_err(|err| PaymentFormatError::new(format!("read format setting: {err}")))?
                .value
                .as_str()
                .ok_or_else(|| PaymentFormatError::new("format tag setting must be text"))?
                .to_owned();
            let mut out = format!(
                "HDR|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}\n",
                tag,
                ctx.batch_number,
                ctx.payment_date,
                ctx.currency_code,
                ctx.company_registration_number.as_deref().unwrap_or(""),
                ctx.company_tax_id.as_deref().unwrap_or(""),
                ctx.paid_from_bank_account_number.as_deref().unwrap_or(""),
                ctx.paid_from_bank_code.as_deref().unwrap_or(""),
                ctx.paid_from_payer_id.as_deref().unwrap_or(""),
                ctx.total_amount.shown(ctx.minor_units),
            );
            for item in &ctx.items {
                out.push_str(&format!(
                    "ITEM|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}\n",
                    item.line_number,
                    item.payment_number,
                    item.payment_reference.as_deref().unwrap_or(""),
                    item.party_code,
                    item.party_kind.as_deref().unwrap_or(""),
                    item.party_registration_number.as_deref().unwrap_or(""),
                    item.party_tax_id.as_deref().unwrap_or(""),
                    item.party_national_id.as_deref().unwrap_or(""),
                    item.bank_account_number.as_deref().unwrap_or(""),
                    item.bank_code.as_deref().unwrap_or(""),
                    item.payee_id.as_deref().unwrap_or(""),
                    item.amount.shown(ctx.minor_units),
                ));
            }
            Ok(ExportedPaymentFile {
                file_name: format!("batch-{}.txt", ctx.batch_number),
                media_type: "text/plain; charset=utf-8".into(),
                bytes: out.into_bytes(),
            })
        })
    }
    fn parse_confirmation<'a>(
        &'a self,
        reader: &'a PaymentFormatReader<'a>,
        context: &'a BatchConfirmationContext,
        bytes: &'a [u8],
    ) -> PaymentFormatFuture<'a, Vec<BatchConfirmationRow>> {
        Box::pin(async move {
            let target = reader.company_target(context.company_id)?;
            let _ = reader
                .settings
                .get(reader.client, reader.scope, target, PIPE_FORMAT_TAG_SETTING)
                .await
                .map_err(|err| PaymentFormatError::new(format!("read format setting: {err}")))?;
            if reader.tenant_id() <= 0 || context.items.is_empty() {
                return Err(PaymentFormatError::new("missing confirmation context"));
            }
            let text =
                std::str::from_utf8(bytes).map_err(|_| PaymentFormatError::new("must be UTF-8"))?;
            let mut rows = Vec::new();
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let parts: Vec<&str> = line.split('|').collect();
                if parts.len() < 3 {
                    return Err(PaymentFormatError::new("expected line|outcome|bank_ref"));
                }
                let (line_number, payment_reference) =
                    if let Some(ref_text) = parts[0].strip_prefix("REF:") {
                        (None, Some(ref_text.to_owned()))
                    } else {
                        let num = parts[0]
                            .parse::<i32>()
                            .map_err(|_| PaymentFormatError::new("bad line number"))?;
                        (Some(num), None)
                    };
                let outcome = match parts[1] {
                    "OK" => BatchConfirmationOutcome::Accepted,
                    "ERR" => BatchConfirmationOutcome::Rejected,
                    _ => return Err(PaymentFormatError::new("bad outcome")),
                };
                rows.push(BatchConfirmationRow {
                    line_number,
                    payment_id: None,
                    payment_number: None,
                    payment_reference,
                    amount: None,
                    outcome,
                    bank_reference: (!parts[2].is_empty()).then(|| parts[2].to_owned()),
                    detail: parts
                        .get(3)
                        .filter(|s| !s.is_empty())
                        .map(|s| (*s).to_owned()),
                });
            }
            Ok(rows)
        })
    }
}

pub async fn raw_refusal(
    c: &tokio_postgres::Client,
    label: &str,
    sql: &str,
    expected: &str,
) -> Outcome<()> {
    let result = c.batch_execute(sql).await;
    let _ = c.batch_execute("ROLLBACK").await;
    match result {
        Err(e) => {
            let msg = e
                .as_db_error()
                .map_or_else(|| e.to_string(), |d| d.message().to_owned());
            if !msg.contains(expected) {
                return Err(
                    format!("FAIL db guard ({label}): expected {expected:?}, got {msg:?}").into(),
                );
            }
            println!("PASS db guard ({label}): {msg}");
            Ok(())
        }
        Ok(()) => Err(format!("FAIL db guard ({label}): forbidden write succeeded").into()),
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub async fn post_supplier_bill(
    db: &mut bilibi_database::Db,
    payables: &Payables,
    manager: &Scope,
    admin: &Scope,
    vendor: i64,
    expense_account: i64,
    units: MinorUnits,
    number: &str,
    amount: &str,
) -> Outcome<Document> {
    let amt = Money::parse(amount, units)?;
    let d = payables
        .create_bill(
            db,
            manager,
            COMPANY,
            &NewDocument {
                vendor_id: Some(vendor),
                party_document_number: Some(number.into()),
                document_date: date(2026, 11, 2),
                due_date: Some(date(2026, 11, 30)),
                currency_code: None,
                exchange_rate: None,
                description: Some("Batch proof bill".into()),
                lines: vec![DocumentLineInput {
                    tariff_code: None,
                    description: "Supplies".into(),
                    account_id: expense_account,
                    amount: amt,
                    tax_code_id: None,
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,

                    dimensions: Vec::new(),
                }],
                tax_lines: None,
            },
        )
        .await?;
    let approved = payables.approve_document(db, admin, COMPANY, d.id).await?;
    if approved.status == "posted" {
        Ok(approved)
    } else {
        Ok(payables.post_document(db, manager, COMPANY, d.id).await?)
    }
}

pub async fn submit_and_approve_payment(
    db: &mut bilibi_database::Db,
    payables: &Payables,
    manager: &Scope,
    admin: &Scope,
    vendor: i64,
    bill_id: i64,
    paid_from: i64,
    units: MinorUnits,
    amount: &str,
    reference: &str,
) -> Outcome<(PaymentRequest, Payment)> {
    let amt = Money::parse(amount, units)?;
    let req = payables
        .submit_payment(
            db,
            manager,
            COMPANY,
            &NewPayment {
                payment_date: date(2026, 11, 10),
                vendor_id: Some(vendor),
                supplier_key: None,
                paid_from_account_id: paid_from,
                exchange_rate: None,
                reference: Some(reference.into()),
                description: Some("Approved supplier payment".into()),
                allocations: vec![AllocationInput {
                    document_id: bill_id,
                    amount: amt,
                }],
            },
        )
        .await?;
    let pay = payables.approve_payment(db, admin, COMPANY, req.id).await?;
    Ok((req, pay))
}

pub struct TailContext<'a> {
    pub services: &'a Services,
    pub ledger: &'a Ledger,
    pub payables: &'a Payables,
    pub reports: &'a Reports,
    pub manager: &'a Scope,
    pub admin: &'a Scope,
    pub viewer: &'a Scope,
    pub cash: i64,
    pub alt_bank: i64,
    pub expense: i64,
    pub vendor_a: i64,
    pub vendor_b: i64,
    pub units: MinorUnits,
    pub pay_c_id: i64,
    pub person_pay_id: i64,
    pub batch2_id: i64,
    pub valid_new: &'a NewPaymentBatch,
}

/// Runs extension-format, archived-company, Auditor Pack evidence and PageService proofs.
pub async fn verify_extension_archive_evidence_and_pages(
    db: &mut bilibi_database::Db,
    ctx: TailContext<'_>,
) -> Outcome<(i64, i64)> {
    // 7. Custom extension format ("pipe_summary_v1") end-to-end proof on alt_bank
    // reading a company setting, paying & supplier bank/statutory fields, and partial
    // confirmation matching by payment_reference.
    let batch3 = ctx
        .payables
        .create_payment_batch(
            db,
            ctx.admin,
            COMPANY,
            &NewPaymentBatch {
                payment_date: date(2026, 11, 15),
                paid_from_account_id: ctx.alt_bank,
                format_key: "pipe_summary_v1".into(),
                payment_ids: vec![ctx.pay_c_id, ctx.person_pay_id],
                reference: Some("EXT-FMT-01".into()),
                description: None,
            },
        )
        .await?;
    let export = "finance.payables.payment_batch.export";
    let export_input = json!({"company_id": COMPANY, "batch_id": batch3.id});
    let shown = bank_numbers::review(db, ctx.services, ctx.admin, export, &export_input).await?;
    let lines = bank_numbers::field(&shown, "preview_lines").ok_or("missing preview lines")?;
    assert!(lines.to_string().contains("|9900112233|"), "{lines}");
    for reader in &bank_numbers::readers(db, ctx.admin).await? {
        let hidden = bank_numbers::review(db, ctx.services, reader, export, &export_input).await?;
        assert!(
            bank_numbers::field(&hidden, "preview_lines").is_none(),
            "{hidden}"
        );
        assert!(!hidden.to_string().contains("9900112233"), "{hidden}");
        assert!(bank_numbers::field(&hidden, "sha256").is_some(), "{hidden}");
    }
    ctx.payables
        .export_payment_batch(db, ctx.admin, COMPANY, batch3.id)
        .await?;
    let pipe_export = ctx
        .payables
        .read_payment_batch_export(db, ctx.viewer, COMPANY, batch3.id)
        .await?;
    let pipe_text = String::from_utf8(pipe_export.bytes)?;
    assert!(
        pipe_text.starts_with(
            "HDR|KL-GIRO|3|2026-11-15|MYR|202601000123|C1122334400|9900112233|MBBEMYKL|PAYER-MY-01|490.00\n"
        ),
        "unexpected pipe export header: {pipe_text}"
    );
    assert!(
        pipe_text.contains("|PAY-C-103|")
            && pipe_text.contains(
                "|company|201801009988|C9988776600||8001234567|CIMBMYKL|SUP-A-01|310.00\n"
            ),
        "missing company supplier bank/statutory details: {pipe_text}"
    );
    assert!(
        pipe_text.contains("|PAY-D-PERSON|")
            && pipe_text.contains("|person|||900102-14-5678|1122334455|PBBEMYKL|IND-01|180.00\n"),
        "missing person supplier national_id/bank details: {pipe_text}"
    );
    let partial_ext_confirm = ctx
        .payables
        .confirm_payment_batch(
            db,
            ctx.admin,
            COMPANY,
            batch3.id,
            &BatchConfirmationInput {
                file_name: "pipe-partial-ref.txt".into(),
                content_type: Some("text/plain".into()),
                bytes: b"REF:PAY-C-103|OK|EXT-REF-01|Settled by ref\n".to_vec(),
            },
        )
        .await?;
    assert_eq!(partial_ext_confirm.status, "exported");
    assert_eq!(partial_ext_confirm.accepted_count, Some(1));
    assert_eq!(partial_ext_confirm.rejected_count, Some(0));
    assert_eq!(partial_ext_confirm.items[0].status, "accepted");
    assert_eq!(partial_ext_confirm.items[1].status, "exported");
    assert!(matches!(
        ctx.payables
            .cancel_payment_batch(db, ctx.admin, COMPANY, batch3.id, "Already part-confirmed")
            .await,
        Err(PayablesError::PaymentBatchPartiallyConfirmed)
    ));
    assert!(ctx
        .payables
        .confirm_payment_batch(
            db,
            ctx.admin,
            COMPANY,
            batch3.id,
            &BatchConfirmationInput {
                file_name: "pipe-dup-line1.txt".into(),
                content_type: Some("text/plain".into()),
                bytes: b"1|OK|EXT-REF-DUP|\n".to_vec(),
            },
        )
        .await
        .is_err());
    let confirmed3 = ctx
        .payables
        .confirm_payment_batch(
            db,
            ctx.admin,
            COMPANY,
            batch3.id,
            &BatchConfirmationInput {
                file_name: "pipe-return.txt".into(),
                content_type: Some("text/plain".into()),
                bytes: b"2|OK|EXT-REF-77|\n".to_vec(),
            },
        )
        .await?;
    assert_eq!(confirmed3.status, "confirmed");
    assert_eq!(confirmed3.accepted_count, Some(2));
    assert_eq!(confirmed3.rejected_count, Some(0));
    println!("PASS: pluggable custom PaymentFileFormat export and confirmation succeeded");

    // 8. Archived-company refusal (writes refused, historical reads and downloads preserved).
    ctx.ledger
        .open_book(
            db,
            ctx.admin,
            3,
            &NewBook {
                currency_code: "MYR".into(),
                minor_units: 2,
            },
        )
        .await?;
    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='archived' WHERE tenant_id=1 AND id=3",
            &[],
        )
        .await?;
    assert!(matches!(
        ctx.payables
            .create_payment_batch(db, ctx.admin, 3, ctx.valid_new)
            .await,
        Err(PayablesError::CompanyArchived)
    ));
    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='archived' WHERE tenant_id=1 AND id=1",
            &[],
        )
        .await?;
    assert!(matches!(
        ctx.payables
            .cancel_payment_batch(db, ctx.admin, COMPANY, batch3.id, "Archived")
            .await,
        Err(PayablesError::CompanyArchived)
    ));
    assert_eq!(
        ctx.payables
            .get_payment_batch(db, ctx.viewer, COMPANY, ctx.batch2_id)
            .await?
            .id,
        ctx.batch2_id
    );
    assert!(!ctx
        .payables
        .read_payment_batch_export(db, ctx.viewer, COMPANY, ctx.batch2_id)
        .await?
        .bytes
        .is_empty());
    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='active' WHERE tenant_id=1 AND id=1",
            &[],
        )
        .await?;
    println!("PASS: archived company refuses batch writes while preserving historical reads and downloads");

    // 9. Evidence datasets & Auditor Pack export verification.
    let ds_names = ctx.payables.evidence_datasets();
    for expected in [
        "vendor",
        "payment_bank_account",
        "payment_batch",
        "payment_batch_item",
        "payment_batch_confirmation",
    ] {
        assert!(ds_names.contains(&expected), "missing dataset {expected}");
        let page = ctx
            .payables
            .evidence_page(db, ctx.manager, COMPANY, expected, Some(100), None)
            .await?;
        assert!(!page.rows.is_empty(), "expected rows in {expected}");
    }
    let pack_link = ctx
        .reports
        .export_auditor_pack(db, ctx.admin, COMPANY, date(2026, 11, 30))
        .await?;
    let pack = ctx
        .reports
        .read_auditor_pack(db, ctx.admin, COMPANY, &pack_link.id)
        .await?;
    let mut zip = zip::ZipArchive::new(Cursor::new(&pack.bytes))?;
    for csv_name in [
        "payables-vendor.csv",
        "payables-payment_bank_account.csv",
        "payables-payment_batch.csv",
        "payables-payment_batch_item.csv",
        "payables-payment_batch_confirmation.csv",
    ] {
        let mut entry = zip.by_name(csv_name)?;
        let mut content = String::new();
        entry.read_to_string(&mut content)?;
        assert!(content.lines().count() >= 2, "{csv_name} has data rows");
        if csv_name == "payables-vendor.csv" {
            let header = content.lines().next().unwrap_or("");
            assert!(
                header.contains(
                    "bank_account_number,bank_code,payee_id,national_id,record_kind,record_id"
                ),
                "Auditor Pack vendor CSV must place new columns before record_kind, record_id: {header}"
            );
        }
    }
    drop(zip);
    println!(
        "PASS: evidence datasets and Auditor Pack include payment batches, items and confirmations"
    );

    // 10. Prepare draft & exported batches and verify PageService renders.
    let bill_e = post_supplier_bill(
        db,
        ctx.payables,
        ctx.manager,
        ctx.admin,
        ctx.vendor_b,
        ctx.expense,
        ctx.units,
        "INV-B-205",
        "640.00",
    )
    .await?;
    let bill_f = post_supplier_bill(
        db,
        ctx.payables,
        ctx.manager,
        ctx.admin,
        ctx.vendor_a,
        ctx.expense,
        ctx.units,
        "INV-A-106",
        "890.00",
    )
    .await?;
    let bill_g = post_supplier_bill(
        db,
        ctx.payables,
        ctx.manager,
        ctx.admin,
        ctx.vendor_a,
        ctx.expense,
        ctx.units,
        "INV-A-107",
        "515.00",
    )
    .await?;
    let (_req_e, pay_e) = submit_and_approve_payment(
        db,
        ctx.payables,
        ctx.manager,
        ctx.admin,
        ctx.vendor_b,
        bill_e.id,
        ctx.cash,
        ctx.units,
        "640.00",
        "PAY-E-205",
    )
    .await?;
    let (_req_f, pay_f) = submit_and_approve_payment(
        db,
        ctx.payables,
        ctx.manager,
        ctx.admin,
        ctx.vendor_a,
        bill_f.id,
        ctx.cash,
        ctx.units,
        "890.00",
        "PAY-F-106",
    )
    .await?;
    let (_req_g, _pay_g) = submit_and_approve_payment(
        db,
        ctx.payables,
        ctx.manager,
        ctx.admin,
        ctx.vendor_a,
        bill_g.id,
        ctx.cash,
        ctx.units,
        "515.00",
        "PAY-G-107",
    )
    .await?;
    let draft_batch = ctx
        .payables
        .create_payment_batch(
            db,
            ctx.admin,
            COMPANY,
            &NewPaymentBatch {
                payment_date: date(2026, 11, 20),
                paid_from_account_id: ctx.cash,
                format_key: GENERIC_CSV_FORMAT.into(),
                payment_ids: vec![pay_e.id],
                reference: Some("RUN-NOV-03".into()),
                description: Some("Draft payment batch awaiting file export".into()),
            },
        )
        .await?;
    let exported_batch = ctx
        .payables
        .create_payment_batch(
            db,
            ctx.admin,
            COMPANY,
            &NewPaymentBatch {
                payment_date: date(2026, 11, 21),
                paid_from_account_id: ctx.cash,
                format_key: GENERIC_CSV_FORMAT.into(),
                payment_ids: vec![pay_f.id],
                reference: Some("RUN-NOV-04".into()),
                description: Some("Exported batch awaiting bank confirmation".into()),
            },
        )
        .await?;
    ctx.payables
        .export_payment_batch(db, ctx.admin, COMPANY, exported_batch.id)
        .await?;

    let page_list = ctx
        .payables
        .page_payment_batches(db, ctx.viewer, COMPANY, &PaymentBatchPageQuery::default())
        .await?;
    assert_eq!(page_list.total, 5);

    let pages = ctx
        .services
        .get::<PageService<Scope, Error>>("finance/payables.pages")?;
    let empty_path = HashMap::new();
    let batches_query = HashMap::from([("tab".into(), "batches".into())]);
    let admin_batches_html = pages
        .0
        .render(PageRequest {
            db,
            operation: "payments",
            scope: Some(ctx.admin),
            path: &empty_path,
            query: &batches_query,
            body: &[],
            framed: false,
        })
        .await?
        .html;
    assert!(admin_batches_html.contains("payables-payment-batches-table"));
    assert!(admin_batches_html.contains("id=\"payables-payment-batches-new\""));
    assert!(admin_batches_html.contains("Standard CSV"));
    assert!(!admin_batches_html.contains("No payment batches yet"));
    assert!(!admin_batches_html.contains("missing-icon"));

    let viewer_batches_html = pages
        .0
        .render(PageRequest {
            db,
            operation: "payments",
            scope: Some(ctx.viewer),
            path: &empty_path,
            query: &batches_query,
            body: &[],
            framed: false,
        })
        .await?
        .html;
    assert!(viewer_batches_html.contains("payables-payment-batches-table"));
    assert!(!viewer_batches_html.contains("id=\"payables-payment-batches-new\""));

    let detail_html = pages
        .0
        .render(PageRequest {
            db,
            operation: "payment_batch",
            scope: Some(ctx.admin),
            path: &HashMap::from([("id".into(), exported_batch.id.to_string())]),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .html;
    assert!(detail_html.contains("Import bank confirmation"));
    assert!(!detail_html.contains("missing-icon"));

    let setup_html = pages
        .0
        .render(PageRequest {
            db,
            operation: "setup",
            scope: Some(ctx.admin),
            path: &empty_path,
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .html;
    assert!(setup_html.contains("Paying bank accounts"));
    assert!(setup_html.contains("9900112233"));

    let vendors_html = pages
        .0
        .render(PageRequest {
            db,
            operation: "vendors",
            scope: Some(ctx.admin),
            path: &empty_path,
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .html;
    assert!(vendors_html.contains("8001234567"));
    assert!(vendors_html.contains("900102-14-5678"));
    println!(
        "PASS: Payables payment batch, setup and supplier pages render cleanly for writer and reader"
    );
    Ok((draft_batch.id, exported_batch.id))
}
