//! The trial balance: every account with a posting on or before a date, with
//! its debit and credit balance. The page pins the figures to the last entry
//! it counted, so reloading shows the same numbers; "Show latest" lets them move.
//! Each balance is the link to the entries that make it up, as the reports'
//! figures are.
use super::{
    event_type, figure, no_company, render, shell, stacked_account, unavailable, view, Flash,
    Pages, Read,
};
use crate::{DimensionChoice, DimensionControls, NO_VALUE_CHOICE};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::FILTERS_FORM,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Badge, BadgeKind, BuiltinColumn, Button, Card, Cell, Cluster, EmptyState,
    FilterToolbar, FlexRow, FlexTable, Fold, Header, Html, ListColumns, PageVariant, RecordLink,
    TableEmpty, ToolbarControl,
};
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::HashMap;

pub(super) struct Trial {
    pages: Pages,
    as_of: Option<String>,
    pin: Option<i64>,
    columns: Option<ListColumns>,
    /// The columns the mounted arrangement was made for: a breakdown by
    /// another dimension is a different table.
    columns_for: String,
    dims: DimensionControls,
    dimensions: Vec<DimensionChoice>,
    values: Vec<DimensionChoice>,
    flash: Flash,
}

impl Trial {
    pub(super) fn new(pages: Pages, query: &HashMap<String, String>) -> Self {
        Self {
            pages,
            as_of: query.get("as_of").filter(|d| d.len() == 10).cloned(),
            pin: query.get("pin").and_then(|p| p.parse().ok()),
            columns: None,
            columns_for: String::new(),
            dims: DimensionControls::from_query(query),
            dimensions: Vec::new(),
            values: Vec::new(),
            flash: Flash::default(),
        }
    }

    /// The company's dimensions, and the values of the one narrowed to, for
    /// the toolbar.
    async fn load_choices(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        self.dimensions.clear();
        self.values.clear();
        if let Read::Found(value) = self
            .pages
            .read(db, scope, "finance.ledger.dimension.list", json!({}))
            .await?
        {
            self.dimensions = DimensionChoice::parse(&value["records"]);
        }
        if let Some(id) = self.dims.filter_dimension(&self.dimensions).map(|d| d.id) {
            if let Read::Found(value) = self
                .pages
                .read(
                    db,
                    scope,
                    "finance.ledger.dimension.value.list",
                    json!({"dimension_id": id}),
                )
                .await?
            {
                self.values = DimensionChoice::parse(&value["records"]);
            }
        }
        Ok(())
    }

    async fn view(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<LiveBody> {
        let mut body = Html::EMPTY;
        let mut title_actions = Html::EMPTY;
        let mut subtitle = String::new();
        let mut shown = 0;
        let mut query = HashMap::new();
        if Pages::company(scope).is_none() {
            body.push(&no_company("ledger-trial-no-company")?);
        } else {
            match self.pages.book(db, scope).await? {
                Err(refused) => body.push(&unavailable(
                    "ledger-trial-refused",
                    "the trial balance",
                    &refused,
                )?),
                Ok(state) if state.book.is_none() => {
                    let company = Pages::company(scope).unwrap_or(0);
                    let href = format!(
                        "/finance/ledger/books/{company}?next=/finance/ledger/trial-balance"
                    );
                    body.push(&render(
                        EmptyState::missing(
                            "The book is not open yet",
                            "The trial balance appears once the company's book is open and entries are posted.",
                        )
                        .id("ledger-trial-no-book")
                        .action(render(Button {
                            id: "ledger-trial-open-book",
                            href: &href,
                            body: Html::text("Open the book"),
                            ..Button::default()
                        })?),
                    )?)
                }
                Ok(_) => {
                    self.load_choices(db, scope).await?;
                    let as_of = match &self.as_of {
                        Some(date) => date.clone(),
                        None => self.pages.today(db, scope).await?.to_string(),
                    };
                    let mut input = json!({"as_of": as_of});
                    if let Some(pin) = self.pin {
                        input["through_entry_number"] = json!(pin);
                    }
                    self.dims.apply(&mut input);
                    match self
                        .pages
                        .read(db, scope, "finance.ledger.trial_balance.get", input)
                        .await?
                    {
                        Read::Found(value) => match view::parse::<view::TrialBalance>(value) {
                            Some(trial) => {
                                // Keep the number of the last entry counted, so
                                // a reload shows exactly these figures.
                                self.pin = Some(trial.through_entry_number);
                                self.as_of = Some(trial.as_of.clone());
                                query.insert("as_of".to_owned(), trial.as_of.clone());
                                query.insert(
                                    "pin".to_owned(),
                                    trial.through_entry_number.to_string(),
                                );
                                self.dims.write_query(&mut query);
                                shown = trial.rows.len();
                                title_actions = Self::status_badge(&trial)?;
                                subtitle = format!("Amounts in {}.", trial.currency_code);
                                self.table(&trial, &mut body)?;
                            }
                            None => {
                                body.push(&self.as_of_control(&as_of)?);
                                body.push(&unavailable(
                                    "ledger-trial-refused",
                                    "the trial balance",
                                    &Read::Failed,
                                )?);
                            }
                        },
                        Read::Refused(text) => {
                            // A date the ledger will not read (a mistyped day).
                            self.pin = None;
                            body.push(&self.as_of_control(&as_of)?);
                            body.push(&unavailable(
                                "ledger-trial-refused",
                                "the trial balance",
                                &Read::Refused(text),
                            )?);
                        }
                        other => {
                            body.push(&self.as_of_control(&as_of)?);
                            body.push(&unavailable(
                                "ledger-trial-refused",
                                "the trial balance",
                                &other,
                            )?);
                        }
                    }
                }
            }
        }
        let mut page = render(Header {
            title: Html::text("Trial balance"),
            subtitle: &subtitle,
            title_actions,
            ..Header::default()
        })?;
        page.push(&body);
        Ok(LiveBody {
            html: shell("ledger-trial", PageVariant::List, &self.flash, page)?,
            query,
            rows: shown,
            ..LiveBody::default()
        })
    }

    fn as_of_control(&self, as_of: &str) -> Result<Html> {
        let mut controls = vec![ToolbarControl::date(
            "ledger-trial-as-of",
            "as_of",
            "As of",
            as_of,
        )];
        controls.extend(
            self.dims
                .controls("ledger-trial", &self.dimensions, &self.values),
        );
        render(FilterToolbar::new("ledger-trial-filters", controls))
    }

    fn status_badge(trial: &view::TrialBalance) -> Result<Html> {
        let narrowed = !trial.view.filters.is_empty();
        let balanced = view::decimal(&trial.total_debit) == view::decimal(&trial.total_credit);
        let (kind, words) = if narrowed {
            // An entry may be tagged on only some of its lines, so a slice
            // need not balance; the whole does.
            (
                BadgeKind::Plain,
                "Narrowed by dimension: debits and credits can differ",
            )
        } else if balanced {
            (BadgeKind::Success, "Debits equal credits")
        } else {
            (BadgeKind::Danger, "Debits and credits differ")
        };
        render(Badge::status(kind, words))
    }

    /// Refresh and export actions for the figures on the page, through the
    /// Reports export, tucked below the table so the figures sit above the
    /// fold on narrow screens.
    fn actions_fold(&self, trial: &view::TrialBalance) -> Result<Html> {
        let mut query = HashMap::from([
            ("view".to_owned(), "trial-balance".to_owned()),
            ("to".to_owned(), trial.as_of.clone()),
            ("through".to_owned(), trial.through_entry_number.to_string()),
        ]);
        self.dims.write_query(&mut query);
        let mut parts = vec![render(Button {
            id: "ledger-trial-latest",
            button_type: "button",
            event: "latest",
            body: Html::text("Show latest"),
            ..Button::default()
        })?];
        for (format, label, id) in [
            ("pdf", "Print", "ledger-trial-pdf"),
            ("save", "Save a copy", "ledger-trial-save"),
            ("csv", "Export spreadsheet", "ledger-trial-csv"),
        ] {
            query.insert("format".into(), format.into());
            parts.push(render(Button {
                id,
                href: &params::address("/finance/reports/export", &query),
                body: Html::text(label),
                ..Button::default()
            })?);
        }
        render(Fold {
            id: "ledger-trial-actions",
            title: "Export and refresh",
            summary: "Print, PDF, CSV, Show latest",
            open: false,
            body: render(Cluster { parts })?,
        })
    }

    fn table(&mut self, trial: &view::TrialBalance, body: &mut Html) -> Result<()> {
        let units = trial.minor_units;
        body.push(&self.as_of_control(&trial.as_of)?);
        if !trial.view.filters.is_empty() {
            let text = trial
                .view
                .filters
                .iter()
                .map(|f| {
                    let mut kept: Vec<String> = f.values.iter().map(|v| v.name.clone()).collect();
                    if f.include_untagged {
                        kept.push("No value".to_owned());
                    }
                    format!("{}: {}", f.dimension.name, kept.join(", "))
                })
                .collect::<Vec<_>>()
                .join("; ");
            body.push(&render(Narrowing { text: &text })?);
        }

        let mut labels: Vec<(String, String)> = [
            ("account", "Account"),
            ("type", "Type"),
            ("debit_balance", "Debit balance"),
            ("credit_balance", "Credit balance"),
            ("debits", "Total debits"),
            ("credits", "Total credits"),
        ]
        .into_iter()
        .map(|(id, label)| (id.to_owned(), label.to_owned()))
        .collect();
        let mut cell_ids = Vec::new();
        for (index, column) in trial.columns.iter().enumerate() {
            let (debit, credit) = (format!("c{index}_debit"), format!("c{index}_credit"));
            labels.push((debit.clone(), format!("{} debit balance", column.name)));
            labels.push((credit.clone(), format!("{} credit balance", column.name)));
            cell_ids.push((debit, credit));
        }
        let signature = labels
            .iter()
            .map(|(id, label)| format!("{id}={label}"))
            .collect::<Vec<_>>()
            .join("|");
        if self.columns.is_none() || self.columns_for != signature {
            self.columns = Some(
                ListColumns::mount(
                    "ledger-trial-table",
                    labels
                        .iter()
                        .map(|(id, label)| {
                            let column = BuiltinColumn::new(id, label);
                            if ["account", "type"].contains(&id.as_str()) {
                                column
                            } else {
                                column.right()
                            }
                        })
                        .collect(),
                )
                .map_err(|_| Error::Internal)?,
            );
            self.columns_for = signature;
        }
        let columns = self.columns.as_mut().ok_or(Error::Internal)?;
        columns.load(&trial.rows, |r| r.id.to_string());
        let mut rows = Vec::new();
        for row in &trial.rows {
            // What makes up this balance: the account's entries up to the date,
            // counted at the same entry, on the reports' figure drill-down.
            let mut entries_query = HashMap::from([
                ("to".to_owned(), trial.as_of.clone()),
                ("through".to_owned(), trial.through_entry_number.to_string()),
            ]);
            self.dims.write_query(&mut entries_query);
            entries_query.remove("breakdown");
            let entries = params::address(
                &format!("/finance/reports/accounts/{}", row.id),
                &entries_query,
            );
            let balance = |id: &str, text: &str, href: &str| -> Result<Html> {
                let shown = view::amount_or_dash(text, units);
                if shown == "—" {
                    return Ok(Html::EMPTY);
                }
                render(BalanceLink {
                    id,
                    href,
                    title: &format!("Entries of {}", row.name),
                    text: &shown,
                })
            };
            let mut flex = FlexRow::new(row.id.to_string())
                .slot(
                    "account",
                    render(RecordLink {
                        workspace: false,
                        kind: crate::MODULE,
                        record_id: &row.id.to_string(),
                        href: &format!("/finance/ledger/accounts/{}", row.id),
                        class: "font-medium text-ink-strong hover:underline",
                        body: stacked_account(&row.name, &row.code)?,
                    })?,
                )
                .cell("type", Cell::text(view::type_label(&row.account_type)))
                .slot(
                    "debit_balance",
                    balance(
                        &format!("ledger-trial-{}-debit", row.id),
                        &row.debit_balance,
                        &entries,
                    )?,
                )
                .slot(
                    "credit_balance",
                    balance(
                        &format!("ledger-trial-{}-credit", row.id),
                        &row.credit_balance,
                        &entries,
                    )?,
                )
                .slot("debits", figure(&view::amount(&row.debits, units))?)
                .slot("credits", figure(&view::amount(&row.credits, units))?);
            for (index, (debit, credit)) in cell_ids.iter().enumerate() {
                let Some(cell) = row.cells.get(index) else {
                    continue;
                };
                // The column's own entries: the same drill-down narrowed to
                // this value (or to no value).
                let mut q = entries_query.clone();
                if let Some(by) = &self.dims.breakdown {
                    q.insert("by".into(), by.clone());
                    q.insert(
                        "by_value".into(),
                        trial.columns[index]
                            .value_code
                            .clone()
                            .unwrap_or_else(|| NO_VALUE_CHOICE.into()),
                    );
                }
                let href = params::address(&format!("/finance/reports/accounts/{}", row.id), &q);
                flex = flex
                    .slot(
                        debit,
                        balance(
                            &format!("ledger-trial-{}-{debit}", row.id),
                            &cell.debit_balance,
                            &href,
                        )?,
                    )
                    .slot(
                        credit,
                        balance(
                            &format!("ledger-trial-{}-{credit}", row.id),
                            &cell.credit_balance,
                            &href,
                        )?,
                    );
            }
            rows.push(flex);
        }
        if !trial.rows.is_empty() {
            let totals: (Decimal, Decimal) = trial
                .rows
                .iter()
                .fold((Decimal::ZERO, Decimal::ZERO), |(d, c), r| {
                    (d + view::decimal(&r.debits), c + view::decimal(&r.credits))
                });
            let mut total = FlexRow::new("total")
                .total()
                .cell("account", Cell::text("Total"))
                .slot("type", Html::EMPTY)
                .slot(
                    "debit_balance",
                    figure(&view::amount(&trial.total_debit, units))?,
                )
                .slot(
                    "credit_balance",
                    figure(&view::amount(&trial.total_credit, units))?,
                )
                .slot(
                    "debits",
                    figure(&view::amount(&totals.0.to_string(), units))?,
                )
                .slot(
                    "credits",
                    figure(&view::amount(&totals.1.to_string(), units))?,
                );
            for (index, (debit, credit)) in cell_ids.iter().enumerate() {
                if let Some(column) = trial.column_totals.get(index) {
                    total = total
                        .slot(debit, figure(&view::amount(&column.debit_balance, units))?)
                        .slot(
                            credit,
                            figure(&view::amount(&column.credit_balance, units))?,
                        );
                }
            }
            rows.push(total);
        }
        let columns = self.columns.as_ref().ok_or(Error::Internal)?;
        let mut phone_cols: Vec<&str> = vec!["account", "debit_balance", "credit_balance"];
        for (debit, credit) in &cell_ids {
            phone_cols.push(debit.as_str());
            phone_cols.push(credit.as_str());
        }
        let mut table = FlexTable::new("ledger-trial-table", columns.flex_columns(), rows)
            .phone_table()
            .phone_columns(&phone_cols);
        table.caption = "Trial balance";
        table.framed = false;
        table.zoom = columns.zoom;
        table.suggestions = columns.flex_suggestions();
        let mut where_next = render(Button {
            id: "ledger-trial-opening-balances",
            href: "/finance/ledger/opening-balances",
            body: Html::text("Opening balances"),
            ..Button::default()
        })?;
        where_next.push(&render(Button {
            id: "ledger-trial-journals",
            href: "/finance/ledger/journals",
            body: Html::text("Journals"),
            ..Button::default()
        })?);
        table.empty = Some(TableEmpty::Content(render(
            EmptyState::missing(
                "Nothing is posted on or before this date.",
                "Post opening balances, or record a journal.",
            )
            .id("ledger-trial-empty")
            .action(where_next),
        )?));
        body.push(&render(Card {
            id: "ledger-trial-card",
            inner_class: "p-0",
            body: render(table)?,
            ..Card::default()
        })?);
        body.push(&self.actions_fold(trial)?);
        Ok(())
    }
}

#[derive(Template)]
#[template(
    source = r#"<p id="ledger-trial-narrowing" class="mb-3 text-sm text-ink-muted">Narrowed to {{ text }}.</p>"#,
    ext = "html"
)]
struct Narrowing<'a> {
    text: &'a str,
}

/// A balance that opens the entries behind it.
#[derive(Template)]
#[template(
    source = r#"<a id="{{ id }}" href="{{ href }}" title="{{ title }}" class="tabular-nums text-link hover:underline">{{ text }}</a>"#,
    ext = "html"
)]
struct BalanceLink<'a> {
    id: &'a str,
    href: &'a str,
    title: &'a str,
    text: &'a str,
}

impl LiveState<Scope, Error> for Trial {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match r.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => {
                    self.dims = DimensionControls::from_query(values);
                    self.as_of = values.get("as_of").filter(|d| d.len() == 10).cloned();
                    self.pin = values.get("pin").and_then(|p| p.parse().ok());
                }
                LiveInput::Event(value) => match event_type(value)? {
                    "filters" => {
                        let posted =
                            params::form_values_checked(value, FILTERS_FORM, params::FIELD_LIMIT)
                                .map_err(bilibi_database::Error::refused)?;
                        self.as_of = posted.get("as_of").filter(|d| d.len() == 10).cloned();
                        let mut dims = DimensionControls::from_event(value);
                        if self.dims.dimension.is_some() && dims.dimension != self.dims.dimension {
                            // The old values belong to another dimension.
                            dims.values.clear();
                            dims.include_untagged = false;
                        }
                        self.dims = dims;
                        // A new date reads the ledger as it is now.
                        self.pin = None;
                    }
                    "latest" => self.pin = None,
                    "grid" => {
                        if let Some(columns) = &mut self.columns {
                            columns.handle(
                                &params::string_values_checked(value, params::FIELD_LIMIT)
                                    .map_err(bilibi_database::Error::refused)?,
                            );
                        }
                    }
                    "clear-flash" => self.flash.dismiss(value),
                    _ => return Err(Error::Invalid),
                },
            }
            self.view(r.db, r.scope).await.map(|b| self.flash.finish(b))
        })
    }
}
