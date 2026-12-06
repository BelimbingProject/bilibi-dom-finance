//! Rendering of a supplier prepayment advance page: details, allocations
//! table, summary card, header actions, and missing state.
use super::super::{advances::advance_status, format as f, fx, render, ADVANCES, PAYMENTS};
use super::AdvancePage;
use crate::{Prepayment, PrepaymentAllocation};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{
    dates, AccountName, DocumentLayout, EntryLink, MinorUnits, Money, RecordAction, RecordActions,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    BackLink, BadgeKind, Button, ButtonVariant, Cell, EmptyState, Fact, Facts, FlashMap, FlexRow,
    FlexTable, Html, IconButton, StatusKind, TableEmpty, NO_FLASH,
};

impl AdvancePage {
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
        let Some(p) = &self.prepayment else {
            let mut missing = EmptyState::missing(
                "Supplier advance not found",
                "There is no such supplier advance for this company, or it cannot be read with your current access.",
            );
            missing.id = "payables-advance-missing".into();
            missing.action = render(BackLink {
                href: &format!("{PAYMENTS}?tab=advances"),
                id: "payables-advance-back",
                title: "Back to supplier advances",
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
        let mut mentioned = vec![Some(p.recorded_by_user_id), p.recorded_by_impersonator_id];
        if let Some(rev) = &p.reversal {
            mentioned.extend([
                Some(rev.reversed_by_user_id),
                rev.reversed_by_impersonator_id,
            ]);
        }
        let people = self.pages.people(db, scope, mentioned).await?;
        let txn_units = self.txn_units.or(self.book_units);
        let is_foreign = p.currency_code != p.book_currency_code;
        let allocated_amount = if p.reversal.is_some() {
            Money::ZERO
        } else {
            p.amount - p.remaining_amount
        };
        let allocated_functional = if p.reversal.is_some() {
            Money::ZERO
        } else {
            p.functional_amount - p.functional_remaining_amount
        };

        let amount_text = fx::format_amount_pair(
            p.amount,
            txn_units,
            &p.currency_code,
            p.functional_amount,
            self.book_units,
            &p.book_currency_code,
            true,
        );
        let allocated_text = fx::format_amount_pair(
            allocated_amount,
            txn_units,
            &p.currency_code,
            allocated_functional,
            self.book_units,
            &p.book_currency_code,
            true,
        );
        let remaining_text = fx::format_amount_pair(
            p.remaining_amount,
            txn_units,
            &p.currency_code,
            p.functional_remaining_amount,
            self.book_units,
            &p.book_currency_code,
            true,
        );

        let mut detail_items = vec![
            f::fact("Supplier", &p.party_name),
            f::fact("Payment date", &dates::display_text(&p.payment_date)),
            f::fact("Amount", &amount_text),
            f::fact("Allocated", &allocated_text),
            f::fact("Remaining", &remaining_text),
        ];
        if is_foreign {
            detail_items.push(f::fact(
                "Exchange rate",
                &fx::format_rate_pair(p.exchange_rate, &p.currency_code, &p.book_currency_code),
            ));
        }
        detail_items.push(Fact {
            title: "Paid from account",
            value: AccountName::label(&self.account_label(p.paid_from_account_id))?,
            ..Fact::default()
        });
        detail_items.push(Fact {
            title: "Supplier advance account",
            value: AccountName::label(&self.account_label(p.prepayment_account_id))?,
            ..Fact::default()
        });
        if let Some(r) = p.reference.as_deref().filter(|s| !s.is_empty()) {
            detail_items.push(f::fact("Reference", r));
        }
        if let Some(d) = p.description.as_deref().filter(|s| !s.is_empty()) {
            detail_items.push(f::fact("Description", d));
        }
        let facts = render(Facts {
            id: "payables-advance-facts",
            items: detail_items,
        })?;

        let mut summary_items = vec![
            Fact {
                title: "Status",
                value: advance_status(&p.status)?,
                ..Fact::default()
            },
            f::fact("Remaining", &remaining_text),
            Fact {
                title: "Journal entry",
                value: EntryLink::named(p.entry_id, &format!("Advance #{}", p.prepayment_number))?,
                ..Fact::default()
            },
            Fact {
                title: "Recorded by",
                value: f::actor_at(
                    &display,
                    &people,
                    Some(p.recorded_by_user_id),
                    p.recorded_by_impersonator_id,
                    Some(&p.recorded_at),
                    "payables-advance-created-at",
                    " · ",
                )?,
                ..Fact::default()
            },
        ];
        if let Some(rev) = &p.reversal {
            summary_items.push(f::fact(
                "Reversed on",
                &dates::display_text(&rev.reversal_date),
            ));
            summary_items.push(f::fact("Reversal reason", &rev.reason));
            summary_items.push(Fact {
                title: "Reversal journal",
                value: EntryLink::named(
                    rev.entry_id,
                    &format!("Reversal of advance #{}", p.prepayment_number),
                )?,
                ..Fact::default()
            });
            summary_items.push(Fact {
                title: "Reversed by",
                value: f::actor_at(
                    &display,
                    &people,
                    Some(rev.reversed_by_user_id),
                    rev.reversed_by_impersonator_id,
                    Some(&rev.reversed_at),
                    "payables-advance-reversed-at",
                    " · ",
                )?,
                ..Fact::default()
            });
        }

        let allocations = self.render_allocations(p, txn_units)?;
        let title = format!("Advance #{}", p.prepayment_number);
        let dialog = self.render_dialog(p, txn_units)?;

        View {
            flash,
            title_actions: advance_status(&p.status)?,
            subtitle: format!("Supplier advance to {}", p.party_name),
            actions: self.header_actions(p, &title)?,
            layout: DocumentLayout::render(
                "payables-advance-layout",
                render(Sections { facts, allocations })?,
                render(Summary {
                    facts: render(Facts {
                        id: "payables-advance-summary",
                        items: summary_items,
                    })?,
                })?,
            )?,
            title,
            dialog,
        }
        .render()
        .map_err(|_| Error::Internal)
    }

    fn render_allocations(&self, p: &Prepayment, txn_units: Option<MinorUnits>) -> Result<Html> {
        let mut rows = Vec::with_capacity(p.allocations.len());
        for a in &p.allocations {
            rows.push(self.allocation_row(p, a, txn_units)?);
        }
        let mut table = FlexTable::new(
            &self.allocations_cols.id,
            self.allocations_cols.flex_columns(),
            rows,
        )
        .phone_columns(&["bills", "amount", "status"]);
        table.event = "allocations_grid";
        table.caption = "Allocations to bills";
        table.actions = self.can_post && p.allocations.iter().any(|a| a.reversal.is_none());
        table.framed = false;
        table.zoom = self.allocations_cols.zoom;
        table.suggestions = self.allocations_cols.flex_suggestions();
        table.add_query = &self.allocations_cols.add_query;
        table.empty = Some(TableEmpty::Content(Html::text(
            "No allocations yet. Allocate this advance to posted bills of the same supplier and currency.",
        )));
        render(table)
    }

    fn allocation_row(
        &self,
        p: &Prepayment,
        a: &PrepaymentAllocation,
        txn_units: Option<MinorUnits>,
    ) -> Result<FlexRow> {
        let mut bills_html = Html::EMPTY;
        for (idx, line) in a.lines.iter().enumerate() {
            if idx > 0 {
                bills_html.push(&Html::text(", "));
            }
            let label = match self.bills.get(&line.document_id) {
                Some(doc) => format!(
                    "Bill {} ({})",
                    f::number(doc.document_number),
                    fx::display_amount(line.amount, txn_units)
                ),
                None => format!(
                    "Bill #{} ({})",
                    line.document_id,
                    fx::display_amount(line.amount, txn_units)
                ),
            };
            bills_html.push(&render(BillLink {
                id: line.document_id,
                text: label,
            })?);
        }
        let amount = fx::format_amount_pair(
            a.amount,
            txn_units,
            &p.currency_code,
            a.functional_advance_amount,
            self.book_units,
            &p.book_currency_code,
            true,
        );
        let fx_text = if a.realized_fx_gain_loss.is_zero() {
            "—".to_owned()
        } else {
            fx::format_fx_gain_loss(
                a.realized_fx_gain_loss,
                self.book_units,
                &p.book_currency_code,
            )
        };
        let status_html = if a.reversal.is_some() {
            f::badge("Reversed", BadgeKind::Danger, true)?
        } else {
            f::badge("Active", BadgeKind::Success, true)?
        };
        let action_html = if self.can_post && a.reversal.is_none() {
            let mut btn = IconButton::new("arrow-uturn-left", "Reverse allocation");
            let id_str = format!("payables-advance-alloc-reverse-{}", a.id);
            let val_str = a.id.to_string();
            btn.id = &id_str;
            btn.event = "open_reverse_allocation";
            btn.name = "allocation_id";
            btn.value = &val_str;
            btn.title = "Reverse allocation";
            render(btn)?
        } else {
            Html::EMPTY
        };
        let mut row = FlexRow::new(a.id.to_string());
        row.dom_id = Some(format!("payables-advance-allocation-{}", a.id));
        row.actions = action_html;
        Ok(row
            .cell("number", Cell::text(format!("#{}", a.allocation_number)))
            .cell("date", Cell::text(dates::display_text(&a.allocation_date)))
            .slot("bills", bills_html)
            .slot("amount", render(Tabular { text: amount })?)
            .slot("fx", render(Tabular { text: fx_text })?)
            .slot(
                "entry",
                EntryLink::named(a.entry_id, &format!("Allocation #{}", a.allocation_number))?,
            )
            .slot("status", status_html))
    }

    fn header_actions(&self, p: &Prepayment, subject: &str) -> Result<Html> {
        let here = format!("{ADVANCES}/{}", p.id);
        let mut items = Vec::new();
        let primary = if self.can_post && p.reversal.is_none() && p.remaining_amount.is_positive() {
            Some(render(Button {
                id: "payables-advance-allocate-open",
                button_type: "button",
                event: "open_allocate",
                variant: ButtonVariant::Primary,
                body: Html::text("Allocate to bills"),
                ..Button::default()
            })?)
        } else {
            None
        };
        if self.can_post && p.reversal.is_none() && p.remaining_amount == p.amount {
            items.push(RecordAction::here(
                "arrow-uturn-left",
                "Reverse advance",
                &here,
                "reverse",
            ));
        }
        RecordActions::render(
            render(BackLink {
                href: &format!("{PAYMENTS}?tab=advances"),
                id: "payables-advance-back",
                title: "Back to supplier advances",
                ..BackLink::default()
            })?,
            "payables-advance-actions",
            subject,
            items,
            primary,
        )
    }
}

#[derive(Template)]
#[template(path = "payment.html")]
struct View<'a> {
    flash: FlashMap<'a>,
    title_actions: Html,
    title: String,
    subtitle: String,
    actions: Html,
    layout: Html,
    dialog: Option<Html>,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% call ui::card(id="payables-advance-details", role="region", labelledby="payables-advance-details-heading") %}{% call ui::section_heading(id="payables-advance-details-heading", title="Advance") %}{% endcall %}{{ facts|safe }}{% endcall %}{% call ui::card(id="payables-advance-allocations", inner_class="p-0", role="region", labelledby="payables-advance-allocations-heading") %}{% call ui::section_heading(id="payables-advance-allocations-heading", title="Allocations", class="p-5 pb-0") %}{% endcall %}{{ allocations|safe }}{% endcall %}"#,
    ext = "html"
)]
struct Sections {
    facts: Html,
    allocations: Html,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% call ui::card(id="payables-advance-summary-card", role="region", labelledby="payables-advance-summary-heading") %}{% call ui::section_heading(id="payables-advance-summary-heading", title="Summary") %}{% endcall %}{{ facts|safe }}{% endcall %}<div id="payables-advance-attachments-slot" data-live-ignore><div id="payables-advance-attachments"></div></div>"#,
    ext = "html"
)]
struct Summary {
    facts: Html,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% import "feedback.html" as feedback %}{% call feedback::flash_group(messages=flash) %}{% endcall %}{% call ui::page(id="payables-advance", variant=bilibi_ui::PageVariant::Detail) %}{{ missing|safe }}{% endcall %}"#,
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

#[derive(Template)]
#[template(
    source = r#"<span class="whitespace-nowrap tabular-nums">{{ text }}</span>"#,
    ext = "html"
)]
struct Tabular {
    text: String,
}
