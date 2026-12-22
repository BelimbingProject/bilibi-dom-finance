//! "Select all matching" on the Payments page ticks only what the search and
//! filters match, for `payment-batches`.
use crate::payment_batches::{post_supplier_bill, submit_and_approve_payment, Outcome};
use crate::COMPANY;
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::MinorUnits;
use bilibi_finance_payables::Payables;
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::{json, Value};
use std::collections::HashMap;

pub struct SelectionContext<'a> {
    pub services: &'a Services,
    pub payables: &'a Payables,
    pub manager: &'a Scope,
    pub admin: &'a Scope,
    pub cash: i64,
    pub expense: i64,
    pub vendor_a: i64,
    pub vendor_b: i64,
    pub units: MinorUnits,
}

pub async fn verify_select_all_matching(db: &mut Db, ctx: SelectionContext<'_>) -> Outcome<()> {
    // One waiting payment each on the same account, so a batch opened for
    // North Paper has another supplier's payment it could wrongly tick.
    let mut new_requests = Vec::new();
    for (vendor, bill_number, amount, reference) in [
        (ctx.vendor_a, "INV-A-108", "121.00", "PAY-H-108"),
        (ctx.vendor_b, "INV-B-206", "999.00", "PAY-I-206"),
    ] {
        let bill = post_supplier_bill(
            db,
            ctx.payables,
            ctx.manager,
            ctx.admin,
            vendor,
            ctx.expense,
            ctx.units,
            bill_number,
            amount,
        )
        .await?;
        let (request, _) = submit_and_approve_payment(
            db,
            ctx.payables,
            ctx.manager,
            ctx.admin,
            vendor,
            bill.id,
            ctx.cash,
            ctx.units,
            amount,
            reference,
        )
        .await?;
        new_requests.push(request.id);
    }

    let pages = ctx
        .services
        .get::<PageService<Scope, Error>>("finance/payables.pages")?;
    let empty = HashMap::new();
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "payments",
            scope: Some(ctx.admin),
            path: &empty,
            query: &empty,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let mut send = async |event: Option<Value>| -> Outcome<String> {
        Ok(state
            .update(LiveRequest {
                db: &mut *db,
                scope: ctx.admin,
                credential: "",
                input: event.as_ref().map_or(LiveInput::Refresh, LiveInput::Event),
            })
            .await?
            .html)
    };
    send(None).await?;
    send(Some(
        json!({"type":"filter","filters[search]":"North Paper","filters[status]":""}),
    ))
    .await?;
    let all = send(Some(json!({"type":"select_requests","op":"all"}))).await?;
    let dialog = send(Some(json!({"type":"batch_selected"}))).await?;
    check(
        "select all",
        &all,
        &dialog,
        "All 5 matching payment requests selected",
        "Total 3,086.00 MYR",
        "2 of 3 selected · Total 636.00 MYR",
        2,
    );

    send(Some(json!({"type":"close_batch_form"}))).await?;
    let fewer = send(Some(
        json!({"type":"select_requests","op":"row","key":new_requests[0].to_string()}),
    ))
    .await?;
    let dialog = send(Some(json!({"type":"batch_selected"}))).await?;
    check(
        "one unticked",
        &fewer,
        &dialog,
        "4 of 5 matching payment requests selected",
        "Total 2,965.00 MYR",
        "1 of 3 selected · Total 515.00 MYR",
        1,
    );
    println!("PASS: select all matching takes only the searched supplier, with its count and total");
    Ok(())
}

fn check(
    step: &str,
    list: &str,
    dialog: &str,
    count: &str,
    total: &str,
    summary: &str,
    ticks: usize,
) {
    let bar = text(between(
        list,
        "id=\"payables-payments-table-selection-count\"",
        "</span>",
    ));
    let sum = text(between(
        list,
        "id=\"payables-payments-selected-total\"",
        "</span>",
    ));
    let shown = text(between(dialog, "id=\"new-batch-selection-summary\"", "</span>"));
    let ticked: Vec<String> = dialog
        .split("id=\"new-batch-candidate-")
        .skip(1)
        .filter(|row| between(row, "type=\"checkbox\"", ">").contains("checked"))
        .map(|row| text(between(row, "text-ink-strong\"", "<")))
        .collect();
    println!("{step}: list [{bar}] [{sum}]; batch [{shown}] ticks {ticked:?}");
    assert!(
        ticked.len() == ticks
            && ticked
                .iter()
                .all(|name| name.starts_with("North Paper Supplies")),
        "searching North Paper ticked {ticked:?}"
    );
    assert_eq!(
        (bar.as_str(), sum.as_str(), shown.as_str()),
        (count, total, summary)
    );
}

fn between<'a>(html: &'a str, start: &str, end: &str) -> &'a str {
    let Some(from) = html.find(start) else {
        return "";
    };
    let rest = &html[from..];
    let until = rest[start.len()..].find(end).map_or(rest.len(), |i| i + start.len());
    &rest[..until]
}

fn text(fragment: &str) -> String {
    fragment.split_once('>').map_or(fragment, |(_, t)| t).to_owned()
}
