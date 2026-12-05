//! Posting lines carry analytical dimension values.
//! A required rule refuses a line with no value. A posted line keeps the
//! value. Deactivating that value does not change a reversal. An invoice, a
//! bill and a depreciation run store the same kind of tag.
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_finance_fixed_assets::{
    AcquisitionInput, Assumptions, FixedAssets, Method, RevisionInput,
};
use bilibi_finance_ledger::{
    AccountType, DimensionRequirement, DimensionValueChange, EntryQuery, Ledger, LedgerError,
    LineDimensionTag, MinorUnits, Money, NewAccount, NewDimension, NewDimensionRule,
    NewDimensionValue, NewEntry, NewLine, PostOptions, Reversal, YearClose,
};
use bilibi_finance_payables::{DocumentLineInput, NewDocument, Payables, Settings, SettingsInput};
use bilibi_finance_receivables::Receivables;
use bilibi_finance_walkthrough_fixture::{
    install, payables::approve_then_post, sign_in, vendors, without_step_up, COMPANY, PASSWORD,
};
use jiff::civil::date;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_ledger_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_receivables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_payables_roles!();
bilibi_finance_walkthrough_fixture::walkthrough_fixed_assets_roles!();

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

fn money(text: &str) -> Money {
    Money::parse(text, MinorUnits::new(2).expect("places")).expect("money")
}

fn tag(dimension_id: i64, value_id: i64) -> LineDimensionTag {
    LineDimensionTag {
        dimension_id,
        value_id,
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
    let installed = install(db, services).await?;
    let manager = sign_in(db, services, 1, 1).await?;
    let admin = sign_in(db, services, 1, 4).await?;
    let ledger = services.get::<Ledger>(bilibi_finance_ledger::SERVICE)?;
    let account = |code: &str| {
        installed
            .accounts
            .iter()
            .find(|row| row.code == code)
            .unwrap_or_else(|| panic!("missing account {code}"))
            .id
    };
    let cash = account("1000");
    let sales = account("4000");
    let cogs = account("5000");
    let capital = account("3000");
    let payables_control = account("2000");
    let receivables_control = account("1100");

    let dimension = ledger
        .create_dimension(
            db,
            &manager,
            COMPANY,
            &NewDimension::new("cost_center", "Cost center"),
        )
        .await?;
    let value = ledger
        .create_dimension_value(
            db,
            &manager,
            COMPANY,
            &NewDimensionValue::new(dimension.id, "hq", "Headquarters"),
        )
        .await?;
    ledger
        .create_dimension_rule(
            db,
            &manager,
            COMPANY,
            &NewDimensionRule::for_code_range(
                dimension.id,
                "5000",
                "5000",
                DimensionRequirement::Required,
            ),
        )
        .await?;
    let posted_tag = tag(dimension.id, value.id);

    let bare = NewEntry {
        entry_date: date(2026, 3, 4),
        description: "Untagged cost".into(),
        reference: None,
        lines: vec![
            NewLine::debit(cogs, money("40.00")),
            NewLine::credit(cash, money("40.00")),
        ],
    };
    match ledger
        .post_entry(db, &manager, COMPANY, &bare, &PostOptions::default())
        .await
    {
        Err(LedgerError::Invalid(errors)) => {
            assert!(
                errors
                    .iter()
                    .any(|error| error.message.contains("is required")),
                "{errors:?}"
            );
            println!("untagged expense refused");
        }
        other => return Err(format!("untagged post: {other:?}").into()),
    }

    let posted = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 4),
                description: "Tagged cost".into(),
                reference: Some("DIM-1".into()),
                lines: vec![
                    NewLine::debit(cogs, money("40.00")).tagged([posted_tag]),
                    NewLine::credit(cash, money("40.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let stored = ledger.get_entry(db, &manager, COMPANY, posted.id).await?;
    let expense = stored
        .lines
        .iter()
        .find(|line| line.account_id == cogs)
        .expect("expense line");
    assert_eq!(expense.dimensions.len(), 1);
    assert_eq!(expense.dimensions[0].value_id, value.id);
    assert!(stored
        .lines
        .iter()
        .find(|line| line.account_id == cash)
        .expect("cash line")
        .dimensions
        .is_empty());
    let evidence = ledger
        .evidence_page(db, &manager, COMPANY, "entry_line_dimension", None, None)
        .await?;
    assert!(evidence.fields.contains(&"dimension_value_id"));
    assert!(evidence
        .rows
        .iter()
        .any(|row| row["dimension_value_id"] == value.id));
    println!("tagged entry stored and exported");

    let login = services
        .get::<bilibi_core::user::UserService>("core/user.accounts")?
        .login(db, "manager@example.test", PASSWORD)
        .await?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let submitted = contracts
        .submit(
            db,
            &Call {
                scope: &manager,
                credential: &login.token,
                service: "finance/ledger.pages",
                event: "submit_journal",
                contract: "finance.ledger.journal.submit",
            },
            serde_json::json!({
                "company_id": COMPANY,
                "entry_date": "2026-03-05",
                "description": "Tagged journal",
                "lines": [
                    {
                        "account_id": cogs,
                        "debit": "15.00",
                        "dimensions": [{"dimension_id": dimension.id, "value_id": value.id}]
                    },
                    {"account_id": cash, "credit": "15.00"}
                ]
            }),
        )
        .await?;
    let journal_id = submitted["result"]["record"]["id"]
        .as_i64()
        .expect("journal id");
    let journal = ledger
        .get_journal(db, &manager, COMPANY, journal_id)
        .await?;
    assert!(journal.lines.iter().any(|line| {
        line.account_id == cogs && line.dimensions.iter().any(|tag| tag.value_id == value.id)
    }));
    println!("journal contract stored the tag");

    let ar = services.get::<Receivables>(bilibi_finance_receivables::SERVICE)?;
    ar.configure(
        db,
        &admin,
        COMPANY,
        &serde_json::json!({
            "receivable_account_id": receivables_control,
            "income_account_id": sales
        }),
    )
    .await?;
    let series = ar
        .create_series(
            db,
            &admin,
            COMPANY,
            &serde_json::json!({
                "code": "DIM",
                "name": "Dimension invoices",
                "kind": "invoice",
                "prefix": "DIM-",
                "number_width": 4
            }),
        )
        .await?;
    let customer = ar
        .create_customer(
            db,
            &admin,
            COMPANY,
            &serde_json::json!({"record_kind": "company", "record_id": 20}),
        )
        .await?;
    let draft = ar
        .create_draft(
            db,
            &admin,
            COMPANY,
            &serde_json::json!({
                "kind": "invoice",
                "series_id": series.id,
                "customer_id": customer.id,
                "issue_date": "2026-03-06",
                "lines": [{
                    "description": "Tagged sale",
                    "quantity": "1",
                    "unit_price": "80.00",
                    "account_id": sales,
                    "dimensions": [{"dimension_id": dimension.id, "value_id": value.id}]
                }]
            }),
        )
        .await?;
    assert!(draft
        .lines
        .iter()
        .any(|line| { line.dimensions.iter().any(|tag| tag.value_id == value.id) }));
    let invoice = ar.issue_document(db, &admin, COMPANY, draft.id).await?;
    let sale = ledger
        .get_entry(
            db,
            &manager,
            COMPANY,
            invoice.ledger_entry_id.expect("invoice entry"),
        )
        .await?;
    assert!(sale.lines.iter().any(|line| {
        line.account_id == sales && line.dimensions.iter().any(|tag| tag.value_id == value.id)
    }));
    println!("invoice stored the tag on its income line");

    let payables = services.get::<Payables>(bilibi_finance_payables::SERVICE)?;
    payables
        .put_settings(
            db,
            &manager,
            COMPANY,
            &SettingsInput {
                settings: Settings {
                    payable_account_id: payables_control,
                    quantity_tolerance: None,
                    price_tolerance: None,
                    realized_fx_gain_account_id: None,
                    realized_fx_loss_account_id: None,
                },
                reason: None,
            },
        )
        .await?;
    let vendor = vendors::vendor(
        db,
        services,
        &manager,
        COMPANY,
        "dim-vendor",
        "Dimension Supplies",
    )
    .await?;
    let untagged_bill = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &NewDocument {
                vendor_id: Some(vendor),
                party_document_number: Some("DIM-BARE".into()),
                document_date: date(2026, 3, 7),
                due_date: None,
                currency_code: None,
                exchange_rate: None,
                description: Some("Untagged bill".into()),
                lines: vec![DocumentLineInput {
                    description: "Supplies".into(),
                    account_id: cogs,
                    amount: money("25.00"),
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
    match approve_then_post(db, &payables, &admin, &manager, COMPANY, untagged_bill.id).await {
        Err(error) => {
            let text = format!("{error:?}");
            assert!(text.contains("is required"), "{text}");
            println!("untagged bill refused");
        }
        Ok(_) => return Err("untagged bill posted".into()),
    }
    let bill = payables
        .create_bill(
            db,
            &manager,
            COMPANY,
            &NewDocument {
                vendor_id: Some(vendor),
                party_document_number: Some("DIM-TAG".into()),
                document_date: date(2026, 3, 8),
                due_date: None,
                currency_code: None,
                exchange_rate: None,
                description: Some("Tagged bill".into()),
                lines: vec![DocumentLineInput {
                    description: "Supplies".into(),
                    account_id: cogs,
                    amount: money("25.00"),
                    tax_code_id: None,
                    external_order_line_id: None,
                    order_line_id: None,
                    quantity: None,
                    dimensions: vec![posted_tag],
                }],
                tax_lines: None,
            },
        )
        .await?;
    let posted_bill = approve_then_post(db, &payables, &admin, &manager, COMPANY, bill.id).await?;
    let bill_entry = ledger
        .get_entry(
            db,
            &manager,
            COMPANY,
            posted_bill.entry_id.expect("bill entry"),
        )
        .await?;
    assert!(bill_entry.lines.iter().any(|line| {
        line.account_id == cogs && line.dimensions.iter().any(|tag| tag.value_id == value.id)
    }));
    println!("bill stored the tag on its expense line");

    let assets = services.get::<FixedAssets>(bilibi_finance_fixed_assets::SERVICE)?;
    let cost = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1500", "Equipment", AccountType::Asset),
        )
        .await?;
    let accumulated = ledger
        .create_account(
            db,
            &manager,
            COMPANY,
            &NewAccount::new("1590", "Accumulated depreciation", AccountType::Asset),
        )
        .await?;
    let category = assets
        .create_category(
            db,
            &manager,
            COMPANY,
            "Tagged equipment",
            &RevisionInput {
                cost_account_id: cost.id,
                accumulated_account_id: accumulated.id,
                expense_account_id: cogs,
                gain_account_id: sales,
                loss_account_id: cogs,
                assumptions: Assumptions {
                    method: Method::StraightLine,
                    life_months: 12,
                    annual_rate: None,
                },
                reason: "Dimension proof".into(),
            },
        )
        .await?;
    let source = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 1, 15),
                description: "Equipment purchase".into(),
                reference: None,
                lines: vec![
                    NewLine::debit(cost.id, money("120.00")).tagged([posted_tag]),
                    NewLine::credit(capital, money("120.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let asset = assets
        .acquire_from_entry(
            db,
            &manager,
            COMPANY,
            source.id,
            1,
            &AcquisitionInput {
                category_revision_id: category.id,
                description: "Tagged equipment".into(),
                in_service_date: date(2026, 1, 15),
                residual_value: None,
                method: None,
                life_months: None,
                annual_rate: None,
                dimensions: Vec::new(),
            },
        )
        .await?;
    assert!(asset.dimensions.iter().any(|tag| tag.value_id == value.id));
    let run = assets
        .depreciate(db, &manager, COMPANY, date(2026, 2, 1))
        .await?;
    let charge = ledger
        .get_entry(
            db,
            &manager,
            COMPANY,
            run.entry_id.expect("depreciation entry"),
        )
        .await?;
    assert!(charge.lines.iter().any(|line| {
        line.account_id == cogs && line.dimensions.iter().any(|tag| tag.value_id == value.id)
    }));
    println!("depreciation kept the asset's tag");

    ledger
        .deactivate_dimension_value(db, &manager, COMPANY, value.id)
        .await?;
    let reversed = ledger
        .reverse_entry(
            db,
            &manager,
            COMPANY,
            posted.id,
            &Reversal {
                entry_date: date(2026, 3, 18),
                description: "Reverse tagged cost".into(),
                reference: None,
            },
        )
        .await?;
    let reversal = ledger.get_entry(db, &manager, COMPANY, reversed.id).await?;
    assert!(reversal.lines.iter().any(|line| {
        line.account_id == cogs && line.dimensions.iter().any(|tag| tag.value_id == value.id)
    }));
    match ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: date(2026, 3, 18),
                description: "Inactive tag".into(),
                reference: None,
                lines: vec![
                    NewLine::debit(cogs, money("5.00")).tagged([posted_tag]),
                    NewLine::credit(cash, money("5.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await
    {
        Err(LedgerError::Invalid(errors)) => {
            assert!(
                errors
                    .iter()
                    .any(|error| error.message.contains("inactive")),
                "{errors:?}"
            );
            println!("inactive value refused; reversal kept the original value");
        }
        other => return Err(format!("inactive post: {other:?}").into()),
    }

    // Year-end close copies each income and expense balance's tags and checks
    // them. Reopening keeps those tags. An inactive value still refuses the close.
    ledger
        .update_dimension_value(
            db,
            &manager,
            COMPANY,
            value.id,
            &DimensionValueChange {
                is_active: Some(true),
                ..DimensionValueChange::default()
            },
        )
        .await?;
    let year = ledger
        .list_fiscal_years(db, &manager, COMPANY)
        .await?
        .into_iter()
        .next()
        .expect("fiscal year");
    let earnings = account("3100");
    let closed = ledger
        .close_fiscal_year(db, &manager, COMPANY, year.id, &YearClose::default())
        .await?;
    let closing_id = closed.closing_entry_id.expect("closing entry");
    let closing = ledger
        .get_entry(db, &manager, COMPANY, closing_id)
        .await?;
    for account_id in [sales, cogs] {
        let line = closing
            .lines
            .iter()
            .find(|line| line.account_id == account_id)
            .unwrap_or_else(|| panic!("closing line for {account_id}"));
        assert!(
            line.dimensions.iter().any(|tag| tag.value_id == value.id),
            "closing line {account_id} dropped its balance tag: {:?}",
            line.dimensions
        );
    }
    let retained = closing
        .lines
        .iter()
        .find(|line| line.account_id == earnings)
        .expect("retained earnings line");
    assert!(
        retained.dimensions.is_empty(),
        "retained earnings is the untagged plug: {:?}",
        retained.dimensions
    );
    ledger
        .reopen_fiscal_year(
            db,
            &manager,
            COMPANY,
            year.id,
            "Restore the dimension proof",
        )
        .await?;
    let reversal = ledger
        .list_entries(
            db,
            &manager,
            COMPANY,
            &EntryQuery {
                from: Some(year.end_date),
                to: Some(year.end_date),
                ..EntryQuery::default()
            },
        )
        .await?
        .into_iter()
        .find(|entry| entry.reverses_entry_id == Some(closing_id))
        .expect("reopening reversal");
    for account_id in [sales, cogs] {
        let line = reversal
            .lines
            .iter()
            .find(|line| line.account_id == account_id)
            .unwrap_or_else(|| panic!("reversal line for {account_id}"));
        assert!(
            line.dimensions.iter().any(|tag| tag.value_id == value.id),
            "reopening dropped the tag on {account_id}: {:?}",
            line.dimensions
        );
    }
    ledger
        .deactivate_dimension_value(db, &manager, COMPANY, value.id)
        .await?;
    match ledger
        .close_fiscal_year(db, &manager, COMPANY, year.id, &YearClose::default())
        .await
    {
        Err(LedgerError::Invalid(errors)) => {
            assert!(
                errors.iter().any(|error| error.message.contains("inactive")),
                "{errors:?}"
            );
            println!("year close kept the tags, reopening kept them, and an inactive value refused the next close");
        }
        other => return Err(format!("close with inactive tag: {other:?}").into()),
    }

    println!("Line dimension posting proof passed.");
    Ok(())
}
