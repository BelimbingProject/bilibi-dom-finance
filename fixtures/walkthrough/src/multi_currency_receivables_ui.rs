//! Refusals, PostgreSQL CHECK constraints, ageing, control tie-out, statement
//! draft, evidence export, and live Web UI proof for `multi-currency-receivables`.
use bilibi_agent_api::page::PageContracts;
use bilibi_database::{Db, Error};
use bilibi_finance_receivables::{AgingOptions, Document, ReceivableError as R, Receivables};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::HashMap;

fn dec(s: &str) -> Decimal {
    Decimal::from_str_exact(s).expect("valid decimal")
}

pub(crate) fn expect_field<T: std::fmt::Debug>(
    result: std::result::Result<T, R>,
    field: &str,
    contains: &str,
) {
    match result {
        Err(R::Invalid(errors)) => {
            assert!(
                errors
                    .iter()
                    .any(|e| e.field == field && e.message.contains(contains)),
                "expected error on `{field}` containing `{contains}`, got {errors:?}"
            );
        }
        other => panic!("expected Invalid on `{field}` containing `{contains}`, got {other:?}"),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn verify_refusals_reports_and_ui(
    db: &mut Db,
    services: &Services,
    manager: &Scope,
    ar: &Receivables,
    contracts: &PageContracts,
    inv_series_id: i64,
    rct_series_id: i64,
    cust_us_id: i64,
    term_2_10_id: i64,
    bank: i64,
    jpy_inv: &Document,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("== 4. Foreign-currency early-payment cash discount + realized FX");
    let cd_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": inv_series_id,
                "customer_id": cust_us_id,
                "currency_code": "USD",
                "issue_date": "2026-10-05",
                "cash_discount_term_id": term_2_10_id,
                "lines": [{"description": "Advisory retainer", "quantity": "1", "unit_price": "500.00"}]
            }),
        )
        .await?;
    let cd_inv = ar.issue_document(db, manager, 1, cd_draft.id).await?;
    let cd_pay = ar
        .record_payment(
            db,
            manager,
            1,
            &json!({
                "series_id": rct_series_id,
                "customer_id": cust_us_id,
                "currency_code": "USD",
                "rate_type": "spot",
                "payment_date": "2026-10-12",
                "amount": "490.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": cd_inv.id, "amount": "500.00", "apply_cash_discount": true}]
            }),
        )
        .await?;
    assert_eq!(cd_pay.discount_total.amount(), dec("10.00"));
    assert_eq!(cd_pay.functional_amount.amount(), dec("2205.00"));
    assert_eq!(cd_pay.functional_discount_total.amount(), dec("45.00"));
    assert_eq!(cd_pay.realized_fx_gain_loss.amount(), dec("40.00"));
    let cd_facts = ar
        .list_cash_discount_settlements(db, manager, 1, Some(50), None)
        .await?;
    assert_eq!(cd_facts.len(), 1);
    assert_eq!(cd_facts[0].currency_code, "USD");
    assert_eq!(cd_facts[0].realized_fx_gain_loss.amount(), dec("40.00"));

    let open_ui_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": inv_series_id,
                "customer_id": cust_us_id,
                "currency_code": "USD",
                "issue_date": "2026-10-15",
                "lines": [{"description": "Q4 support package", "quantity": "1", "unit_price": "800.00"}]
            }),
        )
        .await?;
    let open_ui_inv = ar.issue_document(db, manager, 1, open_ui_draft.id).await?;
    let priced_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": inv_series_id,
                "customer_id": cust_us_id,
                "currency_code": "MYR",
                "issue_date": "2026-10-15",
                "clear_cash_discount_term": true,
                "lines": [{"description": "Priced draft", "quantity": "1", "unit_price": "90.00"}]
            }),
        )
        .await?;
    let unpriced_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": inv_series_id,
                "customer_id": cust_us_id,
                "currency_code": "SGD",
                "issue_date": "2026-10-15",
                "clear_cash_discount_term": true,
                "lines": [{"description": "Unpriced foreign draft", "quantity": "1", "unit_price": "100.00"}]
            }),
        )
        .await?;
    let summary = contracts
        .read(
            db,
            manager,
            "finance.receivables.document.summary",
            &json!({"company_id": 1, "as_of": "2026-10-31"}),
        )
        .await?;
    assert_eq!(summary["result"]["not_posted"]["count"], 1);
    assert_eq!(
        summary["result"]["not_posted"]["amount"].as_str().map(dec),
        Some(dec("90.00"))
    );
    assert_eq!(summary["result"]["not_priced"], 1);
    let sorted = contracts
        .read(
            db,
            manager,
            "finance.receivables.document.page",
            &json!({
                "company_id": 1,
                "kind": "invoice",
                "status": "draft",
                "sort": "total",
                "direction": "desc",
                "page_size": 25,
                "as_of": "2026-10-31"
            }),
        )
        .await?;
    let drafts = sorted["result"]["documents"].as_array().unwrap();
    assert_eq!(drafts[0]["id"], priced_draft.id);
    assert_eq!(drafts[1]["id"], unpriced_draft.id);

    println!("== 5. Refusals & PostgreSQL CHECK constraints");
    expect_field(
        ar.create_draft(
            db,
            manager,
            1,
            &json!({"kind": "invoice", "series_id": inv_series_id, "customer_id": cust_us_id, "currency_code": "ZZZ"}),
        )
        .await,
        "currency_code",
        "is not a currency code",
    );
    expect_field(
        ar.create_draft(
            db,
            manager,
            1,
            &json!({"kind": "invoice", "series_id": inv_series_id, "customer_id": cust_us_id, "currency_code": "MYR", "exchange_rate": "1.05"}),
        )
        .await,
        "exchange_rate",
        "must be 1",
    );
    expect_field(
        ar.create_draft(
            db,
            manager,
            1,
            &json!({"kind": "invoice", "series_id": inv_series_id, "customer_id": cust_us_id, "currency_code": "USD", "exchange_rate": "0"}),
        )
        .await,
        "exchange_rate",
        "greater than zero",
    );
    expect_field(
        ar.create_draft(
            db,
            manager,
            1,
            &json!({"kind": "invoice", "series_id": inv_series_id, "customer_id": cust_us_id, "currency_code": "USD", "exchange_rate": "4.1234567890123"}),
        )
        .await,
        "exchange_rate",
        "12 decimal places",
    );
    expect_field(
        ar.create_draft(
            db,
            manager,
            1,
            &json!({"kind": "invoice", "series_id": inv_series_id, "customer_id": cust_us_id, "currency_code": "USD", "exchange_rate": "4.45", "rate_type": "spot"}),
        )
        .await,
        "exchange_rate",
        "not both",
    );
    let chf_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": inv_series_id,
                "customer_id": cust_us_id,
                "currency_code": "CHF",
                "issue_date": "2026-10-15",
                "lines": [{"description": "Swiss consulting", "quantity": "1", "unit_price": "100.00"}]
            }),
        )
        .await?;
    expect_field(
        ar.issue_document(db, manager, 1, chf_draft.id).await,
        "exchange_rate",
        "no spot exchange rate",
    );
    ar.discard_draft(db, manager, 1, chf_draft.id).await?;
    expect_field(
        ar.record_payment(
            db,
            manager,
            1,
            &json!({
                "series_id": rct_series_id,
                "customer_id": cust_us_id,
                "currency_code": "MYR",
                "payment_date": "2026-10-16",
                "amount": "100.00",
                "deposit_account_id": bank,
                "allocations": [{"document_id": open_ui_inv.id, "amount": "100.00"}]
            }),
        )
        .await,
        "document_id",
        "currency",
    );
    expect_field(
        ar.record_payment(
            db,
            manager,
            1,
            &json!({
                "series_id": rct_series_id,
                "customer_id": cust_us_id,
                "currency_code": "JPY",
                "exchange_rate": "0.0300",
                "payment_date": "2026-10-16",
                "amount": "100.50",
                "deposit_account_id": bank,
                "allocations": [{"document_id": jpy_inv.id, "amount": "100.50"}]
            }),
        )
        .await,
        "amount",
        "decimal",
    );

    let raw = db.get_mut().await?;
    for sql in [
        format!(
            "INSERT INTO finance_receivables_documents(tenant_id,company_id,series_id,customer_id,kind,status,currency_code,currency_minor_units,functional_currency_code,exchange_rate) VALUES(1,1,{},{},'invoice','draft','MYR',2,'MYR',1.5)",
            inv_series_id, cust_us_id
        ),
        format!(
            "INSERT INTO finance_receivables_documents(tenant_id,company_id,series_id,customer_id,kind,status,currency_code,currency_minor_units,functional_currency_code,exchange_rate) VALUES(1,1,{},{},'invoice','draft','USD',2,'MYR',0)",
            inv_series_id, cust_us_id
        ),
    ] {
        let tx = raw.transaction().await?;
        let res = tx.batch_execute(&sql).await;
        tx.rollback().await?;
        assert!(res.is_err(), "PostgreSQL CHECK missing for: {sql}");
    }

    println!("== 6. Ageing, control tie-out, statement draft, evidence export & Web UI");
    let aged = ar
        .aged_receivables(db, manager, 1, date(2026, 10, 31), &AgingOptions::default())
        .await?;
    assert_eq!(aged.currency_code, "MYR");
    assert_eq!(aged.total, dec("9260.00"));
    let tie_end = ar
        .tie_out_control_accounts(db, manager, 1, date(2026, 10, 31), &aged.pins())
        .await?;
    assert!(tie_end.tied_out, "final FX tie-out failed: {tie_end:?}");
    assert_eq!(tie_end.total_difference, Decimal::ZERO);

    let aging_contract = contracts
        .read(
            db,
            manager,
            "finance.receivables.aging.get",
            &json!({"company_id": 1, "as_of": "2026-10-31"}),
        )
        .await?;
    assert!(aging_contract["result"]["customers"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|c| c["documents"].as_array().into_iter().flatten())
        .any(|d| d["currency_code"] == "USD"
            && d["functional_outstanding"].as_str().map(dec) == Some(dec("3600.00"))));
    let stmt = contracts
        .read(
            db,
            manager,
            "finance.receivables.statement.draft",
            &json!({"company_id": 1, "customer_id": cust_us_id, "as_of": "2026-10-31"}),
        )
        .await?;
    assert!(!stmt["result"]["slots"]["body"]
        .as_str()
        .unwrap_or_default()
        .is_empty());

    let cust_ev = ar
        .evidence_page(db, manager, 1, "customer", None, None)
        .await?;
    let n = cust_ev.fields.len();
    assert_eq!(
        &cust_ev.fields[n - 2..],
        &["record_kind", "record_id"],
        "customer evidence must end with record_kind, record_id"
    );
    let doc_ev = ar
        .evidence_page(db, manager, 1, "document", None, None)
        .await?;
    assert!(doc_ev.fields.contains(&"exchange_rate"));
    assert!(doc_ev.fields.contains(&"functional_total"));

    let pages = services.get::<PageService<Scope, Error>>("finance/receivables.pages")?;
    for (op, path, needle) in [
        ("settings", HashMap::new(), "Realized FX gain account"),
        ("invoices", HashMap::new(), "3,600.00 MYR"),
        (
            "invoice",
            HashMap::from([("id".into(), open_ui_inv.id.to_string())]),
            "Book total",
        ),
        ("receipts", HashMap::new(), "2,205.00 MYR"),
        (
            "receipt",
            HashMap::from([("id".into(), cd_pay.id.to_string())]),
            "Realized FX gain",
        ),
        ("aging", HashMap::new(), "9,260.00 MYR"),
    ] {
        let mut st = pages
            .0
            .mount(PageRequest {
                db,
                scope: Some(manager),
                operation: op,
                path: &path,
                query: &HashMap::new(),
                body: &[],
                framed: false,
            })
            .await?
            .expect("mounted page");
        let rendered = st
            .update(LiveRequest {
                db,
                scope: manager,
                credential: "fixture",
                input: LiveInput::Refresh,
            })
            .await?;
        assert!(
            rendered.html.contains(needle),
            "page `{op}` missing `{needle}`"
        );
    }

    // Open New invoice dialog and trigger live USD spot rate lookup.
    let mut inv_list = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(manager),
            operation: "invoices",
            path: &HashMap::new(),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .expect("invoices list");
    let _ = inv_list
        .update(LiveRequest {
            db,
            scope: manager,
            credential: "fixture",
            input: LiveInput::Refresh,
        })
        .await?;
    let opened = inv_list
        .update(LiveRequest {
            db,
            scope: manager,
            credential: "fixture",
            input: LiveInput::Event(&json!({"type": "show_create_invoice"})),
        })
        .await?;
    assert!(opened.html.contains("receivables-draft-currency_code"));
    let changed = inv_list
        .update(LiveRequest {
            db,
            scope: manager,
            credential: "fixture",
            input: LiveInput::Event(&json!({
                "type": "draft_change",
                "draft[currency_code]": "USD",
                "draft[issue_date]": "2026-10-12",
                "line[description_1]": " Consulting",
                "line[quantity_1]": "2",
                "line[unit_price_1]": "100.00"
            })),
        })
        .await?;
    assert!(
        changed.html.contains("4.5"),
        "expected live spot rate 4.5 in modal"
    );
    assert!(
        changed.html.contains("900.00"),
        "expected live book total 900.00 in modal"
    );

    let (catalog_rows, used_rows): (serde_json::Value, serde_json::Value) = {
        let raw = db.get().await?;
        (
            raw.query_one(
                "SELECT COALESCE(jsonb_agg(to_jsonb(c)),'[]'::jsonb) FROM currencies c",
                &[],
            )
            .await?
            .get(0),
            raw.query_one(
                "SELECT COALESCE(jsonb_agg(to_jsonb(u)),'[]'::jsonb) FROM currency_tenant_used u",
                &[],
            )
            .await?
            .get(0),
        )
    };
    db.get()
        .await?
        .batch_execute("DELETE FROM currency_tenant_used; DELETE FROM currencies")
        .await?;
    expect_field(
        ar.create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": inv_series_id,
                "customer_id": cust_us_id,
                "currency_code": "USD"
            }),
        )
        .await,
        "currency_code",
        "needs the Core Currency catalog",
    );
    let mut catalogless = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(manager),
            operation: "invoices",
            path: &HashMap::new(),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .expect("catalogless invoices list");
    let _ = catalogless
        .update(LiveRequest {
            db,
            scope: manager,
            credential: "fixture",
            input: LiveInput::Refresh,
        })
        .await?;
    let catalogless_dialog = catalogless
        .update(LiveRequest {
            db,
            scope: manager,
            credential: "fixture",
            input: LiveInput::Event(&json!({"type": "show_create_invoice"})),
        })
        .await?;
    assert!(catalogless_dialog.html.contains(
        "Foreign currencies need the Core Currency catalog. Only the book currency is available."
    ));
    {
        let raw = db.get_mut().await?;
        let tx = raw.transaction().await?;
        tx.execute(
            "INSERT INTO currencies SELECT * FROM jsonb_populate_recordset(NULL::currencies,$1)",
            &[&catalog_rows],
        )
        .await?;
        tx.execute(
            "INSERT INTO currency_tenant_used OVERRIDING SYSTEM VALUE SELECT * FROM jsonb_populate_recordset(NULL::currency_tenant_used,$1)",
            &[&used_rows],
        )
        .await?;
        tx.commit().await?;
    }

    Ok(())
}
