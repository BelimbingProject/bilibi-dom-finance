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
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tokio_postgres::GenericClient;

/// What one company recorded against another on one template's accounts, each
/// figure in its natural positive direction.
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
            LineRole::Income => self.income -= debit_positive,
            LineRole::Expense => self.expense += debit_positive,
            LineRole::Receivable => self.receivable += debit_positive,
            LineRole::Payable => self.payable -= debit_positive,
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
    template_code: &str,
    template_name: &str,
    kind: PairKind,
    units: MinorUnits,
    first: (i64, &str, Decimal, &'static str),
    second: (i64, &str, Decimal, &'static str),
) -> IntercompanyPair {
    let difference = first.2 - second.2;
    IntercompanyPair {
        template_id,
        template_code: template_code.to_owned(),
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
        // Each template line says what it stands for in the check; a line
        // whose template line was removed is read by its account code.
        let templates = store::templates(client, tenant, book.id).await?;
        let mut roles: HashMap<i64, LineRole> = HashMap::new();
        let mut code_roles: HashMap<(i64, String), LineRole> = HashMap::new();
        for template in &templates {
            for line in &template.lines {
                roles.insert(line.id, line.role);
                code_roles
                    .entry((template.id, line.account_code.clone()))
                    .or_insert(line.role);
            }
        }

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

        let mut sides: BTreeMap<(i64, i64), Sides> = BTreeMap::new();
        let mut together: BTreeMap<i64, BTreeSet<(i64, i64)>> = BTreeMap::new();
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
            for line in &entry.lines {
                let signed = match line.side {
                    crate::LineSide::Debit => line.amount,
                    crate::LineSide::Credit => -line.amount,
                };
                let role = line
                    .template_line_id
                    .and_then(|id| roles.get(&id).copied())
                    .or_else(|| {
                        code_roles
                            .get(&(template, line.account_code.clone()))
                            .copied()
                    })
                    .unwrap_or(LineRole::Other);
                if role == LineRole::Other {
                    other_lines += 1;
                    other_total += signed;
                } else {
                    sides
                        .entry((template, line.counterpart_company_id))
                        .or_default()
                        .add(role, signed);
                }
            }
            let companies: BTreeSet<i64> = entry
                .lines
                .iter()
                .map(|line| line.counterpart_company_id)
                .collect();
            if companies.len() == 1 {
                let company = *companies.iter().next().expect("one company");
                together
                    .entry(template)
                    .or_default()
                    .insert((company, company));
            } else {
                let listed: Vec<i64> = companies.into_iter().collect();
                for (index, first) in listed.iter().enumerate() {
                    for second in &listed[index + 1..] {
                        together
                            .entry(template)
                            .or_default()
                            .insert((*first, *second));
                    }
                }
            }
        }

        let mut pairs = Vec::new();
        for (template, pairs_of_template) in &together {
            let template_name = template_names
                .get(template)
                .cloned()
                .unwrap_or_else(|| "Reversal".to_owned());
            let template_code = if *template == 0 {
                String::new()
            } else {
                template.to_string()
            };
            for &(a, b) in pairs_of_template {
                let first = sides.get(&(*template, a)).copied().unwrap_or_default();
                let second = sides.get(&(*template, b)).copied().unwrap_or_default();
                let name_a = names.get(&a).map(String::as_str).unwrap_or("Company");
                let name_b = names.get(&b).map(String::as_str).unwrap_or("Company");
                if !first.income.is_zero() || !second.expense.is_zero() {
                    pairs.push(pair_row(
                        *template,
                        &template_code,
                        &template_name,
                        PairKind::IncomeExpense,
                        units,
                        (a, name_a, first.income, "Income"),
                        (b, name_b, second.expense, "Expense"),
                    ));
                }
                if a != b && (!second.income.is_zero() || !first.expense.is_zero()) {
                    pairs.push(pair_row(
                        *template,
                        &template_code,
                        &template_name,
                        PairKind::IncomeExpense,
                        units,
                        (b, name_b, second.income, "Income"),
                        (a, name_a, first.expense, "Expense"),
                    ));
                }
                if !first.receivable.is_zero() || !second.payable.is_zero() {
                    pairs.push(pair_row(
                        *template,
                        &template_code,
                        &template_name,
                        PairKind::ReceivablePayable,
                        units,
                        (a, name_a, first.receivable, "Receivable"),
                        (b, name_b, second.payable, "Payable"),
                    ));
                }
                if a != b && (!second.receivable.is_zero() || !first.payable.is_zero()) {
                    pairs.push(pair_row(
                        *template,
                        &template_code,
                        &template_name,
                        PairKind::ReceivablePayable,
                        units,
                        (b, name_b, second.receivable, "Receivable"),
                        (a, name_a, first.payable, "Payable"),
                    ));
                }
            }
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
            other_lines,
            other_display: display(other_total, units),
        })
    }
}
