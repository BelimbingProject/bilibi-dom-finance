//! Ratios tab of `/finance/reports/sections`: the company's ratio rows and
//! dated share counts, edited as formulas over account ranges or statement
//! lines. Every change goes through the shared operation contracts.
use super::{company, render};
use crate::ratios::{self, RatioFormat, RatioReport};
use bilibi_agent_api::page::Call;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Alert, Button, ButtonVariant, Card, Choice, EmptyState, Field, Form, Html, InputKind,
    SectionHeading, StatusKind,
};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) struct View {
    rows: Vec<Value>,
    keys: Vec<usize>,
    next_key: usize,
    shares: Vec<Value>,
    share_keys: Vec<usize>,
    next_share: usize,
    starting: Vec<Value>,
    errors: HashMap<String, Vec<String>>,
}

impl View {
    pub(super) fn empty() -> Self {
        Self {
            rows: Vec::new(),
            keys: Vec::new(),
            next_key: 0,
            shares: Vec::new(),
            share_keys: Vec::new(),
            next_share: 0,
            starting: Vec::new(),
            errors: HashMap::new(),
        }
    }

    pub(super) async fn load(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &super::Pages,
        scope: &Scope,
    ) -> Result<()> {
        let answer = pages
            .contracts
            .read(
                db,
                scope,
                "finance.reports.ratios.get",
                &json!({"company_id": company(scope)?}),
            )
            .await
            .map_err(|_| Error::Internal)?;
        let result = &answer["result"];
        self.rows = result["ratios"].as_array().cloned().unwrap_or_default();
        self.shares = result["share_counts"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        self.starting = result["starting_set"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        self.keys = (0..self.rows.len()).collect();
        self.next_key = self.rows.len();
        self.share_keys = (0..self.shares.len()).collect();
        self.next_share = self.shares.len();
        Ok(())
    }

    fn capture(&mut self, payload: &Value) {
        let values: HashMap<&str, &str> = payload
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(key, value)| Some((key.as_str(), value.as_str()?)))
            .collect();
        for (index, row) in self.rows.iter_mut().enumerate() {
            for key in ["name", "report", "format", "numerator", "denominator"] {
                if let Some(value) = values.get(format!("ratios[{key}_{index}]").as_str()) {
                    row[key] = json!(value);
                }
            }
        }
        for (index, share) in self.shares.iter_mut().enumerate() {
            for key in ["from", "shares"] {
                if let Some(value) = values.get(format!("shares[{key}_{index}]").as_str()) {
                    share[key] = json!(value);
                }
            }
        }
    }

    fn add_row(&mut self) {
        if self.rows.len() >= ratios::MAX_ROWS {
            return;
        }
        self.rows.push(json!({
            "name": "",
            "report": "profit_and_loss",
            "format": "percent",
            "numerator": "",
            "denominator": "",
        }));
        self.keys.push(self.next_key);
        self.next_key += 1;
    }

    fn add_share(&mut self) {
        if self.shares.len() >= ratios::MAX_SHARE_COUNTS {
            return;
        }
        self.shares.push(json!({"from": "", "shares": ""}));
        self.share_keys.push(self.next_share);
        self.next_share += 1;
    }

    /// Fills in the shipped starting set, keeping rows the company already has.
    fn apply_starting(&mut self) {
        let kept: std::collections::HashSet<String> = self
            .rows
            .iter()
            .filter_map(|row| row["name"].as_str().map(|name| name.trim().to_lowercase()))
            .collect();
        for row in &self.starting {
            let name = row["name"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            if !kept.contains(&name) && self.rows.len() < ratios::MAX_ROWS {
                self.rows.push(row.clone());
                self.keys.push(self.next_key);
                self.next_key += 1;
            }
        }
    }

    pub(super) async fn handle(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &super::Pages,
        scope: &Scope,
        credential: &str,
        event: &str,
        value: &Value,
    ) -> Result<Option<(StatusKind, String)>> {
        match event {
            "ratio_change" | "share_change" => {
                self.capture(value);
                self.errors.clear();
                Ok(None)
            }
            "ratio_add" => {
                self.add_row();
                Ok(None)
            }
            "ratio_starting" => {
                self.apply_starting();
                Ok(None)
            }
            "ratio_remove" => {
                if let Some(index) = value["index"]
                    .as_str()
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|i| *i < self.rows.len())
                {
                    self.rows.remove(index);
                    self.keys.remove(index);
                }
                Ok(None)
            }
            "share_add" => {
                self.add_share();
                Ok(None)
            }
            "share_remove" => {
                if let Some(index) = value["index"]
                    .as_str()
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|i| *i < self.shares.len())
                {
                    self.shares.remove(index);
                    self.share_keys.remove(index);
                }
                Ok(None)
            }
            "save_ratios" => {
                let call = Call {
                    scope,
                    credential,
                    service: "finance/reports.section-pages",
                    event: "save_ratios",
                    contract: "finance.reports.ratios.set",
                };
                self.save(
                    db,
                    pages,
                    &call,
                    json!({"company_id": company(scope)?, "ratios": self.rows}),
                    "ratios",
                    "Ratio rows saved.",
                )
                .await
            }
            "save_share_counts" => {
                let call = Call {
                    scope,
                    credential,
                    service: "finance/reports.section-pages",
                    event: "save_share_counts",
                    contract: "finance.reports.share_counts.set",
                };
                self.save(
                    db,
                    pages,
                    &call,
                    json!({"company_id": company(scope)?, "share_counts": self.shares}),
                    "share_counts",
                    "Share counts saved.",
                )
                .await
            }
            _ => Ok(None),
        }
    }

    async fn save(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &super::Pages,
        call: &Call<'_>,
        input: Value,
        field: &str,
        saved: &str,
    ) -> Result<Option<(StatusKind, String)>> {
        match pages.contracts.submit(db, call, input).await {
            Ok(_) => {
                let mut stored = Self::empty();
                stored.load(db, pages, call.scope).await?;
                if field == "ratios" {
                    self.rows = stored.rows;
                    self.keys = stored.keys;
                    self.next_key = stored.next_key;
                } else {
                    self.shares = stored.shares;
                    self.share_keys = stored.share_keys;
                    self.next_share = stored.next_share;
                }
                self.errors.clear();
                Ok(Some((StatusKind::Success, saved.into())))
            }
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                let text = fields
                    .values()
                    .flatten()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ");
                self.errors = fields.into_iter().collect();
                Ok(Some((
                    StatusKind::Error,
                    if text.is_empty() {
                        "Nothing was saved. Check the rows and try again.".into()
                    } else {
                        text
                    },
                )))
            }
            Err(bilibi_agent_api::Error::Forbidden) => Ok(Some((
                StatusKind::Error,
                "You do not have permission to do that.".into(),
            ))),
            Err(_) => {
                self.errors.insert(
                    field.into(),
                    vec!["Nothing was changed. Reload the page and try again.".into()],
                );
                Ok(Some((
                    StatusKind::Error,
                    "Nothing was changed. Reload the page and try again.".into(),
                )))
            }
        }
    }

    pub(super) fn render(&self) -> Result<Html> {
        let mut content = render(SectionHeading {
            id: "report-ratios-heading",
            title: "Ratio rows",
            ..SectionHeading::default()
        })?;
        content.push(&render(Alert {
            kind: StatusKind::Info,
            class: "mb-4",
            body: Html::text(&format!(
                "A ratio sits under the profit and loss or the balance sheet and is shown in every column of a comparative layout. {}",
                ratios::formula_hint()
            )),
            ..Alert::default()
        })?);
        for error in self.errors.values().flatten() {
            content.push(&render(Alert {
                kind: StatusKind::Error,
                class: "mb-3",
                body: Html::text(error),
                ..Alert::default()
            })?);
        }
        if self.rows.is_empty() {
            let mut empty = EmptyState::missing(
                "No ratio rows yet",
                "Add a ratio, or start from SBG's set and change it to your chart.",
            )
            .id("report-ratios-empty");
            empty.class = "py-6".into();
            content.push(&render(empty)?);
        }
        let mut fields = Html::EMPTY;
        for (index, row) in self.rows.iter().enumerate() {
            let key = self.keys[index];
            let mut body = render(
                Field::in_form("ratios", &format!("name_{index}"))
                    .id(format!("report-ratio-{key}-name"))
                    .label("Name")
                    .required()
                    .value(row["name"].as_str().unwrap_or_default()),
            )?;
            body.push(&render(
                Field::in_form("ratios", &format!("report_{index}"))
                    .id(format!("report-ratio-{key}-report"))
                    .label("Shown under")
                    .kind(InputKind::Select)
                    .value(row["report"].as_str().unwrap_or("profit_and_loss"))
                    .options(
                        [RatioReport::ProfitAndLoss, RatioReport::BalanceSheet]
                            .into_iter()
                            .map(|report| Choice::new(report.label(), report.as_str()))
                            .collect(),
                    ),
            )?);
            body.push(&render(
                Field::in_form("ratios", &format!("format_{index}"))
                    .id(format!("report-ratio-{key}-format"))
                    .label("Format")
                    .kind(InputKind::Select)
                    .value(row["format"].as_str().unwrap_or("percent"))
                    .options(
                        [
                            RatioFormat::Percent,
                            RatioFormat::Ratio,
                            RatioFormat::Days,
                            RatioFormat::PerShare,
                        ]
                        .into_iter()
                        .map(|format| {
                            Choice::new(
                                format.label(),
                                serde_json::to_value(format)
                                    .ok()
                                    .and_then(|value| value.as_str().map(str::to_owned))
                                    .unwrap_or_default(),
                            )
                        })
                        .collect(),
                    ),
            )?);
            for (field, label, placeholder) in [
                ("numerator", "Numerator", "40101000..40301000"),
                ("denominator", "Denominator", "40101000..40301000"),
            ] {
                body.push(&render(
                    Field::in_form("ratios", &format!("{field}_{index}"))
                        .id(format!("report-ratio-{key}-{field}"))
                        .label(label)
                        .required()
                        .placeholder(placeholder)
                        .value(row[field].as_str().unwrap_or_default()),
                )?);
            }
            body.push(&render(Button {
                id: &format!("report-ratio-{key}-remove"),
                event: "ratio_remove",
                name: "index",
                value: &index.to_string(),
                button_type: "button",
                body: Html::text("Remove ratio"),
                ..Button::default()
            })?);
            fields.push(&render(Card {
                id: &format!("report-ratio-{key}"),
                body,
                ..Card::default()
            })?);
        }
        let mut actions = render(Button {
            id: "report-ratio-add",
            event: "ratio_add",
            button_type: "button",
            body: Html::text("Add ratio"),
            ..Button::default()
        })?;
        if !self.starting.is_empty() {
            actions.push(&render(Button {
                id: "report-ratio-starting",
                event: "ratio_starting",
                button_type: "button",
                body: Html::text("Add SBG's starting ratios"),
                ..Button::default()
            })?);
        }
        actions.push(&render(Button {
            id: "report-ratios-save",
            event: "save_ratios",
            button_type: "button",
            variant: ButtonVariant::Primary,
            body: Html::text("Save ratios"),
            ..Button::default()
        })?);
        content.push(&render(Form {
            id: "report-ratios-form",
            event: "ratio_change",
            change: true,
            body: fields,
            actions,
            ..Form::default()
        })?);

        content.push(&render(SectionHeading {
            id: "report-shares-heading",
            title: "Shares outstanding",
            class: "mt-8",
            ..SectionHeading::default()
        })?);
        content.push(&render(Alert {
            kind: StatusKind::Info,
            class: "mb-4",
            body: Html::text(
                "EPS divides net income by the shares in effect at each column's end. Keep one row per date the count changed.",
            ),
            ..Alert::default()
        })?);
        let mut share_fields = Html::EMPTY;
        for (index, share) in self.shares.iter().enumerate() {
            let key = self.share_keys[index];
            let mut body = render(
                Field::in_form("shares", &format!("from_{index}"))
                    .id(format!("report-share-{key}-from"))
                    .label("From")
                    .kind(InputKind::Date)
                    .required()
                    .value(share["from"].as_str().unwrap_or_default()),
            )?;
            body.push(&render(
                Field::in_form("shares", &format!("shares_{index}"))
                    .id(format!("report-share-{key}-shares"))
                    .label("Shares")
                    .required()
                    .placeholder("3150003")
                    .value(match &share["shares"] {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    }),
            )?);
            body.push(&render(Button {
                id: &format!("report-share-{key}-remove"),
                event: "share_remove",
                name: "index",
                value: &index.to_string(),
                button_type: "button",
                body: Html::text("Remove share count"),
                ..Button::default()
            })?);
            share_fields.push(&render(Card {
                id: &format!("report-share-{key}"),
                body,
                ..Card::default()
            })?);
        }
        let mut share_actions = render(Button {
            id: "report-share-add",
            event: "share_add",
            button_type: "button",
            body: Html::text("Add share count"),
            ..Button::default()
        })?;
        share_actions.push(&render(Button {
            id: "report-shares-save",
            event: "save_share_counts",
            button_type: "button",
            variant: ButtonVariant::Primary,
            body: Html::text("Save share counts"),
            ..Button::default()
        })?);
        content.push(&render(Form {
            id: "report-shares-form",
            event: "share_change",
            change: true,
            body: share_fields,
            actions: share_actions,
            ..Form::default()
        })?);
        Ok(content)
    }
}
