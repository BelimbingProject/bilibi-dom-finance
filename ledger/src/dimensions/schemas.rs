//! JSON schemas, operation catalog registration, and agent guide for
//! `finance.ledger.dimension.*`.
use super::operations::{Read, Write};
use crate::{MANAGE_DIMENSIONS, MODULE, VIEW};
use bilibi_agent_api::{Channels, Definitions, Guide, Handler, Operation, DEFINITIONS};
use bilibi_module_registry::{Contribution, Provenance};
use serde_json::{json, Value};

fn identifier() -> Value {
    json!({"type": "integer", "minimum": 1})
}
fn string(max: usize) -> Value {
    json!({"type": "string", "maxLength": max})
}
fn boolean() -> Value {
    json!({"type": "boolean"})
}
fn schema(required: &[&str], properties: Value) -> Value {
    let mut properties = properties.as_object().cloned().unwrap_or_default();
    properties.insert("company_id".into(), identifier());
    let required: Vec<_> = std::iter::once("company_id")
        .chain(required.iter().copied())
        .collect();
    json!({"type": "object", "required": required, "properties": properties})
}
fn output() -> Value {
    json!({"type": "object", "description": "Company analytical dimension records, rule evaluations, or deterministic review facts. Writes answer path: null."})
}

/// The dimension inputs a figure takes: narrow to some values of one
/// dimension (`dimension`, `values`, `include_untagged`), and with `breakdown`
/// split into a column per value. See [`crate::DimensionView::from_input`].
pub fn with_dimensions(mut properties: Value, breakdown: bool) -> Value {
    let map = properties.as_object_mut().expect("schema properties");
    map.insert("dimension".into(), json!({"type":"string","maxLength":32,"description":"Code of an analytical dimension to narrow to (such as a cost center). Needs values, include_untagged or both."}));
    map.insert("values".into(), json!({"type":"array","items":{"type":"string","maxLength":50},"description":"Value codes of that dimension to keep."}));
    map.insert("include_untagged".into(), json!({"type":"boolean","description":"Also keep lines with no value of that dimension (the No value choice), so the parts add up to the whole."}));
    if breakdown {
        map.insert("breakdown".into(), json!({"type":"string","maxLength":32,"description":"Code of a dimension to split the figures by: one column per value used, and one for No value."}));
    }
    properties
}

fn list_schema() -> Value {
    schema(&[], json!({"active_only": boolean()}))
}
fn get_schema() -> Value {
    schema(&["dimension_id"], json!({"dimension_id": identifier()}))
}
fn create_schema() -> Value {
    schema(
        &["code", "name"],
        json!({
            "code": {"type": "string", "maxLength": 32, "description": "Permanent lowercase code such as cost_center, department, or project."},
            "name": string(100),
            "description": string(500),
            "is_active": boolean()
        }),
    )
}
fn update_schema() -> Value {
    schema(
        &["dimension_id"],
        json!({
            "dimension_id": identifier(),
            "name": string(100),
            "description": string(500),
            "clear_description": boolean(),
            "is_active": boolean()
        }),
    )
}
fn value_list_schema() -> Value {
    schema(
        &["dimension_id"],
        json!({"dimension_id": identifier(), "active_only": boolean()}),
    )
}
fn value_create_schema() -> Value {
    schema(
        &["dimension_id", "code", "name"],
        json!({
            "dimension_id": identifier(),
            "code": {"type": "string", "maxLength": 50, "description": "Permanent code unique within this dimension (case-insensitive)."},
            "name": string(150),
            "description": string(500),
            "is_active": boolean()
        }),
    )
}
fn value_update_schema() -> Value {
    schema(
        &["value_id"],
        json!({
            "value_id": identifier(),
            "name": string(150),
            "description": string(500),
            "clear_description": boolean(),
            "is_active": boolean()
        }),
    )
}
fn rule_list_schema() -> Value {
    schema(&[], json!({"dimension_id": identifier()}))
}
fn rule_create_schema() -> Value {
    schema(
        &["dimension_id", "requirement"],
        json!({
            "dimension_id": identifier(),
            "account_kind": {"type": "string", "enum": ["asset", "liability", "equity", "income", "expense"]},
            "account_code_from": string(50),
            "account_code_to": string(50),
            "requirement": {"type": "string", "enum": ["required", "optional", "forbidden"]},
            "priority": {"type": "integer", "minimum": 1, "maximum": 10000}
        }),
    )
}
fn rule_update_schema() -> Value {
    schema(
        &["rule_id"],
        json!({
            "rule_id": identifier(),
            "account_kind": {"type": "string", "enum": ["asset", "liability", "equity", "income", "expense"]},
            "account_code_from": string(50),
            "account_code_to": string(50),
            "requirement": {"type": "string", "enum": ["required", "optional", "forbidden"]},
            "priority": {"type": "integer", "minimum": 1, "maximum": 10000}
        }),
    )
}
fn rule_delete_schema() -> Value {
    schema(&["rule_id"], json!({"rule_id": identifier()}))
}
fn evaluate_schema() -> Value {
    schema(
        &[],
        json!({
            "account_id": identifier(),
            "account_code": string(50),
            "account_type": {"type": "string", "enum": ["asset", "liability", "equity", "income", "expense"]},
            "tags": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["dimension_id", "value_id"],
                    "properties": {
                        "dimension_id": identifier(),
                        "value_id": identifier()
                    }
                }
            }
        }),
    )
}

inventory::submit! { Contribution::new(DEFINITIONS, "finance/ledger.dimension_operations", Provenance { module: MODULE, source: file!(), line: line!() }, &Definitions {
    operations: &[
        Operation {
            key: "finance.ledger.dimension.list",
            title: "List analytical dimensions",
            summary: "Read the company's analytical dimensions (such as cost center, department, or project) in code order with value and rule counts.",
            keywords: &["dimension", "cost center", "department", "project", "analytical"],
            capability: VIEW,
            input: list_schema,
            output,
            handler: Handler::Read(&Read::ListDimensions),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.dimension.get",
            title: "Read an analytical dimension",
            summary: "Read one analytical dimension together with all of its values and account requirement rules.",
            keywords: &["dimension", "cost center", "values", "rules"],
            capability: VIEW,
            input: get_schema,
            output,
            handler: Handler::Read(&Read::GetDimension),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.dimension.value.list",
            title: "List dimension values",
            summary: "Read the values belonging to one company analytical dimension in code order.",
            keywords: &["dimension", "value", "cost center"],
            capability: VIEW,
            input: value_list_schema,
            output,
            handler: Handler::Read(&Read::ListValues),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.dimension.rule.list",
            title: "List dimension account rules",
            summary: "Read account-type and account-code-range requirement rules for company dimensions.",
            keywords: &["dimension", "rule", "account range", "required"],
            capability: VIEW,
            input: rule_list_schema,
            output,
            handler: Handler::Read(&Read::ListRules),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.dimension.evaluate",
            title: "Evaluate dimension requirements for an account",
            summary: "Preview configured active dimension requirements (required, optional, forbidden) for an account_id or explicit account_code and account_type, and optionally check candidate tags. Posting runs the same check and stores the tags on the line.",
            keywords: &["dimension", "evaluate", "required", "validate"],
            capability: VIEW,
            input: evaluate_schema,
            output,
            handler: Handler::Read(&Read::Evaluate),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.dimension.create",
            title: "Create an analytical dimension",
            summary: "Add a company analytical dimension with a permanent lowercase code.",
            keywords: &["dimension", "cost center", "department", "project"],
            capability: MANAGE_DIMENSIONS,
            input: create_schema,
            output,
            handler: Handler::SafeWrite(&Write::CreateDimension),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.dimension.update",
            title: "Change an analytical dimension",
            summary: "Rename, describe, or activate/deactivate an analytical dimension while preserving its permanent code and historical references.",
            keywords: &["dimension", "deactivate"],
            capability: MANAGE_DIMENSIONS,
            input: update_schema,
            output,
            handler: Handler::SafeWrite(&Write::UpdateDimension),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.dimension.value.create",
            title: "Create a dimension value",
            summary: "Add a permanent code value under an active analytical dimension.",
            keywords: &["dimension", "value"],
            capability: MANAGE_DIMENSIONS,
            input: value_create_schema,
            output,
            handler: Handler::SafeWrite(&Write::CreateValue),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.dimension.value.update",
            title: "Change a dimension value",
            summary: "Rename, describe, or activate/deactivate a dimension value without deleting the row. Deactivating a value stops it being chosen on a new posting.",
            keywords: &["dimension", "value", "deactivate"],
            capability: MANAGE_DIMENSIONS,
            input: value_update_schema,
            output,
            handler: Handler::SafeWrite(&Write::UpdateValue),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.dimension.rule.create",
            title: "Create a dimension rule",
            summary: "Add an account-type or inclusive account-code-range rule marking an active dimension required, optional, or forbidden. The rule is checked when a line posts.",
            keywords: &["dimension", "rule", "account range"],
            capability: MANAGE_DIMENSIONS,
            input: rule_create_schema,
            output,
            handler: Handler::SafeWrite(&Write::CreateRule),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.dimension.rule.update",
            title: "Change a dimension rule",
            summary: "Change an existing dimension rule's account target, requirement, or priority.",
            keywords: &["dimension", "rule"],
            capability: MANAGE_DIMENSIONS,
            input: rule_update_schema,
            output,
            handler: Handler::SafeWrite(&Write::UpdateRule),
            channels: Channels::Every,
            step_up: &[],
        },
        Operation {
            key: "finance.ledger.dimension.rule.delete",
            title: "Delete a dimension rule",
            summary: "Remove an analytical dimension rule so unmatched accounts revert to optional.",
            keywords: &["dimension", "rule", "delete"],
            capability: MANAGE_DIMENSIONS,
            input: rule_delete_schema,
            output,
            handler: Handler::SafeWrite(&Write::DeleteRule),
            channels: Channels::Every,
            step_up: &[],
        },
    ],
    guides: &[Guide {
        key: "finance.ledger.dimensions",
        title: "Analytical dimensions",
        summary: "Configurable company dimensions, permanent values, account-range or account-type rules, and requirement evaluation.",
        keywords: &["dimension", "cost center", "department", "project", "rule"],
        capability: VIEW,
        body: "Posting lines can carry one active value of each dimension. Requirement rules are checked when the line posts. A reversal keeps the original values. Use an explicit company_id on every operation. Read finance.ledger.dimension.list first, or dimension.get for one dimension's values and rules. Create company dimensions (such as cost_center, department, or project) with dimension.create and update label, description, or is_active with dimension.update; codes are permanent and rows are never deleted. Add values under an active dimension with dimension.value.create and rename or deactivate them with dimension.value.update (deactivating a value stops it being chosen on a new posting; a reversal keeps a value that was active when the original line posted). Configure account rules with dimension.rule.create/.update/.delete targeting either account_kind (asset, liability, equity, income, expense) or an inclusive account_code_from..account_code_to range (from <= to), with requirement required, optional, or forbidden and priority 1..10000. Each dimension allows at most one rule per account_kind and non-overlapping code ranges; when both a kind rule and a code range match an account, higher priority wins (code range wins on equal priority). Call dimension.evaluate with account_id (or account_code + account_type) and optional tags to preview effective rule configuration and check candidate tags against the catalog.",
    }],
}) }
