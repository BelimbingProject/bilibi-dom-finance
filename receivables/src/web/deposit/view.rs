//! Rendering of a customer prepayment deposit page: deposit details,
//! allocations table, summary card, attachments slot, and missing state.
use super::super::{
    deposits::status_badge, documents::reference, format as f, fx, render, CUSTOMERS, DEPOSITS,
    INVOICES, RECEIPTS,
};
use super::{Deposit, ModalState};
use bilibi_database::Result;
use bilibi_datetime::DisplayContext;
use bilibi_finance_ledger::{DocumentLayout, EntryLink, People, RecordAction, RecordActions};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    BackLink, BadgeKind, Button, ButtonVariant, Card, Cell, EmptyState, Facts, FlexRow, FlexTable,
    Header, Html, IconButton, PageVariant, SectionHeading, TableEmpty,
};

impl Deposit {
    pub(super) async fn body(&mut self, db: &bilibi_database::Db, scope: &Scope) -> Result<String> {
        let back_href = format!("{RECEIPTS}?tab=deposits");
        let back = render(BackLink {
            href: &back_href,
            id: "receivables-deposit-back",
            title: "Back to customer deposits",
            ..BackLink::default()
        })?;
        let Some(p) = self.record.clone() else {
            let mut missing = EmptyState::missing(
                "Customer deposit not found",
                "There is no such customer deposit in this company, or you cannot read it.",
            );
            missing.id = "receivables-deposit-missing".into();
            missing.action = back;
            return f::frame(
                "receivables-deposit",
                PageVariant::Detail,
                &self.flash,
                render(missing)?,
                None,
            );
        };
        let display = self.pages.display(db, scope).await?;
        let people = self
            .pages
            .people(
                db,
                scope,
                [
                    Some(p.recorded_by_user_id),
                    p.recorded_by_impersonator_id,
                    p.reversal.as_ref().map(|r| r.reversed_by_user_id),
                    p.reversal
                        .as_ref()
                        .and_then(|r| r.reversed_by_impersonator_id),
                ],
            )
            .await?;

        let mut items = Vec::new();
        let has_active_allocs = p.allocations.iter().any(|a| a.reversal.is_none());
        if self.can_post && p.reversal.is_none() && !has_active_allocs {
            items.push(RecordAction::here(
                "arrow-uturn-left",
                "Reverse deposit",
                &format!("{DEPOSITS}/{}", p.id),
                "reverse",
            ));
        }
        let primary = if self.can_post && p.reversal.is_none() && p.remaining_amount.is_positive() {
            Some(render(Button {
                id: "receivables-deposit-allocate-btn",
                button_type: "button",
                variant: ButtonVariant::Primary,
                event: "show_allocate",
                body: Html::text("Allocate to invoices"),
                ..Button::default()
            })?)
        } else {
            None
        };
        let actions = RecordActions::render(
            back,
            "receivables-deposit-actions",
            &p.prepayment_reference,
            items,
            primary,
        )?;

        let customer_name = self.customer.as_ref().map_or_else(
            || format!("Customer #{}", p.customer_id),
            |c| c.name.clone(),
        );
        let is_foreign = fx::is_foreign_code(&p.currency_code, &self.figures.currency);
        let mut fact_items = vec![
            f::fact_html(
                "Customer",
                f::link(&format!("{CUSTOMERS}/{}", p.customer_id), &customer_name)?,
            ),
            f::fact(
                "Deposit date",
                &bilibi_finance_ledger::dates::display_text(&p.deposit_date),
            ),
        ];
        if is_foreign {
            fact_items.push(f::fact("Currency", &p.currency_code));
            fact_items.push(f::fact(
                "Exchange rate",
                &fx::format_rate(
                    &p.currency_code,
                    &self.figures.currency,
                    p.exchange_rate,
                    p.rate_type.as_deref(),
                ),
            ));
        }
        fact_items.extend([
            f::fact(
                "Deposit amount",
                &fx::dual_fact_text(
                    p.amount,
                    &p.currency_code,
                    p.currency_minor_units,
                    Some(p.functional_amount),
                    &self.figures,
                ),
            ),
            f::fact(
                "Remaining unallocated",
                &fx::dual_fact_text(
                    p.remaining_amount,
                    &p.currency_code,
                    p.currency_minor_units,
                    Some(p.functional_remaining_amount),
                    &self.figures,
                ),
            ),
            f::fact_html(
                "Deposited to",
                super::super::account_html(&self.accounts, p.deposit_account_id)?,
            ),
            f::fact_html(
                "Customer deposit account",
                super::super::account_html(&self.accounts, p.prepayment_account_id)?,
            ),
            f::fact("Reference", f::optional(&p.reference)),
            f::fact("Description", f::optional(&p.description)),
        ]);

        self.allocations.load(&p.allocations, |a| a.id.to_string());
        let mut alloc_rows = Vec::with_capacity(p.allocations.len());
        for a in &p.allocations {
            let mut row = FlexRow::new(a.id.to_string());
            let mut inv_links = Html::EMPTY;
            for (idx, line) in a.lines.iter().enumerate() {
                if idx > 0 {
                    inv_links.push(&Html::text(", "));
                }
                let label = self
                    .documents
                    .iter()
                    .find(|d| d.id == line.document_id)
                    .map_or_else(|| format!("Invoice #{}", line.document_id), reference);
                inv_links.push(&f::link(
                    &format!("{INVOICES}/{}", line.document_id),
                    &label,
                )?);
            }
            if self.can_post && a.reversal.is_none() {
                let id_str = format!("receivables-deposit-alloc-{}-reverse", a.id);
                let val_str = a.id.to_string();
                let mut rev_btn = IconButton::new("arrow-uturn-left", "Reverse allocation");
                rev_btn.id = &id_str;
                rev_btn.event = "ask_reverse_allocation";
                rev_btn.name = "allocation_id";
                rev_btn.value = &val_str;
                rev_btn.title = "Reverse allocation";
                row.actions = render(rev_btn)?;
            }
            let badge = if a.reversal.is_some() {
                bilibi_ui::status_badge(BadgeKind::Warning, "Reversed")
            } else {
                bilibi_ui::status_badge(BadgeKind::Success, "Posted")
            };
            alloc_rows.push(
                row.cell("number", Cell::text(format!("#{}", a.allocation_number)))
                    .cell(
                        "date",
                        Cell::text(bilibi_finance_ledger::dates::display_text(
                            &a.allocation_date,
                        )),
                    )
                    .slot("invoices", inv_links)
                    .slot(
                        "amount",
                        fx::dual_money_cell(
                            a.amount,
                            &a.currency_code,
                            a.currency_minor_units,
                            Some(a.functional_deposit_amount),
                            &self.figures,
                        )?,
                    )
                    .slot(
                        "fx",
                        match fx::fx_gain_loss_label_value(a.realized_fx_gain_loss, &self.figures) {
                            Some(("Realized FX gain", val)) => f::tabular(&format!("+{val}"))?,
                            Some((_, val)) => f::tabular(&format!("−{val}"))?,
                            None => Html::text("—"),
                        },
                    )
                    .slot(
                        "journal",
                        EntryLink::html(Some(a.ledger_entry_id), Some(a.ledger_entry_number))?,
                    )
                    .slot("status", badge),
            );
        }

        let mut body = f::announce(p.id)?;
        body.push(&render(Header {
            title: Html::text(&p.prepayment_reference),
            title_actions: status_badge(&p.status),
            subtitle: &format!("Customer deposit from {customer_name}"),
            actions,
        })?);

        let mut document = render(Card {
            id: "receivables-deposit-details",
            role: "region",
            labelledby: "receivables-deposit-details-heading",
            body: {
                let mut b = render(SectionHeading {
                    id: "receivables-deposit-details-heading",
                    title: "Deposit",
                    ..SectionHeading::default()
                })?;
                b.push(&render(Facts {
                    id: "receivables-deposit-facts",
                    items: fact_items,
                })?);
                b
            },
            ..Card::default()
        })?;
        document.push(&render(Card {
            id: "receivables-deposit-allocations",
            role: "region",
            labelledby: "receivables-deposit-allocations-heading",
            inner_class: "p-0",
            body: {
                let mut b = render(SectionHeading {
                    id: "receivables-deposit-allocations-heading",
                    title: "Allocations",
                    class: "p-5 pb-0",
                    ..SectionHeading::default()
                })?;
                let mut table = FlexTable::new(
                    &self.allocations.id,
                    self.allocations.flex_columns(),
                    alloc_rows,
                );
                table.event = "allocations_grid";
                table.caption = "Allocations from this deposit";
                table.actions = self.can_post && p.allocations.iter().any(|a| a.reversal.is_none());
                table.framed = false;
                table.zoom = self.allocations.zoom;
                table.suggestions = self.allocations.flex_suggestions();
                table.add_query = &self.allocations.add_query;
                table.empty = Some(TableEmpty::Content(Html::text(
                    "This deposit has not been allocated to any invoice yet.",
                )));
                b.push(&render(table)?);
                b
            },
            ..Card::default()
        })?);

        let mut summary_items = vec![
            f::fact_html("Status", status_badge(&p.status)),
            f::fact(
                "Remaining",
                &fx::dual_fact_text(
                    p.remaining_amount,
                    &p.currency_code,
                    p.currency_minor_units,
                    Some(p.functional_remaining_amount),
                    &self.figures,
                ),
            ),
            f::fact_html(
                "Journal",
                EntryLink::html(Some(p.ledger_entry_id), Some(p.ledger_entry_number))?,
            ),
            f::fact_html(
                "Recorded",
                stamp(
                    &display,
                    &people,
                    p.recorded_by_user_id,
                    p.recorded_by_impersonator_id,
                    &p.recorded_at,
                    "receivables-deposit-recorded-at",
                )?,
            ),
        ];
        if let Some(r) = &p.reversal {
            summary_items.extend([
                f::fact(
                    "Reversal date",
                    &bilibi_finance_ledger::dates::display_text(&r.reversal_date),
                ),
                f::fact("Reversal reason", &r.reason),
                f::fact_html(
                    "Reversal journal",
                    EntryLink::html(Some(r.ledger_entry_id), Some(r.ledger_entry_number))?,
                ),
                f::fact_html(
                    "Reversed",
                    stamp(
                        &display,
                        &people,
                        r.reversed_by_user_id,
                        r.reversed_by_impersonator_id,
                        &r.reversed_at,
                        "receivables-deposit-reversed-at",
                    )?,
                ),
            ]);
        }
        let mut summary = render(Card {
            id: "receivables-deposit-summary-card",
            role: "region",
            labelledby: "receivables-deposit-summary-heading",
            body: {
                let mut b = render(SectionHeading {
                    id: "receivables-deposit-summary-heading",
                    title: "Summary",
                    ..SectionHeading::default()
                })?;
                b.push(&render(Facts {
                    id: "receivables-deposit-summary",
                    items: summary_items,
                })?);
                b
            },
            ..Card::default()
        })?;
        summary.push(&render(SlotHtml)?);
        body.push(&DocumentLayout::render(
            "receivables-deposit-layout",
            document,
            summary,
        )?);

        let modal = match &self.modal {
            Some(ModalState::Allocate(draft)) => Some(self.allocate_dialog(&p, draft)?),
            Some(ModalState::ReverseDeposit(values, errors)) => {
                Some(self.reverse_deposit_dialog(&p, values, errors)?)
            }
            Some(ModalState::ReverseAllocation {
                alloc_number,
                values,
                errors,
                ..
            }) => Some(self.reverse_alloc_dialog(*alloc_number, values, errors)?),
            None => None,
        };
        f::frame(
            "receivables-deposit",
            PageVariant::Detail,
            &self.flash,
            body,
            modal,
        )
    }
}

#[derive(askama::Template)]
#[template(
    source = r#"<div id="receivables-deposit-attachments" data-live-panel="receivables-deposit-attachments" data-target="receivables-deposit-attachments"></div>"#,
    ext = "html"
)]
struct SlotHtml;

#[derive(askama::Template)]
#[template(source = r#"<span>{{ who }} · {{ at|safe }}</span>"#, ext = "html")]
struct Stamp {
    who: String,
    at: Html,
}

fn stamp(
    display: &DisplayContext,
    people: &People,
    user: i64,
    impersonator: Option<i64>,
    at: &str,
    id: &str,
) -> Result<Html> {
    render(Stamp {
        who: people.who(Some(user), impersonator),
        at: f::time(display, id, at)?,
    })
}
