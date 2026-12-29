//! What receivables needs before anyone can invoice: the accounts new
//! documents post to, the numbering series, and the tax codes, for the
//! company the person works in. Reads `setup.get`, `series.list` and
//! `tax_code.list`; every write calls `setup.configure`,
//! `series.create/update` or `tax_code.create/update`. Setup change history
//! opens from the standard top-right History header control
//! (`audit.record-history`) for readers holding `admin.audit.log.list`.
//!
//! The page reads first and edits in place (`DESIGN.md`, Record pages): each
//! default account is an inline choice whether or not it is set yet, a
//! series' or tax code's name, account and status are edited in their row,
//! and only a new series or tax code opens a dialog, because its code, kind,
//! prefix, digits and rate are fixed once saved. A setup that is not yet
//! configured needs both accounts in one `setup.configure`, so the first
//! choice is kept on the page (never persisted) until the second arrives.
mod cash_discounts;
mod delivery_invoicing;
mod dialogs;

use self::dialogs::Dialog;
use super::{
    format::{self as f, Errors},
    render, tax, Account, Flash, Pages, Written,
};
use crate::{Series, Setup, TaxCode, MANAGE_SETUP};
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    params, Alert, Badge, BadgeKind, Button, Card, Cell, Choice, Combobox, CommitStates,
    CommitStatus, Facts, FlexRow, Header, Html, InlineChoice, InlineEdit, InlineField,
    InlineLongText, ListColumns, LivePanelAnchor, PageVariant, SectionHeading, StatusKind, Toggle,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// The chart of accounts page, where an account the setup needs is added.
const CHART: &str = "/finance/ledger/accounts";
/// The capability the record-history embed requires.
const AUDIT_LIST: &str = "admin.audit.log.list";
/// The element id the standard top-right History control mounts into.
const HISTORY_PANEL: &str = "receivables-settings-history";

/// The series kinds every company needs before its first invoice, credit note
/// and receipt, in the order the page names them.
const SERIES_KINDS: [(&str, &str); 3] = [
    ("invoice", "invoices"),
    ("credit_note", "credit notes"),
    ("payment", "receipts"),
];

pub(super) struct Settings {
    pages: Pages,
    company: String,
    setup: Option<Setup>,
    /// The accounts chosen so far while the setup is not configured yet:
    /// `setup.configure` needs both, so one choice waits here for the other.
    pending: HashMap<&'static str, i64>,
    /// A different receivable account picked while the setup exists, waiting
    /// on the confirmation before it is written.
    switching: Option<i64>,
    series: Vec<Series>,
    taxes: Vec<TaxCode>,
    accounts: Vec<Account>,
    /// Whether the chart of accounts was read: an empty chart and an unread one
    /// are told apart.
    chart_read: bool,
    /// The accounts this company's receipts are recorded as paid into.
    receipts_into: HashSet<i64>,
    can_manage: bool,
    can_audit: bool,
    statuses: CommitStates,
    flash: Flash,
    dialog: Option<Dialog>,
    series_cols: ListColumns,
    tax_cols: ListColumns,
    cash_discounts: cash_discounts::CashDiscounts,
}

impl Settings {
    pub(super) fn new(pages: Pages) -> Result<Self> {
        Ok(Self {
            pages,
            company: String::new(),
            setup: None,
            pending: HashMap::new(),
            switching: None,
            series: vec![],
            taxes: vec![],
            accounts: vec![],
            chart_read: false,
            receipts_into: HashSet::new(),
            can_manage: false,
            can_audit: false,
            statuses: CommitStates::default(),
            flash: Flash::default(),
            dialog: None,
            series_cols: f::columns(
                "receivables-series-table",
                &[
                    ("code", "Code"),
                    ("name", "Name"),
                    ("kind", "Used for"),
                    ("prefix", "Prefix"),
                    ("width", "Digits"),
                    ("example", "Numbers like"),
                    ("status", "Active"),
                ],
                &["width"],
            )?,
            tax_cols: f::columns(
                "receivables-tax-table",
                &[
                    ("code", "Code"),
                    ("name", "Name"),
                    ("rate", "Rate"),
                    ("account", "Tax account"),
                    ("status", "Active"),
                ],
                &["rate"],
            )?,
            cash_discounts: cash_discounts::CashDiscounts::new()?,
        })
    }

    pub(super) async fn first(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<String> {
        self.load(db, scope).await?;
        self.body(scope)
    }

    async fn load(&mut self, db: &mut bilibi_database::Db, scope: &Scope) -> Result<()> {
        if self.company.is_empty() {
            self.company = self.pages.company_name(db, scope).await;
        }
        let answer = self
            .pages
            .read(db, scope, "finance.receivables.setup.get", json!({}))
            .await?;
        self.setup = serde_json::from_value(answer["setup"].clone()).ok();
        self.receipts_into =
            serde_json::from_value(answer["paid_into_account_ids"].clone()).unwrap_or_default();
        if self.setup.is_some() {
            self.pending.clear();
        } else {
            self.switching = None;
        }
        self.series = self
            .pages
            .read_all(
                db,
                scope,
                "finance.receivables.series.list",
                json!({}),
                ("after_code", "next_after_code"),
            )
            .await?;
        self.taxes = self
            .pages
            .read_all(
                db,
                scope,
                "finance.receivables.tax_code.list",
                json!({}),
                ("after_code", "next_after_code"),
            )
            .await?;
        let chart = self.pages.chart(db, scope).await;
        self.chart_read = chart.is_some();
        self.accounts = chart.unwrap_or_default();
        self.can_manage = self.pages.allowed(db, scope, MANAGE_SETUP).await?;
        self.can_audit = self.pages.holds(db, scope, AUDIT_LIST).await?;
        self.series_cols.load(&self.series, |s| s.id.to_string());
        self.tax_cols.load(&self.taxes, |t| t.id.to_string());
        self.cash_discounts.load(db, &self.pages, scope).await?;
        Ok(())
    }

    /// The active accounts of one type, name first, as a combobox's options.
    fn account_choices(&self, kind: &str) -> Vec<Choice> {
        self.accounts
            .iter()
            .filter(|a| a.postable() && a.account_type == kind)
            .map(Account::choice)
            .collect()
    }

    /// The receivable account choices: the active asset accounts, without
    /// those receipts have been recorded as paid into (a bank or cash account),
    /// except the one already saved; `setup.configure` refuses them too, which
    /// covers receipts not read here.
    fn receivable_choices(&self) -> Vec<Choice> {
        self.accounts
            .iter()
            .filter(|a| {
                let current = self.setup.as_ref().map(|s| s.receivable_account_id) == Some(a.id);
                a.postable()
                    && a.account_type == "asset"
                    && (!self.receipts_into.contains(&a.id) || current)
                    && ![
                        "counter_cash_account_id",
                        "counter_card_account_id",
                        "counter_qr_account_id",
                    ]
                    .iter()
                    .any(|key| self.default_of(key) == Some(a.id))
            })
            .map(Account::choice)
            .collect()
    }

    /// The default account the page shows for a field: the configured one,
    /// or the one chosen on this page while the setup waits for its pair.
    fn default_of(&self, key: &'static str) -> Option<i64> {
        match &self.setup {
            Some(setup) if key == "receivable_account_id" => Some(setup.receivable_account_id),
            Some(setup) if key == "cash_discount_account_id" => setup.cash_discount_account_id,
            Some(setup) if key == "realized_fx_gain_account_id" => {
                setup.realized_fx_gain_account_id
            }
            Some(setup) if key == "realized_fx_loss_account_id" => {
                setup.realized_fx_loss_account_id
            }
            Some(setup) if key == "customer_deposit_account_id" => {
                setup.customer_deposit_account_id
            }
            Some(setup) if key == "counter_cash_account_id" => setup.counter_cash_account_id,
            Some(setup) if key == "counter_card_account_id" => setup.counter_card_account_id,
            Some(setup) if key == "counter_qr_account_id" => setup.counter_qr_account_id,
            Some(setup) => Some(setup.income_account_id),
            None => self.pending.get(key).copied(),
        }
    }

    /// A default account: read first, a choice in place, set or not yet.
    fn default_fact(
        &self,
        key: &'static str,
        label: &'static str,
        kind: &str,
        hint: &str,
    ) -> Result<bilibi_ui::Fact<'static>> {
        let current = self.default_of(key);
        let mut field = InlineField::new(
            format!("receivables-field-{key}"),
            key,
            label,
            current.map(|id| id.to_string()).unwrap_or_default(),
        )
        .version(0)
        .status(self.statuses.get(key));
        field.id_value = "setup".into();
        field.save_event = "configure".into();
        if !self.can_manage {
            field = field.readonly();
        }
        let waiting = self.setup.is_none() && current.is_some();
        field = field.hint(if waiting {
            match key {
                "receivable_account_id" => {
                    "Chosen. Both accounts are saved together once the default income account is chosen too."
                        .to_owned()
                }
                "income_account_id" => {
                    "Chosen. Both accounts are saved together once the receivable account is chosen too."
                        .to_owned()
                }
                _ => {
                    "Chosen. Saved once both the receivable account and default income account are chosen."
                        .to_owned()
                }
            }
        } else {
            hint.to_owned()
        });
        let display = match current {
            Some(id) => super::account_html(&self.accounts, id)?,
            None if self.can_manage => Html::text("Choose an account"),
            None => Html::text("Not set"),
        };
        let editor = Combobox::new(format!("receivables-{key}-input"), key)
            .aria_label(label)
            .placeholder("Choose an account")
            .wrapper_class("mb-0")
            .value(current.map(|id| id.to_string()).unwrap_or_default())
            .options(if key == "receivable_account_id" {
                self.receivable_choices()
            } else if key.starts_with("counter_") {
                self.accounts
                    .iter()
                    .filter(|a| {
                        a.postable()
                            && a.account_type == "asset"
                            && Some(a.id) != self.default_of("receivable_account_id")
                    })
                    .map(Account::choice)
                    .collect()
            } else if matches!(
                key,
                "cash_discount_account_id"
                    | "realized_fx_gain_account_id"
                    | "realized_fx_loss_account_id"
            ) {
                cash_discounts::CashDiscounts::discount_account_choices(&self.accounts, false)
            } else {
                self.account_choices(kind)
            });
        Ok(f::fact_html(
            label,
            render(InlineChoice {
                field,
                display,
                editor: render(editor)?,
            })?,
        ))
    }

    /// What stands between this company and its first invoice, as the notice
    /// above the default accounts: the setup itself, or an account type the
    /// chart does not offer yet. Nothing when both accounts are set.
    fn setup_notice(&self) -> Result<Html> {
        let mut lines: Vec<Html> = Vec::new();
        if self.setup.is_none() {
            lines.push(Html::text(if self.can_manage {
                "Receivables is not set up yet. Choose the receivable account and the default income account; they are saved together."
            } else {
                "Receivables is not set up yet. Someone who manages its setup must choose the default accounts."
            }));
        }
        if self.can_manage && !self.chart_read {
            lines.push(Html::text(
                "The chart of accounts could not be read, so no account can be chosen here. Viewing the ledger is needed to choose accounts.",
            ));
        } else if self.can_manage {
            let missing: Vec<&str> = [("asset", "asset"), ("income", "income")]
                .into_iter()
                .filter(|(kind, _)| {
                    !self
                        .accounts
                        .iter()
                        .any(|a| a.postable() && a.account_type == *kind)
                })
                .map(|(_, word)| word)
                .collect();
            if self.accounts.is_empty() {
                let mut line = Html::text(
                    "No accounts can be chosen yet: open the company's book and add its chart of accounts first, on ",
                );
                line.push(&f::link(CHART, "Chart of accounts")?);
                line.push(&Html::text("."));
                lines.push(line);
            } else if !missing.is_empty() {
                let mut line = Html::text(&format!(
                    "The chart has no active {} account to choose. Add one on ",
                    missing.join(" or ")
                ));
                line.push(&f::link(CHART, "Chart of accounts")?);
                line.push(&Html::text("."));
                lines.push(line);
            }
        }
        if lines.is_empty() {
            return Ok(Html::EMPTY);
        }
        let mut body = Html::EMPTY;
        for (n, line) in lines.into_iter().enumerate() {
            body.push(&render(Line {
                id: &format!("receivables-setup-notice-{n}"),
                body: line,
            })?);
        }
        render(Alert {
            kind: StatusKind::Info,
            id: "receivables-setup-notice",
            class: "mb-3",
            body,
        })
    }

    /// The series kinds with no active series yet, in words.
    fn missing_series(&self) -> Vec<&'static str> {
        SERIES_KINDS
            .iter()
            .filter(|(kind, _)| !self.series.iter().any(|s| s.active && s.kind == *kind))
            .map(|(_, word)| *word)
            .collect()
    }

    /// The inline field of one row's value: keyed per row, so each row keeps
    /// its own outcome, saved through the row's `save_event` with the record
    /// id, and read-only for someone who cannot manage the setup.
    fn row_field(&self, row: &Row) -> InlineField {
        let key = row.key();
        let mut inline = InlineField::new(
            format!("receivables-{key}"),
            row.field,
            row.label,
            row.value.clone(),
        )
        .version(0)
        .status(self.statuses.get(&key));
        inline.id_value = row.record.to_string();
        inline.save_event = row.event.into();
        if !self.can_manage {
            inline = inline.readonly();
        }
        inline
    }

    /// A row's text edited in place, or read alone by someone who cannot.
    fn row_text(&self, row: &Row) -> Result<Html> {
        render(InlineEdit {
            field: self.row_field(row),
        })
    }

    /// A row's account, edited in place with the combobox so the code stays
    /// muted and italic after the name.
    fn row_account(&self, row: &Row, display: Html, options: Vec<Choice>) -> Result<Html> {
        let editor = Combobox::new(format!("receivables-{}-input", row.key()), row.field)
            .aria_label(row.label)
            .placeholder("Choose an account")
            .wrapper_class("mb-0")
            .value(row.value.clone())
            .options(options);
        render(InlineChoice {
            field: self.row_field(row),
            display,
            editor: render(editor)?,
        })
    }

    /// A row's Active, switched on or off in place (`DESIGN.md`: on/off is
    /// a `Toggle`).
    fn row_toggle(&self, kind: &str, id: i64, name: &str, on: bool) -> Result<Html> {
        render(Toggle {
            on,
            label: &format!("{name} active"),
            id: &format!("receivables-{kind}-{id}-active"),
            event: if kind == "series" {
                "toggle_series"
            } else {
                "toggle_tax"
            },
            name: "record",
            value: &format!("{id}:{}", !on),
            disabled: !self.can_manage,
        })
    }

    fn body(&self, scope: &Scope) -> Result<String> {
        let mut body = render(Header {
            title: Html::text("Receivables settings"),
            subtitle: &self.company,
            title_actions: bilibi_ui::Html::EMPTY,
            actions: if self.can_audit && self.setup.as_ref().is_some_and(|s| s.id > 0) {
                render(LivePanelAnchor { id: HISTORY_PANEL })?
            } else {
                Html::EMPTY
            },
        })?;

        // Default accounts: set or waiting to be.
        body.push(&render(SectionHeading {
            title: "Default accounts",
            id: "receivables-defaults-heading",
            title_actions: if self.setup.is_none() {
                render(Badge::status(BadgeKind::Warning, "Not set"))?
            } else {
                Html::EMPTY
            },
            description: "Accounts for new invoices and receipts.",
            ..SectionHeading::default()
        })?);
        let mut defaults = self.setup_notice()?;
        defaults.push(&render(Facts {
            id: "receivables-defaults",
            items: vec![
                self.default_fact(
                    "receivable_account_id",
                    "Receivable account",
                    "asset",
                    "What customers owe (not bank or cash)",
                )?,
                self.default_fact(
                    "income_account_id",
                    "Default income account",
                    "income",
                    "Fallback for invoice lines",
                )?,
                self.default_fact(
                    "cash_discount_account_id",
                    "Cash discount account",
                    "income",
                    "",
                )?,
                self.default_fact(
                    "realized_fx_gain_account_id",
                    "Realized FX gain account",
                    "income",
                    "",
                )?,
                self.default_fact(
                    "realized_fx_loss_account_id",
                    "Realized FX loss account",
                    "expense",
                    "",
                )?,
                self.default_fact("counter_cash_account_id", "Counter cash", "asset", "")?,
                self.default_fact(
                    "counter_card_account_id",
                    "Counter card payments",
                    "asset",
                    "",
                )?,
                self.default_fact("counter_qr_account_id", "Counter QR payments", "asset", "")?,
                self.default_fact(
                    "customer_deposit_account_id",
                    "Customer deposit account",
                    "liability",
                    "",
                )?,
            ],
        })?);
        body.push(&render(Card {
            id: "receivables-defaults-card",
            role: "region",
            labelledby: "receivables-defaults-heading",
            body: defaults,
            ..Card::default()
        })?);

        body.push(&render(SectionHeading {
            title: "Invoice layout",
            id: "receivables-layout-heading",
            class: "mt-6",
            description: "Shown on printed invoices and credit notes.",
            ..SectionHeading::default()
        })?);
        let mut items = Vec::new();
        let l = self
            .setup
            .as_ref()
            .map(|s| s.invoice_layout.clone())
            .unwrap_or_default();
        // An empty company name means the company's own name. The field stays
        // empty so saving another layout line does not store that name.
        let company_name = l.company_name.clone();
        for (key, label, value, multiline) in [
            ("company_name", "Company name", &company_name, false),
            (
                "registration_number",
                "Registration number",
                &l.registration_number,
                false,
            ),
            ("tax_number", "Tax ID", &l.tax_number, false),
            ("payment_terms", "Payment terms", &l.payment_terms, false),
            ("contact", "Contact details", &l.contact, false),
            ("address", "Address", &l.address, true),
            ("bank_details", "Bank details", &l.bank_details, true),
            ("footer", "Footer text", &l.footer, true),
        ] {
            let mut field =
                InlineField::new(format!("receivables-layout-{key}"), key, label, value)
                    .version(0)
                    .status(self.statuses.get(key))
                    .allow_empty();
            field.save_event = "save_layout".into();
            field.id_value = "layout".into();
            if key == "company_name" && value.trim().is_empty() {
                field.placeholder = self.company.clone();
            }
            if !self.can_manage || self.setup.is_none() {
                field = field.readonly();
            }
            let editor = if multiline {
                render(InlineLongText { field, rows: 2 })?
            } else {
                render(InlineEdit { field })?
            };
            items.push(f::fact_html(label, editor));
        }
        items.insert(
            5,
            f::fact_html(
                "Invoice logo",
                f::link(
                    &format!(
                        "/system/settings?company={}&search=Invoice+logo",
                        Pages::company(scope).unwrap_or(0)
                    ),
                    "Change the invoice logo",
                )?,
            ),
        );
        body.push(&render(Card {
            id: "receivables-layout-card",
            body: render(Facts {
                id: "receivables-layout",
                items,
            })?,
            ..Card::default()
        })?);

        // Numbering series.
        let mut rows = Vec::new();
        for s in &self.series {
            let field = |field: &'static str, label: &'static str, value: &str| Row {
                kind: "series",
                record: s.id,
                field,
                label,
                value: value.to_owned(),
                event: "save_series",
            };
            let mut row = FlexRow::new(s.id.to_string());
            row.dom_id = Some(format!("receivables-series-{}", s.id));
            row = row
                .cell("code", Cell::text(&s.code))
                .slot("name", self.row_text(&field("name", "Name", &s.name))?)
                .cell("kind", Cell::text(f::series_kind_label(&s.kind)))
                .cell("prefix", Cell::text(&s.prefix))
                .cell("width", Cell::text(s.number_width.to_string()))
                .slot(
                    "example",
                    f::tabular(&format!(
                        "{}{:0width$}",
                        s.prefix,
                        1,
                        width = usize::try_from(s.number_width).unwrap_or(1)
                    ))?,
                )
                .slot(
                    "status",
                    self.row_toggle("series", s.id, &s.name, s.active)?,
                );
            rows.push(row);
        }
        let missing = self.missing_series();
        let series_description = if missing.is_empty() {
            "Numbers are assigned on issue or receipt. Code, use, prefix and digits are fixed once saved.".to_owned()
        } else if self.can_manage {
            format!("Add an active series for {}.", join_words(&missing))
        } else {
            format!("No active series for {} yet.", join_words(&missing))
        };
        body.push(&render(SectionHeading {
            title: "Numbering series",
            id: "receivables-series-heading",
            class: "mt-6",
            title_actions: if missing.is_empty() {
                Html::EMPTY
            } else {
                render(Badge::status(BadgeKind::Warning, "Incomplete"))?
            },
            description: &series_description,
            actions: self.series_actions()?,
            ..SectionHeading::default()
        })?);
        body.push(&render(Card {
            id: "receivables-series-card",
            role: "region",
            labelledby: "receivables-series-heading",
            inner_class: "p-0",
            body: f::table(
                &self.series_cols,
                "series_grid",
                "Numbering series",
                rows,
                "No numbering series yet. Invoices, credit notes and receipts each need one.",
            )?,
            ..Card::default()
        })?);

        // Tax codes.
        let mut rows = Vec::new();
        for t in &self.taxes {
            let field = |field: &'static str, label: &'static str, value: &str| Row {
                kind: "tax",
                record: t.id,
                field,
                label,
                value: value.to_owned(),
                event: "save_tax",
            };
            let mut row = FlexRow::new(t.id.to_string());
            row.dom_id = Some(format!("receivables-tax-code-{}", t.id));
            row = row
                .cell("code", Cell::text(&t.code))
                .slot("name", self.row_text(&field("name", "Name", &t.name))?)
                .slot("rate", f::tabular(&format!("{}%", f::decimal(t.rate)))?)
                .slot(
                    "account",
                    self.row_account(
                        &field("account_id", "Tax account", &t.account_id.to_string()),
                        super::account_html(&self.accounts, t.account_id)?,
                        self.account_choices("liability"),
                    )?,
                )
                .slot("status", self.row_toggle("tax", t.id, &t.code, t.active)?);
            rows.push(row);
        }
        body.push(&render(SectionHeading {
            title: "Tax codes",
            id: "receivables-tax-heading",
            class: "mt-6",
            title_actions: render(Badge::status(BadgeKind::Neutral, "Optional"))?,
            description: "You cannot change a saved tax rate.",
            actions: if self.can_manage {
                render(Button {
                    id: "receivables-tax-add",
                    button_type: "button",
                    event: "show_tax",
                    body: Html::text("Add tax code"),
                    ..Button::default()
                })?
            } else {
                Html::EMPTY
            },
            ..SectionHeading::default()
        })?);
        if let Some(setup) = &self.setup {
            if self.taxes.iter().any(|c| c.active) || setup.default_tax_code_id.is_some() {
                body.push(&render(Facts {
                    id: "receivables-usual-tax",
                    items: vec![tax::fact(
                        &self.taxes,
                        setup.default_tax_code_id,
                        None,
                        self.can_manage,
                        &self.statuses,
                    )?],
                })?);
            }
        }
        body.push(&render(Card {
            id: "receivables-tax-card",
            role: "region",
            labelledby: "receivables-tax-heading",
            inner_class: "p-0",
            body: f::table(
                &self.tax_cols,
                "tax_grid",
                "Tax codes",
                rows,
                "No tax codes. Add one when invoice lines carry tax.",
            )?,
            ..Card::default()
        })?);

        body.push(
            &self
                .cash_discounts
                .section(&self.accounts, self.can_manage, &self.statuses)?,
        );
        body.push(&delivery_invoicing::section(&self.setup, self.can_manage)?);

        let modal = self
            .switch_dialog()?
            .or(self.dialog_html()?)
            .or(self
                .cash_discounts
                .dialog(&self.company, &self.accounts, &self.flash)?);
        f::frame(
            "receivables-settings",
            PageVariant::Detail,
            &self.flash,
            body,
            modal,
        )
    }

    /// One default account chosen in place. With the setup configured it is
    /// saved alone; before that it waits on the page until both are chosen,
    /// then both go in one `setup.configure`, so nothing half-set is kept.
    async fn save_default(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        let key: &'static str = match v["field"].as_str() {
            Some("receivable_account_id") => "receivable_account_id",
            Some("income_account_id") => "income_account_id",
            Some("cash_discount_account_id") => "cash_discount_account_id",
            Some("realized_fx_gain_account_id") => "realized_fx_gain_account_id",
            Some("realized_fx_loss_account_id") => "realized_fx_loss_account_id",
            Some("counter_cash_account_id") => "counter_cash_account_id",
            Some("counter_card_account_id") => "counter_card_account_id",
            Some("counter_qr_account_id") => "counter_qr_account_id",
            Some("customer_deposit_account_id") => "customer_deposit_account_id",
            _ => return Err(Error::Invalid),
        };
        let label = match key {
            "receivable_account_id" => "Receivable account",
            "cash_discount_account_id" => "Cash discount account",
            "realized_fx_gain_account_id" => "Realized FX gain account",
            "realized_fx_loss_account_id" => "Realized FX loss account",
            "counter_cash_account_id" => "Counter cash",
            "counter_card_account_id" => "Counter card payments",
            "counter_qr_account_id" => "Counter QR payments",
            "customer_deposit_account_id" => "Customer deposit account",
            _ => "Default income account",
        };
        let submitted = v["value"].as_str().ok_or(Error::Invalid)?.trim().to_owned();
        let Ok(id) = submitted.parse::<i64>() else {
            self.statuses.put(
                key,
                CommitStatus::refusal(label, &submitted, &["must be an account"]),
            );
            return Ok(());
        };
        if !self.can_manage {
            self.statuses.put(
                key,
                CommitStatus::Error(bilibi_ui::forbidden("change the setup")),
            );
            return Ok(());
        }
        let chosen = super::account_label(&self.accounts, id);
        if let Some(setup) = &self.setup {
            if key == "receivable_account_id" {
                self.switching = (id != setup.receivable_account_id).then_some(id);
                self.statuses.put(key, CommitStatus::None);
                return Ok(());
            }
            let written = self
                .pages
                .write(
                    db,
                    scope,
                    credential,
                    "configure",
                    "finance.receivables.setup.configure",
                    json!({key: id}),
                )
                .await?;
            self.statuses
                .put(key, f::commit_status(&written, key, label, &chosen));
            return Ok(());
        }
        self.pending.insert(key, id);
        self.statuses.put(key, CommitStatus::None);
        let (Some(receivable), Some(income)) = (
            self.pending.get("receivable_account_id").copied(),
            self.pending.get("income_account_id").copied(),
        ) else {
            return Ok(());
        };
        let mut payload = json!({"receivable_account_id": receivable, "income_account_id": income});
        for field in [
            "counter_cash_account_id",
            "counter_card_account_id",
            "counter_qr_account_id",
        ] {
            if let Some(id) = self.pending.get(field) {
                payload[field] = json!(id);
            }
        }
        if let Some(discount) = self.pending.get("cash_discount_account_id").copied() {
            payload["cash_discount_account_id"] = json!(discount);
        }
        if let Some(fx_gain) = self.pending.get("realized_fx_gain_account_id").copied() {
            payload["realized_fx_gain_account_id"] = json!(fx_gain);
        }
        if let Some(fx_loss) = self.pending.get("realized_fx_loss_account_id").copied() {
            payload["realized_fx_loss_account_id"] = json!(fx_loss);
        }
        if let Some(dep) = self.pending.get("customer_deposit_account_id").copied() {
            payload["customer_deposit_account_id"] = json!(dep);
        }
        let written = self
            .pages
            .write(
                db,
                scope,
                credential,
                "configure",
                "finance.receivables.setup.configure",
                payload,
            )
            .await?;
        for (field, name, account) in [
            ("receivable_account_id", "Receivable account", receivable),
            ("income_account_id", "Default income account", income),
        ] {
            let status = f::commit_status(
                &written,
                field,
                name,
                &super::account_label(&self.accounts, account),
            );
            // A refusal of the other field alone leaves this one chosen, not wrong.
            let status = match (&written, &status) {
                (Written::Invalid(fields), CommitStatus::Error(_))
                    if !fields.contains_key(field) && !fields.contains_key("base") =>
                {
                    CommitStatus::None
                }
                _ => status,
            };
            self.statuses.put(field, status);
        }
        if matches!(written, Written::Done(_)) {
            self.pending.clear();
            self.flash
                .set(StatusKind::Success, "Default accounts saved.");
        }
        Ok(())
    }

    /// The receivable account change the person confirmed.
    async fn confirm_receivable(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        let key = "receivable_account_id";
        let Some(id) = self.switching.take() else {
            return Ok(());
        };
        if self.setup.is_none() {
            return Ok(());
        }
        if !self.can_manage {
            self.statuses.put(
                key,
                CommitStatus::Error(bilibi_ui::forbidden("change the setup")),
            );
            return Ok(());
        }
        let written = self
            .pages
            .write(
                db,
                scope,
                credential,
                "confirm_receivable",
                "finance.receivables.setup.configure",
                json!({key: id}),
            )
            .await?;
        self.statuses.put(
            key,
            f::commit_status(
                &written,
                key,
                "Receivable account",
                &super::account_label(&self.accounts, id),
            ),
        );
        Ok(())
    }

    /// One field of a series or tax code row edited in place: its name, its
    /// status, or (a tax code) its account; the code, kind, prefix, digits
    /// and rate have no editor. Fields the contract does not take are refused
    /// before any write.
    async fn save_row(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        series: bool,
        v: &Value,
        raised: &str,
    ) -> Result<()> {
        let id = v["id"]
            .as_str()
            .and_then(|i| i.parse::<i64>().ok())
            .ok_or(Error::Invalid)?;
        let field = v["field"].as_str().ok_or(Error::Invalid)?;
        let (label, allowed) = match (series, field) {
            (_, "name") => ("Name", true),
            (_, "active") => ("Status", true),
            (false, "account_id") => ("Tax account", true),
            _ => ("", false),
        };
        if !allowed {
            return Err(Error::Invalid);
        }
        let key = format!("{}-{id}-{field}", if series { "series" } else { "tax" });
        let submitted = v["value"].as_str().ok_or(Error::Invalid)?.trim().to_owned();
        if !self.can_manage {
            self.statuses.put(key, CommitStatus::Error(super::denied()));
            return Ok(());
        }
        let (contract, id_field) = if series {
            ("finance.receivables.series.update", "series_id")
        } else {
            ("finance.receivables.tax_code.update", "tax_code_id")
        };
        let event = raised;
        let mut input = json!({id_field: id});
        let shown = match field {
            "active" => {
                let active = match submitted.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => {
                        self.statuses.put(
                            key,
                            CommitStatus::refusal(
                                label,
                                &submitted,
                                &["must be Active or Inactive"],
                            ),
                        );
                        return Ok(());
                    }
                };
                input["active"] = json!(active);
                if active { "Active" } else { "Inactive" }.to_owned()
            }
            "account_id" => {
                let Ok(account) = submitted.parse::<i64>() else {
                    self.statuses.put(
                        key,
                        CommitStatus::refusal(label, &submitted, &["must be an account"]),
                    );
                    return Ok(());
                };
                input["account_id"] = json!(account);
                super::account_label(&self.accounts, account)
            }
            _ => {
                if submitted.is_empty() {
                    self.statuses.put(
                        key,
                        CommitStatus::refusal(label, &submitted, &["can't be blank"]),
                    );
                    return Ok(());
                }
                input["name"] = json!(submitted);
                submitted.clone()
            }
        };
        let written = self
            .pages
            .write(db, scope, credential, event, contract, input)
            .await?;
        self.statuses
            .put(key, f::commit_status(&written, field, label, &shown));
        Ok(())
    }

    async fn event(
        &mut self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        match v["type"].as_str().ok_or(Error::Invalid)? {
            "clear-flash" => self.flash.dismiss(v),
            "series_grid" => {
                self.series_cols.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "tax_grid" => {
                self.tax_cols.handle(
                    &params::string_values_checked(v, params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "save_layout" => {
                let key = v["field"].as_str().ok_or(Error::Invalid)?;
                if ![
                    "company_name",
                    "registration_number",
                    "tax_number",
                    "payment_terms",
                    "bank_details",
                    "address",
                    "contact",
                    "footer",
                ]
                .contains(&key)
                {
                    return Err(Error::Invalid);
                }
                if !self.can_manage {
                    self.statuses
                        .put(key.to_owned(), CommitStatus::Error(super::denied()));
                    return Ok(());
                }
                let value = v["value"].as_str().ok_or(Error::Invalid)?;
                let layout = json!({key: value});
                let written = self
                    .pages
                    .write(
                        db,
                        scope,
                        credential,
                        "save_layout",
                        "finance.receivables.setup.configure",
                        json!({"invoice_layout":layout}),
                    )
                    .await?;
                self.statuses.put(
                    key.to_owned(),
                    f::commit_status(
                        &written,
                        &format!("invoice_layout.{key}"),
                        "Invoice layout",
                        value,
                    ),
                );
            }
            "configure" if v["field"] == tax::KEY => {
                if !self.can_manage {
                    self.statuses.put(
                        tax::KEY,
                        CommitStatus::Error(bilibi_ui::forbidden("change the setup")),
                    );
                } else {
                    let value = v["value"].as_str().ok_or(Error::Invalid)?;
                    let written = self
                        .pages
                        .write(
                            db,
                            scope,
                            credential,
                            "configure",
                            "finance.receivables.setup.configure",
                            tax::input(value),
                        )
                        .await?;
                    let shown = tax::label(&self.taxes, value.parse().ok(), "No tax");
                    self.statuses.put(
                        tax::KEY,
                        f::commit_status(&written, tax::KEY, tax::LABEL, &shown),
                    );
                }
            }
            "configure" => self.save_default(db, scope, credential, v).await?,
            "toggle_auto_issue" => {
                delivery_invoicing::toggle(
                    db,
                    &self.pages,
                    scope,
                    credential,
                    self.can_manage,
                    &self.setup,
                    &mut self.flash,
                    v,
                )
                .await?;
            }
            "confirm_receivable" => self.confirm_receivable(db, scope, credential).await?,
            "cancel_receivable" => self.switching = None,
            "create_default_series" => self.create_default_series(db, scope, credential).await?,
            "show_series" | "show_tax" => {
                if !self.can_manage {
                    self.flash.set(StatusKind::Error, super::denied());
                } else {
                    self.dialog = Some(if v["type"] == "show_series" {
                        self.new_series_dialog()
                    } else {
                        let mut values = HashMap::new();
                        values.insert("active".into(), "true".to_owned());
                        Dialog::Tax {
                            values,
                            errors: Errors::default(),
                        }
                    });
                }
            }
            "cancel_dialog" => {
                self.dialog = None;
                self.cash_discounts.close();
            }
            "save_series" | "save_tax" => {
                let series = v["type"] == "save_series";
                if v["field"].is_string() {
                    let event = if series { "save_series" } else { "save_tax" };
                    self.save_row(db, scope, credential, series, v, event)
                        .await?
                } else {
                    self.save_new(db, scope, credential, series, v).await?
                }
            }
            event @ ("toggle_series" | "toggle_tax") => {
                let (id, to) = v["record"]
                    .as_str()
                    .and_then(|r| r.split_once(':'))
                    .ok_or(Error::Invalid)?;
                let row = json!({"id": id, "field": "active", "value": to});
                self.save_row(db, scope, credential, event == "toggle_series", &row, event)
                    .await?;
                let key = format!(
                    "{}-{id}-active",
                    if event == "toggle_series" {
                        "series"
                    } else {
                        "tax"
                    }
                );
                if let CommitStatus::Error(message) = self.statuses.get(&key) {
                    self.flash.set(StatusKind::Error, message);
                    self.statuses.put(key, CommitStatus::None);
                }
            }
            _ => {
                if !self
                    .cash_discounts
                    .event(
                        db,
                        &self.pages,
                        scope,
                        credential,
                        &self.accounts,
                        self.can_manage,
                        &mut self.statuses,
                        &mut self.flash,
                        v,
                    )
                    .await?
                {
                    return Err(Error::Invalid);
                }
            }
        }
        Ok(())
    }
}

/// One value of a series or tax code row that is edited in place.
struct Row {
    /// `series` or `tax`, the first part of the row's outcome key.
    kind: &'static str,
    record: i64,
    field: &'static str,
    label: &'static str,
    value: String,
    event: &'static str,
}

impl Row {
    /// The key its outcome is kept under (`series-4-name`), the same one
    /// `save_row` writes.
    fn key(&self) -> String {
        format!("{}-{}-{}", self.kind, self.record, self.field)
    }
}

/// Words joined for a sentence: "invoices", "invoices and receipts",
/// "invoices, credit notes and receipts".
fn join_words(words: &[&str]) -> String {
    match words {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [all @ .., last] => format!("{} and {last}", all.join(", ")),
    }
}

#[derive(askama::Template)]
#[template(source = r#"<p id="{{ id }}">{{ body|safe }}</p>"#, ext = "html")]
struct Line<'a> {
    id: &'a str,
    body: Html,
}

impl LiveState<Scope, Error> for Settings {
    fn panels(&self) -> Vec<PanelSpec> {
        if !self.can_audit {
            return Vec::new();
        }
        let Some(id) = self.setup.as_ref().map(|s| s.id).filter(|&id| id > 0) else {
            return Vec::new();
        };
        vec![PanelSpec {
            id: HISTORY_PANEL.into(),
            embed: "audit.record-history".into(),
            path: HashMap::from([
                ("panel".into(), HISTORY_PANEL.into()),
                ("kinds".into(), "finance.receivables.setup".into()),
                ("id".into(), id.to_string()),
            ]),
            query: HashMap::from([("title".into(), "Receivables settings history".into())]),
        }]
    }

    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            if let LiveInput::Event(v) = r.input {
                self.event(r.db, r.scope, r.credential, v).await?;
            }
            self.load(r.db, r.scope).await?;
            Ok(LiveBody {
                html: self.body(r.scope)?,
                notice: self.flash.take_notice(),
                ..LiveBody::default()
            })
        })
    }
}
