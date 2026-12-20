//! The reconciliation figures bridge: statement balance, items that explain the
//! gap (books only, opening items, timing, statement only), adjusted statement
//! balance, book balance, and the remaining difference.
use super::fx;
use crate::{BankAccount, BankReconciliation, Figures, ItemKind};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::{MinorUnits, Money};
use bilibi_ui::{Badge, BadgeKind, Html};

#[derive(Template)]
#[template(
    source = r#"<dl id="reconciliation-facts" class="max-w-xl text-sm">{% for row in rows %}<div id="{{ row.id }}" class="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-0.5 py-1{% if row.divider %} border-t border-line pt-2{% endif %}{% if row.strong %} font-semibold text-ink-strong{% endif %}"><dt class="flex flex-wrap items-baseline gap-2 {% if row.muted %}text-ink-muted{% else %}text-ink{% endif %}{% if row.indented %} pl-3{% endif %}"><span>{{ row.label }}</span>{% if let Some(badge) = row.badge %}{{ badge|safe }}{% endif %}</dt><dd class="ml-auto text-right tabular-nums">{{ row.amount }}</dd></div>{% endfor %}</dl>"#,
    ext = "html"
)]
struct BridgeView {
    rows: Vec<BridgeRow>,
}

struct BridgeRow {
    id: &'static str,
    label: &'static str,
    amount: String,
    badge: Option<Html>,
    indented: bool,
    muted: bool,
    divider: bool,
    strong: bool,
}

fn badge(kind: BadgeKind, text: &str) -> Result<Html> {
    Html::render(&Badge::status(kind, text)).map_err(|_| Error::Internal)
}

fn not_in_books(count: usize) -> String {
    format!(
        "{count} statement line{} not in the books",
        if count == 1 { "" } else { "s" }
    )
}

pub(super) fn render_figures(
    report: &BankReconciliation,
    account: &BankAccount,
    figures: Option<&Figures>,
) -> Result<Html> {
    let foreign = account.is_foreign();
    let minor_units = figures.map_or_else(|| MinorUnits::new(2).unwrap(), |f| f.minor_units);
    let book_minor_units =
        figures.map_or_else(|| MinorUnits::new(2).unwrap(), |f| f.book_minor_units);
    let currency = figures.map_or(account.currency_code.as_str(), |f| f.currency_code.as_str());
    let book_currency = figures.map_or(account.book_currency_code.as_str(), |f| {
        f.book_currency_code.as_str()
    });
    let fmt = |amount: Money| fx::format_amount(amount, Some(minor_units), currency);

    let mut rows = vec![BridgeRow {
        id: "figure-statement-balance",
        label: "Balance per statement",
        amount: fmt(report.statement_balance),
        badge: None,
        indented: false,
        muted: false,
        divider: false,
        strong: false,
    }];

    if let Some(f) = figures {
        let sum = |kind: ItemKind| -> Money {
            f.items
                .iter()
                .filter(|item| item.kind == kind)
                .map(|item| item.amount)
                .sum()
        };
        let has = |kind: ItemKind| f.items.iter().any(|item| item.kind == kind);
        let books_only = sum(ItemKind::Entry);
        let opening_items = sum(ItemKind::OpeningItem);
        let timing = sum(ItemKind::Timing);
        let statement_only = sum(ItemKind::StatementLine);
        let show_bridge = !f.items.is_empty() || report.statement_balance != f.book_balance;

        if show_bridge {
            rows.push(BridgeRow {
                id: "figure-books-only",
                label: "Plus: in books, not on statement",
                amount: fmt(books_only),
                badge: None,
                indented: true,
                muted: true,
                divider: false,
                strong: false,
            });
            if has(ItemKind::OpeningItem) {
                rows.push(BridgeRow {
                    id: "figure-opening-items",
                    label: "Plus: opening items not yet cleared",
                    amount: fmt(opening_items),
                    badge: None,
                    indented: true,
                    muted: true,
                    divider: false,
                    strong: false,
                });
            }
            if has(ItemKind::Timing) {
                rows.push(BridgeRow {
                    id: "figure-timing",
                    label: "Plus: cleared after statement date",
                    amount: fmt(timing),
                    badge: None,
                    indented: true,
                    muted: true,
                    divider: false,
                    strong: false,
                });
            }
            rows.push(BridgeRow {
                id: "figure-statement-only",
                label: "Less: on statement, not in books",
                amount: fmt(statement_only),
                badge: None,
                indented: true,
                muted: true,
                divider: false,
                strong: false,
            });
            let adjusted =
                report.statement_balance + books_only + opening_items + timing - statement_only;
            rows.push(BridgeRow {
                id: "figure-adjusted-balance",
                label: "Adjusted statement balance",
                amount: fmt(adjusted),
                badge: None,
                indented: false,
                muted: false,
                divider: true,
                strong: true,
            });
        }

        rows.push(BridgeRow {
            id: "figure-book-balance",
            label: "Balance per books",
            amount: fmt(f.book_balance),
            badge: None,
            indented: false,
            muted: false,
            divider: false,
            strong: show_bridge,
        });
        if foreign {
            rows.push(BridgeRow {
                id: "figure-functional-book-balance",
                label: "Book balance (functional)",
                amount: fx::format_amount(
                    f.functional_book_balance,
                    Some(book_minor_units),
                    book_currency,
                ),
                badge: None,
                indented: true,
                muted: true,
                divider: false,
                strong: false,
            });
        }
        let waiting = f.lines_not_in_books();
        rows.push(BridgeRow {
            id: "figure-difference",
            label: "Difference",
            amount: fmt(f.difference),
            badge: Some(if !f.difference.is_zero() {
                badge(BadgeKind::Warning, "Not explained yet")?
            } else if waiting > 0 {
                badge(BadgeKind::Warning, &not_in_books(waiting))?
            } else {
                badge(BadgeKind::Success, "Every statement line is in the books")?
            }),
            indented: false,
            muted: false,
            divider: true,
            strong: true,
        });
    }

    Html::render(&BridgeView { rows }).map_err(|_| Error::Internal)
}
