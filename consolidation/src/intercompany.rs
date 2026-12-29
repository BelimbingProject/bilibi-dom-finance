//! The intercompany check: for one consolidation group and a run of months,
//! the two sides recorded on the elimination accounts, company pair by
//! company pair or as a group comparison, with the difference between them.
//! The counterpart of an elimination line is the member company stored on it;
//! a line whose counterpart company is not readable goes to the unassigned
//! bucket, never guessed from its text.
use crate::elimination_store as store;
use crate::elimination_types::{month_start, EntryFilter, LineRole};
use crate::groups::authorize;
use crate::intercompany_types::{
    IntercompanyCheck, IntercompanyPair, IntercompanyUnassigned, PairKind,
};
use crate::{invalid, Consolidation, ConsolidationError, Result, VIEW};
use bilibi_database::{Db, Error};
use bilibi_finance_ledger::{dates, MinorUnits, Money};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tokio_postgres::GenericClient;

/// One comparison row: template, first-side companies, second-side companies, kind.
type RowKey = (i64, BTreeSet<i64>, BTreeSet<i64>, PairKind);

/// An elimination line is contra to its account's natural side, so a normal
/// elimination reads positive.
fn eliminated(role: LineRole, debit_positive: Decimal) -> Decimal {
    match role {
        LineRole::Income | LineRole::Payable => debit_positive,
        LineRole::Expense | LineRole::Receivable => -debit_positive,
        LineRole::Other => Decimal::ZERO,
    }
}

/// One side of a row: the companies carrying its role, and their total.
#[derive(Default)]
struct Side {
    companies: BTreeSet<i64>,
    amount: Decimal,
}

fn named(companies: &BTreeSet<i64>, names: &HashMap<i64, String>) -> (i64, String) {
    let first = companies.first().copied();
    let name = first
        .and_then(|id| names.get(&id).cloned())
        .unwrap_or_else(|| "No company".to_owned());
    match companies.len() {
        1 => (first.unwrap_or(0), name),
        0 => (0, name),
        count => (0, format!("{name} + {} more", count - 1)),
    }
}

fn plain(amount: Decimal) -> String {
    amount.normalize().to_string()
}

fn display(amount: Decimal, units: MinorUnits) -> String {
    Money::display_decimal(amount, Some(units))
}

fn pair_row(
    template_id: i64,
    template_name: &str,
    kind: PairKind,
    units: MinorUnits,
    first: (i64, &str, Decimal, &'static str),
    second: (i64, &str, Decimal, &'static str),
) -> IntercompanyPair {
    let difference = first.2 - second.2;
    IntercompanyPair {
        template_id,
        template_name: template_name.to_owned(),
        kind,
        kind_label: kind.label(),
        first_company_id: first.0,
        first_company_name: first.1.to_owned(),
        first_role: first.3,
        first_amount: plain(first.2),
        first_display: display(first.2, units),
        second_company_id: second.0,
        second_company_name: second.1.to_owned(),
        second_role: second.3,
        second_amount: plain(second.2),
        second_display: display(second.2, units),
        difference: plain(difference),
        difference_display: display(difference, units),
        matched: difference.is_zero(),
    }
}

impl Consolidation {
    /// The intercompany check of a group for a run of months (`YYYY-MM`, or
    /// any date in a month): every company pair on the group's elimination
    /// accounts, the two sides each recorded against the other, and their
    /// difference. `from` and `to` are inclusive; one month passes the same
    /// date for both.
    pub async fn intercompany_check(
        &self,
        db: &Db,
        scope: &Scope,
        group_id: i64,
        from: Date,
        to: Date,
    ) -> Result<IntercompanyCheck> {
        let client = db.get().await.map_err(Error::from)?;
        self.intercompany_check_on(&**client, scope, group_id, from, to)
            .await
    }

    pub(crate) async fn intercompany_check_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        group_id: i64,
        from: Date,
        to: Date,
    ) -> Result<IntercompanyCheck> {
        authorize(client, scope, VIEW).await?;
        let tenant = scope.tenant();
        let group = crate::store::group(client, tenant, group_id)
            .await?
            .ok_or(ConsolidationError::NotFound)?;
        let book = store::book(client, tenant, group_id)
            .await?
            .ok_or_else(|| invalid("group_id", "Open the group's adjustment book first."))?;
        let units =
            MinorUnits::new(book.minor_units).ok_or(ConsolidationError::Failed(Error::Internal))?;
        let from = month_start(from);
        let to = month_start(to);
        if from > to {
            return Err(invalid(
                "to",
                "Choose an end month on or after the start month.",
            ));
        }
        let filter = EntryFilter {
            group_id,
            from: Some(from),
            to: Some(to),
            ..EntryFilter::default()
        };
        let entries = store::entries(client, tenant, &filter).await?;
        let templates = store::templates(client, tenant, book.id).await?;
        let roles: HashMap<i64, LineRole> = templates
            .iter()
            .flat_map(|template| &template.lines)
            .map(|line| (line.id, line.role))
            .collect();

        let mut names: HashMap<i64, String> = HashMap::new();
        for entry in &entries {
            for line in &entry.lines {
                names
                    .entry(line.counterpart_company_id)
                    .or_insert_with(|| line.counterpart_company_name.clone());
            }
        }
        // Template names, and the template a reversal belongs to.
        let mut template_names: BTreeMap<i64, String> = BTreeMap::new();
        for entry in &entries {
            if let Some(template) = entry.template_id {
                template_names
                    .entry(template)
                    .or_insert_with(|| entry.template_name.clone().unwrap_or_default());
            }
        }
        let template_of_reversal: HashMap<i64, i64> = entries
            .iter()
            .filter_map(|entry| {
                let original = entry.reversal_of_entry_id?;
                let template = entries
                    .iter()
                    .find(|other| other.id == original)
                    .and_then(|other| other.template_id)?;
                Some((entry.id, template))
            })
            .collect();

        let mut totals: BTreeMap<RowKey, (Decimal, Decimal)> = BTreeMap::new();
        let mut other_lines = 0usize;
        let mut other_total = Decimal::ZERO;
        for entry in &entries {
            if entry.status == "discarded" {
                continue;
            }
            let template = entry
                .template_id
                .or_else(|| template_of_reversal.get(&entry.id).copied())
                .unwrap_or(0);
            let mut lines = Vec::new();
            for line in &entry.lines {
                let signed = match line.side {
                    crate::LineSide::Debit => line.amount,
                    crate::LineSide::Credit => -line.amount,
                };
                let role = line
                    .template_line_id
                    .and_then(|id| roles.get(&id).copied())
                    .unwrap_or(LineRole::Other);
                if role == LineRole::Other {
                    other_lines += 1;
                    other_total += signed;
                }
                lines.push((role, line.counterpart_company_id, eliminated(role, signed)));
            }
            let side = |wanted: LineRole| {
                let mut side = Side::default();
                for &(_, company, amount) in lines.iter().filter(|line| line.0 == wanted) {
                    side.companies.insert(company);
                    side.amount += amount;
                }
                side
            };
            for kind in [PairKind::IncomeExpense, PairKind::ReceivablePayable] {
                let (first_role, second_role) = kind.roles();
                let compared = templates.iter().any(|candidate| {
                    candidate.id == template
                        && [first_role, second_role]
                            .iter()
                            .all(|role| candidate.lines.iter().any(|line| line.role == *role))
                });
                if !compared {
                    continue;
                }
                let (first, second) = (side(first_role), side(second_role));
                let total = totals
                    .entry((template, first.companies, second.companies, kind))
                    .or_default();
                total.0 += first.amount;
                total.1 += second.amount;
            }
        }

        let mut pairs = Vec::new();
        for ((template, first_companies, second_companies, kind), (first, second)) in totals {
            if first.is_zero() && second.is_zero() {
                continue;
            }
            let template_name = template_names
                .get(&template)
                .map(String::as_str)
                .unwrap_or("Reversal");
            let (first_id, first_name) = named(&first_companies, &names);
            let (second_id, second_name) = named(&second_companies, &names);
            let (first_role, second_role) = kind.roles();
            pairs.push(pair_row(
                template,
                template_name,
                kind,
                units,
                (first_id, &first_name, first, first_role.label()),
                (second_id, &second_name, second, second_role.label()),
            ));
        }
        pairs.sort_by(|left, right| {
            left.template_name
                .cmp(&right.template_name)
                .then_with(|| left.first_company_name.cmp(&right.first_company_name))
                .then_with(|| left.second_company_name.cmp(&right.second_company_name))
                .then_with(|| left.kind.as_str().cmp(right.kind.as_str()))
        });
        let matched_count = pairs.iter().filter(|pair| pair.matched).count();
        let difference_count = pairs.len() - matched_count;

        let unassigned = store::unassigned_lines(client, tenant, book.id, from, to)
            .await?
            .into_iter()
            .map(|line| IntercompanyUnassigned {
                entry_id: line.entry_id,
                period: line.period,
                description: line.description,
                template_name: line.template_name,
                account_code: line.account_code,
                side: line.side,
                amount: plain(line.amount),
                amount_display: display(line.amount, units),
                counterpart_member_id: line.counterpart_member_id,
                counterpart_company_id: line.counterpart_company_id,
                counterpart_company_name: line.counterpart_company_name,
            })
            .collect();

        Ok(IntercompanyCheck {
            group_id,
            group_name: group.name,
            parent_label: group.parent_label,
            book_id: book.id,
            currency_code: book.currency_code,
            minor_units: book.minor_units,
            from: crate::elimination_types::period_key(from),
            to: crate::elimination_types::period_key(to),
            period: crate::elimination_types::period_key(from),
            period_text: dates::months(from, to),
            pairs,
            unassigned,
            matched_count,
            difference_count,
            other_lines,
            other_display: display(other_total, units),
        })
    }
}
