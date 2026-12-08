//! Agent contracts for consolidation groups. A page and an agent call the same
//! operations: reads list or get a group, and writes preview their facts on the
//! plan's transaction before committing there.
use crate::groups::{clean_group, clean_terms};
use crate::store;
use crate::{
    invalid, Consolidation, ConsolidationError, MemberChange, MemberMethod, NewGroup, NewMember,
    MODULE,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, ReadHandler,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::{Error, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::str::FromStr;
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Consolidation>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Consolidation>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate consolidation binding".into()))
}

fn owner() -> crate::Result<&'static Consolidation> {
    OWNER
        .get()
        .map(Arc::as_ref)
        .ok_or_else(|| ConsolidationError::Failed(Error::Internal))
}

fn failure(error: impl Into<ConsolidationError>) -> bilibi_agent_api::Error {
    use bilibi_agent_api::Error as AgentError;
    let error = error.into();
    match error {
        ConsolidationError::Unauthorized => AgentError::Forbidden,
        ConsolidationError::NotFound => AgentError::NotFound,
        ConsolidationError::Invalid(fields) => AgentError::InvalidInput(
            fields
                .into_iter()
                .map(|field| (field.field.to_string(), vec![field.message]))
                .collect(),
        ),
        ConsolidationError::Failed(error) => error.into(),
    }
}

fn text(input: &Value, key: &'static str) -> crate::Result<String> {
    input[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid(key, "Enter a value."))
}

fn id(input: &Value, key: &'static str) -> crate::Result<i64> {
    input[key]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid(key, "Choose a record."))
}

fn decimal(input: &Value, key: &'static str) -> crate::Result<Decimal> {
    match &input[key] {
        Value::String(text) => Decimal::from_str(text.trim()),
        Value::Number(number) => Decimal::from_str(&number.to_string()),
        _ => return Err(invalid(key, "Enter a number.")),
    }
    .map_err(|_| invalid(key, "Enter a number."))
}

fn date(input: &Value, key: &'static str) -> crate::Result<Date> {
    text(input, key)?
        .parse::<Date>()
        .map_err(|_| invalid(key, "Enter a date as YYYY-MM-DD."))
}

fn method(input: &Value) -> crate::Result<MemberMethod> {
    let text = text(input, "method")?;
    MemberMethod::parse(&text)
        .ok_or_else(|| invalid("method", "Choose full consolidation or equity accounting."))
}

fn flag(input: &Value, key: &str) -> bool {
    input[key].as_bool().unwrap_or(false)
}

fn group_input(input: &Value) -> crate::Result<NewGroup> {
    Ok(NewGroup {
        name: text(input, "name")?,
        parent_label: text(input, "parent_label")?,
    })
}

fn member_input(input: &Value) -> crate::Result<NewMember> {
    Ok(NewMember {
        group_id: id(input, "group_id")?,
        company_id: id(input, "company_id")?,
        method: method(input)?,
        share: decimal(input, "share")?,
        effective_from: date(input, "effective_from")?,
        adjustment: flag(input, "adjustment"),
    })
}

fn member_change(input: &Value) -> crate::Result<(i64, MemberChange)> {
    let member_id = id(input, "member_id")?;
    let change = MemberChange {
        method: input.get("method").map(|_| method(input)).transpose()?,
        share: input
            .get("share")
            .map(|_| decimal(input, "share"))
            .transpose()?,
        effective_from: input
            .get("effective_from")
            .map(|_| date(input, "effective_from"))
            .transpose()?,
        adjustment: input.get("adjustment").and_then(Value::as_bool),
    };
    if change.method.is_none()
        && change.share.is_none()
        && change.effective_from.is_none()
        && change.adjustment.is_none()
    {
        return Err(invalid("base", "Choose what to change."));
    }
    Ok((member_id, change))
}

async fn preview_connection(
    client: &dyn OperationClient,
) -> bilibi_agent_api::Result<&tokio_postgres::Client> {
    Ok(client.sql_client().await?)
}

async fn authorize_manage(
    client: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
) -> bilibi_agent_api::Result<()> {
    bilibi_authz::authorize_key(client, scope, crate::MANAGE)
        .await
        .map_err(|error| failure(crate::access(error)))
}

fn output() -> Value {
    json!({"type": "object"})
}

fn groups_schema() -> Value {
    json!({"type": "object", "properties": {"include_companies": {"type": "boolean"}}})
}

fn group_schema() -> Value {
    json!({"type": "object", "required": ["name", "parent_label"], "properties": {
        "name": {"type": "string", "maxLength": 120},
        "parent_label": {"type": "string", "maxLength": 120}
    }})
}

fn group_get_schema() -> Value {
    json!({"type": "object", "required": ["group_id"], "properties": {"group_id": {"type": "integer", "minimum": 1}}})
}

fn member_add_schema() -> Value {
    json!({"type": "object", "required": ["group_id", "company_id", "method", "share", "effective_from"], "properties": {
        "group_id": {"type": "integer", "minimum": 1},
        "company_id": {"type": "integer", "minimum": 1},
        "method": {"type": "string", "enum": ["full", "equity"]},
        "share": {"type": "string", "description": "Ownership percentage, above 0 and at most 100; exactly 100 for full"},
        "effective_from": {"type": "string", "format": "date"},
        "adjustment": {"type": "boolean"}
    }})
}

fn member_change_schema() -> Value {
    json!({"type": "object", "required": ["member_id"], "properties": {
        "member_id": {"type": "integer", "minimum": 1},
        "method": {"type": "string", "enum": ["full", "equity"]},
        "share": {"type": "string"},
        "effective_from": {"type": "string", "format": "date"},
        "adjustment": {"type": "boolean"}
    }})
}

fn member_remove_schema() -> Value {
    json!({"type": "object", "required": ["member_id"], "properties": {"member_id": {"type": "integer", "minimum": 1}}})
}

struct GroupsRead;
impl ReadHandler for GroupsRead {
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
            let owner = owner().map_err(failure)?;
            let include = flag(input, "include_companies");
            let conn = client.sql_client().await?;
            let groups = owner
                .list_groups_on(conn, scope, include)
                .await
                .map_err(failure)?;
            Ok(json!({"groups": groups.groups, "companies": groups.companies}).into())
        })
    }
}

struct GroupRead;
impl ReadHandler for GroupRead {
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
            let owner = owner().map_err(failure)?;
            let group_id = id(input, "group_id").map_err(failure)?;
            let conn = client.sql_client().await?;
            let group = owner
                .get_group_on(conn, scope, group_id)
                .await
                .map_err(failure)?;
            Ok(json!({"group": group}).into())
        })
    }
}

struct CreateGroup;
impl WriteHandler for CreateGroup {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_work_company(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input = group_input(input).map_err(failure)?;
            let input = clean_group(&input).map_err(failure)?;
            let conn = preview_connection(client).await?;
            authorize_manage(conn, scope).await?;
            if store::group_name_taken(conn, scope.tenant(), &input.name)
                .await
                .map_err(failure)?
            {
                return Err(failure(invalid(
                    "name",
                    "A consolidation group with this name already exists.",
                )));
            }
            Ok(json!({"changes": {"name": input.name, "parent_label": input.parent_label}}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let input = group_input(input).map_err(failure)?;
            let group = owner
                .create_group_on(tx, scope, &input)
                .await
                .map_err(failure)?;
            Ok(json!({"record": group}).into())
        })
    }
}

struct AddMember;
impl WriteHandler for AddMember {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_work_company(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input = member_input(input).map_err(failure)?;
            let share =
                clean_terms(input.method, input.share, input.adjustment).map_err(failure)?;
            let conn = preview_connection(client).await?;
            authorize_manage(conn, scope).await?;
            if store::group(conn, scope.tenant(), input.group_id)
                .await
                .map_err(failure)?
                .is_none()
            {
                return Err(failure(ConsolidationError::NotFound));
            }
            if store::company(conn, scope.tenant(), input.company_id)
                .await
                .map_err(failure)?
                .is_none()
            {
                return Err(failure(invalid(
                    "company_id",
                    "Choose a company of this tenant.",
                )));
            }
            if store::member_company_taken(conn, input.group_id, input.company_id, None)
                .await
                .map_err(failure)?
            {
                return Err(failure(invalid(
                    "company_id",
                    "This company is already a member of the group.",
                )));
            }
            if input.adjustment {
                if let Some(company) = store::adjustment_company(conn, input.group_id, None)
                    .await
                    .map_err(failure)?
                {
                    return Err(failure(invalid(
                        "adjustment",
                        format!(
                            "Company {company} is already the adjustment company. Clear it first."
                        ),
                    )));
                }
            }
            Ok(json!({"changes": {
                "group_id": input.group_id, "company_id": input.company_id,
                "method": input.method.as_str(), "share": store::share_text(share),
                "effective_from": input.effective_from.to_string(),
                "adjustment": input.adjustment,
            }})
            .into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let input = member_input(input).map_err(failure)?;
            let member = owner
                .add_member_on(tx, scope, &input)
                .await
                .map_err(failure)?;
            Ok(json!({"record": member}).into())
        })
    }
}

struct ChangeMember;
impl WriteHandler for ChangeMember {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_work_company(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let (member_id, change) = member_change(input).map_err(failure)?;
            let conn = preview_connection(client).await?;
            authorize_manage(conn, scope).await?;
            let old = store::member(conn, scope.tenant(), member_id)
                .await
                .map_err(failure)?
                .ok_or_else(|| failure(ConsolidationError::NotFound))?;
            let method = change.method.unwrap_or(old.method);
            let adjustment = change.adjustment.unwrap_or(old.adjustment);
            let share = clean_terms(method, change.share.unwrap_or(old.share), adjustment)
                .map_err(failure)?;
            if adjustment && !old.adjustment {
                if let Some(company) =
                    store::adjustment_company(conn, old.group_id, Some(member_id))
                        .await
                        .map_err(failure)?
                {
                    return Err(failure(invalid(
                        "adjustment",
                        format!(
                            "Company {company} is already the adjustment company. Clear it first."
                        ),
                    )));
                }
            }
            Ok(json!({"changes": {
                "member_id": member_id,
                "method": method.as_str(),
                "share": store::share_text(share),
                "effective_from": change.effective_from.map(|date| date.to_string())
                    .unwrap_or_else(|| old.effective_from.clone()),
                "adjustment": adjustment,
            }})
            .into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let (member_id, change) = member_change(input).map_err(failure)?;
            let member = owner
                .change_member_on(tx, scope, member_id, &change)
                .await
                .map_err(failure)?;
            Ok(json!({"record": member}).into())
        })
    }
}

struct RemoveMember;
impl WriteHandler for RemoveMember {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_work_company(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let member_id = id(input, "member_id").map_err(failure)?;
            let conn = preview_connection(client).await?;
            authorize_manage(conn, scope).await?;
            let member = store::member(conn, scope.tenant(), member_id)
                .await
                .map_err(failure)?
                .ok_or_else(|| failure(ConsolidationError::NotFound))?;
            Ok(
                json!({"changes": {"member_id": member.id, "company_id": member.company_id}})
                    .into(),
            )
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let owner = owner().map_err(failure)?;
            let member_id = id(input, "member_id").map_err(failure)?;
            let member = owner
                .remove_member_on(tx, scope, member_id)
                .await
                .map_err(failure)?;
            Ok(json!({"removed": member}).into())
        })
    }
}

inventory::submit! { Contribution::new(DEFINITIONS, MODULE, Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions { operations: &[
    Operation { key: "finance.consolidation.group.list", title: "Consolidation groups", summary: "List every consolidation group of the tenant with its member companies, shares and methods. Ask for companies when choosing a new member.", keywords: &["consolidation", "group", "subsidiary", "associate"], capability: crate::VIEW, input: groups_schema, output, handler: Handler::Read(&GroupsRead), channels: Channels::Every, step_up: &[] },
    Operation { key: "finance.consolidation.group.get", title: "Consolidation group", summary: "Read one consolidation group and its members: company, method, ownership share, effective date and which member is the adjustment company.", keywords: &["consolidation", "group", "member"], capability: crate::VIEW, input: group_get_schema, output, handler: Handler::Read(&GroupRead), channels: Channels::Every, step_up: &[] },
    Operation { key: "finance.consolidation.group.create", title: "Create a consolidation group", summary: "Record a group of companies reported as one, with its name and the parent label its reporting tree starts from.", keywords: &["consolidation", "group", "create"], capability: crate::MANAGE, input: group_schema, output, handler: Handler::SafeWrite(&CreateGroup), channels: Channels::Every, step_up: &[] },
    Operation { key: "finance.consolidation.member.add", title: "Add a group member", summary: "Add a company of the tenant to a group with its consolidation method, ownership share, effective date, or flag it as the adjustment company.", keywords: &["consolidation", "member", "subsidiary", "associate"], capability: crate::MANAGE, input: member_add_schema, output, handler: Handler::SafeWrite(&AddMember), channels: Channels::Every, step_up: &[] },
    Operation { key: "finance.consolidation.member.update", title: "Change a group member", summary: "Change a member's method, ownership share, effective date or adjustment flag; fields you leave out keep their value.", keywords: &["consolidation", "member", "share", "method"], capability: crate::MANAGE, input: member_change_schema, output, handler: Handler::SafeWrite(&ChangeMember), channels: Channels::Every, step_up: &[] },
    Operation { key: "finance.consolidation.member.remove", title: "Remove a group member", summary: "Take a company out of a consolidation group. Its group history stays in the audit trail.", keywords: &["consolidation", "member", "remove"], capability: crate::MANAGE, input: member_remove_schema, output, handler: Handler::SafeWrite(&RemoveMember), channels: Channels::Every, step_up: &[] },
], guides: &[] }) }
