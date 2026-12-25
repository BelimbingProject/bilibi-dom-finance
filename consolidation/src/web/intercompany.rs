//! The Intercompany check page of one consolidation group: for a month, each
//! company pair's two sides on the elimination accounts, their difference,
//! and the lines no pair could be built from. It reads through the shared
//! operation contract and offers a CSV download of the same table.
use super::{render, Pages};
use crate::{ConsolidationError, MANAGE};
use bilibi_database::{Db, Error};
use bilibi_module_registry::contributions::{
    Access, CompanyScope, Download, Method, Route, DOWNLOADS, ROUTES,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    download::{DownloadFuture, DownloadRequest, FileBody},
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    ActionLink, Button, Card, Cell, EmptyState, Field, FlexRow, FlexTable, Form, Header, Html,
    InputKind, ListColumns, PageVariant, TableEmpty,
};
use serde_json::{json, Value};
use std::sync::Arc;

const CHECK: &str = "finance.consolidation.intercompany.check";

inventory::submit! { Contribution::new(ROUTES, "finance/consolidation.intercompany", Provenance { module: crate::MODULE, source: file!(), line: line!() }, &Route {
    company_scope: CompanyScope::Tenant,
    method: Method::Get, path: "/finance/consolidation/{id}/intercompany", service: super::PAGES,
    operation: "intercompany",
    access: Access::Capability(crate::VIEW), framed: true,
}) }

inventory::submit! { Contribution::new(DOWNLOADS, "finance/consolidation.intercompany.csv", Provenance { module: crate::MODULE, source: file!(), line: line!() }, &Download {
    path: "/finance/consolidation/{id}/intercompany.csv", service: "finance/consolidation.intercompany-downloads",
    operation: "intercompany", access: Access::Capability(crate::VIEW),
}) }

/// The CSV download of the check: the same table the page shows.
pub(crate) struct Downloads {
    pub contracts: Arc<bilibi_agent_api::page::PageContracts>,
}

impl bilibi_ui::download::Download<Scope, Error> for Downloads {
    fn serve<'a>(&'a self, request: DownloadRequest<'a, Scope>) -> DownloadFuture<'a, Error> {
        Box::pin(async move {
            let group_id = request
                .path
                .get("id")
                .and_then(|id| id.parse::<i64>().ok())
                .filter(|id| *id > 0)
                .ok_or(Error::NotFound)?;
            let period = match request
                .query
                .get("period")
                .filter(|period| crate::elimination_types::parse_period(period).is_some())
            {
                Some(period) => period.clone(),
                None => current_period(request.db, request.scope).await?,
            };
            let result = self
                .contracts
                .read(
                    request.db,
                    request.scope,
                    CHECK,
                    &json!({"group_id": group_id, "period": period}),
                )
                .await
                .map_err(|error| match error {
                    bilibi_agent_api::Error::NotFound => Error::NotFound,
                    bilibi_agent_api::Error::InvalidInput(fields)
                        if fields.iter().any(|(field, _)| field == "group_id") =>
                    {
                        Error::NotFound
                    }
                    _ => Error::Internal,
                })?;
            let check = &result["result"]["check"];
            Ok(FileBody::attachment(
                csv(check).into_bytes(),
                "text/csv",
                &format!("intercompany-{period}.csv"),
            ))
        })
    }
}

/// This month where the person's company is.
async fn current_period(db: &Db, scope: &Scope) -> Result<String, Error> {
    let client = db.get().await?;
    let today = bilibi_datetime::company_today(&**client, scope, scope.current_company()).await?;
    Ok(format!("{:04}-{:02}", today.year(), today.month()))
}

fn text_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn id_of(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn escaped(cell: &str) -> String {
    if cell.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", cell.replace('"', "\"\""))
    } else {
        cell.to_owned()
    }
}

/// The check as CSV: one row per pair, then the unassigned lines.
fn csv(check: &Value) -> String {
    let mut out = String::from(
        "Row,Template,Kind,First company,First side,First amount,Second company,Second side,Second amount,Difference,Matched\n",
    );
    let mut line = |cells: &[&str]| {
        out.push_str(
            &cells
                .iter()
                .map(|cell| escaped(cell))
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push('\n');
    };
    for pair in check["pairs"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
        line(&[
            "Pair",
            &text_of(pair, "template_name"),
            &text_of(pair, "kind_label"),
            &text_of(pair, "first_company_name"),
            &text_of(pair, "first_role"),
            &text_of(pair, "first_amount"),
            &text_of(pair, "second_company_name"),
            &text_of(pair, "second_role"),
            &text_of(pair, "second_amount"),
            &text_of(pair, "difference"),
            if pair["matched"].as_bool().unwrap_or(false) {
                "yes"
            } else {
                "no"
            },
        ]);
    }
    for item in check["unassigned"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        line(&[
            "Unassigned",
            &text_of(item, "template_name"),
            "Line with no readable counterpart",
            item["counterpart_company_name"]
                .as_str()
                .unwrap_or("Unassigned"),
            &format!(
                "{} {}",
                text_of(item, "account_code"),
                text_of(item, "side")
            ),
            &text_of(item, "amount"),
            "",
            "",
            "",
            "",
            "",
        ]);
    }
    out
}

#[derive(Clone)]
pub(crate) struct Screen {
    pages: Pages,
    group_id: i64,
    /// `YYYY-MM`; empty until the first load picks this month.
    period: String,
    check: Option<Value>,
    can_manage: bool,
    alert: String,
}

impl Screen {
    pub(crate) fn new(pages: Pages, group_id: i64, period: Option<String>) -> Self {
        Self {
            pages,
            group_id,
            period: period
                .filter(|period| crate::elimination_types::parse_period(period).is_some())
                .unwrap_or_default(),
            check: None,
            can_manage: false,
            alert: String::new(),
        }
    }

    async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<(), ConsolidationError> {
        if self.period.is_empty() {
            self.period = current_period(db, scope).await?;
        }
        self.check = match self
            .pages
            .read(
                db,
                scope,
                CHECK,
                json!({"group_id": self.group_id, "period": self.period}),
            )
            .await
        {
            Ok(result) => result.get("check").cloned(),
            Err(ConsolidationError::NotFound) => None,
            Err(ConsolidationError::Invalid(fields))
                if fields.iter().any(|error| error.field == "group_id") =>
            {
                None
            }
            Err(error) => return Err(error),
        };
        self.can_manage = self.pages.can(db, scope, MANAGE).await?;
        Ok(())
    }

    fn on_event(&mut self, payload: &Value) {
        self.alert.clear();
        match payload.get("type").and_then(Value::as_str) {
            Some("filter") => {
                if let Some(period) = payload
                    .get("filters[period]")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|period| !period.is_empty())
                {
                    if crate::elimination_types::parse_period(period).is_some() {
                        self.period = period.to_owned();
                    } else {
                        self.alert = "Choose the month, like 2026-11.".into();
                    }
                }
            }
            Some("clear_filter") => self.period.clear(),
            _ => {}
        }
    }

    fn page(&self) -> Result<Html, Error> {
        let check = self.check.as_ref();
        let group = check
            .map(|check| text_of(check, "group_name"))
            .unwrap_or_else(|| "Consolidation group".into());
        let month = check
            .map(|check| text_of(check, "period_text"))
            .unwrap_or_else(|| self.period.clone());
        let subtitle = format!("Company pairs and their differences · {group} · {month}");
        let mut back = Html::EMPTY;
        back.push(&render(bilibi_ui::BackLink {
            href: &format!("/finance/consolidation/{}/eliminations", self.group_id),
            id: "intercompany-back",
            title: "Back to Eliminations",
            ..bilibi_ui::BackLink::default()
        })?);
        let mut actions = Html::EMPTY;
        if check.is_some() {
            actions.push(&render(ActionLink {
                id: "intercompany-export",
                href: &format!(
                    "/finance/consolidation/{}/intercompany.csv?period={}",
                    self.group_id, self.period
                ),
                body: Html::text("Download CSV"),
                ..ActionLink::default()
            })?);
        }
        let mut body = render(Header {
            title: Html::text("Intercompany check"),
            subtitle: &subtitle,
            title_actions: back,
            actions,
        })?;
        body.push(&self.filter_form()?);
        if !self.alert.is_empty() {
            body.push(&super::alert_html("intercompany-alert", &self.alert)?);
        }
        let Some(check) = check else {
            body.push(&render(
                EmptyState::missing(
                    "No adjustment book yet.",
                    "The intercompany check reads the group's elimination entries. Open the adjustment book first.",
                )
                .id("intercompany-empty")
                .action(render(ActionLink {
                    id: "intercompany-open-book",
                    href: &format!("/finance/consolidation/{}/eliminations", self.group_id),
                    body: Html::text("Go to Eliminations"),
                    ..ActionLink::default()
                })?),
            )?);
            return Ok(body);
        };
        body.push(&self.summary_card(check)?);
        body.push(&self.pairs_card(check)?);
        if !check["unassigned"]
            .as_array()
            .map(Vec::is_empty)
            .unwrap_or(true)
        {
            body.push(&self.unassigned_card(check)?);
        }
        Ok(body)
    }

    fn filter_form(&self) -> Result<Html, Error> {
        let fields = render(
            Field::in_form("filters", "period")
                .kind(InputKind::Month)
                .label("Month")
                .value(&self.period),
        )?;
        let actions = render(Button {
            id: "intercompany-filter-clear",
            button_type: "button",
            event: "clear_filter",
            body: Html::text("This month"),
            ..Button::default()
        })?;
        render(Form {
            id: "intercompany-filter",
            class: "mt-4",
            event: "filter",
            change: true,
            body: fields,
            actions,
        })
    }

    fn summary_card(&self, check: &Value) -> Result<Html, Error> {
        let matched = check["matched_count"].as_u64().unwrap_or(0);
        let differences = check["difference_count"].as_u64().unwrap_or(0);
        let currency = text_of(check, "currency_code");
        let mut body = Html::text(&format!(
            "{matched} pair {} {}, {differences} {} a difference. Amounts are in {currency}.",
            if matched == 1 { "row" } else { "rows" },
            if matched == 1 { "agrees" } else { "agree" },
            if differences == 1 {
                "row has"
            } else {
                "rows have"
            },
        ));
        let other = check["other_lines"].as_u64().unwrap_or(0);
        if other > 0 {
            body.push(&Html::text(&format!(
                " {other} {} on accounts outside the four pair kinds (equity, investment, tax, or a line not set to a pair role), net {}.",
                if other == 1 { "line is" } else { "lines are" },
                text_of(check, "other_display"),
            )));
        }
        render(Card {
            id: "intercompany-summary",
            title: &text_of(check, "period_text"),
            body,
            ..Card::default()
        })
    }

    fn pairs_card(&self, check: &Value) -> Result<Html, Error> {
        let columns = ListColumns::mount(
            "intercompany-pairs",
            vec![
                bilibi_ui::BuiltinColumn::new("template", "Template"),
                bilibi_ui::BuiltinColumn::new("pair", "Company pair"),
                bilibi_ui::BuiltinColumn::new("kind", "Check"),
                bilibi_ui::BuiltinColumn::new("first", "First side"),
                bilibi_ui::BuiltinColumn::new("second", "Second side"),
                bilibi_ui::BuiltinColumn::new("difference", "Difference"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let rows: Vec<FlexRow> = check["pairs"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[])
            .iter()
            .map(|pair| self.pair_row(pair))
            .collect::<Result<_, _>>()?;
        let mut table = FlexTable::new("intercompany-pairs", columns.flex_columns(), rows)
            .phone_columns(&["pair", "difference", "kind"]);
        table.caption = "Company pairs";
        table.framed = false;
        table.actions = true;
        table.empty = Some(TableEmpty::Content(Html::text(
            "No company pair on the elimination accounts this month.",
        )));
        render(Card {
            id: "intercompany-pairs-card",
            title: "Company pairs",
            body: render(table)?,
            ..Card::default()
        })
    }

    fn pair_row(&self, pair: &Value) -> Result<FlexRow, Error> {
        let first = text_of(pair, "first_company_name");
        let second = text_of(pair, "second_company_name");
        let mut row = FlexRow::new(format!(
            "{}-{}-{}-{}",
            id_of(pair, "template_id"),
            id_of(pair, "first_company_id"),
            id_of(pair, "second_company_id"),
            text_of(pair, "kind")
        ))
        .cell("template", Cell::text(text_of(pair, "template_name")))
        .cell(
            "pair",
            Cell::text(
                if id_of(pair, "first_company_id") != 0
                    && id_of(pair, "first_company_id") == id_of(pair, "second_company_id")
                {
                    format!("{first} against itself")
                } else {
                    format!("{first} ↔ {second}")
                },
            ),
        )
        .cell("kind", Cell::text(text_of(pair, "kind_label")))
        .cell(
            "first",
            Cell::text(format!(
                "{} {}: {}",
                first,
                text_of(pair, "first_role").to_lowercase(),
                text_of(pair, "first_display")
            )),
        )
        .cell(
            "second",
            Cell::text(format!(
                "{} {}: {}",
                second,
                text_of(pair, "second_role").to_lowercase(),
                text_of(pair, "second_display")
            )),
        )
        .cell(
            "difference",
            Cell::text(text_of(pair, "difference_display")),
        );
        row.slots.insert(
            "difference".into(),
            bilibi_ui::status_badge(
                if pair["matched"].as_bool().unwrap_or(false) {
                    bilibi_ui::BadgeKind::Success
                } else {
                    bilibi_ui::BadgeKind::Warning
                },
                &text_of(pair, "difference_display"),
            ),
        );
        let template = id_of(pair, "template_id");
        if self.can_manage && template > 0 {
            row.actions = render(ActionLink {
                id: &format!(
                    "intercompany-prepare-{}-{}-{}-{}",
                    template,
                    id_of(pair, "first_company_id"),
                    id_of(pair, "second_company_id"),
                    text_of(pair, "kind")
                ),
                href: &format!(
                    "/finance/consolidation/{}/eliminations?prepare={template}&period={}",
                    self.group_id, self.period
                ),
                body: Html::text("Prepare"),
                ..ActionLink::default()
            })?;
        }
        Ok(row)
    }

    fn unassigned_card(&self, check: &Value) -> Result<Html, Error> {
        let columns = ListColumns::mount(
            "intercompany-unassigned",
            vec![
                bilibi_ui::BuiltinColumn::new("entry", "Entry"),
                bilibi_ui::BuiltinColumn::new("account", "Account"),
                bilibi_ui::BuiltinColumn::new("counterpart", "Counterpart"),
                bilibi_ui::BuiltinColumn::new("amount", "Amount"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let rows: Vec<FlexRow> = check["unassigned"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[])
            .iter()
            .map(|line| {
                let entry = id_of(line, "entry_id");
                let mut row = FlexRow::new(entry.to_string())
                    .cell(
                        "entry",
                        Cell::text(format!(
                            "#{entry} · {} · {}",
                            text_of(line, "description"),
                            text_of(line, "template_name")
                        )),
                    )
                    .cell(
                        "account",
                        Cell::text(format!(
                            "{} {}",
                            text_of(line, "account_code"),
                            text_of(line, "side")
                        )),
                    )
                    .cell(
                        "counterpart",
                        Cell::text(
                            line["counterpart_company_name"]
                                .as_str()
                                .unwrap_or("Unassigned")
                                .to_owned(),
                        ),
                    )
                    .cell("amount", Cell::text(text_of(line, "amount_display")));
                row.slots.insert(
                    "counterpart".into(),
                    bilibi_ui::status_badge(bilibi_ui::BadgeKind::Warning, "Unassigned"),
                );
                Ok(row)
            })
            .collect::<Result<_, Error>>()?;
        let mut table = FlexTable::new("intercompany-unassigned", columns.flex_columns(), rows)
            .phone_columns(&["entry", "counterpart", "amount"]);
        table.caption = "Unassigned lines";
        table.framed = false;
        render(Card {
            id: "intercompany-unassigned-card",
            title: "Unassigned lines",
            body: render(table)?,
            ..Card::default()
        })
    }
}

impl LiveState<Scope, Error> for Screen {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let scope = request.scope;
            let mut acted = false;
            if let LiveInput::Event(payload) = request.input {
                self.on_event(payload);
                acted = true;
            }
            if let Err(error) = self.load(request.db, scope).await {
                self.alert = match error {
                    ConsolidationError::Unauthorized => bilibi_ui::forbidden("do that"),
                    _ => "Nothing was changed. Reload the page and try again.".into(),
                };
            }
            let notice = (acted && !self.alert.is_empty())
                .then(|| (bilibi_ui::StatusKind::Error, self.alert.clone()));
            Ok(LiveBody {
                html: render(bilibi_ui::Page {
                    id: "intercompany",
                    variant: PageVariant::Detail,
                    body: self.page()?,
                    ..bilibi_ui::Page::default()
                })?
                .to_string(),
                notice,
                ..LiveBody::default()
            })
        })
    }
}
