//! Modal dialog and posting preview rendering for contra settlements.
use super::super::{dialog_actions, error_text, render, Review};
use super::{Contras, Draft};
use crate::{dates, ContraContext, MinorUnits, Money};
use askama::Template;
use bilibi_database::Result;
use bilibi_ui::{
    Alert, Attrs, Button, ButtonVariant, Choice, Combobox, Fact, Facts, Field, Form, Html,
    InputKind, Modal, ModalWidth, StatusKind,
};
use rust_decimal::Decimal;

impl Contras {
    fn render_preview(&self, review: &Review, ctx: Option<&ContraContext>) -> Result<Html> {
        let after = &review.facts["after"];
        let posting = &review.facts["posting"];
        let units = after["currency_minor_units"]
            .as_i64()
            .and_then(MinorUnits::new);
        let book_units = ctx.and_then(|c| MinorUnits::new(i64::from(c.book_minor_units)));
        let curr = after["currency_code"].as_str().unwrap_or("");
        let book_curr = ctx
            .map(|c| c.book_currency_code.as_str())
            .or_else(|| after["functional_currency_code"].as_str())
            .unwrap_or("");

        let fmt = |v: &serde_json::Value, u: Option<MinorUnits>, code: &str| -> String {
            let s = v
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| v.to_string());
            if let (Ok(m), Some(u)) = (
                Money::parse(&s, u.unwrap_or(MinorUnits::new(2).unwrap())),
                u,
            ) {
                format!("{} {code}", m.display(u))
            } else if code.is_empty() {
                s
            } else {
                format!("{s} {code}")
            }
        };

        let mut summary = vec![
            Fact {
                title: "Party",
                value: Html::text(after["party_name"].as_str().unwrap_or("")),
                ..Fact::default()
            },
            Fact {
                title: "Contra amount",
                value: Html::text(&fmt(&after["amount"], units, curr)),
                ..Fact::default()
            },
            Fact {
                title: "Invoice remaining",
                value: Html::text(&format!(
                    "{}: {} -> {}",
                    after["invoice"]["reference"].as_str().unwrap_or(""),
                    fmt(&after["invoice"]["open_before"], units, curr),
                    fmt(&after["invoice"]["open_after"], units, curr),
                )),
                ..Fact::default()
            },
            Fact {
                title: "Bill remaining",
                value: Html::text(&format!(
                    "{}: {} -> {}",
                    after["bill"]["reference"].as_str().unwrap_or(""),
                    fmt(&after["bill"]["open_before"], units, curr),
                    fmt(&after["bill"]["open_after"], units, curr),
                )),
                ..Fact::default()
            },
        ];
        let fx_str = after["realized_fx_gain_loss"].as_str().unwrap_or("0");
        if fx_str.parse::<Decimal>().ok().is_some_and(|d| !d.is_zero()) {
            summary.push(Fact {
                title: "Realized FX gain/loss",
                value: Html::text(&fmt(&after["realized_fx_gain_loss"], book_units, book_curr)),
                ..Fact::default()
            });
        }
        let mut body = render(Facts {
            id: "ledger-contra-preview-facts",
            items: summary,
        })?;
        let mut line_rows = Vec::new();
        for (idx, line) in posting["entry"]["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let acc_id = line["account_id"].as_i64().unwrap_or(0);
            let account = self
                .accounts
                .iter()
                .find(|a| a.id == acc_id)
                .map(super::super::account_name)
                .transpose()?
                .unwrap_or_else(|| Html::text(&format!("Account #{acc_id}")));
            let debit = line["debit"].as_str().unwrap_or("0");
            let credit = line["credit"].as_str().unwrap_or("0");
            let fmt_dec = |s: &str| {
                let d = s.parse::<Decimal>().unwrap_or(Decimal::ZERO);
                if d.is_zero() {
                    "—".into()
                } else {
                    Money::display_decimal(d, book_units)
                }
            };
            line_rows.push(PreviewLine {
                key: format!("{idx}"),
                account,
                debit: fmt_dec(debit),
                credit: fmt_dec(credit),
            });
        }
        body.push(&render(PreviewLines { rows: line_rows })?);
        render(PreviewBox { body })
    }

    pub(super) fn render_modal(&self, draft: &Draft) -> Result<Html> {
        let errors = |name: &str| -> Vec<String> {
            draft
                .refusal
                .field(name)
                .iter()
                .map(|m| error_text(name, m))
                .collect()
        };
        let mut body = Html::EMPTY;
        let mut messages = draft.refusal.alert(&[
            "party_kind",
            "party_id",
            "receivable_document_id",
            "payable_document_id",
            "contra_date",
            "amount",
            "reference",
            "description",
        ]);
        if !draft.notice.is_empty() {
            messages.push(draft.notice.clone());
        }
        if !messages.is_empty() {
            let text = messages.join(" ");
            let mut alert_body = Html::text(&text);
            if text.contains("Payables or Receivables settings") {
                alert_body.push(&Html::text(" "));
                alert_body.push(&render(bilibi_ui::ActionLink {
                    href: "/finance/payables/setup",
                    body: Html::text("Payables settings"),
                    ..bilibi_ui::ActionLink::default()
                })?);
                alert_body.push(&Html::text(" · "));
                alert_body.push(&render(bilibi_ui::ActionLink {
                    href: "/finance/receivables/settings",
                    body: Html::text("Receivables settings"),
                    ..bilibi_ui::ActionLink::default()
                })?);
            }
            body.push(&render(Alert {
                id: "ledger-contra-notice",
                kind: StatusKind::Error,
                class: "mb-3",
                body: alert_body,
            })?);
        }

        let ctx = draft.context.as_ref();
        let no_parties = ctx.is_none_or(|c| c.parties.is_empty());
        if no_parties {
            body.push(&render(Alert {
                id: "ledger-contra-empty-parties",
                kind: StatusKind::Info,
                class: "mb-3",
                body: Html::text("No party currently has both an open receivable invoice and an open payable bill."),
            })?);
            let close = dialog_actions(render(Button {
                event: "close_contra",
                button_type: "button",
                body: Html::text("Close"),
                ..Button::default()
            })?)?;
            return render(Modal {
                id: "contras-modal",
                title: "New contra settlement",
                description: &format!(
                    "Offset an open customer invoice against an open supplier bill in {}.",
                    self.company_name
                ),
                cancel_event: "close_contra",
                width: ModalWidth::Wide,
                body: render(Form {
                    id: "ledger-contra-form",
                    event: "change_contra",
                    change: true,
                    class: "mt-4",
                    body,
                    actions: close,
                })?,
                ..Modal::default()
            });
        }

        let ctx = ctx.expect("checked");
        let party_choices: Vec<Choice> = ctx
            .parties
            .iter()
            .map(|p| {
                Choice::new(&p.party_name, format!("{}:{}", p.party_kind, p.party_id))
                    .detail(&p.party_code)
            })
            .collect();
        let inv_choices: Vec<Choice> = ctx
            .open_invoices
            .iter()
            .map(|i| {
                let u = Self::item_units(i);
                Choice::new(
                    format!(
                        "{} · {}",
                        i.reference,
                        dates::display_text(&i.document_date)
                    ),
                    i.id.to_string(),
                )
                .detail(format!(
                    "{} {}",
                    i.open_balance.display(u),
                    i.currency_code
                ))
            })
            .collect();
        let bill_choices: Vec<Choice> = ctx
            .open_bills
            .iter()
            .map(|b| {
                let u = Self::item_units(b);
                Choice::new(
                    format!(
                        "{} · {}",
                        b.reference,
                        dates::display_text(&b.document_date)
                    ),
                    b.id.to_string(),
                )
                .detail(format!(
                    "{} {}",
                    b.open_balance.display(u),
                    b.currency_code
                ))
            })
            .collect();

        let mut party_errors = errors("party_kind");
        party_errors.extend(errors("party_id"));
        body.push(&render(
            Combobox::new("ledger-contra-party", "contra[party]")
                .label("Party")
                .aria_label("Party")
                .placeholder("Choose a party")
                .options(party_choices)
                .value(&draft.party)
                .errors(party_errors)
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                }),
        )?);
        body.push(&render(
            Combobox::new("ledger-contra-invoice", "contra[receivable_document_id]")
                .label("Receivable invoice")
                .aria_label("Receivable invoice")
                .placeholder("Choose an open invoice")
                .options(inv_choices)
                .value(&draft.receivable_id)
                .errors(errors("receivable_document_id"))
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                }),
        )?);
        body.push(&render(
            Combobox::new("ledger-contra-bill", "contra[payable_document_id]")
                .label("Payable bill")
                .aria_label("Payable bill")
                .placeholder("Choose an open bill")
                .options(bill_choices)
                .value(&draft.payable_id)
                .errors(errors("payable_document_id"))
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                }),
        )?);

        let selected_inv = ctx
            .open_invoices
            .iter()
            .find(|i| i.id.to_string() == draft.receivable_id);
        let selected_bill = ctx
            .open_bills
            .iter()
            .find(|b| b.id.to_string() == draft.payable_id);
        if let (Some(i), Some(b)) = (selected_inv, selected_bill) {
            if i.currency_code != b.currency_code {
                body.push(&render(Alert {
                    id: "ledger-contra-currency-mismatch",
                    kind: StatusKind::Warning,
                    class: "mb-3",
                    body: Html::text(&format!(
                        "Invoice {} is in {} and bill {} is in {}. Cross-currency contra settlements are not supported yet.",
                        i.reference, i.currency_code, b.reference, b.currency_code
                    )),
                })?);
            }
        }

        body.push(&render(
            Field::in_form("contra", "contra_date")
                .id("ledger-contra-date")
                .label("Contra date")
                .kind(InputKind::Date)
                .value(&draft.contra_date)
                .required()
                .errors(errors("contra_date")),
        )?);

        let amount_hint = match (selected_inv, selected_bill) {
            (Some(i), Some(b)) if i.currency_code == b.currency_code => {
                let u = Self::item_units(i);
                let max = Money::new(
                    i.open_balance.amount().min(b.open_balance.amount()),
                    u.unwrap_or(MinorUnits::new(2).unwrap()),
                )
                .map(|m| m.display(u))
                .unwrap_or_default();
                format!(
                    "Currency: {} · Maximum offset: {} {}",
                    i.currency_code, max, i.currency_code
                )
            }
            _ => String::new(),
        };
        let mut amount_field = Field::in_form("contra", "amount")
            .id("ledger-contra-amount")
            .label("Contra amount")
            .value(&draft.amount)
            .required()
            .errors(errors("amount"))
            .attr("inputmode", "decimal")
            .attr("data-debounce", "300");
        if !amount_hint.is_empty() {
            amount_field = amount_field.hint(amount_hint);
        }
        body.push(&render(amount_field)?);
        body.push(&render(
            Field::in_form("contra", "reference")
                .id("ledger-contra-reference")
                .label("Reference")
                .value(&draft.reference)
                .errors(errors("reference"))
                .attr("maxlength", "100")
                .attr("data-debounce", "300"),
        )?);
        body.push(&render(
            Field::in_form("contra", "description")
                .id("ledger-contra-description")
                .label("Description")
                .value(&draft.description)
                .errors(errors("description"))
                .attr("maxlength", "500")
                .attr("data-debounce", "300"),
        )?);

        if let Some(review) = &draft.preview {
            body.push(&self.render_preview(review, Some(ctx))?);
        }

        let mut actions = render(Button {
            event: "close_contra",
            button_type: "button",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        actions.push(&render(Button {
            id: "ledger-contra-preview",
            event: "preview_contra",
            button_type: "button",
            body: Html::text("Preview"),
            working: "Previewing…",
            ..Button::default()
        })?);
        actions.push(&render(Button {
            id: "ledger-contra-submit",
            event: "post_contra",
            button_type: "button",
            variant: ButtonVariant::Primary,
            body: Html::text("Post contra"),
            working: "Posting…",
            ..Button::default()
        })?);

        render(Modal {
            id: "contras-modal",
            title: "New contra settlement",
            description: &format!(
                "Offset an open customer invoice against an open supplier bill in {}.",
                self.company_name
            ),
            cancel_event: "close_contra",
            width: ModalWidth::Wide,
            body: render(Form {
                id: "ledger-contra-form",
                event: "change_contra",
                change: true,
                class: "mt-4",
                body,
                actions: dialog_actions(actions)?,
            })?,
            ..Modal::default()
        })
    }
}

#[derive(Template)]
#[template(
    source = r#"<div id="ledger-contra-preview" class="mt-4 border-t border-line pt-3"><p class="mb-2 text-sm font-semibold text-ink-strong">Posting preview</p>{{ body|safe }}</div>"#,
    ext = "html"
)]
struct PreviewBox {
    body: Html,
}

struct PreviewLine {
    key: String,
    account: Html,
    debit: String,
    credit: String,
}

#[derive(Template)]
#[template(
    source = r#"<div class="mt-3 overflow-x-auto"><table class="w-full text-sm"><thead><tr class="border-b border-line text-left text-ink-muted"><th class="py-1 px-3">Account</th><th class="py-1 px-3 text-right">Debit</th><th class="py-1 px-3 text-right">Credit</th></tr></thead><tbody>{% for r in rows %}<tr data-key="{{ r.key }}" class="border-b border-line"><td class="py-1 px-3">{{ r.account|safe }}</td><td class="py-1 px-3 text-right tabular-nums">{{ r.debit }}</td><td class="py-1 px-3 text-right tabular-nums">{{ r.credit }}</td></tr>{% endfor %}</tbody></table></div>"#,
    ext = "html"
)]
struct PreviewLines {
    rows: Vec<PreviewLine>,
}
