//! The intercompany check: for one consolidation group and month, each pair
//! of member companies' two sides on the elimination accounts, with the
//! difference between them. The counterpart of an elimination line is the
//! member company stored on it; a line whose counterpart company is not
//! readable goes to the unassigned bucket, never guessed from its text.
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
use std::collections::{BTreeMap, HashMap};
use tokio_postgres::GenericClient;

/// What one entry eliminates against one company. An elimination line is contra
/// to its account's natural side, so a normal elimination reads positive.
#[derive(Clone, Copy, Debug, Default)]
struct Sides {
    income: Decimal,
    expense: Decimal,
    receivable: Decimal,
    payable: Decimal,
}

impl Sides {
    fn add(&mut self, role: LineRole, debit_positive: Decimal) {
        match role {
            LineRole::Income => self.income += debit_positive,
            LineRole::Expense => self.expense -= debit_positive,
            LineRole::Receivable => self.receivable -= debit_positive,
            LineRole::Payable => self.payable += debit_positive,
            LineRole::Other => {}
        }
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
    /// The intercompany check of a group for one month (`YYYY-MM` or any date
    /// in it): every company pair on the group's elimination accounts, the
    /// two sides each recorded against the other, and their difference.
    pub async fn intercompany_check(
        &self,
        db: &Db,
        scope: &Scope,
        group_id: i64,
        period: Date,
    ) -> Result<IntercompanyCheck> {
        let client = db.get().await.map_err(Error::from)?;
        self.intercompany_check_on(&**client, scope, group_id, period)
            .await
    }

    pub(crate) async fn intercompany_check_on(
        &self,
        client: &(impl GenericClient + Sync),
        scope: &Scope,
        group_id: i64,
        period: Date,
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
        let period = month_start(period);
        let filter = EntryFilter {
            group_id,
            from: Some(period),
            to: Some(period),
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

        let mut totals: BTreeMap<(i64, i64, i64, PairKind), (Decimal, Decimal)> = BTreeMap::new();
        let mut unpaired_entries = 0usize;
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
            let mut sides: BTreeMap<i64, Sides> = BTreeMap::new();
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
                sides
                    .entry(line.counterpart_company_id)
                    .or_default()
                    .add(role, signed);
            }
            let companies: Vec<(i64, Sides)> = sides.into_iter().collect();
            let orientations = match companies[..] {
                [only] => vec![(only, only)],
                [a, b] => vec![(a, b), (b, a)],
                [_, _, _, ..] => {
                    unpaired_entries += 1;
                    Vec::new()
                }
                [] => Vec::new(),
            };
            for ((a, first), (b, second)) in orientations {
                for (kind, left, right) in [
                    (PairKind::IncomeExpense, first.income, second.expense),
                    (
                        PairKind::ReceivablePayable,
                        first.receivable,
                        second.payable,
                    ),
                ] {
                    let total = totals.entry((template, a, b, kind)).or_default();
                    total.0 += left;
                    total.1 += right;
                }
            }
        }

        let mut pairs = Vec::new();
        for ((template, a, b, kind), (first, second)) in totals {
            if first.is_zero() && second.is_zero() {
                continue;
            }
            let template_name = template_names
                .get(&template)
                .map(String::as_str)
                .unwrap_or("Reversal");
            let name_a = names.get(&a).map(String::as_str).unwrap_or("Company");
            let name_b = names.get(&b).map(String::as_str).unwrap_or("Company");
            let (first_role, second_role) = match kind {
                PairKind::IncomeExpense => ("Income", "Expense"),
                PairKind::ReceivablePayable => ("Receivable", "Payable"),
            };
            pairs.push(pair_row(
                template,
                template_name,
                kind,
                units,
                (a, name_a, first, first_role),
                (b, name_b, second, second_role),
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

        let unassigned = store::unassigned_lines(client, tenant, book.id, period)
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
            period: crate::elimination_types::period_key(period),
            period_text: dates::month(period),
            pairs,
            unassigned,
            matched_count,
            difference_count,
            unpaired_entries,
            other_lines,
            other_display: display(other_total, units),
        })
    }
}
