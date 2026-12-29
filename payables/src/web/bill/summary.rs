//! Summary card on a bill or debit note detail page.
use super::{
    super::{format as f, render},
    view::amount,
    Bill,
};
use crate::Document;
use bilibi_database::Result;
use bilibi_datetime::DisplayContext;
use bilibi_finance_ledger::{AccountName, EntryLink, MinorUnits, Owed, People};
use bilibi_ui::{Button, Card, Fact, Facts, Html, SectionHeading};
use serde_json::Value;

impl Bill {
    /// Where the bill stands: status, what is still owed, its journal and
    /// who recorded, approved and posted it.
    pub(super) fn summary_card(
        &self,
        d: &Document,
        status: Html,
        owed: Option<Owed>,
        units: Option<MinorUnits>,
        book_units: Option<MinorUnits>,
        display: &DisplayContext,
        people: &People,
    ) -> Result<Html> {
        let stamp = |title: &'static str,
                     user: Option<i64>,
                     impersonator: Option<i64>,
                     at: Option<&str>,
                     element: &str|
         -> Result<Fact<'static>> {
            Ok(Fact {
                title,
                value: f::actor_at(display, people, user, impersonator, at, element, " · ")?,
                ..Fact::default()
            })
        };
        let mut items = vec![Fact {
            title: "Status",
            value: status,
            ..Fact::default()
        }];
        if let Some(pins) = self.balance_pins.as_object() {
            items.push(f::fact(
                "Balance as of",
                &bilibi_finance_ledger::dates::display_text(
                    pins.get("as_of").and_then(Value::as_str).unwrap_or(""),
                ),
            ));
        }
        if let Some(outstanding) = d.outstanding {
            let mut due = if d.currency_code != d.book_currency_code {
                if let Some(func_owed) = d.functional_outstanding {
                    super::super::fx::format_amount_pair(
                        outstanding,
                        units,
                        &d.currency_code,
                        func_owed,
                        book_units,
                        &d.book_currency_code,
                        true,
                    )
                } else {
                    amount(outstanding.display(units), &d.currency_code)
                }
            } else {
                amount(outstanding.display(units), &d.currency_code)
            };
            if let Some(late) = owed.and_then(|o| o.overdue_by()) {
                due = format!("{due} · {late}");
            }
            items.push(f::fact(
                if d.document_type == "opening_credit" {
                    "Available credit"
                } else {
                    "Amount due"
                },
                &due,
            ));
        }
        items.push(f::fact(
            "Total",
            &super::super::fx::format_amount_pair(
                d.total,
                units,
                &d.currency_code,
                d.functional_total,
                book_units,
                &d.book_currency_code,
                true,
            ),
        ));
        if d.entry_id.is_some() {
            items.push(Fact {
                title: "Journal",
                value: EntryLink::html(d.entry_id, d.entry_number)?,
                ..Fact::default()
            });
        }
        if let Some(id) = d.payable_account_id {
            items.push(Fact {
                title: "Payable account",
                value: AccountName::label(&self.account(id))?,
                ..Fact::default()
            });
        }
        items.push(stamp(
            "Recorded",
            Some(d.created_by_user_id),
            d.created_by_impersonator_id,
            Some(&d.created_at),
            "payables-bill-created-at",
        )?);
        if d.approved_by_user_id.is_some() {
            items.push(stamp(
                "Approved",
                d.approved_by_user_id,
                d.approved_by_impersonator_id,
                d.approved_at.as_deref(),
                "payables-bill-approved-at",
            )?);
        }
        if d.posted_by_user_id.is_some() {
            items.push(stamp(
                "Posted",
                d.posted_by_user_id,
                d.posted_by_impersonator_id,
                d.posted_at.as_deref(),
                "payables-bill-posted-at",
            )?);
        }
        if d.status == "voided" {
            items.push(stamp(
                "Voided",
                d.voided_by_user_id,
                d.voided_by_impersonator_id,
                d.voided_at.as_deref(),
                "payables-bill-voided-at",
            )?);
            items.push(f::fact("Void reason", f::optional(&d.void_reason)));
        }
        let mut b = render(SectionHeading {
            id: "payables-bill-summary-heading",
            title: "Summary",
            ..SectionHeading::default()
        })?;
        b.push(&render(Facts {
            id: "payables-bill-summary",
            items,
        })?);
        if let Some((_, message)) = &self.flash {
            if message.contains("separation of duties") {
                b.push(&render(Button {
                    id: "payables-approval-settings",
                    href: "/finance/ledger/books",
                    body: Html::text("Company books"),
                    ..Button::default()
                })?);
            } else if message.contains("Payables settings") || message.contains("payables settings")
            {
                b.push(&render(Button {
                    id: "payables-bill-go-settings",
                    href: super::super::SETUP,
                    body: Html::text("Payables settings"),
                    ..Button::default()
                })?);
            }
        }
        render(Card {
            id: "payables-bill-summary-card",
            role: "region",
            labelledby: "payables-bill-summary-heading",
            body: b,
            ..Card::default()
        })
    }
}
