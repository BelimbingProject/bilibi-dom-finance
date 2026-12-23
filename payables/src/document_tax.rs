//! The tax of a bill or debit note by tax code and tariff code, worked out
//! the same way for the saved document and for the form that shows it: each
//! line's tax is rounded and then added (Bilibi ADR 48), the supplier's own
//! figure wins, and a debit note takes its part of the bill's tax, so notes
//! that take a whole bill back take exactly its tax.
use crate::{agent_operations::authorize_on, Payables, Result, VIEW};
use bilibi_agent_api::OperationClient;
use bilibi_currency::{Places, Share};
use bilibi_database::{Db, Error};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use std::collections::BTreeMap;

/// A line that carries a tax code.
pub(crate) struct TaxedLine {
    pub tax_code_id: i64,
    pub tariff_code: String,
    pub rate: Decimal,
    pub amount: Decimal,
}

/// One tax line of the document.
#[derive(Clone, Debug)]
pub(crate) struct TaxGroup {
    pub tax_code_id: i64,
    pub tariff_code: String,
    pub taxable: Decimal,
    pub tax: Decimal,
}

/// A bill's tax for one code and tariff, and what its debit notes took.
#[derive(Clone, Debug)]
pub(crate) struct BillTax {
    tax_code_id: i64,
    tariff_code: String,
    rate: Decimal,
    taxable: Decimal,
    tax: Decimal,
    noted_taxable: Decimal,
    noted_tax: Decimal,
}

/// The rate a line's tax is worked out at: `current`, or on a debit note the
/// rate its bill was taxed at, which the tax code may have left since.
pub(crate) fn rate(bill: &[BillTax], code: i64, current: Decimal) -> Decimal {
    let billed = bill
        .iter()
        .find(|b| b.tax_code_id == code && !b.taxable.is_zero());
    billed.map_or(current, |b| b.rate)
}

/// The tax lines, codes in the order the lines first use them. `stated` is
/// the supplier's own tax by code, and `bill` the tax of the bill a debit
/// note takes from. `None` when a figure is too large to hold.
pub(crate) fn groups(
    lines: &[TaxedLine],
    stated: &BTreeMap<i64, Decimal>,
    bill: &[BillTax],
    places: Places,
) -> Option<Vec<TaxGroup>> {
    let mut groups: Vec<TaxGroup> = Vec::new();
    for line in lines {
        let tax = places.tax(line.amount, line.rate)?;
        let same = |g: &TaxGroup| g.tax_code_id == line.tax_code_id;
        match groups
            .iter_mut()
            .find(|g| same(g) && g.tariff_code == line.tariff_code)
        {
            Some(group) => {
                group.taxable += line.amount;
                group.tax += tax;
            }
            None => {
                let after = groups
                    .iter()
                    .rposition(same)
                    .map_or(groups.len(), |i| i + 1);
                groups.insert(
                    after,
                    TaxGroup {
                        tax_code_id: line.tax_code_id,
                        tariff_code: line.tariff_code.clone(),
                        taxable: line.amount,
                        tax,
                    },
                );
            }
        }
    }
    for group in &mut groups {
        let billed = bill
            .iter()
            .find(|b| b.tax_code_id == group.tax_code_id && b.tariff_code == group.tariff_code);
        let Some(billed) = billed else { continue };
        let done = billed.noted_taxable + group.taxable;
        if done > billed.taxable {
            continue;
        }
        let share = Share {
            done,
            of: billed.taxable,
        };
        group.tax = places
            .rest(billed.tax, billed.noted_tax, share)?
            .max(Decimal::ZERO);
    }
    for of_code in groups.chunk_by_mut(|a, b| a.tax_code_id == b.tax_code_id) {
        let code = of_code[0].tax_code_id;
        let tax: Decimal = of_code.iter().map(|g| g.tax).sum();
        let due = match stated.get(&code) {
            Some(stated) => *stated,
            None => {
                let taxable = of_code.iter().map(|g| g.taxable).sum();
                left_of_bill(bill, code, taxable, tax)
            }
        };
        if due != tax {
            let weights: Vec<Decimal> = of_code.iter().map(|g| g.taxable).collect();
            for (group, part) in of_code.iter_mut().zip(places.split(due, &weights)?) {
                group.tax = part;
            }
        }
    }
    Some(groups)
}

/// `tax` on a debit note's `taxable`, but never more than is left of the
/// bill's tax for the code, and all of it once nothing taxable is left.
fn left_of_bill(bill: &[BillTax], code: i64, taxable: Decimal, tax: Decimal) -> Decimal {
    let (mut taxable_left, mut tax_left) = (Decimal::ZERO, Decimal::ZERO);
    for billed in bill.iter().filter(|b| b.tax_code_id == code) {
        taxable_left += billed.taxable - billed.noted_taxable;
        tax_left += billed.tax - billed.noted_tax;
    }
    if tax_left < Decimal::ZERO || taxable > taxable_left {
        tax
    } else if taxable == taxable_left {
        tax_left
    } else {
        tax.min(tax_left)
    }
}

/// The bill's tax with what its debit notes took, drafts included.
pub(crate) async fn of_bill(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    bill: i64,
) -> Result<Vec<BillTax>> {
    Ok(client
        .query(
            "SELECT t.tax_code_id,t.tariff_code,
                    COALESCE(sum(t.taxable_amount) FILTER (WHERE d.id=$3),0),
                    COALESCE(sum(t.tax_amount) FILTER (WHERE d.id=$3),0),
                    COALESCE(sum(t.taxable_amount) FILTER (WHERE d.id<>$3),0),
                    COALESCE(sum(t.tax_amount) FILTER (WHERE d.id<>$3),0),
                    COALESCE(max(t.rate) FILTER (WHERE d.id=$3),0)
             FROM finance_payables_document_tax_lines t
             JOIN finance_payables_documents d ON d.id=t.document_id AND d.tenant_id=$1 AND d.company_id=$2
             WHERE t.tenant_id=$1 AND t.company_id=$2
               AND (d.id=$3 OR (d.corrects_document_id=$3 AND d.document_type='debit_note' AND d.status<>'voided'))
             GROUP BY t.tax_code_id,t.tariff_code",
            &[&tenant, &company, &bill],
        )
        .await?
        .iter()
        .map(|r| BillTax {
            tax_code_id: r.get(0),
            tariff_code: r.get(1),
            taxable: r.get(2),
            tax: r.get(3),
            noted_taxable: r.get(4),
            noted_tax: r.get(5),
            rate: r.get(6),
        })
        .collect())
}

impl Payables {
    /// What a new debit note of `bill` can take back, for the form.
    pub(crate) async fn bill_taxes(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        bill: i64,
    ) -> Result<Vec<BillTax>> {
        let client = db.get().await.map_err(Error::from)?;
        authorize_on(&**client, scope, company, VIEW).await?;
        of_bill(&**client, scope.tenant(), company, bill).await
    }
}
