//! Staged opening balances split by analytical dimensions.
//! A trial balance of 1,601 rows is staged in four batches of at most 500,
//! checked as a whole, submitted once and approved by someone else; every
//! dimension value reaches the posted opening line. Run on a fresh database:
//! cargo run -p bilibi-finance-walkthrough-fixture --bin opening-stages
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_finance_ledger::{
    DimensionRequirement, Ledger, LedgerError, NewDimension, NewDimensionRule, NewDimensionValue,
    OpeningBalances, OpeningStageBatch, OpeningStageState,
};
use bilibi_finance_walkthrough_fixture::{install, sign_in, without_step_up, COMPANY, PASSWORD};
use jiff::civil::date;
use serde_json::json;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

const HEADER: &str = "source_id,account_code,debit,credit,dimension:cost_center,dimension:project";

fn refusal<T: std::fmt::Debug>(result: Result<T, LedgerError>) -> String {
    match result {
        Err(LedgerError::Invalid(errors)) => errors
            .iter()
            .map(|e| e.message.clone())
            .collect::<Vec<_>>()
            .join(" | "),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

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
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let login = services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(db, "manager@example.test", PASSWORD)
        .await?;

    // Two dimensions of 40 values each; an expense must name a cost center.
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
    for n in 1..=40 {
        for (dimension, prefix) in [(&cost_center, "c"), (&project, "p")] {
            ledger
                .create_dimension_value(
                    db,
                    &manager,
                    COMPANY,
                    &NewDimensionValue::new(
                        dimension.id,
                        format!("{prefix}{n:02}"),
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

    // 1,600 expense rows (every cost center with every project) and the credit
    // that balances them.
    let mut rows = Vec::new();
    let mut total = 0;
    for i in 0..1600 {
        let amount = i % 7 + 1;
        total += amount;
        rows.push(format!(
            "x{i:04},5000,{amount}.00,,c{:02},p{:02}\n",
            i / 40 + 1,
            i % 40 + 1
        ));
    }
    rows.push(format!("capital,3000,,{total}.00,,\n"));
    let batches: Vec<String> = rows
        .chunks(500)
        .map(|chunk| format!("{HEADER}\n{}", chunk.concat()))
        .collect();
    assert_eq!(batches.len(), 4);

    // The single call still stops at 500 rows.
    let whole = OpeningBalances {
        conversion_date: date(2026, 7, 1),
        currency_code: "MYR".into(),
        source_reference: "SINGLE-CALL".into(),
        replaces_journal_id: None,
        csv: format!("{HEADER}\n{}", rows.concat()),
    };
    assert!(refusal(
        ledger
            .submit_opening_balances(db, &manager, COMPANY, &whole)
            .await
    )
    .contains("2 to 500 balance rows"));
    println!("single call refuses 1,601 rows");

    // A small single call may carry dimension values, and a staged source can
    // later replace it while it waits.
    let small = OpeningBalances {
        csv: format!("{HEADER}\nx0000,5000,5.00,,c01,p01\ncapital,3000,,5.00,,\n"),
        source_reference: "SMALL".into(),
        ..whole.clone()
    };
    let waiting = ledger
        .submit_opening_balances(db, &manager, COMPANY, &small)
        .await?;
    println!(
        "small import with dimension columns submitted as journal {}",
        waiting.journal_number
    );

    // Each batch is checked as it arrives.
    let mut bad = batches[0].clone();
    bad = bad.replace(",c01,p01\n", ",c99,p01\n");
    assert!(refusal(
        ledger
            .stage_opening_balances(db, &manager, COMPANY, &batch("GOOD", 1, bad))
            .await
    )
    .contains("is not a value of the dimension"));
    let replace = |mut b: OpeningStageBatch| {
        b.replaces_journal_id = Some(waiting.id);
        b
    };
    // Batches may arrive in any order, one at a time; 1, 2 and 4 are not enough.
    for (part, csv) in [(1, 0), (2, 1), (4, 3)] {
        ledger
            .stage_opening_balances(
                db,
                &manager,
                COMPANY,
                &replace(batch("GOOD", part, batches[csv].clone())),
            )
            .await?;
    }
    // An identical retry changes nothing; different rows under the same number are refused.
    let again = ledger
        .stage_opening_balances(
            db,
            &manager,
            COMPANY,
            &replace(batch("GOOD", 1, batches[0].clone())),
        )
        .await?;
    assert_eq!(again.parts, vec![1, 2, 4]);
    assert_eq!(again.rows, 500 + 500 + 101);
    assert!(refusal(
        ledger
            .stage_opening_balances(
                db,
                &manager,
                COMPANY,
                &replace(batch(
                    "GOOD",
                    1,
                    batches[0].replace("x0000,5000,1.00", "x0000,5000,2.00")
                ))
            )
            .await
    )
    .contains("never changed"));
    println!("batches 1, 2 and 4 staged; retry is a no-op; changed rows refused");
    let reasons = refusal(
        ledger
            .submit_staged_opening_balances(db, &manager, COMPANY, "GOOD")
            .await,
    );
    assert!(reasons.contains("missing batches"), "{reasons}");
    println!("submit refused while batch 3 is missing");
    ledger
        .stage_opening_balances(
            db,
            &manager,
            COMPANY,
            &replace(batch("GOOD", 3, batches[2].clone())),
        )
        .await?;

    // The person who approves cannot be the one who staged; and nobody else
    // can submit what another staged.
    assert!(ledger
        .submit_staged_opening_balances(db, &reviewer, COMPANY, "GOOD")
        .await
        .is_err());

    // A cost-center-less expense passes its batch but not the whole check.
    let missing = format!("{HEADER}\nx0,5000,5.00,,,p01\ncapital,3000,,5.00,,\n");
    ledger
        .stage_opening_balances(
            db,
            &manager,
            COMPANY,
            &replace(batch("NO-CENTER", 1, missing)),
        )
        .await?;
    let reasons = refusal(
        ledger
            .submit_staged_opening_balances(db, &manager, COMPANY, "NO-CENTER")
            .await,
    );
    assert!(
        reasons.contains("batch 1, row 2") && reasons.contains("is required"),
        "{reasons}"
    );
    println!("required dimension caught across the whole source: {reasons}");
    // An unbalanced source is refused as a whole.
    let skewed = format!("{HEADER}\nx0,5000,5.00,,c01,\ncapital,3000,,4.00,,\n");
    ledger
        .stage_opening_balances(db, &manager, COMPANY, &replace(batch("SKEWED", 1, skewed)))
        .await?;
    let reasons = refusal(
        ledger
            .submit_staged_opening_balances(db, &manager, COMPANY, "SKEWED")
            .await,
    );
    assert!(reasons.to_lowercase().contains("balance"), "{reasons}");
    println!("unbalanced source refused: {reasons}");
    // A duplicate source id across batches is refused, naming its batch.
    ledger
        .stage_opening_balances(
            db,
            &manager,
            COMPANY,
            &replace(batch(
                "DUPLICATE",
                1,
                format!("{HEADER}\nx0,5000,5.00,,c01,\n"),
            )),
        )
        .await?;
    ledger
        .stage_opening_balances(
            db,
            &manager,
            COMPANY,
            &replace(batch(
                "DUPLICATE",
                2,
                format!("{HEADER}\nx0,3000,,5.00,,\n"),
            )),
        )
        .await?;
    let reasons = refusal(
        ledger
            .submit_staged_opening_balances(db, &manager, COMPANY, "DUPLICATE")
            .await,
    );
    assert!(
        reasons.contains("batch 2, row 2") && reasons.contains("unique"),
        "{reasons}"
    );
    for reference in ["NO-CENTER", "SKEWED", "DUPLICATE"] {
        ledger
            .discard_opening_stage(db, &manager, COMPANY, reference, Some("Superseded"))
            .await?;
    }
    assert!(refusal(
        ledger
            .discard_opening_stage(db, &manager, COMPANY, "SKEWED", None)
            .await
    )
    .contains("already discarded"));
    assert!(refusal(
        ledger
            .stage_opening_balances(
                db,
                &manager,
                COMPANY,
                &batch("SKEWED", 2, format!("{HEADER}\nx1,3000,,1.00,,\n"))
            )
            .await
    )
    .contains("was discarded"));
    println!("three failed sources discarded; a discarded reference cannot be staged again");

    // Submit the good source through the page contracts, as the page does.
    let call = |event: &'static str, contract: &'static str| Call {
        scope: &manager,
        credential: &login.token,
        service: "finance/ledger.pages",
        event,
        contract,
    };
    let status = contracts
        .read(
            db,
            &manager,
            "finance.ledger.opening_balances.stages",
            &json!({"company_id": COMPANY}),
        )
        .await?;
    let listed = status["result"]["stages"].as_array().expect("stages");
    assert!(listed
        .iter()
        .any(|s| s["source_reference"] == "GOOD" && s["complete"] == true && s["rows"] == 1601));
    let review = contracts
        .preview(
            db,
            &call(
                "review_staged",
                "finance.ledger.opening_balances.submit_staged",
            ),
            json!({"company_id": COMPANY, "source_reference": "GOOD"}),
        )
        .await?;
    let facts = &review["results"][0]["preview"]["result"]["changes"];
    assert_eq!(facts["row_count"], 1601, "{review}");
    assert_eq!(facts["tagged_rows"], 1600);
    assert_eq!(facts["rows_shown"], 100);
    assert_eq!(facts["debit"], facts["credit"]);
    println!("whole-source review: 1601 rows, 1600 tagged, balanced, first 100 listed");
    let done = contracts
        .commit(
            db,
            &call(
                "submit_opening",
                "finance.ledger.opening_balances.submit_staged",
            ),
            json!({"company_id": COMPANY, "source_reference": "GOOD"}),
        )
        .await?;
    let journal_id = done["results"][0]["result"]["result"]["record"]["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("submit: {done}"));
    let retry = ledger
        .submit_staged_opening_balances(db, &manager, COMPANY, "GOOD")
        .await?;
    assert_eq!(retry.id, journal_id);
    let replaced = ledger
        .get_journal(db, &manager, COMPANY, waiting.id)
        .await?;
    assert!(matches!(
        replaced.status,
        bilibi_finance_ledger::JournalStatus::Withdrawn
    ));
    let stages = ledger.opening_stages(db, &manager, COMPANY).await?;
    let good = stages
        .iter()
        .find(|s| s.source_reference == "GOOD")
        .expect("GOOD");
    assert_eq!(good.state, OpeningStageState::Submitted);
    assert_eq!(good.journal_id, Some(journal_id));
    println!(
        "journal {} submitted once; retry returns it; the small journal it replaced is withdrawn",
        retry.journal_number
    );

    // Approval is someone else's; every tag reaches the posted opening line.
    let approved = ledger
        .approve_journal(db, &reviewer, COMPANY, journal_id)
        .await?;
    let entry_id = approved.decision.and_then(|d| d.entry_id).expect("entry");
    let entry = ledger.get_entry(db, &manager, COMPANY, entry_id).await?;
    assert_eq!(entry.lines.len(), 1601);
    let tagged = entry
        .lines
        .iter()
        .filter(|l| l.dimensions.len() == 2)
        .count();
    assert_eq!(tagged, 1600);
    let sample = entry
        .lines
        .iter()
        .find(|l| l.description.as_deref() == Some("Source x0041"))
        .expect("row");
    assert_eq!(
        sample
            .dimensions
            .iter()
            .map(|d| d.value_code.as_str())
            .collect::<Vec<_>>(),
        vec!["c02", "p02"]
    );
    println!("approved by another person: 1601 lines posted, 1600 carry cost center and project");
    Ok(())
}
