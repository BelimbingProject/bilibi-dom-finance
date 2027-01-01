//! Reviewed customer statements and reminders, delivered through the shared mail worker.
use crate::{
    agent_operations, invalid, AgingOptions, PdfFile, ReceivableError, Receivables, Result,
    MANAGE_DOCUMENTS, MODULE, VIEW,
};
use askama::Template;
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, ReadHandler,
    WriteHandler, DEFINITIONS,
};
use bilibi_artifacts::{HtmlFuture, HtmlOwner, Operation as FileOperation, Owner, Reference};
use bilibi_database::{Db, Error, MutationTransaction};
use bilibi_finance_ledger::{MinorUnits, Money};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_party_ids::OrganisationId;
use bilibi_templates::{
    Audience, Context, DefaultText, Output, Slot, Template as Wording, Value as Fact, Variable,
    CATALOGUE,
};
use bilibi_tenancy::{ProofFuture, Scope};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use tokio_postgres::Transaction;

const KEY: &str = "finance.receivables.statement_cover";
const SUBJECT_LIMIT: usize = 200;
pub(super) const BODY_LIMIT: usize = 16_000;
const REMINDER: &str = " We would appreciate payment of any overdue amounts.";

inventory::submit! { Contribution::new(CATALOGUE, KEY, Provenance { module:MODULE, source:file!(), line:line!() }, &Wording {
    key: KEY,
    label: "Customer statement email",
    audience: Audience::Customer,
    outputs: &[Output::PlainText],
    base_language: "en",
    slots: &[
        Slot { id:"subject", label:"Subject", context:Context::Subject, required:true, max_bytes:SUBJECT_LIMIT },
        Slot { id:"body", label:"Message", context:Context::PlainText, required:true, max_bytes:BODY_LIMIT },
    ],
    variables: &[
        Variable { id:"customer_name", label:"Customer name", optional:false, sample:Fact::Text("Acme Trading"), slots:&["subject","body"] },
        Variable { id:"statement_date", label:"Statement date", optional:false, sample:Fact::Date(jiff::civil::date(2026, 11, 20)), slots:&["subject","body"] },
        Variable { id:"overdue_reminder", label:"Overdue payment reminder", optional:true, sample:Fact::Text(REMINDER), slots:&["body"] },
    ],
    defaults: &[DefaultText {
        language:"en", version:"1", slots:&[
            ("subject","Your statement"),
            ("body","Please find your statement attached.{{overdue_reminder}}"),
        ],
    }],
}) }

pub(super) const DRAFT: &str = "finance.receivables.statement.draft";
struct DraftStatement;

fn draft_input() -> Value {
    json!({"type":"object","required": ["customer_id","as_of"],"properties":{
        "company_id":{"type":"integer","minimum":1},"customer_id":{"type":"integer","minimum":1},
        "as_of":{"type":"string","format":"date"},"language":{"type":"string","maxLength":80},
        "retry_mail_id":{"type":"integer","minimum":1}
    }})
}

impl ReadHandler for DraftStatement {
    fn owner(&self) -> &'static str {
        MODULE
    }

    fn requires_transaction(&self) -> bool {
        true
    }

    fn isolation(&self) -> tokio_postgres::IsolationLevel {
        tokio_postgres::IsolationLevel::RepeatableRead
    }

    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = agent_operations::owner()?;
            let tx = client.transaction().ok_or(Error::Internal)?;
            let draft = draft(service, tx, scope, input)
                .await
                .map_err(|error| agent_operations::failure(error, "lines"))?;
            Ok(draft.into())
        })
    }
}

fn statement_request(scope: &Scope, input: &Value) -> Result<(i64, i64, jiff::civil::Date)> {
    let company = bilibi_finance_ledger::company_input::target(scope, input)
        .map_err(|_| ReceivableError::InvalidOption)?;
    let id = |name: &str| {
        input[name]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or(ReceivableError::InvalidOption)
    };
    let date = input["as_of"]
        .as_str()
        .ok_or(ReceivableError::InvalidOption)?
        .parse()
        .map_err(|_| invalid("as_of", "Choose a valid date."))?;
    Ok((company, id("customer_id")?, date))
}

pub(super) async fn attach_latest(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    customer_ids: &[i64],
    report: &mut Value,
) -> Result<()> {
    let latest = latest_by_customer(client, tenant, company, customer_ids).await?;
    if let Some(customers) = report["customers"].as_array_mut() {
        for customer in customers {
            if let Some(last) = customer["customer_id"]
                .as_i64()
                .and_then(|id| latest.get(&id))
            {
                customer["statement_status"] = last["status"].clone();
                customer["last_statement"] = last.clone();
            }
        }
    }
    Ok(())
}

async fn latest_by_customer(
    client: &dyn OperationClient,
    tenant: i64,
    company: i64,
    customer_ids: &[i64],
) -> Result<BTreeMap<i64, Value>> {
    if customer_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows = client
        .query(
            "SELECT DISTINCT ON (customer_id) \
                 customer_id, id, status, recipient, statement->>'as_of', failure_reason, \
                 inserted_at::text, updated_at::text \
             FROM finance_receivables_mail \
             WHERE tenant_id=$1 AND company_id=$2 AND customer_id=ANY($3) \
             ORDER BY customer_id, id DESC",
            &[&tenant, &company, &customer_ids],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let customer_id: i64 = row.get(0);
            let value = json!({
                "mail_id": row.get::<_, i64>(1),
                "status": row.get::<_, String>(2),
                "recipient": row.get::<_, String>(3),
                "as_of": row.get::<_, Option<String>>(4),
                "failure_reason": row.get::<_, Option<String>>(5),
                "queued_at": row.get::<_, String>(6),
                "updated_at": row.get::<_, String>(7),
            });
            (customer_id, value)
        })
        .collect())
}

async fn latest_statement(
    tx: &Transaction<'_>,
    tenant: i64,
    company: i64,
    customer_id: i64,
) -> Result<
    Option<(
        i64,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        String,
    )>,
> {
    let row = tx
        .query_opt(
            "SELECT id, status, recipient, subject, body, statement->>'as_of', failure_reason, \
                    inserted_at::text, updated_at::text \
             FROM finance_receivables_mail \
             WHERE tenant_id=$1 AND company_id=$2 AND customer_id=$3 \
             ORDER BY id DESC LIMIT 1",
            &[&tenant, &company, &customer_id],
        )
        .await
        .map_err(Error::from)?;
    Ok(row.map(|r| {
        (
            r.get(0),
            r.get(1),
            r.get(2),
            r.get(3),
            r.get(4),
            r.get(5),
            r.get(6),
            r.get(7),
            r.get(8),
        )
    }))
}

async fn draft(
    service: &Receivables,
    tx: &Transaction<'_>,
    scope: &Scope,
    input: &Value,
) -> Result<Value> {
    let (company, customer_id, as_of) = statement_request(scope, input)?;
    service
        .authorize_on(tx, scope, company, MANAGE_DOCUMENTS)
        .await?;
    let report = service
        .aged_receivables_on(tx, scope, company, as_of, &AgingOptions::default())
        .await?;
    let party = statement_customer(&report, customer_id)?;
    let deposits = service
        .open_prepayment_summary_on(
            tx,
            scope,
            company,
            Some(customer_id),
            None,
            Some((as_of, report.through_entry_number)),
        )
        .await?;
    let row = crate::store::find(
        tx,
        crate::store::CUSTOMERS,
        scope.tenant(),
        company,
        Some(customer_id),
    )
    .await?
    .ok_or(ReceivableError::CustomerNotFound)?;
    let customer = service.customer(tx, scope, row).await?;
    let latest = latest_statement(tx, scope.tenant(), company, customer_id).await?;
    let latest_json = latest.as_ref().map(
        |(id, status, recipient, _, _, as_of, reason, queued_at, updated_at)| {
            json!({
                "mail_id": id,
                "status": status,
                "recipient": recipient,
                "as_of": as_of,
                "failure_reason": reason,
                "queued_at": queued_at,
                "updated_at": updated_at,
            })
        },
    );
    if let Some(retry_id) = input["retry_mail_id"].as_i64() {
        let Some((id, status, recipient, subject, body, _, reason, _, _)) = latest else {
            return Err(Error::refused("Only a failed statement can be retried.").into());
        };
        if id != retry_id || status != "failed" {
            return Err(Error::refused("Only a failed statement can be retried.").into());
        }
        return Ok(json!({
            "name": customer.name,
            "recipient": recipient,
            "slots": {"subject": subject, "body": body},
            "retry_mail_id": id,
            "failure_reason": reason,
            "last_statement": latest_json,
        }));
    }
    let company = OrganisationId::new(company).map_err(|_| ReceivableError::InvalidOption)?;
    let template = service.templates.get(KEY)?;
    let resolved = service
        .templates
        .resolve(
            tx,
            scope,
            KEY,
            Some(company),
            input["language"].as_str().unwrap_or(template.base_language),
            None,
        )
        .await?;
    let mut facts = vec![
        ("customer_name", Fact::Text(&customer.name)),
        ("statement_date", Fact::Date(as_of)),
    ];
    if deposits.parties.is_empty()
        && party
            .documents
            .iter()
            .any(|document| document.days_overdue > 0)
    {
        facts.push(("overdue_reminder", Fact::Text(REMINDER)));
    }
    let slots = template
        .render(&resolved.slots, &facts)
        .map_err(|problem| Error::refused(problem.to_string()))?;
    Ok(json!({
        "name": customer.name,
        "recipient": customer.party.email.unwrap_or_default(),
        "slots": slots,
        "template": {"language": resolved.language, "origin": resolved.origin},
        "last_statement": latest_json,
    }))
}

fn statement_customer(report: &crate::AgedReceivables, id: i64) -> Result<&crate::AgedCustomer> {
    report
        .customers
        .iter()
        .find(|customer| customer.customer_id == id)
        .ok_or_else(|| {
            invalid(
                "customer_id",
                "This customer has no open balance on that date.",
            )
        })
}

struct SendStatement;
fn input() -> Value {
    json!({"type":"object","required": ["customer_id","as_of","recipient","subject","body"],"properties":{
        "company_id":{"type":"integer","minimum":1},"customer_id":{"type":"integer","minimum":1},"as_of":{"type":"string","format":"date"},
        "recipient":{"type":"string","maxLength":254},"subject":{"type":"string","maxLength":SUBJECT_LIMIT},"body":{"type":"string","maxLength":BODY_LIMIT},
        "confirm_resend_unknown":{"type":"boolean"}}})
}
fn output() -> Value {
    json!({"type":"object"})
}
inventory::submit! { Contribution::new(DEFINITIONS,"finance/receivables.statement_operations", Provenance {module:MODULE,source:file!(),line:line!()}, &Definitions { operations:&[Operation {
    key:DRAFT,title:"Prepare statement wording",summary:"Fill a statement email with the wording for the authorised company and requested language.",keywords:&["statement","email"],capability:VIEW,input:draft_input,output,handler:Handler::Read(&DraftStatement),channels:Channels::Every,step_up:&[]
}, Operation {
    key:"finance.receivables.statement.send",title:"Send a customer statement",summary:"Review a customer's open invoices and credits at the chosen date, then queue a statement PDF with the email.",keywords:&["reminder","chase", "remind a customer to pay"],capability:MANAGE_DOCUMENTS,input,output,handler:Handler::SafeWrite(&SendStatement),channels:Channels::Every,step_up:&[]
}], guides:&[] }) }

async fn review(
    service: &Receivables,
    tx: &Transaction<'_>,
    scope: &Scope,
    input: &Value,
    wait: bool,
) -> Result<Value> {
    let (company, customer, as_of) = statement_request(scope, input)?;
    if wait {
        service
            .join_waiting(tx, scope, company, MANAGE_DOCUMENTS)
            .await?;
    } else {
        service.join(tx, scope, company, MANAGE_DOCUMENTS).await?;
    }
    let recipient = input["recipient"].as_str().unwrap_or("").trim();
    bilibi_mail::Address::new(None, recipient)
        .map_err(|_| invalid("recipient", "Enter a valid email address."))?;
    let subject = input["subject"].as_str().unwrap_or("");
    if subject.trim().is_empty()
        || subject.len() > SUBJECT_LIMIT
        || subject
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(invalid(
            "subject",
            "Enter a subject of up to 200 characters.",
        ));
    }
    let body = input["body"].as_str().unwrap_or("").replace("\r\n", "\n");
    if body.trim().is_empty() || body.len() > BODY_LIMIT {
        return Err(invalid(
            "body",
            "Enter a message of up to 16,000 characters.",
        ));
    }
    let latest = latest_statement(tx, scope.tenant(), company, customer).await?;
    let previous = latest
        .as_ref()
        .map(|(id, status, recipient, _, _, _, _, _, updated_at)| {
            json!({
                "mail_id": id,
                "status": status,
                "recipient": recipient,
                "updated_at": updated_at,
            })
        });
    if latest
        .as_ref()
        .is_some_and(|(_, status, ..)| status == "sending")
        && input["confirm_resend_unknown"].as_bool() != Some(true)
    {
        return Err(invalid(
            "confirm_resend_unknown",
            "The previous statement outcome is unknown and may have arrived. Confirm before sending another.",
        ));
    }
    let report = service
        .aged_receivables_on(tx, scope, company, as_of, &AgingOptions::default())
        .await?;
    let party = statement_customer(&report, customer)?;
    // Freeze the reviewed balances with the statement. The mail worker can
    // run after a deposit has been applied or reversed.
    let deposits = service
        .open_prepayment_summary_on(
            tx,
            scope,
            company,
            Some(customer),
            None,
            Some((as_of, report.through_entry_number)),
        )
        .await?;
    let held: Vec<_> = deposits.parties.iter().map(|p| json!({
        "currency":p.currency_code, "minor_units":p.currency_minor_units,"amount":p.remaining_amount
    })).collect();
    let after = owed_after_deposits(party, &deposits);
    Ok(
        json!({"company_id":company,"customer_id":customer,"recipient":recipient,"subject":subject,"body":body,
        "previous_statement":previous,
        "statement":{"as_of":report.as_of,"currency":report.currency_code,"minor_units":report.minor_units.get(),"customer":party,"deposits_held":held,"owed_after_deposits":after},
        "through_entry_number":report.through_entry_number,"through_opening_batch_id":report.through_opening_batch_id,"through_settlement_number":report.through_settlement_number}),
    )
}
// A deposit can only settle the same currency. With different exchange
// rates even two equal foreign amounts can have different book values.
fn owed_after_deposits(
    party: &crate::AgedCustomer,
    deposits: &crate::OpenPrepaymentSummary,
) -> Option<Value> {
    let [deposit] = deposits.parties.as_slice() else {
        return None;
    };
    if party.documents.is_empty()
        || party
            .documents
            .iter()
            .chain(&party.credits)
            .any(|d| d.currency_code != deposit.currency_code)
    {
        return None;
    }
    let invoices: rust_decimal::Decimal = party.documents.iter().map(|d| d.outstanding).sum();
    let credits: rust_decimal::Decimal = party.credits.iter().map(|d| d.outstanding).sum();
    let amount =
        (invoices - credits - deposit.remaining_amount.amount()).max(rust_decimal::Decimal::ZERO);
    Some(
        json!({"currency":deposit.currency_code,"minor_units":deposit.currency_minor_units,"amount":amount}),
    )
}

impl WriteHandler for SendStatement {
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
            let tx = client.transaction().ok_or(Error::Internal)?;
            let facts = review(agent_operations::owner()?, tx, scope, input, false)
                .await
                .map_err(|e| agent_operations::failure(e, "lines"))?;
            agent_operations::fence(client, &facts, false).await?;
            Ok(facts.into())
        })
    }
    fn preview_for_commit<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
        _prepared: Option<&'a Value>,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let tx = client.transaction().ok_or(Error::Internal)?;
            let facts = review(agent_operations::owner()?, tx, scope, input, true)
                .await
                .map_err(|e| agent_operations::failure(e, "lines"))?;
            agent_operations::fence(client, &facts, false).await?;
            Ok(facts.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let service = agent_operations::owner()?;
            let facts = review(service, tx.sql(), scope, input, true)
                .await
                .map_err(|e| agent_operations::failure(e, "lines"))?;
            agent_operations::fence(tx.sql(), &facts, true).await?;
            let company = facts["company_id"].as_i64().ok_or(Error::Invalid)?;
            let data = json!({"customer_id":facts["customer_id"],"statement":facts["statement"],"recipient":facts["recipient"],"subject":facts["subject"],"body":facts["body"],"status":"queued"});
            let row = service
                .queue_delivery_on(tx, scope, company, data)
                .await
                .map_err(|e| agent_operations::failure(e, "lines"))?;
            Ok(json!({"record":row,"path":"/finance/receivables/aging"}).into())
        })
    }
}

struct StatementOwner {
    html: String,
}
impl Owner for StatementOwner {
    fn owner_id(&self) -> &'static str {
        MODULE
    }
    fn authorize<'a>(
        &'a self,
        client: &'a dyn bilibi_tenancy::ReadClient,
        scope: &'a Scope,
        company: OrganisationId,
        operation: FileOperation,
        reference: Option<&'a Reference>,
    ) -> ProofFuture<'a, ()> {
        Box::pin(async move {
            let id = reference
                .filter(|r| r.kind == "customer-statement")
                .and_then(|r| r.subject.strip_prefix("mail-"))
                .and_then(|id| id.parse::<i64>().ok())
                .filter(|id| *id > 0)
                .ok_or(Error::Forbidden)?;
            if !matches!(operation, FileOperation::Create | FileOperation::Read) {
                return Err(Error::Forbidden);
            }
            bilibi_company::authorize_work_target(client, scope, company.get(), VIEW).await?;
            if client.query_opt("SELECT id FROM finance_receivables_mail WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND statement IS NOT NULL", &[&scope.tenant(), &company.get(), &id]).await?.is_none() { return Err(Error::NotFound); }
            Ok(())
        })
    }
}
impl HtmlOwner for StatementOwner {
    fn render_html<'a>(
        &'a self,
        _: &'a dyn bilibi_tenancy::ReadClient,
        _: &'a Scope,
        _: OrganisationId,
        _: &'a Reference,
        _: &'a Value,
    ) -> HtmlFuture<'a> {
        Box::pin(async move { Ok(self.html.clone()) })
    }
}
struct StatementRow {
    reference: String,
    date: String,
    due: String,
    amount: String,
}
#[derive(Template)]
#[template(
    source = r#"<!doctype html><html><head><meta charset="utf-8"><style>body{font:14px sans-serif;color:#222}table{border-collapse:collapse;width:100%}th,td{padding:8px;border-bottom:1px solid #ddd;text-align:left}th:last-child,td:last-child{text-align:right}.block{white-space:pre-line}</style></head><body><header><h2>{{ company_name }}</h2>{% if !layout.registration_number.is_empty() %}<div class="block">Registration number: {{ layout.registration_number }}</div>{% endif %}{% if !layout.tax_number.is_empty() %}<div class="block">Tax registration number: {{ layout.tax_number }}</div>{% endif %}<div class="block">{{ layout.address }}</div><div class="block">{{ layout.contact }}</div></header><h1>Customer statement</h1><p>{{ customer }} · {{ date }}</p><p>Amounts in {{ currency }}</p><table><thead><tr><th>Document</th><th>Issued</th><th>Due</th><th>Outstanding</th></tr></thead><tbody>{% for row in rows %}<tr><td>{{ row.reference }}</td><td>{{ row.date }}</td><td>{{ row.due }}</td><td>{{ row.amount }}</td></tr>{% endfor %}<tr><td colspan="3">Total owed</td><td>{{ total }} {{ currency }}</td></tr>{% for held in deposits %}<tr><td colspan="3">Deposits held</td><td>{{ held }}</td></tr>{% endfor %}{% if let Some(due) = after %}<tr><td colspan="3">Owed after deposits</td><td>{{ due }}</td></tr>{% endif %}</tbody></table></body></html>"#,
    ext = "html"
)]
struct StatementView {
    company_name: String,
    layout: crate::InvoiceLayout,
    customer: String,
    date: String,
    currency: String,
    rows: Vec<StatementRow>,
    total: String,
    deposits: Vec<String>,
    after: Option<String>,
}
impl Receivables {
    pub(super) async fn print_statement(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
        data: &Value,
    ) -> Result<PdfFile> {
        let units = MinorUnits::new(data["minor_units"].as_i64().ok_or(Error::Invalid)?)
            .ok_or(Error::Invalid)?;
        let book_currency = data["currency"].as_str().ok_or(Error::Invalid)?;
        let decimal = |value: &Value, dp: MinorUnits| -> Result<String> {
            let text = value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            let value = text
                .parse::<rust_decimal::Decimal>()
                .map_err(|_| Error::Invalid)?;
            Ok(Money::display_decimal(value, dp))
        };
        let customer = &data["customer"];
        let mut rows = Vec::new();
        for key in ["documents", "credits"] {
            for item in customer[key].as_array().ok_or(Error::Invalid)? {
                let sign = if key == "credits" { "−" } else { "" };
                let item_currency = item["currency_code"]
                    .as_str()
                    .filter(|c| !c.is_empty())
                    .unwrap_or(book_currency);
                let amount_text = if item_currency == book_currency {
                    format!("{sign}{}", decimal(&item["outstanding"], units)?)
                } else {
                    let item_units = item["currency_minor_units"]
                        .as_i64()
                        .and_then(MinorUnits::new)
                        .ok_or(Error::Invalid)?;
                    let txn_text = decimal(&item["outstanding"], item_units)?;
                    let func_val = item.get("functional_outstanding").ok_or(Error::Invalid)?;
                    let func_text = decimal(func_val, units)?;
                    format!("{sign}{txn_text} {item_currency} ({sign}{func_text} {book_currency})")
                };
                rows.push(StatementRow {
                    reference: format!(
                        "{}{}",
                        if key == "credits" { "Credit · " } else { "" },
                        item["document_reference"].as_str().unwrap_or("")
                    ),
                    date: bilibi_finance_ledger::dates::display_text(
                        item["issue_date"].as_str().unwrap_or(""),
                    ),
                    due: bilibi_finance_ledger::dates::display_text(
                        item["due_date"].as_str().unwrap_or(""),
                    ),
                    amount: amount_text,
                });
            }
        }
        let layout = self.get_setup(db, scope, company).await?.invoice_layout;
        let company_id =
            OrganisationId::new(company).map_err(|_| ReceivableError::CompanyNotFound)?;
        let client = db.get_mut().await.map_err(Error::from)?;
        let company_name = if layout.company_name.is_empty() {
            self.parties
                .organisation_name(&**client, scope, company_id)
                .await?
                .map(|o| o.name)
                .unwrap_or_default()
        } else {
            layout.company_name.clone()
        };
        let balance = |v: &Value| -> Result<String> {
            let dp = v["minor_units"]
                .as_i64()
                .and_then(MinorUnits::new)
                .ok_or(Error::Invalid)?;
            Ok(format!(
                "{} {}",
                decimal(&v["amount"], dp)?,
                v["currency"].as_str().ok_or(Error::Invalid)?
            ))
        };
        let template = StatementView {
            deposits: data["deposits_held"]
                .as_array()
                .into_iter()
                .flatten()
                .map(balance)
                .collect::<Result<_>>()?,
            after: data
                .get("owed_after_deposits")
                .filter(|v| !v.is_null())
                .map(balance)
                .transpose()?,
            company_name,
            layout,
            customer: customer["name"].as_str().ok_or(Error::Invalid)?.into(),
            date: bilibi_finance_ledger::dates::display_text(
                data["as_of"].as_str().ok_or(Error::Invalid)?,
            ),
            currency: book_currency.into(),
            rows,
            total: decimal(&customer["total"], units)?,
        };
        let owner = StatementOwner {
            html: template
                .render()
                .map_err(|_| ReceivableError::Pdf("template"))?,
        };
        let owned = self.artifacts.for_owner(scope, company_id, &owner);
        let artifact = Box::pin(owned.render_inline(
            db,
            Reference {
                subject: format!("mail-{id}"),
                kind: "customer-statement".into(),
            },
            &json!({}),
        ))
        .await
        .map_err(|e| ReceivableError::Pdf(e.code()))?;
        let file = Box::pin(owned.read(db, &artifact.id))
            .await
            .map_err(|e| ReceivableError::Pdf(e.code()))?;
        Ok(PdfFile {
            bytes: file.bytes,
            filename: "statement.pdf".into(),
        })
    }
}
