//! What each customer owes today, and how much of it is overdue, for the
//! Customers list. Read from `finance.receivables.aging.get` as of today, so
//! the figures are the aging report's own: its first bucket is not yet due,
//! the rest are overdue.
use super::{format as f, Pages, INVOICES};
use bilibi_database::Result;
use bilibi_finance_ledger::{MinorUnits, Money};
use bilibi_tenancy::Scope;
use bilibi_ui::{FlexRow, Html, RecordField, RecordFieldType};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;

#[derive(Deserialize)]
struct Report {
    minor_units: u32,
    customers: Vec<Row>,
    deposits_held: HashMap<i64, Decimal>,
}
#[derive(Deserialize)]
struct Row {
    customer_id: i64,
    bucket_totals: Vec<Decimal>,
}

pub(super) const BALANCES: &[RecordField] = &[
    RecordField::new("owed", "Owed", RecordFieldType::Decimal),
    RecordField::new("overdue", "Overdue", RecordFieldType::Decimal),
    RecordField::new("held", "Deposits held", RecordFieldType::Decimal),
];

/// A missing customer means zero only when the aging report was read.
pub(super) struct Owing {
    by_customer: HashMap<i64, (Decimal, Decimal)>,
    units: Option<MinorUnits>,
    deposits_held: HashMap<i64, Decimal>,
}

impl Owing {
    pub(super) async fn read(
        db: &mut bilibi_database::Db,
        pages: &Pages,
        scope: &Scope,
    ) -> Option<Self> {
        let today = pages.today(db, scope).await;
        let report = pages
            .read(
                db,
                scope,
                "finance.receivables.aging.get",
                json!({"as_of": today}),
            )
            .await
            .ok()?;
        let report: Report = serde_json::from_value(report).ok()?;
        Some(Self {
            units: MinorUnits::new(i64::from(report.minor_units)),
            by_customer: report
                .customers
                .into_iter()
                .map(|c| {
                    let owed: Decimal = c.bucket_totals.iter().sum();
                    let overdue: Decimal = c.bucket_totals.iter().skip(1).sum();
                    (c.customer_id, (owed, overdue))
                })
                .collect(),
            deposits_held: report.deposits_held,
        })
    }

    fn held(&self, customer: i64) -> Result<Html> {
        match self.deposits_held.get(&customer) {
            Some(amount) => {
                super::deposits::held_link(customer, &Money::display_decimal(*amount, self.units))
            }
            None => f::tabular("—"),
        }
    }

    /// The Owed, Overdue and Deposits held cells of one customer: each amount
    /// opens the invoices or deposits behind it, and none reads "—".
    pub(super) fn cells(&self, row: FlexRow, customer: i64) -> Result<FlexRow> {
        let (owed, overdue) = self.by_customer.get(&customer).copied().unwrap_or_default();
        let cell = |amount: Decimal, status: &str| -> Result<Html> {
            if amount.is_zero() {
                return f::tabular("—");
            }
            f::link(
                &format!("{INVOICES}?customer={customer}&status={status}"),
                &Money::display_decimal(amount, self.units),
            )
        };
        Ok(row
            .slot("owed", cell(owed, "unpaid")?)
            .slot("overdue", cell(overdue, "overdue")?)
            .slot("held", self.held(customer)?))
    }
}
