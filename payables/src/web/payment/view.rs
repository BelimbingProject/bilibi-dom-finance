//! How a payment request and its posted payment render on screen: the request
//! and allocated bills on the left, its status, audit trail and attachments in
//! the summary on the right, and Back, local icon actions and the primary
//! approval verb in the header.
use super::super::{
    format as f, fx, payment_dialog::dialog_view, render, supplier_issues, PAYMENTS,
};
use super::{own_part, Request, HEADER_ACTION_SLOT};
use crate::PaymentRequest;
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{
    bottom_panels, header_panels, DocumentLayout, EntryLink, MinorUnits, RecordAction,
    RecordActions,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Alert, BackLink, ButtonVariant, Cell, EmptyState, Facts, FlashMap, FlexRow, FlexTable, Html,
    StatusKind, NO_FLASH,
};

impl Request {
    pub(in crate::web) async fn body(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
    ) -> Result<String> {
        let mut flash = NO_FLASH;
        if let Some((kind, message)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = message,
                StatusKind::Warning => flash.warning = message,
                StatusKind::Error => flash.error = message,
                StatusKind::Info => flash.info = message,
            }
        }
        let Some(r) = &self.request else {
            let mut missing = EmptyState::missing(
                "Payment not found",
                "There is no such payment for this company, or it cannot be read with your current access.",
            );
            missing.id = "payables-payment-missing".into();
            missing.action = render(BackLink {
                href: PAYMENTS,
                id: "payables-payment-back",
                title: "Back to payments",
                ..BackLink::default()
            })?;
            return Missing {
                flash,
                missing: render(missing)?,
            }
            .render()
            .map_err(|_| Error::Internal);
        };
        let display = self.pages.display(db, scope).await?;
        let mut mentioned = vec![Some(r.submitted_by_user_id), r.submitted_by_impersonator_id];
        if let Some(d) = &r.decision {
            mentioned.extend([Some(d.actor_user_id), d.actor_impersonator_id]);
        }
        if let Some(re) = &self.reversal {
            mentioned.extend([Some(re.posted_by_user_id), re.posted_by_impersonator_id]);
        }
        let people = self.pages.people(db, scope, mentioned).await?;
        let account = self
            .accounts
            .iter()
            .find(|a| a.id == r.paid_from_account_id)
            .map_or_else(
                || "Account unavailable".into(),
                |a| format!("{} · {}", a.name, a.code),
            );
        let pay_units = self.pay_units.or(self.units);
        let is_foreign = r.currency_code != r.book_currency_code;
        let amount = fx::format_amount_pair(
            r.amount,
            pay_units,
            &r.currency_code,
            r.functional_amount,
            self.units,
            &r.book_currency_code,
            true,
        );
        let mut fact_items = vec![
            f::fact("Supplier", &r.party_name),
            f::fact(
                "Payment date",
                &bilibi_finance_ledger::dates::display(r.payment_date),
            ),
            bilibi_ui::Fact {
                title: "Paid from",
                value: bilibi_finance_ledger::AccountName::label(&account)?,
                ..bilibi_ui::Fact::default()
            },
            f::fact("Amount", &amount),
        ];
        let in_active_batch = self
            .batch_link
            .as_ref()
            .is_some_and(|l| matches!(l.item_status.as_str(), "pending" | "exported" | "accepted"));
        let can_toggle_already_paid = self.can_decide
            && !r.bank_review_resolved
            && !in_active_batch
            && (r.status == "submitted"
                || (r.status == "posted"
                    && self.payment.as_ref().is_some_and(|p| {
                        p.reversed_by_payment_id.is_none() && p.reverses_payment_id.is_none()
                    })));
        if r.needs_paid_review {
            let mut bank_check =
                Html::text("Check the bank statement before batching this payment.");
            bank_check.push(&Html::text(" "));
            bank_check.push(&render(bilibi_ui::ActionLink {
                href: "/finance/reconciliation",
                body: Html::text("Go to bank reconciliation"),
                ..bilibi_ui::ActionLink::default()
            })?);
            fact_items.push(bilibi_ui::Fact {
                title: "Bank check",
                value: bank_check,
                ..bilibi_ui::Fact::default()
            });
            if can_toggle_already_paid {
                let mut choices = Html::EMPTY;
                for (value, label) in [("true", "Already paid"), ("false", "Not paid")] {
                    choices.push(&render(bilibi_ui::Button {
                        id: &format!("payables-payment-bank-check-{value}"),
                        button_type: "button",
                        event: "toggle_already_paid",
                        data_key: value,
                        body: Html::text(label),
                        ..bilibi_ui::Button::default()
                    })?);
                }
                fact_items.push(bilibi_ui::Fact {
                    title: "Bank statement result",
                    value: f::actions(choices)?,
                    ..bilibi_ui::Fact::default()
                });
            }
        } else if r.bank_review_resolved {
            fact_items.push(f::fact(
                "Bank check",
                "Reconciled. Excluded from new payment batches.",
            ));
            if r.already_paid {
                fact_items.push(f::fact("Already paid", "Yes, outside a payment file"));
            }
        } else if can_toggle_already_paid {
            let toggle = render(bilibi_ui::Toggle {
                on: r.already_paid,
                label: "Already paid outside this file",
                id: "payables-payment-already-paid",
                event: "toggle_already_paid",
                name: "already_paid",
                value: if r.already_paid { "false" } else { "true" },
                ..bilibi_ui::Toggle::default()
            })?;
            fact_items.push(bilibi_ui::Fact {
                title: "Already paid",
                value: toggle,
                ..bilibi_ui::Fact::default()
            });
        } else if r.already_paid {
            fact_items.push(f::fact("Already paid", "Yes, outside a payment file"));
        } else if in_active_batch {
            fact_items.push(f::fact("Already paid", "No (in a payment batch)"));
        }
        if is_foreign {
            fact_items.push(f::fact(
                "Exchange rate",
                &fx::format_rate_pair(r.exchange_rate, &r.currency_code, &r.book_currency_code),
            ));
            if let Some(p) = &self.payment {
                fact_items.push(f::fact(
                    "Realized FX",
                    &fx::format_fx_gain_loss(
                        p.realized_fx_gain_loss,
                        self.units,
                        &p.book_currency_code,
                    ),
                ));
            }
        }
        fact_items.push(f::fact("Reference", f::optional(&r.reference)));
        fact_items.push(f::fact("Description", f::optional(&r.description)));
        let facts = render(Facts {
            id: "payables-payment-facts",
            items: fact_items,
        })?;
        let stamp = |title: &'static str,
                     user: i64,
                     impersonator: Option<i64>,
                     at: &str,
                     element: &str|
         -> Result<bilibi_ui::Fact<'static>> {
            Ok(bilibi_ui::Fact {
                title,
                value: f::actor_at(
                    &display,
                    &people,
                    Some(user),
                    impersonator,
                    Some(at),
                    element,
                    " · ",
                )?,
                ..bilibi_ui::Fact::default()
            })
        };
        // The request stays posted even after the payment is reversed.
        let status = if self
            .payment
            .as_ref()
            .is_some_and(|p| p.reversed_by_payment_id.is_some())
        {
            f::badge("Reversed", bilibi_ui::BadgeKind::Warning, false)?
        } else {
            f::request_status(&r.status)?
        };
        let mut summary = vec![
            bilibi_ui::Fact {
                title: "Status",
                value: status.clone(),
                ..bilibi_ui::Fact::default()
            },
            stamp(
                "Requested",
                r.submitted_by_user_id,
                r.submitted_by_impersonator_id,
                &r.submitted_at,
                "payables-payment-submitted-at",
            )?,
        ];
        if let Some(d) = &r.decision {
            summary.push(stamp(
                if d.event == "rejected" {
                    "Rejected"
                } else {
                    "Approved"
                },
                d.actor_user_id,
                d.actor_impersonator_id,
                &d.occurred_at,
                "payables-payment-decided-at",
            )?);
            if let Some(reason) = &d.reason {
                summary.push(f::fact("Reason", reason));
            }
        }
        if let Some(p) = &self.payment {
            summary.push(f::fact(
                "Payment request",
                &format!("#{}", r.request_number),
            ));
            summary.push(bilibi_ui::Fact {
                title: "Journal",
                value: EntryLink::html(Some(p.entry_id), Some(p.entry_number))?,
                ..bilibi_ui::Fact::default()
            });
            if let Some(re) = &self.reversal {
                summary.push(stamp(
                    "Reversed",
                    re.posted_by_user_id,
                    re.posted_by_impersonator_id,
                    &re.posted_at,
                    "payables-payment-reversed-at",
                )?);
                summary.push(f::fact(
                    "Reversal date",
                    &bilibi_finance_ledger::dates::display(re.payment_date),
                ));
                summary.push(bilibi_ui::Fact {
                    title: "Reversal journal",
                    value: EntryLink::html(Some(re.entry_id), Some(re.entry_number))?,
                    ..bilibi_ui::Fact::default()
                });
            }
        }
        let mut rows = Vec::new();
        let alloc_source = self
            .payment
            .as_ref()
            .map(|p| p.allocations.as_slice())
            .unwrap_or(&r.allocations);
        for a in alloc_source {
            let bill = self.bills.get(&a.document_id);
            let mut row = FlexRow::new(a.line_number.to_string());
            row.dom_id = Some(format!("payables-payment-allocation-{}", a.line_number));
            let paid_text = if is_foreign {
                let func_amt = a.functional_settlement_amount.unwrap_or_else(|| {
                    crate::currency::convert_to_functional(
                        a.amount.amount(),
                        r.exchange_rate,
                        self.units.unwrap_or_else(|| MinorUnits::new(2).unwrap()),
                        "amount",
                    )
                    .unwrap_or(a.amount)
                });
                let mut text = fx::format_amount_pair(
                    a.amount,
                    pay_units,
                    &r.currency_code,
                    func_amt,
                    self.units,
                    &r.book_currency_code,
                    true,
                );
                if let Some(fx_gl) = a.realized_fx_gain_loss.filter(|m| !m.is_zero()) {
                    text.push_str(" · FX ");
                    text.push_str(&fx::format_fx_gain_loss(
                        fx_gl,
                        self.units,
                        &r.book_currency_code,
                    ));
                }
                text
            } else {
                a.amount.display(pay_units)
            };
            let bill_text = match bill {
                Some(d) => format!(
                    "{} {}",
                    f::kind(&d.document_type),
                    f::number(d.document_number)
                ),
                None => format!("Bill record {}", a.document_id),
            };
            rows.push(
                row.cell("number", Cell::text(a.line_number.to_string()))
                    .slot(
                        "bill",
                        render(BillLink {
                            id: a.document_id,
                            text: bill_text,
                        })?,
                    )
                    .cell(
                        "party_number",
                        Cell::text(bill.map_or("—", |d| f::optional(&d.party_document_number))),
                    )
                    .cell("amount", Cell::text(paid_text)),
            );
        }
        let mut table = FlexTable::new(&self.allocations.id, self.allocations.flex_columns(), rows)
            .phone_columns(&["bill", "amount", "party_number"]);
        table.event = "allocations_grid";
        table.caption = "Bills paid";
        table.framed = false;
        table.zoom = self.allocations.zoom;
        table.suggestions = self.allocations.flex_suggestions();
        let allocations = render(table)?;
        let dialog = self
            .dialog
            .map(|kind| {
                render(dialog_view(
                    kind,
                    r,
                    &self.date,
                    &self.description,
                    &self.reason,
                ))
            })
            .transpose()?;
        let sections = bottom_panels(
            &self.panels,
            HEADER_ACTION_SLOT,
            render(Sections { facts, allocations })?,
        )?;
        let title = self.heading(r);
        let mut parts = Html::EMPTY;
        if self.awaits_someone_else {
            parts.push(&render(Waiting {
                alert: render(Alert {
                    kind: StatusKind::Info,
                    id: "payables-payment-waiting",
                    body: Html::text(own_part(r, scope, self.takes_three)),
                    ..Alert::default()
                })?,
                settings: if self.can_change_approval {
                    render(bilibi_ui::Button {
                        id: "payables-approval-settings",
                        href: "/finance/ledger/books",
                        body: Html::text("Approval settings"),
                        ..bilibi_ui::Button::default()
                    })?
                } else {
                    Html::EMPTY
                },
            })?);
        }
        let mut title_actions = status.clone();
        if !self.supplier_issues.is_empty() {
            title_actions.push(&f::badge(
                "Needs supplier check",
                bilibi_ui::BadgeKind::Warning,
                false,
            )?);
        }
        let mut page_parts = Vec::new();
        if let Some(card) = supplier_issues::payment_card(&self.supplier_issues)? {
            page_parts.push(card);
        }
        page_parts.push(DocumentLayout::render(
            "payables-payment-layout",
            sections,
            render(Summary {
                facts: render(Facts {
                    id: "payables-payment-summary",
                    items: summary,
                })?,
                extra: parts,
            })?,
        )?);
        View {
            flash,
            title_actions,
            subtitle: "",
            actions: self.header_actions(r, &title)?,
            parts: page_parts,
            title,
            dialog,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    /// Back, the local Reject and Reverse icons, then Approve and pay (or post)
    /// while the request waits.
    fn header_actions(&self, r: &PaymentRequest, subject: &str) -> Result<Html> {
        let here = format!("{PAYMENTS}/{}", r.id);
        let waiting = r.status == "submitted";
        let can_reverse = self
            .payment
            .as_ref()
            .is_some_and(|p| p.reversed_by_payment_id.is_none() && p.reverses_payment_id.is_none());
        let mut items = Vec::new();
        let mut primary = None;
        if waiting && self.awaits_someone_else {
            primary = Some(render(WaitingNote)?);
        } else if self.can_decide && waiting {
            // A payment already made is only recorded by approving it.
            let verb = if r.already_paid { "post" } else { "pay" };
            let label = format!(
                "Approve and {verb} {} {}",
                r.currency_code,
                r.amount.display(self.pay_units.or(self.units))
            );
            primary = Some(render(bilibi_ui::Button {
                id: "payables-payment-approve",
                button_type: "button",
                event: "approve_payment",
                variant: ButtonVariant::Primary,
                working: "Approving…",
                body: Html::text(&label),
                ..bilibi_ui::Button::default()
            })?);
        }
        if self.can_decide && waiting {
            items.push(RecordAction::here("x-mark", "Reject", &here, "reject"));
        }
        if self.can_decide && can_reverse {
            items.push(RecordAction::here(
                "arrow-uturn-left",
                "Reverse payment",
                &here,
                "reverse",
            ));
        }
        let mut html = RecordActions::render(
            render(BackLink {
                href: PAYMENTS,
                id: "payables-payment-back",
                title: "Back to payments",
                ..BackLink::default()
            })?,
            "payables-payment-actions",
            subject,
            items,
            None,
        )?;
        html.push(&header_panels(&self.panels, HEADER_ACTION_SLOT)?);
        if let Some(primary) = primary {
            html.push(&primary);
        }
        Ok(html)
    }
}

#[derive(Template)]
#[template(
    source = r#"<span id="payables-payment-waiting-note" class="text-sm text-ink-muted">Waiting for someone else to approve</span>"#,
    ext = "html"
)]
struct WaitingNote;

#[derive(Template)]
#[template(
    source = r#"<div class="mt-4 space-y-3">{{ alert|safe }}{{ settings|safe }}</div>"#,
    ext = "html"
)]
struct Waiting {
    alert: Html,
    settings: Html,
}

#[derive(Template)]
#[template(path = "payment.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    title_actions: Html,
    title: String,
    subtitle: &'a str,
    actions: Html,
    parts: Vec<Html>,
    dialog: Option<Html>,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% call ui::card(id="payables-payment-request", role="region", labelledby="payables-payment-request-heading") %}{% call ui::section_heading(id="payables-payment-request-heading", title="Request") %}{% endcall %}{{ facts|safe }}{% endcall %}{% call ui::card(id="payables-payment-bills", inner_class="p-0", role="region", labelledby="payables-payment-bills-heading") %}{% call ui::section_heading(id="payables-payment-bills-heading", title="Bills", class="p-5 pb-0") %}{% endcall %}{{ allocations|safe }}{% endcall %}"#,
    ext = "html"
)]
struct Sections {
    facts: Html,
    allocations: Html,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% call ui::card(id="payables-payment-summary-card", role="region", labelledby="payables-payment-summary-heading") %}{% call ui::section_heading(id="payables-payment-summary-heading", title="Summary") %}{% endcall %}{{ facts|safe }}{{ extra|safe }}{% endcall %}<div id="payables-payment-attachments-slot" data-live-ignore><div id="payables-payment-attachments"></div></div>"#,
    ext = "html"
)]
struct Summary {
    facts: Html,
    extra: Html,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% import "feedback.html" as feedback %}{% call feedback::flash_group(messages=flash) %}{% endcall %}{% call ui::page(id="payables-payment", variant=bilibi_ui::PageVariant::Detail) %}{{ missing|safe }}{% endcall %}"#,
    ext = "html"
)]
struct Missing<'a> {
    flash: FlashMap<'a>,
    missing: Html,
}

#[derive(Template)]
#[template(
    source = r#"<a href="/finance/payables/bills/{{ id }}" class="text-action hover:underline">{{ text }}</a>"#,
    ext = "html"
)]
struct BillLink {
    id: i64,
    text: String,
}
