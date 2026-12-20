//! Write submissions for `/finance/ledger/exchange-rates`, each calling the
//! reviewed `finance.ledger.exchange_rate.*` contracts through `PageContracts`.
use super::dialogs::{RateDraft, TypeDraft};
use super::ExchangeRates;
use crate::dates;
use crate::web::{Failure, DENIED};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{params, CommitStatus, StatusKind};
use serde_json::{json, Value};

impl ExchangeRates {
    pub(super) async fn submit_record_rate(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let posted = params::form_values_checked(value, "rate", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        let field = |k: &str| posted.get(k).map_or("", String::as_str).trim().to_owned();
        let mut draft = RateDraft {
            rate_type: field("rate_type"),
            from_currency: field("from_currency").to_uppercase(),
            to_currency: field("to_currency").to_uppercase(),
            effective_date: field("effective_date"),
            rate: field("rate"),
            source: field("source"),
            note: field("note"),
            refusal: Default::default(),
            notice: String::new(),
        };
        let mut input = json!({
            "rate_type": draft.rate_type,
            "from_currency": draft.from_currency,
            "to_currency": draft.to_currency,
            "effective_date": draft.effective_date,
            "rate": draft.rate,
        });
        if !draft.source.is_empty() {
            input["source"] = json!(draft.source);
        }
        if !draft.note.is_empty() {
            input["note"] = json!(draft.note);
        }
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "record_rate",
                "finance.ledger.exchange_rate.record",
                input,
            )
            .await?
        {
            Ok(_) => {
                self.flash.success(format!(
                    "Recorded {} → {} rate for {}.",
                    draft.from_currency,
                    draft.to_currency,
                    dates::display_text(&draft.effective_date)
                ));
                self.lookup.from_currency = draft.from_currency;
                self.lookup.to_currency = draft.to_currency;
                self.lookup.rate_type = draft.rate_type;
                self.rate_draft = None;
            }
            Err(Failure::Refused(refusal)) => {
                draft.refusal = refusal;
                self.rate_draft = Some(draft);
            }
            Err(failure) => {
                draft.notice = failure.text("The exchange rate");
                self.rate_draft = Some(draft);
            }
        }
        Ok(())
    }

    pub(super) async fn submit_supersede_rate(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let Some(mut draft) = self.supersede_draft.take() else {
            return Ok(());
        };
        let posted = params::form_values_checked(value, "supersede", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        let field = |k: &str| posted.get(k).map_or("", String::as_str).trim().to_owned();
        draft.rate = field("rate");
        draft.source = field("source");
        draft.note = field("note");
        draft.reason = field("reason");
        draft.refusal = Default::default();
        draft.notice.clear();
        let mut input = json!({
            "rate_id": draft.current.id,
            "rate": draft.rate,
            "reason": draft.reason,
        });
        if draft.source.is_empty() {
            input["clear_source"] = json!(true);
        } else {
            input["source"] = json!(draft.source);
        }
        if draft.note.is_empty() {
            input["clear_note"] = json!(true);
        } else {
            input["note"] = json!(draft.note);
        }
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "supersede_rate",
                "finance.ledger.exchange_rate.supersede",
                input,
            )
            .await?
        {
            Ok(_) => {
                self.flash.success(format!(
                    "Superseded {} → {} rate for {}.",
                    draft.current.from_currency,
                    draft.current.to_currency,
                    dates::display_text(&draft.current.effective_date)
                ));
            }
            Err(Failure::Refused(refusal)) => {
                draft.refusal = refusal;
                self.supersede_draft = Some(draft);
            }
            Err(failure) => {
                draft.notice = failure.text("The exchange rate");
                self.supersede_draft = Some(draft);
            }
        }
        Ok(())
    }

    pub(super) async fn submit_rate_type(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let posted = params::form_values_checked(value, "rate_type", params::FIELD_LIMIT)
            .map_err(Error::refused)?;
        let field = |k: &str| posted.get(k).map_or("", String::as_str).trim().to_owned();
        let mut draft = TypeDraft {
            code: field("code"),
            name: field("name"),
            description: field("description"),
            refusal: Default::default(),
            notice: String::new(),
        };
        let mut input = json!({
            "code": draft.code,
            "name": draft.name,
        });
        if !draft.description.is_empty() {
            input["description"] = json!(draft.description);
        }
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "create_rate_type",
                "finance.ledger.exchange_rate.type.create",
                input,
            )
            .await?
        {
            Ok(_) => {
                self.flash
                    .success(format!("Added rate type {}.", draft.name));
                self.type_draft = None;
            }
            Err(Failure::Refused(refusal)) => {
                draft.refusal = refusal;
                self.type_draft = Some(draft);
            }
            Err(failure) => {
                draft.notice = failure.text("The rate type");
                self.type_draft = Some(draft);
            }
        }
        Ok(())
    }

    pub(super) async fn submit_type_field(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let get = |k: &str| value.get(k).and_then(Value::as_str);
        let field = get("field").unwrap_or_default();
        if !matches!(field, "name" | "description") {
            return Err(Error::Invalid);
        }
        let id: i64 = get("id")
            .and_then(|s| s.parse().ok())
            .ok_or(Error::Invalid)?;
        let submitted = get("value").unwrap_or_default();
        let mut input = json!({"rate_type_id": id});
        if field == "description" && submitted.trim().is_empty() {
            input["clear_description"] = json!(true);
        } else {
            input[field] = json!(submitted.trim());
        }
        let key = format!("type-{id}-{field}");
        let label = if field == "name" {
            "label"
        } else {
            "description"
        };
        let status = match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "save_type_field",
                "finance.ledger.exchange_rate.type.update",
                input,
            )
            .await?
        {
            Ok(_) => CommitStatus::Saved,
            Err(Failure::Denied) => {
                self.notice = Some((StatusKind::Error, DENIED.into()));
                self.statuses.clear_saved();
                CommitStatus::Error(DENIED.into())
            }
            Err(Failure::Refused(refusal)) => {
                let reasons: Vec<String> = refusal.fields.into_values().flatten().collect();
                let refs: Vec<&str> = reasons.iter().map(String::as_str).collect();
                CommitStatus::refusal(label, submitted, &refs)
            }
            Err(failure) => CommitStatus::Error(failure.text("The rate type")),
        };
        self.statuses.put(key, status);
        Ok(())
    }

    pub(super) async fn submit_toggle_type(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let record = value
            .get("record")
            .and_then(Value::as_str)
            .ok_or(Error::Invalid)?;
        let (id_str, active_str) = record.split_once(':').ok_or(Error::Invalid)?;
        let id: i64 = id_str.parse().map_err(|_| Error::Invalid)?;
        let active: bool = active_str.parse().map_err(|_| Error::Invalid)?;
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "toggle_type",
                "finance.ledger.exchange_rate.type.update",
                json!({"rate_type_id": id, "active": active}),
            )
            .await?
        {
            Ok(_) => self.flash.success(if active {
                "Rate type activated."
            } else {
                "Rate type deactivated."
            }),
            Err(failure) => self.flash.error(failure.text("The rate type")),
        }
        Ok(())
    }

    pub(super) async fn submit_sync_rates(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        match self
            .pages
            .submit(
                db,
                scope,
                credential,
                "sync_rates",
                "finance.ledger.exchange_rate.feed.sync",
                json!({}),
            )
            .await?
        {
            Ok(value) => {
                let result = &value["result"];
                let provider = result["provider_label"]
                    .as_str()
                    .or_else(|| result["provider"].as_str())
                    .unwrap_or("public");
                let rate_type = result["rate_type"].as_str().unwrap_or("spot");
                self.flash.success(format!(
                    "Queued {provider} exchange-rate sync into {rate_type} rates."
                ));
            }
            Err(Failure::Refused(refusal)) => {
                let message = refusal
                    .fields
                    .values()
                    .flatten()
                    .next()
                    .cloned()
                    .unwrap_or_else(|| "Could not queue exchange-rate sync.".into());
                self.flash.error(message);
            }
            Err(failure) => self.flash.error(failure.text("Exchange-rate sync")),
        }
        Ok(())
    }
}
