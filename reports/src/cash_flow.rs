//! Statement of cash flows (MFRS 107 / IAS 7, indirect method) and per-account
//! cash flow classification rules. Every figure comes from `Ledger` facade
//! totals and entry evidence at one `through_entry_number`, reconciled to
//! opening and closing `CashPosition` balances.
use crate::statement::add;
use crate::{
    authorize, balance, cash_flow_engine, cash_flow_evidence, flow, json, layout, periods_checked,
    Header, Period, Read, Reports, ReportsError, Result, CASH_FLOW_CLASSIFICATIONS, VIEW,
};
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::{Account, AccountType, Entry, Money, TotalsQuery};
use bilibi_party_ids::OrganisationId;
use bilibi_settings::Target;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use tokio_postgres::GenericClient;

const CODE_LIMIT: usize = 50;

/// How an account's movement is treated on the indirect statement of cash flows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CashFlowClassification {
    OperatingWorkingCapital,
    NonCashAdjustment,
    Investing,
    Financing,
    CashAndCashEquivalents,
    Excluded,
}

impl CashFlowClassification {
    pub const ALL: [Self; 6] = [
        Self::OperatingWorkingCapital,
        Self::NonCashAdjustment,
        Self::Investing,
        Self::Financing,
        Self::CashAndCashEquivalents,
        Self::Excluded,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OperatingWorkingCapital => "operating_working_capital",
            Self::NonCashAdjustment => "non_cash_adjustment",
            Self::Investing => "investing",
            Self::Financing => "financing",
            Self::CashAndCashEquivalents => "cash_and_cash_equivalents",
            Self::Excluded => "excluded",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OperatingWorkingCapital => "Operating working capital",
            Self::NonCashAdjustment => "Non-cash adjustment",
            Self::Investing => "Investing",
            Self::Financing => "Financing",
            Self::CashAndCashEquivalents => "Cash and cash equivalents",
            Self::Excluded => "Excluded",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|item| item.as_str() == value.trim())
    }
}

/// Whether a cash flow row aggregates gross receipts, gross payments, or a
/// net adjustment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CashFlowDirection {
    Net,
    Receipt,
    Payment,
}

/// One account line inside operating adjustments, working capital, investing,
/// or financing activities, signed by its cash effect (credits less debits).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CashFlowRow {
    pub account_id: i64,
    pub code: String,
    pub name: String,
    pub account_type: AccountType,
    pub parent_id: Option<i64>,
    pub active: bool,
    pub classification: CashFlowClassification,
    pub direction: CashFlowDirection,
    pub amounts: Vec<Money>,
}

/// An account causing a non-zero difference between net change in cash from
/// activities and actual change in Cash position.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CashFlowDifference {
    pub account_id: i64,
    pub code: String,
    pub name: String,
    pub account_type: AccountType,
    pub classification: CashFlowClassification,
    pub reason: String,
    pub amounts: Vec<Money>,
}

/// A compound entry in the report window whose postings do not establish gross
/// cash allocation across investing, financing, and non-cash offsets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CashFlowAmbiguousEntry {
    pub entry_id: i64,
    pub entry_number: i64,
    #[serde(serialize_with = "crate::as_text")]
    pub entry_date: Date,
    pub description: String,
    pub reason: String,
    pub amounts: Vec<Money>,
}

/// Effective cash flow classification for one row of the company's chart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AccountCashFlowClassification {
    pub account_id: i64,
    pub code: String,
    pub name: String,
    pub account_type: AccountType,
    pub is_group: bool,
    pub active: bool,
    pub classification: CashFlowClassification,
    pub default_classification: CashFlowClassification,
    pub configured: bool,
}

/// Statement of cash flows (indirect method, MFRS 107 / IAS 7) for one to
/// four periods at one `through_entry_number`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CashFlow {
    #[serde(flatten)]
    pub header: Header,
    pub unmatched_codes: Vec<String>,
    pub profit_or_loss: Vec<Money>,
    pub non_cash_adjustments: Vec<CashFlowRow>,
    pub non_cash_adjustments_totals: Vec<Money>,
    pub working_capital_changes: Vec<CashFlowRow>,
    pub working_capital_totals: Vec<Money>,
    pub operating_totals: Vec<Money>,
    pub investing_activities: Vec<CashFlowRow>,
    pub investing_totals: Vec<Money>,
    pub financing_activities: Vec<CashFlowRow>,
    pub financing_totals: Vec<Money>,
    pub net_change_in_cash: Vec<Money>,
    pub opening_cash: Vec<Money>,
    pub closing_cash: Vec<Money>,
    pub actual_change_in_cash: Vec<Money>,
    pub unexplained_difference: Vec<Money>,
    pub unexplained_accounts: Vec<CashFlowDifference>,
    pub ambiguous_entries: Vec<CashFlowAmbiguousEntry>,
}

/// Validator for `finance.reports.cash_flow_classifications`.
pub(crate) fn valid_classifications(value: &Value) -> bool {
    let Some(entries) = value.as_array() else {
        return false;
    };
    let mut seen = HashSet::new();
    entries.iter().all(|entry| {
        let Some(obj) = entry.as_object() else {
            return false;
        };
        let Some(code) = obj.get("account").and_then(Value::as_str).map(str::trim) else {
            return false;
        };
        let Some(kind) = obj
            .get("classification")
            .and_then(Value::as_str)
            .and_then(CashFlowClassification::parse)
        else {
            return false;
        };
        let _ = kind;
        obj.len() == 2
            && !code.is_empty()
            && code.chars().count() <= CODE_LIMIT
            && seen.insert(code.to_owned())
    })
}

fn parse_configured(value: &Value) -> Vec<(String, CashFlowClassification)> {
    if !valid_classifications(value) {
        return Vec::new();
    }
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let code = entry["account"].as_str()?.trim().to_owned();
            let class = CashFlowClassification::parse(entry["classification"].as_str()?)?;
            Some((code, class))
        })
        .collect()
}

fn default_classification(
    account: &Account,
    cash_membership: &BTreeMap<i64, usize>,
    bs_section_names: &HashMap<i64, String>,
    fixed_asset_non_cash_ids: &HashSet<i64>,
) -> CashFlowClassification {
    if cash_membership.contains_key(&account.id) {
        return CashFlowClassification::CashAndCashEquivalents;
    }
    match account.account_type {
        AccountType::Income | AccountType::Expense => CashFlowClassification::Excluded,
        AccountType::Equity => CashFlowClassification::Financing,
        AccountType::Asset => {
            if fixed_asset_non_cash_ids.contains(&account.id) {
                return CashFlowClassification::NonCashAdjustment;
            }
            if bs_section_names.get(&account.id).is_some_and(|name| {
                let lower = name.to_lowercase();
                [
                    "non-current",
                    "noncurrent",
                    "fixed",
                    "property",
                    "plant",
                    "equipment",
                    "intangible",
                    "investing",
                    "long-term",
                    "long term",
                ]
                .iter()
                .any(|kw| lower.contains(kw))
            }) {
                CashFlowClassification::Investing
            } else {
                CashFlowClassification::OperatingWorkingCapital
            }
        }
        AccountType::Liability => {
            if bs_section_names.get(&account.id).is_some_and(|name| {
                let lower = name.to_lowercase();
                [
                    "non-current",
                    "noncurrent",
                    "long-term",
                    "long term",
                    "borrow",
                    "loan",
                    "financing",
                    "lease",
                    "debenture",
                ]
                .iter()
                .any(|kw| lower.contains(kw))
            }) {
                CashFlowClassification::Financing
            } else {
                CashFlowClassification::OperatingWorkingCapital
            }
        }
    }
}

struct ResolvedClassifications {
    effective: HashMap<i64, CashFlowClassification>,
    defaults: HashMap<i64, CashFlowClassification>,
    configured_ids: HashSet<i64>,
    unmatched_codes: Vec<String>,
}

fn resolve_classifications(
    accounts: &[Account],
    configured: &Value,
    cash_membership: &BTreeMap<i64, usize>,
    bs_sections: &[layout::Section],
    bs_membership: &BTreeMap<i64, usize>,
    fixed_asset_non_cash_ids: &HashSet<i64>,
) -> ResolvedClassifications {
    let by_code: HashMap<&str, &Account> = accounts.iter().map(|a| (a.code.as_str(), a)).collect();
    let by_id: HashMap<i64, &Account> = accounts.iter().map(|a| (a.id, a)).collect();
    let entries = parse_configured(configured);
    let mut listed: HashMap<&str, CashFlowClassification> = HashMap::new();
    let mut unmatched_codes = Vec::new();
    for (code, class) in &entries {
        if by_code.contains_key(code.as_str()) {
            listed.insert(code.as_str(), *class);
        } else if !unmatched_codes.contains(code) {
            unmatched_codes.push(code.clone());
        }
    }
    let bs_section_names: HashMap<i64, String> = bs_membership
        .iter()
        .filter_map(|(id, idx)| bs_sections.get(*idx).map(|s| (*id, s.name.clone())))
        .collect();

    let mut effective = HashMap::new();
    let mut defaults = HashMap::new();
    let mut configured_ids = HashSet::new();
    for account in accounts {
        let default = default_classification(
            account,
            cash_membership,
            &bs_section_names,
            fixed_asset_non_cash_ids,
        );
        defaults.insert(account.id, default);
        let explicit = nearest_classification(account, &listed, &by_id);
        if let Some(class) = explicit {
            configured_ids.insert(account.id);
            effective.insert(account.id, class);
        } else {
            effective.insert(account.id, default);
        }
    }
    ResolvedClassifications {
        effective,
        defaults,
        configured_ids,
        unmatched_codes,
    }
}

fn nearest_classification(
    account: &Account,
    listed: &HashMap<&str, CashFlowClassification>,
    by_id: &HashMap<i64, &Account>,
) -> Option<CashFlowClassification> {
    let mut current = Some(account);
    for _ in 0..=by_id.len() {
        let row = current?;
        if let Some(class) = listed.get(row.code.as_str()) {
            return Some(*class);
        }
        current = row.parent_id.and_then(|id| by_id.get(&id).copied());
    }
    None
}

pub(crate) fn sum_rows(rows: &[CashFlowRow], width: usize) -> Vec<Money> {
    rows.iter()
        .fold(vec![Money::ZERO; width], |acc, r| add(&acc, &r.amounts))
}

impl Reports {
    /// Statement of cash flows (MFRS 107 / IAS 7, indirect method) for one to
    /// four periods, reconciled to Cash position opening and closing balances.
    pub async fn cash_flow(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
        periods: &[Period],
        through_entry_number: Option<i64>,
    ) -> Result<CashFlow> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        Ok(self
            .cash_flow_read(&**client, scope, company_id, periods, through_entry_number)
            .await?
            .0)
    }

    /// Every account and group in the company's chart with its effective and
    /// default cash flow classifications, plus any unmatched configured codes.
    pub async fn cash_flow_classifications(
        &self,
        db: &Db,
        scope: &Scope,
        company_id: i64,
    ) -> Result<(Vec<AccountCashFlowClassification>, Vec<String>)> {
        let client = db.get().await.map_err(Error::from)?;
        authorize(&**client, scope, company_id, VIEW).await?;
        let (_, accounts, unmatched) = self
            .cash_flow_classifications_read(&**client, scope, company_id)
            .await?;
        Ok((accounts, unmatched))
    }

    pub(crate) async fn classifications_setting(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<Value> {
        let target = Target::Company(
            OrganisationId::new(company_id).map_err(|_| ReportsError::CompanyNotFound)?,
        );
        match self
            .settings
            .get(client, scope, target, CASH_FLOW_CLASSIFICATIONS)
            .await
        {
            Ok(resolved) => Ok(resolved.value),
            Err(Error::Invalid) => Ok(Value::Array(Vec::new())),
            Err(error) => Err(crate::refusal(error)),
        }
    }

    pub(crate) async fn cash_flow_classifications_read(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<(Value, Vec<AccountCashFlowClassification>, Vec<String>)> {
        let configured = self
            .classifications_setting(client, scope, company_id)
            .await?;
        let read = match self
            .read(
                client,
                scope,
                company_id,
                vec![TotalsQuery::default()],
                None,
            )
            .await
        {
            Ok(read) => read,
            Err(ReportsError::BookNotOpen) => {
                let mut unmatched = Vec::new();
                for (code, _) in parse_configured(&configured) {
                    if !unmatched.contains(&code) {
                        unmatched.push(code);
                    }
                }
                return Ok((configured, Vec::new(), unmatched));
            }
            Err(error) => return Err(error),
        };
        let fixed_asset_non_cash_ids: HashSet<i64> = self
            .ledger
            .owner_record_credited_accounts_on(
                client,
                scope,
                company_id,
                crate::cash_flow_evidence::FIXED_ASSETS_MODULE,
                "run:",
                Some(read.through_entry_number),
            )
            .await?
            .into_iter()
            .collect();
        let cash = read.arrange("cash_position");
        let bs = read.arrange("balance_sheet");
        let resolved = resolve_classifications(
            &read.accounts,
            &configured,
            &cash.membership,
            &bs.sections,
            &bs.membership,
            &fixed_asset_non_cash_ids,
        );
        let mut sorted: Vec<&Account> = read.accounts.iter().collect();
        sorted.sort_by(|a, b| a.code.cmp(&b.code));
        let rows = sorted
            .into_iter()
            .map(|a| AccountCashFlowClassification {
                account_id: a.id,
                code: a.code.clone(),
                name: a.name.clone(),
                account_type: a.account_type,
                is_group: a.is_group,
                active: a.active,
                classification: resolved.effective[&a.id],
                default_classification: resolved.defaults[&a.id],
                configured: resolved.configured_ids.contains(&a.id),
            })
            .collect();
        Ok((configured, rows, resolved.unmatched_codes))
    }

    pub(crate) async fn cash_flow_read(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        periods: &[Period],
        through: Option<i64>,
    ) -> Result<(CashFlow, Read, Value, Value)> {
        let periods = periods_checked(periods)?;
        let n = periods.len();
        let mut opening_dates = Vec::with_capacity(n);
        for p in periods {
            opening_dates.push(
                p.from
                    .yesterday()
                    .map_err(|_| ReportsError::InvalidOption)?,
            );
        }
        let mut windows = Vec::with_capacity(n * 4);
        windows.extend(periods.iter().map(|p| flow(*p)));
        windows.extend(opening_dates.iter().map(|d| balance(*d)));
        windows.extend(periods.iter().map(|p| balance(p.to)));
        windows.extend(periods.iter().map(|p| TotalsQuery {
            from: Some(p.from),
            to: Some(p.to),
            through_entry_number: None,
            exclude_closing: false,
        }));
        let read = self
            .read(client, scope, company_id, windows, through)
            .await?;
        let mut entries_by_window: HashMap<(Date, Date), Vec<Entry>> = HashMap::new();
        for p in periods {
            let key = (p.from, p.to);
            if let std::collections::hash_map::Entry::Vacant(slot) = entries_by_window.entry(key) {
                let bounded = cash_flow_evidence::list_non_closing_entries(
                    &self.ledger,
                    client,
                    scope,
                    company_id,
                    Some(p.from),
                    Some(p.to),
                    None,
                    read.through_entry_number,
                )
                .await?;
                slot.insert(bounded);
            }
        }
        let period_entries: Vec<&[Entry]> = periods
            .iter()
            .map(|p| entries_by_window[&(p.from, p.to)].as_slice())
            .collect();
        let fixed_asset_non_cash_ids: HashSet<i64> = self
            .ledger
            .owner_record_credited_accounts_on(
                client,
                scope,
                company_id,
                crate::cash_flow_evidence::FIXED_ASSETS_MODULE,
                "run:",
                Some(read.through_entry_number),
            )
            .await?
            .into_iter()
            .collect();
        let configured = self
            .classifications_setting(client, scope, company_id)
            .await?;
        let cash = read.arrange("cash_position");
        let bs = read.arrange("balance_sheet");
        let resolved = resolve_classifications(
            &read.accounts,
            &configured,
            &cash.membership,
            &bs.sections,
            &bs.membership,
            &fixed_asset_non_cash_ids,
        );
        let evidence = crate::cash_flow_evidence::load_source_evidence(
            &self.sources,
            &self.ledger,
            client,
            scope,
            company_id,
            periods,
            &period_entries,
            &read.accounts,
            &cash.membership,
            &resolved.effective,
            read.through_entry_number,
        )
        .await?;
        let mut unmatched_codes = cash.unmatched.clone();
        for code in resolved.unmatched_codes {
            if !unmatched_codes.contains(&code) {
                unmatched_codes.push(code);
            }
        }
        let header = read.header(
            periods
                .iter()
                .map(|p| crate::Column::Period {
                    from: p.from,
                    to: p.to,
                })
                .collect(),
        );
        let (flow_non_closing, rest) = read.columns.split_at(n);
        let (opening_balances, rest) = rest.split_at(n);
        let (closing_balances, period_all_entries) = rest.split_at(n);
        let report = cash_flow_engine::build_cash_flow(
            &read.accounts,
            periods,
            &period_entries,
            &evidence,
            flow_non_closing,
            opening_balances,
            closing_balances,
            period_all_entries,
            &cash.sections,
            &cash.membership,
            &resolved.effective,
            unmatched_codes,
            header,
        );
        let membership = serde_json::json!({
            "cash_position": cash.to_json(),
            "classifications": resolved
                .effective
                .iter()
                .map(|(id, class)| (id.to_string(), serde_json::json!(class)))
                .collect::<serde_json::Map<_, _>>(),
        });
        let configured_json = json(&configured)?;
        Ok((report, read, configured_json, membership))
    }
}
