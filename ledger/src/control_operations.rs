//! Controlled bookkeeping, separation of duties and approval-exception reviews.
//! The reports pages and an agent plan call these; each write joins the plan
//! transaction and rechecks its capability there.
use crate::{
    agent_operations::{allowed_on, fence, invalid},
    bookkeeping, controlled_view, duties, join, people, preview_lock, same_person, separation_view,
    ApprovalExceptionQuery, FieldError, Ledger, LedgerError, Result, MANAGE_CONTROLLED_BOOKKEEPING,
    MANAGE_DUTY_SEPARATION, MODULE, REVIEW_EXCEPTIONS, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, ReadHandler,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

fn company_id(scope: &Scope, input: &Value) -> Result<i64> {
    crate::company_input::ledger_target(scope, input)
}

fn reason(input: &Value) -> Option<&str> {
    match input.get("reason") {
        Some(Value::String(text)) => Some(text.as_str()),
        _ => None,
    }
}

fn note(input: &Value) -> Option<&str> {
    match input.get("note") {
        Some(Value::String(text)) => Some(text.as_str()),
        _ => None,
    }
}

/// The `people` of a separation change; omitted keeps the company's number.
fn count(input: &Value) -> Result<Option<i16>> {
    match &input["people"] {
        Value::Null => Ok(None),
        value => value
            .as_i64()
            .and_then(|count| i16::try_from(count).ok())
            .map(Some)
            .ok_or_else(|| LedgerError::Invalid(vec![FieldError::new("people", "must be 2 or 3")])),
    }
}

fn flag(input: &Value, field: &'static str) -> Result<bool> {
    input[field]
        .as_bool()
        .ok_or_else(|| LedgerError::Invalid(vec![FieldError::new(field, "is required")]))
}

fn optional_flag(input: &Value, field: &'static str) -> Result<Option<bool>> {
    match &input[field] {
        Value::Null => Ok(None),
        Value::Bool(value) => Ok(Some(*value)),
        _ => Err(LedgerError::Invalid(vec![FieldError::new(
            field,
            "must be a boolean",
        )])),
    }
}

fn resolve_separation(
    current_required: bool,
    current_people: i16,
    required: Option<bool>,
    people_needed: Option<i16>,
    reason: Option<&str>,
) -> Result<(bool, i16, Option<String>)> {
    if let Some(count) = people_needed {
        duties::validate_people(count).map_err(LedgerError::Invalid)?;
    }
    let required = match (required, people_needed) {
        (Some(required), _) => required,
        (None, Some(_)) if current_required => true,
        (None, Some(_)) => {
            return Err(LedgerError::Invalid(vec![FieldError::new(
                "required",
                "is off; turn separation of duties on first",
            )]));
        }
        (None, None) => {
            return Err(LedgerError::Invalid(vec![FieldError::new(
                "required",
                "is required",
            )]));
        }
    };
    let reason = duties::validate_change(required, reason).map_err(LedgerError::Invalid)?;
    let count = people_needed.unwrap_or(current_people);
    duties::validate_people(count).map_err(LedgerError::Invalid)?;
    Ok((required, count, reason))
}

fn output() -> Value {
    json!({"type": "object"})
}

fn controlled_schema() -> Value {
    json!({
        "type": "object",
        "required": ["controlled"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "controlled": {"type": "boolean", "description": "True turns controlled bookkeeping on. False turns it off and records an override."},
            "reason": {"type": "string", "maxLength": 500, "description": "Required when turning controlled bookkeeping off."}
        }
    })
}

fn separation_schema() -> Value {
    json!({
        "type": "object",
        "required": [],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "required": {"type": "boolean", "description": "True requires someone else to approve. False allows same-person approvals and lists them. Omit with people to change the payment count only while separation is required."},
            "people": {"type": "integer", "enum": [2, 3], "description": "People a payment takes where required. 2: whoever recorded a bill cannot approve it or release its payment. 3: whoever approved it cannot release it either. Omit to keep the company's number."},
            "reason": {"type": "string", "maxLength": 500, "description": "Required when turning separation of duties off."}
        }
    })
}

fn review_schema() -> Value {
    json!({
        "type": "object",
        "required": ["exception_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "exception_id": {"type": "integer", "minimum": 1},
            "note": {"type": "string", "maxLength": 500}
        }
    })
}

fn exception_list_schema() -> Value {
    json!({
        "type": "object",
        "required": [],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "recorded_from": {"type": "string", "format": "date-time"},
            "recorded_before": {"type": "string", "format": "date-time"},
            "reviewed": {"type": "boolean", "description": "False lists exceptions awaiting review."},
            "after": {"type": "integer", "minimum": 1, "description": "Use next_after from the previous page."}
        }
    })
}

struct ListExceptions;

impl ReadHandler for ListExceptions {
    fn owner(&self) -> &'static str {
        MODULE
    }

    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company_id(scope, input).map_err(invalid)?;
            let timestamp = |field: &str| {
                input[field]
                    .as_str()
                    .map(str::parse::<jiff::Timestamp>)
                    .transpose()
                    .map_err(|_| invalid(LedgerError::InvalidOption))
            };
            let query = ApprovalExceptionQuery {
                recorded_from: timestamp("recorded_from")?,
                recorded_before: timestamp("recorded_before")?,
                reviewed: input["reviewed"].as_bool(),
                limit: Some(100),
                after: input["after"].as_i64(),
            };
            let sql = client.sql_client().await?;
            let exceptions = Ledger::list_approval_exceptions_on(sql, scope, company, &query)
                .await
                .map_err(invalid)?;
            let next_after = exceptions
                .last()
                .filter(|_| exceptions.len() == 100)
                .map(|row| row.exception_number);
            let records: Vec<_> = exceptions
                .iter()
                .map(|row| {
                    json!({
                        "id": row.id,
                        "exception_number": row.exception_number,
                        "source": row.source,
                        "action": row.action,
                        "subject": row.subject,
                        "reason": row.reason,
                        "override": row.overrides,
                        "same_person": row.same_person,
                        "recorded_at": row.recorded_at.to_string(),
                        "reviewed": row.review.is_some(),
                        "review_note": row.review.as_ref().and_then(|review| review.note.as_deref())
                    })
                })
                .collect();
            Ok(json!({"records": records, "next_after": next_after}).into())
        })
    }
}

async fn checked_review(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    exception_id: i64,
    note: Option<&str>,
) -> Result<(crate::ApprovalException, Option<String>)> {
    let note = duties::validate_note(note).map_err(LedgerError::Invalid)?;
    let exception = duties::exception(client, scope.tenant(), company_id, exception_id)
        .await?
        .ok_or(LedgerError::ExceptionNotFound)?;
    if exception.review.is_some() {
        return Err(LedgerError::AlreadyReviewed);
    }
    let reviewer = people(scope);
    let approver = (
        exception.approved_by_user_id,
        exception.approved_by_impersonator_id,
    );
    let preparer = exception
        .prepared_by_user_id
        .map(|user| (user, exception.prepared_by_impersonator_id));
    if same_person(reviewer, approver)
        || preparer.is_some_and(|preparer| same_person(reviewer, preparer))
    {
        return Err(LedgerError::ReviewerNotIndependent);
    }
    Ok((exception, note))
}

fn bookkeeping_view(view: &crate::ControlledBookkeeping) -> Value {
    json!({
        "controlled": view.controlled,
        "fiscal_years": view.fiscal_years,
        "change": view.change.as_ref().map(|change| json!({
            "change_number": change.change_number,
            "controlled": change.controlled,
            "reason": change.reason,
            "changed_at": change.changed_at.to_string(),
        })),
    })
}

fn separation_summary(view: &crate::DutySeparation) -> Value {
    json!({
        "required": view.required,
        "people": view.people,
        "change": view.change.as_ref().map(|change| json!({
            "change_number": change.change_number,
            "required": change.required,
            "people": change.people,
            "reason": change.reason,
            "changed_at": change.changed_at.to_string(),
        })),
    })
}

fn exception_summary(row: &crate::ApprovalException) -> Value {
    json!({
        "id": row.id,
        "exception_number": row.exception_number,
        "source": row.source,
        "action": row.action,
        "subject": row.subject,
        "reason": row.reason,
        "override": row.overrides,
        "same_person": row.same_person,
        "recorded_at": row.recorded_at.to_string(),
        "reviewed": row.review.is_some(),
        "review_note": row.review.as_ref().and_then(|review| review.note.as_deref()),
        "reviewed_at": row.review.as_ref().map(|review| review.reviewed_at.to_string()),
    })
}

async fn can_read(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
) -> bilibi_agent_api::Result<bool> {
    allowed_on(client, scope, company_id, VIEW)
        .await
        .map_err(|error| invalid(crate::support::refusal(error)))
}

impl Ledger {
    pub(crate) async fn set_controlled_bookkeeping_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        controlled: bool,
        reason: Option<&str>,
    ) -> Result<(crate::ControlledBookkeeping, bool)> {
        join(tx, scope, company_id, MANAGE_CONTROLLED_BOOKKEEPING).await?;
        let tenant = scope.tenant();
        let reason = bookkeeping::validate(controlled, reason).map_err(LedgerError::Invalid)?;
        if bookkeeping::controlled(tx.sql(), tenant, company_id).await? == controlled {
            return Ok((controlled_view(tx.sql(), tenant, company_id).await?, false));
        }
        let (actor, impersonator) = people(scope);
        tx.mutate(move |sql| {
            Box::pin(async move {
                let (id, recorded) = bookkeeping::record(
                    sql,
                    tenant,
                    company_id,
                    actor,
                    impersonator,
                    controlled,
                    reason.as_deref(),
                )
                .await?;
                let mut changes = vec![bilibi_database::Change {
                    kind: "finance.ledger.bookkeeping_change".into(),
                    id,
                    old: serde_json::Value::Null,
                    new: recorded,
                }];
                if let (false, Some(reason)) = (controlled, reason.as_deref()) {
                    changes.push(
                        duties::record_override(
                            sql,
                            tenant,
                            company_id,
                            actor,
                            impersonator,
                            &duties::Override {
                                action: "controlled_bookkeeping_off",
                                subject_type: "bookkeeping",
                                subject_id: id,
                                subject: "Controlled bookkeeping of the company".into(),
                                reason,
                            },
                        )
                        .await?,
                    );
                }
                Ok(((), changes))
            })
        })
        .await?;
        Ok((controlled_view(tx.sql(), tenant, company_id).await?, true))
    }

    pub(crate) async fn set_duty_separation_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        required: Option<bool>,
        people_needed: Option<i16>,
        reason: Option<&str>,
    ) -> Result<(crate::DutySeparation, bool)> {
        join(tx, scope, company_id, MANAGE_DUTY_SEPARATION).await?;
        let tenant = scope.tenant();
        // Who changed it, when and why is ledger history: only a ledger reader
        // gets it back, whether or not this call changes the setting.
        let reads = allowed_on(tx.sql(), scope, company_id, VIEW).await?;
        let latest = duties::latest_change(tx.sql(), tenant, company_id).await?;
        let current_required = duties::required(latest.as_ref());
        let current_people = duties::payment_people(latest.as_ref());
        let (required, count, reason) = resolve_separation(
            current_required,
            current_people,
            required,
            people_needed,
            reason,
        )?;
        if current_required == required && current_people == count {
            return Ok((
                crate::DutySeparation {
                    required,
                    people: count,
                    change: latest.filter(|_| reads),
                },
                false,
            ));
        }
        let (actor, impersonator) = people(scope);
        tx.mutate(move |sql| {
            Box::pin(async move {
                let change = duties::record_change(
                    sql,
                    tenant,
                    company_id,
                    actor,
                    impersonator,
                    required,
                    count,
                    reason.as_deref(),
                )
                .await?;
                Ok(((), vec![change]))
            })
        })
        .await?;
        let mut view = separation_view(tx.sql(), tenant, company_id).await?;
        view.change = view.change.filter(|_| reads);
        Ok((view, true))
    }

    pub(crate) async fn review_approval_exception_on(
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company_id: i64,
        exception_id: i64,
        note: Option<&str>,
    ) -> Result<crate::ApprovalException> {
        join(tx, scope, company_id, REVIEW_EXCEPTIONS).await?;
        let (_, note) = checked_review(tx.sql(), scope, company_id, exception_id, note).await?;
        let tenant = scope.tenant();
        let reviewer = people(scope);
        tx.mutate(move |sql| {
            Box::pin(async move {
                let change = duties::record_review(
                    sql,
                    tenant,
                    company_id,
                    exception_id,
                    reviewer,
                    note.as_deref(),
                )
                .await?;
                Ok(((), vec![change]))
            })
        })
        .await?;
        Ok(
            duties::exception(tx.sql(), tenant, company_id, exception_id)
                .await?
                .ok_or(Error::Internal)?,
        )
    }
}

enum Control {
    Bookkeeping,
    Separation,
    Review,
}

impl Control {
    fn capability(&self) -> &'static str {
        match self {
            Self::Bookkeeping => MANAGE_CONTROLLED_BOOKKEEPING,
            Self::Separation => MANAGE_DUTY_SEPARATION,
            Self::Review => REVIEW_EXCEPTIONS,
        }
    }

    async fn review(
        &self,
        client: &dyn OperationClient,
        scope: &Scope,
        input: &Value,
        can_read: bool,
    ) -> Result<Value> {
        let company = company_id(scope, input)?;
        preview_lock(client, scope, company, self.capability()).await?;
        match self {
            Self::Bookkeeping => {
                let controlled = flag(input, "controlled")?;
                let reason = bookkeeping::validate(controlled, reason(input))
                    .map_err(LedgerError::Invalid)?;
                let current = bookkeeping::controlled(client, scope.tenant(), company).await?;
                let before = controlled_view(client, scope.tenant(), company).await?;
                Ok(json!({
                    "controlled": controlled,
                    "current": current,
                    "changes": current != controlled,
                    "reason": reason,
                    "before": bookkeeping_view(&before),
                }))
            }
            Self::Separation => {
                let before = separation_view(client, scope.tenant(), company).await?;
                let (required, count, reason) = resolve_separation(
                    before.required,
                    before.people,
                    optional_flag(input, "required")?,
                    count(input)?,
                    reason(input),
                )?;
                Ok(json!({
                    "required": required,
                    "people": count,
                    "current": before.required,
                    "changes": before.required != required || before.people != count,
                    "reason": reason,
                    "before": separation_summary(&before),
                }))
            }
            Self::Review => {
                let exception_id = input["exception_id"]
                    .as_i64()
                    .filter(|id| *id > 0)
                    .ok_or_else(|| {
                        LedgerError::Invalid(vec![FieldError::new("exception_id", "is required")])
                    })?;
                let (exception, note) =
                    match checked_review(client, scope, company, exception_id, note(input)).await {
                        Ok(found) => found,
                        Err(LedgerError::AlreadyReviewed | LedgerError::ReviewerNotIndependent)
                            if !can_read =>
                        {
                            return Err(LedgerError::ExceptionNotFound);
                        }
                        Err(error) => return Err(error),
                    };
                Ok(json!({"exception": exception_summary(&exception), "note": note}))
            }
        }
    }
}

impl WriteHandler for Control {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company_id(scope, input).map_err(invalid)?;
            let can_read = can_read(client, scope, company).await?;
            let review = self
                .review(client, scope, input, can_read)
                .await
                .map_err(invalid)?;
            fence(
                client,
                &json!({"action": self.capability(), "input": input, "review": review}),
                false,
            )
            .await?;
            let review = if can_read {
                review
            } else {
                match self {
                    Self::Bookkeeping => {
                        json!({"company_id": company, "controlled": review["controlled"]})
                    }
                    Self::Separation => {
                        json!({"company_id": company, "required": review["required"], "people": review["people"]})
                    }
                    Self::Review => {
                        json!({"company_id": company, "exception_id": input["exception_id"], "outcome": "reviewed"})
                    }
                }
            };
            Ok(json!({"changes": review}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            // Authorize before the fence, so a caller without the capability
            // is refused even when this step was not previewed.
            let company = company_id(scope, input).map_err(invalid)?;
            let can_read = can_read(tx.sql(), scope, company).await?;
            let review = self
                .review(tx.sql(), scope, input, can_read)
                .await
                .map_err(invalid)?;
            fence(
                tx.sql(),
                &json!({"action": self.capability(), "input": input, "review": review}),
                true,
            )
            .await?;
            let record = match self {
                Self::Bookkeeping => {
                    let (view, _) = Ledger::set_controlled_bookkeeping_on(
                        tx,
                        scope,
                        company,
                        flag(input, "controlled").map_err(invalid)?,
                        reason(input),
                    )
                    .await
                    .map_err(invalid)?;
                    if can_read {
                        bookkeeping_view(&view)
                    } else {
                        json!({"company_id": company, "controlled": view.controlled})
                    }
                }
                Self::Separation => {
                    let (view, _) = Ledger::set_duty_separation_on(
                        tx,
                        scope,
                        company,
                        optional_flag(input, "required").map_err(invalid)?,
                        count(input).map_err(invalid)?,
                        reason(input),
                    )
                    .await
                    .map_err(invalid)?;
                    if can_read {
                        separation_summary(&view)
                    } else {
                        json!({"company_id": company, "required": view.required, "people": view.people})
                    }
                }
                Self::Review => {
                    let exception_id = input["exception_id"]
                        .as_i64()
                        .filter(|id| *id > 0)
                        .ok_or_else(|| {
                            invalid(LedgerError::Invalid(vec![FieldError::new(
                                "exception_id",
                                "is required",
                            )]))
                        })?;
                    let exception = match Ledger::review_approval_exception_on(
                        tx,
                        scope,
                        company,
                        exception_id,
                        note(input),
                    )
                    .await
                    {
                        Ok(exception) => exception,
                        Err(LedgerError::AlreadyReviewed | LedgerError::ReviewerNotIndependent)
                            if !can_read =>
                        {
                            return Err(invalid(LedgerError::ExceptionNotFound));
                        }
                        Err(error) => return Err(invalid(error)),
                    };
                    if can_read {
                        exception_summary(&exception)
                    } else {
                        json!({"id": exception.id, "outcome": "reviewed"})
                    }
                }
            };
            Ok(json!({"record": record}).into())
        })
    }
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/ledger.controls", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions { operations: &[
    Operation {
        key: "finance.ledger.controlled_bookkeeping.set",
        title: "Set controlled bookkeeping",
        summary: "Turn the company's controlled bookkeeping on or off. Turning it off needs a reason and is listed as an override.",
        keywords: &["bookkeeping", "control", "period"],
        capability: MANAGE_CONTROLLED_BOOKKEEPING,
        input: controlled_schema,
        output,
        handler: Handler::SafeWrite(&Control::Bookkeeping),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.ledger.duty_separation.set",
        title: "Set separation of duties",
        summary: "Turn the company's separation of duties on or off, or choose whether two or three people pay a bill. Turning it off needs a reason; same-person approvals are then listed.",
        keywords: &["approval", "separation", "duties"],
        capability: MANAGE_DUTY_SEPARATION,
        input: separation_schema,
        output,
        handler: Handler::SafeWrite(&Control::Separation),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.ledger.approval_exception.list",
        title: "List approval exceptions",
        summary: "Find approval exceptions and overrides by review status and recording period. Use the record ID to review an exception.",
        keywords: &["approval", "exception", "review", "override"],
        capability: VIEW,
        input: exception_list_schema,
        output,
        handler: Handler::Read(&ListExceptions),
        channels: Channels::Every,
        step_up: &[],
    },
    Operation {
        key: "finance.ledger.approval_exception.review",
        title: "Review an approval exception",
        summary: "Record an independent review of one approval exception. The reviewer cannot be the approver or the preparer.",
        keywords: &["approval", "exception", "review"],
        capability: REVIEW_EXCEPTIONS,
        input: review_schema,
        output,
        handler: Handler::SafeWrite(&Control::Review),
        channels: Channels::Every,
        step_up: &[],
    },
], guides: &[] }) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payment_people_change_refuses_when_separation_is_off() {
        assert_eq!(
            resolve_separation(true, 2, None, Some(3), None).unwrap(),
            (true, 3, None)
        );
        assert!(matches!(
            resolve_separation(false, 2, None, Some(3), None),
            Err(LedgerError::Invalid(ref fields)) if fields.iter().any(|f| f.field == "required")
        ));
        assert!(matches!(
            resolve_separation(false, 2, None, Some(2), None),
            Err(LedgerError::Invalid(ref fields)) if fields.iter().any(|f| f.field == "required")
        ));
        assert!(matches!(
            resolve_separation(true, 2, None, None, None),
            Err(LedgerError::Invalid(ref fields)) if fields.iter().any(|f| f.field == "required")
        ));
        assert!(matches!(
            resolve_separation(false, 2, None, Some(4), None),
            Err(LedgerError::Invalid(ref fields)) if fields.iter().any(|f| f.field == "people")
        ));
        assert_eq!(
            resolve_separation(false, 2, Some(true), Some(3), None).unwrap(),
            (true, 3, None)
        );
        assert_eq!(
            resolve_separation(true, 3, Some(false), None, Some("Small team")).unwrap(),
            (false, 3, Some("Small team".into()))
        );
    }
}
