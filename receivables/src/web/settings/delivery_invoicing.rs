//! Delivery invoicing preference card on Receivables settings.
use crate::web::{format as f, render, Flash, Pages, Written, DENIED};
use crate::Setup;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{Card, Facts, Html, SectionHeading, StatusKind, Toggle};
use serde_json::{json, Value};

pub(super) fn section(setup: &Option<Setup>, can_manage: bool) -> Result<Html> {
    let on = setup
        .as_ref()
        .is_some_and(|s| s.auto_issue_delivery_invoices);
    let mut body = render(SectionHeading {
        title: "Delivery invoicing",
        id: "receivables-delivery-invoicing-heading",
        class: "mt-6",
        description: "Choose whether invoices created from delivered sales issue automatically or wait as drafts for review.",
        ..SectionHeading::default()
    })?;
    let toggle = render(Toggle {
        on,
        label: "Issue delivery invoices automatically",
        id: "receivables-auto-issue-delivery-invoices",
        event: "toggle_auto_issue",
        name: "auto_issue",
        value: if on { "false" } else { "true" },
        disabled: !can_manage || setup.is_none(),
    })?;
    let mut value = toggle;
    let hint = if setup.is_none() && can_manage {
        "Save the default accounts above before turning this on."
    } else if on {
        "Delivered sales are numbered and posted immediately."
    } else {
        "Delivered sales stay as drafts until reviewed and issued."
    };
    value.push(&render(HintLine { text: hint })?);
    let card_body = render(Facts {
        id: "receivables-delivery-invoicing",
        items: vec![f::fact_html("Auto-issue delivery invoices", value)],
    })?;
    body.push(&render(Card {
        id: "receivables-delivery-invoicing-card",
        role: "region",
        labelledby: "receivables-delivery-invoicing-heading",
        body: card_body,
        ..Card::default()
    })?);
    Ok(body)
}

pub(super) async fn toggle(
    db: &mut bilibi_database::Db,
    pages: &Pages,
    scope: &Scope,
    credential: &str,
    can_manage: bool,
    setup: &Option<Setup>,
    flash: &mut Flash,
    v: &Value,
) -> Result<()> {
    let next = match v["auto_issue"].as_str() {
        Some("true") => true,
        Some("false") => false,
        _ => return Err(Error::Invalid),
    };
    if !can_manage {
        flash.set(StatusKind::Error, DENIED);
        return Ok(());
    }
    if setup.is_none() {
        flash.set(
            StatusKind::Error,
            "Save the default accounts before changing delivery invoicing.",
        );
        return Ok(());
    }
    match pages
        .write(
            db,
            scope,
            credential,
            "toggle_auto_issue",
            "finance.receivables.setup.configure",
            json!({"auto_issue_delivery_invoices": next}),
        )
        .await?
    {
        Written::Done(_) => flash.set(
            StatusKind::Success,
            if next {
                "Delivery invoices will issue automatically."
            } else {
                "Delivery invoices will stay as drafts for review."
            },
        ),
        Written::Invalid(fields) => {
            let msg = fields
                .values()
                .flat_map(|list| list.iter())
                .cloned()
                .collect::<Vec<_>>()
                .join("; ");
            flash.set(StatusKind::Error, crate::web::worded(msg, DENIED));
        }
        Written::Refused(message) => {
            flash.set(StatusKind::Error, crate::web::worded(message, DENIED));
        }
    }
    Ok(())
}

#[derive(askama::Template)]
#[template(
    source = r#"<p class="mt-1 text-xs text-ink-muted">{{ text }}</p>"#,
    ext = "html"
)]
struct HintLine<'a> {
    text: &'a str,
}
