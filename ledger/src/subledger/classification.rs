//! Which opening accounts are controls. A person classifies every opening
//! asset and liability, so a control that has no source rows cannot be missed.
use super::{refuse, Control, Result};
use crate::{Account, AccountType, Book, Money, OpeningContext};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const FIELD: &str = "opening_account_classifications";

/// The classification of each account id, from the list an operation takes or
/// the object a retained batch keeps.
pub fn classifications(input: &Value) -> Result<BTreeMap<i64, String>> {
    let not_an_id = || refuse(FIELD, "account IDs must be positive integers");
    let value = &input[FIELD];
    let entries: Vec<(i64, &Value)> = if let Some(values) = value.as_object() {
        values
            .iter()
            .map(|(id, value)| {
                id.parse::<i64>()
                    .ok()
                    .filter(|id| *id > 0)
                    .map(|id| (id, value))
                    .ok_or_else(not_an_id)
            })
            .collect::<Result<_>>()?
    } else if let Some(values) = value.as_array() {
        values
            .iter()
            .map(|value| {
                value["account_id"]
                    .as_i64()
                    .filter(|id| *id > 0)
                    .map(|id| (id, &value["classification"]))
                    .ok_or_else(not_an_id)
            })
            .collect::<Result<_>>()?
    } else {
        return Err(refuse(
            FIELD,
            "must classify opening accounts by account ID",
        ));
    };
    if entries.len() > 10_000 {
        return Err(refuse(
            FIELD,
            "must contain at most 10000 account classifications",
        ));
    }
    let mut classifications = BTreeMap::new();
    for (id, value) in entries {
        let classification = value.as_str().unwrap_or("");
        if ![
            Control::Receivables.code(),
            Control::Payables.code(),
            "not_a_control",
        ]
        .contains(&classification)
        {
            return Err(refuse(
                FIELD,
                "each account must be a receivables control, payables control, or not a control",
            ));
        }
        if classifications
            .insert(id, classification.to_owned())
            .is_some()
        {
            return Err(refuse(
                FIELD,
                format!("account ID {id} is classified more than once"),
            ));
        }
    }
    Ok(classifications)
}

/// The opening accounts as classified, and the ones that are this register's
/// controls.
pub struct Classified {
    pub accounts: Vec<Value>,
    pub controls: BTreeSet<i64>,
}

impl Classified {
    /// Every opening asset and liability is classified, compatibly with its
    /// type, and nothing else is.
    pub fn check(
        control: Control,
        classifications: &BTreeMap<i64, String>,
        opening: &OpeningContext,
        chart: &[Account],
        book: &Book,
    ) -> Result<Self> {
        let mut accounts = Vec::new();
        let mut controls = BTreeSet::new();
        let mut expected = BTreeSet::new();
        for account in chart {
            let balance = opening.balance(account.id);
            if (balance == Money::ZERO && !classifications.contains_key(&account.id))
                || !eligible(account)
            {
                continue;
            }
            expected.insert(account.id);
            let classification = classifications.get(&account.id).ok_or_else(|| {
                refuse(
                    FIELD,
                    format!(
                        "classify {} ({}) as a receivables control, payables control, or not a control",
                        account.code,
                        balance.display(book.minor_units)
                    ),
                )
            })?;
            if (classification == Control::Receivables.code()
                && account.account_type != AccountType::Asset)
                || (classification == Control::Payables.code()
                    && account.account_type != AccountType::Liability)
            {
                return Err(refuse(
                    FIELD,
                    format!(
                        "{} has an incompatible control classification",
                        account.code
                    ),
                ));
            }
            if classification == control.code() {
                controls.insert(account.id);
            }
            accounts.push(json!({"account_id":account.id,"account_code":account.code,"account_name":account.name,"account_type":account.account_type,"opening_balance":balance,"classification":classification}));
        }
        if let Some(id) = classifications.keys().find(|id| !expected.contains(id)) {
            return Err(refuse(
                FIELD,
                format!("account ID {id} is not an eligible asset or liability account"),
            ));
        }
        Ok(Self { accounts, controls })
    }

    /// The account the module posts to is one of the controls when it opened
    /// with a balance, and there is at least one control to tie out to.
    pub fn check_configured(
        &self,
        control: Control,
        configured: i64,
        opening: &OpeningContext,
    ) -> Result<()> {
        let name = control.name();
        if opening.balance(configured) != Money::ZERO && !self.controls.contains(&configured) {
            return Err(refuse(
                FIELD,
                format!("the configured {name} account must be classified as a {name} control"),
            ));
        }
        if self.controls.is_empty() {
            return Err(refuse(
                FIELD,
                format!("classify at least one approved opening account as a {name} control"),
            ));
        }
        Ok(())
    }
}

/// An account a source must classify: an asset or a liability that posts.
pub(super) fn eligible(account: &Account) -> bool {
    !account.is_group
        && [AccountType::Asset, AccountType::Liability].contains(&account.account_type)
}

#[cfg(test)]
mod tests {
    use super::{super::Refusal, classifications};
    use serde_json::json;

    fn refused(value: serde_json::Value) -> String {
        match classifications(&json!({ "opening_account_classifications": value })) {
            Err(Refusal::Invalid(fields)) => fields[0].message.clone(),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_submitted_list_and_a_retained_object_read_the_same() {
        let list = classifications(&json!({"opening_account_classifications":[
            {"account_id":7,"classification":"payables_control"},
            {"account_id":3,"classification":"not_a_control"}]}))
        .unwrap();
        let kept = classifications(&json!({"opening_account_classifications":list})).unwrap();
        assert_eq!(list, kept);
        assert_eq!(list[&7], "payables_control");
    }

    #[test]
    fn one_account_has_one_known_classification() {
        assert_eq!(
            refused(json!([
                {"account_id":7,"classification":"payables_control"},
                {"account_id":7,"classification":"not_a_control"}])),
            "account ID 7 is classified more than once"
        );
        assert!(refused(json!({"7":"control"})).starts_with("each account must be"));
        assert!(refused(json!({"0":"not_a_control"})).starts_with("account IDs must be"));
    }
}
