//! Contract calls, read/review/commit envelopes and refusal wording for ledger pages.
use super::{view, Flash, Pages, PAGES};
use bilibi_agent_api::{page::Call, Error as ContractError};
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use serde_json::{json, Value};
use std::collections::BTreeMap;

impl Pages {
    /// The names of the people a page mentions (`crate::People`).
    pub(crate) async fn people(
        &self,
        db: &Db,
        scope: &Scope,
        ids: impl IntoIterator<Item = Option<i64>>,
    ) -> Result<crate::People> {
        let client = db.get().await?;
        Ok(crate::People::read(&self.directory, &**client, scope, ids).await)
    }

    /// The company the signed-in person works in now: the session's current
    /// company, as every Finance page reads it (Bilibi ADR 09). It chooses
    /// where a page looks and grants nothing; the contract proves the reach.
    pub(crate) fn company(scope: &Scope) -> Option<i64> {
        scope.current_company().map(|id| id.get())
    }

    pub(crate) async fn allowed(&self, db: &Db, scope: &Scope, capability: &str) -> Result<bool> {
        let client = db.get().await?;
        Ok(bilibi_authz::effective_capabilities(&**client, scope)
            .await?
            .contains(capability))
    }

    pub(crate) async fn display(&self, db: &Db, scope: &Scope) -> Result<DisplayContext> {
        let client = db.get().await?;
        let locale = self.locales.resolve(&**client, scope, None).await?.locale;
        match self
            .display
            .display(&**client, scope, scope.current_company(), locale)
            .await
        {
            // An archived company still shows its history; fall back to the
            // person's own clock, as the other Finance pages do.
            Err(Error::Forbidden) => self.display.display(&**client, scope, None, locale).await,
            result => result,
        }
    }

    pub(crate) async fn today(&self, db: &bilibi_database::Db, scope: &Scope) -> Result<Date> {
        let client = db.get().await?;
        bilibi_datetime::company_today(&**client, scope, scope.current_company()).await
    }

    pub(crate) fn call<'a>(
        &self,
        scope: &'a Scope,
        credential: &'a str,
        event: &'a str,
        contract: &'static str,
    ) -> Call<'a> {
        Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract,
        }
    }

    /// A read contract about the current company, answered as a page reads it.
    pub(crate) async fn read(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        key: &str,
        input: Value,
    ) -> Result<Read> {
        let Some(company) = Self::company(scope) else {
            return Ok(Read::NoCompany);
        };
        self.read_in(db, scope, company, key, input).await
    }

    /// A read contract about a named company. The contract proves the reach
    /// and the capability again, so a company the person cannot reach is
    /// `Read::Denied`, never data.
    pub(crate) async fn read_in(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
        key: &str,
        mut input: Value,
    ) -> Result<Read> {
        input["company_id"] = json!(company);
        match self.contracts.read(db, scope, key, &input).await {
            Ok(value) => Ok(Read::Found(value["result"].clone())),
            Err(error) => Ok(match failure(error)? {
                Failure::Denied => Read::Denied,
                Failure::Refused(refusal) => Read::Refused(refusal.message()),
                Failure::Changed | Failure::Failed => Read::Failed,
            }),
        }
    }

    /// A reviewed form: the contract's preview and commit in one transaction.
    pub(crate) async fn submit(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        contract: &'static str,
        input: Value,
    ) -> Result<std::result::Result<Value, Failure>> {
        let Some(company) = Self::company(scope) else {
            return Ok(Err(Failure::Denied));
        };
        self.submit_in(db, scope, company, credential, event, contract, input)
            .await
    }

    pub(crate) async fn submit_in(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
        credential: &str,
        event: &str,
        contract: &'static str,
        mut input: Value,
    ) -> Result<std::result::Result<Value, Failure>> {
        input["company_id"] = json!(company);
        let call = self.call(scope, credential, event, contract);
        match self.contracts.submit(db, &call, input).await {
            Ok(value) => Ok(Ok(value)),
            Err(error) => Ok(Err(failure(error)?)),
        }
    }

    /// The review half of a confirmation: the contract's own summary of what
    /// will change.
    pub(crate) async fn review(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        contract: &'static str,
        input: Value,
    ) -> Result<std::result::Result<Review, Failure>> {
        let Some(company) = Self::company(scope) else {
            return Ok(Err(Failure::Denied));
        };
        self.review_in(db, scope, company, credential, event, contract, input)
            .await
    }

    pub(crate) async fn review_in(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
        credential: &str,
        event: &str,
        contract: &'static str,
        mut input: Value,
    ) -> Result<std::result::Result<Review, Failure>> {
        input["company_id"] = json!(company);
        let call = self.call(scope, credential, event, contract);
        match self.contracts.preview(db, &call, input.clone()).await {
            Ok(value) => {
                let result = &value["results"][0];
                if result["valid"].as_bool() == Some(true) {
                    return Ok(Ok(Review {
                        input,
                        facts: result["preview"]["result"]["changes"].clone(),
                    }));
                }
                Ok(Err(Failure::Refused(Refusal::from_review(result))))
            }
            Err(error) => Ok(Err(failure(error)?)),
        }
    }

    /// The current company's name, so a page can say whose book it shows.
    /// Display only: a company the directory cannot name is "Company
    /// unavailable", never a refusal.
    pub(crate) async fn company_name(&self, db: &Db, scope: &Scope) -> Result<String> {
        let Some(company) = Self::company(scope) else {
            return Ok(String::new());
        };
        let id = bilibi_party_ids::OrganisationId::new(company).map_err(|_| Error::NotFound)?;
        let client = db.get().await?;
        Ok(self
            .parties
            .organisation_name(&**client, scope, id)
            .await?
            .map(|company| company.name)
            .unwrap_or_else(|| "Company unavailable".into()))
    }

    /// Name an explicit chart target only from the shared reachable list.
    /// Core's organisation-name read also names directory-only companies;
    /// that is broader than the companies an accountant can work in.
    pub(crate) async fn company_name_in(
        &self,
        db: &bilibi_database::Db,
        scope: &Scope,
        company: i64,
    ) -> Result<String> {
        if Some(company) == Self::company(scope) {
            return self.company_name(db, scope).await;
        }
        Ok(self
            .companies(db, scope)
            .await?
            .into_iter()
            .find(|c| c.id == company)
            .map(|c| c.name)
            .unwrap_or_else(|| "Company unavailable".into()))
    }

    /// The companies the person may work in, by name: what the top bar's
    /// switcher offers. Listing a company grants nothing; every read and
    /// write below still proves its own target. Archived companies are left
    /// out, as everywhere else.
    pub(crate) async fn companies(&self, db: &Db, scope: &Scope) -> Result<Vec<Company>> {
        let client = db.get().await?;
        let mut list: Vec<Company> = self
            .parties
            .reachable_organisations(&**client, scope)
            .await?
            .into_iter()
            .filter(|company| !company.archived)
            .map(|company| Company {
                id: company.id.get(),
                name: company.name,
            })
            .collect();
        list.sort_by_key(|company| company.name.to_lowercase());
        Ok(list)
    }

    pub(crate) async fn commit(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        contract: &'static str,
        review: Review,
    ) -> Result<std::result::Result<Value, Failure>> {
        let call = self.call(scope, credential, event, contract);
        match self.contracts.commit(db, &call, review.input).await {
            Ok(value) => Ok(Ok(value)),
            Err(error) => Ok(Err(failure(error)?)),
        }
    }
}

impl Pages {
    /// The whole chart, by code: the contract pages 100 accounts at a time
    /// and the pages follow its cursor (up to 5,000 accounts).
    pub(crate) async fn chart(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<std::result::Result<Vec<view::Account>, Read>> {
        let Some(company) = Self::company(scope) else {
            return Ok(Err(Read::NoCompany));
        };
        self.chart_in(db, scope, company).await
    }

    pub(crate) async fn chart_in(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
    ) -> Result<std::result::Result<Vec<view::Account>, Read>> {
        let mut all = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..50 {
            let mut input = json!({"page_size": 100});
            if let Some(code) = &after {
                input["after_code"] = json!(code);
            }
            match self
                .read_in(db, scope, company, "finance.ledger.account.list", input)
                .await?
            {
                Read::Found(value) => {
                    all.extend(
                        view::parse::<Vec<view::Account>>(value["records"].clone())
                            .unwrap_or_default(),
                    );
                    after = value["next_after_code"].as_str().map(str::to_owned);
                    if after.is_none() {
                        break;
                    }
                }
                other => return Ok(Err(other)),
            }
        }
        Ok(Ok(all))
    }

    /// One company's chart balances and group totals as of today, or `None`
    /// when its book or figures cannot be read through the contract.
    pub(crate) async fn chart_figures_in(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
    ) -> Result<Option<view::ChartBalances>> {
        let today = self.today(db, scope).await?;
        Ok(
            match self
                .read_in(
                    db,
                    scope,
                    company,
                    "finance.ledger.chart_balance.get",
                    json!({"as_of": today.to_string()}),
                )
                .await?
            {
                Read::Found(value) => view::parse(value),
                _ => None,
            },
        )
    }

    /// The company's book, its controls, and what refused when it cannot be read.
    pub(crate) async fn book(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
    ) -> Result<std::result::Result<view::BookState, Read>> {
        let Some(company) = Self::company(scope) else {
            return Ok(Err(Read::NoCompany));
        };
        self.book_in(db, scope, company).await
    }

    /// Every fiscal year of a named company, oldest first: the contract pages
    /// 100 at a time and the pages follow its cursor.
    pub(crate) async fn years_in(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
    ) -> Result<std::result::Result<Vec<view::Year>, Read>> {
        let mut all = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..20 {
            let mut input = json!({"page_size": 100});
            if let Some(date) = &after {
                input["after_start_date"] = json!(date);
            }
            match self
                .read_in(db, scope, company, "finance.ledger.fiscal_year.list", input)
                .await?
            {
                Read::Found(value) => {
                    all.extend(
                        view::parse::<Vec<view::Year>>(value["records"].clone())
                            .unwrap_or_default(),
                    );
                    after = value["next_after_start_date"].as_str().map(str::to_owned);
                    if after.is_none() {
                        break;
                    }
                }
                other => return Ok(Err(other)),
            }
        }
        Ok(Ok(all))
    }

    /// The book of a named company; see [`Pages::read_in`].
    pub(crate) async fn book_in(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
    ) -> Result<std::result::Result<view::BookState, Read>> {
        Ok(
            match self
                .read_in(db, scope, company, "finance.ledger.book.get", json!({}))
                .await?
            {
                Read::Found(value) => match view::parse(value) {
                    Some(state) => Ok(state),
                    None => Err(Read::Failed),
                },
                other => Err(other),
            },
        )
    }

    pub(crate) async fn year_notice_in(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        company: i64,
    ) -> Option<crate::NextYearNotice> {
        crate::read_next_year_notice_in(&self.contracts, db, scope, company, false).await
    }

    pub(crate) async fn open_next_year(
        &self,
        db: &mut bilibi_database::Db,
        scope: &Scope,
        credential: &str,
        payload: &Value,
        flash: &mut Flash,
    ) -> Result<()> {
        let outcome =
            crate::open_next_year(&self.contracts, db, scope, credential, PAGES, payload).await?;
        flash.set(outcome);
        Ok(())
    }
}

/// A company the person may work in, named for a choice.
#[derive(Clone, Debug)]
pub(crate) struct Company {
    pub id: i64,
    pub name: String,
}

/// What a read contract answered.
pub(crate) enum Read {
    Found(Value),
    NoCompany,
    Denied,
    Refused(String),
    Failed,
}

/// A reviewed confirmation waiting for the person's answer.
#[derive(Clone)]
pub(crate) struct Review {
    pub input: Value,
    pub facts: Value,
}

/// Why a write did not happen, in the terms a page needs.
pub(crate) enum Failure {
    /// The person may not do this.
    Denied,
    /// The ledger refused the values or the state, with its own words.
    Refused(Refusal),
    /// The record changed after it was shown, or the confirmation lapsed.
    Changed,
    Failed,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Refusal {
    pub fields: BTreeMap<String, Vec<String>>,
}
impl Refusal {
    fn from_review(result: &Value) -> Self {
        let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if let Some(map) = result["error"]["fields"].as_object() {
            for (field, messages) in map {
                fields.insert(
                    field.clone(),
                    messages
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|m| m.as_str().map(str::to_owned))
                        .collect(),
                );
            }
        } else if result["error"]["code"].as_str() == Some("missing_capability") {
            fields.insert("base".into(), vec![denied()]);
        }
        Self { fields }
    }
    /// The messages that belong to no field of the form, or all of them when
    /// the form has no field to show them beside.
    pub(crate) fn message(&self) -> String {
        let mut messages: Vec<String> = Vec::new();
        for (field, list) in &self.fields {
            for message in list {
                if field == "base" || field.is_empty() {
                    messages.push(message.clone());
                } else {
                    messages.push(error_text(field, message));
                }
            }
        }
        if messages.is_empty() {
            "Nothing was changed. Reload the page and try again.".into()
        } else {
            messages
                .into_iter()
                .map(|m| {
                    if m.ends_with(['.', '!', '?']) {
                        m
                    } else {
                        format!("{m}.")
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        }
    }
    /// The messages of one field (a `lines.0.debit` path counts for `lines`).
    pub(crate) fn field(&self, name: &str) -> Vec<String> {
        self.fields
            .iter()
            .filter(|(path, _)| *path == name || path.ends_with(&format!(".{name}")))
            .flat_map(|(_, messages)| messages.iter().cloned())
            .collect()
    }
    /// What the form should say in its own alert: the messages that belong to
    /// no field, and those of a field the form shows no place for (a total
    /// that does not balance is a refusal of `lines`, not of one input).
    pub(crate) fn alert(&self, placed: &[&str]) -> Vec<String> {
        let mut messages = self.fields.get("base").cloned().unwrap_or_default();
        for (path, list) in &self.fields {
            let last = path.rsplit('.').next().unwrap_or(path);
            if path != "base" && !placed.contains(&last) {
                messages.extend(list.iter().map(|m| error_text(path, m)));
            }
        }
        messages
    }
}

pub(crate) fn denied() -> String {
    bilibi_ui::forbidden("do that")
}

/// One field's refusal as a sentence: "Code has already been taken."
pub(crate) fn error_text(field: &str, message: &str) -> String {
    // A refusal of the lines as a whole, or of one line ("a line has either a
    // debit or a credit"), already reads as a sentence.
    let label = if field.ends_with("lines") || message.starts_with("a line ") {
        String::new()
    } else {
        field_label(field)
    };
    bilibi_ui::error_sentence(&label, message)
}

fn field_label(path: &str) -> String {
    let last = path.rsplit('.').next().unwrap_or(path);
    match last {
        "entry_date" => "Date".into(),
        "csv" => "Opening balances CSV".into(),
        "account_id" => "Account".into(),
        "currency_code" | "transaction_currency_code" => "Currency".into(),
        "exchange_rate" => "Exchange rate".into(),
        "rate_type" => "Rate type".into(),
        "transaction_debit" => "Debit".into(),
        "transaction_credit" => "Credit".into(),
        "minor_units" => "Decimal places".into(),
        "start_date" => "Start date".into(),
        "end_date" => "End date".into(),
        "account_kind" => "Account type".into(),
        "account_code_from" => "From account code".into(),
        "account_code_to" => "To account code".into(),
        "account_role" => "Inventory role".into(),
        "counterpart_role" => "Counterpart role".into(),
        "inventory_account_id" => "Inventory account".into(),
        "counterpart_account_id" => "Counterpart account".into(),
        "party_kind" | "party_id" => "Party".into(),
        other => {
            let text = other.replace('_', " ");
            let mut chars = text.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        }
    }
}

/// Sorts a contract error into what a page does about it. Only a signed-out
/// browser or a missing sign-in code ends the page; everything else is a
/// message on it.
fn failure(error: ContractError) -> Result<Failure> {
    Ok(match error {
        ContractError::Backend(error @ (Error::Unauthorized | Error::StepUpRequired { .. })) => {
            return Err(error);
        }
        ContractError::Forbidden | ContractError::Backend(Error::Forbidden) => Failure::Denied,
        ContractError::InvalidInput(fields) => Failure::Refused(Refusal {
            fields: fields.into_iter().collect(),
        }),
        ContractError::Backend(Error::Conflict) => Failure::Changed,
        ContractError::PlanRejected(results) => Failure::Refused(Refusal::from_review(&results[0])),
        ContractError::NotFound | ContractError::Backend(Error::NotFound) => {
            Failure::Refused(Refusal {
                fields: BTreeMap::from([(
                    "base".into(),
                    vec!["That record no longer exists.".into()],
                )]),
            })
        }
        _ => Failure::Failed,
    })
}

impl Failure {
    /// The one sentence a page shows for it.
    pub(crate) fn text(&self, what: &str) -> String {
        match self {
            Self::Denied => denied(),
            Self::Refused(refusal) => refusal.message(),
            Self::Changed => bilibi_ui::stale_record().into(),
            Self::Failed => format!("{what} was not saved. Try again."),
        }
    }
}
