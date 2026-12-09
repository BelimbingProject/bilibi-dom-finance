//! Download the displayed management report at its ledger cutoff.
use crate::{Column, Group, Header, Money, Period, Reports, Section};
use askama::Template;
use bilibi_artifacts::{HtmlFuture, HtmlOwner, Operation, Owner, Reference};
use bilibi_database::Db;
use bilibi_database::Error;
use bilibi_datetime::DisplayContext;
use bilibi_finance_ledger::MinorUnits;
use bilibi_locale::Locales;
use bilibi_party_ids::OrganisationId;
use bilibi_tenancy::{ProofFuture, Scope};
use bilibi_ui::download::{Download, DownloadFuture, DownloadRequest, FileBody};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

pub(crate) struct Downloads {
    pub reports: Arc<Reports>,
    pub locales: Arc<Locales>,
}

fn cash_flow_row_label(row: &crate::CashFlowRow) -> String {
    match row.direction {
        crate::CashFlowDirection::Receipt => format!("{} · {} — receipts", row.name, row.code),
        crate::CashFlowDirection::Payment => format!("{} · {} — payments", row.name, row.code),
        crate::CashFlowDirection::Net => format!("{} · {}", row.name, row.code),
    }
}

#[derive(Template)]
#[template(
    source = r#"<!doctype html><html><head><meta charset="utf-8"><title>{{ title }}</title>{% if headers.len() > 7 %}<style>@page{size:landscape}body{font-size:7px}th,td{padding:2px}</style>{% endif %}</head><body><h1>{{ title }}</h1><p>Management reports, not audited statements. {{ currency }}</p>{% if !note.is_empty() %}<p>{{ note }}</p>{% endif %}<table width="100%" cellpadding="6"><thead><tr>{% for cell in headers %}<th align="{% if loop.first %}left{% else %}right{% endif %}">{{ cell }}</th>{% endfor %}</tr></thead><tbody>{% for row in pdf_rows %}<tr>{% for cell in row %}<td align="{% if loop.first %}left{% else %}right{% endif %}">{{ cell }}</td>{% endfor %}</tr>{% endfor %}</tbody></table></body></html>"#,
    ext = "html"
)]
struct Sheet {
    title: String,
    currency: String,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    pdf_rows: Vec<Vec<String>>,
    /// Which columns are percentages (a comparative layout's calculated ones).
    percent: Vec<bool>,
    /// What the figures were narrowed to and split by, when they were.
    note: String,
    /// Whether the CSV starts with the sheet's title.
    csv_title: bool,
    /// The download's name without its extension.
    file_name: String,
}
impl Sheet {
    fn new(title: &str, h: &Header, display: &DisplayContext) -> Self {
        let mut headers = vec!["Account".into()];
        let percent: Vec<bool> = h
            .columns
            .iter()
            .map(|column| matches!(column, Column::Calculated(calculated) if calculated.percent()))
            .collect();
        let split = h.dimensions.as_ref().is_some_and(|d| !d.columns.is_empty());
        headers.extend(h.columns.iter().enumerate().map(|(index, c)| {
            if h.consolidation.as_ref().and_then(|note| note.group_total) == Some(index) {
                return "Group total".to_owned();
            }
            if let Some(label) = h
                .comparative
                .as_ref()
                .and_then(|note| note.labels.get(index))
            {
                return label.clone();
            }
            match c {
                Column::Period { .. } if split => "Total".to_owned(),
                Column::Slice { slot, .. } => h
                    .dimensions
                    .as_ref()
                    .and_then(|d| d.columns.get(*slot))
                    .map_or_else(|| "Value".into(), |column| column.name.clone()),
                Column::Period { from, to }
                    if *from == from.first_of_month() && *to == from.last_of_month() =>
                {
                    display.month_label(*from)
                }
                Column::Period { from, to } => format!(
                    "{} to {}",
                    bilibi_finance_ledger::dates::display(*from),
                    bilibi_finance_ledger::dates::display(*to)
                ),
                Column::AsOf { as_of } => {
                    format!("As of {}", bilibi_finance_ledger::dates::display(*as_of))
                }
                Column::Member {
                    company_id,
                    adjustment,
                } => {
                    let name = h
                        .consolidation
                        .as_ref()
                        .and_then(|note| note.members.iter().find(|m| m.company_id == *company_id))
                        .map_or_else(
                            || format!("Company {company_id}"),
                            |m| m.company_name.clone(),
                        );
                    if *adjustment {
                        format!("{name} (adjustment)")
                    } else {
                        name
                    }
                }
                Column::Calculated(calculated) => calculated.label(),
                Column::Budget { from, to } => format!(
                    "Budget {} – {}",
                    bilibi_finance_ledger::dates::display(*from),
                    bilibi_finance_ledger::dates::display(*to)
                ),
            }
        }));
        Self {
            title: title.into(),
            currency: h.currency_code.clone(),
            headers,
            rows: Vec::new(),
            pdf_rows: Vec::new(),
            percent,
            note: h
                .dimensions
                .as_ref()
                .map(crate::web::narrowing_text)
                .map(|text| format!("Dimensions — {text}"))
                .unwrap_or_default(),
            csv_title: false,
            file_name: "report".into(),
        }
    }
    fn line(&mut self, name: &str, values: &[Money], h: &Header) {
        let mut row = vec![name.into()];
        row.extend(
            values
                .iter()
                .enumerate()
                .map(|(i, v)| self.shown(i, *v, h.minor_units)),
        );
        self.rows.push(row);
        let mut pdf_row = vec![name.into()];
        pdf_row.extend(
            values
                .iter()
                .enumerate()
                .map(|(i, v)| self.display(i, *v, h.minor_units)),
        );
        self.pdf_rows.push(pdf_row);
    }
    fn shown(&self, index: usize, value: Money, units: MinorUnits) -> String {
        if self.percent.get(index) == Some(&true) {
            format!(
                "{}%",
                Money::display_decimal(value.amount(), MinorUnits::new(2))
            )
        } else {
            value.shown(units)
        }
    }
    fn display(&self, index: usize, value: Money, units: MinorUnits) -> String {
        if self.percent.get(index) == Some(&true) {
            format!(
                "{}%",
                Money::display_decimal(value.amount(), MinorUnits::new(2))
            )
        } else {
            value.display(units)
        }
    }
    fn line_optional(&mut self, name: &str, values: &[Option<Money>], h: &Header) {
        let mut row = vec![name.into()];
        row.extend(
            values
                .iter()
                .enumerate()
                .map(|(i, v)| v.map_or_else(String::new, |v| self.shown(i, v, h.minor_units))),
        );
        self.rows.push(row);
        let mut row = vec![name.into()];
        row.extend(
            values
                .iter()
                .enumerate()
                .map(|(i, v)| v.map_or_else(|| "—".into(), |v| self.display(i, v, h.minor_units))),
        );
        self.pdf_rows.push(row);
    }
    /// Ratio rows under a statement: the name and each column's figure or the
    /// blank marker.
    fn ratios(&mut self, lines: &[crate::RatioLine], h: &Header) {
        for line in lines {
            let mut row = vec![line.name.clone()];
            row.extend((0..h.columns.len()).map(|i| line.exported(i, h.minor_units)));
            self.rows.push(row);
            let mut row = vec![line.name.clone()];
            row.extend((0..h.columns.len()).map(|i| line.shown(i, h.minor_units)));
            self.pdf_rows.push(row);
        }
    }
    fn heading(&mut self, title: &str, h: &Header) {
        let mut row = vec![title.into()];
        row.resize(h.columns.len() + 1, String::new());
        self.pdf_rows.push(row.clone());
        self.rows.push(row);
    }
    fn sections(&mut self, sections: &[Section], h: &Header) {
        for section in sections {
            if let Some(name) = &section.name {
                self.heading(name, h);
            }
            for row in &section.rows {
                self.line(&format!("{} · {}", row.name, row.code), &row.amounts, h);
            }
            if let Some(name) = &section.name {
                self.line(&format!("Total {name}"), &section.totals, h);
            }
        }
    }
    fn groups(&mut self, groups: &[Group], h: &Header) {
        for group in groups {
            self.sections(&group.sections, h);
            self.line(
                &format!("Total {}", type_label(group.account_type)),
                &group.totals,
                h,
            );
        }
    }
    fn csv(&self) -> Vec<u8> {
        fn cell(s: &str, textual: bool) -> String {
            let mut text = s.to_owned();
            if textual
                && text
                    .trim_start()
                    .starts_with(['=', '+', '-', '@', '\t', '\r'])
            {
                text.insert(0, '\'');
            }
            format!("\"{}\"", text.replace('"', "\"\""))
        }
        let note = (!self.note.is_empty()).then(|| vec![self.note.clone()]);
        let title = self.csv_title.then(|| vec![self.title.clone()]);
        let write_row = |(row, all_textual): (&Vec<String>, bool)| {
            row.iter()
                .enumerate()
                .map(|(i, v)| cell(v, all_textual || i == 0))
                .collect::<Vec<_>>()
                .join(",")
                + "\r\n"
        };
        let mut csv = String::new();
        if let Some(row) = &title {
            csv.push_str(&write_row((row, true)));
        }
        csv.push_str(&write_row((&self.headers, true)));
        for row in &self.rows {
            csv.push_str(&write_row((row, false)));
        }
        for row in &note {
            csv.push_str(&write_row((row, true)));
        }
        csv.into_bytes()
    }
}
fn type_label(kind: bilibi_finance_ledger::AccountType) -> &'static str {
    use bilibi_finance_ledger::AccountType;
    match kind {
        AccountType::Asset => "assets",
        AccountType::Liability => "liabilities",
        AccountType::Equity => "equity",
        AccountType::Income => "income",
        AccountType::Expense => "expenses",
    }
}
struct Printable {
    html: String,
}
impl Owner for Printable {
    fn owner_id(&self) -> &'static str {
        "finance/reports"
    }
    fn authorize<'a>(
        &'a self,
        client: &'a dyn bilibi_tenancy::ReadClient,
        scope: &'a Scope,
        company: OrganisationId,
        operation: Operation,
        reference: Option<&'a Reference>,
    ) -> ProofFuture<'a, ()> {
        Box::pin(async move {
            if !matches!(operation, Operation::Create | Operation::Read)
                || !reference
                    .is_some_and(|r| r.kind == "management-report" && r.subject == "report")
            {
                return Err(Error::Forbidden);
            }
            bilibi_company::authorize_work_target(client, scope, company.get(), crate::VIEW)
                .await
                .map(|_| ())
        })
    }
}
impl HtmlOwner for Printable {
    fn render_html<'a>(
        &'a self,
        _: &'a dyn bilibi_tenancy::ReadClient,
        _: &'a Scope,
        _: OrganisationId,
        _: &'a Reference,
        _: &'a Value,
    ) -> HtmlFuture<'a> {
        Box::pin(async move { Ok(self.html.clone()) })
    }
}
fn download_error(error: crate::ReportsError) -> Error {
    use crate::ReportsError;
    match error {
        ReportsError::Unauthorized => Error::Forbidden,
        ReportsError::CompanyNotFound
        | ReportsError::ReportNotFound
        | ReportsError::AccountNotFound => Error::NotFound,
        ReportsError::Failed(err) => err,
        _ => Error::Invalid,
    }
}

/// One comparative or consolidated statement as a sheet: every column the
/// report has, headings included.
fn statement_sheet(
    title: &str,
    statement: crate::ComparativeStatement,
    display: &DisplayContext,
) -> Sheet {
    let (kind, header) = match &statement {
        crate::ComparativeStatement::Profit(r) => ("Profit and loss", &r.header),
        crate::ComparativeStatement::Balance(r) => ("Balance sheet", &r.header),
    };
    let mut sheet = Sheet::new(&format!("{kind} · {title}"), header, display);
    match statement {
        crate::ComparativeStatement::Profit(r) => {
            sheet.groups(&r.groups, &r.header);
            sheet.line("Net income", &r.net_income, &r.header);
        }
        crate::ComparativeStatement::Balance(r) => {
            for group in &r.groups {
                sheet.sections(&group.sections, &r.header);
                if group.account_type == bilibi_finance_ledger::AccountType::Equity {
                    sheet.line_optional(
                        "Current year earnings",
                        &r.current_year_earnings,
                        &r.header,
                    );
                    sheet.line_optional(
                        "Earlier years' earnings, not yet closed",
                        &r.earlier_years_earnings,
                        &r.header,
                    );
                }
                sheet.line(
                    &format!("Total {}", type_label(group.account_type)),
                    &group.totals,
                    &r.header,
                );
            }
            sheet.line(
                "Total liabilities and equity",
                &r.total_liabilities_and_equity,
                &r.header,
            );
        }
    }
    sheet
}

fn slug(text: &str) -> String {
    let mut slug = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            slug.extend(ch.to_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "report".into()
    } else {
        slug.into()
    }
}

impl Downloads {
    /// The trial balance as of `to`, narrowed and split by dimension as the
    /// address says, at the page's entry cutoff.
    async fn trial_balance_sheet(
        &self,
        db: &Db,
        scope: &Scope,
        query: &HashMap<String, String>,
        company: i64,
        display: &DisplayContext,
    ) -> Result<Sheet, Error> {
        let _ = display;
        let as_of = query
            .get("to")
            .and_then(|s| s.parse().ok())
            .ok_or(Error::Invalid)?;
        let through = query
            .get("through")
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|n| *n >= 0);
        let dims = bilibi_finance_ledger::DimensionControls::from_query(query);
        let client = db.get().await?;
        let trial = self
            .reports
            .ledger
            .trial_balance_by_dimension_on(&**client, scope, company, as_of, through, &dims.view())
            .await
            .map_err(|err| download_error(err.into()))?;
        let units = trial.minor_units;
        let mut headers: Vec<String> = [
            "Account",
            "Debit balance",
            "Credit balance",
            "Total debits",
            "Total credits",
        ]
        .map(String::from)
        .into();
        for column in &trial.columns {
            headers.push(format!("{} debit balance", column.name));
            headers.push(format!("{} credit balance", column.name));
        }
        let note = crate::DimensionNote {
            view: trial.view.clone(),
            columns: trial.columns.clone(),
        };
        let mut sheet = Sheet {
            title: format!(
                "Trial balance as of {}",
                bilibi_finance_ledger::dates::display(as_of)
            ),
            currency: trial.currency_code.clone(),
            headers,
            rows: Vec::new(),
            pdf_rows: Vec::new(),
            percent: Vec::new(),
            note: if trial.view.filters.is_empty() && trial.view.breakdown.is_none() {
                String::new()
            } else {
                format!("Dimensions — {}", crate::web::narrowing_text(&note))
            },
            csv_title: false,
            file_name: "report".into(),
        };
        let both = |sheet: &mut Sheet, name: String, cells: Vec<Money>| {
            sheet.rows.push(
                std::iter::once(name.clone())
                    .chain(cells.iter().map(|m| m.shown(units)))
                    .collect(),
            );
            sheet.pdf_rows.push(
                std::iter::once(name)
                    .chain(cells.iter().map(|m| m.display(units)))
                    .collect(),
            );
        };
        for row in &trial.rows {
            let mut cells = vec![
                row.total.debit_balance,
                row.total.credit_balance,
                row.total.debits,
                row.total.credits,
            ];
            for cell in &row.cells {
                cells.push(cell.debit_balance);
                cells.push(cell.credit_balance);
            }
            both(
                &mut sheet,
                format!("{} · {}", row.account.name, row.account.code),
                cells,
            );
        }
        let (debits, credits) = trial
            .rows
            .iter()
            .fold((Money::ZERO, Money::ZERO), |(d, c), row| {
                (d + row.total.debits, c + row.total.credits)
            });
        let mut totals = vec![trial.total_debit, trial.total_credit, debits, credits];
        for column in &trial.column_totals {
            totals.push(column.debit_balance);
            totals.push(column.credit_balance);
        }
        both(&mut sheet, "Total".into(), totals);
        Ok(sheet)
    }

    /// The comparative profit and loss or balance sheet of the address's
    /// column layout, anchored on the chosen period's end date.
    async fn comparative_sheet(
        &self,
        db: &Db,
        scope: &Scope,
        query: &HashMap<String, String>,
        company: i64,
        display: &DisplayContext,
        anchor: jiff::civil::Date,
    ) -> Result<Sheet, Error> {
        let report = query
            .get("report")
            .and_then(|text| crate::ComparativeKind::parse(text))
            .unwrap_or(crate::ComparativeKind::ProfitAndLoss);
        let layouts = self
            .reports
            .saved_layouts(db, scope, company)
            .await
            .map_err(download_error)?;
        let token = query.get("columns").map(String::as_str).unwrap_or("");
        let layout = crate::comparatives::resolve_layout(&layouts, report, token);
        let request = crate::ComparativeRequest {
            report,
            anchor,
            columns: layout.columns.clone(),
            layout: Some(layout.name.clone()),
        };
        let through = query
            .get("through")
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|n| *n >= 0);
        let statement = self
            .reports
            .comparative(db, scope, company, &request, through)
            .await
            .map_err(download_error)?;
        let (title, header) = match &statement {
            crate::ComparativeStatement::Profit(r) => ("Profit and loss", &r.header),
            crate::ComparativeStatement::Balance(r) => ("Balance sheet", &r.header),
        };
        let mut sheet = Sheet::new(&format!("{title} · {}", layout.name), header, display);
        match statement {
            crate::ComparativeStatement::Profit(r) => {
                sheet.groups(&r.groups, &r.header);
                sheet.line("Net income", &r.net_income, &r.header);
                sheet.ratios(&r.ratios, &r.header);
            }
            crate::ComparativeStatement::Balance(r) => {
                for group in &r.groups {
                    sheet.sections(&group.sections, &r.header);
                    if group.account_type == bilibi_finance_ledger::AccountType::Equity {
                        sheet.line_optional(
                            "Current year earnings",
                            &r.current_year_earnings,
                            &r.header,
                        );
                        sheet.line_optional(
                            "Earlier years' earnings, not yet closed",
                            &r.earlier_years_earnings,
                            &r.header,
                        );
                    }
                    sheet.line(
                        &format!("Total {}", type_label(group.account_type)),
                        &group.totals,
                        &r.header,
                    );
                }
                sheet.line(
                    "Total liabilities and equity",
                    &r.total_liabilities_and_equity,
                    &r.header,
                );
                sheet.ratios(&r.ratios, &r.header);
            }
        }
        Ok(sheet)
    }

    /// The consolidated profit and loss or balance sheet of the address's
    /// group: its member columns, or the layout's group columns.
    #[allow(clippy::too_many_arguments)]
    async fn consolidated_sheet(
        &self,
        db: &Db,
        scope: &Scope,
        query: &HashMap<String, String>,
        company: i64,
        display: &DisplayContext,
        anchor: jiff::civil::Date,
    ) -> Result<Sheet, Error> {
        let group = query
            .get("group")
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|id| *id > 0)
            .ok_or(Error::Invalid)?;
        let report = query
            .get("report")
            .and_then(|text| crate::ComparativeKind::parse(text))
            .unwrap_or(crate::ComparativeKind::ProfitAndLoss);
        let members =
            query.get("members").is_some_and(|v| v == "1") || query.get("columns").is_none();
        let member_from = query.get("member_from").and_then(|s| s.parse().ok());
        let member_to = query.get("member_to").and_then(|s| s.parse().ok());
        let member_window = match (report, member_from, member_to) {
            (crate::ComparativeKind::ProfitAndLoss, Some(from), Some(to)) => {
                Some(crate::Column::Period { from, to })
            }
            (crate::ComparativeKind::BalanceSheet, _, Some(as_of)) => {
                Some(crate::Column::AsOf { as_of })
            }
            _ => None,
        };
        let (columns, layout) = if members {
            (Vec::new(), None)
        } else {
            let layouts = self
                .reports
                .saved_layouts(db, scope, company)
                .await
                .map_err(download_error)?;
            let token = query.get("columns").map(String::as_str).unwrap_or("");
            if crate::comparatives::is_layout(&layouts, report, token) {
                let layout = crate::comparatives::resolve_layout(&layouts, report, token);
                (layout.columns.clone(), Some(layout.name.clone()))
            } else {
                (Vec::new(), None)
            }
        };
        let request = crate::ConsolidatedRequest {
            group_id: group,
            company_id: company,
            report,
            anchor,
            columns,
            layout,
            member_window,
        };
        let statement = self
            .reports
            .consolidated(db, scope, &request)
            .await
            .map_err(download_error)?;
        let note = match &statement {
            crate::ComparativeStatement::Profit(report) => report.header.consolidation.as_ref(),
            crate::ComparativeStatement::Balance(report) => report.header.consolidation.as_ref(),
        };
        let title = match note {
            Some(note) => match note.member_window {
                Some(crate::Column::Period { from, to }) => format!(
                    "{} · Members · {} to {}",
                    note.group_name,
                    bilibi_finance_ledger::dates::display(from),
                    bilibi_finance_ledger::dates::display(to)
                ),
                Some(crate::Column::AsOf { as_of }) => format!(
                    "{} · Members · As of {}",
                    note.group_name,
                    bilibi_finance_ledger::dates::display(as_of)
                ),
                _ => format!(
                    "{} · {}",
                    note.group_name,
                    note.layout.as_deref().unwrap_or("Group total")
                ),
            },
            None => "Group".to_owned(),
        };
        let mut sheet = statement_sheet(&title, statement, display);
        sheet.csv_title = true;
        sheet.file_name = slug(&sheet.title);
        Ok(sheet)
    }

    async fn sheet(
        &self,
        db: &Db,
        scope: &Scope,
        query: &HashMap<String, String>,
    ) -> Result<Sheet, Error> {
        let company = scope.current_company().ok_or(Error::NotFound)?.get();
        let display = {
            let client = db.get().await?;
            DisplayContext {
                locale: self.locales.resolve(&**client, scope, None).await?.locale,
                ..DisplayContext::anonymous()
            }
        };
        let parse_date = |name: &str| {
            query
                .get(name)
                .and_then(|s| s.parse().ok())
                .ok_or(Error::Invalid)
        };
        if query
            .get("view")
            .is_some_and(|view| view == "trial-balance")
        {
            return self
                .trial_balance_sheet(db, scope, query, company, &display)
                .await;
        }
        let period = Period {
            from: parse_date("from")?,
            to: parse_date("to")?,
        };
        let through = query
            .get("through")
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|n| *n >= 0);
        let comparison = match query.get("compare").map(String::as_str) {
            Some("none") => None,
            Some("previous") => Some(crate::previous_period(period).map_err(|_| Error::Invalid)?),
            _ => Some(crate::previous_year(period).map_err(|_| Error::Invalid)?),
        };
        let periods: Vec<_> = std::iter::once(period).chain(comparison).collect();
        let dates: Vec<_> = periods.iter().map(|p| p.to).collect();
        let view = query.get("view").map(String::as_str).unwrap_or("overview");
        if view == "comparatives" {
            return self
                .comparative_sheet(db, scope, query, company, &display, period.to)
                .await;
        }
        if view == "consolidated" {
            return self
                .consolidated_sheet(db, scope, query, company, &display, period.to)
                .await;
        }
        match view {
            "profit-and-loss" => {
                let dims = bilibi_finance_ledger::DimensionControls::from_query(query);
                let r = if dims.is_active() {
                    let view = dims.view();
                    // A breakdown is one period; its columns are the values.
                    let shown = if view.breakdown.is_some() {
                        &periods[..1]
                    } else {
                        &periods[..]
                    };
                    self.reports
                        .profit_and_loss_by_dimension(db, scope, company, shown, through, &view)
                        .await
                        .map_err(download_error)?
                } else {
                    self.reports
                        .profit_and_loss(db, scope, company, &periods, through)
                        .await
                        .map_err(|_| Error::Forbidden)?
                };
                let mut s = Sheet::new("Profit and loss", &r.header, &display);
                s.groups(&r.groups, &r.header);
                s.line("Net income", &r.net_income, &r.header);
                Ok(s)
            }
            "balance-sheet" => {
                let r = self
                    .reports
                    .balance_sheet(db, scope, company, &dates, through)
                    .await
                    .map_err(|_| Error::Forbidden)?;
                let mut s = Sheet::new("Balance sheet", &r.header, &display);
                for group in &r.groups {
                    s.sections(&group.sections, &r.header);
                    if group.account_type == bilibi_finance_ledger::AccountType::Equity {
                        s.line_optional(
                            "Current year earnings",
                            &r.current_year_earnings,
                            &r.header,
                        );
                        s.line_optional(
                            "Earlier years' earnings, not yet closed",
                            &r.earlier_years_earnings,
                            &r.header,
                        );
                        if r.current_year_earnings.iter().any(Option::is_none) {
                            let unassigned: Vec<_> = r
                                .earnings
                                .iter()
                                .zip(&r.current_year_earnings)
                                .map(|(total, current)| current.is_none().then_some(*total))
                                .collect();
                            s.line_optional(
                                "Unclosed earnings (financial year not defined)",
                                &unassigned,
                                &r.header,
                            );
                        }
                    }
                    s.line(
                        &format!("Total {}", type_label(group.account_type)),
                        &group.totals,
                        &r.header,
                    );
                }
                s.line(
                    "Total liabilities and equity",
                    &r.total_liabilities_and_equity,
                    &r.header,
                );
                Ok(s)
            }
            "cash-position" => {
                let r = self
                    .reports
                    .cash_position(db, scope, company, &dates, through)
                    .await
                    .map_err(|_| Error::Forbidden)?;
                let mut s = Sheet::new("Cash position", &r.header, &display);
                s.sections(&r.sections, &r.header);
                s.line("Total cash", &r.totals, &r.header);
                Ok(s)
            }
            "cash-flow" => {
                let r = self
                    .reports
                    .cash_flow(db, scope, company, &periods, through)
                    .await
                    .map_err(|_| Error::Forbidden)?;
                let mut s = Sheet::new("Statement of cash flows", &r.header, &display);
                s.heading("Operating activities", &r.header);
                s.line("Profit or loss", &r.profit_or_loss, &r.header);
                if !r.non_cash_adjustments.is_empty() {
                    s.heading("Non-cash adjustments", &r.header);
                    for row in &r.non_cash_adjustments {
                        s.line(
                            &format!("{} · {}", row.name, row.code),
                            &row.amounts,
                            &r.header,
                        );
                    }
                    s.line(
                        "Total non-cash adjustments",
                        &r.non_cash_adjustments_totals,
                        &r.header,
                    );
                }
                if !r.working_capital_changes.is_empty() {
                    s.heading("Changes in working capital", &r.header);
                    for row in &r.working_capital_changes {
                        s.line(
                            &format!("{} · {}", row.name, row.code),
                            &row.amounts,
                            &r.header,
                        );
                    }
                    s.line(
                        "Total working capital changes",
                        &r.working_capital_totals,
                        &r.header,
                    );
                }
                s.line(
                    "Net cash from operating activities",
                    &r.operating_totals,
                    &r.header,
                );
                s.heading("Investing activities", &r.header);
                for row in &r.investing_activities {
                    s.line(&cash_flow_row_label(row), &row.amounts, &r.header);
                }
                s.line(
                    "Net cash from investing activities",
                    &r.investing_totals,
                    &r.header,
                );
                s.heading("Financing activities", &r.header);
                for row in &r.financing_activities {
                    s.line(&cash_flow_row_label(row), &row.amounts, &r.header);
                }
                s.line(
                    "Net cash from financing activities",
                    &r.financing_totals,
                    &r.header,
                );
                s.heading("Cash reconciliation", &r.header);
                s.line(
                    "Net change in cash and cash equivalents",
                    &r.net_change_in_cash,
                    &r.header,
                );
                s.line(
                    "Opening cash and cash equivalents",
                    &r.opening_cash,
                    &r.header,
                );
                s.line(
                    "Closing cash and cash equivalents",
                    &r.closing_cash,
                    &r.header,
                );
                if r.unexplained_difference.iter().any(|m| !m.is_zero()) {
                    s.line(
                        "Unexplained difference",
                        &r.unexplained_difference,
                        &r.header,
                    );
                    for diff in &r.unexplained_accounts {
                        s.line(
                            &format!("{} · {} ({})", diff.name, diff.code, diff.reason),
                            &diff.amounts,
                            &r.header,
                        );
                    }
                }
                if !r.ambiguous_entries.is_empty() {
                    s.heading("Ambiguous compound entries", &r.header);
                    for entry in &r.ambiguous_entries {
                        s.line(
                            &format!(
                                "Entry #{} — {}: {}",
                                entry.entry_number, entry.description, entry.reason
                            ),
                            &entry.amounts,
                            &r.header,
                        );
                    }
                }
                Ok(s)
            }
            "changes-in-equity" => {
                let r = self
                    .reports
                    .changes_in_equity(db, scope, company, &periods, through)
                    .await
                    .map_err(|_| Error::Forbidden)?;
                let mut s = Sheet::new("Statement of changes in equity", &r.header, &display);
                s.heading("Opening equity", &r.header);
                for acct in &r.accounts {
                    s.line(
                        &format!("{} · {}", acct.name, acct.code),
                        &acct.opening_balances,
                        &r.header,
                    );
                }
                s.line(
                    "Unclosed earnings (opening)",
                    &r.opening_unclosed_earnings,
                    &r.header,
                );
                s.line("Total opening equity", &r.opening_total_equity, &r.header);
                s.line(
                    "Profit or loss for the period",
                    &r.profit_or_loss,
                    &r.header,
                );
                if r.closing_entry_transfers.iter().any(|m| !m.is_zero()) {
                    s.heading("Year-end closing transfers", &r.header);
                    for acct in &r.accounts {
                        if acct.closing_entry_transfers.iter().any(|m| !m.is_zero()) {
                            s.line(
                                &format!("{} · {}", acct.name, acct.code),
                                &acct.closing_entry_transfers,
                                &r.header,
                            );
                        }
                    }
                    let unclosed_transfer: Vec<_> = r
                        .closing_entry_transfers
                        .iter()
                        .map(|m| Money::ZERO - *m)
                        .collect();
                    s.line(
                        "Transfer from unclosed earnings",
                        &unclosed_transfer,
                        &r.header,
                    );
                }
                s.heading("Other movements in equity", &r.header);
                for acct in &r.accounts {
                    if acct.other_movements.iter().any(|m| !m.is_zero()) {
                        s.line(
                            &format!("{} · {}", acct.name, acct.code),
                            &acct.other_movements,
                            &r.header,
                        );
                    }
                }
                s.line("Total other movements", &r.total_other_movements, &r.header);
                s.heading("Closing equity", &r.header);
                for acct in &r.accounts {
                    s.line(
                        &format!("{} · {}", acct.name, acct.code),
                        &acct.closing_balances,
                        &r.header,
                    );
                }
                s.line(
                    "Unclosed earnings (closing)",
                    &r.closing_unclosed_earnings,
                    &r.header,
                );
                s.line("Total closing equity", &r.closing_total_equity, &r.header);
                Ok(s)
            }
            "overview" => {
                let previous =
                    comparison.unwrap_or(crate::previous_year(period).map_err(|_| Error::Invalid)?);
                let r = self
                    .reports
                    .overview_compared(db, scope, company, period, previous, through)
                    .await
                    .map_err(|_| Error::Forbidden)?;
                let mut s = Sheet::new("Overview", &r.header, &display);
                s.headers.push("Change".into());
                for (name, values) in [
                    ("Income", &r.income),
                    ("Expenses", &r.expense),
                    ("Net income", &r.net_income),
                    ("Assets", &r.assets),
                    ("Liabilities", &r.liabilities),
                    ("Equity", &r.equity),
                    ("Cash", &r.cash),
                ] {
                    s.line(name, values, &r.header);
                    if let Some(row) = s.rows.last_mut() {
                        row.push((values[0] - values[1]).shown(r.header.minor_units));
                    }
                    if let Some(row) = s.pdf_rows.last_mut() {
                        row.push((values[0] - values[1]).display(r.header.minor_units));
                    }
                }
                Ok(s)
            }
            _ => Err(Error::NotFound),
        }
    }
}
impl Downloads {
    /// The import's headings for one fiscal year: `account`, then each month.
    async fn budget_template(
        &self,
        db: &mut Db,
        scope: &Scope,
        path: &HashMap<String, String>,
    ) -> Result<FileBody, Error> {
        let year = bilibi_ui::params::positive_id(path.get("fiscal_year_id").map(String::as_str))
            .ok_or(Error::NotFound)?;
        let company = scope.current_company().ok_or(Error::NotFound)?;
        let book = self
            .reports
            .budget_book(db, scope, company.get(), year)
            .await
            .map_err(download_error)?;
        let mut headings = vec!["account".to_owned()];
        headings.extend(
            book.months
                .iter()
                .map(|month| month.from.strftime("%Y-%m").to_string()),
        );
        Ok(FileBody::attachment(
            format!("{}\r\n", headings.join(",")).into_bytes(),
            "text/csv",
            "budget-template.csv",
        ))
    }
}
impl Download<Scope, Error> for Downloads {
    fn serve<'a>(&'a self, request: DownloadRequest<'a, Scope>) -> DownloadFuture<'a, Error> {
        Box::pin(async move {
            if request.operation == "budget-template" {
                return self
                    .budget_template(request.db, request.scope, request.path)
                    .await;
            }
            let sheet = self.sheet(request.db, request.scope, request.query).await?;
            match request.query.get("format").map(String::as_str) {
                Some("csv") => Ok(FileBody::attachment(
                    sheet.csv(),
                    "text/csv",
                    &format!("{}.csv", sheet.file_name),
                )),
                Some("pdf" | "save") => {
                    let html = sheet.render().map_err(|_| Error::Internal)?;
                    let owner = Printable { html };
                    let company = request.scope.current_company().ok_or(Error::NotFound)?;
                    let owned = self
                        .reports
                        .artifacts
                        .for_owner(request.scope, company, &owner);
                    let artifact = Box::pin(owned.render_inline(
                        request.db,
                        Reference {
                            subject: "report".into(),
                            kind: "management-report".into(),
                        },
                        &serde_json::json!({}),
                    ))
                    .await
                    .map_err(|_| Error::Internal)?;
                    let file = Box::pin(owned.read(request.db, &artifact.id))
                        .await
                        .map_err(|_| Error::Internal)?;
                    if request
                        .query
                        .get("format")
                        .is_some_and(|format| format == "save")
                    {
                        Ok(FileBody::attachment(
                            file.bytes,
                            "application/pdf",
                            &format!("{}.pdf", sheet.file_name),
                        ))
                    } else {
                        Ok(FileBody::inline(
                            file.bytes,
                            "application/pdf",
                            &format!("{}.pdf", sheet.file_name),
                        ))
                    }
                }
                _ => Err(Error::NotFound),
            }
        })
    }
}
