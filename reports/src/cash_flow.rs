//! Statement of cash flows (MFRS 107 / IAS 7, indirect method) and per-account
//! cash flow classification rules. Every figure comes from `Ledger` totals
//! read at one `through_entry_number`, reconciled to the opening and closing
//! `CashPosition` balances.
use crate::statement::{self, add, Column as Totals};
use crate::{
    authorize, balance, flow, json, layout, periods_checked, Header, Period, Read, Reports,
    ReportsError, Result, CASH_FLOW_CLASSIFICATIONS, VIEW,
};
use bilibi_database::Error;
use bilibi_finance_ledger::{Account, AccountType, Money, TotalsQuery};
use bilibi_party_ids::OrganisationId;
use bilibi_settings::Target;
use bilibi_tenancy::Scope;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use tokio_postgres::GenericClient;

const CODE_LIMIT: usize = 50;
const FIXED_ASSETS_MODULE: &str = "finance/fixed_assets";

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

fn net_credit(totals: &Totals, account_id: i64) -> Money {
    totals
        .get(&account_id)
        .map_or(Money::ZERO, |(debits, credits)| *credits - *debits)
}

fn sum_rows(rows: &[CashFlowRow], width: usize) -> Vec<Money> {
    rows.iter()
        .fold(vec![Money::ZERO; width], |acc, r| add(&acc, &r.amounts))
}

fn build_cash_flow(
    accounts: &[Account],
    flow_non_closing: &[Totals],
    opening_balances: &[Totals],
    closing_balances: &[Totals],
    period_all_entries: &[Totals],
    cash_sections: &[layout::Section],
    cash_membership: &BTreeMap<i64, usize>,
    classifications: &HashMap<i64, CashFlowClassification>,
    unmatched_codes: Vec<String>,
    header: Header,
) -> CashFlow {
    let width = flow_non_closing.len();
    let mut posting: Vec<&Account> = accounts.iter().filter(|a| !a.is_group).collect();
    posting.sort_by(|a, b| a.code.cmp(&b.code));

    let profit_or_loss: Vec<Money> = (0..width)
        .map(|i| {
            posting
                .iter()
                .filter(|a| matches!(a.account_type, AccountType::Income | AccountType::Expense))
                .map(|a| net_credit(&flow_non_closing[i], a.id))
                .sum()
        })
        .collect();

    let mut non_cash_adjustments = Vec::new();
    let mut working_capital_changes = Vec::new();
    let mut investing_activities = Vec::new();
    let mut financing_activities = Vec::new();
    let mut unexplained_accounts = Vec::new();

    for account in &posting {
        let is_ie = matches!(
            account.account_type,
            AccountType::Income | AccountType::Expense
        );
        let cls = classifications
            .get(&account.id)
            .copied()
            .unwrap_or(CashFlowClassification::Excluded);
        let amounts: Vec<Money> = (0..width)
            .map(|i| net_credit(&flow_non_closing[i], account.id))
            .collect();
        let any_nonzero = amounts.iter().any(|m| !m.is_zero());

        if !is_ie && any_nonzero {
            let row = CashFlowRow {
                account_id: account.id,
                code: account.code.clone(),
                name: account.name.clone(),
                account_type: account.account_type,
                parent_id: account.parent_id,
                active: account.active,
                classification: cls,
                amounts: amounts.clone(),
            };
            match cls {
                CashFlowClassification::NonCashAdjustment => non_cash_adjustments.push(row),
                CashFlowClassification::OperatingWorkingCapital => {
                    working_capital_changes.push(row)
                }
                CashFlowClassification::Investing => investing_activities.push(row),
                CashFlowClassification::Financing => financing_activities.push(row),
                CashFlowClassification::CashAndCashEquivalents
                | CashFlowClassification::Excluded => {}
            }
        }

        let in_cash_pos = cash_membership.contains_key(&account.id);
        let in_activity = !is_ie
            && matches!(
                cls,
                CashFlowClassification::NonCashAdjustment
                    | CashFlowClassification::OperatingWorkingCapital
                    | CashFlowClassification::Investing
                    | CashFlowClassification::Financing
            );
        let mut diff_amounts = Vec::with_capacity(width);
        let mut reason: Option<&'static str> = None;
        for i in 0..width {
            let m_nc = amounts[i];
            let m_all = net_credit(&period_all_entries[i], account.id);
            let closing_delta = if in_cash_pos {
                m_nc - m_all
            } else {
                Money::ZERO
            };
            let base_delta = if is_ie {
                if in_cash_pos {
                    if !m_nc.is_zero() {
                        reason = Some("Income or expense account is listed in Cash position");
                    }
                    -m_nc
                } else {
                    Money::ZERO
                }
            } else if in_cash_pos && in_activity {
                if !m_nc.is_zero() {
                    reason = Some("In Cash position, but classified under cash flow activities");
                }
                -m_nc
            } else if !in_cash_pos && !in_activity {
                if !m_nc.is_zero() {
                    reason = Some(if cls == CashFlowClassification::Excluded {
                        "Excluded from cash flow activities"
                    } else {
                        "Classified as cash and cash equivalents, but not in Cash position"
                    });
                }
                m_nc
            } else {
                Money::ZERO
            };
            if reason.is_none() && !closing_delta.is_zero() {
                reason = Some("Year-end closing entry posted to a Cash position account");
            }
            diff_amounts.push(base_delta + closing_delta);
        }
        if diff_amounts.iter().any(|m| !m.is_zero()) {
            unexplained_accounts.push(CashFlowDifference {
                account_id: account.id,
                code: account.code.clone(),
                name: account.name.clone(),
                account_type: account.account_type,
                classification: cls,
                reason: reason
                    .unwrap_or("Does not reconcile between Cash position and cash flow activities")
                    .to_owned(),
                amounts: diff_amounts,
            });
        }
    }

    let non_cash_adjustments_totals = sum_rows(&non_cash_adjustments, width);
    let working_capital_totals = sum_rows(&working_capital_changes, width);
    let operating_totals = add(
        &add(&profit_or_loss, &non_cash_adjustments_totals),
        &working_capital_totals,
    );
    let investing_totals = sum_rows(&investing_activities, width);
    let financing_totals = sum_rows(&financing_activities, width);
    let net_change_in_cash = add(
        &add(&operating_totals, &investing_totals),
        &financing_totals,
    );

    let (_, opening_cash) =
        statement::cash_position(accounts, cash_sections, cash_membership, opening_balances);
    let (_, closing_cash) =
        statement::cash_position(accounts, cash_sections, cash_membership, closing_balances);
    let actual_change_in_cash: Vec<Money> = closing_cash
        .iter()
        .zip(&opening_cash)
        .map(|(close, open)| *close - *open)
        .collect();
    let unexplained_difference: Vec<Money> = actual_change_in_cash
        .iter()
        .zip(&net_change_in_cash)
        .map(|(actual, net)| *actual - *net)
        .collect();

    CashFlow {
        header,
        unmatched_codes,
        profit_or_loss,
        non_cash_adjustments,
        non_cash_adjustments_totals,
        working_capital_changes,
        working_capital_totals,
        operating_totals,
        investing_activities,
        investing_totals,
        financing_activities,
        financing_totals,
        net_change_in_cash,
        opening_cash,
        closing_cash,
        actual_change_in_cash,
        unexplained_difference,
        unexplained_accounts,
    }
}

impl Reports {
    /// Statement of cash flows (MFRS 107 / IAS 7, indirect method) for one to
    /// four periods, reconciled to Cash position opening and closing balances.
    pub async fn cash_flow(
        &self,
        scope: &Scope,
        company_id: i64,
        periods: &[Period],
        through_entry_number: Option<i64>,
    ) -> Result<CashFlow> {
        let client = self.db.get().await.map_err(Error::from)?;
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
        scope: &Scope,
        company_id: i64,
    ) -> Result<(Vec<AccountCashFlowClassification>, Vec<String>)> {
        let client = self.db.get().await.map_err(Error::from)?;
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

    async fn fixed_asset_non_cash_accounts(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
        to: Option<jiff::civil::Date>,
        through_entry_number: Option<i64>,
    ) -> Result<HashSet<i64>> {
        let totals = self
            .ledger
            .account_totals_by_owner_on(
                client,
                scope,
                company_id,
                &TotalsQuery {
                    from: None,
                    to,
                    through_entry_number,
                    exclude_closing: true,
                },
            )
            .await?;
        Ok(totals
            .rows
            .into_iter()
            .filter(|row| {
                row.account.account_type == AccountType::Asset
                    && row.owner_module.as_deref() == Some(FIXED_ASSETS_MODULE)
                    && row.credits > row.debits
            })
            .map(|row| row.account.id)
            .collect())
    }

    pub(crate) async fn cash_flow_classifications_read(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        company_id: i64,
    ) -> Result<(Value, Vec<AccountCashFlowClassification>, Vec<String>)> {
        let read = self
            .read(
                client,
                scope,
                company_id,
                vec![TotalsQuery::default()],
                None,
            )
            .await?;
        let fixed_asset_non_cash_ids = self
            .fixed_asset_non_cash_accounts(
                client,
                scope,
                company_id,
                None,
                Some(read.through_entry_number),
            )
            .await?;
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
        let max_to = periods.iter().map(|p| p.to).max();
        let fixed_asset_non_cash_ids = self
            .fixed_asset_non_cash_accounts(
                client,
                scope,
                company_id,
                max_to,
                Some(read.through_entry_number),
            )
            .await?;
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
        let report = build_cash_flow(
            &read.accounts,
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
