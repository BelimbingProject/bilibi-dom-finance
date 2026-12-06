//! Staged opening balances at the 10,000-row limit.
//! A trial balance of 10,000 rows, each split by two dimensions, is staged in
//! twenty batches, submitted once and approved by someone else; the approval
//! (which posts every line and tag) must finish in seconds, not minutes, and
//! the timings are printed. Run on a fresh database:
//! cargo run -p bilibi-finance-walkthrough-fixture --bin opening-capacity
use bilibi_finance_ledger::{
    DimensionRequirement, Ledger, NewDimension, NewDimensionRule, NewDimensionValue,
    OpeningStageBatch,
};
use bilibi_finance_walkthrough_fixture::{install, sign_in, without_step_up, COMPANY};
use jiff::civil::date;
use std::time::Instant;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

const HEADER: &str = "source_id,account_code,debit,credit,dimension:cost_center,dimension:project";

fn batch(reference: &str, part: i32, csv: String) -> OpeningStageBatch {
    OpeningStageBatch {
        source_reference: reference.into(),
        part,
        conversion_date: date(2026, 7, 1),
        currency_code: "MYR".into(),
        replaces_journal_id: None,
        csv,
    }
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
    let origin = std::env::var("APP_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:4388".into());
    bilibi_database::migrate(db, &bilibi_module_registry::discover()?).await?;
    let app = bilibi_web::App::new(&pool, &origin)?;
    without_step_up(&app.services)?;
    let services = &app.services;
    install(db, services).await?;
    let manager = sign_in(db, services, 1, 1).await?;
    let reviewer = sign_in(db, services, 1, 4).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;

    // Two dimensions of 100 values each; an expense must name a cost center.
    let cost_center = ledger
        .create_dimension(
            db,
            &manager,
            COMPANY,
            &NewDimension::new("cost_center", "Cost center"),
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
    for n in 1..=100 {
        for (dimension, prefix) in [(&cost_center, "c"), (&project, "p")] {
            ledger
                .create_dimension_value(
                    db,
                    &manager,
                    COMPANY,
                    &NewDimensionValue::new(
                        dimension.id,
                        format!("{prefix}{n:03}"),
                        format!("Value {n}"),
                    ),
                )
                .await?;
        }
    }
    ledger
        .create_dimension_rule(
            db,
            &manager,
            COMPANY,
            &NewDimensionRule::for_code_range(
                cost_center.id,
                "5000",
                "5000",
                DimensionRequirement::Required,
            ),
        )
        .await?;

    // 9,999 expense rows (every cost center with every project) and the one
    // credit that balances them: 10,000 rows in twenty batches.
    let mut rows = Vec::new();
    let mut total = 0;
    for i in 0..9999 {
        let amount = i % 7 + 1;
        total += amount;
        rows.push(format!(
            "x{i:05},5000,{amount}.00,,c{:03},p{:03}\n",
            i / 100 + 1,
            i % 100 + 1
        ));
    }
    rows.push(format!("capital,3000,,{total}.00,,\n"));
    let batches: Vec<String> = rows
        .chunks(500)
        .map(|chunk| format!("{HEADER}\n{}", chunk.concat()))
        .collect();
    assert_eq!(batches.len(), 20);
    let started = Instant::now();
    for (index, csv) in batches.into_iter().enumerate() {
        let part = i32::try_from(index + 1)?;
        ledger
            .stage_opening_balances(db, &manager, COMPANY, &batch("CAPACITY", part, csv))
            .await?;
    }
    println!("20 batches staged in {:.1?}", started.elapsed());
    let started = Instant::now();
    let journal = ledger
        .submit_staged_opening_balances(db, &manager, COMPANY, "CAPACITY")
        .await?;
    println!(
        "whole source checked and submitted in {:.1?}",
        started.elapsed()
    );
    let started = Instant::now();
    let approved = ledger
        .approve_journal(db, &reviewer, COMPANY, journal.id)
        .await?;
    let approving = started.elapsed();
    println!("approved and posted 10,000 lines with 19,998 tags in {approving:.1?}");
    let entry_id = approved.decision.and_then(|d| d.entry_id).expect("entry");
    let entry = ledger.get_entry(db, &manager, COMPANY, entry_id).await?;
    assert_eq!(entry.lines.len(), 10_000);
    assert_eq!(
        entry
            .lines
            .iter()
            .filter(|l| l.dimensions.len() == 2)
            .count(),
        9999
    );
    assert!(
        approving.as_secs() < 120,
        "approving 10,000 lines took {approving:?}"
    );
    Ok(())
}
