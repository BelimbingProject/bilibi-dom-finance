//! What the pages read back from the ledger's read contracts. The contracts
//! answer JSON; these are the pages' own typed copies of the fields they show.
use bilibi_ui::Choice;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use std::str::FromStr;

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct BookRow {
    pub currency_code: String,
    pub minor_units: u8,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct BookCurrency {
    pub currency_name: Option<String>,
    pub standard_minor_units: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Change {
    pub controlled: Option<bool>,
    pub required: Option<bool>,
    pub people: Option<i16>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct BookState {
    pub book: Option<BookRow>,
    /// Null until the book is opened.
    #[serde(default)]
    pub currency: Option<BookCurrency>,
    pub controlled_bookkeeping: Option<Change>,
    pub duty_separation: Option<Change>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Account {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub account_type: String,
    pub parent_id: Option<i64>,
    pub is_group: bool,
    pub active: bool,
    pub retained_earnings: bool,
}
impl Account {
    /// Whether an entry may name it: an active account, never a group.
    pub(crate) fn postable(&self) -> bool {
        self.active && !self.is_group
    }
}

/// One row of the chart's figures: an account's own `balance`, or a group's
/// `total` over the accounts under it, never both.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ChartRow {
    pub id: i64,
    pub balance: Option<String>,
    pub total: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ChartBalances {
    pub minor_units: u8,
    pub rows: Vec<ChartRow>,
}

/// What applying a starter chart would create, as the contract previews it.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct TemplateRow {
    pub code: String,
    pub name: String,
    pub account_type: String,
    pub is_group: bool,
    pub parent_code: Option<String>,
    pub retained_earnings: bool,
}

/// An optional part of a starter chart; `chosen` is whether the review being
/// shown includes its rows.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct TemplateSection {
    pub key: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub chosen: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct TemplateSummary {
    pub key: String,
    pub name: String,
    pub description: String,
    pub groups: usize,
    pub accounts: usize,
    pub applicable: bool,
}

/// What a module would wire from a starter chart, or wired: its own lines for
/// the review and the result.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct DefaultsReport {
    pub module: String,
    #[serde(default)]
    pub applied: Vec<String>,
    #[serde(default)]
    pub skipped: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Owner {
    pub module: String,
    /// `document:12`: which of the owner's records posted the entry.
    pub record: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Line {
    pub line_number: i32,
    pub account_id: i64,
    pub debit: String,
    pub credit: String,
    #[serde(default)]
    pub transaction_currency_code: String,
    #[serde(default)]
    pub exchange_rate: String,
    #[serde(default)]
    pub transaction_debit: String,
    #[serde(default)]
    pub transaction_credit: String,
    pub description: Option<String>,
    #[serde(default)]
    pub dimensions: Vec<LineDimension>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct LineDimension {
    pub dimension_id: i64,
    pub value_id: i64,
    pub dimension_name: String,
    pub value_name: String,
}

fn default_currency_units() -> u8 {
    2
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct CurrencyOptions {
    #[serde(default)]
    pub reference: String,
    #[serde(default)]
    pub currencies: Vec<CurrencyOption>,
}
impl CurrencyOptions {
    pub(crate) fn listed(&self) -> bool {
        self.reference == "iso4217"
    }
    pub(crate) fn choices(&self) -> Vec<Choice> {
        self.currencies.iter().map(CurrencyOption::choice).collect()
    }
    pub(crate) fn minor_units(&self, code: &str) -> Option<crate::MinorUnits> {
        self.currencies
            .iter()
            .find(|c| c.code.eq_ignore_ascii_case(code))
            .and_then(|c| crate::MinorUnits::new(i64::from(c.minor_units)))
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct CurrencyOption {
    pub code: String,
    pub name: String,
    #[serde(default)]
    pub common_names: Vec<String>,
    #[serde(default = "default_currency_units")]
    pub minor_units: u8,
}
impl CurrencyOption {
    /// Mirrors Core Currency's `Currency::choice`: ISO code and name with the
    /// primary common name in the label and extra common names in the muted
    /// detail, so typing "RMB" or "RM" finds CNY and MYR.
    pub(crate) fn choice(&self) -> Choice {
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

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Entry {
    pub id: i64,
    pub entry_number: i64,
    pub entry_date: String,
    pub description: String,
    pub reference: Option<String>,
    pub currency_code: String,
    pub reverses_entry_id: Option<i64>,
    pub owner: Option<Owner>,
    pub posted_by_user_id: i64,
    pub posted_by_impersonator_id: Option<i64>,
    pub posted_at: String,
    pub reversed_by_entry_id: Option<i64>,
    #[serde(default)]
    pub request_number: Option<i64>,
    #[serde(default)]
    pub late_recording: Option<LateRecording>,
    #[serde(default)]
    pub opening: bool,
    /// Posted by the import path. Absent on an older read, which is a hand entry.
    #[serde(default)]
    pub copied: bool,
    pub lines: Vec<Line>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Decision {
    pub event: String,
    pub reason: Option<String>,
    pub entry_id: Option<i64>,
    pub actor_user_id: i64,
    pub actor_impersonator_id: Option<i64>,
    pub occurred_at: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub(crate) struct SubmissionRule {
    pub requires_approval: bool,
    pub can_post_directly: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Journal {
    pub id: i64,
    pub journal_number: i64,
    pub entry_date: String,
    pub description: String,
    pub reference: Option<String>,
    pub currency_code: String,
    pub submitted_by_user_id: i64,
    pub submitted_by_impersonator_id: Option<i64>,
    pub submitted_at: String,
    pub status: String,
    pub decision: Option<Decision>,
    pub replaces_journal_id: Option<i64>,
    pub replaced_by_journal_id: Option<i64>,
    pub replaces_journal_number: Option<i64>,
    pub replaced_by_journal_number: Option<i64>,
    #[serde(default)]
    pub opening: bool,
    #[serde(default)]
    pub approval_request_id: Option<i64>,
    #[serde(default)]
    pub can_approve_here: bool,
    #[serde(default)]
    pub can_reject_here: bool,
    #[serde(default)]
    pub decide_in_workflow: bool,
    pub lines: Vec<Line>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Period {
    pub id: i64,
    pub start_date: String,
    pub end_date: String,
    pub status: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Year {
    pub id: i64,
    pub start_date: String,
    pub end_date: String,
    pub status: String,
    pub closing_entry_id: Option<i64>,
    pub periods: Vec<Period>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct TrialRow {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub account_type: String,
    pub debits: String,
    pub credits: String,
    pub debit_balance: String,
    pub credit_balance: String,
    /// One set of figures per breakdown column; empty without a breakdown.
    #[serde(default)]
    pub cells: Vec<TrialFigures>,
}

/// An account's or a column's figures on the dimensional trial balance.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct TrialFigures {
    pub debit_balance: String,
    pub credit_balance: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct TrialColumn {
    pub value_code: Option<String>,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct TrialNarrowing {
    pub dimension: TrialDimension,
    pub values: Vec<TrialDimension>,
    pub include_untagged: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct TrialDimension {
    pub name: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct TrialView {
    #[serde(default)]
    pub filters: Vec<TrialNarrowing>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct TrialBalance {
    pub as_of: String,
    pub through_entry_number: i64,
    pub currency_code: String,
    pub minor_units: u8,
    pub rows: Vec<TrialRow>,
    pub total_debit: String,
    pub total_credit: String,
    #[serde(default)]
    pub columns: Vec<TrialColumn>,
    #[serde(default)]
    pub column_totals: Vec<TrialFigures>,
    #[serde(default)]
    pub view: TrialView,
}

/// Reads a contract answer into a page type; anything else is a contract the
/// page does not understand, which only a mismatched build can produce.
pub(crate) fn parse<T: for<'de> Deserialize<'de>>(value: Value) -> Option<T> {
    serde_json::from_value(value).ok()
}

/// An amount written with the book's decimal places, as a person reads it.
pub(crate) fn amount(text: &str, minor_units: u8) -> String {
    match Decimal::from_str(text) {
        Ok(value) => crate::MinorUnits::new(i64::from(minor_units))
            .and_then(|units| {
                crate::Money::new(value, units)
                    .ok()
                    .map(|money| money.display(units))
            })
            .unwrap_or_else(|| text.to_owned()),
        Err(_) => text.to_owned(),
    }
}

/// The amount, or a dash when it is zero (a trial balance column holds one side).
pub(crate) fn amount_or_dash(text: &str, minor_units: u8) -> String {
    match Decimal::from_str(text) {
        Ok(value) if value.is_zero() => "—".to_owned(),
        _ => amount(text, minor_units),
    }
}

pub(crate) fn decimal(text: &str) -> Decimal {
    Decimal::from_str(text).unwrap_or_default()
}

/// An account as a person names it: the name first, then its code
/// ("Bank Accounts · bank-accounts"), for a select option or a sentence.
/// `super::account_name` is the same in HTML, with the code in muted italics.
pub(crate) fn account_label(account: &Account) -> String {
    format!("{} · {}", account.name, account.code)
}

/// An account as a combobox choice: the name, with the code drawn muted and
/// italic after it by the shared control.
pub(crate) fn account_choice(account: &Account) -> Choice {
    Choice::new(&account.name, account.id.to_string()).detail(&account.code)
}

/// Accounts in the order a name-first list reads: by name, then by code.
pub(crate) fn by_name<'a>(accounts: impl Iterator<Item = &'a Account>) -> Vec<&'a Account> {
    let mut list: Vec<&Account> = accounts.collect();
    list.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.code.cmp(&b.code))
    });
    list
}

/// A word for the account type in the plain form people say it.
pub(crate) fn type_label(account_type: &str) -> &'static str {
    match account_type {
        "asset" => "Asset",
        "liability" => "Liability",
        "equity" => "Equity",
        "income" => "Income",
        "expense" => "Expense",
        _ => "Other",
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct LateRecording {
    pub days: i32,
    pub review: Option<LateReview>,
}
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct LateReview {
    pub reason: String,
    pub reviewed_by_user_id: i64,
    pub reviewed_by_impersonator_id: Option<i64>,
    pub reviewed_at: String,
}
