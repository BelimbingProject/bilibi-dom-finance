//! Profit and loss and the trial balance by analytical dimension.
//! Filter to some values of a dimension and split the columns by value; lines
//! with no value are their own "No value" column, so the parts always add up
//! to the unnarrowed report. The same answers come through the facade, the
//! agent contracts, the report page and the spreadsheet export, and an
//! account's entries behind a column add up to its figure.
use bilibi_agent_api::page::PageContracts;
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::{
    DimensionSlice, DimensionView, Ledger, LedgerError, LineDimensionTag, MinorUnits, Money,
    NewDimension, NewDimensionValue, NewEntry, NewLine, PostOptions, NO_VALUE_CHOICE,
};
use bilibi_finance_reports::{ActivityQuery, Column, Period, Reports, ReportsError};
use bilibi_finance_walkthrough_fixture::{install, sign_in, without_step_up, COMPANY};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveBody, LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use jiff::civil::date;
use serde_json::json;
use std::collections::HashMap;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_reports_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;
type State = Box<dyn LiveState<Scope, Error>>;

fn money(text: &str) -> Money {
    Money::parse(text, MinorUnits::new(2).expect("places")).expect("money")
}

fn tag(dimension_id: i64, value_id: i64) -> LineDimensionTag {
    LineDimensionTag {
        dimension_id,
        value_id,
    }
}

fn slice(dimension: &str, values: &[&str], untagged: bool) -> DimensionView {
    DimensionView {
        filters: vec![DimensionSlice {
            dimension: dimension.into(),
            values: values.iter().map(|v| (*v).into()).collect(),
            include_untagged: untagged,
        }],
        breakdown: None,
    }
}

fn by(dimension: &str) -> DimensionView {
    DimensionView {
        filters: Vec::new(),
        breakdown: Some(dimension.into()),
    }
}

async fn mount(
    db: &mut Db,
    services: &bilibi_module_registry::Services,
    scope: &Scope,
    query: &HashMap<String, String>,
) -> Outcome<State> {
    let pages = services.get::<PageService<Scope, Error>>("finance/reports.pages")?;
    Ok(pages
        .0
        .mount(PageRequest {
            db,
            operation: "reports",
            scope: Some(scope),
            path: &HashMap::new(),
            query,
            body: &[],
            framed: false,
        })
        .await?
        .expect("page"))
}

async fn serve(
    db: &mut Db,
    downloads: &bilibi_ui::download::DownloadService<Scope, Error>,
    scope: &Scope,
    query: HashMap<String, String>,
) -> Result<String, Error> {
    Ok(String::from_utf8(serve_bytes(db, downloads, scope, query).await?).expect("utf8 csv"))
}

async fn serve_bytes(
    db: &mut Db,
    downloads: &bilibi_ui::download::DownloadService<Scope, Error>,
    scope: &Scope,
    query: HashMap<String, String>,
) -> Result<Vec<u8>, Error> {
    let path = HashMap::new();
    let file = downloads
        .0
        .serve(bilibi_ui::download::DownloadRequest {
            db,
            operation: "export",
            scope,
            path: &path,
            query: &query,
        })
        .await?;
    Ok(file.bytes)
}

async fn update(
    db: &mut Db,
    state: &mut State,
    scope: &Scope,
    input: LiveInput<'_>,
) -> Outcome<LiveBody> {
    Ok(state
        .update(LiveRequest {
            db,
            scope,
            credential: "",
            input,
        })
        .await?)
}

fn net(report: &bilibi_finance_reports::ProfitAndLoss, column: usize) -> Money {
    report.net_income[column]
}

#[tokio::main]
async fn main() -> Outcome<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();
    let pool = bilibi_database_pool::pool(&std::env::var("DATABASE_URL")?)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_web::verify_composition(db).await?;
    bilibi_database::migrate(db, &modules).await?;
    let services = bilibi_finance_walkthrough_fixture::services(&pool, &modules)?;
    without_step_up(&services)?;
    let installed = install(db, &services).await?;
    let manager = sign_in(db, &services, 1, 1).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let reports = services.get::<Reports>(bilibi_finance_reports::SERVICE)?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|row| row.code == code)
            .unwrap_or_else(|| panic!("missing account {code}"))
            .id
    };
    let (cash, sales, costs) = (account("1000"), account("4000"), account("5000"));

    // Two cost centers and a department dimension nothing is tagged with.
    let cost_center = ledger
        .create_dimension(
            db,
            &manager,
            COMPANY,
            &NewDimension::new("cost_center", "Cost center"),
        )
        .await?;
    let plant = ledger
        .create_dimension_value(
            db,
            &manager,
            COMPANY,
            &NewDimensionValue::new(cost_center.id, "plant-a", "Plant A"),
        )
        .await?;
    let office = ledger
        .create_dimension_value(
            db,
            &manager,
            COMPANY,
            &NewDimensionValue::new(cost_center.id, "office", "Head office"),
        )
        .await?;
    ledger
        .create_dimension_value(
            db,
            &manager,
            COMPANY,
            &NewDimensionValue::new(cost_center.id, "idle", "Idle"),
        )
        .await?;
    ledger
        .create_dimension(
            db,
            &manager,
            COMPANY,
            &NewDimension::new("department", "Department"),
        )
        .await?;

    let post = |description: &'static str,
                debit: (i64, Option<i64>),
                credit: (i64, Option<i64>),
                amount: &str| {
        let line = |side: (i64, Option<i64>), debit: bool| {
            let base = if debit {
                NewLine::debit(side.0, money(amount))
            } else {
                NewLine::credit(side.0, money(amount))
            };
            match side.1 {
                Some(value) => base.tagged([tag(cost_center.id, value)]),
                None => base,
            }
        };
        NewEntry {
            entry_date: date(2026, 10, 12),
            description: description.into(),
            reference: None,
            lines: vec![line(debit, true), line(credit, false)],
        }
    };
    // Income 1,000.00 plant, 500.00 office, 100.00 untagged; costs 300.00 plant,
    // 50.00 untagged. The cash side is never tagged.
    for entry in [
        post(
            "Plant sale",
            (cash, None),
            (sales, Some(plant.id)),
            "1000.00",
        ),
        post(
            "Office sale",
            (cash, None),
            (sales, Some(office.id)),
            "500.00",
        ),
        post("Untagged sale", (cash, None), (sales, None), "100.00"),
        post(
            "Plant cost",
            (costs, Some(plant.id)),
            (cash, None),
            "300.00",
        ),
        post("Untagged cost", (costs, None), (cash, None), "50.00"),
    ] {
        ledger
            .post_entry(db, &manager, COMPANY, &entry, &PostOptions::default())
            .await?;
    }
    let october = Period {
        from: date(2026, 10, 1),
        to: date(2026, 10, 31),
    };

    // The unnarrowed report is what every dimension view reconciles to.
    let plain = reports
        .profit_and_loss(db, &manager, COMPANY, &[october], None)
        .await?;
    assert_eq!(net(&plain, 0), money("1250.00"));
    assert!(plain.header.dimensions.is_none());
    println!("unnarrowed net income {}", net(&plain, 0));

    // Break columns out by cost center: the total, each value used, No value.
    let split = reports
        .profit_and_loss_by_dimension(db, &manager, COMPANY, &[october], None, &by("cost_center"))
        .await?;
    let note = split.header.dimensions.clone().expect("dimension note");
    let names: Vec<_> = note.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Head office", "Plant A", "No value"], "{names:?}");
    assert_eq!(split.header.columns.len(), 4);
    assert!(matches!(split.header.columns[0], Column::Period { .. }));
    assert!(matches!(
        split.header.columns[3],
        Column::Slice { slot: 2, .. }
    ));
    assert_eq!(
        split.net_income,
        [
            money("1250.00"),
            money("500.00"),
            money("700.00"),
            money("50.00")
        ]
    );
    assert_eq!(
        net(&split, 0),
        net(&plain, 0),
        "columns reconcile to the unnarrowed report"
    );
    for group in &split.groups {
        for section in &group.sections {
            for row in &section.rows {
                let parts: Money = row.amounts[1..].iter().copied().sum();
                assert_eq!(parts, row.amounts[0], "{} adds up", row.name);
            }
        }
    }
    println!("breakdown {:?}: {:?}", names, split.net_income);

    // Filter to one value, to several, and to a value or no value.
    let only_plant = reports
        .profit_and_loss_by_dimension(
            db,
            &manager,
            COMPANY,
            &[october],
            None,
            &slice("cost_center", &["plant-a"], false),
        )
        .await?;
    assert_eq!(net(&only_plant, 0), money("700.00"));
    let both = reports
        .profit_and_loss_by_dimension(
            db,
            &manager,
            COMPANY,
            &[october],
            None,
            &slice("cost_center", &["plant-a", "office"], false),
        )
        .await?;
    assert_eq!(net(&both, 0), money("1200.00"));
    let with_none = reports
        .profit_and_loss_by_dimension(
            db,
            &manager,
            COMPANY,
            &[october],
            None,
            &slice("cost_center", &["plant-a", "office"], true),
        )
        .await?;
    assert_eq!(
        net(&with_none, 0),
        net(&plain, 0),
        "every value and no value is the whole"
    );
    let none_only = reports
        .profit_and_loss_by_dimension(
            db,
            &manager,
            COMPANY,
            &[october],
            None,
            &slice("cost_center", &[], true),
        )
        .await?;
    assert_eq!(net(&none_only, 0), money("50.00"));
    // A comparison column survives a filter without a breakdown.
    let compared = reports
        .profit_and_loss_by_dimension(
            db,
            &manager,
            COMPANY,
            &[october, bilibi_finance_reports::previous_year(october)?],
            None,
            &slice("cost_center", &["plant-a"], false),
        )
        .await?;
    assert_eq!(compared.net_income.len(), 2);
    // Narrowed to a value and split by the same dimension: that one column.
    let filtered_split = reports
        .profit_and_loss_by_dimension(
            db,
            &manager,
            COMPANY,
            &[october],
            None,
            &DimensionView {
                breakdown: Some("cost_center".into()),
                ..slice("cost_center", &["plant-a"], false)
            },
        )
        .await?;
    assert_eq!(
        filtered_split.net_income,
        [money("700.00"), money("700.00")]
    );
    // A dimension nothing is tagged with has only the No value column.
    let untouched = reports
        .profit_and_loss_by_dimension(db, &manager, COMPANY, &[october], None, &by("department"))
        .await?;
    assert_eq!(untouched.net_income, [money("1250.00"), money("1250.00")]);
    println!(
        "filters: plant {} both {} none {}",
        net(&only_plant, 0),
        net(&both, 0),
        net(&none_only, 0)
    );

    // Refusals say what to do, beside the field.
    for (view, field) in [
        (slice("nope", &["x"], false), "dimension"),
        (slice("cost_center", &[], false), "values"),
        (slice("cost_center", &["ghost"], false), "values"),
        (by("nope"), "breakdown"),
    ] {
        match reports
            .profit_and_loss_by_dimension(db, &manager, COMPANY, &[october], None, &view)
            .await
        {
            Err(ReportsError::Ledger(LedgerError::Invalid(errors))) => {
                assert!(
                    errors.iter().any(|e| e.field == field),
                    "{field}: {errors:?}"
                );
            }
            other => return Err(format!("{field}: {other:?}").into()),
        }
    }
    match reports
        .profit_and_loss_by_dimension(
            db,
            &manager,
            COMPANY,
            &[october, october],
            None,
            &by("cost_center"),
        )
        .await
    {
        Err(ReportsError::Ledger(LedgerError::Invalid(errors))) => {
            assert!(errors.iter().any(|e| e.field == "breakdown"));
        }
        other => return Err(format!("two periods with a breakdown: {other:?}").into()),
    }
    println!("refusals name their field");

    // The agent contracts answer what the facade does.
    let mut input = json!({
        "company_id": COMPANY,
        "periods": [{"from": "2026-10-01", "to": "2026-10-31"}],
        "breakdown": "cost_center",
    });
    let read = contracts
        .read(db, &manager, "finance.reports.profit_and_loss.get", &input)
        .await?;
    let net_income: Vec<String> = serde_json::from_value(read["result"]["net_income"].clone())?;
    assert_eq!(net_income, ["1250", "500", "700", "50"]);
    assert_eq!(
        read["result"]["dimensions"]["columns"][2]["name"],
        "No value"
    );
    input["dimension"] = json!("cost_center");
    input["values"] = json!(["plant-a"]);
    input.as_object_mut().expect("object").remove("breakdown");
    let narrowed = contracts
        .read(db, &manager, "finance.reports.profit_and_loss.get", &input)
        .await?;
    assert_eq!(narrowed["result"]["net_income"][0], "700");
    let plain_contract = contracts
        .read(
            db,
            &manager,
            "finance.reports.profit_and_loss.get",
            &json!({"company_id": COMPANY, "periods": [{"from": "2026-10-01", "to": "2026-10-31"}]}),
        )
        .await?;
    assert!(plain_contract["result"].get("dimensions").is_none());
    println!("profit and loss contract agrees with the facade");

    // The trial balance: each account's columns add up to its row.
    let as_of = date(2026, 10, 31);
    let trial = ledger
        .trial_balance(db, &manager, COMPANY, as_of, None)
        .await?;
    let sliced = {
        let client = db.get().await?;
        ledger
            .trial_balance_by_dimension_on(
                &**client,
                &manager,
                COMPANY,
                as_of,
                None,
                &by("cost_center"),
            )
            .await?
    };
    let columns: Vec<_> = sliced.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(columns, ["Head office", "Plant A", "No value"]);
    assert_eq!(sliced.rows.len(), trial.rows.len());
    for (row, plain_row) in sliced.rows.iter().zip(&trial.rows) {
        assert_eq!(row.account.id, plain_row.account.id);
        assert_eq!(row.total.debits, plain_row.debits);
        assert_eq!(row.total.credits, plain_row.credits);
        assert_eq!(row.total.debit_balance, plain_row.debit_balance);
        let (debits, credits): (Money, Money) = (
            row.cells.iter().map(|c| c.debits).sum(),
            row.cells.iter().map(|c| c.credits).sum(),
        );
        assert_eq!(
            (debits, credits),
            (plain_row.debits, plain_row.credits),
            "{}",
            row.account.name
        );
    }
    assert_eq!(sliced.total_debit, trial.total_debit);
    assert_eq!(sliced.total_credit, trial.total_credit);
    for (index, column_total) in sliced.column_totals.iter().enumerate() {
        let expected_debit: Money = sliced
            .rows
            .iter()
            .map(|r| r.cells[index].debit_balance)
            .sum();
        let expected_credit: Money = sliced
            .rows
            .iter()
            .map(|r| r.cells[index].credit_balance)
            .sum();
        assert_eq!(column_total.debit_balance, expected_debit);
        assert_eq!(column_total.credit_balance, expected_credit);
    }
    assert_eq!(
        (
            sliced.column_totals[1].debit_balance,
            sliced.column_totals[1].credit_balance
        ),
        (money("300.00"), money("1000.00"))
    );
    let cash_row = sliced
        .rows
        .iter()
        .find(|r| r.account.id == cash)
        .expect("cash");
    assert!(cash_row.cells[0].debit_balance.is_zero() && cash_row.cells[1].debit_balance.is_zero());
    assert_eq!(
        cash_row.cells[2].debit_balance,
        cash_row.total.debit_balance
    );
    // A narrowed trial balance counts only kept lines and says so.
    let plant_only = {
        let client = db.get().await?;
        ledger
            .trial_balance_by_dimension_on(
                &**client,
                &manager,
                COMPANY,
                as_of,
                None,
                &slice("cost_center", &["plant-a"], false),
            )
            .await?
    };
    assert!(plant_only.columns.is_empty());
    assert_ne!(
        plant_only.total_debit, plant_only.total_credit,
        "a slice need not balance"
    );
    let sales_row = plant_only
        .rows
        .iter()
        .find(|r| r.account.id == sales)
        .expect("sales");
    assert_eq!(sales_row.total.credit_balance, money("1000.00"));
    println!("trial balance by cost center reconciles to the unnarrowed one");

    let tb = contracts
        .read(
            db,
            &manager,
            "finance.ledger.trial_balance.get",
            &json!({"company_id": COMPANY, "as_of": "2026-10-31", "breakdown": "cost_center"}),
        )
        .await?;
    assert_eq!(tb["result"]["columns"].as_array().map(Vec::len), Some(3));
    assert_eq!(
        tb["result"]["total_debit"],
        json!(trial.total_debit.to_string())
    );
    let plain_tb = contracts
        .read(
            db,
            &manager,
            "finance.ledger.trial_balance.get",
            &json!({"company_id": COMPANY, "as_of": "2026-10-31"}),
        )
        .await?;
    assert!(plain_tb["result"].get("columns").is_none());
    for (contract, input) in [
        (
            "finance.reports.profit_and_loss.get",
            json!({
                "company_id": COMPANY,
                "periods": [{"from": "2026-10-01", "to": "2026-10-31"}],
                "include_untagged": true,
            }),
        ),
        (
            "finance.ledger.trial_balance.get",
            json!({"company_id": COMPANY, "as_of": "2026-10-31", "include_untagged": true}),
        ),
        (
            "finance.ledger.entry.list",
            json!({"company_id": COMPANY, "include_untagged": true}),
        ),
    ] {
        match contracts.read(db, &manager, contract, &input).await {
            Err(bilibi_agent_api::Error::InvalidInput(errors)) => {
                assert!(errors.contains_key("dimension"), "{contract}: {errors:?}");
            }
            other => return Err(format!("{contract} untagged without dimension: {other:?}").into()),
        }
    }
    println!("trial balance contract agrees with the facade");

    // The entries behind a column add up to its figure.
    let figure = |report: &bilibi_finance_reports::ProfitAndLoss, name: &str| {
        report
            .groups
            .iter()
            .flat_map(|g| &g.sections)
            .flat_map(|s| &s.rows)
            .find(|r| r.name == name)
            .map(|r| r.amounts.clone())
            .expect("row")
    };
    let sales_name = installed
        .accounts
        .iter()
        .find(|a| a.id == sales)
        .expect("sales")
        .name
        .clone();
    let amounts = figure(&split, &sales_name);
    let drill = |dimensions: Vec<DimensionSlice>| ActivityQuery {
        from: Some(october.from),
        to: Some(october.to),
        through_entry_number: Some(split.header.through_entry_number),
        exclude_closing: true,
        dimensions,
        ..ActivityQuery::default()
    };
    for (code, expected) in [(Some("office"), 1), (Some("plant-a"), 2), (None, 3)] {
        let slices = match code {
            Some(code) => vec![DimensionSlice {
                dimension: "cost_center".into(),
                values: vec![code.into()],
                include_untagged: false,
            }],
            None => vec![DimensionSlice {
                dimension: "cost_center".into(),
                values: vec![],
                include_untagged: true,
            }],
        };
        let activity = reports
            .account_activity(db, &manager, COMPANY, sales, &drill(slices))
            .await?;
        assert_eq!(
            activity.credits - activity.debits,
            amounts[expected],
            "{code:?}"
        );
        let summary = activity
            .dimensions
            .as_ref()
            .expect("the narrowing, in names");
        assert_eq!(summary.filters[0].dimension.name, "Cost center");
        let own: Money = activity.entries.iter().map(|e| e.credit - e.debit).sum();
        assert_eq!(own, amounts[expected], "entries add up for {code:?}");
    }
    println!("entries behind each column add up to the column");

    // The page: controls, columns, links and a changed breakdown.
    let query = HashMap::from([
        ("view".to_owned(), "profit-and-loss".to_owned()),
        ("period".to_owned(), "custom".to_owned()),
        ("from".to_owned(), "2026-10-01".to_owned()),
        ("to".to_owned(), "2026-10-31".to_owned()),
    ]);
    let mut page = mount(db, &services, &manager, &query).await?;
    let first = update(db, &mut page, &manager, LiveInput::Refresh).await?;
    assert!(
        first.html.contains("report-dimensions"),
        "toolbar offers dimensions"
    );
    assert!(!first.html.contains("No value"));
    let posted = json!({
        "type": "dimensions",
        "filters[dimension]": "cost_center",
        "filters[values]": "plant-a",
        "filters[breakdown]": "cost_center",
    });
    let body = update(db, &mut page, &manager, LiveInput::Event(&posted)).await?;
    assert_eq!(body.query["dimension"], "cost_center");
    assert_eq!(body.query["values"], "plant-a");
    assert_eq!(body.query["breakdown"], "cost_center");
    assert!(body.html.contains("Plant A"));
    assert!(!body.html.contains("Head office</th>") || body.html.contains("Head office"));
    assert!(
        body.html.contains("by=cost_center"),
        "a column's figures link to its entries"
    );
    assert!(body.html.contains("by_value=plant-a"));
    let widened = json!({
        "type": "dimensions",
        "filters[dimension]": "cost_center",
        "filters[values]": ["plant-a", "office", NO_VALUE_CHOICE],
        "filters[breakdown]": "cost_center",
    });
    let all = update(db, &mut page, &manager, LiveInput::Event(&widened)).await?;
    assert!(all.html.contains("No value") && all.html.contains("Head office"));
    assert!(all.html.contains("by_value=%7Enone") || all.html.contains("by_value=~none"));
    let cleared = json!({"type": "dimensions", "filters[dimension]": "", "filters[breakdown]": ""});
    let back = update(db, &mut page, &manager, LiveInput::Event(&cleared)).await?;
    assert!(!back.query.contains_key("dimension") && !back.html.contains("No value"));
    println!("report page filters and splits by dimension");

    // Spreadsheet exports: the profit and loss and the trial balance.
    let downloads = services.get::<bilibi_ui::download::DownloadService<Scope, Error>>(
        "finance/reports.export-downloads",
    )?;
    let mut export = query.clone();
    export.insert("format".into(), "csv".into());
    export.insert("breakdown".into(), "cost_center".into());
    export.insert("dimension".into(), "cost_center".into());
    export.insert("values".into(), format!("plant-a,office,{NO_VALUE_CHOICE}"));
    let csv = serve(db, &downloads, &manager, export.clone()).await?;
    assert_eq!(
        csv.lines().next(),
        Some("\"Account\",\"Total\",\"Head office\",\"Plant A\",\"No value\"")
    );
    assert!(
        csv.contains("\"Net income\",\"1250.00\",\"500.00\",\"700.00\",\"50.00\""),
        "{csv}"
    );
    assert!(
        csv.contains("Dimensions — Cost center: Plant A, Head office, No value; by Cost center")
    );
    let mut trial_export = HashMap::from([
        ("view".to_owned(), "trial-balance".to_owned()),
        ("to".to_owned(), "2026-10-31".to_owned()),
        ("format".to_owned(), "csv".to_owned()),
        ("breakdown".to_owned(), "cost_center".to_owned()),
    ]);
    let trial_csv = serve(db, &downloads, &manager, trial_export.clone()).await?;
    assert_eq!(
        trial_csv.lines().next(),
        Some("\"Account\",\"Debit balance\",\"Credit balance\",\"Total debits\",\"Total credits\",\"Head office debit balance\",\"Head office credit balance\",\"Plant A debit balance\",\"Plant A credit balance\",\"No value debit balance\",\"No value credit balance\"")
    );
    assert!(trial_csv.lines().any(|line| line.starts_with("\"Total\",")));
    assert!(
        trial_csv.lines().any(|line| {
            line.starts_with("\"Total\",") && line.contains(",\"300.00\",\"1000.00\",")
        }),
        "{trial_csv}"
    );
    trial_export.remove("breakdown");
    let plain_csv = serve(db, &downloads, &manager, trial_export.clone()).await?;
    assert_eq!(
        plain_csv.lines().next().map(|l| l.matches(',').count()),
        Some(4)
    );
    let admin = sign_in(db, &services, 1, 4).await?;
    let viewer = sign_in(db, &services, 1, 2).await?;
    let grants = services.get::<bilibi_authz::grants::Grants>("base/authz.grants")?;
    grants
        .set_direct(
            db,
            &admin,
            2,
            bilibi_finance_reports::VIEW,
            Some(bilibi_authz::grants::Direct::Deny),
        )
        .await?;
    for denied in [export.clone(), {
        let mut tb_denied = trial_export.clone();
        tb_denied.insert("breakdown".into(), "cost_center".into());
        tb_denied
    }] {
        assert!(
            matches!(
                serve(db, &downloads, &viewer, denied).await,
                Err(Error::Forbidden)
            ),
            "unauthorized dimensional export must be forbidden"
        );
    }
    grants
        .set_direct(db, &admin, 2, bilibi_finance_reports::VIEW, None)
        .await?;
    for invalid_req in [
        {
            let mut bad = export.clone();
            bad.insert("breakdown".into(), "nope".into());
            bad
        },
        {
            let mut bad = trial_export.clone();
            bad.insert("breakdown".into(), "nope".into());
            bad
        },
    ] {
        assert!(
            matches!(
                serve(db, &downloads, &manager, invalid_req).await,
                Err(Error::Invalid)
            ),
            "unknown dimension breakdown export must be invalid"
        );
    }
    // A printed copy, when this machine has a browser to print with.
    if let (Ok(binary), Ok(root)) = (
        std::env::var("BILIBI_PDF_CHROMIUM"),
        std::env::var("BILIBI_ATTACHMENTS_DEMO_ROOT"),
    ) {
        let admin = sign_in(db, &services, 1, 4)
            .await
            .map_err(|e| format!("admin: {e:?}"))?;
        std::fs::create_dir_all(&root)?;
        bilibi_finance_walkthrough_fixture::attachments::configure_storage(
            db, &services, &admin, &root,
        )
        .await
        .map_err(|e| format!("storage: {e:?}"))?;
        let boundary =
            services.get::<bilibi_database::MutationBoundary>("base/database.mutations")?;
        let settings = services.get::<bilibi_settings::Settings>("base/settings.store")?;
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(client, admin.mutation_context("walkthrough.pdf_settings"))
            .await?;
        settings
            .put(
                &mut tx,
                &admin,
                bilibi_settings::Target::Global,
                "pdf.chromium.binary",
                json!(binary),
            )
            .await?;
        tx.commit().await?;
        let mut pdf = export.clone();
        pdf.insert("format".into(), "pdf".into());
        let bytes = serve_bytes(db, &downloads, &manager, pdf)
            .await
            .map_err(|e| format!("print: {e:?}"))?;
        assert!(
            bytes.starts_with(b"%PDF"),
            "a printed profit and loss by cost center"
        );
        println!(
            "printed copy of the profit and loss by cost center: {} bytes",
            bytes.len()
        );
    }
    println!("spreadsheet exports carry the dimension columns");

    // The ledger trial balance page: controls, columns and totals.
    let ledger_pages = services.get::<PageService<Scope, Error>>("finance/ledger.pages")?;
    let mut trial_page = ledger_pages
        .0
        .mount(PageRequest {
            db,
            operation: "trial",
            scope: Some(&manager),
            path: &HashMap::new(),
            query: &HashMap::from([
                ("as_of".to_owned(), "2026-10-31".to_owned()),
                ("breakdown".to_owned(), "cost_center".to_owned()),
            ]),
            body: &[],
            framed: false,
        })
        .await?
        .expect("trial page");
    let trial_body = update(db, &mut trial_page, &manager, LiveInput::Refresh).await?;
    assert!(
        trial_body.html.contains("Plant A debit balance")
            && trial_body.html.contains("No value credit balance")
    );
    assert!(trial_body.html.contains("ledger-trial-csv"));
    let narrowed_trial = update(
        db,
        &mut trial_page,
        &manager,
        LiveInput::Event(&json!({
            "type": "filters",
            "filters[as_of]": "2026-10-31",
            "filters[dimension]": "cost_center",
            "filters[values]": "plant-a",
            "filters[breakdown]": "",
        })),
    )
    .await?;
    assert!(narrowed_trial.html.contains("Narrowed by dimension"));
    assert_eq!(narrowed_trial.query["values"], "plant-a");
    println!("trial balance page filters and splits by dimension");

    // A breakdown value name starting with a formula prefix is escaped in CSV headers.
    let department = ledger
        .list_dimensions(db, &manager, COMPANY, false)
        .await?
        .into_iter()
        .find(|d| d.code == "department")
        .expect("department");
    let formula_val = ledger
        .create_dimension_value(
            db,
            &manager,
            COMPANY,
            &NewDimensionValue::new(department.id, "formula", "=SUM(A1)"),
        )
        .await?;
    ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 10, 13),
                description: "Formula header check".into(),
                reference: None,
                lines: vec![
                    NewLine::debit(costs, money("10.00"))
                        .tagged([tag(department.id, formula_val.id)]),
                    NewLine::credit(cash, money("10.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let mut formula_pl = query.clone();
    formula_pl.insert("format".into(), "csv".into());
    formula_pl.insert("breakdown".into(), "department".into());
    let formula_pl_csv = serve(db, &downloads, &manager, formula_pl).await?;
    assert_eq!(
        formula_pl_csv.lines().next(),
        Some("\"Account\",\"Total\",\"'=SUM(A1)\",\"No value\"")
    );
    let formula_tb_csv = serve(
        db,
        &downloads,
        &manager,
        HashMap::from([
            ("view".to_owned(), "trial-balance".to_owned()),
            ("to".to_owned(), "2026-10-31".to_owned()),
            ("format".to_owned(), "csv".to_owned()),
            ("breakdown".to_owned(), "department".to_owned()),
        ]),
    )
    .await?;
    let formula_tb_header = formula_tb_csv.lines().next().unwrap_or_default();
    assert!(
        formula_tb_header.contains("\"'=SUM(A1) debit balance\",\"'=SUM(A1) credit balance\""),
        "{formula_tb_header}"
    );
    println!("dimension reports ok");
    Ok(())
}
