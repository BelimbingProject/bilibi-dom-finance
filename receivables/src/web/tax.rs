//! One choice list for the company, customer and invoice line.
use super::{format as f, render, Pages};
use crate::TaxCode;
use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{Choice, Combobox, CommitStates, Fact, Html, InlineChoice};
use serde_json::{json, Value};

pub(super) const KEY: &str = "default_tax_code_id";
pub(super) const LABEL: &str = "Usual tax code";

pub(super) async fn company(pages: &Pages, db: &mut Db, scope: &Scope) -> Result<Option<i64>> {
    let answer = pages
        .read(db, scope, "finance.receivables.setup.get", json!({}))
        .await?;
    Ok(answer["setup"][KEY].as_i64())
}

pub(super) fn choices(codes: &[TaxCode], empty: &str) -> Vec<Choice> {
    let mut options = vec![Choice::new(empty, "")];
    for code in codes.iter().filter(|c| c.active) {
        options.push(Choice::new(&code.name, code.id.to_string()).detail(format!(
            "{} · {}%",
            code.code,
            f::decimal(code.rate)
        )));
    }
    options
}

pub(super) fn label(codes: &[TaxCode], id: Option<i64>, empty: &str) -> String {
    match codes.iter().find(|c| Some(c.id) == id) {
        Some(c) if c.active => format!("{} · {} · {}%", c.name, c.code, f::decimal(c.rate)),
        Some(c) => format!("{} (inactive)", c.code),
        None => empty.to_owned(),
    }
}

pub(super) fn input(value: &str) -> Value {
    if value.is_empty() {
        json!({"clear_default_tax_code":true})
    } else {
        json!({"default_tax_code_id":value.parse::<i64>().unwrap_or_default()})
    }
}

pub(super) fn fact(
    codes: &[TaxCode],
    id: Option<i64>,
    customer: Option<i64>,
    can_edit: bool,
    statuses: &CommitStates,
) -> Result<Fact<'static>> {
    let (event, empty) = if customer.is_some() {
        ("save_customer", "Company default")
    } else {
        ("configure", "No tax")
    };
    let value = id.map(|n| n.to_string()).unwrap_or_default();
    let mut field = f::inline(
        KEY,
        LABEL,
        &value,
        customer.unwrap_or_default(),
        event,
        can_edit,
        statuses,
    );
    if customer.is_none() {
        field.id_value = "setup".into();
    }
    let editor = Combobox::new(format!("receivables-field-{KEY}-input"), KEY)
        .aria_label(LABEL)
        .placeholder(empty)
        .wrapper_class("mb-0")
        .value(value)
        .options(choices(codes, empty));
    Ok(f::fact_html(
        LABEL,
        render(InlineChoice {
            field,
            display: Html::text(&label(codes, id, empty)),
            editor: render(editor)?,
        })?,
    ))
}
