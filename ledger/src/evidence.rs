//! The export contract (Bilimbi `Ledger.Evidence`): one ID-ordered page of
//! one of the ledger's tables with an explicit, frozen field list, for the
//! auditor's pack. An owned export contract, not permission to consume the
//! tables: a sibling reads it through [`crate::Ledger::evidence_page`] only.
//! Dates are `YYYY-MM-DD`, instants ISO 8601 UTC and amounts the column's
//! exact text (`100.0000`).
use crate::LedgerError;
use bilibi_database::Error;
use serde::Serialize;
use serde_json::Value;
use tokio_postgres::GenericClient;

const DEFAULT_LIMIT: i64 = 500;
const MAX_LIMIT: i64 = 500;
const ISO: &str = "YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"";

/// Each dataset, its table and its fields, by dataset name. Freeze a field
/// list once exported; never add a credential to one.
const DATASETS: &[(&str, &str, &[&str])] = &[
    (
        "journal_approval",
        "finance_ledger_journal_approvals",
        &["id", "tenant_id", "company_id", "journal_id", "request_id"],
    ),
    (
        "opening_recognition_replacement",
        "finance_ledger_opening_recognition_replacements",
        &[
            "id",
            "tenant_id",
            "company_id",
            "recognition_id",
            "replaces_recognition_id",
        ],
    ),
    (
        "opening_recognition",
        "finance_ledger_opening_recognitions",
        &[
            "id",
            "tenant_id",
            "company_id",
            "entry_id",
            "account_id",
            "owner_module",
            "owner_record",
            "balance",
        ],
    ),
    (
        "account",
        "finance_ledger_accounts",
        &[
            "id",
            "tenant_id",
            "company_id",
            "code",
            "name",
            "account_type",
            "parent_id",
            "is_group",
            "active",
            "retained_earnings",
            "inserted_at",
            "updated_at",
        ],
    ),
    (
        "approval_exception",
        "finance_ledger_approval_exceptions",
        &[
            "id",
            "tenant_id",
            "company_id",
            "exception_number",
            "source",
            "action",
            "subject_type",
            "subject_id",
            "subject",
            "same_person",
            "override",
            "prepared_by_user_id",
            "prepared_by_impersonator_id",
            "approved_by_user_id",
            "approved_by_impersonator_id",
            "reason",
            "separation_change_id",
            "recorded_at",
        ],
    ),
    (
        "approval_exception_review",
        "finance_ledger_approval_exception_reviews",
        &[
            "id",
            "tenant_id",
            "company_id",
            "exception_id",
            "note",
            "reviewed_by_user_id",
            "reviewed_by_impersonator_id",
            "reviewed_at",
        ],
    ),
    (
        "book",
        "finance_ledger_books",
        &[
            "id",
            "tenant_id",
            "company_id",
            "currency_code",
            "minor_units",
            "inserted_at",
        ],
    ),
    (
        "bookkeeping_change",
        "finance_ledger_bookkeeping_changes",
        &[
            "id",
            "tenant_id",
            "company_id",
            "change_number",
            "controlled",
            "reason",
            "changed_by_user_id",
            "changed_by_impersonator_id",
            "changed_at",
        ],
    ),
    (
        "chart_template",
        "finance_ledger_chart_templates",
        &[
            "id",
            "tenant_id",
            "company_id",
            "key",
            "template",
            "inserted_at",
        ],
    ),
    (
        "closing_event",
        "finance_ledger_closing_events",
        &[
            "id",
            "tenant_id",
            "company_id",
            "event_number",
            "fiscal_year_id",
            "period_id",
            "action",
            "reason",
            "entry_id",
            "retained_earnings_account_id",
            "recorded_by_user_id",
            "recorded_by_impersonator_id",
            "recorded_at",
        ],
    ),
    (
        "contra",
        "finance_ledger_contras",
        &[
            "id",
            "tenant_id",
            "company_id",
            "contra_number",
            "contra_reference",
            "contra_date",
            "party_kind",
            "party_id",
            "party_code",
            "party_name",
            "customer_id",
            "vendor_id",
            "receivable_document_id",
            "receivable_document_reference",
            "payable_document_id",
            "payable_document_reference",
            "receivable_account_id",
            "payable_account_id",
            "currency_code",
            "currency_minor_units",
            "functional_currency_code",
            "amount",
            "functional_receivable_amount",
            "functional_payable_amount",
            "realized_fx_gain_loss",
            "reference",
            "description",
            "ledger_entry_id",
            "ledger_entry_number",
            "recorded_by_user_id",
            "recorded_by_impersonator_id",
            "recorded_at",
        ],
    ),
    (
        "contra_reversal",
        "finance_ledger_contra_reversals",
        &[
            "id",
            "tenant_id",
            "company_id",
            "contra_id",
            "reversal_date",
            "reason",
            "ledger_entry_id",
            "ledger_entry_number",
            "reversed_by_user_id",
            "reversed_by_impersonator_id",
            "reversed_at",
        ],
    ),
    (
        "dimension",
        "finance_ledger_dimensions",
        &[
            "id",
            "tenant_id",
            "company_id",
            "code",
            "name",
            "description",
            "is_active",
            "created_by_user_id",
            "created_by_impersonator_id",
            "created_at",
            "updated_at",
        ],
    ),
    (
        "dimension_rule",
        "finance_ledger_dimension_rules",
        &[
            "id",
            "tenant_id",
            "company_id",
            "dimension_id",
            "account_kind",
            "account_code_from",
            "account_code_to",
            "requirement",
            "priority",
            "created_by_user_id",
            "created_by_impersonator_id",
            "created_at",
            "updated_at",
        ],
    ),
    (
        "dimension_value",
        "finance_ledger_dimension_values",
        &[
            "id",
            "tenant_id",
            "company_id",
            "dimension_id",
            "code",
            "name",
            "description",
            "is_active",
            "created_by_user_id",
            "created_by_impersonator_id",
            "created_at",
            "updated_at",
        ],
    ),
    (
        "duty_separation_change",
        "finance_ledger_duty_separation_changes",
        &[
            "id",
            "tenant_id",
            "company_id",
            "change_number",
            "required",
            "reason",
            "changed_by_user_id",
            "changed_by_impersonator_id",
            "changed_at",
        ],
    ),
    (
        "entry",
        "finance_ledger_entries",
        &[
            "id",
            "tenant_id",
            "company_id",
            "entry_number",
            "entry_date",
            "description",
            "reference",
            "currency_code",
            "reverses_entry_id",
            "owner_module",
            "owner_record",
            "posted_by_user_id",
            "posted_by_impersonator_id",
            "posted_at",
        ],
    ),
    (
        "entry_line_dimension",
        "finance_ledger_entry_line_dimensions",
        &[
            "id",
            "tenant_id",
            "company_id",
            "entry_line_id",
            "dimension_id",
            "dimension_value_id",
        ],
    ),
    (
        "exchange_rate",
        "finance_ledger_exchange_rates",
        &[
            "id",
            "tenant_id",
            "company_id",
            "rate_type_id",
            "from_currency",
            "to_currency",
            "effective_date",
            "rate",
            "source",
            "note",
            "supersedes_rate_id",
            "supersede_reason",
            "recorded_by_user_id",
            "recorded_by_impersonator_id",
            "recorded_at",
        ],
    ),
    (
        "exchange_rate_type",
        "finance_ledger_exchange_rate_types",
        &[
            "id",
            "tenant_id",
            "company_id",
            "code",
            "name",
            "description",
            "active",
            "created_by_user_id",
            "created_by_impersonator_id",
            "created_at",
            "updated_at",
        ],
    ),
    (
        "fiscal_year",
        "finance_ledger_fiscal_years",
        &[
            "id",
            "tenant_id",
            "company_id",
            "start_date",
            "end_date",
            "opened_by_user_id",
            "opened_by_impersonator_id",
            "opened_at",
        ],
    ),
    (
        "journal",
        "finance_ledger_journals",
        &[
            "id",
            "tenant_id",
            "company_id",
            "journal_number",
            "entry_date",
            "description",
            "reference",
            "currency_code",
            "submitted_by_user_id",
            "submitted_by_impersonator_id",
            "submitted_at",
        ],
    ),
    (
        "journal_event",
        "finance_ledger_journal_events",
        &[
            "id",
            "tenant_id",
            "company_id",
            "journal_id",
            "event",
            "reason",
            "entry_id",
            "actor_user_id",
            "actor_impersonator_id",
            "occurred_at",
        ],
    ),
    (
        "journal_line",
        "finance_ledger_journal_lines",
        &[
            "id",
            "tenant_id",
            "company_id",
            "journal_id",
            "line_number",
            "account_id",
            "debit",
            "credit",
            "transaction_currency_code",
            "exchange_rate",
            "transaction_debit",
            "transaction_credit",
            "description",
        ],
    ),
    (
        "journal_line_dimension",
        "finance_ledger_journal_line_dimensions",
        &[
            "id",
            "tenant_id",
            "company_id",
            "journal_line_id",
            "dimension_id",
            "dimension_value_id",
        ],
    ),
    (
        "journal_replacement",
        "finance_ledger_journal_replacements",
        &[
            "id",
            "tenant_id",
            "company_id",
            "journal_id",
            "replaced_journal_id",
        ],
    ),
    (
        "late_recording_review",
        "finance_ledger_late_recording_reviews",
        &[
            "id",
            "tenant_id",
            "company_id",
            "entry_id",
            "reason",
            "reviewed_by_user_id",
            "reviewed_by_impersonator_id",
            "reviewed_at",
        ],
    ),
    (
        "line",
        "finance_ledger_entry_lines",
        &[
            "id",
            "tenant_id",
            "company_id",
            "entry_id",
            "line_number",
            "account_id",
            "debit",
            "credit",
            "transaction_currency_code",
            "exchange_rate",
            "transaction_debit",
            "transaction_credit",
            "description",
        ],
    ),
    (
        "opening_balances",
        "finance_ledger_opening_balances",
        &[
            "id",
            "tenant_id",
            "company_id",
            "source_reference",
            "source_csv",
            "journal_id",
        ],
    ),
    (
        "opening_stage",
        "finance_ledger_opening_stages",
        &[
            "id",
            "tenant_id",
            "company_id",
            "source_reference",
            "part",
            "conversion_date",
            "currency_code",
            "replaces_journal_id",
            "source_csv",
            "row_count",
            "recorded_by_user_id",
            "recorded_by_impersonator_id",
            "recorded_at",
        ],
    ),
    (
        "opening_stage_discard",
        "finance_ledger_opening_stage_discards",
        &[
            "id",
            "tenant_id",
            "company_id",
            "source_reference",
            "reason",
            "recorded_by_user_id",
            "recorded_by_impersonator_id",
            "recorded_at",
        ],
    ),
    (
        "period",
        "finance_ledger_periods",
        &[
            "id",
            "tenant_id",
            "company_id",
            "fiscal_year_id",
            "period_number",
            "start_date",
            "end_date",
        ],
    ),
    (
        "inventory_mapping",
        "finance_ledger_inventory_mappings",
        &[
            "id",
            "tenant_id",
            "company_id",
            "account_role",
            "counterpart_role",
            "inventory_account_id",
            "counterpart_account_id",
            "created_by_user_id",
            "created_by_impersonator_id",
            "created_at",
            "updated_by_user_id",
            "updated_by_impersonator_id",
            "updated_at",
        ],
    ),
    (
        "inventory_mapping_change",
        "finance_ledger_inventory_mapping_changes",
        &[
            "id",
            "tenant_id",
            "company_id",
            "mapping_id",
            "action",
            "account_role",
            "counterpart_role",
            "old_inventory_account_id",
            "new_inventory_account_id",
            "old_counterpart_account_id",
            "new_counterpart_account_id",
            "reason",
            "changed_by_user_id",
            "changed_by_impersonator_id",
            "changed_at",
        ],
    ),
    (
        "inventory_batch",
        "finance_ledger_inventory_batches",
        &[
            "id",
            "tenant_id",
            "company_id",
            "period",
            "entry_date",
            "currency_code",
            "entry_id",
            "status",
            "event_count",
            "total_debit",
            "total_credit",
            "posted_by_user_id",
            "posted_by_impersonator_id",
            "posted_at",
        ],
    ),
    (
        "inventory_batch_line",
        "finance_ledger_inventory_batch_lines",
        &[
            "id",
            "tenant_id",
            "company_id",
            "batch_id",
            "entry_id",
            "entry_line_id",
            "line_number",
            "account_id",
            "cost_center",
            "dimension_id",
            "dimension_value_id",
            "debit",
            "credit",
            "raw_net_amount",
            "event_count",
        ],
    ),
    (
        "inventory_event",
        "finance_ledger_inventory_events",
        &[
            "id",
            "tenant_id",
            "company_id",
            "base_event_id",
            "event_key",
            "event_name",
            "event_version",
            "movement_id",
            "cost_entry_id",
            "transaction_id",
            "transaction_entry_id",
            "movement_kind",
            "transaction_kind",
            "entry_kind",
            "cost_source",
            "item_id",
            "sku",
            "lot_id",
            "lot_code",
            "lot_kind",
            "quantity",
            "native_unit_code",
            "unit_cost",
            "amount",
            "currency_code",
            "effective_date",
            "period",
            "closing_id",
            "closing_run_number",
            "account_role",
            "counterpart_role",
            "cost_center",
            "reverses_transaction_id",
            "reverses_movement_id",
            "reversal_reason",
            "source_reference",
            "analytical_dimensions",
            "status",
            "hold_code",
            "hold_message",
            "batch_id",
            "inventory_batch_line_id",
            "counterpart_batch_line_id",
            "received_at",
            "posted_at",
        ],
    ),
];

/// One page: the explicit fields, the rows and the cursor of the next page
/// (the last row's id when the page was full).
#[derive(Clone, Debug, Serialize)]
pub struct EvidencePage {
    pub fields: Vec<&'static str>,
    pub rows: Vec<Value>,
    pub next: Option<i64>,
}

/// Every dataset's name, sorted.
pub(crate) fn datasets() -> Vec<&'static str> {
    DATASETS.iter().map(|(name, _, _)| *name).collect()
}

/// A field as the export writes it.
fn column(table: &str, field: &str) -> String {
    let utc_tz = matches!(
        table,
        "finance_ledger_exchange_rate_types"
            | "finance_ledger_exchange_rates"
            | "finance_ledger_dimensions"
            | "finance_ledger_dimension_values"
            | "finance_ledger_dimension_rules"
            | "finance_ledger_inventory_mappings"
            | "finance_ledger_inventory_mapping_changes"
            | "finance_ledger_inventory_batches"
            | "finance_ledger_inventory_events"
            | "finance_ledger_contras"
            | "finance_ledger_contra_reversals"
    );
    if field.ends_with("_at") {
        if utc_tz {
            format!("to_char(r.{field} AT TIME ZONE 'UTC','{ISO}') AS {field}")
        } else {
            format!("to_char(r.{field},'{ISO}') AS {field}")
        }
    } else if field.ends_with("_date") {
        format!("to_char(r.{field},'YYYY-MM-DD') AS {field}")
    } else if matches!(
        field,
        "debit"
            | "credit"
            | "transaction_debit"
            | "transaction_credit"
            | "rate"
            | "exchange_rate"
            | "quantity"
            | "unit_cost"
            | "amount"
            | "total_debit"
            | "total_credit"
            | "raw_net_amount"
            | "functional_receivable_amount"
            | "functional_payable_amount"
            | "realized_fx_gain_loss"
    ) {
        format!("r.{field}::text AS {field}")
    } else {
        format!("r.{field}")
    }
}

/// One page of `dataset` for the company: `InvalidOption` for an unknown
/// dataset, a limit outside 1 to 500, or a negative cursor.
pub(crate) async fn page(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company_id: i64,
    dataset: &str,
    limit: Option<i64>,
    after: Option<i64>,
) -> Result<EvidencePage, LedgerError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    let after = after.unwrap_or(0);
    let (_, table, fields) = DATASETS
        .iter()
        .find(|(name, _, _)| *name == dataset)
        .ok_or(LedgerError::InvalidOption)?;
    if !(1..=MAX_LIMIT).contains(&limit) || after < 0 {
        return Err(LedgerError::InvalidOption);
    }
    let select: Vec<String> = fields.iter().map(|field| column(table, field)).collect();
    let row = client
        .query_one(
            &format!(
                "SELECT COALESCE(json_agg(t ORDER BY t.id),'[]'::json) FROM (SELECT {} FROM {table} r \
                 WHERE r.tenant_id=$1 AND r.company_id=$2 AND r.id > $3 ORDER BY r.id LIMIT $4) t",
                select.join(",")
            ),
            &[&tenant, &company_id, &after, &limit],
        )
        .await
        .map_err(Error::from)?;
    let rows: Vec<Value> = match row.get::<_, Value>(0) {
        Value::Array(rows) => rows,
        _ => Vec::new(),
    };
    let next = (rows.len() as i64 == limit)
        .then(|| rows.last().and_then(|row| row["id"].as_i64()))
        .flatten();
    Ok(EvidencePage {
        fields: fields.to_vec(),
        rows,
        next,
    })
}
