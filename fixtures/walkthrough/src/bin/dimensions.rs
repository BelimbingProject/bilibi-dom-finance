//! Disposable walkthrough proof for analytical dimensions in `finance/ledger`:
//! dimension catalog, values (including deactivation), account-kind and
//! account-code-range rules (required/optional/forbidden, invalid range,
//! duplicate kind and overlap refusals), rule evaluation & line tag
//! validation, archived company read/write boundary, PostgreSQL immutability
//! and overlap guards, evidence dataset & Auditor Pack inclusion, reviewed
//! agent contracts, and live browser pages (`/finance/ledger/dimensions` and
//! `/finance/ledger/dimensions/{id}`).
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::Error;
use bilibi_finance_ledger::{
    AccountType, DimensionChange, DimensionRequirement, DimensionRuleChange, DimensionRuleTarget,
    DimensionValueChange, Ledger, LedgerError, LineDimensionTag, NewDimension, NewDimensionRule,
    NewDimensionValue,
};
use bilibi_finance_reports::Reports;
use bilibi_finance_walkthrough_fixture::{
    attachments::configure_storage, install, sign_in, without_step_up, COMPANY,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use jiff::civil::date;
use serde_json::json;
use std::{
    collections::HashMap,
    io::{Cursor, Read},
    os::unix::fs::PermissionsExt,
};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reports_roles!();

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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4379".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    without_step_up(&app.services)?;
    let services = &app.services;
    let installed = install(db, services).await?;

    let manager = sign_in(db, services, 1, 1).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;

    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|a| a.code == code)
            .unwrap_or_else(|| panic!("missing fixture account {code}"))
            .id
    };
    let acc_cash = account("1000"); // Asset
    let acc_sales = account("4000"); // Income
    let acc_cogs = account("5000"); // Expense
    let acc_bank_chg = account("6000"); // Expense

    println!("== 1. Analytical dimension catalog");
    let cost_center = ledger
        .create_dimension(
            db,
            &manager,
            COMPANY,
            &NewDimension::new("cost_center", "Cost center")
                .described("Operating unit responsible for revenue or cost"),
        )
        .await?;
    assert_eq!(cost_center.code, "cost_center");
    assert_eq!(cost_center.name, "Cost center");
    assert!(cost_center.is_active);

    let department = ledger
        .create_dimension(
            db,
            &manager,
            COMPANY,
            &NewDimension::new("department", "Department").described("Internal business function"),
        )
        .await?;
    let project = ledger
        .create_dimension(
            db,
            &manager,
            COMPANY,
            &NewDimension::new("project", "Project"),
        )
        .await?;

    // Duplicate code (case-folded), invalid code, blank name, and viewer refusals.
    assert!(matches!(
        ledger
            .create_dimension(db, &manager, COMPANY, &NewDimension::new("COST_CENTER", "Dup"))
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "code")
    ));
    assert!(matches!(
        ledger
            .create_dimension(db, &manager, COMPANY, &NewDimension::new("123bad", "Bad"))
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "code")
    ));
    assert!(matches!(
        ledger
            .create_dimension(db, &manager, COMPANY, &NewDimension::new("region", "   "))
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "name")
    ));
    assert!(matches!(
        ledger
            .create_dimension(db, &viewer, COMPANY, &NewDimension::new("region", "Region"))
            .await,
        Err(LedgerError::Unauthorized)
    ));

    // Update label/description and deactivate/reactivate `project`.
    let project = ledger
        .update_dimension(
            db,
            &manager,
            COMPANY,
            project.id,
            &DimensionChange {
                name: Some("Client project".into()),
                description: Some(Some("Billable project tracking".into())),
                is_active: Some(false),
            },
        )
        .await?;
    assert!(!project.is_active);
    assert_eq!(project.name, "Client project");

    // Viewer reads all dimensions; active_only excludes inactive `project`.
    let all_dims = ledger.list_dimensions(db, &viewer, COMPANY, false).await?;
    assert_eq!(all_dims.len(), 3);
    let active_dims = ledger.list_dimensions(db, &viewer, COMPANY, true).await?;
    assert_eq!(active_dims.len(), 2);

    println!("== 2. Dimension values & deactivation");
    let cc_sales = ledger
        .create_dimension_value(
            db,
            &manager,
            COMPANY,
            &NewDimensionValue::new(cost_center.id, "CC-100", "Sales")
                .described("Commercial and sales team"),
        )
        .await?;
    let cc_ops = ledger
        .create_dimension_value(
            db,
            &manager,
            COMPANY,
            &NewDimensionValue::new(cost_center.id, "CC-200", "Operations"),
        )
        .await?;
    let dept_fin = ledger
        .create_dimension_value(
            db,
            &manager,
            COMPANY,
            &NewDimensionValue::new(department.id, "DEPT-FIN", "Finance"),
        )
        .await?;

    // Case-insensitive duplicate code refusal and inactive dimension refusal.
    assert!(matches!(
        ledger
            .create_dimension_value(
                db,
                &manager,
                COMPANY,
                &NewDimensionValue::new(cost_center.id, "cc-100", "Duplicate case"),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "code")
    ));
    assert!(matches!(
        ledger
            .create_dimension_value(
                db,
                &manager,
                COMPANY,
                &NewDimensionValue::new(project.id, "PRJ-1", "Blocked inactive"),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "dimension_id")
    ));

    // Deactivate CC-200: still readable historically, excluded from active_only.
    let cc_ops = ledger
        .deactivate_dimension_value(db, &manager, COMPANY, cc_ops.id)
        .await?;
    assert!(!cc_ops.is_active);
    assert_eq!(
        ledger
            .list_dimension_values(db, &viewer, COMPANY, cost_center.id, false)
            .await?
            .len(),
        2
    );
    assert_eq!(
        ledger
            .list_dimension_values(db, &viewer, COMPANY, cost_center.id, true)
            .await?
            .len(),
        1
    );
    assert_eq!(
        ledger
            .get_dimension_value(db, &viewer, COMPANY, cc_ops.id)
            .await?
            .code,
        "CC-200"
    );

    println!("== 3. Account-kind & account-range rules & refusals");
    // Cost center: required on all expenses (priority 100), optional on 6000..6099 (priority 200),
    // forbidden on assets (priority 100), optional on 4000..4999 (priority 100).
    let r_cc_expense = ledger
        .create_dimension_rule(
            db,
            &manager,
            COMPANY,
            &NewDimensionRule::for_account_kind(
                cost_center.id,
                AccountType::Expense,
                DimensionRequirement::Required,
            ),
        )
        .await?;
    let r_cc_bank_override = ledger
        .create_dimension_rule(
            db,
            &manager,
            COMPANY,
            &NewDimensionRule::for_code_range(
                cost_center.id,
                "6000",
                "6099",
                DimensionRequirement::Optional,
            )
            .with_priority(200),
        )
        .await?;
    let r_cc_asset_forbid = ledger
        .create_dimension_rule(
            db,
            &manager,
            COMPANY,
            &NewDimensionRule::for_account_kind(
                cost_center.id,
                AccountType::Asset,
                DimensionRequirement::Forbidden,
            ),
        )
        .await?;
    let r_dept_cogs = ledger
        .create_dimension_rule(
            db,
            &manager,
            COMPANY,
            &NewDimensionRule::for_code_range(
                department.id,
                "5000",
                "5999",
                DimensionRequirement::Required,
            ),
        )
        .await?;
    assert_eq!(r_cc_expense.requirement, DimensionRequirement::Required);
    assert_eq!(r_cc_bank_override.priority, 200);
    assert_eq!(
        r_cc_asset_forbid.requirement,
        DimensionRequirement::Forbidden
    );
    assert_eq!(r_dept_cogs.account_code_from.as_deref(), Some("5000"));

    // Invalid range refusal (from > to).
    assert!(matches!(
        ledger
            .create_dimension_rule(
                db,
                &manager,
                COMPANY,
                &NewDimensionRule::for_code_range(
                    cost_center.id,
                    "5999",
                    "5000",
                    DimensionRequirement::Required,
                ),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "account_code_to")
    ));
    // Duplicate account_kind refusal.
    assert!(matches!(
        ledger
            .create_dimension_rule(
                db,
                &manager,
                COMPANY,
                &NewDimensionRule::for_account_kind(
                    cost_center.id,
                    AccountType::Expense,
                    DimensionRequirement::Optional,
                ),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "account_kind")
    ));
    // Overlapping code range refusals (boundary overlap, containment, exact duplicate).
    for (from, to) in [("5900", "6000"), ("6050", "6200"), ("6000", "6099")] {
        assert!(matches!(
            ledger
                .create_dimension_rule(
                    db,
                    &manager,
                    COMPANY,
                    &NewDimensionRule::for_code_range(
                        cost_center.id,
                        from,
                        to,
                        DimensionRequirement::Required,
                    ),
                )
                .await,
            Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "account_code_from")
        ));
    }
    // Priority out-of-range refusal.
    assert!(matches!(
        ledger
            .create_dimension_rule(
                db,
                &manager,
                COMPANY,
                &NewDimensionRule::for_code_range(
                    cost_center.id,
                    "4000",
                    "4999",
                    DimensionRequirement::Optional,
                )
                .with_priority(0),
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "priority")
    ));

    // Create, update, and delete a temporary income rule.
    let temp_rule = ledger
        .create_dimension_rule(
            db,
            &manager,
            COMPANY,
            &NewDimensionRule::for_code_range(
                cost_center.id,
                "4000",
                "4099",
                DimensionRequirement::Optional,
            ),
        )
        .await?;
    let updated_temp = ledger
        .update_dimension_rule(
            db,
            &manager,
            COMPANY,
            temp_rule.id,
            &DimensionRuleChange {
                target: Some(DimensionRuleTarget::AccountCodeRange {
                    account_code_from: "4000".into(),
                    account_code_to: "4199".into(),
                }),
                requirement: Some(DimensionRequirement::Required),
                priority: Some(150),
            },
        )
        .await?;
    assert_eq!(updated_temp.requirement, DimensionRequirement::Required);
    assert_eq!(updated_temp.priority, 150);
    // Refuses updating temp_rule to overlap 6000..6099.
    assert!(matches!(
        ledger
            .update_dimension_rule(
                db,
                &manager,
                COMPANY,
                temp_rule.id,
                &DimensionRuleChange {
                    target: Some(DimensionRuleTarget::AccountCodeRange {
                        account_code_from: "6050".into(),
                        account_code_to: "6150".into(),
                    }),
                    ..DimensionRuleChange::default()
                },
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.field == "account_code_from")
    ));
    ledger
        .delete_dimension_rule(db, &manager, COMPANY, temp_rule.id)
        .await?;

    println!("== 4. Rule evaluation & line tag validation");
    // 5000 (Expense): cost_center required (kind), department required (5000..5999).
    let reqs_cogs = ledger
        .required_dimensions_for_account(db, &viewer, COMPANY, acc_cogs)
        .await?;
    assert_eq!(reqs_cogs.len(), 2);
    assert_eq!(reqs_cogs[0].dimension_code, "cost_center");
    assert_eq!(reqs_cogs[1].dimension_code, "department");

    // 6000 (Expense): cost_center overridden to optional by 6000..6099 (priority 200);
    // department defaults to optional (outside 5000..5999).
    let eval_bank = ledger
        .account_dimension_requirements(db, &viewer, COMPANY, acc_bank_chg)
        .await?;
    assert_eq!(eval_bank.len(), 2);
    assert_eq!(eval_bank[0].dimension_code, "cost_center");
    assert_eq!(eval_bank[0].requirement, DimensionRequirement::Optional);
    assert_eq!(eval_bank[0].matched_rule_id, Some(r_cc_bank_override.id));
    assert_eq!(eval_bank[1].dimension_code, "department");
    assert_eq!(eval_bank[1].requirement, DimensionRequirement::Optional);
    assert_eq!(eval_bank[1].matched_rule_id, None);

    // 1000 (Asset): cost_center forbidden; 4000 (Income): both optional.
    let eval_cash = ledger
        .account_dimension_requirements(db, &viewer, COMPANY, acc_cash)
        .await?;
    assert_eq!(eval_cash[0].requirement, DimensionRequirement::Forbidden);
    let eval_sales = ledger
        .account_dimension_requirements(db, &viewer, COMPANY, acc_sales)
        .await?;
    assert!(eval_sales
        .iter()
        .all(|r| r.requirement == DimensionRequirement::Optional));

    // Line tag validation: valid tags pass on 5000.
    ledger
        .validate_line_dimensions(
            db,
            &viewer,
            COMPANY,
            acc_cogs,
            &[
                LineDimensionTag {
                    dimension_id: cost_center.id,
                    value_id: cc_sales.id,
                },
                LineDimensionTag {
                    dimension_id: department.id,
                    value_id: dept_fin.id,
                },
            ],
        )
        .await?;
    // Missing required department on 5000 fails.
    assert!(matches!(
        ledger
            .validate_line_dimensions(
                db,
                &viewer,
                COMPANY,
                acc_cogs,
                &[LineDimensionTag {
                    dimension_id: cost_center.id,
                    value_id: cc_sales.id,
                }],
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.message.contains("Department is required"))
    ));
    // Forbidden cost_center on 1000 fails.
    assert!(matches!(
        ledger
            .validate_line_dimensions(
                db,
                &viewer,
                COMPANY,
                acc_cash,
                &[LineDimensionTag {
                    dimension_id: cost_center.id,
                    value_id: cc_sales.id,
                }],
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.message.contains("Cost center is forbidden"))
    ));
    // Inactive value CC-200 fails.
    assert!(matches!(
        ledger
            .validate_line_dimensions(
                db,
                &viewer,
                COMPANY,
                acc_sales,
                &[LineDimensionTag {
                    dimension_id: cost_center.id,
                    value_id: cc_ops.id,
                }],
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.message.contains("CC-200 is inactive"))
    ));
    // Value belonging to wrong dimension fails.
    assert!(matches!(
        ledger
            .validate_line_dimensions(
                db,
                &viewer,
                COMPANY,
                acc_sales,
                &[LineDimensionTag {
                    dimension_id: cost_center.id,
                    value_id: dept_fin.id,
                }],
            )
            .await,
        Err(LedgerError::Invalid(ref e)) if e.iter().any(|f| f.message.contains("does not belong"))
    ));

    println!("== 5. Archived company read/write boundary");
    let co2_dim = ledger
        .create_dimension(db, &admin, 2, &NewDimension::new("branch", "Branch"))
        .await?;
    let co2_val = ledger
        .create_dimension_value(
            db,
            &admin,
            2,
            &NewDimensionValue::new(co2_dim.id, "BR-01", "Headquarters"),
        )
        .await?;
    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='archived' WHERE id=2 AND tenant_id=1",
            &[],
        )
        .await?;
    assert!(matches!(
        ledger
            .create_dimension(db, &admin, 2, &NewDimension::new("region", "Region"))
            .await,
        Err(LedgerError::CompanyArchived)
    ));
    assert!(matches!(
        ledger
            .update_dimension_value(
                db,
                &admin,
                2,
                co2_val.id,
                &DimensionValueChange {
                    is_active: Some(false),
                    ..DimensionValueChange::default()
                },
            )
            .await,
        Err(LedgerError::CompanyArchived)
    ));
    // Historical reads still succeed on archived company.
    assert_eq!(ledger.list_dimensions(db, &admin, 2, false).await?.len(), 1);
    assert_eq!(
        ledger
            .list_dimension_values(db, &admin, 2, co2_dim.id, false)
            .await?
            .len(),
        1
    );
    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='active' WHERE id=2 AND tenant_id=1",
            &[],
        )
        .await?;

    println!("== 6. PostgreSQL integrity & immutability guards");
    {
        let client = db.get().await?;
        // Dimensions and values cannot be hard-deleted or have their code mutated.
        assert!(client
            .execute(
                "DELETE FROM finance_ledger_dimensions WHERE id=$1",
                &[&cost_center.id]
            )
            .await
            .is_err());
        assert!(client
            .execute(
                "DELETE FROM finance_ledger_dimension_values WHERE id=$1",
                &[&cc_sales.id]
            )
            .await
            .is_err());
        assert!(client
            .execute(
                "UPDATE finance_ledger_dimensions SET code='mutated' WHERE id=$1",
                &[&cost_center.id],
            )
            .await
            .is_err());
        assert!(client
            .execute(
                "UPDATE finance_ledger_dimension_values SET code='MUT' WHERE id=$1",
                &[&cc_sales.id],
            )
            .await
            .is_err());
        // Direct SQL cannot insert reversed range or overlapping range.
        assert!(client
            .execute(
                "INSERT INTO finance_ledger_dimension_rules \
                 (tenant_id,company_id,dimension_id,account_code_from,account_code_to,requirement,priority,created_by_user_id) \
                 VALUES (1,$1,$2,'7000','6000','required',100,1)",
                &[&COMPANY, &cost_center.id],
            )
            .await
            .is_err());
        assert!(client
            .execute(
                "INSERT INTO finance_ledger_dimension_rules \
                 (tenant_id,company_id,dimension_id,account_code_from,account_code_to,requirement,priority,created_by_user_id) \
                 VALUES (1,$1,$2,'6050','6150','required',100,1)",
                &[&COMPANY, &cost_center.id],
            )
            .await
            .is_err());
    }

    println!("== 7. Evidence datasets & Auditor Pack inclusion");
    let datasets = Ledger::evidence_datasets();
    assert!(datasets.contains(&"dimension"));
    assert!(datasets.contains(&"dimension_value"));
    assert!(datasets.contains(&"dimension_rule"));
    assert_eq!(
        ledger
            .evidence_page(db, &viewer, COMPANY, "dimension", None, None)
            .await?
            .rows
            .len(),
        3
    );
    assert_eq!(
        ledger
            .evidence_page(db, &viewer, COMPANY, "dimension_value", None, None)
            .await?
            .rows
            .len(),
        3
    );
    assert_eq!(
        ledger
            .evidence_page(db, &viewer, COMPANY, "dimension_rule", None, None)
            .await?
            .rows
            .len(),
        4
    );
    if let Ok(pack_dir) = std::env::var("AUDITOR_PACK_PROOF_DIR") {
        let storage = format!("{pack_dir}/artifacts");
        std::fs::create_dir_all(&storage)?;
        std::fs::set_permissions(&storage, std::fs::Permissions::from_mode(0o700))?;
        configure_storage(db, services, &admin, &storage).await?;
        let reports = services.get::<Reports>(bilibi_finance_reports::SERVICE)?;
        let pack = reports
            .export_auditor_pack(db, &manager, COMPANY, date(2026, 3, 31))
            .await?;
        let bytes = reports
            .read_auditor_pack(db, &manager, COMPANY, &pack.id)
            .await?;
        let mut zip = zip::ZipArchive::new(Cursor::new(&bytes.bytes))?;
        let mut names = Vec::new();
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            let name = entry.name()?.into_owned();
            if name.contains("line_dimension") {
                let mut text = String::new();
                entry.read_to_string(&mut text)?;
                let header = text.lines().next().unwrap_or("");
                assert!(
                    header.split(',').any(|column| column == "dimension_id")
                        && header
                            .split(',')
                            .any(|column| column == "dimension_value_id"),
                    "expected an identifier header in {name}"
                );
            } else if name.contains("dimension") {
                let mut text = String::new();
                entry.read_to_string(&mut text)?;
                assert!(text.lines().count() >= 4, "expected rows in {name}");
            }
            names.push(name);
        }
        assert!(names.iter().any(|n| n.ends_with("dimension.csv")));
        assert!(names.iter().any(|n| n.ends_with("dimension_value.csv")));
        assert!(names.iter().any(|n| n.ends_with("dimension_rule.csv")));
        assert!(names
            .iter()
            .any(|n| n.ends_with("entry_line_dimension.csv")));
        assert!(names
            .iter()
            .any(|n| n.ends_with("journal_line_dimension.csv")));
    }

    println!("== 8. Reviewed agent contracts & live browser pages");
    let login = services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(
            db,
            "manager@example.test",
            bilibi_finance_walkthrough_fixture::PASSWORD,
        )
        .await?;
    assert!(!login.pending);
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let created = contracts
        .submit(
            db,
            &Call {
                scope: &manager,
                credential: &login.token,
                service: "finance/ledger.pages",
                event: "create_dimension",
                contract: "finance.ledger.dimension.create",
            },
            json!({
                "company_id": COMPANY,
                "code": "region",
                "name": "Region",
                "description": "Geographic sales region"
            }),
        )
        .await?;
    assert_eq!(created["result"]["record"]["code"], "region");

    let eval_read = contracts
        .read(
            db,
            &viewer,
            "finance.ledger.dimension.evaluate",
            &json!({
                "company_id": COMPANY,
                "account_id": acc_cogs,
                "tags": [
                    {"dimension_id": cost_center.id, "value_id": cc_sales.id},
                    {"dimension_id": department.id, "value_id": dept_fin.id}
                ]
            }),
        )
        .await?;
    assert_eq!(eval_read["result"]["validation"]["valid"], true);

    let pages = services.get::<PageService<Scope, Error>>("finance/ledger.pages")?;
    let mut list_state = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&manager),
            operation: "dimensions",
            path: &HashMap::new(),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .expect("dimensions live state");
    let list_html = list_state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(list_html.html.contains("Cost center"));
    assert!(list_html.html.contains("Department"));
    assert!(list_html.html.contains("Region"));
    assert!(list_html.html.contains("Preview account rules"));
    assert!(list_html.html.contains("checked when the line posts"));

    let checked = list_state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: LiveInput::Event(&json!({
                "type": "check_account",
                "check[account_id]": acc_cogs.to_string()
            })),
        })
        .await?;
    assert!(checked.html.contains("Required"));
    assert!(checked.html.contains("Matched by account code range"));

    let mut detail_state = pages
        .0
        .mount(PageRequest {
            db,
            scope: Some(&manager),
            operation: "dimension",
            path: &HashMap::from([("id".into(), cost_center.id.to_string())]),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .expect("dimension detail live state");
    let detail_html = detail_state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &login.token,
            input: LiveInput::Refresh,
        })
        .await?;
    assert!(detail_html.html.contains("Cost center"));
    assert!(detail_html.html.contains("CC-100"));
    assert!(detail_html.html.contains("6000 – 6099"));
    assert!(detail_html.html.contains("Account type: Expense"));
    assert!(detail_html.html.contains("checked when the line posts"));

    println!("Analytical dimensions walkthrough proof passed.");

    if std::env::args().any(|arg| arg == "--serve") {
        let bind = std::env::var("BIND_ADDR").map_err(|_| Error::Invalid)?;
        let listener = tokio::net::TcpListener::bind(&bind).await?;
        println!(
            "Serving analytical dimensions proof at {origin}; PID {}",
            std::process::id()
        );
        axum::serve(listener, bilibi_web::staff_router(app)).await?;
    }
    Ok(())
}
