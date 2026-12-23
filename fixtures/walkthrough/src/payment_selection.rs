//! "Select all matching" on the Payments page ticks only what the search and
//! filters match, for `payment-batches`.
use crate::payment_batches::{post_supplier_bill, submit_and_approve_payment, Outcome};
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
    // One more approved payment each on the same account, so a batch opened
    // for North Paper has another supplier's payment it could wrongly tick.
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
    println!(
        "PASS: select all matching takes only the searched supplier, with its count and total"
    );

    // More eligible payments than the newest 500 the batch dialog lists, and
    // more than one batch holds: none of the selection is dropped.
    let bill = post_supplier_bill(
        db,
        ctx.payables,
        ctx.manager,
        ctx.admin,
        ctx.vendor_a,
        ctx.expense,
        ctx.units,
        "INV-A-109",
        "499.00",
    )
    .await?;
    for n in 1..=499 {
        submit_and_approve_payment(
            db,
            ctx.payables,
            ctx.manager,
            ctx.admin,
            ctx.vendor_a,
            bill.id,
            ctx.cash,
            ctx.units,
            "1.00",
            &format!("PART-{n}"),
        )
        .await?;
    }
    for (op, key, ticked, refused) in [
        ("all", None, 501, true),
        ("row", Some(new_requests[0]), 500, false),
    ] {
        let mut send = async |event: Value| -> Outcome<String> {
            Ok(state
                .update(LiveRequest {
                    db: &mut *db,
                    scope: ctx.admin,
                    credential: "",
                    input: LiveInput::Event(&event),
                })
                .await?
                .html)
        };
        send(json!({"type":"close_batch_form"})).await?;
        send(json!({"type":"select_requests","op":op,"key":key.map(|id: i64| id.to_string())}))
            .await?;
        let dialog = send(json!({"type":"batch_selected"})).await?;
        let shown = text(between(
            &dialog,
            "id=\"new-batch-selection-summary\"",
            "</span>",
        ));
        let alert = dialog.contains("A batch holds at most 500 payments.");
        let disabled = between(&dialog, "id=\"new-batch-submit\"", ">")
            .split_whitespace()
            .any(|word| word == "disabled" || word.starts_with("disabled="));
        println!("{ticked} ticked: batch [{shown}] refused={alert} create disabled={disabled}");
        assert!(shown.starts_with(&format!("{ticked} of ")), "{shown}");
        assert_eq!((alert, disabled), (refused, refused));
        if !refused {
            send(json!({"type":"batch_pick_none"})).await?;
            let dialog = send(json!({"type":"batch_pick_all"})).await?;
            let shown = text(between(
                &dialog,
                "id=\"new-batch-selection-summary\"",
                "</span>",
            ));
            let disabled = between(&dialog, "id=\"new-batch-submit\"", ">")
                .split_whitespace()
                .any(|word| word == "disabled" || word.starts_with("disabled="));
            println!("dialog Select all: [{shown}] create disabled={disabled}");
            assert!(
                shown.starts_with("500 of ")
                    && shown.contains(" selected, the most one batch can hold · "),
                "{shown}"
            );
            assert!(!disabled);
        }
    }
    println!("PASS: a selection beyond the newest 500 is ticked whole, and above 500 is refused");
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
    let shown = text(between(
        dialog,
        "id=\"new-batch-selection-summary\"",
        "</span>",
    ));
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
    let until = rest[start.len()..]
        .find(end)
        .map_or(rest.len(), |i| i + start.len());
    &rest[..until]
}

fn text(fragment: &str) -> String {
    fragment
        .split_once('>')
        .map_or(fragment, |(_, t)| t)
        .to_owned()
}
