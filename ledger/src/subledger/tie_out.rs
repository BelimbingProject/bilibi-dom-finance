//! Tying a register to the approved opening entry, control by control.
use super::{classification::FIELD, refuse, Control, Result};
use crate::{Account, MinorUnits, Money, OpeningContext};
use bilibi_database::Error;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The open items of a register added up on each control: `charges` are
/// invoices or bills, `credits` the credits still to use.
#[derive(Debug, Default)]
pub struct Register {
    charges: BTreeMap<i64, Money>,
    credits: BTreeMap<i64, Money>,
}

impl Register {
    /// Adds an open item in book currency, refusing a total the book cannot
    /// hold.
    pub fn add(
        &mut self,
        control: i64,
        amount: Money,
        is_credit: bool,
        units: MinorUnits,
    ) -> std::result::Result<(), String> {
        let side = if is_credit {
            &mut self.credits
        } else {
            &mut self.charges
        };
        let total = side.entry(control).or_insert(Money::ZERO);
        *total = Money::new((*total + amount).amount(), units).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn of(side: &BTreeMap<i64, Money>, control: i64) -> Money {
        side.get(&control).copied().unwrap_or(Money::ZERO)
    }

    /// What each control holds as the ledger signs it: a receivable is a debit
    /// (positive), a payable a credit (negative).
    pub fn ledger_balances(&self, control: Control) -> BTreeMap<i64, Money> {
        self.charges
            .keys()
            .chain(self.credits.keys())
            .map(|&id| (id, self.ledger_balance(control, id)))
            .collect()
    }

    fn ledger_balance(&self, control: Control, id: i64) -> Money {
        let owed = Self::of(&self.charges, id) - Self::of(&self.credits, id);
        match control {
            Control::Receivables => owed,
            Control::Payables => Money::ZERO - owed,
        }
    }

    /// Every control agrees with the opening entry to the last minor unit. A
    /// control that opened at zero needs rows on both sides to show why.
    pub fn tie_out(
        &self,
        control: Control,
        controls: &BTreeSet<i64>,
        chart: &[Account],
        opening: &OpeningContext,
        units: MinorUnits,
    ) -> Result<Vec<Value>> {
        let mut reconciliation = Vec::new();
        for &id in controls {
            let account = chart.iter().find(|a| a.id == id).ok_or(Error::Internal)?;
            let expected = opening.balance(id);
            if expected == Money::ZERO
                && (!self.charges.contains_key(&id) || !self.credits.contains_key(&id))
            {
                return Err(refuse(
                    FIELD,
                    format!(
                        "{} may be classified as a zero-balance {} control only with offsetting {} rows",
                        account.code,
                        control.name(),
                        control.offsetting()
                    ),
                ));
            }
            let total = self.ledger_balance(control, id);
            if total != expected {
                return Err(refuse(
                    "csv",
                    format!(
                        "{} on {} total {} but the approved opening balance is {} (difference {})",
                        control.items(),
                        account.code,
                        total.display(units),
                        expected.display(units),
                        (total - expected).display(units)
                    ),
                ));
            }
            let (charges, credits) = (Self::of(&self.charges, id), Self::of(&self.credits, id));
            let mut tie = json!({"account_id":id,"account_code":account.code,"register_balance":charges-credits,"difference":Money::ZERO});
            match control {
                Control::Receivables => {
                    tie["gross_debits"] = json!(charges);
                    tie["gross_credits"] = json!(credits);
                    tie["opening_balance"] = json!(expected);
                }
                Control::Payables => {
                    tie["gross_debits"] = json!(credits);
                    tie["gross_credits"] = json!(charges);
                    tie["opening_balance"] = json!(Money::ZERO - expected);
                    tie["ledger_opening_balance"] = json!(expected);
                    tie["balance_basis"] = json!("credit_positive");
                }
            }
            reconciliation.push(tie);
        }
        Ok(reconciliation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cents() -> MinorUnits {
        MinorUnits::new(2).unwrap()
    }
    fn money(text: &str) -> Money {
        Money::parse(text, cents()).unwrap()
    }
    fn register() -> Register {
        let mut register = Register::default();
        for (amount, is_credit) in [("70.10", false), ("30.00", false), ("25.05", true)] {
            register.add(1, money(amount), is_credit, cents()).unwrap();
        }
        register
    }

    #[test]
    fn credits_reduce_what_is_owed_on_a_control() {
        let owed = register().ledger_balances(Control::Receivables);
        assert_eq!(owed[&1], money("75.05"));
    }

    #[test]
    fn a_payable_is_the_same_balance_with_the_ledgers_credit_sign() {
        let owed = register().ledger_balances(Control::Payables);
        assert_eq!(owed[&1], money("-75.05"));
    }

    #[test]
    fn a_control_with_only_credits_is_still_recognized() {
        let mut register = Register::default();
        register.add(2, money("5.00"), true, cents()).unwrap();
        let owed = register.ledger_balances(Control::Receivables);
        assert_eq!(owed[&2], money("-5.00"));
    }

    #[test]
    fn a_total_the_book_cannot_hold_is_refused() {
        let mut register = Register::default();
        let large = money("9999999999999999.99");
        register.add(1, large, false, cents()).unwrap();
        assert!(register.add(1, large, false, cents()).is_err());
    }
}
