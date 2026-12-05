//! Manual journal creation and correction draft state, live rate lookup,
//! and book-currency balancing.
use super::super::{error_text, view, Pages, Read, Refusal};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::params;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

/// Maximum lines held in the manual journal dialog. Larger journals use the
/// `finance.ledger.journal.submit` contract directly.
pub(super) const MAX_LINES: usize = 12;
const MAX_FORM_FIELDS: usize = 512;

#[derive(Clone, Debug, Deserialize)]
pub(super) struct RateTypeOption {
    pub code: String,
    pub name: String,
    pub active: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Debit,
    Credit,
}

impl Side {
    fn other(self) -> Self {
        match self {
            Self::Debit => Self::Credit,
            Self::Credit => Self::Debit,
        }
    }
}

/// One active dimension the journal dialog can assign, with its active values.
#[derive(Clone, Debug)]
pub(super) struct DimensionOffer {
    pub id: i64,
    pub name: String,
    pub values: Vec<DimensionValueOffer>,
}

#[derive(Clone, Debug)]
pub(super) struct DimensionValueOffer {
    pub id: i64,
    pub name: String,
    pub code: String,
}

#[derive(Clone, Default)]
pub(super) struct LineDraft {
    pub account: String,
    pub currency: String,
    pub rate_type: String,
    pub rate: String,
    pub rate_note: String,
    pub rate_manual: bool,
    pub debit: String,
    pub credit: String,
    pub description: String,
    /// Selected value id for each dimension offered on the dialog, keyed by dimension id.
    pub tags: BTreeMap<i64, String>,
}

impl LineDraft {
    pub(super) fn for_book(book_currency: &str) -> Self {
        Self {
            currency: book_currency.to_owned(),
            ..Self::default()
        }
    }

    pub(super) fn is_foreign(&self, book_currency: &str) -> bool {
        let code = self.currency.trim();
        !code.is_empty() && !code.eq_ignore_ascii_case(book_currency)
    }

    fn amount(&self, side: Side) -> &str {
        match side {
            Side::Debit => self.debit.trim(),
            Side::Credit => self.credit.trim(),
        }
    }

    fn set(&mut self, side: Side, text: &str) {
        match side {
            Side::Debit => self.debit = text.to_owned(),
            Side::Credit => self.credit = text.to_owned(),
        }
    }

    pub(super) fn no_amount(&self) -> bool {
        self.debit.trim().is_empty() && self.credit.trim().is_empty()
    }

    fn clear_fx(&mut self) {
        self.rate_type.clear();
        self.rate.clear();
        self.rate_note.clear();
        self.rate_manual = false;
    }

    /// Parses one side of this line into its book-currency `Money` equivalent.
    fn book_side(
        &self,
        side: Side,
        book_currency: &str,
        units: crate::MinorUnits,
        currencies: &view::CurrencyOptions,
    ) -> std::result::Result<Option<crate::Money>, ()> {
        let text = self.amount(side);
        if text.is_empty() {
            return Ok(None);
        }
        if !self.is_foreign(book_currency) {
            return crate::Money::parse(text, units)
                .map(|m| m.is_positive().then_some(m))
                .map_err(|_| ());
        }
        let txn_units = currencies
            .minor_units(self.currency.trim())
            .unwrap_or(crate::MinorUnits(crate::MinorUnits::MAX));
        let txn = crate::Money::parse(text, txn_units).map_err(|_| ())?;
        if !txn.is_positive() {
            return Err(());
        }
        let rate = crate::exchange_rates::parse_rate_text(&self.rate)
            .and_then(crate::exchange_rates::validate_rate_value)
            .map_err(|_| ())?;
        crate::Money::convert(txn.amount(), rate, units)
            .map(|m| m.is_positive().then_some(m))
            .map_err(|_| ())
    }

    /// The one positive book-currency amount on this line, when it carries
    /// exactly one valid side.
    pub(super) fn single_book(
        &self,
        book_currency: &str,
        units: crate::MinorUnits,
        currencies: &view::CurrencyOptions,
    ) -> Option<(Side, crate::Money)> {
        let side = match (
            self.amount(Side::Debit).is_empty(),
            self.amount(Side::Credit).is_empty(),
        ) {
            (false, true) => Side::Debit,
            (true, false) => Side::Credit,
            _ => return None,
        };
        self.book_side(side, book_currency, units, currencies)
            .ok()
            .flatten()
            .map(|money| (side, money))
    }
}

/// The opposite amount the dialog filled in to balance a two-line journal.
#[derive(Clone)]
struct Fill {
    line: usize,
    side: Side,
    amount: String,
}

/// The journal a correction dialog withdraws when it is submitted.
pub(super) struct Replaces {
    pub id: i64,
    pub number: i64,
}

/// What "Fill difference" would put on a line: the side and book amount that
/// balance the other lines.
pub(super) struct Balancing {
    pub side: Side,
    pub money: crate::Money,
}

/// The new-journal dialog's values and what the ledger said about them.
pub(super) struct Draft {
    pub book_currency: String,
    pub date: String,
    pub description: String,
    pub reference: String,
    pub reason: String,
    pub replaces: Option<Replaces>,
    pub note: String,
    pub units: crate::MinorUnits,
    pub lines: Vec<LineDraft>,
    /// Active dimensions the dialog offers, in display order.
    pub dimension_ids: Vec<i64>,
    pub refusal: Refusal,
    pub sent: Vec<usize>,
    pub notice: String,
    fill: Option<Fill>,
    declined: Option<String>,
    pub replacing: Option<usize>,
}

impl Draft {
    pub(super) fn new(today: String, book_currency: String, units: crate::MinorUnits) -> Self {
        let first = LineDraft::for_book(&book_currency);
        let second = LineDraft::for_book(&book_currency);
        Self {
            book_currency,
            date: today,
            description: String::new(),
            reference: String::new(),
            reason: String::new(),
            replaces: None,
            note: String::new(),
            units,
            lines: vec![first, second],
            dimension_ids: Vec::new(),
            refusal: Refusal::default(),
            sent: Vec::new(),
            notice: String::new(),
            fill: None,
            declined: None,
            replacing: None,
        }
    }

    pub(super) fn from_journal(
        journal: &view::Journal,
        book_currency: String,
        units: crate::MinorUnits,
        accounts: &[view::Account],
        currencies: &view::CurrencyOptions,
        replaces: bool,
    ) -> Self {
        let shown = |text: &str, u: crate::MinorUnits| {
            let amount = view::decimal(text);
            if amount.is_zero() {
                String::new()
            } else {
                let places = usize::from(u.get());
                format!("{amount:.places$}")
            }
        };
        let mut gone = false;
        let mut lines: Vec<LineDraft> = journal
            .lines
            .iter()
            .map(|line| {
                let active = accounts
                    .iter()
                    .any(|a| a.id == line.account_id && a.postable());
                gone |= !active;
                let code = if line.transaction_currency_code.is_empty() {
                    book_currency.clone()
                } else {
                    line.transaction_currency_code.clone()
                };
                let foreign = !code.eq_ignore_ascii_case(&book_currency);
                let line_units = if foreign {
                    currencies
                        .minor_units(&code)
                        .unwrap_or(crate::MinorUnits(crate::MinorUnits::MAX))
                } else {
                    units
                };
                let (debit, credit) = if foreign {
                    (
                        shown(&line.transaction_debit, line_units),
                        shown(&line.transaction_credit, line_units),
                    )
                } else {
                    (shown(&line.debit, units), shown(&line.credit, units))
                };
                LineDraft {
                    account: if active {
                        line.account_id.to_string()
                    } else {
                        String::new()
                    },
                    currency: code,
                    rate_type: String::new(),
                    rate: if foreign {
                        line.exchange_rate.clone()
                    } else {
                        String::new()
                    },
                    rate_note: String::new(),
                    rate_manual: foreign,
                    debit,
                    credit,
                    description: line.description.clone().unwrap_or_default(),
                    tags: line
                        .dimensions
                        .iter()
                        .map(|tag| (tag.dimension_id, tag.value_id.to_string()))
                        .collect(),
                }
            })
            .collect();
        while lines.len() < 2 {
            lines.push(LineDraft::for_book(&book_currency));
        }
        let mut draft = Self::new(journal.entry_date.clone(), book_currency, units);
        draft.description = journal.description.clone();
        draft.reference = journal.reference.clone().unwrap_or_default();
        draft.lines = lines;
        if replaces {
            draft.replaces = Some(Replaces {
                id: journal.id,
                number: journal.journal_number,
            });
        }
        if !replaces {
            draft.note = format!(
                "Started from journal {}, which is {}. It needs its own approval.",
                journal.journal_number, journal.status
            );
        }
        if gone {
            if !draft.note.is_empty() {
                draft.note.push(' ');
            }
            draft.note.push_str(
                "A line uses an account that is no longer active. Choose another account for it.",
            );
        }
        draft
    }

    pub(super) fn suggest(&mut self, before: &[LineDraft], currencies: &view::CurrencyOptions) {
        if self.lines.len() != 2 {
            self.fill = None;
            return;
        }
        let mut withdrawn = None;
        if let Some(fill) = self.fill.take() {
            let shown = self.lines[fill.line].amount(fill.side).to_owned();
            if shown == fill.amount && !self.lines[fill.line].is_foreign(&self.book_currency) {
                self.lines[fill.line].set(fill.side, "");
                withdrawn = Some(fill.line);
            }
        }
        for source in 0..2 {
            let target = 1 - source;
            if self.lines[target].is_foreign(&self.book_currency) {
                continue;
            }
            let Some((side, money)) =
                self.lines[source].single_book(&self.book_currency, self.units, currencies)
            else {
                continue;
            };
            let amount = money.shown(self.units);
            let was_empty = withdrawn == Some(target)
                || match before.get(target) {
                    Some(line) => line.no_amount(),
                    None => true,
                };
            if !was_empty && self.lines[target].no_amount() {
                self.declined = Some(amount);
                continue;
            }
            if !was_empty
                || !self.lines[target].no_amount()
                || self.lines[target].account.is_empty()
                || self.declined.as_deref() == Some(amount.as_str())
            {
                continue;
            }
            self.lines[target].set(side.other(), &amount);
            self.fill = Some(Fill {
                line: target,
                side: side.other(),
                amount,
            });
            self.declined = None;
            return;
        }
    }

    pub(super) fn balancing(
        &self,
        line: usize,
        currencies: &view::CurrencyOptions,
    ) -> std::result::Result<Balancing, String> {
        if self
            .lines
            .get(line)
            .is_some_and(|l| l.is_foreign(&self.book_currency))
        {
            return Err(format!(
                "Fill difference works on {} (book currency) lines only.",
                self.book_currency
            ));
        }
        let mut difference = Decimal::ZERO;
        for (i, other) in self.lines.iter().enumerate().filter(|(i, _)| *i != line) {
            for (side, sign) in [(Side::Debit, Decimal::ONE), (Side::Credit, -Decimal::ONE)] {
                if other.amount(side).is_empty() {
                    continue;
                }
                match other.book_side(side, &self.book_currency, self.units, currencies) {
                    Ok(Some(money)) => difference += sign * money.amount(),
                    Ok(None) | Err(()) => {
                        return Err(format!(
                            "Line {} needs a valid amount and rate before filling the difference.",
                            i + 1
                        ));
                    }
                }
            }
        }
        let side = if difference.is_sign_negative() {
            Side::Debit
        } else {
            Side::Credit
        };
        match crate::Money::new(difference.abs(), self.units) {
            Ok(money) if money.is_positive() => Ok(Balancing { side, money }),
            Ok(_) => Err("The other lines already balance. There is no difference to fill.".into()),
            Err(_) => Err("The difference cannot be held by the book.".into()),
        }
    }

    pub(super) fn fill_difference(&mut self, line: usize, currencies: &view::CurrencyOptions) {
        self.refusal = Refusal::default();
        self.notice.clear();
        let asked = self.replacing.take() == Some(line);
        if self.lines.len() < 3 || line >= self.lines.len() {
            return;
        }
        let balancing = match self.balancing(line, currencies) {
            Ok(balancing) => balancing,
            Err(text) => {
                self.notice = text;
                return;
            }
        };
        let amount = balancing.money.shown(self.units);
        let current = &self.lines[line];
        if current.amount(balancing.side) == amount
            && current.amount(balancing.side.other()).is_empty()
        {
            return;
        }
        if !current.no_amount() && !asked {
            self.replacing = Some(line);
            return;
        }
        self.lines[line].set(balancing.side, &amount);
        self.lines[line].set(balancing.side.other(), "");
    }

    pub(super) fn suggested(&self, line: usize, side: Side) -> bool {
        self.fill
            .as_ref()
            .is_some_and(|fill| fill.line == line && fill.side == side)
    }

    /// Reads every `journal[...]` field from the live event payload without
    /// hitting `params::form_values_checked`'s 64-field cap. Returns whether
    /// `entry_date` changed.
    pub(super) fn read(&mut self, value: &Value) -> Result<bool> {
        let fields = read_form_fields(value, "journal")?;
        let get = |key: &str| fields.get(key).cloned().unwrap_or_default();
        let prev_date = self.date.clone();
        self.date = get("entry_date");
        self.description = get("description");
        self.reference = get("reference");
        self.reason = get("reason");
        for (i, line) in self.lines.iter_mut().enumerate() {
            let prev_currency = line.currency.trim().to_ascii_uppercase();
            let prev_rate_type = line.rate_type.clone();
            let prev_rate = line.rate.clone();

            line.account = get(&format!("line{i}_account"));
            let posted_currency = get(&format!("line{i}_currency"))
                .trim()
                .to_ascii_uppercase();
            line.currency = if posted_currency.is_empty() {
                self.book_currency.clone()
            } else {
                posted_currency
            };
            line.debit = get(&format!("line{i}_debit"));
            line.credit = get(&format!("line{i}_credit"));
            line.description = get(&format!("line{i}_description"));
            line.tags.clear();
            for id in &self.dimension_ids {
                let posted = get(&format!("line{i}_dim_{id}"));
                if !posted.trim().is_empty() {
                    line.tags.insert(*id, posted);
                }
            }

            if !line.is_foreign(&self.book_currency) {
                line.clear_fx();
            } else if line.currency != prev_currency {
                line.rate_manual = false;
                line.rate.clear();
                line.rate_note.clear();
            } else {
                let posted_rate_type = fields
                    .get(&format!("line{i}_rate_type"))
                    .cloned()
                    .unwrap_or_else(|| line.rate_type.clone());
                let posted_rate = fields
                    .get(&format!("line{i}_rate"))
                    .cloned()
                    .unwrap_or_else(|| line.rate.clone());
                if posted_rate_type != prev_rate_type {
                    line.rate_type = posted_rate_type;
                    line.rate_note.clear();
                    if line.rate_type.is_empty() {
                        line.rate_manual = true;
                        line.rate = posted_rate;
                    } else {
                        line.rate_manual = false;
                    }
                } else if posted_rate != prev_rate {
                    line.rate = posted_rate;
                    line.rate_manual = true;
                    line.rate_type.clear();
                    line.rate_note.clear();
                }
            }
        }
        self.refusal = Refusal::default();
        self.notice.clear();
        self.replacing = None;
        Ok(self.date.trim() != prev_date.trim())
    }

    /// Looks up effective company exchange rates for any foreign-currency line
    /// whose currency, rate type, or journal date changed (unless the user
    /// manually overrode the rate).
    pub(super) async fn refresh_rates(
        &mut self,
        pages: &Pages,
        db: &mut Db,
        scope: &Scope,
        rate_types: &[RateTypeOption],
        date_changed: bool,
        prev_lines: &[LineDraft],
    ) -> Result<()> {
        let default_type = rate_types
            .iter()
            .find(|t| t.active && t.code == "spot")
            .or_else(|| rate_types.iter().find(|t| t.active))
            .map(|t| t.code.clone());
        let date = self.date.trim().to_owned();
        if date.is_empty() {
            return Ok(());
        }
        for (i, line) in self.lines.iter_mut().enumerate() {
            if !line.is_foreign(&self.book_currency) || line.rate_manual {
                continue;
            }
            if line.rate_type.is_empty() {
                match &default_type {
                    Some(code) => line.rate_type = code.clone(),
                    None => {
                        line.rate_manual = true;
                        continue;
                    }
                }
            }
            let prev = prev_lines.get(i);
            let needs_lookup = date_changed
                || prev.is_none_or(|p| {
                    !p.currency.eq_ignore_ascii_case(&line.currency)
                        || p.rate_type != line.rate_type
                })
                || (line.rate.is_empty() && line.rate_note.is_empty());
            if !needs_lookup {
                continue;
            }
            let code = line.currency.trim().to_ascii_uppercase();
            match pages
                .read(
                    db,
                    scope,
                    "finance.ledger.exchange_rate.lookup",
                    json!({
                        "from_currency": code,
                        "to_currency": self.book_currency,
                        "rate_type": line.rate_type,
                        "as_of_date": date,
                    }),
                )
                .await?
            {
                Read::Found(v) => {
                    let rate = v["rate"].as_str().unwrap_or_default().to_owned();
                    let effective = v["effective_date"].as_str().unwrap_or_default();
                    let type_name = v["rate_type_name"].as_str().unwrap_or(&line.rate_type);
                    line.rate_note = format!(
                        "{type_name} rate from {} (1 {code} = {rate} {})",
                        crate::dates::display_text(effective),
                        self.book_currency
                    );
                    line.rate = rate;
                }
                _ => {
                    let type_name = rate_types
                        .iter()
                        .find(|t| t.code == line.rate_type)
                        .map_or(line.rate_type.as_str(), |t| t.name.as_str());
                    line.rate.clear();
                    line.rate_note = format!(
                        "No {type_name} rate on or before {}. Enter an exchange rate.",
                        crate::dates::display_text(&date)
                    );
                }
            }
        }
        Ok(())
    }

    pub(super) fn input(&mut self) -> Value {
        self.sent.clear();
        let mut lines = Vec::new();
        for (i, line) in self.lines.iter().enumerate() {
            if line.account.is_empty()
                && line.debit.trim().is_empty()
                && line.credit.trim().is_empty()
                && line.description.trim().is_empty()
                && !line.is_foreign(&self.book_currency)
            {
                continue;
            }
            let mut out = json!({});
            if let Ok(account) = line.account.parse::<i64>() {
                out["account_id"] = json!(account);
            } else {
                out["account_id"] = json!(0);
            }
            if line.is_foreign(&self.book_currency) {
                out["transaction_currency_code"] = json!(line.currency.trim().to_ascii_uppercase());
                if !line.rate.trim().is_empty() {
                    out["exchange_rate"] = json!(line.rate.trim());
                } else if !line.rate_type.is_empty() {
                    out["rate_type"] = json!(line.rate_type);
                }
                if !line.debit.trim().is_empty() {
                    out["transaction_debit"] = json!(line.debit.trim());
                }
                if !line.credit.trim().is_empty() {
                    out["transaction_credit"] = json!(line.credit.trim());
                }
            } else {
                if !line.debit.trim().is_empty() {
                    out["debit"] = json!(line.debit.trim());
                }
                if !line.credit.trim().is_empty() {
                    out["credit"] = json!(line.credit.trim());
                }
            }
            if !line.description.trim().is_empty() {
                out["description"] = json!(line.description.trim());
            }
            let dimensions: Vec<Value> = line
                .tags
                .iter()
                .filter_map(|(dimension_id, value)| {
                    let value_id = value.parse::<i64>().ok()?;
                    (value_id > 0).then_some(json!({
                        "dimension_id": dimension_id,
                        "value_id": value_id,
                    }))
                })
                .collect();
            if !dimensions.is_empty() {
                out["dimensions"] = json!(dimensions);
            }
            lines.push(out);
            self.sent.push(i);
        }
        let mut input = json!({
            "entry_date": self.date,
            "description": self.description.trim(),
            "lines": lines,
        });
        if !self.reference.trim().is_empty() {
            input["reference"] = json!(self.reference.trim());
        }
        if let Some(replaces) = &self.replaces {
            input["journal_id"] = json!(replaces.id);
            if !self.reason.trim().is_empty() {
                input["reason"] = json!(self.reason.trim());
            }
        }
        input
    }

    pub(super) fn line_errors(&self, line: usize, fields: &[&str]) -> Vec<String> {
        let Some(sent) = self.sent.iter().position(|&i| i == line) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for field in fields {
            if let Some(messages) = self.refusal.fields.get(&format!("lines.{sent}.{field}")) {
                for message in messages {
                    out.push(error_text(field, message));
                }
            }
        }
        out
    }

    pub(super) fn book_totals(
        &self,
        currencies: &view::CurrencyOptions,
    ) -> (Decimal, Decimal, bool) {
        let mut debits = Decimal::ZERO;
        let mut credits = Decimal::ZERO;
        let mut pending_fx = false;
        for line in &self.lines {
            for (side, acc) in [(Side::Debit, &mut debits), (Side::Credit, &mut credits)] {
                if line.amount(side).is_empty() {
                    continue;
                }
                match line.book_side(side, &self.book_currency, self.units, currencies) {
                    Ok(Some(money)) => *acc += money.amount(),
                    Ok(None) => {}
                    Err(()) => {
                        if line.is_foreign(&self.book_currency) {
                            pending_fx = true;
                        } else {
                            *acc += view::decimal(line.amount(side));
                        }
                    }
                }
            }
        }
        (debits, credits, pending_fx)
    }
}

fn read_form_fields(payload: &Value, form: &str) -> Result<HashMap<String, String>> {
    let Some(object) = payload.as_object() else {
        return Ok(HashMap::new());
    };
    let mut out = HashMap::new();
    for (key, value) in object {
        let Some(field) = key
            .strip_prefix(form)
            .and_then(|rest| rest.strip_prefix('['))
            .and_then(|rest| rest.strip_suffix(']'))
        else {
            continue;
        };
        let Some(text) = value.as_str() else {
            continue;
        };
        if out.len() >= MAX_FORM_FIELDS {
            break;
        }
        if text.len() > params::FIELD_LIMIT && text.chars().count() > params::FIELD_LIMIT {
            return Err(Error::refused(format!(
                "The “{field}” field is too long (maximum {} characters). Your draft is kept. Shorten the text and try again.",
                params::FIELD_LIMIT
            )));
        }
        out.insert(field.to_owned(), text.to_owned());
    }
    Ok(out)
}
