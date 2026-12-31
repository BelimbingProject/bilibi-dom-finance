//! The reports walkthrough: Company 001's management reports after every
//! other walkthrough has posted. It configures the company's report sections
//! (refused shapes first), reads profit and loss, the balance sheet, the cash
//! position and the overview with their comparative columns, follows a figure
//! to the entries behind it, reproduces a report from its pinned entry number
//! after a later post that a posting subscription hears, issues immutable
//! snapshots, and ends with the refusals of the facade and the database. Every
//! line is the facade's actual answer; nothing here is a test double.
use crate::{adopter_setup::approval_grants::replace_role, sign_in, COMPANY};
use bilibi_database::{Db, MutationBoundary};
use bilibi_finance_fixed_assets::{
    AcquisitionInput, Assumptions, DisposalInput, EventInput, FixedAssets, Method, RevisionInput,
};
use bilibi_finance_ledger::{
    AccountChange, AccountType, EntryQuery, Ledger, MinorUnits, Money, NewAccount, NewEntry,
    NewLine, PeriodStatus, PostOptions, Reversal, YearClose, SERVICE as LEDGER,
};
use bilibi_finance_payables::{
    AllocationInput, DocumentLineInput, NewDocument, NewPayment, Payables, SERVICE as PAYABLES,
};
use bilibi_finance_reports::{
    previous_period, ActivityQuery, BalanceSheet, CashFlowDirection, CashPosition, Group, Issue,
    Overview, Period, PostingEvent, ProfitAndLoss, Reports, ReportsError, Section, SECTIONS,
    SERVICE,
};
use bilibi_module_registry::Services;
use bilibi_party_ids::OrganisationId;
use bilibi_settings::{Settings, Target};
use bilibi_tenancy::Scope;
use jiff::civil::{date, Date};
use serde_json::{json, Value};
use std::{fmt::Debug, time::Duration};

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

fn show<T: Debug>(step: &str, result: Result<T, ReportsError>) {
    match result {
        Ok(value) => println!("{step}: {value:?}"),
        Err(error) => println!("{step}: refused ({error:?}: {error})"),
    }
}

fn amounts(values: &[Money], units: MinorUnits) -> String {
    values
        .iter()
        .map(|amount| format!("{:>10}", amount.shown(units)))
        .collect::<Vec<_>>()
        .join(" ")
}

fn sections(indent: &str, sections: &[Section], units: MinorUnits) {
    for section in sections {
        println!(
            "{indent}{}: {}",
            section.name.as_deref().unwrap_or("(no section)"),
            amounts(&section.totals, units)
        );
        for row in &section.rows {
            println!(
                "{indent}  {} {:<22} {}",
                row.code,
                row.name,
                amounts(&row.amounts, units)
            );
        }
    }
}

fn groups(groups: &[Group], units: MinorUnits) {
    for group in groups {
        println!(
            "  {}: {}",
            group.account_type.as_str(),
            amounts(&group.totals, units)
        );
        sections("    ", &group.sections, units);
    }
}

fn profit_and_loss(step: &str, report: &ProfitAndLoss) {
    let units = report.header.minor_units;
    println!(
        "{step}: through entry {}, columns {}, unmatched codes {:?}",
        report.header.through_entry_number,
        serde_json::to_string(&report.header.columns).unwrap_or_default(),
        report.unmatched_codes
    );
    groups(&report.groups, units);
    println!("  net income: {}", amounts(&report.net_income, units));
}

fn balance_sheet(step: &str, report: &BalanceSheet) {
    let units = report.header.minor_units;
    println!(
        "{step}: through entry {}, columns {}",
        report.header.through_entry_number,
        serde_json::to_string(&report.header.columns).unwrap_or_default()
    );
    groups(&report.groups, units);
    println!(
        "  earnings (in equity): {}",
        amounts(&report.earnings, units)
    );
    println!(
        "  total assets {} = total liabilities and equity {}: {}",
        amounts(&report.total_assets, units),
        amounts(&report.total_liabilities_and_equity, units),
        report.total_assets == report.total_liabilities_and_equity
    );
}

fn cash_position(step: &str, report: &CashPosition) {
    let units = report.header.minor_units;
    println!(
        "{step}: through entry {}, unmatched codes {:?}",
        report.header.through_entry_number, report.unmatched_codes
    );
    sections("  ", &report.sections, units);
    println!("  total: {}", amounts(&report.totals, units));
}

fn overview(step: &str, report: &Overview) {
    let units = report.header.minor_units;
    println!(
        "{step}: through entry {}, columns {}",
        report.header.through_entry_number,
        serde_json::to_string(&report.header.columns).unwrap_or_default()
    );
    for (label, values) in [
        ("income", &report.income),
        ("expense", &report.expense),
        ("net income", &report.net_income),
        ("assets", &report.assets),
        ("liabilities", &report.liabilities),
        ("equity", &report.equity),
        ("cash", &report.cash),
    ] {
        println!("  {label:<12} {}", amounts(values, units));
    }
}

/// Saves the company's sections as the Settings screen would.
async fn save_sections(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    value: Value,
) -> Outcome<String> {
    let mutations = services.get::<MutationBoundary>("base/database.mutations")?;
    let settings = services.get::<Settings>("base/settings.store")?;
    let client = db.get_mut().await?;
    let mut tx = mutations
        .begin(
            client,
            scope.mutation_context("finance.reports.walkthrough.sections.save"),
        )
        .await?;
    let target = Target::Company(OrganisationId::new(COMPANY)?);
    match settings.put(&mut tx, scope, target, SECTIONS, value).await {
        Ok(()) => {
            tx.commit().await?;
            Ok("stored".into())
        }
        Err(error) => {
            tx.rollback().await?;
            Ok(format!("refused ({error:?})"))
        }
    }
}

pub async fn run(db: &mut Db, services: &Services) -> Outcome<()> {
    let reports = services.get::<Reports>(SERVICE)?;
    let ledger = services.get::<Ledger>(LEDGER)?;
    let manager = sign_in(db, services, 1, 1).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let other = sign_in(db, services, 2, 5).await?;
    let contractor = sign_in(db, services, 1, 7).await?;
    let book = ledger.get_book(db, &manager, COMPANY).await?;
    let money = |text: &str| Money::parse(text, book.minor_units).expect("fixture amount");

    println!("\n== Report sections (company 1)");
    // A group over the bank and cash accounts, so a listed group brings both.
    let mut accounts = ledger.list_accounts(db, &manager, COMPANY).await?;
    let id = |accounts: &[bilibi_finance_ledger::Account], code: &str| {
        accounts
            .iter()
            .find(|account| account.code == code)
            .map(|account| account.id)
            .ok_or("fixture account")
    };
    if id(&accounts, "1800").is_err() {
        ledger
            .create_account_group(
                db,
                &manager,
                COMPANY,
                &bilibi_finance_ledger::NewAccountGroup::new(
                    "1800",
                    "Cash and bank",
                    bilibi_finance_ledger::AccountType::Asset,
                ),
            )
            .await?;
        accounts = ledger.list_accounts(db, &manager, COMPANY).await?;
        let group = id(&accounts, "1800")?;
        ledger
            .update_account(
                db,
                &manager,
                COMPANY,
                id(&accounts, "1000")?,
                &bilibi_finance_ledger::AccountChange {
                    parent_id: Some(Some(group)),
                    ..Default::default()
                },
            )
            .await?;
        let mut on_hand = NewAccount::new(
            "1020",
            "Cash on hand",
            bilibi_finance_ledger::AccountType::Asset,
        );
        on_hand.parent_id = Some(group);
        ledger
            .create_account(db, &manager, COMPANY, &on_hand)
            .await?;
        accounts = ledger.list_accounts(db, &manager, COMPANY).await?;
    }
    let (cash, on_hand, sales, costs) = (
        id(&accounts, "1000")?,
        id(&accounts, "1020")?,
        id(&accounts, "4000")?,
        id(&accounts, "5000")?,
    );
    for (step, value) in [
        (
            "an object, not a list",
            json!({"report": "balance_sheet", "name": "Cash", "accounts": ["1000"]}),
        ),
        (
            "an unknown report",
            json!([{"report": "cash_flow", "name": "Cash", "accounts": ["1000"]}]),
        ),
        (
            "a blank heading",
            json!([{"report": "balance_sheet", "name": "  ", "accounts": ["1000"]}]),
        ),
        (
            "a fourth key",
            json!([{"report": "balance_sheet", "name": "Cash", "accounts": ["1000"], "order": 1}]),
        ),
        (
            "a numeric account code",
            json!([{"report": "balance_sheet", "name": "Cash", "accounts": [1000]}]),
        ),
        (
            "a heading of 101 characters",
            json!([{"report": "balance_sheet", "name": "x".repeat(101), "accounts": []}]),
        ),
    ] {
        println!(
            "manager saves sections with {step}: {}",
            save_sections(db, services, &manager, value).await?
        );
    }
    let layout = json!([
        {"report": "profit_and_loss", "name": "Revenue", "accounts": ["4000"]},
        {"report": "profit_and_loss", "name": "Direct costs", "accounts": ["5000"]},
        {"report": "balance_sheet", "name": "Cash and receivables", "accounts": ["1800", "1100"]},
        {"report": "balance_sheet", "name": "Owed to others", "accounts": ["2000", "2100"]},
        {"report": "balance_sheet", "name": "Cash, listed twice", "accounts": ["1800"]},
        {"report": "cash_position", "name": "Bank and cash on hand", "accounts": [" 1800 ", "9999"]},
    ]);
    println!(
        "manager saves six sections: {}",
        save_sections(db, services, &manager, layout).await?
    );

    // Postings in the first open period, so the figures move this year.
    let year = ledger
        .list_fiscal_years(db, &manager, COMPANY)
        .await?
        .into_iter()
        .find(|year| year.start_date == date(2026, 1, 1))
        .ok_or("company 1's 2026 fiscal year")?;
    let open = year
        .periods
        .iter()
        .find(|period| period.status == PeriodStatus::Open)
        .ok_or("an open period")?
        .start_date;
    for (description, lines) in [
        (
            "Cash drawn to hand",
            vec![
                NewLine::debit(on_hand, money("80.00")),
                NewLine::credit(cash, money("80.00")),
            ],
        ),
        (
            "Goods bought for resale",
            vec![
                NewLine::debit(costs, money("120.00")),
                NewLine::credit(cash, money("120.00")),
            ],
        ),
    ] {
        let entry = ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: open,
                    description: description.into(),
                    reference: None,
                    lines,
                },
                &PostOptions::default(),
            )
            .await?;
        println!(
            "manager posts entry {} dated {}: {description}",
            entry.entry_number, entry.entry_date
        );
    }

    println!("\n== Figures (company 1)");
    let year_2026 = Period {
        from: date(2026, 1, 1),
        to: date(2026, 12, 31),
    };
    let first_half = Period {
        from: date(2026, 1, 1),
        to: date(2026, 6, 30),
    };
    let pl = reports
        .profit_and_loss(db, &manager, COMPANY, &[year_2026, first_half], None)
        .await?;
    profit_and_loss(
        "manager reads profit and loss for 2026 and its first half",
        &pl,
    );
    let pinned = pl.header.through_entry_number;
    balance_sheet(
        "manager reads the balance sheet as of 2026-12-31 and 2025-12-31",
        &reports
            .balance_sheet(
                db,
                &manager,
                COMPANY,
                &[date(2026, 12, 31), date(2025, 12, 31)],
                None,
            )
            .await?,
    );
    cash_position(
        "manager reads the cash position as of 2026-12-31 and the day before the first open period",
        &reports
            .cash_position(
                db,
                &manager,
                COMPANY,
                &[date(2026, 12, 31), open.yesterday()?],
                None,
            )
            .await?,
    );
    let quarter = Period {
        from: date(2026, 4, 1),
        to: date(2026, 6, 30),
    };
    overview(
        "manager reads the overview of 2026-04-01 to 2026-06-30",
        &reports
            .overview(db, &manager, COMPANY, quarter, None)
            .await?,
    );
    for period in [
        quarter,
        year_2026,
        Period {
            from: date(2026, 3, 1),
            to: date(2026, 3, 31),
        },
        Period {
            from: date(2026, 3, 10),
            to: date(2026, 3, 19),
        },
        Period {
            from: date(2026, 2, 15),
            to: date(2026, 3, 14),
        },
    ] {
        show(
            &format!("previous period of {} to {}", period.from, period.to),
            previous_period(period).map(|p| format!("{} to {}", p.from, p.to)),
        );
    }

    println!("\n== Behind a figure (company 1)");
    let activity = reports
        .account_activity(
            db,
            &manager,
            COMPANY,
            costs,
            &ActivityQuery {
                from: Some(year_2026.from),
                to: Some(year_2026.to),
                through_entry_number: Some(pinned),
                exclude_closing: true,
                limit: Some(2),
                after: None,
                dimensions: Vec::new(),
            },
        )
        .await?;
    println!(
        "manager opens 5000's 2026 figure at entry {}: debits {} credits {}, {} entries, more {}",
        activity.through_entry_number,
        activity.debits,
        activity.credits,
        activity.entries.len(),
        activity.more
    );
    let mut own = (Money::ZERO, Money::ZERO);
    let mut after = None;
    loop {
        let page = reports
            .account_activity(
                db,
                &manager,
                COMPANY,
                costs,
                &ActivityQuery {
                    from: Some(year_2026.from),
                    to: Some(year_2026.to),
                    through_entry_number: Some(pinned),
                    exclude_closing: true,
                    limit: Some(2),
                    after,
                    dimensions: Vec::new(),
                },
            )
            .await?;
        for entry in &page.entries {
            println!(
                "  #{} {} {:?} posted by {} (impersonator {:?}): debit {} credit {}, {} lines",
                entry.entry.entry_number,
                entry.entry.entry_date,
                entry.entry.description,
                entry.entry.posted_by_user_id,
                entry.entry.posted_by_impersonator_id,
                entry.debit,
                entry.credit,
                entry.entry.lines.len()
            );
            own = (own.0 + entry.debit, own.1 + entry.credit);
        }
        match page.entries.last() {
            Some(last) if page.more => after = Some((last.entry.entry_date, last.entry.id)),
            _ => break,
        }
    }
    let figure = pl
        .groups
        .iter()
        .flat_map(|group| &group.sections)
        .flat_map(|section| &section.rows)
        .find(|row| row.account_id == costs)
        .map(|row| row.amounts[0]);
    println!(
        "its entries' own debits less credits equal the profit and loss figure: {} ({} vs {:?})",
        Some(own.0 - own.1) == figure,
        own.0 - own.1,
        figure
    );

    println!("\n== Pinned figures and posting notices (company 1)");
    let mut subscription = reports.subscribe(db, &manager, COMPANY).await?;
    let later = ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: open,
                description: "Cash sale after the report was read".into(),
                reference: None,
                lines: vec![
                    NewLine::debit(cash, money("500.00")),
                    NewLine::credit(sales, money("500.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    println!(
        "manager posts entry {} dated {}",
        later.entry_number, later.entry_date
    );
    match tokio::time::timeout(Duration::from_secs(5), subscription.next()).await {
        Ok(Some(PostingEvent::Posted {
            company_id,
            entry_number,
        })) => {
            println!(
                "the report's subscription hears: posted, company {company_id} entry {entry_number}"
            )
        }
        other => println!("the report's subscription hears: {other:?}"),
    }
    let live = reports
        .profit_and_loss(db, &manager, COMPANY, &[year_2026, first_half], None)
        .await?;
    let again = reports
        .profit_and_loss(
            db,
            &manager,
            COMPANY,
            &[year_2026, first_half],
            Some(pinned),
        )
        .await?;
    println!(
        "manager reads it again live: through entry {}, net income {}",
        live.header.through_entry_number,
        amounts(&live.net_income, live.header.minor_units)
    );
    println!(
        "manager reads it through entry {pinned}: the same report as before: {}",
        again == pl
    );
    show(
        "manager reads the overview through entry -1",
        reports
            .overview(db, &manager, COMPANY, quarter, Some(-1))
            .await
            .map(|o| o.header.through_entry_number),
    );

    println!("\n== Issued reports (company 1)");
    let issued = reports
        .issue_report(
            db,
            &manager,
            COMPANY,
            &Issue::ProfitAndLoss(vec![year_2026, first_half]),
            Some(pinned),
        )
        .await?;
    println!(
        "manager issues the pinned profit and loss: report {} kind {} version {} through entry {} by {} at {}",
        issued.id,
        issued.kind,
        issued.implementation_version,
        issued.through_entry_number,
        issued.issued_by_user_id,
        issued.issued_at
    );
    println!(
        "its content is the pinned live report: {}",
        issued.content == serde_json::to_value(&pl)?
    );
    println!("its net income: {}", issued.content["net_income"]);
    println!("its membership: {}", issued.membership);
    println!(
        "its chart has {} accounts; its layout keeps {} configured sections",
        issued.chart.as_array().map_or(0, Vec::len),
        issued.layout["configured_sections"]
            .as_array()
            .map_or(0, Vec::len)
    );
    for issue in [
        Issue::BalanceSheet(vec![date(2026, 12, 31)]),
        Issue::CashPosition(vec![date(2026, 12, 31)]),
        Issue::TrialBalance(date(2026, 12, 31)),
    ] {
        show(
            &format!("manager issues {}", issue.kind()),
            reports
                .issue_report(db, &manager, COMPANY, &issue, None)
                .await
                .map(|r| {
                    (
                        r.id,
                        r.kind,
                        r.through_entry_number,
                        r.membership.as_object().map_or(0, |m| m.len()),
                    )
                }),
        );
    }
    // The layout changes after the issue; the stored copy does not.
    println!(
        "manager clears the sections: {}",
        save_sections(db, services, &manager, json!([])).await?
    );
    let stored = reports
        .get_issued_report(db, &viewer, COMPANY, issued.id)
        .await?;
    println!(
        "viewer reads report {} back: unchanged {}, still {} configured sections",
        stored.id,
        stored == issued,
        stored.layout["configured_sections"]
            .as_array()
            .map_or(0, Vec::len)
    );
    cash_position(
        "while the live cash position now lists",
        &reports
            .cash_position(db, &manager, COMPANY, &[date(2026, 12, 31)], Some(pinned))
            .await?,
    );
    show(
        "viewer (no issue capability) issues a trial balance",
        reports
            .issue_report(
                db,
                &viewer,
                COMPANY,
                &Issue::TrialBalance(date(2026, 12, 31)),
                None,
            )
            .await
            .map(|r| r.id),
    );
    show(
        "manager issues a balance sheet of five dates",
        reports
            .issue_report(
                db,
                &manager,
                COMPANY,
                &Issue::BalanceSheet(vec![date(2026, 12, 31); 5]),
                None,
            )
            .await
            .map(|r| r.id),
    );
    show(
        "tenant 2's manager reads company 1's issued report",
        reports
            .get_issued_report(db, &other, COMPANY, issued.id)
            .await
            .map(|r| r.id),
    );
    show(
        "manager reads issued report 999999",
        reports
            .get_issued_report(db, &manager, COMPANY, 999_999)
            .await
            .map(|r| r.id),
    );
    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='archived' WHERE tenant_id=1 AND id=1",
            &[],
        )
        .await?;
    show(
        "manager issues a trial balance while company 1 is archived",
        reports
            .issue_report(
                db,
                &manager,
                COMPANY,
                &Issue::TrialBalance(date(2026, 12, 31)),
                None,
            )
            .await
            .map(|r| r.id),
    );
    show(
        "manager still reads the archived company's profit and loss",
        reports
            .profit_and_loss(db, &manager, COMPANY, &[year_2026], Some(pinned))
            .await
            .map(|r| r.net_income),
    );
    show(
        "manager reads its pinned balance sheet",
        reports
            .balance_sheet(db, &manager, COMPANY, &[date(2026, 12, 31)], Some(pinned))
            .await
            .map(|r| {
                (
                    r.total_assets,
                    r.groups
                        .iter()
                        .map(|g| g.sections.len())
                        .collect::<Vec<_>>(),
                )
            }),
    );
    db.get()
        .await?
        .execute(
            "UPDATE companies SET status='active' WHERE tenant_id=1 AND id=1",
            &[],
        )
        .await?;

    statutory_statements_proof(db, services).await?;

    println!("datasets: {:?}", Reports::evidence_datasets());
    let page = reports
        .evidence_page(db, &manager, COMPANY, "issued", Some(2), None)
        .await?;
    println!(
        "manager reads 2 issued rows: fields {:?}, ids {:?}, next {:?}",
        page.fields,
        page.rows
            .iter()
            .map(|row| row["id"].clone())
            .collect::<Vec<_>>(),
        page.next
    );
    show(
        "manager reads a limit of 501",
        reports
            .evidence_page(db, &manager, COMPANY, "issued", Some(501), None)
            .await
            .map(|p| p.rows.len()),
    );

    println!("\n== Refusals");
    show(
        "viewer (view only) reads the balance sheet",
        reports
            .balance_sheet(db, &viewer, COMPANY, &[date(2026, 12, 31)], Some(pinned))
            .await
            .map(|r| r.total_assets),
    );
    show(
        "contractor (affiliated with company 2) reads company 1's profit and loss",
        reports
            .profit_and_loss(db, &contractor, COMPANY, &[year_2026], None)
            .await
            .map(|r| r.net_income),
    );
    show(
        "tenant 2's manager reads company 1's cash position",
        reports
            .cash_position(db, &other, COMPANY, &[date(2026, 12, 31)], None)
            .await
            .map(|r| r.totals),
    );
    show(
        "tenant 2's manager reads tenant 2's company 100 (no book)",
        reports
            .overview(db, &other, 100, quarter, None)
            .await
            .map(|r| r.net_income),
    );
    show(
        "contractor subscribes to company 1's postings",
        reports
            .subscribe(db, &contractor, COMPANY)
            .await
            .map(|_| "subscribed"),
    );
    let five: Vec<Period> = vec![quarter; 5];
    show(
        "manager reads profit and loss for five periods",
        reports
            .profit_and_loss(db, &manager, COMPANY, &five, None)
            .await
            .map(|r| r.net_income),
    );
    show(
        "manager reads profit and loss for no period",
        reports
            .profit_and_loss(db, &manager, COMPANY, &[], None)
            .await
            .map(|r| r.net_income),
    );
    show(
        "manager reads profit and loss from 2026-07-01 to 2026-06-30",
        reports
            .profit_and_loss(
                db,
                &manager,
                COMPANY,
                &[Period {
                    from: date(2026, 7, 1),
                    to: date(2026, 6, 30),
                }],
                None,
            )
            .await
            .map(|r| r.net_income),
    );
    show(
        "manager reads the balance sheet as of no date",
        reports
            .balance_sheet(db, &manager, COMPANY, &[], None)
            .await
            .map(|r| r.total_assets),
    );
    show(
        "manager reads the cash position through entry -3",
        reports
            .cash_position(db, &manager, COMPANY, &[date(2026, 12, 31)], Some(-3))
            .await
            .map(|r| r.totals),
    );
    show(
        "previous period of one ending at the calendar's start",
        previous_period(Period {
            from: Date::MIN,
            to: date(2026, 1, 1),
        }),
    );
    let foreign = ledger
        .list_accounts(db, &sign_in(db, services, 1, 4).await?, 2)
        .await?
        .first()
        .map(|account| account.id)
        .ok_or("a company 2 account")?;
    show(
        "manager opens a company 2 account's activity in company 1",
        reports
            .account_activity(db, &manager, COMPANY, foreign, &ActivityQuery::default())
            .await
            .map(|a| a.debits),
    );
    show(
        "manager opens 1000's activity 0 entries at a time",
        reports
            .account_activity(
                db,
                &manager,
                COMPANY,
                cash,
                &ActivityQuery {
                    limit: Some(0),
                    ..ActivityQuery::default()
                },
            )
            .await
            .map(|a| a.debits),
    );
    for (step, sql) in [
        (
            "edits an issued report",
            "UPDATE finance_reports_issued SET kind='trial_balance'",
        ),
        (
            "deletes an issued report",
            "DELETE FROM finance_reports_issued",
        ),
        (
            "truncates the issued reports",
            "TRUNCATE finance_reports_issued",
        ),
        (
            "inserts one with a negative entry number",
            "INSERT INTO finance_reports_issued(tenant_id,company_id,kind,implementation_version,through_entry_number,\
             content,chart,layout,membership,issued_by_user_id,issued_at) VALUES(1,1,'x','1',-1,'{}','[]','{}','{}',1,now())",
        ),
    ] {
        match db.get().await?.execute(sql, &[]).await {
            Ok(rows) => println!("the database {step}: {rows} rows"),
            Err(error) => println!(
                "the database refuses when someone {step}: {}",
                error
                    .as_db_error()
                    .map_or(error.to_string(), |e| e.message().to_owned())
            ),
        }
    }
    Ok(())
}

/// A separate company's two unclosed years prove that the earnings labels do
/// not silently attribute an earlier year's result to the current year.
pub async fn earnings_split(db: &mut Db, services: &Services) -> Outcome<()> {
    use bilibi_company::{CompanyService, CreateOutcome, NewCompany};
    use bilibi_finance_ledger::{AccountType, NewBook, NewFiscalYear};
    assert_eq!(
        bilibi_finance_reports::previous_year(Period {
            from: date(2026, 1, 1),
            to: date(2026, 11, 30)
        })?,
        Period {
            from: date(2025, 1, 1),
            to: date(2025, 11, 30)
        }
    );
    assert_eq!(
        bilibi_finance_reports::previous_year(Period {
            from: date(2025, 2, 1),
            to: date(2025, 2, 28)
        })?,
        Period {
            from: date(2024, 2, 1),
            to: date(2024, 2, 29)
        }
    );
    let admin = sign_in(db, services, 1, 4).await?;
    let companies = services.get::<CompanyService>(bilibi_company::SERVICE)?;
    let company = match companies
        .create_company(
            db,
            &admin,
            &NewCompany {
                name: "Report earnings proof".into(),
                ..NewCompany::default()
            },
        )
        .await?
    {
        CreateOutcome::Created(company) => company.id,
        other => return Err(format!("company creation refused: {other:?}").into()),
    };
    crate::give_desk(db, 1, 4, company).await?;
    let ledger = services.get::<Ledger>(LEDGER)?;
    let reports = services.get::<Reports>(SERVICE)?;
    let money = |value: &str| {
        Money::parse(value, MinorUnits::new(2).expect("minor units")).expect("fixture amount")
    };
    crate::open_book_alone(
        &ledger,
        db,
        &admin,
        company,
        &NewBook {
            currency_code: "MYR".into(),
            minor_units: 2,
        },
    )
    .await?;
    let cash = ledger
        .create_account(
            db,
            &admin,
            company,
            &NewAccount::new("1000", "Cash", AccountType::Asset),
        )
        .await?
        .id;
    let sales = ledger
        .create_account(
            db,
            &admin,
            company,
            &NewAccount::new("4000", "Sales", AccountType::Income),
        )
        .await?
        .id;
    let mut retained = NewAccount::new("3100", "Retained earnings", AccountType::Equity);
    retained.retained_earnings = true;
    let retained = ledger
        .create_account(db, &admin, company, &retained)
        .await?
        .id;
    for year in [2025, 2026] {
        ledger
            .open_fiscal_year(
                db,
                &admin,
                company,
                &NewFiscalYear {
                    start_date: Some(date(year, 1, 1)),
                    end_date: None,
                },
            )
            .await?;
    }
    for (when, credit, amount) in [
        (date(2025, 1, 2), retained, "30.00"),
        (date(2025, 2, 1), sales, "100.00"),
        (date(2026, 2, 1), sales, "50.00"),
    ] {
        ledger
            .post_entry(
                db,
                &admin,
                company,
                &NewEntry {
                    entry_date: when,
                    description: "Earnings split proof".into(),
                    reference: None,
                    lines: vec![
                        NewLine::debit(cash, money(amount)),
                        NewLine::credit(credit, money(amount)),
                    ],
                },
                &PostOptions::default(),
            )
            .await?;
    }
    let sheet = reports
        .balance_sheet(db, &admin, company, &[date(2026, 12, 31)], None)
        .await?;
    assert_eq!(sheet.current_year_earnings[0], Some(money("50.00")));
    assert_eq!(sheet.earlier_years_earnings[0], Some(money("100.00")));
    assert_eq!(sheet.earnings[0], money("150.00"));
    assert_eq!(
        sheet
            .groups
            .iter()
            .find(|g| g.account_type == AccountType::Equity)
            .unwrap()
            .totals[0],
        money("180.00")
    );
    assert_eq!(sheet.total_assets[0], sheet.total_liabilities_and_equity[0]);
    let mixed = reports
        .balance_sheet(
            db,
            &admin,
            company,
            &[date(2026, 12, 31), date(2024, 12, 31)],
            None,
        )
        .await?;
    assert_eq!(
        mixed.current_year_earnings,
        vec![Some(money("50.00")), None]
    );
    assert_eq!(
        mixed.earlier_years_earnings,
        vec![Some(money("100.00")), None]
    );
    assert_eq!(mixed.earnings[1], money("0.00"));
    println!("PASS report earnings: 50 current + 100 earlier + 30 retained = 180 equity");

    // Close 2025 on the same company and verify ChangesInEquity ties to the closing entry.
    let years = ledger.list_fiscal_years(db, &admin, company).await?;
    let y2025 = years
        .iter()
        .find(|y| y.start_date == date(2025, 1, 1))
        .ok_or("2025 fiscal year")?;
    for p in &y2025.periods[..11] {
        ledger.close_period(db, &admin, company, p.id, None).await?;
    }
    let closed_2025 = ledger
        .close_fiscal_year(db, &admin, company, y2025.id, &YearClose::default())
        .await?;
    let closing_eid = closed_2025.closing_entry_id.ok_or("2025 closing entry")?;
    let closing_entry = ledger.get_entry(db, &admin, company, closing_eid).await?;
    let p2025 = Period {
        from: date(2025, 1, 1),
        to: date(2025, 12, 31),
    };
    let p2026 = Period {
        from: date(2026, 1, 1),
        to: date(2026, 12, 31),
    };
    let cie = reports
        .changes_in_equity(db, &admin, company, &[p2026, p2025], None)
        .await?;
    assert_eq!(
        cie.opening_unclosed_earnings,
        vec![money("0.00"), money("0.00")]
    );
    assert_eq!(cie.profit_or_loss, vec![money("50.00"), money("100.00")]);
    assert_eq!(
        cie.closing_entry_transfers,
        vec![money("0.00"), money("100.00")]
    );
    assert_eq!(
        cie.closing_unclosed_earnings,
        vec![money("50.00"), money("0.00")]
    );
    assert_eq!(
        cie.opening_total_equity,
        vec![money("130.00"), money("0.00")]
    );
    assert_eq!(
        cie.closing_total_equity,
        vec![money("180.00"), money("130.00")]
    );
    assert_eq!(cie.closing_entries[1].len(), 1);
    assert_eq!(cie.closing_entries[1][0].closing_entry_id, closing_eid);
    assert_eq!(
        cie.closing_entries[1][0].closing_entry_number,
        closing_entry.entry_number
    );
    assert_eq!(cie.closing_entries[1][0].amount, money("100.00"));
    let bs_both = reports
        .balance_sheet(
            db,
            &admin,
            company,
            &[date(2026, 12, 31), date(2025, 12, 31)],
            None,
        )
        .await?;
    let eq_totals = &bs_both
        .groups
        .iter()
        .find(|g| g.account_type == AccountType::Equity)
        .unwrap()
        .totals;
    assert_eq!(cie.closing_total_equity, *eq_totals);
    println!("PASS closed-year changes in equity ties 2025 closing entry #{} (100.00) and opening 2026 equity (130.00 -> 180.00)", closing_entry.entry_number);
    Ok(())
}

async fn ensure_account(
    db: &mut Db,
    ledger: &Ledger,
    scope: &Scope,
    code: &str,
    name: &str,
    account_type: AccountType,
) -> Outcome<i64> {
    let existing = ledger.list_accounts(db, scope, COMPANY).await?;
    if let Some(a) = existing.iter().find(|a| a.code == code) {
        return Ok(a.id);
    }
    Ok(ledger
        .create_account(
            db,
            scope,
            COMPANY,
            &NewAccount::new(code, name, account_type),
        )
        .await?
        .id)
}

async fn call_safe_write(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    key: &str,
    input: &Value,
) -> Result<Value, bilibi_agent_api::Error> {
    let registry = services
        .get::<bilibi_agent_api::Registry>("base/agent_api.registry")
        .map_err(|_| bilibi_database::Error::Internal)?;
    let boundary = services
        .get::<MutationBoundary>("base/database.mutations")
        .map_err(|_| bilibi_database::Error::Internal)?;
    let bilibi_agent_api::Handler::SafeWrite(handler) = registry.operations[key].definition.handler
    else {
        return Err(bilibi_agent_api::Error::Backend(
            bilibi_database::Error::Internal,
        ));
    };
    let client = db.get_mut().await.map_err(bilibi_database::Error::from)?;
    let mut tx = boundary
        .begin(
            client,
            scope.mutation_context("walkthrough.reports.contract"),
        )
        .await?;
    handler.preview(tx.sql(), scope, input).await?;
    let out = handler.commit(&mut tx, scope, input).await?;
    tx.commit().await?;
    Ok(out.envelope(key)["result"].take())
}

/// Seeds Company 001 with sales, purchases, a fixed asset + depreciation, a
/// loan, and a dividend, plus matching report sections. Used by both the
/// executable reports walkthrough and the browser fixture.
pub async fn seed_statutory_scenario(
    db: &mut Db,
    services: &Services,
    with_comparative: bool,
) -> Outcome<(Date, Date)> {
    let (prior_date, current_date, _) =
        seed_statutory_with_asset(db, services, with_comparative).await?;
    Ok((prior_date, current_date))
}

async fn seed_statutory_with_asset(
    db: &mut Db,
    services: &Services,
    with_comparative: bool,
) -> Outcome<(Date, Date, i64)> {
    let ledger = services.get::<Ledger>(LEDGER)?;
    let assets = services.get::<FixedAssets>(bilibi_finance_fixed_assets::SERVICE)?;
    let manager = sign_in(db, services, 1, 1).await?;
    let book = ledger.get_book(db, &manager, COMPANY).await?;
    let money = |text: &str| Money::parse(text, book.minor_units).expect("fixture amount");

    let accounts = ledger.list_accounts(db, &manager, COMPANY).await?;
    if let Some(re) = accounts.iter().find(|a| a.code == "3100") {
        if !re.retained_earnings {
            ledger
                .update_account(
                    db,
                    &manager,
                    COMPANY,
                    re.id,
                    &AccountChange {
                        retained_earnings: Some(true),
                        ..Default::default()
                    },
                )
                .await?;
        }
    }
    let id = |code: &str| -> Outcome<i64> {
        accounts
            .iter()
            .find(|a| a.code == code)
            .map(|a| a.id)
            .ok_or_else(|| format!("missing account {code}").into())
    };
    let cash = id("1000")?;
    let ar = id("1100")?;
    let ap = id("2000")?;
    let capital = id("3000")?;
    let sales = id("4000")?;
    let costs = id("5000")?;
    let equip = ensure_account(
        db,
        ledger.as_ref(),
        &manager,
        "1500",
        "Office equipment",
        AccountType::Asset,
    )
    .await?;
    let accum_dep = ensure_account(
        db,
        ledger.as_ref(),
        &manager,
        "1510",
        "Accumulated depreciation",
        AccountType::Asset,
    )
    .await?;
    let loan = ensure_account(
        db,
        ledger.as_ref(),
        &manager,
        "2300",
        "Bank loan",
        AccountType::Liability,
    )
    .await?;
    let dividends = ensure_account(
        db,
        ledger.as_ref(),
        &manager,
        "3200",
        "Dividends",
        AccountType::Equity,
    )
    .await?;
    let dep_exp = ensure_account(
        db,
        ledger.as_ref(),
        &manager,
        "6100",
        "Depreciation expense",
        AccountType::Expense,
    )
    .await?;
    let gain_acc = ensure_account(
        db,
        ledger.as_ref(),
        &manager,
        "4200",
        "Gain on disposal",
        AccountType::Income,
    )
    .await?;
    let loss_acc = ensure_account(
        db,
        ledger.as_ref(),
        &manager,
        "6200",
        "Loss on disposal",
        AccountType::Expense,
    )
    .await?;

    let accounts = ledger.list_accounts(db, &manager, COMPANY).await?;
    let cash_code = if accounts.iter().any(|a| a.code == "1800") {
        "1800"
    } else {
        "1000"
    };
    let sections = json!([
        {"report": "profit_and_loss", "name": "Revenue", "accounts": ["4000", "4200"]},
        {"report": "profit_and_loss", "name": "Direct costs", "accounts": ["5000"]},
        {"report": "profit_and_loss", "name": "Operating expenses", "accounts": ["6000", "6100", "6200"]},
        {"report": "balance_sheet", "name": "Cash and receivables", "accounts": [cash_code, "1100"]},
        {"report": "balance_sheet", "name": "Non-current assets", "accounts": ["1500", "1510"]},
        {"report": "balance_sheet", "name": "Current liabilities", "accounts": ["2000", "2100"]},
        {"report": "balance_sheet", "name": "Non-current liabilities", "accounts": ["2300"]},
        {"report": "cash_position", "name": "Bank and cash on hand", "accounts": [cash_code]}
    ]);
    assert_eq!(
        save_sections(db, services, &manager, sections).await?,
        "stored"
    );

    let year = ledger
        .list_fiscal_years(db, &manager, COMPANY)
        .await?
        .into_iter()
        .find(|y| y.start_date == date(2026, 1, 1))
        .ok_or("company 1 2026 fiscal year")?;
    let (prior_date, current_date, dep_month) = if with_comparative {
        (date(2026, 9, 15), date(2026, 10, 1), date(2026, 10, 1))
    } else {
        let open = year
            .periods
            .iter()
            .find(|p| p.status == PeriodStatus::Open)
            .ok_or("open period")?
            .start_date;
        (open, open, open.first_of_month())
    };
    if with_comparative {
        for (desc, lines) in [
            (
                "Share capital issued",
                vec![
                    NewLine::debit(cash, money("2000.00")),
                    NewLine::credit(capital, money("2000.00")),
                ],
            ),
            (
                "September credit sale",
                vec![
                    NewLine::debit(ar, money("600.00")),
                    NewLine::credit(sales, money("600.00")),
                ],
            ),
            (
                "September customer receipt",
                vec![
                    NewLine::debit(cash, money("450.00")),
                    NewLine::credit(ar, money("450.00")),
                ],
            ),
            (
                "September purchase",
                vec![
                    NewLine::debit(costs, money("250.00")),
                    NewLine::credit(ap, money("250.00")),
                ],
            ),
            (
                "September supplier payment",
                vec![
                    NewLine::debit(ap, money("150.00")),
                    NewLine::credit(cash, money("150.00")),
                ],
            ),
        ] {
            ledger
                .post_entry(
                    db,
                    &manager,
                    COMPANY,
                    &NewEntry {
                        entry_date: prior_date,
                        description: desc.into(),
                        reference: None,
                        lines,
                    },
                    &PostOptions::default(),
                )
                .await?;
        }
    }
    let mut equip_entry_id = None;
    for (desc, lines, is_equip) in [
        (
            "Credit sale to customer",
            vec![
                NewLine::debit(ar, money("800.00")),
                NewLine::credit(sales, money("800.00")),
            ],
            false,
        ),
        (
            "Customer receipt",
            vec![
                NewLine::debit(cash, money("500.00")),
                NewLine::credit(ar, money("500.00")),
            ],
            false,
        ),
        (
            "Credit purchase from supplier",
            vec![
                NewLine::debit(costs, money("400.00")),
                NewLine::credit(ap, money("400.00")),
            ],
            false,
        ),
        (
            "Supplier payment",
            vec![
                NewLine::debit(ap, money("250.00")),
                NewLine::credit(cash, money("250.00")),
            ],
            false,
        ),
        (
            "Purchase office equipment",
            vec![
                NewLine::debit(equip, money("1200.00")),
                NewLine::credit(cash, money("1200.00")),
            ],
            true,
        ),
        (
            "Bank loan drawn",
            vec![
                NewLine::debit(cash, money("5000.00")),
                NewLine::credit(loan, money("5000.00")),
            ],
            false,
        ),
        (
            "Bank loan repayment",
            vec![
                NewLine::debit(loan, money("500.00")),
                NewLine::credit(cash, money("500.00")),
            ],
            false,
        ),
        (
            "Dividend paid",
            vec![
                NewLine::debit(dividends, money("300.00")),
                NewLine::credit(cash, money("300.00")),
            ],
            false,
        ),
    ] {
        let entry = ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: current_date,
                    description: desc.into(),
                    reference: None,
                    lines,
                },
                &PostOptions::default(),
            )
            .await?;
        if is_equip {
            equip_entry_id = Some(entry.id);
        }
    }
    let revision = assets
        .create_category(
            db,
            &manager,
            COMPANY,
            "Statutory office equipment",
            &RevisionInput {
                cost_account_id: equip,
                accumulated_account_id: accum_dep,
                expense_account_id: dep_exp,
                gain_account_id: gain_acc,
                loss_account_id: loss_acc,
                assumptions: Assumptions {
                    method: Method::StraightLine,
                    life_months: 12,
                    annual_rate: None,
                },
                reason: "Statutory statements walkthrough".into(),
            },
        )
        .await?;
    let workstation = assets
        .acquire_from_entry(
            db,
            &manager,
            COMPANY,
            equip_entry_id.ok_or("equipment entry")?,
            1,
            &AcquisitionInput {
                category_revision_id: revision.id,
                description: "Office workstation".into(),
                in_service_date: dep_month,
                residual_value: None,
                method: None,
                life_months: None,
                annual_rate: None,

                dimensions: Vec::new(),
            },
        )
        .await?;
    let dep_run = assets.depreciate(db, &manager, COMPANY, dep_month).await?;
    println!(
        "fixed assets depreciation run {} posted entry {:?}",
        dep_run.id, dep_run.entry_id
    );
    Ok((prior_date, current_date, workstation.id))
}

async fn statutory_statements_proof(db: &mut Db, services: &Services) -> Outcome<()> {
    println!("\n== Statutory statements: Cash Flow & Changes in Equity (company 1)");
    let (_, post_date, workstation_id) = seed_statutory_with_asset(db, services, false).await?;
    let reports = services.get::<Reports>(SERVICE)?;
    let ledger = services.get::<Ledger>(LEDGER)?;
    let manager = sign_in(db, services, 1, 1).await?;
    let viewer = sign_in(db, services, 1, 2).await?;
    let contractor = sign_in(db, services, 1, 7).await?;
    let book = ledger.get_book(db, &manager, COMPANY).await?;
    let money = |text: &str| Money::parse(text, book.minor_units).expect("fixture amount");

    let year_2026 = Period {
        from: date(2026, 1, 1),
        to: date(2026, 12, 31),
    };
    let first_half = Period {
        from: date(2026, 1, 1),
        to: date(2026, 6, 30),
    };
    let cf = reports
        .cash_flow(db, &manager, COMPANY, &[year_2026, first_half], None)
        .await?;
    let pin = cf.header.through_entry_number;
    let pl = reports
        .profit_and_loss(db, &manager, COMPANY, &[year_2026, first_half], Some(pin))
        .await?;
    let cp_open = reports
        .cash_position(
            db,
            &manager,
            COMPANY,
            &[date(2025, 12, 31), date(2025, 12, 31)],
            Some(pin),
        )
        .await?;
    let cp_close = reports
        .cash_position(
            db,
            &manager,
            COMPANY,
            &[date(2026, 12, 31), date(2026, 6, 30)],
            Some(pin),
        )
        .await?;
    assert_eq!(cf.profit_or_loss, pl.net_income);
    assert_eq!(cf.opening_cash, cp_open.totals);
    assert_eq!(cf.closing_cash, cp_close.totals);
    assert_eq!(cf.unexplained_difference, vec![Money::ZERO, Money::ZERO]);
    assert!(
        cf.unexplained_accounts.is_empty(),
        "expected zero unexplained accounts, got {:?}",
        cf.unexplained_accounts
    );
    assert!(cf
        .non_cash_adjustments
        .iter()
        .any(|r| r.code == "1510" && r.amounts[0] == money("100.00")));
    assert!(cf.working_capital_changes.iter().any(|r| r.code == "1100"));
    assert!(cf.working_capital_changes.iter().any(|r| r.code == "2000"));
    assert!(cf.investing_activities.iter().any(|r| r.code == "1500"
        && r.direction == CashFlowDirection::Payment
        && r.amounts[0] == money("-1200.00")));
    assert!(cf.financing_activities.iter().any(|r| r.code == "2300"
        && r.direction == CashFlowDirection::Receipt
        && r.amounts[0] == money("5000.00")));
    assert!(cf.financing_activities.iter().any(|r| r.code == "2300"
        && r.direction == CashFlowDirection::Payment
        && r.amounts[0] == money("-500.00")));
    assert!(cf.financing_activities.iter().any(|r| r.code == "3200"
        && r.direction == CashFlowDirection::Payment
        && r.amounts[0] == money("-300.00")));
    println!(
        "cash flow ties to cash position with zero unexplained difference (operating {:?}, investing {:?}, financing {:?}, net change {:?})",
        cf.operating_totals, cf.investing_totals, cf.financing_totals, cf.net_change_in_cash
    );

    // Override 2300 as excluded via agent contract -> unexplained difference names 2300.
    let bad = call_safe_write(
        db,
        services,
        &viewer,
        "finance.reports.cash_flow_classifications.set",
        &json!({"company_id": COMPANY, "classifications": [{"account": "2300", "classification": "excluded"}]}),
    )
    .await;
    assert!(matches!(
        bad,
        Err(bilibi_agent_api::Error::Forbidden
            | bilibi_agent_api::Error::Backend(bilibi_database::Error::Forbidden))
    ));
    call_safe_write(
        db,
        services,
        &manager,
        "finance.reports.cash_flow_classifications.set",
        &json!({"company_id": COMPANY, "classifications": [{"account": "2300", "classification": "excluded"}]}),
    )
    .await?;
    let broken = reports
        .cash_flow(db, &manager, COMPANY, &[year_2026], Some(pin))
        .await?;
    assert_eq!(broken.unexplained_difference[0], money("4500.00"));
    assert!(broken
        .unexplained_accounts
        .iter()
        .any(|a| a.code == "2300" && a.amounts[0] == money("4500.00")));
    println!(
        "unexplained difference detected and attributed to 2300: {}",
        broken.unexplained_difference[0]
    );
    call_safe_write(
        db,
        services,
        &manager,
        "finance.reports.cash_flow_classifications.set",
        &json!({"company_id": COMPANY, "classifications": []}),
    )
    .await?;
    let fixed = reports
        .cash_flow(db, &manager, COMPANY, &[year_2026], Some(pin))
        .await?;
    assert_eq!(fixed.unexplained_difference[0], Money::ZERO);

    // Statement of changes in equity ties to Balance Sheet.
    let cie = reports
        .changes_in_equity(db, &manager, COMPANY, &[year_2026, first_half], Some(pin))
        .await?;
    let bs_open = reports
        .balance_sheet(
            db,
            &manager,
            COMPANY,
            &[date(2025, 12, 31), date(2025, 12, 31)],
            Some(pin),
        )
        .await?;
    let bs_close = reports
        .balance_sheet(
            db,
            &manager,
            COMPANY,
            &[date(2026, 12, 31), date(2026, 6, 30)],
            Some(pin),
        )
        .await?;
    let bs_open_eq = &bs_open
        .groups
        .iter()
        .find(|g| g.account_type == AccountType::Equity)
        .unwrap()
        .totals;
    let bs_close_eq = &bs_close
        .groups
        .iter()
        .find(|g| g.account_type == AccountType::Equity)
        .unwrap()
        .totals;
    assert_eq!(cie.opening_total_equity, *bs_open_eq);
    assert_eq!(cie.closing_total_equity, *bs_close_eq);
    assert_eq!(cie.profit_or_loss, pl.net_income);
    for i in 0..2 {
        assert_eq!(
            cie.opening_total_equity[i] + cie.profit_or_loss[i] + cie.total_other_movements[i],
            cie.closing_total_equity[i]
        );
    }
    assert!(cie
        .accounts
        .iter()
        .any(|a| a.code == "3200" && a.other_movements[0] == money("-300.00")));

    // Issue immutable snapshots, then change classification and verify snapshot stays frozen.
    let issued_cf = reports
        .issue_report(
            db,
            &manager,
            COMPANY,
            &Issue::CashFlow(vec![year_2026, first_half]),
            Some(pin),
        )
        .await?;
    let issued_cie = reports
        .issue_report(
            db,
            &manager,
            COMPANY,
            &Issue::ChangesInEquity(vec![year_2026, first_half]),
            Some(pin),
        )
        .await?;
    call_safe_write(
        db,
        services,
        &manager,
        "finance.reports.cash_flow_classifications.set",
        &json!({"company_id": COMPANY, "classifications": [{"account": "2300", "classification": "operating_working_capital"}]}),
    )
    .await?;
    assert_eq!(
        reports
            .get_issued_report(db, &viewer, COMPANY, issued_cf.id)
            .await?,
        issued_cf
    );
    assert_eq!(
        reports
            .get_issued_report(db, &viewer, COMPANY, issued_cie.id)
            .await?,
        issued_cie
    );
    call_safe_write(
        db,
        services,
        &manager,
        "finance.reports.cash_flow_classifications.set",
        &json!({"company_id": COMPANY, "classifications": []}),
    )
    .await?;

    // Pinned reproduction across a later posting.
    let accounts = ledger.list_accounts(db, &manager, COMPANY).await?;
    let cash = accounts.iter().find(|a| a.code == "1000").unwrap().id;
    let sales = accounts.iter().find(|a| a.code == "4000").unwrap().id;
    ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: post_date,
                description: "Post after pin".into(),
                reference: None,
                lines: vec![
                    NewLine::debit(cash, money("25.00")),
                    NewLine::credit(sales, money("25.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    assert_eq!(
        reports
            .cash_flow(db, &manager, COMPANY, &[year_2026, first_half], Some(pin))
            .await?,
        cf
    );
    assert_eq!(
        reports
            .changes_in_equity(db, &manager, COMPANY, &[year_2026, first_half], Some(pin))
            .await?,
        cie
    );

    // Exercise all new agent read/write contracts + refusals.
    let registry = services.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?;
    {
        let client = db.get().await?;
        let cf_api = registry
            .call_on(
                &**client,
                &manager,
                "finance.reports.cash_flow.get",
                &json!({"company_id": COMPANY, "periods": [{"from": "2026-01-01", "to": "2026-12-31"}], "through_entry_number": pin}),
            )
            .await?;
        assert_eq!(
            Money::parse(
                cf_api["result"]["unexplained_difference"][0]
                    .as_str()
                    .unwrap(),
                book.minor_units
            )?,
            Money::ZERO
        );
        let cie_api = registry
            .call_on(
                &**client,
                &manager,
                "finance.reports.changes_in_equity.get",
                &json!({"company_id": COMPANY, "periods": [{"from": "2026-01-01", "to": "2026-12-31"}], "through_entry_number": pin}),
            )
            .await?;
        assert_eq!(
            Money::parse(
                cie_api["result"]["closing_total_equity"][0]
                    .as_str()
                    .unwrap(),
                book.minor_units
            )?,
            cie.closing_total_equity[0]
        );
        let cls_api = registry
            .call_on(
                &**client,
                &manager,
                "finance.reports.cash_flow_classifications.get",
                &json!({"company_id": COMPANY}),
            )
            .await?;
        assert!(cls_api["result"]["accounts"]
            .as_array()
            .is_some_and(|a| !a.is_empty()));
        assert!(registry
            .call_on(
                &**client,
                &contractor,
                "finance.reports.cash_flow.get",
                &json!({"company_id": COMPANY, "periods": [{"from": "2026-01-01", "to": "2026-12-31"}]}),
            )
            .await
            .is_err());
    }

    let issued_via_api = call_safe_write(
        db,
        services,
        &manager,
        "finance.reports.issue",
        &json!({"company_id": COMPANY, "kind": "cash_flow", "periods": [{"from": "2026-01-01", "to": "2026-12-31"}], "through_entry_number": pin}),
    )
    .await?;
    let issued_id = issued_via_api["id"].as_i64().unwrap();
    {
        let client = db.get().await?;
        let list_api = registry
            .call_on(
                &**client,
                &viewer,
                "finance.reports.issued.list",
                &json!({"company_id": COMPANY, "kind": "cash_flow"}),
            )
            .await?;
        assert!(list_api["result"]["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == issued_id));
        let get_api = registry
            .call_on(
                &**client,
                &viewer,
                "finance.reports.issued.get",
                &json!({"company_id": COMPANY, "report_id": issued_id}),
            )
            .await?;
        assert_eq!(get_api["result"]["kind"], "cash_flow");
    }

    // Omar review reproductions (Findings 1, 2, 4, 5, 6, 7) on isolated empty open months.
    let assets = services.get::<FixedAssets>(bilibi_finance_fixed_assets::SERVICE)?;
    let admin = sign_in(db, services, 1, 4).await?;
    let equip = accounts.iter().find(|a| a.code == "1500").unwrap().id;
    let ap = accounts.iter().find(|a| a.code == "2000").unwrap().id;
    let loan = accounts.iter().find(|a| a.code == "2300").unwrap().id;
    let charges = accounts.iter().find(|a| a.code == "6000").unwrap().id;
    let year_periods = ledger
        .list_fiscal_years(db, &manager, COMPANY)
        .await?
        .into_iter()
        .find(|y| y.start_date == date(2026, 1, 1))
        .ok_or("2026 fiscal year")?
        .periods;
    let mut clean_months = Vec::new();
    for p in year_periods.iter().rev() {
        if p.status == PeriodStatus::Open
            && p.start_date > post_date
            && ledger
                .list_entries(
                    db,
                    &manager,
                    COMPANY,
                    &EntryQuery {
                        from: Some(p.start_date),
                        to: Some(p.end_date),
                        ..Default::default()
                    },
                )
                .await?
                .is_empty()
        {
            clean_months.push(Period {
                from: p.start_date,
                to: p.end_date,
            });
            if clean_months.len() == 3 {
                break;
            }
        }
    }
    assert_eq!(clean_months.len(), 3, "expected 3 empty open 2026 months");
    let (m1, m2, m3) = (clean_months[2], clean_months[1], clean_months[0]);

    // Finding 1a: unpaid equipment (Dr Equipment 100 / Cr AP 100) has zero cash impact.
    ledger
        .post_entry(
            db,
            &manager,
            COMPANY,
            &NewEntry {
                entry_date: m1.from,
                description: "Unpaid equipment".into(),
                reference: None,
                lines: vec![
                    NewLine::debit(equip, money("100.00")),
                    NewLine::credit(ap, money("100.00")),
                ],
            },
            &PostOptions::default(),
        )
        .await?;
    let cf_unpaid = reports
        .cash_flow(db, &manager, COMPANY, &[m1], None)
        .await?;
    assert_eq!(cf_unpaid.operating_totals[0], Money::ZERO);
    assert_eq!(cf_unpaid.investing_totals[0], Money::ZERO);
    assert_eq!(cf_unpaid.financing_totals[0], Money::ZERO);
    assert_eq!(cf_unpaid.unexplained_difference[0], Money::ZERO);

    // Finding 1b: fixed asset disposal (cost 1200, accum dep 100, proceeds 1150 -> gain 50).
    let mut disposal_date = None;
    let next_start = post_date.last_of_month().tomorrow()?;
    let next_before_end = next_start.last_of_month();
    let mut probe = next_start;
    while probe < next_before_end {
        if year_periods
            .iter()
            .any(|p| p.status == PeriodStatus::Open && p.start_date <= probe && probe <= p.end_date)
            && ledger
                .list_entries(
                    db,
                    &manager,
                    COMPANY,
                    &EntryQuery {
                        from: Some(probe),
                        to: Some(probe),
                        ..Default::default()
                    },
                )
                .await?
                .is_empty()
        {
            disposal_date = Some(probe);
            break;
        }
        probe = probe.tomorrow()?;
    }
    let disposal_date = disposal_date.ok_or("empty disposal date after dep_month")?;
    let disposal_period = Period {
        from: disposal_date,
        to: disposal_date,
    };
    assets
        .dispose(
            db,
            &manager,
            COMPANY,
            workstation_id,
            &DisposalInput {
                event: EventInput {
                    effective_date: disposal_date,
                    reason: "Statutory disposal proof".into(),
                },
                proceeds: money("1150.00"),
                settlement_account_id: Some(cash),
            },
        )
        .await?;
    let cf_disposal = reports
        .cash_flow(db, &manager, COMPANY, &[disposal_period], None)
        .await?;
    assert_eq!(cf_disposal.profit_or_loss[0], money("50.00"));
    assert_eq!(cf_disposal.operating_totals[0], Money::ZERO);
    assert!(cf_disposal
        .non_cash_adjustments
        .iter()
        .any(|r| r.code == "4200" && r.amounts[0] == money("-50.00")));
    assert!(cf_disposal.investing_activities.iter().any(|r| {
        r.code == "1500"
            && r.direction == CashFlowDirection::Receipt
            && r.amounts[0] == money("1150.00")
    }));
    assert_eq!(cf_disposal.investing_totals[0], money("1150.00"));
    assert_eq!(cf_disposal.unexplained_difference[0], Money::ZERO);
    {
        let client = db.get().await?;
        let cls_after_disposal = registry
            .call_on(
                &**client,
                &manager,
                "finance.reports.cash_flow_classifications.get",
                &json!({"company_id": COMPANY}),
            )
            .await?;
        assert_eq!(
            cls_after_disposal["result"]["accounts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["code"] == "1500")
                .unwrap()["classification"],
            "investing"
        );
    }

    // Finding 1c & 2: P&L override to Financing + gross loan draw & repayment in m3.
    for (desc, lines) in [
        (
            "Overridden financing charge",
            vec![
                NewLine::debit(charges, money("75.00")),
                NewLine::credit(cash, money("75.00")),
            ],
        ),
        (
            "Gross loan draw",
            vec![
                NewLine::debit(cash, money("1000.00")),
                NewLine::credit(loan, money("1000.00")),
            ],
        ),
        (
            "Gross loan repayment",
            vec![
                NewLine::debit(loan, money("400.00")),
                NewLine::credit(cash, money("400.00")),
            ],
        ),
    ] {
        ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: m3.from,
                    description: desc.into(),
                    reference: None,
                    lines,
                },
                &PostOptions::default(),
            )
            .await?;
    }
    call_safe_write(
        db,
        services,
        &manager,
        "finance.reports.cash_flow_classifications.update",
        &json!({"company_id": COMPANY, "account": "6000", "classification": "financing"}),
    )
    .await?;
    let cf_gross = reports
        .cash_flow(db, &manager, COMPANY, &[m3], None)
        .await?;
    assert_eq!(cf_gross.operating_totals[0], Money::ZERO);
    assert!(cf_gross.financing_activities.iter().any(|r| {
        r.code == "6000"
            && r.direction == CashFlowDirection::Payment
            && r.amounts[0] == money("-75.00")
    }));
    assert!(cf_gross.financing_activities.iter().any(|r| {
        r.code == "2300"
            && r.direction == CashFlowDirection::Receipt
            && r.amounts[0] == money("1000.00")
    }));
    assert!(cf_gross.financing_activities.iter().any(|r| {
        r.code == "2300"
            && r.direction == CashFlowDirection::Payment
            && r.amounts[0] == money("-400.00")
    }));
    assert_eq!(cf_gross.unexplained_difference[0], Money::ZERO);
    call_safe_write(
        db,
        services,
        &manager,
        "finance.reports.cash_flow_classifications.update",
        &json!({"company_id": COMPANY, "account": "6000", "classification": "default"}),
    )
    .await?;

    // Finding 4: stale expected_fingerprint refused on finance.reports.issue.
    let stale = call_safe_write(
        db,
        services,
        &manager,
        "finance.reports.issue",
        &json!({
            "company_id": COMPANY,
            "kind": "cash_flow",
            "periods": [{"from": "2026-01-01", "to": "2026-12-31"}],
            "through_entry_number": pin,
            "expected_fingerprint": "0".repeat(64),
        }),
    )
    .await;
    assert!(matches!(
        stale,
        Err(bilibi_agent_api::Error::Backend(
            bilibi_database::Error::Conflict
        ))
    ));

    // Finding 5: single-account atomic update preserves unrelated overrides.
    call_safe_write(
        db,
        services,
        &manager,
        "finance.reports.cash_flow_classifications.update",
        &json!({"company_id": COMPANY, "account": "4000", "classification": "investing"}),
    )
    .await?;
    call_safe_write(
        db,
        services,
        &manager,
        "finance.reports.cash_flow_classifications.update",
        &json!({"company_id": COMPANY, "account": "5000", "classification": "financing"}),
    )
    .await?;
    {
        let client = db.get().await?;
        let both = registry
            .call_on(
                &**client,
                &manager,
                "finance.reports.cash_flow_classifications.get",
                &json!({"company_id": COMPANY}),
            )
            .await?;
        let rows_both = both["result"]["accounts"].as_array().unwrap();
        assert_eq!(
            rows_both.iter().find(|a| a["code"] == "4000").unwrap()["classification"],
            "investing"
        );
        assert_eq!(
            rows_both.iter().find(|a| a["code"] == "5000").unwrap()["classification"],
            "financing"
        );
    }
    for code in ["4000", "5000"] {
        call_safe_write(
            db,
            services,
            &manager,
            "finance.reports.cash_flow_classifications.update",
            &json!({"company_id": COMPANY, "account": code, "classification": "default"}),
        )
        .await?;
    }

    // Finding 6 & 7: unopened book returns empty accounts cleanly, and archived company refuses writes via require_writable.
    {
        use bilibi_company::{CompanyService, CreateOutcome, NewCompany};
        let companies = services.get::<CompanyService>(bilibi_company::SERVICE)?;
        let arch = match companies
            .create_company(
                db,
                &admin,
                &NewCompany {
                    name: "Unopened and archived CF check".into(),
                    ..NewCompany::default()
                },
            )
            .await?
        {
            CreateOutcome::Created(c) => c.id,
            other => return Err(format!("company create refused: {other:?}").into()),
        };
        crate::give_desk(db, 1, 4, arch).await?;
        {
            let client = db.get().await?;
            let unopened = registry
                .call_on(
                    &**client,
                    &admin,
                    "finance.reports.cash_flow_classifications.get",
                    &json!({"company_id": arch}),
                )
                .await?;
            assert_eq!(unopened["result"]["accounts"], json!([]));
        }
        companies
            .archive_company(db, &admin, arch, Some("Finding 7 archived proof"))
            .await?;
        let archived_write = call_safe_write(
            db,
            services,
            &admin,
            "finance.reports.cash_flow_classifications.update",
            &json!({"company_id": arch, "account": "1000", "classification": "excluded"}),
        )
        .await;
        assert!(archived_write.is_err());
    }

    // Re-review probes 1, 2, 3a, 3b on isolated empty open month m2.
    {
        let payables = services.get::<Payables>(PAYABLES)?;
        // The admin approves these bills, so a third person releases their
        // payments.
        replace_role(db, services, 3, "clerk", "finance").await?;
        crate::give_desk(db, 1, 3, COMPANY).await?;
        let payer = sign_in(db, services, 1, 3).await?;
        let costs = accounts.iter().find(|a| a.code == "5000").unwrap().id;
        let vendor = payables
            .list_vendors(db, &manager, COMPANY, 0, 10)
            .await?
            .into_iter()
            .next()
            .ok_or("company 1 vendor for equipment bill probe")?;

        let bill_date = m2.from;
        let pay_date = bill_date.tomorrow()?;
        let ord_bill_date = pay_date.tomorrow()?;
        let ord_pay_date = ord_bill_date.tomorrow()?;
        let d_mixed = ord_pay_date.tomorrow()?;
        let d_compound = d_mixed.tomorrow()?;
        let d_ambig = d_compound.tomorrow()?;
        let d_ambig_rev = d_ambig.tomorrow()?;
        assert!(d_ambig_rev <= m2.to, "expected m2 to fit all probe dates");

        // Probe 1a: Payables equipment bill (100.00) + allocated payment (100.00).
        let eq_bill = payables
            .create_bill(
                db,
                &manager,
                COMPANY,
                &NewDocument {
                    vendor_id: Some(vendor.id),
                    party_document_number: Some("EQ-731".into()),
                    document_date: bill_date,
                    due_date: Some(pay_date),
                    currency_code: None,
                    exchange_rate: None,
                    description: Some("Probe 1 equipment bill".into()),
                    lines: vec![DocumentLineInput {
                        tariff_code: None,
                        description: "Office workstation".into(),
                        account_id: equip,
                        amount: money("100.00"),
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
        let eq_posted =
            crate::payables::approve_then_post(db, &payables, &admin, &admin, COMPANY, eq_bill.id)
                .await?;
        let eq_bill_pin = eq_posted
            .entry_number
            .ok_or("equipment bill entry_number")?;
        let eq_req = payables
            .submit_payment(
                db,
                &manager,
                COMPANY,
                &NewPayment {
                    payment_date: pay_date,
                    vendor_id: Some(vendor.id),
                    supplier_key: None,
                    paid_from_account_id: cash,
                    exchange_rate: None,
                    reference: None,
                    description: Some("Probe 1 equipment payment".into()),
                    allocations: vec![AllocationInput {
                        document_id: eq_bill.id,
                        amount: money("100.00"),
                    }],
                    already_paid: false,
                },
            )
            .await?;
        let _eq_pay = payables
            .approve_payment(db, &payer, COMPANY, eq_req.id)
            .await?;

        let bill_only_window = Period {
            from: bill_date,
            to: bill_date,
        };
        let cf_bill_only = reports
            .cash_flow(
                db,
                &manager,
                COMPANY,
                &[bill_only_window],
                Some(eq_bill_pin),
            )
            .await?;
        assert_eq!(cf_bill_only.operating_totals[0], Money::ZERO);
        assert_eq!(cf_bill_only.investing_totals[0], Money::ZERO);
        assert_eq!(cf_bill_only.unexplained_difference[0], Money::ZERO);

        let pay_only_window = Period {
            from: pay_date,
            to: pay_date,
        };
        let cf_pay_only = reports
            .cash_flow(db, &manager, COMPANY, &[pay_only_window], None)
            .await?;
        assert_eq!(cf_pay_only.operating_totals[0], Money::ZERO);
        assert_eq!(cf_pay_only.investing_totals[0], money("-100.00"));
        assert!(cf_pay_only.investing_activities.iter().any(|r| {
            r.code == "1500"
                && r.direction == CashFlowDirection::Payment
                && r.amounts[0] == money("-100.00")
        }));
        assert_eq!(cf_pay_only.unexplained_difference[0], Money::ZERO);

        let combined_window = Period {
            from: bill_date,
            to: pay_date,
        };
        let cf_combined = reports
            .cash_flow(db, &manager, COMPANY, &[combined_window], None)
            .await?;
        assert_eq!(cf_combined.operating_totals[0], Money::ZERO);
        assert_eq!(cf_combined.investing_totals[0], money("-100.00"));
        assert_eq!(cf_combined.unexplained_difference[0], Money::ZERO);

        // Probe 1b: Ordinary supplier bill (60.00) + payment stays operating.
        let ord_bill = payables
            .create_bill(
                db,
                &manager,
                COMPANY,
                &NewDocument {
                    vendor_id: Some(vendor.id),
                    party_document_number: Some("SUP-732".into()),
                    document_date: ord_bill_date,
                    due_date: Some(ord_pay_date),
                    currency_code: None,
                    exchange_rate: None,
                    description: Some("Probe 1 ordinary supplier bill".into()),
                    lines: vec![DocumentLineInput {
                        tariff_code: None,
                        description: "Supplier goods".into(),
                        account_id: costs,
                        amount: money("60.00"),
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
        let _ =
            crate::payables::approve_then_post(db, &payables, &admin, &admin, COMPANY, ord_bill.id)
                .await?;
        let ord_req = payables
            .submit_payment(
                db,
                &manager,
                COMPANY,
                &NewPayment {
                    payment_date: ord_pay_date,
                    vendor_id: Some(vendor.id),
                    supplier_key: None,
                    paid_from_account_id: cash,
                    exchange_rate: None,
                    reference: None,
                    description: Some("Probe 1 ordinary payment".into()),
                    allocations: vec![AllocationInput {
                        document_id: ord_bill.id,
                        amount: money("60.00"),
                    }],
                    already_paid: false,
                },
            )
            .await?;
        let _ = payables
            .approve_payment(db, &payer, COMPANY, ord_req.id)
            .await?;
        let ord_window = Period {
            from: ord_bill_date,
            to: ord_pay_date,
        };
        let cf_ord = reports
            .cash_flow(db, &manager, COMPANY, &[ord_window], None)
            .await?;
        assert_eq!(cf_ord.operating_totals[0], money("-60.00"));
        assert_eq!(cf_ord.investing_totals[0], Money::ZERO);
        assert_eq!(cf_ord.unexplained_difference[0], Money::ZERO);

        // Probe 2: 900.00 equipment and 100.00 operating expense paid together in one journal.
        ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: d_mixed,
                    description: "Probe 2 equipment plus expense paid together".into(),
                    reference: None,
                    lines: vec![
                        NewLine::debit(equip, money("900.00")),
                        NewLine::debit(charges, money("100.00")),
                        NewLine::credit(cash, money("1000.00")),
                    ],
                },
                &PostOptions::default(),
            )
            .await?;
        let mixed_window = Period {
            from: d_mixed,
            to: d_mixed,
        };
        let cf_mixed = reports
            .cash_flow(db, &manager, COMPANY, &[mixed_window], None)
            .await?;
        assert_eq!(cf_mixed.operating_totals[0], money("-100.00"));
        assert_eq!(cf_mixed.investing_totals[0], money("-900.00"));
        assert!(cf_mixed.investing_activities.iter().any(|r| {
            r.code == "1500"
                && r.direction == CashFlowDirection::Payment
                && r.amounts[0] == money("-900.00")
        }));
        assert!(cf_mixed.ambiguous_entries.is_empty());
        assert_eq!(cf_mixed.unexplained_difference[0], Money::ZERO);

        // Probe 3a: compound bank journal with separate cash receipts (1,000.00) and loan repayments (400.00).
        ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: d_compound,
                    description: "Probe 3a compound draw and repayment with separate cash lines"
                        .into(),
                    reference: None,
                    lines: vec![
                        NewLine::debit(cash, money("1000.00")),
                        NewLine::credit(loan, money("1000.00")),
                        NewLine::debit(loan, money("400.00")),
                        NewLine::credit(cash, money("400.00")),
                    ],
                },
                &PostOptions::default(),
            )
            .await?;
        let compound_window = Period {
            from: d_compound,
            to: d_compound,
        };
        let cf_compound = reports
            .cash_flow(db, &manager, COMPANY, &[compound_window], None)
            .await?;
        assert_eq!(cf_compound.operating_totals[0], Money::ZERO);
        assert!(cf_compound.financing_activities.iter().any(|r| {
            r.code == "2300"
                && r.direction == CashFlowDirection::Receipt
                && r.amounts[0] == money("1000.00")
        }));
        assert!(cf_compound.financing_activities.iter().any(|r| {
            r.code == "2300"
                && r.direction == CashFlowDirection::Payment
                && r.amounts[0] == money("-400.00")
        }));
        assert_eq!(cf_compound.financing_totals[0], money("600.00"));
        assert!(cf_compound.ambiguous_entries.is_empty());
        assert_eq!(cf_compound.unexplained_difference[0], Money::ZERO);

        // Probe 3b: ambiguous compound entry with netted cash line surfaced before issuance.
        let ambig = ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: d_ambig,
                    description: "Probe 3b ambiguous netted loan draw and repayment".into(),
                    reference: None,
                    lines: vec![
                        NewLine::debit(cash, money("600.00")),
                        NewLine::credit(loan, money("1000.00")),
                        NewLine::debit(loan, money("400.00")),
                    ],
                },
                &PostOptions::default(),
            )
            .await?;
        let ambig_window = Period {
            from: d_ambig,
            to: d_ambig,
        };
        let cf_ambig = reports
            .cash_flow(db, &manager, COMPANY, &[ambig_window], None)
            .await?;
        assert_eq!(cf_ambig.ambiguous_entries.len(), 1);
        assert_eq!(
            cf_ambig.ambiguous_entries[0].entry_number,
            ambig.entry_number
        );
        assert_eq!(cf_ambig.unexplained_difference[0], money("600.00"));
        {
            let bilibi_agent_api::Handler::SafeWrite(handler) = registry.operations
                ["finance.reports.issue"]
                .definition
                .handler
            else {
                return Err("expected SafeWrite for finance.reports.issue".into());
            };
            let client = db.get().await?;
            let review = handler
                .preview(
                    &**client,
                    &manager,
                    &json!({
                        "company_id": COMPANY,
                        "kind": "cash_flow",
                        "periods": [{"from": d_ambig.to_string(), "to": d_ambig.to_string()}],
                    }),
                )
                .await?;
            let env = review.envelope("finance.reports.issue");
            let surfaced = env["result"]["ambiguous_entries"]
                .as_array()
                .ok_or("ambiguous_entries in issue preview")?;
            assert_eq!(surfaced.len(), 1);
            assert_eq!(surfaced[0]["entry_number"], ambig.entry_number);
        }
        ledger
            .reverse_entry(
                db,
                &manager,
                COMPANY,
                ambig.id,
                &Reversal {
                    entry_date: d_ambig_rev,
                    description: "Reverse ambiguous probe entry".into(),
                    reference: None,
                },
            )
            .await?;
        let cf_year = reports
            .cash_flow(
                db,
                &manager,
                COMPANY,
                &[Period {
                    from: date(2026, 1, 1),
                    to: date(2026, 12, 31),
                }],
                None,
            )
            .await?;
        assert!(cf_year.ambiguous_entries.is_empty());
        assert_eq!(cf_year.unexplained_difference[0], Money::ZERO);

        // Probe 5: Deferred collection of credit equipment-sale proceeds lands in investing,
        // while ordinary customer receipts on 1100 remain in operating working capital.
        let ar = accounts.iter().find(|a| a.code == "1100").unwrap().id;
        let prev_month = m3.from.yesterday()?.first_of_month();
        let d_acq = prev_month;
        let d_credit_disp = m3.from.tomorrow()?;
        let d_credit_collect = d_credit_disp.tomorrow()?;
        let d_ord_collect = d_credit_collect.tomorrow()?;
        assert!(d_ord_collect < m3.to);

        let eq_entry = ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: d_acq,
                    description: "Probe 5 credit-disposal workstation acquisition".into(),
                    reference: None,
                    lines: vec![
                        NewLine::debit(equip, money("1200.00")),
                        NewLine::credit(cash, money("1200.00")),
                    ],
                },
                &PostOptions::default(),
            )
            .await?;
        let eq_cat = assets
            .list_categories(db, &manager, COMPANY)
            .await?
            .into_iter()
            .find(|c| c.name == "Statutory office equipment")
            .ok_or("Statutory office equipment category")?;
        let credit_asset = assets
            .acquire_from_entry(
                db,
                &manager,
                COMPANY,
                eq_entry.id,
                1,
                &AcquisitionInput {
                    category_revision_id: eq_cat.revision.id,
                    description: "Credit-disposed workstation".into(),
                    in_service_date: d_acq,
                    residual_value: None,
                    method: None,
                    life_months: None,
                    annual_rate: None,

                    dimensions: Vec::new(),
                },
            )
            .await?;
        assets.depreciate(db, &manager, COMPANY, prev_month).await?;

        assets
            .dispose(
                db,
                &manager,
                COMPANY,
                credit_asset.id,
                &DisposalInput {
                    event: EventInput {
                        effective_date: d_credit_disp,
                        reason: "Probe 5 credit disposal".into(),
                    },
                    proceeds: money("1150.00"),
                    settlement_account_id: Some(ar),
                },
            )
            .await?;
        ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: d_credit_collect,
                    description: "Probe 5 deferred equipment disposal collection".into(),
                    reference: None,
                    lines: vec![
                        NewLine::debit(cash, money("1150.00")),
                        NewLine::credit(ar, money("1150.00")),
                    ],
                },
                &PostOptions::default(),
            )
            .await?;
        ledger
            .post_entry(
                db,
                &manager,
                COMPANY,
                &NewEntry {
                    entry_date: d_ord_collect,
                    description: "Probe 5 ordinary customer receipt".into(),
                    reference: None,
                    lines: vec![
                        NewLine::debit(cash, money("100.00")),
                        NewLine::credit(ar, money("100.00")),
                    ],
                },
                &PostOptions::default(),
            )
            .await?;

        let disp_only = Period {
            from: d_credit_disp,
            to: d_credit_disp,
        };
        let collect_only = Period {
            from: d_credit_collect,
            to: d_credit_collect,
        };
        let combined = Period {
            from: d_credit_disp,
            to: d_credit_collect,
        };
        let ord_only = Period {
            from: d_ord_collect,
            to: d_ord_collect,
        };

        let cf_disp = reports
            .cash_flow(db, &manager, COMPANY, &[disp_only], None)
            .await?;
        assert_eq!(cf_disp.profit_or_loss[0], money("50.00"));
        assert!(cf_disp
            .non_cash_adjustments
            .iter()
            .any(|r| r.code == "4200" && r.amounts[0] == money("-50.00")));
        assert!(cf_disp.working_capital_changes.is_empty());
        assert_eq!(cf_disp.operating_totals[0], Money::ZERO);
        assert_eq!(cf_disp.investing_totals[0], Money::ZERO);
        assert_eq!(cf_disp.unexplained_difference[0], Money::ZERO);

        let cf_collect = reports
            .cash_flow(db, &manager, COMPANY, &[collect_only, combined], None)
            .await?;
        assert_eq!(cf_collect.profit_or_loss, vec![Money::ZERO, money("50.00")]);
        assert!(cf_collect.working_capital_changes.is_empty());
        assert_eq!(cf_collect.operating_totals, vec![Money::ZERO, Money::ZERO]);
        assert!(cf_collect
            .investing_activities
            .iter()
            .any(|r| r.code == "1500"
                && r.direction == CashFlowDirection::Receipt
                && r.amounts == vec![money("1150.00"), money("1150.00")]));
        assert_eq!(
            cf_collect.investing_totals,
            vec![money("1150.00"), money("1150.00")]
        );
        assert_eq!(
            cf_collect.net_change_in_cash,
            vec![money("1150.00"), money("1150.00")]
        );
        assert_eq!(
            cf_collect.unexplained_difference,
            vec![Money::ZERO, Money::ZERO]
        );

        let cf_ord = reports
            .cash_flow(db, &manager, COMPANY, &[ord_only], None)
            .await?;
        assert_eq!(cf_ord.operating_totals[0], money("100.00"));
        assert!(cf_ord
            .working_capital_changes
            .iter()
            .any(|r| r.code == "1100" && r.amounts[0] == money("100.00")));
        assert_eq!(cf_ord.investing_totals[0], Money::ZERO);
        assert_eq!(cf_ord.unexplained_difference[0], Money::ZERO);

        let cf_year_after = reports
            .cash_flow(
                db,
                &manager,
                COMPANY,
                &[Period {
                    from: date(2026, 1, 1),
                    to: date(2026, 12, 31),
                }],
                None,
            )
            .await?;
        assert!(cf_year_after.ambiguous_entries.is_empty());
        assert_eq!(cf_year_after.unexplained_difference[0], Money::ZERO);
    }

    replace_role(db, services, 3, "finance", "clerk").await?;
    println!("PASS statutory statements proof: cash flow, changes in equity, snapshots & agent contracts");
    Ok(())
}

/// Called at the very end of the full finance walkthrough to close Company 001's
/// 2026 fiscal year and verify ChangesInEquity ties 3100 Retained earnings to the closing entry.
pub async fn prove_closed_year_equity(db: &mut Db, services: &Services) -> Outcome<()> {
    let ledger = services.get::<Ledger>(LEDGER)?;
    let reports = services.get::<Reports>(SERVICE)?;
    let manager = sign_in(db, services, 1, 1).await?;
    let accounts = ledger.list_accounts(db, &manager, COMPANY).await?;
    if let Some(re) = accounts.iter().find(|a| a.code == "3100") {
        if !re.retained_earnings {
            ledger
                .update_account(
                    db,
                    &manager,
                    COMPANY,
                    re.id,
                    &AccountChange {
                        retained_earnings: Some(true),
                        ..Default::default()
                    },
                )
                .await?;
        }
    }
    let year_2026 = ledger
        .list_fiscal_years(db, &manager, COMPANY)
        .await?
        .into_iter()
        .find(|y| y.start_date == date(2026, 1, 1))
        .ok_or("company 1 2026 fiscal year")?;
    for p in &year_2026.periods[..11] {
        if p.status == PeriodStatus::Open {
            ledger
                .close_period(db, &manager, COMPANY, p.id, None)
                .await?;
        }
    }
    let closed = ledger
        .close_fiscal_year(db, &manager, COMPANY, year_2026.id, &YearClose::default())
        .await?;
    let eid = closed.closing_entry_id.ok_or("company 1 closing entry")?;
    let entry = ledger.get_entry(db, &manager, COMPANY, eid).await?;
    let full = Period {
        from: date(2026, 1, 1),
        to: date(2026, 12, 31),
    };
    let cie = reports
        .changes_in_equity(db, &manager, COMPANY, &[full], None)
        .await?;
    let bs = reports
        .balance_sheet(db, &manager, COMPANY, &[date(2026, 12, 31)], None)
        .await?;
    let eq = &bs
        .groups
        .iter()
        .find(|g| g.account_type == AccountType::Equity)
        .unwrap()
        .totals;
    assert_eq!(cie.closing_unclosed_earnings[0], Money::ZERO);
    assert_eq!(cie.closing_total_equity, *eq);
    assert!(cie.closing_entries[0]
        .iter()
        .any(|t| t.closing_entry_id == eid && t.closing_entry_number == entry.entry_number));

    // Finding 3: reopening the fiscal year preserves the closing-entry tie when pinned at/before close.
    ledger
        .reopen_fiscal_year(
            db,
            &manager,
            COMPANY,
            year_2026.id,
            "Walkthrough reopen tie proof",
        )
        .await?;
    let pinned_after_reopen = reports
        .changes_in_equity(db, &manager, COMPANY, &[full], Some(entry.entry_number))
        .await?;
    assert_eq!(
        pinned_after_reopen.closing_entry_transfers[0],
        cie.closing_entry_transfers[0]
    );
    assert!(pinned_after_reopen.closing_entries[0]
        .iter()
        .any(|t| t.closing_entry_id == eid && t.closing_entry_number == entry.entry_number));
    let unpinned_after_reopen = reports
        .changes_in_equity(db, &manager, COMPANY, &[full], None)
        .await?;
    assert_eq!(
        unpinned_after_reopen.closing_entry_transfers[0],
        Money::ZERO
    );
    assert!(unpinned_after_reopen.closing_entries[0].is_empty());
    println!(
        "PASS Company 001 year-end close equity tie: entry #{} transferred {}, closing equity {} (reopen tie preserved at cutoff)",
        entry.entry_number, cie.closing_entry_transfers[0], cie.closing_total_equity[0]
    );
    Ok(())
}
