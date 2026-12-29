//! Inline editor tab for per-account cash flow classifications on `/finance/reports/sections?tab=cash-flow`.
use super::figures::AccountName;
use super::{company, render};
use crate::CashFlowClassification;
use bilibi_agent_api::page::Call;
use bilibi_database::{Error, Result};
use bilibi_finance_ledger::AccountType;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    params, Alert, Badge, BadgeKind, BuiltinColumn, Button, Card, Choice, CommitStates,
    CommitStatus, EmptyState, Field, FlexRow, FlexTable, Html, InlineChoice, InlineField,
    InputKind, ListColumns, ListSpec, ListState, StatusKind, TableEmpty,
};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(super) struct View {
    pub accounts: Vec<Value>,
    pub configured: Vec<Value>,
    pub unmatched: Vec<String>,
    pub statuses: CommitStates,
    pub columns: ListColumns,
    pub list: ListState,
    pub can_manage: bool,
}

impl View {
    pub(super) fn empty() -> Result<Self> {
        let columns = ListColumns::mount(
            "cash-flow-classifications",
            vec![
                BuiltinColumn::new("account", "Account"),
                BuiltinColumn::new("type", "Type"),
                BuiltinColumn::new("classification", "Cash flow classification"),
                BuiltinColumn::new("source", "Source"),
            ],
        )
        .map_err(|_| Error::Internal)?;
        let spec = ListSpec::default().shared().map_err(|_| Error::Internal)?;
        Ok(Self {
            accounts: Vec::new(),
            configured: Vec::new(),
            unmatched: Vec::new(),
            statuses: CommitStates::default(),
            columns,
            list: ListState::parse(&HashMap::new(), spec).map_err(|_| Error::Internal)?,
            can_manage: false,
        })
    }

    pub(super) async fn load(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &super::Pages,
        scope: &Scope,
    ) -> Result<()> {
        let cid = company(scope)?;
        let res = pages
            .contracts
            .read(
                db,
                scope,
                "finance.reports.cash_flow_classifications.get",
                &json!({"company_id": cid}),
            )
            .await
            .map_err(|_| Error::Internal)?;
        let result = &res["result"];
        self.accounts = result["accounts"].as_array().cloned().unwrap_or_default();
        self.configured = result["configured"].as_array().cloned().unwrap_or_default();
        self.unmatched = result["unmatched_codes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let client = db.get().await?;
        self.can_manage = bilibi_company::authorize_work_target(
            &**client,
            scope,
            cid,
            bilibi_finance_ledger::MANAGE_ACCOUNTS,
        )
        .await
        .is_ok();
        Ok(())
    }

    pub(super) async fn save(
        &mut self,
        db: &mut bilibi_database::Db,
        pages: &super::Pages,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<Option<(StatusKind, String)>> {
        let code = value["id"].as_str().unwrap_or_default().trim();
        let chosen = value["value"].as_str().unwrap_or_default().trim();
        let cid = company(scope)?;
        let call = Call {
            scope,
            credential,
            service: "finance/reports.section-pages",
            event: "save_classification",
            contract: "finance.reports.cash_flow_classifications.update",
        };
        let key = format!("cf_{code}");
        match pages
            .contracts
            .submit(
                db,
                &call,
                json!({"company_id": cid, "account": code, "classification": chosen}),
            )
            .await
        {
            Ok(_) => {
                self.load(db, pages, scope).await?;
                self.statuses.put(key, CommitStatus::Saved);
                Ok(None)
            }
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                let message = fields
                    .values()
                    .flatten()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ");
                let err = if message.is_empty() {
                    "Could not save classification.".into()
                } else {
                    message.clone()
                };
                self.statuses.put(key, CommitStatus::Error(err.clone()));
                Ok(Some((StatusKind::Error, err)))
            }
            Err(bilibi_agent_api::Error::Forbidden) => {
                let msg = bilibi_ui::forbidden("do that");
                self.statuses.put(key, CommitStatus::Error(msg.clone()));
                Ok(Some((StatusKind::Error, msg)))
            }
            Err(_) => {
                let msg = "Nothing was changed. Reload the page and try again.".to_owned();
                self.statuses.put(key, CommitStatus::Error(msg.clone()));
                Ok(Some((StatusKind::Error, msg)))
            }
        }
    }

    pub(super) fn grid(&mut self, value: &Value) -> Result<()> {
        self.columns.handle(
            &params::string_values_checked(value, params::FIELD_LIMIT).map_err(Error::refused)?,
        );
        Ok(())
    }

    pub(super) fn render(&self) -> Result<Html> {
        let mut out = Html::EMPTY;
        if !self.unmatched.is_empty() {
            out.push(&render(Alert {
                id: "cash-flow-classifications-unmatched",
                kind: StatusKind::Warning,
                class: "mb-3",
                body: Html::text(&format!(
                    "Cash flow classifications name account codes the chart does not have: {}.",
                    self.unmatched.join(", ")
                )),
            })?);
        }
        let mut rows = Vec::new();
        for acct in &self.accounts {
            let code = acct["code"].as_str().unwrap_or_default();
            let name = acct["name"].as_str().unwrap_or_default();
            let is_group = acct["is_group"].as_bool().unwrap_or(false);
            let cls = acct["classification"]
                .as_str()
                .and_then(CashFlowClassification::parse)
                .unwrap_or(CashFlowClassification::Excluded);
            let default_cls = acct["default_classification"]
                .as_str()
                .and_then(CashFlowClassification::parse)
                .unwrap_or(cls);
            let configured = acct["configured"].as_bool().unwrap_or(false);
            let account_type = acct["account_type"]
                .as_str()
                .and_then(AccountType::parse)
                .map_or("", type_label);

            let display_name = if is_group {
                format!("{name} (group)")
            } else {
                name.to_owned()
            };
            let current_value = if configured { cls.as_str() } else { "default" };
            let mut choices = vec![Choice::new(
                format!("Default ({})", default_cls.label()),
                "default",
            )];
            for opt in CashFlowClassification::ALL {
                choices.push(Choice::new(opt.label(), opt.as_str()));
            }
            let safe_code: String = code
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect();
            let inline_id = format!("cf-class-{safe_code}");
            let mut inline = InlineField::new(
                &inline_id,
                "classification",
                format!("Cash flow classification for {name}"),
                current_value,
            )
            .version(0)
            .status(self.statuses.get(&format!("cf_{code}")));
            inline.id_value = code.to_owned();
            inline.save_event = "save_classification".into();
            if !self.can_manage {
                inline = inline.readonly();
            }
            let editor = render(
                Field::named("classification")
                    .id(format!("{inline_id}-input"))
                    .kind(InputKind::Select)
                    .label("Classification")
                    .label_class("sr-only")
                    .wrapper_class("mb-0")
                    .value(current_value)
                    .options(choices),
            )?;
            let choice_cell = render(InlineChoice {
                field: inline,
                display: Html::text(cls.label()),
                editor,
            })?;
            let source_badge = if configured {
                render(Badge::status(BadgeKind::Success, "Custom"))?
            } else {
                render(Badge::status(BadgeKind::Neutral, "Default"))?
            };

            let mut row = FlexRow::new(code);
            row.dom_id = Some(format!("cash-flow-classification-row-{safe_code}"));
            row = row
                .slot(
                    "account",
                    render(AccountName {
                        name: &display_name,
                        code,
                    })?,
                )
                .slot("type", Html::text(account_type))
                .slot("classification", choice_cell)
                .slot("source", source_badge);
            rows.push(row);
        }

        let mut t = FlexTable::new(
            "cash-flow-classifications",
            self.columns.flex_columns(),
            rows,
        )
        .sorted(self.list.sort_by.as_deref(), self.list.sort_dir);
        t.event = "grid:cash-flow-classifications";
        t.caption = "Cash flow classifications";
        t.framed = false;
        t.zoom = self.columns.zoom;
        t.suggestions = self.columns.flex_suggestions();
        t.empty = Some(TableEmpty::State(
            EmptyState::missing(
                "No chart of accounts yet",
                "Add accounts in Chart of accounts to configure cash flow classifications.",
            )
            .id("cash-flow-no-chart")
            .action(render(Button {
                id: "cash-flow-go-chart",
                href: "/finance/ledger/accounts",
                body: Html::text("Go to chart of accounts"),
                ..Button::default()
            })?),
        ));

        out.push(&render(Card {
            id: "cash-flow-classifications-card",
            inner_class: "p-0",
            body: render(t)?,
            ..Card::default()
        })?);
        Ok(out)
    }
}

fn type_label(t: AccountType) -> &'static str {
    match t {
        AccountType::Asset => "Asset",
        AccountType::Liability => "Liability",
        AccountType::Equity => "Equity",
        AccountType::Income => "Income",
        AccountType::Expense => "Expense",
    }
}

pub(super) fn tab_from_query(query: &HashMap<String, String>) -> &'static str {
    match query.get("tab").map(String::as_str) {
        Some("cash-flow") => "cash-flow",
        Some("ratios") => "ratios",
        _ => "sections",
    }
}
