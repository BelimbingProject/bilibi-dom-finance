//! Opening fixed-asset register with analytical dimensions (`dimension:<code>`).
//! Proves catalog & account-rule validation, dimension-split opening-balance
//! reconciliation (and account-level fallback when the opening TB has no tags),
//! staged batches, preview/asset detail/evidence exposure, depreciation, disposal,
//! reversal, and opening correction.
use super::*;
use bilibi_finance_ledger::{
    DimensionRequirement, DimensionView, MinorUnits, NewDimension, NewDimensionRule,
    NewDimensionValue, OpeningBalances,
};
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use std::collections::HashMap;

pub(super) async fn prove(
    _pool: &bilibi_database_pool::Pool,
    db: &mut Db,
    services: &Services,
) -> Outcome<()> {
    prove_split_reconciliation(db, services).await?;
    prove_untagged_tb_with_tagged_assets(db, services).await?;
    println!("Conversion fixed-asset dimensions proof passed.");
    Ok(())
}

async fn setup_company_with_dimensions(
    db: &mut Db,
    services: &Services,
    company: i64,
    split_tb: bool,
    require_on_asset_accounts: bool,
) -> Outcome<Value> {
    let admin = sign_in(db, services, 1, 4).await?;
    let users = services.get::<bilibi_core::user::UserService>("core/user.accounts")?;
    for user in [1, 4] {
        let assigned = db
            .get()
            .await?
            .query_opt(
                "SELECT id FROM user_desks WHERE tenant_id=1 AND company_id=$1 AND user_id=$2",
                &[&company, &user],
            )
            .await?
            .is_some();
        if !assigned {
            users.set_desk(db, &admin, company, user, true).await?;
        }
    }
    let reviewer = in_company(db, services, 4, company).await?;
    let manager = in_company(db, services, 1, company).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let assets = services.get::<FixedAssets>(bilibi_finance_fixed_assets::SERVICE)?;

    ledger
        .open_book(
            db,
            &reviewer,
            company,
            &NewBook {
                currency_code: "MYR".into(),
                minor_units: 2,
            },
        )
        .await?;
    ledger
        .set_duty_separation(db, &reviewer, company, true, None)
        .await?;
    for (code, name, kind) in [
        ("1000", "Cash at bank", AccountType::Asset),
        ("1200", "Equipment", AccountType::Asset),
        ("1290", "Accumulated depreciation", AccountType::Asset),
        ("3000", "Share capital", AccountType::Equity),
        ("4000", "Disposal gain", AccountType::Income),
        ("5000", "Depreciation expense", AccountType::Expense),
    ] {
        ledger
            .create_account(db, &reviewer, company, &NewAccount::new(code, name, kind))
            .await?;
    }
    ledger
        .open_fiscal_year(
            db,
            &reviewer,
            company,
            &NewFiscalYear {
                start_date: Some(date(2026, 7, 1)),
                end_date: Some(date(2027, 6, 30)),
            },
        )
        .await?;

    let cost_center = ledger
        .create_dimension(
            db,
            &reviewer,
            company,
            &NewDimension::new("cost_center", "Cost center"),
        )
        .await?;
    let hq = ledger
        .create_dimension_value(
            db,
            &reviewer,
            company,
            &NewDimensionValue::new(cost_center.id, "hq", "Headquarters"),
        )
        .await?;
    let branch = ledger
        .create_dimension_value(
            db,
            &reviewer,
            company,
            &NewDimensionValue::new(cost_center.id, "branch", "Branch"),
        )
        .await?;
    let retired = ledger
        .create_dimension_value(
            db,
            &reviewer,
            company,
            &NewDimensionValue::new(cost_center.id, "retired", "Retired center"),
        )
        .await?;
    ledger
        .deactivate_dimension_value(db, &reviewer, company, retired.id)
        .await?;

    let project = ledger
        .create_dimension(
            db,
            &reviewer,
            company,
            &NewDimension::new("project", "Project"),
        )
        .await?;
    let alpha = ledger
        .create_dimension_value(
            db,
            &reviewer,
            company,
            &NewDimensionValue::new(project.id, "alpha", "Alpha"),
        )
        .await?;
    let inactive_dim = ledger
        .create_dimension(
            db,
            &reviewer,
            company,
            &NewDimension::new("old_dim", "Old dimension"),
        )
        .await?;
    ledger
        .create_dimension_value(
            db,
            &reviewer,
            company,
            &NewDimensionValue::new(inactive_dim.id, "v1", "Old value"),
        )
        .await?;
    ledger
        .deactivate_dimension(db, &reviewer, company, inactive_dim.id)
        .await?;

    ledger
        .create_dimension_rule(
            db,
            &reviewer,
            company,
            &NewDimensionRule::for_code_range(
                cost_center.id,
                "5000",
                "5000",
                DimensionRequirement::Required,
            ),
        )
        .await?;
    if require_on_asset_accounts {
        ledger
            .create_dimension_rule(
                db,
                &reviewer,
                company,
                &NewDimensionRule::for_code_range(
                    cost_center.id,
                    "1200",
                    "1290",
                    DimensionRequirement::Required,
                ),
            )
            .await?;
    }
    ledger
        .create_dimension_rule(
            db,
            &reviewer,
            company,
            &NewDimensionRule::for_code_range(
                project.id,
                "1290",
                "1290",
                DimensionRequirement::Forbidden,
            ),
        )
        .await?;

    let tb_csv = if split_tb {
        "source_id,account_code,debit,credit,dimension:cost_center\n\
         cash,1000,10000,,\n\
         eq-hq,1200,7000,,hq\n\
         eq-branch,1200,5000,,branch\n\
         acc-hq,1290,,1000,hq\n\
         acc-branch,1290,,800,branch\n\
         cap,3000,,20200,\n"
    } else {
        "source_id,account_code,debit,credit\n\
         cash,1000,10000,\n\
         eq,1200,12000,\n\
         acc,1290,,1800\n\
         cap,3000,,20200\n"
    };
    bilibi_finance_walkthrough_fixture::initialize_journal_approvals(
        db, services, &manager, company,
    )
    .await?;
    let journal = ledger
        .submit_opening_balances(
            db,
            &manager,
            company,
            &OpeningBalances {
                conversion_date: date(2026, 7, 1),
                currency_code: "MYR".into(),
                source_reference: format!("TB-DIM-{company}"),
                csv: tb_csv.into(),
                replaces_journal_id: None,
            },
        )
        .await?;
    ledger
        .approve_journal(db, &reviewer, company, journal.id)
        .await?;

    let accounts = ledger.list_accounts(db, &reviewer, company).await?;
    let account = |code: &str| {
        accounts
            .iter()
            .find(|a| a.code == code)
            .map(|a| a.id)
            .expect("account")
    };
    let category = assets
        .create_category(
            db,
            &reviewer,
            company,
            "Plant & Equipment",
            &RevisionInput {
                cost_account_id: account("1200"),
                accumulated_account_id: account("1290"),
                expense_account_id: account("5000"),
                gain_account_id: account("4000"),
                loss_account_id: account("5000"),
                assumptions: Assumptions {
                    method: Method::StraightLine,
                    life_months: 120,
                    annual_rate: None,
                },
                reason: "Conversion category".into(),
            },
        )
        .await?;

    Ok(json!({
        "revision_id": category.id,
        "cost_center_id": cost_center.id,
        "hq_id": hq.id,
        "branch_id": branch.id,
        "project_id": project.id,
        "alpha_id": alpha.id,
        "cash": account("1000"),
        "cost": account("1200"),
        "accumulated": account("1290"),
        "expense": account("5000"),
        "gain": account("4000"),
    }))
}

async fn prove_split_reconciliation(db: &mut Db, services: &Services) -> Outcome<()> {
    let company = 12;
    let cfg = setup_company_with_dimensions(db, services, company, true, true).await?;
    let reviewer = in_company(db, services, 4, company).await?;
    let manager = in_company(db, services, 1, company).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let assets = services.get::<FixedAssets>(bilibi_finance_fixed_assets::SERVICE)?;
    let rev = cfg["revision_id"].as_i64().unwrap();
    let hq_id = cfg["hq_id"].as_i64().unwrap();
    let branch_id = cfg["branch_id"].as_i64().unwrap();
    let cost_center_id = cfg["cost_center_id"].as_i64().unwrap();

    let base_header = "source_id,description,category_revision_id,acquisition_date,in_service_date,cost,accumulated_depreciation,remaining_life_months,residual_value";
    let hq_row = format!("asset-hq,HQ Generator,{rev},2025-01-01,2025-01-01,7000,1000,60,0");
    let branch_row = format!("asset-branch,Branch Lathe,{rev},2025-06-01,2025-06-01,5000,800,42,0");

    // Refusal checks: header/catalog/rules/dimension-split reconciliation.
    for (bad_csv, expected) in [
        (
            format!("{base_header},dimension:missing\n{hq_row},hq\n{branch_row},branch\n"),
            "does not have",
        ),
        (
            format!("{base_header},dimension:cost_center,dimension:cost_center\n{hq_row},hq,hq\n"),
            "requires header",
        ),
        (
            format!("{base_header},dimension:old_dim,dimension:cost_center\n{hq_row},v1,hq\n{branch_row},,branch\n"),
            "inactive",
        ),
        (
            format!("{base_header},dimension:cost_center\n{hq_row},nope\n{branch_row},branch\n"),
            "is not a value",
        ),
        (
            format!("{base_header},dimension:cost_center\n{hq_row},retired\n{branch_row},branch\n"),
            "inactive value",
        ),
        (
            format!("{base_header},dimension:cost_center\n{hq_row},\n{branch_row},branch\n"),
            "is required",
        ),
        (
            format!("{base_header}\n{hq_row}\n{branch_row}\n"),
            "is required",
        ),
        (
            format!("{base_header},dimension:cost_center,dimension:project\n{hq_row},hq,alpha\n{branch_row},branch,\n"),
            "is forbidden",
        ),
        // Same account totals (12000 cost, 1800 accum), wrong cost-center split: refused!
        (
            format!("{base_header},dimension:cost_center\nasset-hq,HQ Generator,{rev},2025-01-01,2025-01-01,6000,1000,50,0,hq\nasset-branch,Branch Lathe,{rev},2025-06-01,2025-06-01,6000,800,52,0,branch\n"),
            "cost_center: hq",
        ),
    ] {
        let err = assets
            .import_opening_register(
                db,
                &reviewer,
                company,
                &json!({"source_reference":"BAD-DIM","currency_code":"MYR","csv":bad_csv}),
            )
            .await
            .unwrap_err();
        let msg = format!("{err:?}");
        assert!(msg.contains(expected), "expected {expected:?} in {msg}");
    }
    println!("PASS: opening asset register refused invalid headers, inactive/unknown values, account rules and split mismatches");

    // Staged batches: batch header mismatch & immediate dimension check on stage.
    let good_header = format!("{base_header},dimension:cost_center");
    let part1_csv = format!("{good_header}\n{hq_row},hq\n");
    let part2_csv = format!("{good_header}\n{branch_row},branch\n");
    assets
        .stage_opening_import(
            db,
            &manager,
            company,
            &json!({"source_reference":"DIM-STAGED","currency_code":"MYR","part":1,"part_count":2,"csv":part1_csv}),
        )
        .await?;
    assert!(assets
        .stage_opening_import(
            db,
            &manager,
            company,
            &json!({"source_reference":"DIM-STAGED","currency_code":"MYR","part":2,"part_count":2,"csv":format!("{base_header}\n{branch_row}\n")}),
        )
        .await
        .is_err());
    assert!(assets
        .stage_opening_import(
            db,
            &manager,
            company,
            &json!({"source_reference":"DIM-STAGED","currency_code":"MYR","part":2,"part_count":2,"csv":format!("{good_header}\n{branch_row},unknown\n")}),
        )
        .await
        .is_err());
    assets
        .stage_opening_import(
            db,
            &manager,
            company,
            &json!({"source_reference":"DIM-STAGED","currency_code":"MYR","part":2,"part_count":2,"csv":part2_csv}),
        )
        .await?;
    println!("PASS: staged dimension batches validated");

    // Preview through reviewed operation contract + UI modal proof.
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let Handler::SafeWrite(import_handler) = registry.operations
        ["finance.fixed_assets.opening.import"]
        .definition
        .handler
    else {
        panic!("opening.import must be SafeWrite");
    };
    let reconcile_input = json!({"company_id":company,"source_reference":"DIM-STAGED","currency_code":"MYR","csv":"","staged":true});
    {
        let raw = db.get_mut().await?;
        let tx = ledger
            .write(
                raw,
                &reviewer,
                company,
                &[bilibi_finance_fixed_assets::ACQUIRE],
                "walkthrough.fa-dim-preview",
            )
            .await?;
        let preview = import_handler
            .preview(tx.sql(), &reviewer, &reconcile_input)
            .await?
            .envelope("finance.fixed_assets.opening.import");
        let changes = &preview["result"]["changes"];
        assert_eq!(changes["tagged_rows"], 2);
        assert_eq!(
            changes["rows"][0]["dimensions"][0]["dimension_code"],
            "cost_center"
        );
        assert_eq!(changes["rows"][0]["dimensions"][0]["value_code"], "hq");
        assert_eq!(changes["rows"][1]["dimensions"][0]["value_code"], "branch");
        let rec = changes["reconciliation"].as_array().unwrap();
        assert_eq!(rec.len(), 4);
        assert!(rec.iter().all(|r| r["difference"] == "0"));
        tx.rollback().await?;
    }

    // Mounted UI preview + detail check.
    let units = MinorUnits::new(2).unwrap();
    let pages = services.get::<PageService<bilibi_tenancy::Scope, bilibi_database::Error>>(
        "finance/fixed_assets.pages",
    )?;
    let token = services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(
            db,
            "admin@example.test",
            bilibi_finance_walkthrough_fixture::PASSWORD,
        )
        .await?
        .token;
    let mut reg_page = pages
        .0
        .mount(PageRequest {
            db,
            operation: "register",
            scope: Some(&reviewer),
            path: &HashMap::new(),
            query: &HashMap::from([("opening".into(), "1".into())]),
            body: &[],
            framed: true,
        })
        .await?
        .expect("register page");
    reg_page
        .update(LiveRequest {
            db,
            scope: &reviewer,
            credential: &token,
            input: LiveInput::Refresh,
        })
        .await?;
    let preview_ui = reg_page
        .update(LiveRequest {
            db,
            scope: &reviewer,
            credential: &token,
            input: LiveInput::Event(&json!({
                "type": "preview_opening",
                "conversion[mode]": "reconcile",
                "conversion[source_reference]": "DIM-STAGED",
                "conversion[currency_code]": "MYR",
                "conversion[csv]": "",
            })),
        })
        .await?;
    assert!(
        preview_ui.html.contains("conversion-rows-split")
            && preview_ui.html.contains("conversion-balances-split")
            && preview_ui.html.contains("Cost center: Headquarters (hq)"),
        "UI preview did not render dimensions"
    );

    // Commit staged opening import via facade.
    println!("PASS: contract + UI preview passed");
    assets
        .import_opening_register(db, &reviewer, company, &reconcile_input)
        .await?;
    println!("PASS: committed staged import");

    // Check AssetDetail, evidence datasets, and Asset detail UI page.
    let report = assets
        .register_report(
            db,
            &reviewer,
            company,
            date(2026, 7, 1),
            &ReportPins::default(),
        )
        .await?;
    assert_eq!(report.rows.len(), 2);
    let hq_asset = &report.rows[0].asset;
    let branch_asset = &report.rows[1].asset;
    assert_eq!(hq_asset.dimensions[0].dimension_id, cost_center_id);
    assert_eq!(hq_asset.dimensions[0].value_id, hq_id);
    assert_eq!(branch_asset.dimensions[0].value_id, branch_id);

    let detail = assets
        .get_asset(db, &reviewer, company, hq_asset.id)
        .await?;
    assert_eq!(
        detail.opening.as_ref().unwrap()["dimensions"][0]["value_code"],
        "hq"
    );

    let asset_ev = assets
        .evidence_page(db, &reviewer, company, "asset", Some(50), None)
        .await?;
    assert!(asset_ev
        .rows
        .iter()
        .any(|r| r["dimensions"][0]["value_id"] == hq_id));
    let item_ev = assets
        .evidence_page(db, &reviewer, company, "opening_item", Some(50), None)
        .await?;
    assert!(item_ev
        .rows
        .iter()
        .any(|r| r["source_facts"]["dimensions"][0]["value_code"] == "hq"));

    let mut detail_page = pages
        .0
        .mount(PageRequest {
            db,
            operation: "asset",
            scope: Some(&reviewer),
            path: &HashMap::from([("id".into(), hq_asset.id.to_string())]),
            query: &HashMap::new(),
            body: &[],
            framed: true,
        })
        .await?
        .expect("asset detail page");
    let detail_html = detail_page
        .update(LiveRequest {
            db,
            scope: &reviewer,
            credential: &token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(
        detail_html.html.contains("Cost center") && detail_html.html.contains("Headquarters (hq)"),
        "asset detail page missing dimension"
    );

    println!("PASS: asset detail UI page rendered dimensions");
    // Depreciation run keeps each asset's cost center on expense & accumulated lines.
    let run = assets
        .depreciate(db, &reviewer, company, date(2026, 7, 1))
        .await?;
    let dep_entry = ledger
        .get_entry(db, &reviewer, company, run.entry_id.unwrap())
        .await?;
    assert!(dep_entry.lines.iter().any(|l| {
        l.account_id == cfg["expense"].as_i64().unwrap()
            && l.debit.shown(units) == "100.00"
            && l.dimensions.iter().any(|d| d.value_id == hq_id)
    }));
    assert!(dep_entry.lines.iter().any(|l| {
        l.account_id == cfg["expense"].as_i64().unwrap()
            && l.debit.shown(units) == "100.00"
            && l.dimensions.iter().any(|d| d.value_id == branch_id)
    }));
    let dim_tb = {
        let client = db.get().await?;
        ledger
            .trial_balance_by_dimension_on(
                &**client,
                &reviewer,
                company,
                date(2026, 7, 31),
                None,
                &DimensionView {
                    filters: Vec::new(),
                    breakdown: Some("cost_center".into()),
                },
            )
            .await?
    };
    let exp_row = dim_tb
        .rows
        .iter()
        .find(|r| r.account.code == "5000")
        .expect("expense row");
    assert_eq!(exp_row.total.debit_balance.shown(units), "200.00");

    // Disposal carries HQ cost center on cost, accumulated and gain lines.
    let disposal = assets
        .dispose(
            db,
            &reviewer,
            company,
            hq_asset.id,
            &DisposalInput {
                event: EventInput {
                    effective_date: date(2026, 7, 31),
                    reason: "Sell HQ generator".into(),
                },
                proceeds: Money::parse("6500.00", units)?,
                settlement_account_id: Some(cfg["cash"].as_i64().unwrap()),
            },
        )
        .await?;
    let disp_entry = ledger
        .get_entry(db, &reviewer, company, disposal.entry_id.unwrap())
        .await?;
    assert!(disp_entry.lines.iter().any(|l| {
        l.account_id == cfg["gain"].as_i64().unwrap()
            && l.dimensions.iter().any(|d| d.value_id == hq_id)
    }));
    println!("PASS: depreciation & disposal carried cost centers");

    // Reverse disposal and run, then correct opening register and verify dimensions stay.
    assets
        .reverse_disposal(
            db,
            &reviewer,
            company,
            hq_asset.id,
            &EventInput {
                effective_date: date(2026, 7, 31),
                reason: "Reverse disposal for correction".into(),
            },
        )
        .await?;
    assets
        .reverse_run(
            db,
            &reviewer,
            company,
            run.id,
            &EventInput {
                effective_date: date(2026, 7, 31),
                reason: "Reverse July depreciation for opening correction".into(),
            },
        )
        .await?;

    let batch_id = assets
        .evidence_page(db, &reviewer, company, "opening_batch", Some(10), None)
        .await?
        .rows[0]["id"]
        .as_i64()
        .unwrap();
    let corr_csv = format!(
        "{good_header}\nasset-hq,HQ Generator,{rev},2025-01-01,2025-01-01,7000,1000,120,0,hq\n{branch_row},branch\n"
    );
    assets
        .stage_opening_import(
            db,
            &manager,
            company,
            &json!({"source_reference":"DIM-CORR","currency_code":"MYR","replaces_batch_id":batch_id,"reason":"Fix HQ remaining life","part":1,"part_count":1,"csv":corr_csv}),
        )
        .await?;
    assets
        .import_opening_register(
            db,
            &reviewer,
            company,
            &json!({"source_reference":"DIM-CORR","currency_code":"MYR","staged":true}),
        )
        .await?;
    let aug_run = assets
        .depreciate(db, &reviewer, company, date(2026, 8, 1))
        .await?;
    let aug_entry = ledger
        .get_entry(db, &reviewer, company, aug_run.entry_id.unwrap())
        .await?;
    // HQ: 6000 / 120 = 50/month * 2 (July catch-up + August) = 100.00; Branch: 4200 / 42 = 100 * 2 = 200.00.
    assert!(aug_entry.lines.iter().any(|l| {
        l.account_id == cfg["expense"].as_i64().unwrap()
            && l.debit.shown(units) == "100.00"
            && l.dimensions.iter().any(|d| d.value_id == hq_id)
    }));
    assert!(aug_entry.lines.iter().any(|l| {
        l.account_id == cfg["expense"].as_i64().unwrap()
            && l.debit.shown(units) == "200.00"
            && l.dimensions.iter().any(|d| d.value_id == branch_id)
    }));
    Ok(())
}

async fn prove_untagged_tb_with_tagged_assets(db: &mut Db, services: &Services) -> Outcome<()> {
    let company = 13;
    let cfg = setup_company_with_dimensions(db, services, company, false, false).await?;
    let reviewer = in_company(db, services, 4, company).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let assets = services.get::<FixedAssets>(bilibi_finance_fixed_assets::SERVICE)?;
    let rev = cfg["revision_id"].as_i64().unwrap();
    let hq_id = cfg["hq_id"].as_i64().unwrap();
    let branch_id = cfg["branch_id"].as_i64().unwrap();

    // Opening TB has no dimensions on 1200/1290, while CSV tags HQ and Branch.
    let csv = format!(
        "source_id,description,category_revision_id,acquisition_date,in_service_date,cost,accumulated_depreciation,remaining_life_months,residual_value,dimension:cost_center\n\
         asset-hq,HQ Asset,{rev},2025-01-01,2025-01-01,7000,1000,60,0,hq\n\
         asset-branch,Branch Asset,{rev},2025-06-01,2025-06-01,5000,800,42,0,branch\n"
    );
    assets
        .import_opening_register(
            db,
            &reviewer,
            company,
            &json!({"source_reference":"UNTAGGED-TB","currency_code":"MYR","csv":csv}),
        )
        .await?;
    let run = assets
        .depreciate(db, &reviewer, company, date(2026, 7, 1))
        .await?;
    let entry = ledger
        .get_entry(db, &reviewer, company, run.entry_id.unwrap())
        .await?;
    assert!(entry.lines.iter().any(|l| {
        l.account_id == cfg["expense"].as_i64().unwrap()
            && l.dimensions.iter().any(|d| d.value_id == hq_id)
    }));
    assert!(entry.lines.iter().any(|l| {
        l.account_id == cfg["expense"].as_i64().unwrap()
            && l.dimensions.iter().any(|d| d.value_id == branch_id)
    }));
    Ok(())
}
