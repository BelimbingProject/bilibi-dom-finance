//! Linked-vendor proof on a disposable PostgreSQL database.
//! VENDORS_UI=1 keeps the composed app running for browser verification.
use bilibi_database::Error;
use bilibi_finance_ledger::{Ledger, Money};
use bilibi_finance_payables::{
    AgingQuery, AllocationInput, DocumentLineInput, NewDocument, NewPayment, Payables,
    PayablesError, Settings, SettingsInput, VendorBankDetails, VendorInput,
};
use bilibi_finance_walkthrough_fixture::{install, sign_in, vendors::vendor};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::civil::date;
use std::collections::HashMap;

// Linked into this binary only: a binary that verifies the composition refuses
// an Extensions descriptor of no mounted module crate.
#[path = "../embeds.rs"]
mod embeds;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();

fn refused<T: std::fmt::Debug>(r: Result<T, PayablesError>, field: &str, text: &str) {
    match r {
        Err(
            PayablesError::Invalid(e)
            | PayablesError::Ledger(bilibi_finance_ledger::LedgerError::Invalid(e)),
        ) => assert!(
            e.iter()
                .any(|e| e.field == field && e.message.contains(text)),
            "{e:?}"
        ),
        other => panic!("unexpected refusal: {other:?}"),
    }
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://localhost:3198".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    bilibi_finance_walkthrough_fixture::without_step_up(&app.services)?;
    if std::env::args().nth(1).as_deref() == Some("serve") {
        println!("Vendor browser fixture at {origin} (existing proof database)");
        axum::serve(
            tokio::net::TcpListener::bind(std::env::var("BIND_ADDR")?).await?,
            bilibi_web::staff_router(app),
        )
        .await?;
        return Ok(());
    }
    let services = &app.services;
    let installed = install(db, services).await?;
    let manager = sign_in(db, services, 1, 1).await?;
    let reviewer = sign_in(db, services, 1, 4).await?;
    let other = sign_in(db, services, 2, 5).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let p = services.get::<Payables>(bilibi_finance_payables::SERVICE)?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let id = vendor(db, services, &manager, 1, "VEN-A", "Vendor company").await?;
    let v = p.get_vendor(db, &manager, 1, id).await?;
    assert_eq!(v.record_kind, "company");
    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .map(|a| a.id)
            .ok_or(Error::NotFound)
    };
    let payable = account("2000")?;
    let vendor_control = ledger
        .create_account(
            db,
            &manager,
            1,
            &bilibi_finance_ledger::NewAccount::new(
                "2199",
                "Vendor control",
                bilibi_finance_ledger::AccountType::Liability,
            ),
        )
        .await?;
    let ar = services
        .get::<bilibi_finance_receivables::Receivables>(bilibi_finance_receivables::SERVICE)?;
    let customer = ar
        .create_customer(
            db,
            &manager,
            1,
            &serde_json::json!({"record_kind":"company","record_id":v.party.id}),
        )
        .await?;
    assert_eq!(Some(customer.party.id), Some(v.party.id));

    let expense = account("5000")?;
    let bank = account("1000")?;
    p.put_settings(
        db,
        &manager,
        1,
        &SettingsInput {
            settings: Settings {
                payable_account_id: payable,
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
    bilibi_finance_walkthrough_fixture::vendors::prove_page(db, services, &manager, 1).await?;
    let before_book = p
        .create_vendor(
            db,
            &manager,
            2,
            &VendorInput {
                record_kind: Some("company".into()),
                record_id: Some(v.party.id),
                new_company: None,
                new_person: None,
                payment_terms_days: 7,
                payable_account_id: None,
                expense_account_id: None,
                tax_code_id: None,
                active: true,
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(
        p.get_vendor(db, &manager, 2, before_book.id)
            .await?
            .payment_terms_days,
        7
    );
    refused(
        p.get_vendor(db, &manager, 1, before_book.id).await,
        "vendor_id",
        "this company",
    );
    let input = VendorInput {
        record_kind: Some("company".into()),
        record_id: Some(v.party.id),
        new_company: None,
        new_person: None,
        payment_terms_days: 30,
        payable_account_id: Some(vendor_control.id),
        expense_account_id: Some(expense),
        tax_code_id: None,
        active: true,
        ..Default::default()
    };
    p.update_vendor(db, &manager, 1, id, &input).await?;
    let mut inactive = input.clone();
    inactive.active = false;
    p.update_vendor(db, &manager, 1, id, &inactive).await?;

    refused(
        p.create_vendor(db, &manager, 1, &input).await,
        "record_id",
        "already a supplier",
    );
    let mut invalid = input.clone();

    invalid.record_id = Some(1);
    refused(
        p.create_vendor(db, &manager, 1, &invalid).await,
        "record_id",
        "itself",
    );
    invalid.record_id = Some(100);
    refused(
        p.create_vendor(db, &manager, 1, &invalid).await,
        "record_id",
        "",
    );
    invalid.record_id = Some(999999);
    refused(
        p.create_vendor(db, &manager, 1, &invalid).await,
        "record_id",
        "",
    );
    invalid = input.clone();
    invalid.payable_account_id = Some(expense);
    refused(
        p.update_vendor(db, &manager, 1, id, &invalid).await,
        "payable_account_id",
        "",
    );
    assert!(p.create_vendor(db, &viewer, 1, &input).await.is_err());
    assert!(p.get_vendor(db, &other, 1, id).await.is_err());
    let money = |s: &str| Money::parse(s, installed.book.minor_units).expect("proof money");
    let draft = |number: &str| NewDocument {
        vendor_id: Some(id),
        party_document_number: Some(number.into()),
        document_date: date(2026, 10, 10),
        due_date: None,
        currency_code: None,
        exchange_rate: None,
        description: None,
        lines: vec![DocumentLineInput {
            tariff_code: None,
            description: "Supplies".into(),
            account_id: expense,
            amount: money("100"),
            tax_code_id: None,
            external_order_line_id: None,
            order_line_id: None,
            quantity: None,

            dimensions: Vec::new(),
        }],
        tax_lines: None,
    };
    refused(
        p.create_bill(db, &manager, 1, &draft("INACTIVE-VENDOR"))
            .await,
        "vendor_id",
        "inactive vendor",
    );
    p.update_vendor(db, &manager, 1, id, &input).await?;
    let mut unlinked = draft("MISSING");
    unlinked.vendor_id = None;
    refused(
        p.create_bill(db, &manager, 1, &unlinked).await,
        "vendor_id",
        "required",
    );
    for status in ["pending", "suspended", "archived"] {
        // Identity fixture states, including a previously active company
        // becoming unavailable between the vendor being added and a bill.
        db.get()
            .await?
            .execute(
                "UPDATE companies SET status=$2 WHERE id=$1",
                &[&v.party.id, &status],
            )
            .await?;
        refused(
            p.create_bill(db, &manager, 1, &draft(&format!("REFUSED-{status}")))
                .await,
            "vendor_id",
            status,
        );
    }
    db.get().await?.execute("UPDATE companies SET status='active',tax_id='CORE-TAX',registration_number='CORE-REG' WHERE id=$1",&[&v.party.id]).await?;
    let grants = services.get::<bilibi_authz::grants::Grants>("base/authz.grants")?;
    grants
        .set_direct(
            db,
            &reviewer,
            manager.user(),
            bilibi_company::VIEW,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    refused(
        p.create_bill(db, &manager, 1, &draft("NO-COMPANY-VIEW"))
            .await,
        "vendor_id",
        // Without Companies view the company's facts cannot be copied onto
        // the bill, so the refusal names the missing permission.
        "needs Companies view permission to copy the company's tax ID onto the document",
    );
    grants
        .set_direct(db, &reviewer, manager.user(), bilibi_company::VIEW, None)
        .await?;
    db.get().await?.execute("INSERT INTO field_restrictions(tenant_id,role_id,table_id,field_id) SELECT 1,id,'companies','tax_id' FROM roles WHERE tenant_id=1 AND code='manager' ON CONFLICT DO NOTHING",&[]).await?;
    refused(
        p.create_bill(db, &manager, 1, &draft("MASKED-TAX")).await,
        "vendor_id",
        "restricted",
    );
    db.get().await?.execute("DELETE FROM field_restrictions WHERE tenant_id=1 AND table_id='companies' AND field_id='tax_id' AND role_id IN (SELECT id FROM roles WHERE tenant_id=1 AND code='manager')",&[]).await?;
    let bill = p
        .create_bill(db, &manager, 1, &draft("VENDOR-BILL"))
        .await?;
    assert_eq!(bill.party.tax_id.as_deref(), Some("CORE-TAX"));
    assert_eq!(bill.party.registration_id.as_deref(), Some("CORE-REG"));
    assert!(bill.party.address.is_none());
    assert_eq!(bill.due_date, date(2026, 11, 9));
    assert_eq!(bill.vendor_id, Some(id));
    let bill = bilibi_finance_walkthrough_fixture::payables::approve_then_post(
        db, &p, &reviewer, &manager, 1, bill.id,
    )
    .await?;
    assert_eq!(bill.payable_account_id, Some(vendor_control.id));
    // The bill's key is the vendor's own, `vendor:{id}`; no other key is
    // matched to a vendor, so every read of the vendor's records shares it.
    assert_eq!(bill.party.key, format!("vendor:{id}"));
    refused(
        p.create_bill(db, &manager, 1, &draft("VENDOR-BILL")).await,
        "party_document_number",
        "already recorded",
    );
    // The first bill keeps the supplier override after the supplier returns
    // to the company default. Neither bill can fund a combined payment.
    let mut standard = input.clone();
    standard.payable_account_id = None;
    p.update_vendor(db, &manager, 1, id, &standard).await?;
    let second = p
        .create_bill(db, &manager, 1, &draft("STANDARD-BILL"))
        .await?;
    let second = bilibi_finance_walkthrough_fixture::payables::approve_then_post(
        db, &p, &reviewer, &manager, 1, second.id,
    )
    .await?;
    assert_eq!(second.payable_account_id, Some(payable));
    let mut settlement = bilibi_finance_walkthrough_fixture::payments::request(
        id,
        bill.id,
        vendor_control.id,
        money("10"),
        date(2026, 10, 12),
    );
    refused(
        p.submit_payment(db, &manager, 1, &settlement).await,
        "paid_from_account_id",
        "payable account",
    );
    settlement.allocations.push(AllocationInput {
        document_id: second.id,
        amount: money("20"),
    });
    for account_id in [vendor_control.id, payable] {
        settlement.paid_from_account_id = account_id;
        refused(
            p.submit_payment(db, &manager, 1, &settlement).await,
            "paid_from_account_id",
            "payable account",
        );
    }
    let card = ledger
        .create_account(
            db,
            &manager,
            1,
            &bilibi_finance_ledger::NewAccount::new(
                "2200",
                "Company card",
                bilibi_finance_ledger::AccountType::Liability,
            ),
        )
        .await?;
    settlement.paid_from_account_id = card.id;
    settlement.already_paid = true;
    let requested = p.submit_payment(db, &manager, 1, &settlement).await?;
    assert_eq!(requested.vendor_id, Some(id));
    // Embed slots: the payment page draws a header panel and one below for
    // the manager, and a viewer without the header panel's capability sees
    // only the below one.
    let fields = [("id", requested.id.to_string())];
    let manager_panels = embeds::resolved_panels(db, &manager, &fields).await?;
    let viewer_panels = embeds::resolved_panels(db, &viewer, &fields).await?;
    let named = |panels: &[bilibi_finance_ledger::MountedPanel], embed: &str| {
        panels
            .iter()
            .find(|panel| panel.spec.embed == embed)
            .cloned()
    };
    let header =
        named(&manager_panels, embeds::HEADER_EMBED).expect("the manager sees the header panel");
    let footer =
        named(&manager_panels, embeds::FOOTER_EMBED).expect("the manager sees the footer panel");
    assert!(
        named(&viewer_panels, embeds::HEADER_EMBED).is_none(),
        "a viewer without the capability sees no header panel"
    );
    assert!(
        named(&viewer_panels, embeds::FOOTER_EMBED).is_some(),
        "a signed-in viewer sees the footer panel"
    );
    assert!(
        header.spec.id.len() <= 128
            && footer.spec.id.len() <= 128
            && header.spec.id != footer.spec.id,
        "panel ids are short and distinct"
    );
    assert!(
        bilibi_finance_ledger::resolve_panels(db, &viewer, &[], &fields)
            .await?
            .is_empty(),
        "no registered panel means no permission reads and no panels"
    );
    let pages =
        services.get::<PageService<bilibi_tenancy::Scope, Error>>("finance/payables.pages")?;
    let (html, page_panels) = embeds::mounted_panels(db, &pages, &manager, requested.id).await?;
    assert!(page_panels.iter().any(|panel| panel.id == header.spec.id));
    assert!(page_panels.iter().any(|panel| panel.id == footer.spec.id));
    for section in ["payables-payment-request", "payables-payment-bills"] {
        assert_eq!(
            html.matches(&format!("id=\"{section}\"")).count(),
            1,
            "{html}"
        );
    }
    for panel in [&header, &footer] {
        assert!(
            html.contains(&format!("id=\"{}-slot\"", panel.spec.id)),
            "{html}"
        );
        let panel_html = embeds::mount_panel(db, services, &manager, &panel.spec).await?;
        assert!(
            panel_html.contains(&format!("id=\"{}\"", panel.spec.id)),
            "{panel_html}"
        );
    }
    println!("embeds: the payment page draws its header and footer panel for the manager, only the footer for a viewer, and both mount");
    refused(
        p.submit_payment(
            db,
            &manager,
            1,
            &NewPayment {
                payment_date: date(2026, 10, 12),
                vendor_id: None,
                supplier_key: None,
                paid_from_account_id: bank,
                exchange_rate: None,
                reference: None,
                description: None,
                allocations: vec![AllocationInput {
                    document_id: bill.id,
                    amount: money("1"),
                }],
                already_paid: false,
            },
        )
        .await,
        "vendor_id",
        "required",
    );
    let payment = p.approve_payment(db, &reviewer, 1, requested.id).await?;
    assert_eq!(payment.party_key, format!("vendor:{id}"));
    assert_eq!(payment.vendor_id, Some(id));
    let entry = ledger.get_entry(db, &manager, 1, payment.entry_id).await?;
    assert!(entry
        .lines
        .iter()
        .any(|l| l.account_id == card.id && l.credit == money("30")));
    for (account_id, amount) in [(vendor_control.id, "10"), (payable, "20")] {
        assert!(entry
            .lines
            .iter()
            .any(|l| l.account_id == account_id && l.debit == money(amount)));
    }
    println!("Supplier payment: both original payable accounts refused, separate card credited.");
    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='suspended' WHERE id=$1",
            &[&v.party.id],
        )
        .await?;
    p.reverse_payment(db, &reviewer, 1, payment.id, date(2026, 10, 13), None)
        .await?;
    let mut note = draft("NOTE");
    note.vendor_id = None;
    note.document_date = date(2026, 10, 14);
    note.lines[0].amount = money("5");
    let note = p.create_debit_note(db, &manager, 1, bill.id, &note).await?;
    bilibi_finance_walkthrough_fixture::payables::approve_then_post(
        db, &p, &reviewer, &manager, 1, note.id,
    )
    .await?;
    let aged = p
        .aged_payables(db, &manager, 1, date(2026, 10, 31), &AgingQuery::default())
        .await?;
    assert!(aged
        .parties
        .iter()
        .any(|p| p.party_key == format!("vendor:{id}") && p.vendor_id == Some(id)));
    let contracts = services.get::<bilibi_base::agent_api::page::PageContracts>(
        bilibi_base::agent_api::page::SERVICE,
    )?;
    for key in [
        "finance.payables.document.list",
        "finance.payables.payment_request.list",
        "finance.payables.payment.list",
    ] {
        let answer = contracts
            .read(
                db,
                &manager,
                key,
                &serde_json::json!({"company_id":1,"vendor_id":id,"page_size":100}),
            )
            .await?;
        let records = answer["result"]["records"]
            .as_array()
            .ok_or(Error::Invalid)?;
        assert!(!records.is_empty());
        assert!(records.iter().all(|r| r["vendor_id"].as_i64() == Some(id)));
    }
    // An extension writes a supplier's bank details inside its own audited
    // transaction. History keeps the previous number and the new one, attributed
    // to the person, and a viewer who can open the supplier sees both. The
    // supplier row keeps the same value. Nothing below prints a number.
    let bank_number = "1234567890123";
    let changed_number = "9876543210987";
    let mut tx = ledger
        .write(
            db.get_mut().await?,
            &manager,
            1,
            &[bilibi_finance_payables::MANAGE_SETTINGS],
            "finance.payables.vendor.update",
        )
        .await?;
    p.update_vendor_bank_details(
        &mut tx,
        &manager,
        1,
        id,
        &VendorBankDetails {
            bank_account_number: Some(bank_number.into()),
            bank_code: Some("MBBEMYKL".into()),
        },
    )
    .await?;
    tx.commit().await?;
    let mut tx = ledger
        .write(
            db.get_mut().await?,
            &manager,
            1,
            &[bilibi_finance_payables::MANAGE_SETTINGS],
            "finance.payables.vendor.update",
        )
        .await?;
    p.update_vendor_bank_details(
        &mut tx,
        &manager,
        1,
        id,
        &VendorBankDetails {
            bank_account_number: Some(changed_number.into()),
            bank_code: Some("MBBEMYKL".into()),
        },
    )
    .await?;
    tx.commit().await?;
    let audited = db
        .get()
        .await?
        .query_one(
            "SELECT actor_type, actor_id, old_values->>'bank_account_number', new_values->>'bank_account_number' FROM base_audit_mutations WHERE auditable_type='finance.payables.vendor' AND auditable_id=$1::text AND new_values->>'bank_code'='MBBEMYKL' AND old_values->>'bank_account_number' IS NOT NULL ORDER BY id DESC LIMIT 1",
            &[&id.to_string()],
        )
        .await?;
    assert_eq!(audited.get::<_, String>(0), "user");
    assert_eq!(audited.get::<_, i64>(1), 1);
    let kept_old: Option<String> = audited.get(2);
    let kept_new: Option<String> = audited.get(3);
    assert!(
        kept_old.as_deref() == Some(bank_number)
            && kept_new.as_deref() == Some(changed_number)
            && kept_old.as_deref() != Some(bilibi_audit::REDACTED)
            && kept_new.as_deref() != Some(bilibi_audit::REDACTED),
        "history dropped a supplier bank number"
    );
    {
        let client = db.get().await?;
        let trail = bilibi_audit::subject_history(
            &**client,
            &viewer,
            &["finance.payables.vendor".to_string()],
            &id.to_string(),
            20,
        )
        .await?;
        let change = trail
            .iter()
            .find(|entry| {
                entry
                    .new_values
                    .get("bank_account_number")
                    .and_then(|value| value.as_str())
                    == Some(changed_number)
            })
            .ok_or("the bank-number change is missing from history")?;
        assert!(
            change.old_values["bank_account_number"].as_str() == Some(bank_number)
                && change.new_values["bank_account_number"].as_str() == Some(changed_number)
                && !change
                    .masked
                    .iter()
                    .any(|field| field == "bank_account_number"),
            "history hid a supplier bank number from a viewer who can open the supplier"
        );
    }
    let path = HashMap::from([
        ("panel".to_string(), "vendor-bank-history".to_string()),
        ("kinds".to_string(), "finance.payables.vendor".to_string()),
        ("id".to_string(), id.to_string()),
    ]);
    let history = services.get::<PageService<Scope, Error>>("base/audit_views.history")?;
    let mut state = history
        .0
        .mount(PageRequest {
            db,
            operation: "record",
            scope: Some(&viewer),
            path: &path,
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .ok_or("supplier history did not open")?;
    let html = state
        .update(LiveRequest {
            db,
            scope: &viewer,
            credential: "",
            input: LiveInput::Event(&serde_json::json!({"type": "toggle"})),
        })
        .await?
        .html;
    assert!(
        html.contains(bank_number) && html.contains(changed_number),
        "history hid a supplier bank number from a viewer who can open the supplier"
    );
    let stored: Option<String> = db
        .get()
        .await?
        .query_one(
            "SELECT bank_account_number FROM finance_payables_vendors WHERE id=$1",
            &[&id],
        )
        .await?
        .get(0);
    assert_eq!(stored.as_deref(), Some(changed_number));
    // The caller owns commit: an uncommitted write leaves nothing behind.
    let mut tx = ledger
        .write(
            db.get_mut().await?,
            &manager,
            1,
            &[bilibi_finance_payables::MANAGE_SETTINGS],
            "finance.payables.vendor.update",
        )
        .await?;
    p.update_vendor_bank_details(
        &mut tx,
        &manager,
        1,
        id,
        &VendorBankDetails {
            bank_account_number: Some("9999999999999".into()),
            bank_code: None,
        },
    )
    .await?;
    tx.rollback().await?;
    let stored: Option<String> = db
        .get()
        .await?
        .query_one(
            "SELECT bank_account_number FROM finance_payables_vendors WHERE id=$1",
            &[&id],
        )
        .await?
        .get(0);
    assert_eq!(stored.as_deref(), Some(changed_number));
    // A refusal names the field and never echoes the number.
    let too_long = "7".repeat(65);
    let mut tx = ledger
        .write(
            db.get_mut().await?,
            &manager,
            1,
            &[bilibi_finance_payables::MANAGE_SETTINGS],
            "finance.payables.vendor.update",
        )
        .await?;
    match p
        .update_vendor_bank_details(
            &mut tx,
            &manager,
            1,
            id,
            &VendorBankDetails {
                bank_account_number: Some(too_long.clone()),
                bank_code: None,
            },
        )
        .await
    {
        Err(PayablesError::Invalid(errors)) => {
            assert!(errors.iter().any(|e| e.field == "bank_account_number"));
            assert!(!errors.iter().any(|e| e.message.contains(&too_long)));
        }
        other => panic!("unexpected answer: {other:?}"),
    }
    tx.rollback().await?;
    // `vendor.update` writes those two fields through the same function.
    let mut via_update = input.clone();
    via_update.bank_account_number = Some("4444".into());
    via_update.bank_code = Some("CITIUS33".into());
    p.update_vendor(db, &manager, 1, id, &via_update).await?;
    let stored: Option<String> = db
        .get()
        .await?
        .query_one(
            "SELECT bank_account_number FROM finance_payables_vendors WHERE id=$1",
            &[&id],
        )
        .await?
        .get(0);
    assert_eq!(stored.as_deref(), Some("4444"));
    let c = db.get().await?;
    assert!(c.execute("UPDATE finance_payables_vendors SET record_id='1' WHERE tenant_id=1 AND company_id=1 AND id=$1",&[&id]).await.is_err());
    for dataset in ["vendor"] {
        assert!(!p
            .evidence_page(db, &manager, 1, dataset, Some(500), None)
            .await?
            .rows
            .is_empty());
    }
    let _ = ledger.get_book(db, &manager, 1).await?;
    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='active' WHERE id=$1",
            &[&v.party.id],
        )
        .await?;
    println!("Vendors: Core links and statuses; defaults; frozen facts; duplicate protection; payment approval, reversal and debit notes under the vendor's own key; supplier bank history keeps the previous number and a viewer who can open the supplier sees it; evidence and SQL guards proved.");
    if std::env::var("VENDORS_UI").as_deref() == Ok("1") {
        println!("Vendor browser fixture at {origin}");
        axum::serve(
            tokio::net::TcpListener::bind(std::env::var("BIND_ADDR")?).await?,
            bilibi_web::staff_router(app),
        )
        .await?;
    }
    Ok(())
}
