//! NP4 running-app proof on a disposable database, never a product seed.
//! `cargo run -p bilibi-finance-walkthrough-fixture --bin bills-ui` creates
//! bills through Payables and serves the real app. `hold <order-line-id>`
//! adds a bill against a real event-fed Supply Chain line when mounted;
//! `post <bill-id>` records another match for the two-session stale review.
use bilibi_authz::grants::Grants;
use bilibi_database::Error;
use bilibi_finance_attachments::{Attachments, NewFile};
use bilibi_finance_ledger::Money;
use bilibi_finance_payables::{
    DocumentLineInput, DocumentPageQuery, NewDocument, Payables, Settings, SettingsInput,
    VendorInput, DOCUMENT_SOURCE,
};
use bilibi_finance_walkthrough_fixture::{
    attachments::configure_storage, install, sign_in, COMPANY,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::civil::date;
use std::collections::HashMap;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_attachments_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

#[tokio::main]
async fn main() -> Outcome<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://localhost:4316".into());
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    let services = &app.services;
    let installed = install(db, services).await?;
    // Only identity fixtures use SQL; all Finance records below use facades.
    db.get().await?.batch_execute(
        "INSERT INTO persons(id,tenant_id,code,name,kind,email) VALUES(4,1,'person_4','Alex Admin','human','admin@example.test'),(5,1,'person_5','Lee Viewer','human','viewer@example.test') ON CONFLICT DO NOTHING;
         INSERT INTO person_affiliations(id,tenant_id,person_id,organisation_id,title,work_email) VALUES(3,1,4,1,'Reviewer','admin@example.test'),(4,1,5,1,'Reader','viewer@example.test') ON CONFLICT DO NOTHING;
         UPDATE users SET person_id=4 WHERE tenant_id=1 AND id=4 AND person_id IS NULL; INSERT INTO user_desks(tenant_id,user_id,company_id) SELECT tenant_id,id,1 FROM users WHERE tenant_id=1 AND id=4 ON CONFLICT DO NOTHING;
         UPDATE users SET person_id=5 WHERE tenant_id=1 AND id=2 AND person_id IS NULL; INSERT INTO user_desks(tenant_id,user_id,company_id) SELECT tenant_id,id,1 FROM users WHERE tenant_id=1 AND id=2 ON CONFLICT DO NOTHING;
         SELECT setval(pg_get_serial_sequence('persons','id'),(SELECT max(id) FROM persons));
         SELECT setval(pg_get_serial_sequence('person_affiliations','id'),(SELECT max(id) FROM person_affiliations))"
    ).await?;
    let manager = sign_in(db, services, 1, 1).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let grants = services.get::<Grants>("base/authz.grants")?;
    grants
        .set_direct(
            db,
            &admin,
            2,
            "finance.payables.view",
            Some(bilibi_authz::grants::Direct::Allow(
                bilibi_authz::Reach::All,
            )),
        )
        .await?;
    grants
        .set_system(
            db,
            &admin,
            "domain-events",
            "events.delivery.deliver",
            Some(true),
        )
        .await?;
    let p = services.get::<Payables>(bilibi_finance_payables::SERVICE)?;
    let units = installed.book.minor_units;
    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .map(|a| a.id)
            .ok_or(Error::NotFound)
    };
    p.put_settings(
        db,
        &manager,
        COMPANY,
        &SettingsInput {
            settings: Settings {
                payable_account_id: account("2000")?,
                quantity_tolerance: None,
                price_tolerance: None,
                realized_fx_gain_account_id: None,
                realized_fx_loss_account_id: None,
                supplier_advance_account_id: None,
            },
            reason: None,
        },
    )
    .await?;
    let vendor = bilibi_finance_walkthrough_fixture::vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "np4-party",
        "North Paper",
    )
    .await?;
    let vendor_record = p.get_vendor(db, &manager, COMPANY, vendor).await?;
    if vendor_record.payment_terms_days != 30 {
        p.update_vendor(
            db,
            &manager,
            COMPANY,
            vendor,
            &VendorInput {
                payment_terms_days: 30,
                payable_account_id: vendor_record.payable_account_id,
                expense_account_id: vendor_record.expense_account_id,
                tax_code_id: vendor_record.tax_code_id,
                active: vendor_record.active,
                bank_account_number: vendor_record.bank_account_number,
                bank_code: vendor_record.bank_code,
                payee_id: vendor_record.payee_id,
                national_id: vendor_record.national_id,
                ..Default::default()
            },
        )
        .await?;
    }
    let draft = |number: &str, amount: &str, order: Option<i64>| -> Outcome<NewDocument> {
        Ok(NewDocument {
            vendor_id: Some(vendor),
            party_document_number: Some(number.into()),
            document_date: date(2026, 10, 17),
            due_date: Some(date(2026, 11, 16)),
            currency_code: None,
            exchange_rate: None,
            description: Some("Source documents and independent review".into()),
            lines: vec![DocumentLineInput {
                tariff_code: None,
                description: "Paper supplies".into(),
                account_id: account("5000")?,
                amount: Money::parse(amount, units)?,
                tax_code_id: None,
                external_order_line_id: order.is_none().then(|| "PO-REF-17".into()),
                order_line_id: order,
                quantity: order.map(|_| rust_decimal::Decimal::from(9)),

                dimensions: Vec::new(),
            }],
            tax_lines: None,
        })
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("hold") => {
            let line = args.get(1).ok_or(Error::Invalid)?.parse()?;
            let d = p
                .create_bill(
                    db,
                    &manager,
                    COMPANY,
                    &draft(&format!("NP4-MATCH-{line}"), "99", Some(line))?,
                )
                .await?;
            p.approve_document(db, &admin, COMPANY, d.id).await?;
            let held = p.post_document(db, &manager, COMPANY, d.id).await?;
            println!(
                "order-linked bill {}: {} {:?}",
                held.id, held.status, held.match_status
            );
            return Ok(());
        }
        Some("post") => {
            let id = args.get(1).ok_or(Error::Invalid)?.parse()?;
            let d = p.post_document(db, &manager, COMPANY, id).await?;
            println!(
                "bill {}: {} {:?}; last match {:?}",
                d.id,
                d.status,
                d.match_status,
                d.match_events.last()
            );
            return Ok(());
        }
        Some("deny") | Some("restore") => {
            let key = args.get(1).ok_or(Error::Invalid)?;
            grants
                .set_direct(
                    db,
                    &admin,
                    1,
                    key,
                    (args[0] == "deny").then_some(bilibi_authz::grants::Direct::Deny),
                )
                .await?;
            println!("{} {key}", args[0]);
            return Ok(());
        }
        None => (),
        _ => return Err(Error::Invalid.into()),
    }
    let root = std::env::temp_dir().join("bilibi-np4-source-documents");
    std::fs::create_dir_all(&root)?;
    std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    configure_storage(db, services, &admin, root.to_str().ok_or(Error::Invalid)?).await?;
    let existing = p
        .page_documents(db, &manager, COMPANY, &DocumentPageQuery::default())
        .await?;
    if existing.total == 0 {
        let attachments = services.get::<Attachments>(bilibi_finance_attachments::SERVICE)?;
        for n in 1..=30 {
            let number = if n == 1 {
                "NP4-MiXeD%_\\-17".into()
            } else {
                format!("NP4-{n:03}")
            };
            let d = p
                .create_bill(db, &manager, COMPANY, &draft(&number, "72.50", None)?)
                .await?;
            if n == 1 {
                attachments
                    .attach(
                        db,
                        &manager,
                        COMPANY,
                        DOCUMENT_SOURCE,
                        d.id,
                        &NewFile {
                            file_name: "party-invoice.txt".into(),
                            content: b"Source invoice NP4: supplies 72.50".to_vec(),
                            content_type: Some("text/plain".into()),
                        },
                    )
                    .await?;
            }
            // Approving posts in the same press when the approver may post.
            if n % 7 == 0 {
                p.void_document(db, &admin, COMPANY, d.id, "Duplicate party document")
                    .await?;
            } else if n % 3 == 0 {
                bilibi_finance_walkthrough_fixture::payables::approve_then_post(
                    db, &p, &admin, &manager, COMPANY, d.id,
                )
                .await?;
            }
            println!("bill {} ({number})", d.id);
        }
        let posted_bills = p
            .page_documents(
                db,
                &manager,
                COMPANY,
                &DocumentPageQuery {
                    status: Some("posted".into()),
                    ..DocumentPageQuery::default()
                },
            )
            .await?
            .documents;
        let bill = &posted_bills[0];
        let other = &posted_bills[1];
        let unpaid = &posted_bills[2];
        // The first payment belongs to the second request. Using a payment
        // ID as a request ID would open the rejection instead.
        let mut payment = bilibi_finance_walkthrough_fixture::payments::request(
            vendor,
            bill.id,
            account("1000")?,
            Money::parse("25", units)?,
            date(2026, 10, 20),
        );
        payment
            .allocations
            .push(bilibi_finance_payables::AllocationInput {
                document_id: other.id,
                amount: Money::parse("11", units)?,
            });
        payment.reference = Some("North Paper transfer".into());
        let rejected = p.submit_payment(db, &manager, COMPANY, &payment).await?;
        p.reject_payment(db, &admin, COMPANY, rejected.id, "Wrong date")
            .await?;
        payment.payment_date = date(2026, 10, 21);
        let request = p.submit_payment(db, &manager, COMPANY, &payment).await?;
        let paid = p.approve_payment(db, &admin, COMPANY, request.id).await?;
        assert_ne!(paid.id, request.id);
        assert_ne!(paid.payment_number, request.request_number);
        // A second payment on just the first bill is later reversed.
        payment.allocations.truncate(1);
        payment.allocations[0].amount = Money::parse("7", units)?;
        let second = p.submit_payment(db, &manager, COMPANY, &payment).await?;
        let reversed = p.approve_payment(db, &admin, COMPANY, second.id).await?;
        p.reverse_payment(db, &manager, COMPANY, reversed.id, date(2026, 10, 22), None)
            .await?;
        let pages = services.get::<PageService<Scope, Error>>("finance/payables.pages")?;
        let ledger = services.get::<PageService<Scope, Error>>("finance/ledger.pages")?;
        let path = |id: String| HashMap::from([("id".into(), id)]);
        let query = HashMap::new();
        let bill_html = page_html(
            db,
            &pages,
            "bill",
            &manager,
            &path(bill.id.to_string()),
            &query,
        )
        .await?;
        assert!(bill_html.contains(&format!("PAY #{}", paid.payment_number)));
        assert!(bill_html.contains(&format!(
            "href=\"/finance/payables/payments/{}\"",
            request.id
        )));
        let first_row = format!("payables-bill-payment-{}", paid.id);
        let next_row = format!("payables-bill-payment-{}", reversed.id);
        let (_, history) = bill_html.split_once(&first_row).ok_or(Error::NotFound)?;
        let (first, next) = history.split_once(&next_row).ok_or(Error::NotFound)?;
        assert!(first.contains("25.00") && first.contains("Posted"));
        assert!(next.contains("7.00") && next.contains("Reversed"));
        let other_html = page_html(
            db,
            &pages,
            "bill",
            &manager,
            &path(other.id.to_string()),
            &query,
        )
        .await?;
        assert!(other_html.contains(&first_row) && other_html.contains("11.00"));
        assert!(!other_html.contains(&next_row));
        let empty = page_html(
            db,
            &pages,
            "bill",
            &manager,
            &path(unpaid.id.to_string()),
            &query,
        )
        .await?;
        assert!(empty.contains("No payments yet."));
        let past = page_html(
            db,
            &pages,
            "bill",
            &manager,
            &path(bill.id.to_string()),
            &HashMap::from([("as_of".into(), "2026-10-20".into())]),
        )
        .await?;
        assert!(past.contains("payables-bill-lines-table"));
        assert!(!past.contains("payables-bill-payment-"));
        let journal = page_html(
            db,
            &ledger,
            "journal",
            &manager,
            &path(format!("entry-{}", paid.entry_id)),
            &query,
        )
        .await?;
        let posted = format!("posted-{}", paid.id);
        assert!(journal.contains(&format!("href=\"/finance/payables/payments/{posted}\"")));
        for key in [request.id.to_string(), posted] {
            let html = page_html(db, &pages, "payment", &manager, &path(key), &query).await?;
            assert!(html.contains(&format!("Payment #{}", paid.payment_number)));
            assert!(html.contains(&format!("journals/entry-{}", paid.entry_id)));
        }
        println!(
            "Bill {} and journal {} open payment {} on request {}",
            bill.id, paid.entry_id, paid.id, request.id
        );
        let note = p
            .create_debit_note(
                db,
                &manager,
                COMPANY,
                bill.id,
                &draft("NP4-NOTE", "12.50", None)?,
            )
            .await?;
        println!("debit note {} corrects {}", note.id, bill.id);
    }

    // Regression evidence uses the public facade, with independently chosen
    // party number / wildcard inputs that the old internal-number search misses.
    for search in ["mixed", "%_\\", "NP4-MiXeD%_\\-17"] {
        let page = p
            .page_documents(
                db,
                &manager,
                COMPANY,
                &DocumentPageQuery {
                    search: search.into(),
                    ..DocumentPageQuery::default()
                },
            )
            .await?;
        assert_eq!(
            page.total, 1,
            "literal, case-insensitive party number search"
        );
        assert_eq!(
            page.documents[0].party_document_number.as_deref(),
            Some("NP4-MiXeD%_\\-17")
        );
        println!("literal party-number search {search:?}: exactly its one document");
    }
    let page = p
        .page_documents(
            db,
            &manager,
            COMPANY,
            &DocumentPageQuery {
                search: "NP4-0".into(),
                page: i64::MAX,
                ..DocumentPageQuery::default()
            },
        )
        .await?;
    assert_eq!(page.page, 2);
    assert_eq!(page.documents.len(), 4);
    assert_eq!(
        page.documents
            .last()
            .unwrap()
            .party_document_number
            .as_deref(),
        Some("NP4-002")
    );
    let page = p
        .page_documents(
            db,
            &manager,
            COMPANY,
            &DocumentPageQuery {
                search: "z".repeat(255),
                page: 999,
                ..DocumentPageQuery::default()
            },
        )
        .await?;
    assert_eq!((page.page, page.total, page.documents.len()), (1, 0, 0));
    println!(
        "out-of-range pages: last nonempty page 2 (4 rows, ending NP4-002); empty page 1; 255-character search accepted"
    );

    // Run actual mounted page states against the real database before serving.
    let pages = services.get::<PageService<Scope, Error>>("finance/payables.pages")?;
    let path = HashMap::from([("id".into(), "1".into())]);
    let query = HashMap::new();
    let viewer = sign_in(db, services, 1, 2).await?;
    let request = PageRequest {
        db,
        operation: "bill",
        scope: Some(&viewer),
        path: &path,
        query: &query,
        body: &[],
        framed: false,
    };
    let html = pages.0.render(request).await?.html;
    assert!(html.contains("payables-bill-lines-table"));
    assert!(!html.contains("id=\"payables-bill-approve\""));
    let request = PageRequest {
        db,
        operation: "bill",
        scope: Some(&viewer),
        path: &path,
        query: &query,
        body: &[],
        framed: false,
    };
    let mut state = pages.0.mount(request).await?.ok_or(Error::Internal)?;
    let before = p.get_document(db, &manager, COMPANY, 1).await?.status;
    state
        .update(LiveRequest {
            db,
            scope: &viewer,
            credential: "",
            input: LiveInput::Refresh,
        })
        .await?;
    let event = serde_json::json!({"type":"approve"});
    let body = state
        .update(LiveRequest {
            db,
            scope: &viewer,
            credential: "",
            input: LiveInput::Event(&event),
        })
        .await?;
    assert!(body
        .html
        .contains("You do not have permission to approve documents."));
    let body = state
        .update(LiveRequest {
            db,
            scope: &viewer,
            credential: "",
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(body
        .html
        .contains("You do not have permission to approve documents."));
    let expired_success = serde_json::json!({"type":"clear-flash", "key":"success"});
    let body = state
        .update(LiveRequest {
            db,
            scope: &viewer,
            credential: "",
            input: LiveInput::Event(&expired_success),
        })
        .await?;
    assert!(body
        .html
        .contains("You do not have permission to approve documents."));
    let dismiss = serde_json::json!({"type":"clear-flash", "key":"error"});
    let body = state
        .update(LiveRequest {
            db,
            scope: &viewer,
            credential: "",
            input: LiveInput::Event(&dismiss),
        })
        .await?;
    assert!(!body
        .html
        .contains("You do not have permission to approve documents."));
    assert_eq!(
        p.get_document(db, &manager, COMPANY, 1).await?.status,
        before
    );
    println!("read-only page: controls absent; forged approval refused; bill unchanged");
    println!(
        "refusal survives refresh and an old success dismissal; matching error dismissal succeeds"
    );
    // NP5: the pages that record, pay, age and set up mount and render for the
    // people who may use them, and keep their controls from a reader.
    for (operation, marker) in [
        ("bills", "id=\"payables-bills-new\""),
        ("payments", "payables-payments-table"),
        ("payment_new", "id=\"payables-pay-form\""),
        ("aged", "payables-aged-parties"),
        ("setup", "id=\"payables-tax-add\""),
    ] {
        assert!(
            page_html(db, &pages, operation, &manager, &path, &query)
                .await?
                .contains(marker),
            "{operation} renders {marker} for the recorder"
        );
    }
    for (operation, marker) in [
        ("bills", "id=\"payables-bills-new\""),
        ("setup", "id=\"payables-tax-add\""),
        ("payments", "id=\"payables-payments-new\""),
    ] {
        assert!(
            !page_html(db, &pages, operation, &viewer, &path, &query)
                .await?
                .contains(marker),
            "{operation} hides {marker} from a reader"
        );
    }
    println!(
        "recording pages: the recorder gets the bill, payment and setup forms; a reader gets none of their controls"
    );
    if existing.total == 0 {
        let mut bills = pages
            .0
            .mount(PageRequest {
                db,
                operation: "bills",
                scope: Some(&manager),
                path: &query,
                query: &query,
                body: &[],
                framed: false,
            })
            .await?
            .ok_or(Error::Internal)?;
        let credential = bilibi_finance_walkthrough_fixture::session_token(&manager);
        let send = async |db: &mut bilibi_database::Db,
                          bills: &mut Box<dyn bilibi_ui::page::LiveState<Scope, Error>>,
                          input: LiveInput<'_>| {
            bills
                .update(LiveRequest {
                    db,
                    scope: &manager,
                    credential: &credential,
                    input,
                })
                .await
        };
        send(db, &mut bills, LiveInput::Refresh).await?;
        let opened = send(
            db,
            &mut bills,
            LiveInput::Event(&serde_json::json!({"type":"show_record"})),
        )
        .await?;
        assert!(!opened
            .html
            .contains("Leave empty to use the payment terms set for the supplier."));
        let picked = send(
            db,
            &mut bills,
            LiveInput::Event(&serde_json::json!({
                "type":"edit",
                "bill[vendor]":vendor.to_string(),
                "bill[date]":"2026-12-20",
                "bill[due]":""
            })),
        )
        .await?;
        assert!(picked
            .html
            .contains("name=\"bill[due]\" value=\"2027-01-19\""));
        let moved = send(
            db,
            &mut bills,
            LiveInput::Event(&serde_json::json!({
                "type":"edit",
                "bill[vendor]":vendor.to_string(),
                "bill[date]":"2026-12-01",
                "bill[due]":"2027-01-19"
            })),
        )
        .await?;
        assert!(moved
            .html
            .contains("name=\"bill[due]\" value=\"2026-12-31\""));
        let custom = send(
            db,
            &mut bills,
            LiveInput::Event(&serde_json::json!({
                "type":"edit",
                "bill[vendor]":vendor.to_string(),
                "bill[date]":"2026-12-01",
                "bill[due]":"2027-01-10"
            })),
        )
        .await?;
        assert!(custom
            .html
            .contains("name=\"bill[due]\" value=\"2027-01-10\""));
        let kept = send(
            db,
            &mut bills,
            LiveInput::Event(&serde_json::json!({
                "type":"edit",
                "bill[vendor]":vendor.to_string(),
                "bill[date]":"2026-12-05",
                "bill[due]":"2027-01-10"
            })),
        )
        .await?;
        assert!(kept
            .html
            .contains("name=\"bill[due]\" value=\"2027-01-10\""));
        let cleared = send(
            db,
            &mut bills,
            LiveInput::Event(&serde_json::json!({
                "type":"edit",
                "bill[vendor]":vendor.to_string(),
                "bill[date]":"2026-12-05",
                "bill[due]":""
            })),
        )
        .await?;
        assert!(cleared.html.contains("name=\"bill[due]\" value=\"\""));
        let refilled = send(
            db,
            &mut bills,
            LiveInput::Event(&serde_json::json!({
                "type":"edit",
                "bill[vendor]":vendor.to_string(),
                "bill[date]":"2026-10-01",
                "bill[due]":""
            })),
        )
        .await?;
        assert!(refilled
            .html
            .contains("name=\"bill[due]\" value=\"2026-10-31\""));
        let mut next = 0;
        let bytes = b"%PDF-1.4\nSupplier invoice\n%%EOF";
        let uploads = bills.uploads().ok_or(Error::Internal)?;
        let registered = uploads
            .register(
                "invoice_file",
                vec![bilibi_ui::ClientEntry {
                    client_ref: "invoice".into(),
                    name: "Paper invoice.pdf".into(),
                    size: bytes.len() as u64,
                    content_type: "application/pdf".into(),
                }],
                &mut next,
            )
            .ok_or(Error::Internal)?;
        let [bilibi_ui::Registration::Accepted { id, .. }] = registered.as_slice() else {
            return Err(Error::Invalid.into());
        };
        let upload_id = *id;
        let mut save = serde_json::json!({
            "type":"save","bill[vendor]":vendor.to_string(),"bill[number]":"Paper-42",
            "bill[date]":"2026-10-17","bill[due]":"2026-10-31",
            "bill[line_1_description]":"Paper supplies",
            "bill[line_1_account]":account("5000")?.to_string(),"bill[line_1_amount]":"1,234.56"
        });
        let pending = send(db, &mut bills, LiveInput::Event(&save)).await?;
        assert!(pending.redirect.is_none() && pending.html.contains("finish uploading"));
        assert!(pending
            .html
            .contains("name=\"bill[due]\" value=\"2026-11-16\""));
        save["bill[due]"] = "2026-11-16".into();
        bills
            .uploads()
            .ok_or(Error::Internal)?
            .append(
                upload_id,
                0,
                bytes,
                &bilibi_ui::UploadBudget::default(),
                1024,
            )
            .map_err(|_| Error::Invalid)?;
        save["bill[line_1_amount]"] = "invalid".into();
        let refused = send(db, &mut bills, LiveInput::Event(&save)).await?;
        assert!(refused.redirect.is_none() && refused.html.contains("Paper invoice.pdf"));
        assert!(refused.html.contains("data-hook=\"UploadPreview\""));
        save["bill[line_1_amount]"] = "1,234.56".into();
        let saved = send(db, &mut bills, LiveInput::Event(&save)).await?;
        let id = saved
            .redirect
            .as_deref()
            .and_then(|url| url.rsplit('/').next())
            .ok_or("draft was not saved")?
            .parse()?;
        let saved_doc = p.get_document(db, &manager, COMPANY, id).await?;
        assert_eq!(saved_doc.status, "draft");
        assert_eq!(saved_doc.due_date, date(2026, 11, 16));
        let mut correcting = pages
            .0
            .mount(PageRequest {
                db,
                operation: "bills",
                scope: Some(&manager),
                path: &query,
                query: &HashMap::from([("correct".into(), id.to_string())]),
                body: &[],
                framed: false,
            })
            .await?
            .ok_or(Error::Internal)?;
        send(db, &mut correcting, LiveInput::Refresh).await?;
        let shifted = send(
            db,
            &mut correcting,
            LiveInput::Event(&serde_json::json!({
                "type":"edit",
                "bill[vendor]":vendor.to_string(),
                "bill[date]":"2026-10-10",
                "bill[due]":"2026-11-16"
            })),
        )
        .await?;
        assert!(shifted
            .html
            .contains("name=\"bill[due]\" value=\"2026-11-09\""));
        let mut custom_draft = draft("Paper-custom-due", "50.00", None)?;
        custom_draft.due_date = Some(date(2026, 10, 25));
        let custom_saved = p.create_bill(db, &manager, COMPANY, &custom_draft).await?;
        let mut correcting_custom = pages
            .0
            .mount(PageRequest {
                db,
                operation: "bills",
                scope: Some(&manager),
                path: &query,
                query: &HashMap::from([("correct".into(), custom_saved.id.to_string())]),
                body: &[],
                framed: false,
            })
            .await?
            .ok_or(Error::Internal)?;
        send(db, &mut correcting_custom, LiveInput::Refresh).await?;
        let custom_kept = send(
            db,
            &mut correcting_custom,
            LiveInput::Event(&serde_json::json!({
                "type":"edit",
                "bill[vendor]":vendor.to_string(),
                "bill[date]":"2026-10-10",
                "bill[due]":"2026-10-25"
            })),
        )
        .await?;
        assert!(custom_kept
            .html
            .contains("name=\"bill[due]\" value=\"2026-10-25\""));
        println!("Bill due date: follows invoice date on new and corrected drafts, and preserves a typed due date.");
        let files = services.get::<Attachments>(bilibi_finance_attachments::SERVICE)?;
        let linked = files
            .list_attachments(db, &manager, COMPANY, DOCUMENT_SOURCE, id)
            .await?;
        assert_eq!(linked.len(), 1);
        assert_eq!(
            files
                .read_attachment(db, &manager, COMPANY, linked[0].id)
                .await?
                .bytes,
            bytes
        );
        assert!(bills.uploads().is_none());
        println!("New bill: unfinished upload prevented save, refused amount kept the file and its preview, corrected draft retained the exact invoice.");
    }
    println!(
        "Fixture accounts: manager@example.test (recorder), admin@example.test (independent reviewer), viewer@example.test (read only); the walkthrough fixture's password applies"
    );
    // The real queue executor delivers mounted Supply Chain events into
    // Payables' own copy; the fixture never writes order or receipt facts.
    let executor =
        bilibi_queue::Executor::from_services(services, &pool, bilibi_queue::Config::default())?;
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(executor.run(shutdown));
    let listener = tokio::net::TcpListener::bind(
        std::env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:4316".into()),
    )
    .await?;
    println!("Bills UI listening at {origin}");
    let served = axum::serve(listener, bilibi_web::staff_router(app)).await;
    let _ = stop.send(true);
    let _ = worker.await;
    served?;
    Ok(())
}

/// One page's first render for a signed-in person (NP5).
async fn page_html(
    db: &mut bilibi_database::Db,
    pages: &PageService<Scope, Error>,
    operation: &'static str,
    scope: &Scope,
    path: &HashMap<String, String>,
    query: &HashMap<String, String>,
) -> Result<String, Error> {
    Ok(pages
        .0
        .render(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path,
            query,
            body: &[],
            framed: false,
        })
        .await?
        .html)
}
