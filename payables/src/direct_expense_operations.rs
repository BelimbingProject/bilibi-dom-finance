//! Reviewed AI Connect / Agent API operation for one-step direct expenses
//! (`finance.payables.expense.record`).
use crate::agent_operations::{authorize_on, document_value, error, fence, owner, preview_lock};
use crate::direct_expense::{NewDirectExpense, DIRECT_EXPENSE_CAPABILITIES};
use crate::*;
use bilibi_agent_api::{
    Channels, CreatedRecord, Definitions, Handler, Operation, OperationClient, OperationFuture,
    WriteHandler, DEFINITIONS,
};
use bilibi_finance_ledger::MinorUnits;
use bilibi_module_registry::{Contribution, Provenance};
use serde_json::{json, Value};

const KEY: &str = "finance.payables.expense.record";

fn failure(e: PayablesError) -> bilibi_agent_api::Error {
    error(e, "lines")
}

fn company(scope: &Scope, input: &Value) -> Result<i64> {
    bilibi_finance_ledger::company_input::target(scope, input)
        .map_err(|_| PayablesError::InvalidOption)
}

fn id_req(v: &Value, field: &'static str) -> Result<i64> {
    v[field]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid(field, "is required"))
}

fn text_req<'a>(v: &'a Value, field: &'static str) -> Result<&'a str> {
    v[field]
        .as_str()
        .ok_or_else(|| invalid(field, "is required"))
}

fn opt_text(v: &Value, field: &str) -> Option<String> {
    v[field].as_str().map(str::to_owned)
}

fn date_req(v: &Value, field: &'static str) -> Result<Date> {
    text_req(v, field)?
        .trim()
        .parse()
        .map_err(|_| invalid(field, "has invalid format"))
}

fn opt_date(v: &Value, field: &'static str) -> Result<Option<Date>> {
    match v.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(_) => Ok(Some(date_req(v, field)?)),
    }
}

fn money_req(v: &Value, field: &'static str, units: MinorUnits) -> Result<Money> {
    Money::parse(text_req(v, field)?, units).map_err(|e| invalid(field, e.to_string()))
}

async fn resolve_input(
    p: &Payables,
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    v: &Value,
) -> Result<NewDirectExpense> {
    let book = p.ledger.get_book_on(c, s, company).await?;
    let currency_code = opt_text(v, "currency_code").filter(|c| !c.trim().is_empty());
    let units = if let Some(ref cur) = currency_code {
        currency::resolve_currency_on(c, s, &book, Some(cur), "currency_code")
            .await?
            .minor_units
    } else {
        book.minor_units
    };
    let exchange_rate = opt_text(v, "exchange_rate")
        .filter(|r| !r.trim().is_empty())
        .map(|r| currency::parse_rate_text(&r, "exchange_rate"))
        .transpose()?;

    let raw_lines = v["lines"]
        .as_array()
        .ok_or_else(|| invalid("lines", "needs at least one line"))?;
    let mut lines = Vec::with_capacity(raw_lines.len());
    for (i, l) in raw_lines.iter().enumerate() {
        let line = (|| -> Result<DocumentLineInput> {
            Ok(DocumentLineInput {
                description: text_req(l, "description")?.into(),
                account_id: id_req(l, "account_id")?,
                amount: money_req(l, "amount", units)?,
                tax_code_id: l["tax_code_id"].as_i64(),
                external_order_line_id: opt_text(l, "external_order_line_id"),
                order_line_id: l["order_line_id"].as_i64(),
                quantity: opt_text(l, "quantity")
                    .map(|q| {
                        Decimal::from_str_exact(&q).map_err(|_| invalid("quantity", "is invalid"))
                    })
                    .transpose()?,
                tariff_code: opt_text(l, "tariff_code"),
                dimensions: bilibi_finance_ledger::parse_dimension_tags(l.get("dimensions"))
                    .map_err(|message| invalid("dimensions", message))?,
            })
        })()
        .map_err(|e| match e {
            PayablesError::Invalid(mut es) => {
                for err in &mut es {
                    err.line = Some(i + 1);
                }
                PayablesError::Invalid(es)
            }
            other => other,
        })?;
        lines.push(line);
    }

    let tax_lines = match v.get("tax_lines") {
        None | Some(Value::Null) => None,
        Some(ts) => Some(
            ts.as_array()
                .ok_or(PayablesError::InvalidOption)?
                .iter()
                .map(|t| {
                    Ok(TaxAmountInput {
                        tax_code_id: id_req(t, "tax_code_id")?,
                        tax_amount: money_req(t, "tax_amount", units)?,
                    })
                })
                .collect::<Result<Vec<_>>>()?,
        ),
    };

    Ok(NewDirectExpense {
        vendor_id: id_req(v, "vendor_id")?,
        party_document_number: text_req(v, "party_document_number")?.into(),
        document_date: date_req(v, "document_date")?,
        payment_date: opt_date(v, "payment_date")?,
        paid_from_account_id: id_req(v, "paid_from_account_id")?,
        currency_code,
        exchange_rate,
        reference: opt_text(v, "reference"),
        description: opt_text(v, "description"),
        lines,
        tax_lines,
    })
}

struct RecordDirectExpense;

impl RecordDirectExpense {
    async fn review(c: &dyn OperationClient, s: &Scope, v: &Value) -> Result<(i64, Value)> {
        let p = owner()?;
        let company = company(s, v)?;
        preview_lock(c, s, company, POST_PAYMENTS).await?;
        for cap in DIRECT_EXPENSE_CAPABILITIES {
            authorize_on(c, s, company, cap).await?;
        }
        let parsed = resolve_input(p, c, s, company, v).await?;
        let prepared = p.prepare_direct_expense(c, s, company, &parsed).await?;
        let review = json!({
            "company_id": company,
            "changes": {
                "document": prepared.header,
                "lines": prepared.lines,
                "tax_lines": prepared.taxes,
                "payable_account_id": prepared.payable_account_id,
                "paid_from_account_id": parsed.paid_from_account_id,
                "payment_date": prepared.payment_date.to_string(),
                "reference": prepared.payment_reference,
                "currency_code": prepared.payment_plan.currency_code,
                "book_currency_code": prepared.payment_plan.book_currency_code,
                "exchange_rate": prepared.payment_plan.exchange_rate.to_string(),
                "functional_amount": prepared.payment_plan.total_functional,
                "realized_fx_gain_loss": prepared.payment_plan.total_realized_fx,
                "approval": prepared.approval,
                "bill_posting": prepared.bill_posting,
                "payment_posting": prepared.payment_posting,
                "book": prepared.book,
                "accounts": prepared.accounts,
            }
        });
        Ok((company, review))
    }
}

impl WriteHandler for RecordDirectExpense {
    fn owner(&self) -> &'static str {
        MODULE
    }

    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: "finance.payables.document",
            id_pointer: "/record/id",
        })
    }

    fn in_import_picker(&self) -> bool {
        false
    }

    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let (_, review) = Self::review(c, s, v).await.map_err(failure)?;
            fence(
                c,
                &json!({"operation": KEY, "input": v, "review": review}),
                false,
            )
            .await?;
            Ok(review.into())
        })
    }

    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let (company, review) = Self::review(tx.sql(), s, v).await.map_err(failure)?;
            fence(
                tx.sql(),
                &json!({"operation": KEY, "input": v, "review": review}),
                true,
            )
            .await?;
            let p = owner().map_err(failure)?;
            let parsed = resolve_input(p, tx.sql(), s, company, v)
                .await
                .map_err(failure)?;
            let settled = p
                .record_direct_expense_on(tx, s, company, &parsed)
                .await
                .map_err(failure)?;
            let doc_id = settled.document.id;
            let doc_record = store::document_record(tx.sql(), s.tenant(), company, doc_id)
                .await?
                .ok_or(Error::Internal)?;
            let record = json!({
                "id": doc_record.id,
                "document_id": doc_record.id,
                "document_number": doc_record.document_number,
                "payment_request_id": settled.payment_request.id,
                "payment_request_number": settled.payment_request.request_number,
                "payment_id": settled.payment.id,
                "payment_number": settled.payment.payment_number,
                "bill_entry_id": doc_record.entry_id,
                "bill_entry_number": doc_record.entry_number,
                "payment_entry_id": settled.payment.entry_id,
                "payment_entry_number": settled.payment.entry_number,
                "status": "paid",
                "currency_code": doc_record.currency_code,
                "book_currency_code": doc_record.book_currency_code,
                "exchange_rate": doc_record.exchange_rate.normalize().to_string(),
                "total_net": doc_record.total_net,
                "total_tax": doc_record.total_tax,
                "total": doc_record.total,
                "functional_total": doc_record.functional_total,
                "realized_fx_gain_loss": settled.payment.realized_fx_gain_loss,
                "outstanding": doc_record.outstanding,
                "paid_from_account_id": settled.payment.paid_from_account_id,
                "document": document_value(doc_record),
                "payment": settled.payment,
            });
            let path = format!("{}/{}", crate::web::INDEX, doc_id);
            Ok(json!({"record": record, "path": path}).into())
        })
    }
}

fn id_schema() -> Value {
    json!({"type": "integer", "minimum": 1})
}

fn day_schema() -> Value {
    json!({"type": "string", "format": "date"})
}

fn input_schema() -> Value {
    let line = json!({
        "type": "object",
        "required": ["description", "account_id", "amount"],
        "properties": {
            "description": {"type": "string", "maxLength": 500},
            "account_id": {
                "type": "integer",
                "minimum": 1,
                "description": "Active postable asset or expense account, or the goods received not invoiced account for received stock."
            },
            "amount": {"type": "string", "maxLength": 25},
            "tax_code_id": id_schema(),
            "external_order_line_id": {"type": "string", "maxLength": 100},
            "tariff_code": {"type": "string", "maxLength": 32},
            "dimensions": {
                "type": "array",
                "description": "Active analytical dimension values for this expense line.",
                "items": {
                    "type": "object",
                    "required": ["dimension_id", "value_id"],
                    "properties": {
                        "dimension_id": id_schema(),
                        "value_id": id_schema()
                    }
                }
            }
        }
    });
    let tax = json!({
        "type": "object",
        "required": ["tax_code_id", "tax_amount"],
        "properties": {
            "tax_code_id": id_schema(),
            "tax_amount": {"type": "string", "maxLength": 25}
        }
    });
    json!({
        "type": "object",
        "required": [
            "vendor_id",
            "party_document_number",
            "document_date",
            "paid_from_account_id",
            "lines"
        ],
        "properties": {
            "company_id": id_schema(),
            "vendor_id": id_schema(),
            "party_document_number": {
                "type": "string",
                "maxLength": 100,
                "description": "Supplier receipt or invoice number (unique per supplier)."
            },
            "document_date": day_schema(),
            "payment_date": {
                "type": "string",
                "format": "date",
                "description": "Optional settlement date; defaults to document_date. Cannot precede document_date."
            },
            "paid_from_account_id": {
                "type": "integer",
                "minimum": 1,
                "description": "Active postable asset or liability account (bank, petty cash, corporate card, or director clearing/payable account). Cannot be the bill's payable control account."
            },
            "currency_code": {
                "type": "string",
                "maxLength": 3,
                "description": "Optional 3-letter ISO currency code; defaults to the company's book currency."
            },
            "exchange_rate": {
                "type": "string",
                "maxLength": 32,
                "description": "Optional positive decimal string (1 currency = rate book currency). Omit on foreign expenses to use the Ledger spot rate."
            },
            "reference": {
                "type": "string",
                "maxLength": 100,
                "description": "Optional payment reference; defaults to party_document_number."
            },
            "description": {"type": "string", "maxLength": 500},
            "lines": {"type": "array", "items": line},
            "tax_lines": {"type": "array", "items": tax}
        }
    })
}

fn output_schema() -> Value {
    json!({"type": "object", "description": "Committed bill, payment request, payment, journal entry IDs, totals and zero outstanding balance."})
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "finance/payables.direct_expense",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions {
            operations: &[Operation {
                key: KEY,
                title: "Record and pay a direct expense",
                summary: "Record an already-paid supplier expense (company card, petty cash or director out-of-pocket) and settle it from a bank, cash, card or clearing account in one atomic step. Honors separation of duties; refused when a second approver is required.",
                keywords: &["direct expense", "spend money", "card", "petty cash", "receipt", "paid", "director", "paid by card or petty cash", "buy something small"],
                capability: POST_PAYMENTS,
                input: input_schema,
                output: output_schema,
                handler: Handler::SafeWrite(&RecordDirectExpense),
                channels: Channels::Every,
                step_up: &[],
            }],
            guides: &[],
        }
    )
}
