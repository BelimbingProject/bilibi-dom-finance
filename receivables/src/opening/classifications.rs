//! Account classification parsing and validation for opening receivables
//! control-account tie-outs.
use crate::{invalid, Receivables, Result};
use bilibi_agent_api::OperationClient;
use bilibi_finance_ledger::{AccountType, Money};
use bilibi_tenancy::Scope;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn opening_classifications(input: &Value) -> Result<BTreeMap<i64, String>> {
    let value = &input["opening_account_classifications"];
    let entries: Vec<(i64, &Value)> = if let Some(values) = value.as_object() {
        values
            .iter()
            .map(|(id, value)| {
                id.parse::<i64>()
                    .ok()
                    .filter(|id| *id > 0)
                    .map(|id| (id, value))
                    .ok_or_else(|| {
                        invalid(
                            "opening_account_classifications",
                            "account IDs must be positive integers",
                        )
                    })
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
                    .ok_or_else(|| {
                        invalid(
                            "opening_account_classifications",
                            "account IDs must be positive integers",
                        )
                    })
            })
            .collect::<Result<_>>()?
    } else {
        return Err(invalid(
            "opening_account_classifications",
            "must classify opening accounts by account ID",
        ));
    };
    if entries.len() > 10_000 {
        return Err(invalid(
            "opening_account_classifications",
            "must contain at most 10000 account classifications",
        ));
    }
    let mut classifications = BTreeMap::new();
    for (id, value) in entries {
        let classification = value.as_str().unwrap_or("");
        if !["receivables_control", "payables_control", "not_a_control"].contains(&classification) {
            return Err(invalid(
                "opening_account_classifications",
                "each account must be a receivables control, payables control, or not a control",
            ));
        }
        if classifications
            .insert(id, classification.to_owned())
            .is_some()
        {
            return Err(invalid(
                "opening_account_classifications",
                format!("account ID {id} is classified more than once"),
            ));
        }
    }
    Ok(classifications)
}

impl Receivables {
    pub(crate) async fn validate_opening_classifications(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
        input: &Value,
    ) -> Result<()> {
        let classifications = opening_classifications(input)?;
        let opening = self.ledger.opening_context_on(c, s, company).await?;
        let book = self.ledger.get_book_on(c, s, company).await?;
        let chart = self.ledger.list_accounts_on(c, s, company).await?;
        let mut expected = BTreeSet::new();
        for account in chart {
            let balance = opening
                .balances
                .get(&account.id)
                .copied()
                .unwrap_or(Money::ZERO);
            if (balance == Money::ZERO && !classifications.contains_key(&account.id))
                || account.is_group
                || ![AccountType::Asset, AccountType::Liability].contains(&account.account_type)
            {
                continue;
            }
            expected.insert(account.id);
            let classification = classifications.get(&account.id).ok_or_else(|| {
                invalid(
                    "opening_account_classifications",
                    format!(
                        "classify {} ({}) as a receivables control, payables control, or not a control",
                        account.code,
                        balance.display(book.minor_units)
                    ),
                )
            })?;
            if (classification == "receivables_control"
                && account.account_type != AccountType::Asset)
                || (classification == "payables_control"
                    && account.account_type != AccountType::Liability)
            {
                return Err(invalid(
                    "opening_account_classifications",
                    format!(
                        "{} has an incompatible control classification",
                        account.code
                    ),
                ));
            }
        }
        if let Some(id) = classifications.keys().find(|id| !expected.contains(id)) {
            return Err(invalid(
                "opening_account_classifications",
                format!("account ID {id} is not an eligible asset or liability account"),
            ));
        }
        Ok(())
    }
}
