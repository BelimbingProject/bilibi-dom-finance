//! Issuing a draft: the review a person confirms and the commit, shared by
//! the invoice's own page and the New invoice dialog (one contract, two
//! keys). The confirmation says what the document becomes: its number, the
//! issue date (today when the draft has none) and the due date, all read from
//! the `document.issue` review, never worked out by the page.
use super::{format as f, render, Pages, Written};
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_finance_ledger::PartyReview;
use bilibi_tenancy::Scope;
use bilibi_ui::{Alert, Facts, Html, StatusKind};
use serde_json::{json, Value};

const CONTRACT: &str = "finance.receivables.document.issue";

/// A draft whose issue was reviewed and waits for the person's confirmation.
pub(super) struct Issue {
    pub id: i64,
    review: Value,
}

pub(super) enum Asked {
    Ready(Issue),
    /// Why the draft cannot be issued as it stands, worded for the page.
    Refused(String),
}

impl Issue {
    /// Reviews the issue of `id` under the live `event` the person raised.
    pub(super) async fn ask(
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
        credential: &str,
        event: &str,
        id: i64,
    ) -> Result<Asked> {
        let input = json!({"document_id": id, "company_id": Pages::company(scope)});
        Ok(
            match pages
                .party_picker()
                .review_core(db, scope, credential, event, CONTRACT, input)
                .await?
            {
                PartyReview::Valid { review } => Asked::Ready(Self { id, review }),
                PartyReview::Invalid(fields) => Asked::Refused(f::sentences(&fields)),
                PartyReview::Refused(message) => Asked::Refused(message),
            },
        )
    }

    /// The confirmation, raising `confirm_event` or `cancel_event`.
    pub(super) fn dialog(
        &self,
        figures: &f::Figures,
        display: &DisplayContext,
        confirm_event: &'static str,
        cancel_event: &'static str,
    ) -> Result<Html> {
        let after = &self.review["changes"]["after"];
        let text = |key: &str| after[key].as_str().filter(|text| !text.is_empty());
        let date = |key: &str| {
            text(key).map(|iso| match iso.parse::<jiff::civil::Date>() {
                Ok(date) => display.render_date(date),
                Err(_) => iso.to_owned(),
            })
        };
        let credit = text("kind") == Some("credit_note");
        let doc_currency = text("currency_code").unwrap_or(&figures.currency);
        let doc_units = after["currency_minor_units"]
            .as_i64()
            .and_then(|u| i16::try_from(u).ok())
            .ok_or(Error::Internal)?;
        let doc_figures = if super::fx::is_foreign_code(doc_currency, &figures.currency) {
            f::Figures::for_currency(doc_currency, doc_units)
        } else {
            figures.clone()
        };
        let total = after["total"]
            .as_str()
            .and_then(|total| total.parse::<rust_decimal::Decimal>().ok())
            .map_or_else(String::new, |total| {
                format!(
                    "{}\u{a0}{}",
                    doc_figures.decimal(total),
                    if doc_currency.is_empty() {
                        &figures.currency
                    } else {
                        doc_currency
                    }
                )
            });
        let reference = text("document_reference").unwrap_or("its number");
        let detail = match (credit, date("due_date")) {
            (false, Some(due)) => format!("{reference} is due on {due}."),
            _ => format!("You cannot edit {reference} after issue."),
        };
        // The draft's own date, or today's when it was saved without one.
        let today = self.review["changes"]["facts"]["draft"]["issue_date"].is_null();
        let mut items = vec![f::fact(
            "Issue date",
            &format!(
                "{}{}",
                date("issue_date").unwrap_or_default(),
                if today { " (today)" } else { "" }
            ),
        )];
        if super::fx::is_foreign_code(doc_currency, &figures.currency) {
            if let Some(rate) = after["exchange_rate"]
                .as_str()
                .and_then(|s| s.parse::<rust_decimal::Decimal>().ok())
            {
                items.push(f::fact(
                    "Exchange rate",
                    &super::fx::format_rate(
                        doc_currency,
                        &figures.currency,
                        rate,
                        text("rate_type"),
                    ),
                ));
            }
            if let Some(func_total) = after["functional_total"]
                .as_str()
                .and_then(|s| s.parse::<rust_decimal::Decimal>().ok())
            {
                items.push(f::fact(
                    "Book total",
                    &format!("{} {}", figures.decimal(func_total), figures.currency),
                ));
            }
            if let Some(fx_val) = after["realized_fx_gain_loss"]
                .as_str()
                .and_then(|s| s.parse::<rust_decimal::Decimal>().ok())
                .filter(|d| !d.is_zero())
                .and_then(|d| {
                    let u = figures
                        .units()
                        .or_else(|| bilibi_finance_ledger::MinorUnits::new(2))?;
                    bilibi_finance_ledger::Money::new(d, u).ok()
                })
                .and_then(|m| super::fx::fx_gain_loss_label_value(m, figures))
            {
                items.push(f::fact(fx_val.0, &fx_val.1));
            }
        }
        for (key, label) in [
            ("party_tax_identifier", "Tax ID"),
            ("party_registration_identifier", "Registration number"),
            ("party_email", "Email"),
            ("party_phone", "Phone"),
        ] {
            if let Some(value) = text(key) {
                items.push(f::fact(label, value));
            }
        }
        let address = [
            "party_line1",
            "party_line2",
            "party_line3",
            "party_postcode",
            "party_locality",
            "party_admin1_code",
            "party_country_iso",
        ]
        .into_iter()
        .filter_map(text)
        .collect::<Vec<_>>()
        .join(", ");
        if !address.is_empty() {
            items.push(f::fact("Address", &address));
        }
        let mut body = Html::EMPTY;
        let untaxed = self.review["changes"]["facts"]["lines_without_tax_warning"]
            .as_u64()
            .unwrap_or_default();
        if untaxed > 0 {
            let warning = if untaxed == 1 {
                "1 line has no tax code.".into()
            } else {
                format!("{untaxed} lines have no tax code.")
            };
            body.push(&render(Alert {
                kind: StatusKind::Warning,
                id: "receivables-issue-tax-warning",
                class: "mb-2",
                body: Html::text(&warning),
            })?);
        }
        body.push(&render(Facts {
            id: "receivables-invoice-party-review",
            items,
        })?);
        render(Confirmation {
            consequence: format!(
                "Issue this {} to {} for {total}?",
                if credit { "credit note" } else { "invoice" },
                text("party_name").unwrap_or("the customer"),
            ),
            detail,
            confirm_event,
            cancel_event,
            body,
        })
    }

    /// Issues the reviewed draft under the live `event` (the confirmation).
    pub(super) async fn commit(
        self,
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
        credential: &str,
        event: &str,
    ) -> Result<Written> {
        let input = json!({"company_id": Pages::company(scope), "document_id": self.id});
        let answer = pages
            .contracts
            .commit(db, &Pages::call(scope, credential, event, CONTRACT), input)
            .await
            .map(|mut value| value["results"][0]["result"].take());
        Pages::written(CONTRACT, event, answer)
    }
}

/// What the page says once a document is issued.
pub(super) fn issued(record: &Value) -> String {
    match record["document_reference"].as_str() {
        Some(reference) => format!("Issued as {reference} and posted to the ledger."),
        None => "Issued and posted to the ledger.".into(),
    }
}

#[derive(askama::Template)]
#[template(
    source = r#"{% import "dialog.html" as ui %}{% call ui::confirm_dialog(id="receivables-invoice-issue-confirm", consequence=consequence, detail=detail, confirm="Issue", working="Issuing…", confirm_event=confirm_event, cancel_event=cancel_event, body=body, destructive=false) %}{% endcall %}"#,
    ext = "html"
)]
struct Confirmation {
    consequence: String,
    detail: String,
    confirm_event: &'static str,
    cancel_event: &'static str,
    body: Html,
}
