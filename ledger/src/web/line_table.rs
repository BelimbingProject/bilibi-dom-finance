//! Shared lines table for the Journal and Entry detail pages.
//!
//! Single-currency journals and entries show the standard five columns
//! (`Line`, `Account`, `Description`, `Debit`, `Credit`). When any line
//! carries a foreign transaction currency, the table also shows `Currency`,
//! `Rate` and `Original` alongside the book-currency debit and credit totals
//! (never summing mixed original currencies on the Total row).
use super::{figure, render, view};
use bilibi_database::{Error, Result};
use bilibi_ui::{
    ActionLink, BuiltinColumn, Card, Cell, FlexRow, FlexTable, Html, ListColumns, SectionHeading,
    TableEmpty,
};
use rust_decimal::Decimal;

pub(super) struct LineTableConfig<'a> {
    pub table_id: &'static str,
    pub card_id: &'static str,
    pub heading_id: &'static str,
    pub caption: &'static str,
    pub empty_text: &'static str,
    pub book_currency: &'a str,
    pub book_units: u8,
}

pub(super) fn render_lines_card(
    slot: &mut Option<ListColumns>,
    config: &LineTableConfig<'_>,
    lines: &[view::Line],
    chart: &[view::Account],
    currencies: &view::CurrencyOptions,
) -> Result<Html> {
    let has_foreign = lines.iter().any(|line| {
        !line.transaction_currency_code.is_empty()
            && line.transaction_currency_code != config.book_currency
    });
    let has_dimensions = lines.iter().any(|line| !line.dimensions.is_empty());
    if slot.is_none() {
        let debit_label = if has_foreign {
            format!("Debit ({})", config.book_currency)
        } else {
            "Debit".to_owned()
        };
        let credit_label = if has_foreign {
            format!("Credit ({})", config.book_currency)
        } else {
            "Credit".to_owned()
        };
        let mut columns = vec![
            BuiltinColumn::new("line", "Line"),
            BuiltinColumn::new("account", "Account"),
            BuiltinColumn::new("description", "Description"),
        ];
        if has_dimensions {
            columns.push(BuiltinColumn::new("dimensions", "Dimensions"));
        }
        if has_foreign {
            columns.push(BuiltinColumn::new("currency", "Currency"));
            columns.push(BuiltinColumn::new("rate", "Rate").right());
            columns.push(BuiltinColumn::new("original", "Original").right());
        }
        columns.push(BuiltinColumn::new("debit", &debit_label).right());
        columns.push(BuiltinColumn::new("credit", &credit_label).right());
        *slot = Some(ListColumns::mount(config.table_id, columns).map_err(|_| Error::Internal)?);
    }
    let columns = slot.as_mut().ok_or(Error::Internal)?;
    columns.load(lines, |l| l.line_number.to_string());

    let mut rows = Vec::new();
    for line in lines {
        let account = match chart.iter().find(|a| a.id == line.account_id) {
            Some(account) => super::stacked_account(&account.name, &account.code)?,
            None => Html::text(&format!("Account #{}", line.account_id)),
        };
        let mut row = FlexRow::new(line.line_number.to_string())
            .cell("line", Cell::text(line.line_number.to_string()))
            .slot(
                "account",
                render(ActionLink {
                    href: &format!("/finance/ledger/accounts/{}", line.account_id),
                    body: account,
                    ..ActionLink::default()
                })?,
            )
            .cell(
                "description",
                Cell::text(line.description.as_deref().unwrap_or("—")),
            );
        if has_dimensions {
            let text = if line.dimensions.is_empty() {
                "—".to_owned()
            } else {
                line.dimensions
                    .iter()
                    .map(|tag| format!("{}: {}", tag.dimension_name, tag.value_name))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            row = row.cell("dimensions", Cell::text(text));
        }
        if has_foreign {
            let code = if line.transaction_currency_code.is_empty() {
                config.book_currency
            } else {
                line.transaction_currency_code.as_str()
            };
            let rate = if line.exchange_rate.is_empty() {
                "1"
            } else {
                line.exchange_rate.as_str()
            };
            let txn_units = if code == config.book_currency {
                crate::MinorUnits::new(i64::from(config.book_units))
            } else {
                currencies.minor_units(code)
            };
            let txn_debit = view::decimal(&line.transaction_debit);
            let txn_credit = view::decimal(&line.transaction_credit);
            let original = if !txn_debit.is_zero() {
                figure(&format!(
                    "{code} {}",
                    crate::Money::display_decimal(txn_debit, txn_units)
                ))?
            } else if !txn_credit.is_zero() {
                figure(&format!(
                    "{code} {}",
                    crate::Money::display_decimal(txn_credit, txn_units)
                ))?
            } else {
                Html::EMPTY
            };
            row = row
                .cell("currency", Cell::text(code))
                .slot("rate", figure(rate)?)
                .slot("original", original);
        }
        let side = |text: &str| -> Result<Html> {
            let shown = view::amount_or_dash(text, config.book_units);
            if shown == "—" {
                Ok(Html::EMPTY)
            } else {
                figure(&shown)
            }
        };
        row = row
            .slot("debit", side(&line.debit)?)
            .slot("credit", side(&line.credit)?);
        rows.push(row);
    }

    if !lines.is_empty() {
        let debit_total: Decimal = lines.iter().map(|l| view::decimal(&l.debit)).sum();
        let credit_total: Decimal = lines.iter().map(|l| view::decimal(&l.credit)).sum();
        let mut total_row = FlexRow::new("total")
            .total()
            .slot("line", Html::EMPTY)
            .cell("account", Cell::text("Total"))
            .slot("description", Html::EMPTY)
            .slot(
                "debit",
                figure(&view::amount(&debit_total.to_string(), config.book_units))?,
            )
            .slot(
                "credit",
                figure(&view::amount(&credit_total.to_string(), config.book_units))?,
            );
        if has_foreign {
            total_row = total_row
                .cell("currency", Cell::text(config.book_currency))
                .slot("rate", Html::EMPTY)
                .slot("original", Html::EMPTY);
        }
        if has_dimensions {
            total_row = total_row.slot("dimensions", Html::EMPTY);
        }
        rows.push(total_row);
    }

    let mut table = FlexTable::new(config.table_id, columns.flex_columns(), rows)
        .phone_table()
        .phone_columns(if has_foreign {
            &["account", "original", "debit", "credit"]
        } else {
            &["account", "debit", "credit"]
        });
    table.caption = config.caption;
    table.framed = false;
    table.zoom = columns.zoom;
    table.empty = Some(TableEmpty::Content(Html::text(config.empty_text)));

    let mut body = render(SectionHeading {
        id: config.heading_id,
        title: "Lines",
        class: "p-5 pb-0",
        ..SectionHeading::default()
    })?;
    body.push(&render(table)?);
    render(Card {
        id: config.card_id,
        inner_class: "p-0",
        class: "mt-4",
        role: "region",
        labelledby: config.heading_id,
        body,
        ..Card::default()
    })
}
