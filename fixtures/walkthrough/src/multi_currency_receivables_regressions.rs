//! Walkthrough regression cases proving PR #248 review findings (#1–#6) and
//! foreign-currency cash-discount edge cases (#247/#251).
use crate::ui::expect_field;
use bilibi_agent_api::plans::{PlanAuthority, PlannedOperation, Plans};
use bilibi_database::Db;
use bilibi_finance_ledger::{Ledger, NewExchangeRate};
use bilibi_finance_receivables::{AgingOptions, BalancePins, Receivables, TaxOptions};
use bilibi_tenancy::Scope;
use jiff::civil::date;
use rust_decimal::Decimal;
use serde_json::json;

fn dec(s: &str) -> Decimal {
    Decimal::from_str_exact(s).expect("valid decimal")
}

pub(crate) struct RegressionCtx<'a> {
    pub ledger: &'a Ledger,
    pub ar: &'a Receivables,
    pub plans: &'a Plans,
    pub checker_auth: &'a dyn PlanAuthority,
    pub manager: &'a Scope,
    pub checker: &'a Scope,
    pub inv_series_id: i64,
    pub open_series_id: i64,
    pub cn_series_id: i64,
    pub rct_series_id: i64,
    pub cust_us_id: i64,
    pub cust_us_code: &'a str,
    pub cust_jp_code: &'a str,
    pub control: i64,
    pub revenue: i64,
    pub tax_payable: i64,
    pub tax6_id: i64,
    pub term_2_10_id: i64,
    pub bank: i64,
    pub write_off_account: i64,
    pub open_usd_cr_id: i64,
}

pub(crate) async fn verify_review_regressions(
    db: &mut Db,
    ctx: &RegressionCtx<'_>,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("== 7. Review regressions (#1–#6) & foreign cash-discount invariants");
    let ar = ctx.ar;
    let ledger = ctx.ledger;
    let manager = ctx.manager;

    // #1A: Functional header identity (func_sub + func_tax == func_tot) on draft update & issue.
    let hdr_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": ctx.inv_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "USD",
                "exchange_rate": "4.4200",
                "issue_date": "2026-10-16",
                "clear_cash_discount_term": true,
                "lines": [{"description": "Micro metered usage", "quantity": "1", "unit_price": "1.00", "tax_code_id": ctx.tax6_id}]
            }),
        )
        .await?;
    let hdr_upd = ar
        .update_draft(
            db,
            manager,
            1,
            hdr_draft.id,
            &json!({"exchange_rate": "4.445"}),
        )
        .await?;
    assert_eq!(hdr_upd.functional_subtotal.amount(), dec("4.44"));
    assert_eq!(hdr_upd.functional_tax_total.amount(), dec("0.27"));
    assert_eq!(hdr_upd.functional_total.amount(), dec("4.71"));
    assert_eq!(
        hdr_upd.functional_subtotal + hdr_upd.functional_tax_total,
        hdr_upd.functional_total
    );
    let hdr_inv = ar.issue_document(db, manager, 1, hdr_draft.id).await?;
    assert_eq!(hdr_inv.functional_subtotal.amount(), dec("4.44"));
    assert_eq!(hdr_inv.functional_tax_total.amount(), dec("0.27"));
    assert_eq!(hdr_inv.functional_total.amount(), dec("4.71"));
    settle_usd(db, ctx, "2026-10-16", Some("4.445"), hdr_inv.id, "1.06").await?;

    // #1B: Two tax codes sharing the same tax liability account match Ledger & tax_totals.
    let sst5a = ar
        .create_tax_code(
            db,
            manager,
            1,
            &json!({"code": "SST5A", "name": "Service Tax 5% A", "rate": "5", "account_id": ctx.tax_payable}),
        )
        .await?;
    let sst5b = ar
        .create_tax_code(
            db,
            manager,
            1,
            &json!({"code": "SST5B", "name": "Service Tax 5% B", "rate": "5", "account_id": ctx.tax_payable}),
        )
        .await?;
    let mt_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": ctx.inv_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "USD",
                "exchange_rate": "4.334",
                "issue_date": "2026-10-16",
                "clear_cash_discount_term": true,
                "lines": [
                    {"description": "Module A", "quantity": "1", "unit_price": "20.00", "tax_code_id": sst5a.id},
                    {"description": "Module B", "quantity": "1", "unit_price": "20.00", "tax_code_id": sst5b.id}
                ]
            }),
        )
        .await?;
    let mt_inv = ar.issue_document(db, manager, 1, mt_draft.id).await?;
    assert_eq!(mt_inv.functional_tax_total.amount(), dec("8.66"));
    assert_eq!(mt_inv.functional_total.amount(), dec("182.03"));
    assert_eq!(mt_inv.functional_subtotal.amount(), dec("173.37"));
    let mt_entry = ledger
        .get_entry(db, manager, 1, mt_inv.ledger_entry_id.unwrap())
        .await?;
    let ledger_tax_credit: Decimal = mt_entry
        .lines
        .iter()
        .filter(|l| l.account_id == ctx.tax_payable)
        .map(|l| l.credit.amount() - l.debit.amount())
        .sum();
    let ledger_rev_credit: Decimal = mt_entry
        .lines
        .iter()
        .filter(|l| l.account_id == ctx.revenue)
        .map(|l| l.credit.amount() - l.debit.amount())
        .sum();
    assert_eq!(ledger_tax_credit, dec("8.66"));
    assert_eq!(ledger_rev_credit, dec("173.37"));
    let tax_rows = ar
        .tax_totals(db, manager, 1, &TaxOptions::default())
        .await?;
    let reported_5pct_tax: Decimal = tax_rows
        .iter()
        .filter(|r| r.tax_code_id == sst5a.id || r.tax_code_id == sst5b.id)
        .map(|r| r.tax_amount)
        .sum();
    assert_eq!(reported_5pct_tax, dec("8.66"));
    settle_usd(db, ctx, "2026-10-16", Some("4.334"), mt_inv.id, "42.00").await?;

    // #1C: PostgreSQL CHECK rejects functional_subtotal + functional_tax_total <> functional_total.
    {
        let raw = db.get_mut().await?;
        let bad_sum_sql = format!(
            "INSERT INTO finance_receivables_documents(tenant_id,company_id,series_id,customer_id,kind,status,currency_code,currency_minor_units,functional_currency_code,exchange_rate,subtotal,tax_total,total,functional_subtotal,functional_tax_total,functional_total) \
             VALUES(1,1,{},{},'invoice','draft','USD',2,'MYR',4.445,1.00,0.06,1.06,4.45,0.27,4.71)",
            ctx.inv_series_id, ctx.cust_us_id
        );
        let tx = raw.transaction().await?;
        let res = tx.batch_execute(&bad_sum_sql).await;
        tx.rollback().await?;
        assert!(
            res.is_err(),
            "PostgreSQL CHECK missing for functional totals sum"
        );
    }

    // #2A: Partial settlement refused when remaining book balance <= 1 minor unit.
    let tiny_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": ctx.inv_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "JPY",
                "exchange_rate": "0.0050",
                "issue_date": "2026-10-16",
                "clear_cash_discount_term": true,
                "lines": [{"description": "2 JPY micro charge", "quantity": "1", "unit_price": "2"}]
            }),
        )
        .await?;
    let tiny_inv = ar.issue_document(db, manager, 1, tiny_draft.id).await?;
    assert_eq!(tiny_inv.functional_total.amount(), dec("0.01"));
    expect_field(
        ar.record_payment(
            db,
            manager,
            1,
            &json!({
                "series_id": ctx.rct_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "JPY",
                "exchange_rate": "0.0100",
                "payment_date": "2026-10-16",
                "amount": "1",
                "deposit_account_id": ctx.bank,
                "allocations": [{"document_id": tiny_inv.id, "amount": "1"}]
            }),
        )
        .await,
        "amount",
        "remaining book-currency balance is too small",
    );
    ar.record_payment(
        db,
        manager,
        1,
        &json!({
            "series_id": ctx.rct_series_id,
            "customer_id": ctx.cust_us_id,
            "currency_code": "JPY",
            "exchange_rate": "0.0100",
            "payment_date": "2026-10-16",
            "amount": "2",
            "deposit_account_id": ctx.bank,
            "allocations": [{"document_id": tiny_inv.id, "amount": "2"}]
        }),
    )
    .await?;

    // #2B: Final rounding tail where settled_txn * inv_rate rounds to 0.00 in book currency.
    let tail_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": ctx.inv_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "JPY",
                "exchange_rate": "0.0044",
                "issue_date": "2026-10-16",
                "clear_cash_discount_term": true,
                "lines": [{"description": "10 JPY tail test", "quantity": "1", "unit_price": "10"}]
            }),
        )
        .await?;
    let tail_inv = ar.issue_document(db, manager, 1, tail_draft.id).await?;
    assert_eq!(tail_inv.functional_total.amount(), dec("0.04"));
    ar.record_payment(
        db,
        manager,
        1,
        &json!({
            "series_id": ctx.rct_series_id,
            "customer_id": ctx.cust_us_id,
            "currency_code": "JPY",
            "exchange_rate": "0.0100",
            "payment_date": "2026-10-16",
            "amount": "9",
            "deposit_account_id": ctx.bank,
            "allocations": [{"document_id": tail_inv.id, "amount": "9"}]
        }),
    )
    .await?;
    let tail_final = ar
        .record_payment(
            db,
            manager,
            1,
            &json!({
                "series_id": ctx.rct_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "JPY",
                "exchange_rate": "0.0100",
                "payment_date": "2026-10-17",
                "amount": "1",
                "deposit_account_id": ctx.bank,
                "allocations": [{"document_id": tail_inv.id, "amount": "1"}]
            }),
        )
        .await?;
    assert_eq!(tail_final.realized_fx_gain_loss.amount(), Decimal::ZERO);
    let tail_cleared = ar.get_document(db, manager, 1, tail_inv.id).await?;
    assert_eq!(tail_cleared.outstanding.unwrap().amount(), Decimal::ZERO);
    assert_eq!(
        tail_cleared.functional_outstanding.unwrap().amount(),
        Decimal::ZERO
    );

    // #3A & #3B: Multi-allocation foreign receipt discount & cash rounding residuals.
    let term_1_10 = ar
        .create_cash_discount_term(
            db,
            manager,
            1,
            &json!({"code": "1P10", "name": "1% 10 Days", "discount_days": 10, "rate": "1"}),
        )
        .await?;
    let mut jpy_disc_ids = Vec::new();
    for idx in 1..=4 {
        let d = ar
            .create_draft(
                db,
                manager,
                1,
                &json!({
                    "kind": "invoice",
                    "series_id": ctx.inv_series_id,
                    "customer_id": ctx.cust_us_id,
                    "currency_code": "JPY",
                    "exchange_rate": "0.0300",
                    "issue_date": "2026-10-06",
                    "cash_discount_term_id": term_1_10.id,
                    "lines": [{"description": format!("Batch JPY #{idx}"), "quantity": "1", "unit_price": "100"}]
                }),
            )
            .await?;
        jpy_disc_ids.push(ar.issue_document(db, manager, 1, d.id).await?.id);
    }
    let multi_disc_pay = ar
        .record_payment(
            db,
            manager,
            1,
            &json!({
                "series_id": ctx.rct_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "JPY",
                "exchange_rate": "0.0050",
                "payment_date": "2026-10-10",
                "amount": "396",
                "deposit_account_id": ctx.bank,
                "allocations": jpy_disc_ids
                    .iter()
                    .map(|id| json!({"document_id": id, "amount": "100", "apply_cash_discount": true}))
                    .collect::<Vec<_>>()
            }),
        )
        .await?;
    assert_eq!(multi_disc_pay.functional_amount.amount(), dec("1.98"));
    assert_eq!(
        multi_disc_pay.functional_discount_total.amount(),
        dec("0.02")
    );
    assert!(multi_disc_pay
        .allocations
        .iter()
        .all(|a| a.functional_discount_amount.amount() >= Decimal::ZERO
            && a.functional_cash_received.is_positive()));
    assert_eq!(
        multi_disc_pay
            .allocations
            .iter()
            .map(|a| a.functional_discount_amount.amount())
            .sum::<Decimal>(),
        dec("0.02")
    );

    let mut cash_res_ids = Vec::new();
    for qty in ["3", "1"] {
        let d = ar
            .create_draft(
                db,
                manager,
                1,
                &json!({
                    "kind": "invoice",
                    "series_id": ctx.inv_series_id,
                    "customer_id": ctx.cust_us_id,
                    "currency_code": "JPY",
                    "exchange_rate": "0.0300",
                    "issue_date": "2026-10-06",
                    "clear_cash_discount_term": true,
                    "lines": [{"description": "Cash residual item", "quantity": qty, "unit_price": "1"}]
                }),
            )
            .await?;
        cash_res_ids.push(ar.issue_document(db, manager, 1, d.id).await?.id);
    }
    let multi_cash_pay = ar
        .record_payment(
            db,
            manager,
            1,
            &json!({
                "series_id": ctx.rct_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "JPY",
                "exchange_rate": "0.0050",
                "payment_date": "2026-10-10",
                "amount": "4",
                "deposit_account_id": ctx.bank,
                "allocations": [
                    {"document_id": cash_res_ids[0], "amount": "3"},
                    {"document_id": cash_res_ids[1], "amount": "1"}
                ]
            }),
        )
        .await?;
    assert_eq!(multi_cash_pay.functional_amount.amount(), dec("0.02"));
    assert_eq!(
        multi_cash_pay.allocations[0]
            .functional_cash_received
            .amount(),
        dec("0.01")
    );
    assert_eq!(
        multi_cash_pay.allocations[1]
            .functional_cash_received
            .amount(),
        dec("0.01")
    );

    // #4: Refunding an opening foreign credit without a recorded spot rate refuses cleanly.
    expect_field(
        ar.refund_credit(
            db,
            manager,
            1,
            &json!({
                "credit_document_id": ctx.open_usd_cr_id,
                "cash_account_id": ctx.bank,
                "effective_date": "2026-10-02",
                "amount": "10.00",
                "reference": "NO-SPOT-REFUND"
            }),
        )
        .await,
        "exchange_rate",
        "no spot exchange rate",
    );

    // #5: Blank/null exchange_rate on update_draft and issue_document_with preserves manual draft rate.
    let ov_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": ctx.inv_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "USD",
                "exchange_rate": "4.6000",
                "issue_date": "2026-10-12",
                "clear_cash_discount_term": true,
                "lines": [{"description": "Negotiated FX advisory", "quantity": "1", "unit_price": "100.00"}]
            }),
        )
        .await?;
    let ov_upd = ar
        .update_draft(
            db,
            manager,
            1,
            ov_draft.id,
            &json!({"description": "Updated note keeping rate", "exchange_rate": ""}),
        )
        .await?;
    assert_eq!(ov_upd.exchange_rate, Some(dec("4.6000")));
    assert_eq!(ov_upd.rate_type, None);
    assert_eq!(ov_upd.functional_total.amount(), dec("460.00"));
    let ov_inv = ar
        .issue_document_with(db, manager, 1, ov_draft.id, &json!({"exchange_rate": null}))
        .await?;
    assert_eq!(ov_inv.exchange_rate, Some(dec("4.6000")));
    assert_eq!(ov_inv.rate_type, None);
    assert_eq!(ov_inv.functional_total.amount(), dec("460.00"));
    settle_usd(db, ctx, "2026-10-12", Some("4.6000"), ov_inv.id, "100.00").await?;

    // #6: Opening CSV preview caches currencies & spot rates across 30 foreign rows.
    for (from, rate) in [("USD", "4.4000"), ("JPY", "0.0300")] {
        ledger
            .record_exchange_rate(
                db,
                manager,
                1,
                &NewExchangeRate {
                    rate_type: "spot".into(),
                    from_currency: from.into(),
                    to_currency: "MYR".into(),
                    effective_date: date(2026, 9, 1),
                    rate: dec(rate),
                    source: Some("Historical opening reference".into()),
                    note: None,
                },
            )
            .await?;
    }
    let open_batch_id: i64 = {
        let raw = db.get().await?;
        raw.query_one(
            "SELECT id FROM finance_receivables_opening_batches WHERE tenant_id=1 AND company_id=1 AND source_reference='FX-OPEN-2026'",
            &[],
        )
        .await?
        .get(0)
    };
    let scans_before = table_scans(db).await?;
    let mut clean_csv = String::from(
        "source_id,customer_code,document_reference,document_date,due_date,original_total,outstanding,control_account_code,party_kind,item_kind,source_kind,source_system,currency_code,source_tax_facts,exchange_rate,functional_outstanding\n",
    );
    for i in 1..=15 {
        clean_csv.push_str(&format!(
            "BULK-U-{i},{},BU-{i},2026-09-10,2026-10-10,50.00,50.00,1100,company,invoice,invoice,legacy-erp,USD,not_applicable,,220.00\n",
            ctx.cust_us_code
        ));
    }
    for i in 1..=14 {
        clean_csv.push_str(&format!(
            "BULK-J-{i},{},BJ-{i},2026-09-12,2026-10-12,7000,7000,1100,person,invoice,invoice,legacy-erp,JPY,not_applicable,,210.00\n",
            ctx.cust_jp_code
        ));
    }
    clean_csv.push_str(&format!(
        "BULK-U-16,{},BU-16,2026-09-10,2026-10-10,63.64,63.64,1100,company,invoice,invoice,legacy-erp,USD,not_applicable,,280.02\n",
        ctx.cust_us_code
    ));
    clean_csv.push_str(&format!(
        "BULK-CR-1,{},BCR-1,2026-09-10,,0.01,0.01,1100,company,customer_credit,credit_note,legacy-erp,USD,not_applicable,2.0000,0.02\n",
        ctx.cust_us_code
    ));
    let bulk_preview = ctx
        .plans
        .preview(
            db,
            ctx.checker_auth,
            &[PlannedOperation {
                key: "finance.receivables.opening.stage".into(),
                input: json!({
                    "company_id": 1,
                    "source_reference": "FX-OPEN-BULK-PREVIEW",
                    "replaces_batch_id": open_batch_id,
                    "reason": "Verify cached foreign opening preview",
                    "currency_code": "MYR",
                    "series_id": ctx.open_series_id,
                    "part": 1,
                    "part_count": 1,
                    "opening_account_classifications": [{"account_id": ctx.control, "classification": "receivables_control"}],
                    "csv": clean_csv
                }),
            }],
        )
        .await?;
    assert_eq!(
        bulk_preview["results"][0]["valid"], true,
        "bulk opening preview failed: {bulk_preview}"
    );
    let scans_after = table_scans(db).await?;
    let currency_delta = scans_after.0 - scans_before.0;
    let fx_rate_delta = scans_after.1 - scans_before.1;
    assert!(
        currency_delta <= 4,
        "expected cached currency lookups (<= 4 scans for 31 rows), got {currency_delta}"
    );
    assert!(
        fx_rate_delta <= 6,
        "expected cached spot-rate lookups (<= 6 scans for 31 rows), got {fx_rate_delta}"
    );

    // #247/#251 foreign cash-discount regressions: cleared term, taxable invoice, cumulative cap.
    let no_term_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": ctx.inv_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "USD",
                "issue_date": "2026-10-06",
                "clear_cash_discount_term": true,
                "lines": [{"description": "Net-only USD service", "quantity": "1", "unit_price": "50.00"}]
            }),
        )
        .await?;
    let no_term_inv = ar.issue_document(db, manager, 1, no_term_draft.id).await?;
    expect_field(
        ar.record_payment(
            db,
            manager,
            1,
            &json!({
                "series_id": ctx.rct_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "USD",
                "rate_type": "spot",
                "payment_date": "2026-10-12",
                "amount": "49.00",
                "deposit_account_id": ctx.bank,
                "allocations": [{"document_id": no_term_inv.id, "amount": "50.00", "apply_cash_discount": true}]
            }),
        )
        .await,
        "apply_cash_discount",
        "no early-payment cash discount term",
    );
    expect_field(
        ar.record_payment(
            db,
            manager,
            1,
            &json!({
                "series_id": ctx.rct_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "USD",
                "rate_type": "spot",
                "payment_date": "2026-10-12",
                "amount": "49.00",
                "deposit_account_id": ctx.bank,
                "allocations": [{"document_id": no_term_inv.id, "amount": "50.00", "discount_amount": "1.00"}]
            }),
        )
        .await,
        "discount_amount",
        "needs an early-payment cash discount term",
    );
    settle_usd(db, ctx, "2026-10-12", None, no_term_inv.id, "50.00").await?;

    let tax_cd_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": ctx.inv_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "USD",
                "issue_date": "2026-10-06",
                "cash_discount_term_id": ctx.term_2_10_id,
                "lines": [{"description": "Taxable USD service", "quantity": "1", "unit_price": "100.00", "tax_code_id": ctx.tax6_id}]
            }),
        )
        .await?;
    let tax_cd_inv = ar.issue_document(db, manager, 1, tax_cd_draft.id).await?;
    expect_field(
        ar.record_payment(
            db,
            manager,
            1,
            &json!({
                "series_id": ctx.rct_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "USD",
                "rate_type": "spot",
                "payment_date": "2026-10-12",
                "amount": "103.88",
                "deposit_account_id": ctx.bank,
                "allocations": [{"document_id": tax_cd_inv.id, "amount": "106.00", "apply_cash_discount": true}]
            }),
        )
        .await,
        "cash_discount_term_id",
        "taxable",
    );
    settle_usd(db, ctx, "2026-10-12", None, tax_cd_inv.id, "106.00").await?;

    let cap_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": ctx.inv_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "USD",
                "issue_date": "2026-10-06",
                "cash_discount_term_id": ctx.term_2_10_id,
                "lines": [{"description": "Split cap USD invoice", "quantity": "1", "unit_price": "0.51"}]
            }),
        )
        .await?;
    let cap_inv = ar.issue_document(db, manager, 1, cap_draft.id).await?;
    ar.record_payment(
        db,
        manager,
        1,
        &json!({
            "series_id": ctx.rct_series_id,
            "customer_id": ctx.cust_us_id,
            "currency_code": "USD",
            "rate_type": "spot",
            "payment_date": "2026-10-12",
            "amount": "0.24",
            "deposit_account_id": ctx.bank,
            "allocations": [{"document_id": cap_inv.id, "amount": "0.25", "apply_cash_discount": true}]
        }),
    )
    .await?;
    expect_field(
        ar.record_payment(
            db,
            manager,
            1,
            &json!({
                "series_id": ctx.rct_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "USD",
                "rate_type": "spot",
                "payment_date": "2026-10-12",
                "amount": "0.25",
                "deposit_account_id": ctx.bank,
                "allocations": [{"document_id": cap_inv.id, "amount": "0.26", "cash_discount_term_id": ctx.term_2_10_id, "discount_amount": "0.01"}]
            }),
        )
        .await,
        "discount_amount",
        "exceeds",
    );
    expect_field(
        ar.record_payment(
            db,
            manager,
            1,
            &json!({
                "series_id": ctx.rct_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "USD",
                "rate_type": "spot",
                "payment_date": "2026-10-12",
                "amount": "0.26",
                "deposit_account_id": ctx.bank,
                "allocations": [{"document_id": cap_inv.id, "amount": "0.26", "apply_cash_discount": true}]
            }),
        )
        .await,
        "cash_discount_term_id",
        "zero remaining early-payment discount",
    );
    settle_usd(db, ctx, "2026-10-12", None, cap_inv.id, "0.26").await?;

    let write_off_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": ctx.inv_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "USD",
                "exchange_rate": "0.04",
                "issue_date": "2026-10-16",
                "due_date": "2026-10-17",
                "clear_cash_discount_term": true,
                "lines": [{"description": "Write-off rounding proof", "quantity": "1", "unit_price": "1.00"}]
            }),
        )
        .await?;
    let write_off_invoice = ar
        .issue_document(db, manager, 1, write_off_draft.id)
        .await?;
    let proposed = ar
        .submit_write_off(
            db,
            manager,
            1,
            &json!({
                "document_id": write_off_invoice.id,
                "entry_date": "2026-10-20",
                "amount": "0.40",
                "offset_account_id": ctx.write_off_account,
                "reason": "Rounded foreign balance is unlikely to be collected",
                "evidence": "Walkthrough collection assessment"
            }),
        )
        .await?;
    assert_eq!(proposed.functional_amount.amount(), dec("0.02"));
    settle_usd(
        db,
        ctx,
        "2026-10-18",
        Some("0.04"),
        write_off_invoice.id,
        "0.20",
    )
    .await?;
    settle_usd(
        db,
        ctx,
        "2026-10-19",
        Some("0.04"),
        write_off_invoice.id,
        "0.20",
    )
    .await?;
    let approved = ar
        .approve_write_off(
            db,
            ctx.checker,
            1,
            &json!({"write_off_id": proposed.id, "reason": "Independent review completed"}),
        )
        .await?;
    assert_eq!(approved.functional_amount.amount(), dec("0.01"));
    assert_eq!(
        approved.events[0].functional_amount.unwrap().amount(),
        dec("0.01")
    );
    let approved_document = ar
        .get_document(db, manager, 1, write_off_invoice.id)
        .await?;
    assert_eq!(
        approved_document.write_offs[0].functional_amount.amount(),
        dec("0.01")
    );
    let reversed = ar
        .reverse_write_off(
            db,
            ctx.checker,
            1,
            &json!({
                "write_off_id": proposed.id,
                "reversal_date": "2026-10-21",
                "reason": "Customer resumed payment"
            }),
        )
        .await?;
    assert_eq!(reversed.functional_amount.amount(), dec("0.01"));
    settle_usd(
        db,
        ctx,
        "2026-10-22",
        Some("0.04"),
        write_off_invoice.id,
        "0.60",
    )
    .await?;

    let saved_jpy_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": ctx.inv_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "JPY",
                "exchange_rate": "0.03",
                "issue_date": "2026-10-18",
                "clear_cash_discount_term": true,
                "lines": [{"description": "Saved historical JPY draft", "quantity": "1", "unit_price": "10"}]
            }),
        )
        .await?;
    let credited_jpy_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": ctx.inv_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "JPY",
                "exchange_rate": "0.03",
                "issue_date": "2026-10-18",
                "clear_cash_discount_term": true,
                "lines": [{"description": "Historical JPY credit source", "quantity": "1", "unit_price": "10"}]
            }),
        )
        .await?;
    let credited_jpy = ar
        .issue_document(db, manager, 1, credited_jpy_draft.id)
        .await?;
    let receipt_jpy_draft = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": ctx.inv_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "JPY",
                "exchange_rate": "0.03",
                "issue_date": "2026-10-18",
                "clear_cash_discount_term": true,
                "lines": [{"description": "Historical JPY receipt source", "quantity": "1", "unit_price": "10"}]
            }),
        )
        .await?;
    let receipt_jpy = ar
        .issue_document(db, manager, 1, receipt_jpy_draft.id)
        .await?;
    db.get()
        .await?
        .execute("UPDATE currencies SET withdrawn=true WHERE code='JPY'", &[])
        .await?;
    expect_field(
        ar.create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "invoice",
                "series_id": ctx.inv_series_id,
                "customer_id": ctx.cust_us_id,
                "currency_code": "JPY"
            }),
        )
        .await,
        "currency_code",
        "withdrawn",
    );
    let saved_jpy = ar
        .update_draft(
            db,
            manager,
            1,
            saved_jpy_draft.id,
            &json!({"description": "Historical JPY draft remains editable"}),
        )
        .await?;
    assert_eq!(saved_jpy.currency_minor_units, 0);
    let historical_credit = ar
        .create_draft(
            db,
            manager,
            1,
            &json!({
                "kind": "credit_note",
                "series_id": ctx.cn_series_id,
                "customer_id": ctx.cust_us_id,
                "credited_document_id": credited_jpy.id,
                "issue_date": "2026-10-19",
                "lines": [{"description": "Historical JPY credit", "quantity": "1", "unit_price": "10"}]
            }),
        )
        .await?;
    assert_eq!(historical_credit.currency_minor_units, 0);
    ar.issue_document(db, manager, 1, historical_credit.id)
        .await?;
    let historical_receipt = ar
        .record_payment(
            db,
            manager,
            1,
            &json!({
                "series_id": ctx.rct_series_id,
                "customer_id": ctx.cust_us_id,
                "exchange_rate": "0.03",
                "payment_date": "2026-10-20",
                "amount": "10",
                "deposit_account_id": ctx.bank,
                "allocations": [{"document_id": receipt_jpy.id, "amount": "10"}]
            }),
        )
        .await?;
    assert_eq!(historical_receipt.currency_code, "JPY");
    assert_eq!(historical_receipt.currency_minor_units, 0);
    db.get()
        .await?
        .execute(
            "UPDATE currencies SET withdrawn=false WHERE code='JPY'",
            &[],
        )
        .await?;

    let aged_end = ar
        .aged_receivables(db, manager, 1, date(2026, 10, 31), &AgingOptions::default())
        .await?;
    assert_eq!(aged_end.total, dec("9260.00"));
    let tie_final = ar
        .tie_out_control_accounts(db, manager, 1, date(2026, 10, 31), &BalancePins::default())
        .await?;
    assert!(
        tie_final.tied_out,
        "post-regression FX tie-out failed: {tie_final:?}"
    );
    assert_eq!(tie_final.total_difference, Decimal::ZERO);
    Ok(())
}

async fn settle_usd(
    db: &mut Db,
    ctx: &RegressionCtx<'_>,
    pay_date: &str,
    rate: Option<&str>,
    doc_id: i64,
    amount: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut payload = json!({
        "series_id": ctx.rct_series_id,
        "customer_id": ctx.cust_us_id,
        "currency_code": "USD",
        "payment_date": pay_date,
        "amount": amount,
        "deposit_account_id": ctx.bank,
        "allocations": [{"document_id": doc_id, "amount": amount}]
    });
    if let Some(r) = rate {
        payload["exchange_rate"] = json!(r);
    } else {
        payload["rate_type"] = json!("spot");
    }
    ctx.ar.record_payment(db, ctx.manager, 1, &payload).await?;
    Ok(())
}

async fn table_scans(db: &Db) -> Result<(i64, i64), Box<dyn std::error::Error>> {
    let raw = db.get().await?;
    raw.batch_execute("SELECT pg_stat_force_next_flush()")
        .await?;
    let cur: i64 = raw
        .query_one(
            "SELECT COALESCE(seq_scan,0)+COALESCE(idx_scan,0) FROM pg_stat_user_tables WHERE relname='currencies'",
            &[],
        )
        .await?
        .get(0);
    let rates: i64 = raw
        .query_one(
            "SELECT COALESCE(seq_scan,0)+COALESCE(idx_scan,0) FROM pg_stat_user_tables WHERE relname='finance_ledger_exchange_rates'",
            &[],
        )
        .await?
        .get(0);
    Ok((cur, rates))
}
