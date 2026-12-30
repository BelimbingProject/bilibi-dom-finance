//! Shared multi-currency UI helpers for Receivables pages: Core Currency
//! combobox options, rate-type selection, live exchange-rate lookup, and
//! transaction + functional currency formatting using `base/ui` components.
use super::{
    format::{self as f, Errors, Figures},
    render, Pages,
};
use askama::Template;
use bilibi_database::{Db, Result};
use bilibi_finance_ledger::{MinorUnits, Money};
use bilibi_tenancy::Scope;
use bilibi_ui::{Attrs, Choice, Combobox, Field, Html, InputKind};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Clone, Debug, Deserialize)]
pub(super) struct CurrencyOption {
    pub code: String,
    pub name: String,
    #[serde(default)]
    pub common_names: Vec<String>,
    pub minor_units: u8,
}

impl CurrencyOption {
    pub(super) fn choice(&self) -> Choice {
        fn words(text: &str) -> Vec<String> {
            text.to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(str::to_owned)
                .collect()
        }
        let iso_words = words(&self.name);
        let extras: Vec<&String> = self
            .common_names
            .iter()
            .filter(|common| {
                let cw = words(common);
                cw.is_empty() || !iso_words.windows(cw.len()).any(|run| run == cw)
            })
            .collect();
        let display_name = match extras.first() {
            Some(common) => format!("{} ({common})", self.name),
            None => self.name.clone(),
        };
        let label = format!("{} — {display_name}", self.code);
        let detail = extras
            .into_iter()
            .skip(1)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let choice = Choice::new(label, self.code.clone());
        if detail.is_empty() {
            choice
        } else {
            choice.detail(detail)
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
struct CurrencyPayload {
    #[serde(default)]
    reference: String,
    #[serde(default)]
    currencies: Vec<CurrencyOption>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct RateTypeOption {
    pub code: String,
    pub name: String,
    pub active: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct FxCatalog {
    listed: bool,
    pub currencies: Vec<CurrencyOption>,
    pub rate_types: Vec<RateTypeOption>,
}

impl FxCatalog {
    pub(super) async fn load(
        db: &mut Db,
        pages: &Pages,
        scope: &Scope,
        book_figures: &Figures,
    ) -> Self {
        let mut catalog = Self::default();
        if let Ok(v) = pages
            .read(db, scope, "finance.ledger.book.currencies", json!({}))
            .await
        {
            if let Ok(parsed) = serde_json::from_value::<CurrencyPayload>(v) {
                catalog.listed = parsed.reference == "iso4217";
                catalog.currencies = parsed.currencies;
            }
        }
        if let Ok(v) = pages
            .read(
                db,
                scope,
                "finance.ledger.exchange_rate.type.list",
                json!({}),
            )
            .await
        {
            if let Ok(types) = serde_json::from_value::<Vec<RateTypeOption>>(v["records"].clone()) {
                catalog.rate_types = types;
            }
        }
        if catalog.currencies.is_empty() && !book_figures.currency.is_empty() {
            catalog.currencies.push(CurrencyOption {
                code: book_figures.currency.clone(),
                name: book_figures.currency.clone(),
                common_names: vec![],
                minor_units: book_figures.units().map_or(0, |units| units.get()),
            });
        }
        catalog
    }

    pub(super) fn listed(&self) -> bool {
        self.listed
    }

    pub(super) fn choices(&self) -> Vec<Choice> {
        self.currencies.iter().map(CurrencyOption::choice).collect()
    }

    pub(super) fn default_rate_type(&self) -> String {
        if self
            .rate_types
            .iter()
            .any(|t| t.active && t.code == bilibi_finance_ledger::SPOT_RATE_TYPE)
        {
            return bilibi_finance_ledger::SPOT_RATE_TYPE.to_owned();
        }
        self.rate_types
            .iter()
            .find(|t| t.active)
            .map(|t| t.code.clone())
            .unwrap_or_default()
    }

    pub(super) fn rate_type_choices(&self) -> Vec<Choice> {
        let mut opts: Vec<Choice> = self
            .rate_types
            .iter()
            .filter(|t| t.active)
            .map(|t| Choice::new(&t.name, &t.code))
            .collect();
        opts.push(Choice::new("Custom rate", ""));
        opts
    }

    pub(super) fn has_active_rate_types(&self) -> bool {
        self.rate_types.iter().any(|t| t.active)
    }

    pub(super) fn type_name<'a>(&'a self, code: &'a str) -> &'a str {
        self.rate_types
            .iter()
            .find(|t| t.code == code)
            .map_or(code, |t| t.name.as_str())
    }

    pub(super) fn figures(
        &self,
        currency_code: &str,
        saved_units: Option<i16>,
        book_figures: &Figures,
    ) -> Figures {
        let trimmed = currency_code.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(&book_figures.currency) {
            return book_figures.clone();
        }
        let units = saved_units.or_else(|| {
            self.currencies
                .iter()
                .find(|c| c.code.eq_ignore_ascii_case(trimmed))
                .map(|c| i16::from(c.minor_units))
        });
        units.map_or_else(
            || book_figures.clone(),
            |units| Figures::for_currency(&trimmed.to_ascii_uppercase(), units),
        )
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct FxFormState {
    pub currency_code: String,
    pub rate_type: String,
    pub exchange_rate: String,
    pub rate_note: String,
    pub rate_manual: bool,
}

impl FxFormState {
    pub(super) fn new(book_currency: &str, default_rate_type: String) -> Self {
        Self {
            currency_code: book_currency.to_owned(),
            rate_type: default_rate_type,
            exchange_rate: String::new(),
            rate_note: String::new(),
            rate_manual: false,
        }
    }

    pub(super) fn effective_currency<'a>(&'a self, book_currency: &'a str) -> &'a str {
        let c = self.currency_code.trim();
        if c.is_empty() {
            book_currency
        } else {
            c
        }
    }

    pub(super) fn is_foreign(&self, book_currency: &str) -> bool {
        is_foreign_code(self.effective_currency(book_currency), book_currency)
    }

    pub(super) fn parsed_rate(&self, book_currency: &str) -> Option<Decimal> {
        if !self.is_foreign(book_currency) {
            return Some(Decimal::ONE);
        }
        bilibi_locale::ungrouped(self.exchange_rate.trim())
            .and_then(|s| Decimal::from_str_exact(&s).ok())
            .filter(|r| *r > Decimal::ZERO && r.scale() <= 12)
    }

    /// Updates FX fields from posted form strings and returns `(currency_changed, needs_lookup)`.
    pub(super) fn apply_change(
        &mut self,
        next_currency: Option<&str>,
        next_rate_type: Option<&str>,
        next_rate: Option<&str>,
        book_currency: &str,
        default_rate_type: &str,
        date_changed: bool,
    ) -> (bool, bool) {
        let prev_currency = self.effective_currency(book_currency).to_ascii_uppercase();
        if let Some(c) = next_currency {
            self.currency_code = c.trim().chars().take(16).collect();
        }
        let now_currency = self.effective_currency(book_currency).to_ascii_uppercase();
        let currency_changed = prev_currency != now_currency;

        if !is_foreign_code(&now_currency, book_currency) {
            self.exchange_rate.clear();
            self.rate_note.clear();
            self.rate_manual = false;
            self.rate_type = default_rate_type.to_owned();
            return (currency_changed, false);
        }

        let prev_type = self.rate_type.clone();
        let prev_rate = self.exchange_rate.clone();
        if let Some(rt) = next_rate_type {
            self.rate_type = rt.trim().chars().take(64).collect();
        }
        if let Some(r) = next_rate {
            self.exchange_rate = r.trim().chars().take(64).collect();
        }

        if currency_changed {
            if self.rate_type.is_empty() && !default_rate_type.is_empty() {
                self.rate_type = default_rate_type.to_owned();
            }
            self.rate_manual = self.rate_type.is_empty();
            if !self.rate_manual {
                self.exchange_rate.clear();
            }
            self.rate_note.clear();
            return (true, !self.rate_manual);
        }

        let type_changed = self.rate_type != prev_type;
        let rate_changed = self.exchange_rate != prev_rate;
        if type_changed {
            if self.rate_type.is_empty() {
                self.rate_manual = true;
                self.rate_note.clear();
                return (false, false);
            }
            self.rate_manual = false;
            self.rate_note.clear();
            return (false, true);
        }
        if rate_changed {
            self.rate_manual = true;
            self.rate_type.clear();
            self.rate_note.clear();
            return (false, false);
        }
        let needs_lookup = !self.rate_manual
            && !self.rate_type.is_empty()
            && (date_changed || (self.exchange_rate.is_empty() && self.rate_note.is_empty()));
        (false, needs_lookup)
    }

    pub(super) async fn lookup(
        &mut self,
        db: &mut Db,
        pages: &Pages,
        scope: &Scope,
        catalog: &FxCatalog,
        book_currency: &str,
        as_of_date: &str,
    ) {
        if !self.is_foreign(book_currency)
            || self.rate_manual
            || self.rate_type.is_empty()
            || book_currency.is_empty()
        {
            return;
        }
        let date_str = as_of_date.trim();
        if date_str.parse::<Date>().is_err() {
            self.rate_note =
                "Choose a date to look up the recorded exchange rate, or enter a custom rate."
                    .to_owned();
            return;
        }
        let code = self.effective_currency(book_currency).to_ascii_uppercase();
        match pages
            .read(
                db,
                scope,
                "finance.ledger.exchange_rate.lookup",
                json!({
                    "from_currency": code,
                    "to_currency": book_currency,
                    "rate_type": self.rate_type,
                    "as_of_date": date_str,
                }),
            )
            .await
        {
            Ok(v) => {
                let rate = v["rate"].as_str().unwrap_or_default().to_owned();
                let effective = v["effective_date"].as_str().unwrap_or(date_str);
                let type_name = v["rate_type_name"]
                    .as_str()
                    .unwrap_or_else(|| catalog.type_name(&self.rate_type));
                self.exchange_rate = rate.clone();
                self.rate_note = format!(
                    "{type_name} rate from {} (1 {code} = {rate} {book_currency}).",
                    bilibi_finance_ledger::dates::display_text(effective)
                );
            }
            Err(_) => {
                let type_name = catalog.type_name(&self.rate_type);
                self.exchange_rate.clear();
                self.rate_note = format!(
                    "No {type_name} rate on or before {}. Enter an exchange rate.",
                    bilibi_finance_ledger::dates::display_text(date_str)
                );
            }
        }
    }

    pub(super) fn put_contract_input(&self, input: &mut Value, book_currency: &str) {
        let code = self.effective_currency(book_currency).trim();
        if !code.is_empty() {
            input["currency_code"] = json!(code.to_ascii_uppercase());
        }
        if !self.is_foreign(book_currency) {
            return;
        }
        let rate_trimmed = self.exchange_rate.trim();
        if self.rate_manual || self.rate_type.trim().is_empty() {
            if !rate_trimmed.is_empty() {
                input["exchange_rate"] = json!(rate_trimmed);
            }
        } else {
            input["rate_type"] = json!(self.rate_type.trim());
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_currency_picker(
        &self,
        form_prefix: &str,
        id: &str,
        label: &str,
        catalog: &FxCatalog,
        book_currency: &str,
        errors: Vec<String>,
        hint: Option<&str>,
    ) -> Result<Html> {
        let code = self.effective_currency(book_currency);
        if catalog.listed() {
            let mut combo = Combobox::new(id.to_owned(), format!("{form_prefix}[currency_code]"))
                .label(label)
                .aria_label(label)
                .placeholder(book_currency)
                .options(catalog.choices())
                .value(code)
                .errors(errors)
                .attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                });
            if let Some(h) = hint.filter(|s| !s.is_empty()) {
                combo = combo.hint(h);
            }
            render(combo)
        } else {
            let unavailable = "Foreign currencies need the Core Currency catalog. Only the book currency is available.";
            let mut field = Field::in_form(form_prefix, "currency_code")
                .id(id)
                .label(label)
                .kind(InputKind::Select)
                .options(catalog.choices())
                .value(code)
                .required()
                .errors(errors)
                .hint(unavailable);
            if let Some(h) = hint.filter(|s| !s.is_empty()) {
                field = field.hint(format!("{unavailable} {h}"));
            }
            render(field)
        }
    }

    pub(super) fn render_rate_fields(
        &self,
        form_prefix: &str,
        id_prefix: &str,
        catalog: &FxCatalog,
        book_currency: &str,
        errors: &Errors,
        rate_required: bool,
    ) -> Result<Html> {
        if !self.is_foreign(book_currency) {
            return Ok(Html::EMPTY);
        }
        let code = self.effective_currency(book_currency).to_ascii_uppercase();
        let mut row = Html::EMPTY;
        if catalog.has_active_rate_types() {
            row.push(&render(
                Field::in_form(form_prefix, "rate_type")
                    .id(format!("{id_prefix}-rate_type"))
                    .label("Rate type")
                    .kind(InputKind::Select)
                    .options(catalog.rate_type_choices())
                    .value(&self.rate_type)
                    .errors(errors.under("rate_type", "Rate type")),
            )?);
        }
        let rate_label = if book_currency.is_empty() {
            format!("Exchange rate ({code})")
        } else {
            format!("Exchange rate (1 {code} → {book_currency})")
        };
        let mut rate_field = Field::in_form(form_prefix, "exchange_rate")
            .id(format!("{id_prefix}-exchange_rate"))
            .label(&rate_label)
            .value(&self.exchange_rate)
            .attr("inputmode", "decimal")
            .attr("data-debounce", "300")
            .errors(errors.under("exchange_rate", "Exchange rate"));
        if rate_required {
            rate_field = rate_field.required();
        }
        if !self.rate_note.is_empty() {
            rate_field = rate_field.hint(&self.rate_note);
        }
        row.push(&render(rate_field)?);
        if catalog.has_active_rate_types() {
            f::two(row)
        } else {
            Ok(row)
        }
    }
}

pub(super) fn is_foreign_code(code: &str, book_currency: &str) -> bool {
    !code.trim().is_empty()
        && !book_currency.trim().is_empty()
        && !code.trim().eq_ignore_ascii_case(book_currency.trim())
}

pub(super) fn format_rate(
    from_currency: &str,
    to_currency: &str,
    rate: Decimal,
    rate_type: Option<&str>,
) -> String {
    let rate_text = f::decimal(rate);
    match rate_type.filter(|s| !s.is_empty()) {
        Some(rt) => format!("1 {from_currency} = {rate_text} {to_currency} ({rt})"),
        None => format!("1 {from_currency} = {rate_text} {to_currency}"),
    }
}

#[derive(Template)]
#[template(
    source = r#"<div class="tabular-nums"><div>{{ primary }}</div><div class="text-xs text-ink-muted">{{ secondary }}</div></div>"#,
    ext = "html"
)]
struct DualCell<'a> {
    primary: &'a str,
    secondary: &'a str,
}

pub(super) fn dual_money_cell(
    txn: Money,
    txn_currency: &str,
    txn_units: i16,
    func: Option<Money>,
    book_figures: &Figures,
) -> Result<Html> {
    let txn_fig = book_figures.for_document(txn_currency, txn_units);
    let primary = txn_fig.beside(&txn_fig.money(txn));
    if !is_foreign_code(txn_currency, &book_figures.currency) {
        return f::tabular(&primary);
    }
    match func {
        Some(func_money) => {
            let secondary = book_figures.beside(&book_figures.money(func_money));
            render(DualCell {
                primary: &primary,
                secondary: &secondary,
            })
        }
        None => f::tabular(&primary),
    }
}

pub(super) fn dual_decimal_cell(
    txn: Decimal,
    txn_currency: &str,
    txn_units: i16,
    func: Decimal,
    book_figures: &Figures,
) -> Result<Html> {
    let txn_fig = book_figures.for_document(txn_currency, txn_units);
    let primary = txn_fig.beside(&txn_fig.decimal(txn));
    if !is_foreign_code(txn_currency, &book_figures.currency) {
        return f::tabular(&primary);
    }
    let secondary = book_figures.beside(&book_figures.decimal(func));
    render(DualCell {
        primary: &primary,
        secondary: &secondary,
    })
}

pub(super) fn dual_fact_text(
    txn: Money,
    txn_currency: &str,
    txn_units: i16,
    func: Option<Money>,
    book_figures: &Figures,
) -> String {
    let txn_fig = book_figures.for_document(txn_currency, txn_units);
    let primary = txn_fig.beside(&txn_fig.money(txn));
    if !is_foreign_code(txn_currency, &book_figures.currency) {
        return primary;
    }
    match func {
        Some(func_money) => format!(
            "{primary} ({})",
            book_figures.beside(&book_figures.money(func_money))
        ),
        None => primary,
    }
}

pub(super) fn dual_decimal_fact_text(
    txn: Decimal,
    txn_currency: &str,
    txn_units: i16,
    func: Option<Decimal>,
    book_figures: &Figures,
) -> String {
    let txn_fig = book_figures.for_document(txn_currency, txn_units);
    let primary = txn_fig.beside(&txn_fig.decimal(txn));
    if !is_foreign_code(txn_currency, &book_figures.currency) {
        return primary;
    }
    match func {
        Some(func_amt) => format!(
            "{primary} ({})",
            book_figures.beside(&book_figures.decimal(func_amt))
        ),
        None => primary,
    }
}

pub(super) fn fx_gain_loss_label_value(
    fx: Money,
    book_figures: &Figures,
) -> Option<(&'static str, String)> {
    let amt = fx.amount();
    if amt.is_zero() {
        return None;
    }
    let units = book_figures.units().or_else(|| MinorUnits::new(2))?;
    let abs_money = Money::new(amt.abs(), units).ok()?;
    let label = if amt > Decimal::ZERO {
        "Realized FX gain"
    } else {
        "Realized FX loss"
    };
    Some((label, book_figures.beside(&abs_money.display(Some(units)))))
}
