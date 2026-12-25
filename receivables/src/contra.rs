//! Receivables' side of contra settlements (`bilibi_finance_ledger::CONTRA_RECEIVABLES`).
use crate::{
    invalid,
    store::{self, SETUPS},
    ReceivableError, Receivables, MODULE, POST_PAYMENTS, VIEW,
};
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, Error, MutationTransaction};
use bilibi_finance_ledger::{
    ContraFuture, ContraOpenItem, ContraReceivablesDefinition, ContraReceivablesSide,
    ContraSideDocument, ContraSideParty, FieldError, LedgerError, MinorUnits, Money, PartyLinks,
    RecordContraReversal, RecordContraSide, CONTRA_RECEIVABLES,
};
use bilibi_module_registry::{Contribution, Provenance, RegistryError};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

static OWNER: OnceLock<Arc<Receivables>> = OnceLock::new();

pub(crate) fn bind(owner: Arc<Receivables>) -> bilibi_module_registry::Result<()> {
    OWNER
        .set(owner)
        .map_err(|_| RegistryError::Service("duplicate receivables contra binding".into()))
}

fn owner() -> Result<&'static Receivables, LedgerError> {
    OWNER
        .get()
        .map(Arc::as_ref)
        .ok_or(LedgerError::Failed(Error::Internal))
}

async fn auth(
    client: &dyn OperationClient,
    scope: &Scope,
    company_id: i64,
    cap: &str,
) -> Result<(), LedgerError> {
    bilibi_company::authorize_work_target(client, scope, company_id, cap)
        .await
        .map(|_| ())
        .map_err(|e| match e {
            Error::Forbidden | Error::Unauthorized => LedgerError::Unauthorized,
            Error::NotFound => LedgerError::CompanyNotFound,
            other => LedgerError::Failed(other),
        })
}

fn static_field(field: &str) -> &'static str {
    match field {
        "contra_date" | "effective_date" | "settlement_date" => "contra_date",
        _ => "receivable_document_id",
    }
}

fn to_ledger(err: ReceivableError) -> LedgerError {
    match err {
        ReceivableError::Unauthorized => LedgerError::Unauthorized,
        ReceivableError::CompanyNotFound => LedgerError::CompanyNotFound,
        ReceivableError::CompanyArchived => LedgerError::CompanyArchived,
        ReceivableError::Invalid(fields) => LedgerError::Invalid(
            fields
                .into_iter()
                .map(|e| FieldError::new(static_field(&e.field), e.message))
                .collect(),
        ),
        ReceivableError::Ledger(e) => e,
        ReceivableError::Failed(e) => LedgerError::Failed(e),
        other => LedgerError::Invalid(vec![FieldError::new(
            "receivable_document_id",
            other.to_string(),
        )]),
    }
}

fn money_from_dec(dec: Decimal, units: i16) -> Result<Money, LedgerError> {
    let minor = MinorUnits::new(i64::from(units)).ok_or(Error::Internal)?;
    Money::new(dec, minor).map_err(|_| LedgerError::Failed(Error::Internal))
}

fn read_money<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Money, D::Error> {
    let amount =
        Decimal::from_str_exact(&String::deserialize(d)?).map_err(serde::de::Error::custom)?;
    Money::new(amount.normalize(), MinorUnits::new(4).unwrap()).map_err(serde::de::Error::custom)
}

const CONTRA_SETTLEMENTS_KIND: &str = "finance.receivables.contra_settlement";
const CONTRA_REVERSALS_KIND: &str = "finance.receivables.contra_reversal";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContraSettlement {
    pub id: i64,
    pub contra_id: i64,
    pub contra_number: i64,
    pub contra_reference: String,
    pub contra_date: String,
    pub document_id: i64,
    pub customer_id: i64,
    pub currency_code: String,
    pub currency_minor_units: i16,
    pub functional_currency_code: String,
    #[serde(deserialize_with = "read_money")]
    pub amount: Money,
    #[serde(deserialize_with = "read_money")]
    pub functional_settled_amount: Money,
    pub ledger_entry_id: i64,
    pub ledger_entry_number: i64,
    #[serde(default)]
    pub reversed: bool,
    #[serde(default)]
    pub reversal_date: Option<String>,
    #[serde(default)]
    pub reversal_reason: Option<String>,
    #[serde(default)]
    pub reversal_entry_id: Option<i64>,
    #[serde(default)]
    pub reversal_entry_number: Option<i64>,
}

struct Side;

impl ContraReceivablesSide for Side {
    fn authorize_post<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
    ) -> ContraFuture<'a, ()> {
        Box::pin(async move { auth(client, scope, company_id, POST_PAYMENTS).await })
    }

    fn list_open_parties<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
    ) -> ContraFuture<'a, Vec<ContraSideParty>> {
        Box::pin(async move {
            let ar = owner()?;
            auth(client, scope, company_id, VIEW).await?;
            let rows = client
                .query(
                    "SELECT DISTINCT c.id, c.record_kind, c.record_id \
                     FROM finance_receivables_documents d \
                     JOIN finance_receivables_customers c \
                       ON c.id = d.customer_id AND c.tenant_id = d.tenant_id AND c.company_id = d.company_id \
                     WHERE d.tenant_id = $1 AND d.company_id = $2 \
                       AND d.kind = 'invoice' AND d.status = 'issued' \
                       AND NOT EXISTS ( \
                         SELECT 1 FROM finance_receivables_opening_items i \
                         JOIN finance_receivables_opening_decisions x \
                           ON x.replaces_batch_id = i.batch_id AND x.tenant_id = $1 AND x.company_id = $2 \
                         WHERE i.tenant_id = $1 AND i.company_id = $2 AND i.document_id = d.id \
                       ) \
                       AND finance_receivables_outstanding(d.id) > 0",
                    &[&scope.tenant(), &company_id],
                )
                .await?;
            let parties = rows
                .iter()
                .map(|row| {
                    let id: String = row.get(2);
                    Ok((row.get(1), id.parse().map_err(|_| Error::Internal)?))
                })
                .collect::<bilibi_database::Result<Vec<(String, i64)>>>()?;
            let mut names = PartyLinks::new(&ar.parties)
                .identities(client, scope, &parties)
                .await?;
            Ok(rows
                .iter()
                .zip(parties)
                .map(|(row, party)| {
                    let (party_code, party_name) = names.remove(&party).map_or_else(
                        || (String::new(), format!("{} #{}", party.0, party.1)),
                        |named| (named.code, named.name),
                    );
                    ContraSideParty {
                        party_kind: party.0,
                        party_id: party.1,
                        party_code,
                        party_name,
                        subledger_party_id: row.get(0),
                    }
                })
                .collect())
        })
    }

    fn list_open_invoices<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        party_kind: &'a str,
        party_id: i64,
    ) -> ContraFuture<'a, Vec<ContraOpenItem>> {
        Box::pin(async move {
            let _ = owner()?;
            auth(client, scope, company_id, VIEW).await?;
            let rows = client
                .query(
                    "SELECT d.id, COALESCE(d.document_reference, 'INV #' || d.id::text), \
                            d.document_number, d.issue_date::text, d.due_date::text, \
                            d.currency_code, d.currency_minor_units, COALESCE(d.exchange_rate, 1), \
                            d.receivable_account_id, d.total, \
                            finance_receivables_outstanding(d.id) AS open_balance, \
                            finance_receivables_functional_outstanding(d.id) AS functional_open_balance \
                     FROM finance_receivables_documents d \
                     JOIN finance_receivables_customers c \
                       ON c.id = d.customer_id AND c.tenant_id = d.tenant_id AND c.company_id = d.company_id \
                     WHERE d.tenant_id = $1 AND d.company_id = $2 \
                       AND c.record_kind = $3 AND c.record_id = $4 \
                       AND d.kind = 'invoice' AND d.status = 'issued' \
                       AND d.receivable_account_id IS NOT NULL \
                       AND NOT EXISTS ( \
                         SELECT 1 FROM finance_receivables_opening_items i \
                         JOIN finance_receivables_opening_decisions x \
                           ON x.replaces_batch_id = i.batch_id AND x.tenant_id = $1 AND x.company_id = $2 \
                         WHERE i.tenant_id = $1 AND i.company_id = $2 AND i.document_id = d.id \
                       ) \
                       AND finance_receivables_outstanding(d.id) > 0 \
                     ORDER BY d.issue_date, d.id",
                    &[&scope.tenant(), &company_id, &party_kind, &party_id.to_string()],
                )
                .await?;
            let mut items = Vec::with_capacity(rows.len());
            for row in rows {
                let units: i16 = row.get(6);
                items.push(ContraOpenItem {
                    id: row.get(0),
                    reference: row.get(1),
                    document_number: row.get(2),
                    document_date: row.get(3),
                    due_date: row.get(4),
                    currency_code: row.get(5),
                    currency_minor_units: units,
                    exchange_rate: row.get(7),
                    account_id: row.get(8),
                    total: money_from_dec(row.get(9), units)?,
                    open_balance: money_from_dec(row.get(10), units)?,
                    functional_open_balance: money_from_dec(row.get(11), 4)?,
                });
            }
            Ok(items)
        })
    }

    fn inspect_invoice<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        company_id: i64,
        document_id: i64,
        contra_date: Date,
    ) -> ContraFuture<'a, ContraSideDocument> {
        Box::pin(async move {
            let ar = owner()?;
            auth(client, scope, company_id, VIEW).await?;
            auth(client, scope, company_id, POST_PAYMENTS).await?;
            let tenant = scope.tenant();
            let row = client
                .query_opt(
                    "SELECT d.id, COALESCE(d.document_reference, 'INV #' || d.id::text), \
                            c.id, c.record_kind, c.record_id, d.issue_date::text, \
                            d.currency_code, d.currency_minor_units, COALESCE(d.exchange_rate, 1), \
                            d.receivable_account_id, \
                            finance_receivables_outstanding(d.id), \
                            finance_receivables_functional_outstanding(d.id) \
                     FROM finance_receivables_documents d \
                     JOIN finance_receivables_customers c \
                       ON c.id = d.customer_id AND c.tenant_id = d.tenant_id AND c.company_id = d.company_id \
                     WHERE d.tenant_id = $1 AND d.company_id = $2 AND d.id = $3 \
                       AND d.kind = 'invoice' AND d.status = 'issued'",
                    &[&tenant, &company_id, &document_id],
                )
                .await?
                .ok_or_else(|| {
                    LedgerError::Invalid(vec![FieldError::new(
                        "receivable_document_id",
                        "must identify an issued invoice of the current company",
                    )])
                })?;

            crate::write_offs::settlement_date(
                client,
                scope,
                company_id,
                document_id,
                contra_date,
                "contra_date",
            )
            .await
            .map_err(to_ledger)?;

            let issue_str: String = row.get(5);
            let issue_date: Date = issue_str.parse().map_err(|_| Error::Internal)?;
            if contra_date < issue_date {
                return Err(LedgerError::Invalid(vec![FieldError::new(
                    "contra_date",
                    "cannot precede the invoice's issue date",
                )]));
            }

            let currency_code: String = row.get(6);
            let units: i16 = row.get(7);
            let txn_units = MinorUnits::new(i64::from(units)).ok_or(Error::Internal)?;
            let lowest =
                crate::settlements::lowest(client, tenant, company_id, document_id, contra_date)
                    .await
                    .map_err(to_ledger)?;
            let available = Money::new(lowest.amount(), txn_units).map_err(|_| {
                LedgerError::Invalid(vec![FieldError::new(
                    "receivable_document_id",
                    "has no open balance at this date",
                )])
            })?;
            if !available.is_positive() {
                return Err(LedgerError::Invalid(vec![FieldError::new(
                    "receivable_document_id",
                    "has no open balance at this date",
                )]));
            }
            let account_id: i64 = row.get::<_, Option<i64>>(9).ok_or_else(|| {
                to_ledger(invalid(
                    "receivable_document_id",
                    "has no receivable account",
                ))
            })?;
            let party_kind: String = row.get(3);
            let party_id: i64 = row
                .get::<_, String>(4)
                .parse()
                .map_err(|_| Error::Internal)?;
            let (party_code, party_name) = match PartyLinks::new(&ar.parties)
                .summary(client, scope, &party_kind, party_id)
                .await
            {
                Ok(facts) => (facts.code, facts.name),
                Err(LedgerError::Unauthorized) => (String::new(), String::new()),
                Err(e) => return Err(e),
            };
            let setup = store::find(client, SETUPS, tenant, company_id, None)
                .await
                .map_err(|e| to_ledger(ReceivableError::Failed(e)))?;
            let gain_acct = setup
                .as_ref()
                .and_then(|s| s["realized_fx_gain_account_id"].as_i64());
            let loss_acct = setup
                .as_ref()
                .and_then(|s| s["realized_fx_loss_account_id"].as_i64());

            Ok(ContraSideDocument {
                id: row.get(0),
                reference: row.get(1),
                party_kind,
                party_id,
                party_code,
                party_name,
                subledger_party_id: row.get(2),
                document_date: issue_date,
                currency_code,
                currency_minor_units: units,
                exchange_rate: row.get(8),
                account_id,
                available_at_date: available,
                current_txn_outstanding: row.get(10),
                current_func_outstanding: row.get(11),
                realized_fx_gain_account_id: gain_acct,
                realized_fx_loss_account_id: loss_acct,
            })
        })
    }

    fn record_contra<'a, 'c>(
        &'a self,
        tx: &'a mut MutationTransaction<'c>,
        scope: &'a Scope,
        company_id: i64,
        record: RecordContraSide,
    ) -> ContraFuture<'a, ()> {
        Box::pin(async move {
            let tenant = scope.tenant();
            let user_id = scope.user();
            let imp_id = scope.impersonator().map(|i| i.user());
            let data = json!({
                "contra_id": record.contra_id,
                "contra_number": record.contra_number,
                "contra_reference": record.contra_reference,
                "contra_date": record.contra_date.to_string(),
                "document_id": record.document_id,
                "customer_id": record.subledger_party_id,
                "currency_code": record.currency_code,
                "currency_minor_units": record.currency_minor_units,
                "functional_currency_code": record.functional_currency_code,
                "invoice_exchange_rate": record.exchange_rate,
                "amount": record.amount,
                "functional_settled_amount": record.functional_settled_amount,
                "ledger_entry_id": record.ledger_entry_id,
                "ledger_entry_number": record.ledger_entry_number,
                "recorded_by_user_id": user_id,
                "recorded_by_impersonator_id": imp_id,
            });
            tx.mutate(move |sql| {
                Box::pin(async move {
                    let row = sql
                        .query_one(
                            "INSERT INTO finance_receivables_contra_settlements(tenant_id,company_id,contra_id,contra_number,contra_reference,contra_date,document_id,customer_id,currency_code,currency_minor_units,functional_currency_code,invoice_exchange_rate,amount,functional_settled_amount,ledger_entry_id,ledger_entry_number,recorded_by_user_id,recorded_by_impersonator_id) \
                             SELECT $1,$2,x.contra_id,x.contra_number,x.contra_reference,x.contra_date,x.document_id,x.customer_id,x.currency_code,x.currency_minor_units,x.functional_currency_code,x.invoice_exchange_rate,x.amount,x.functional_settled_amount,x.ledger_entry_id,x.ledger_entry_number,x.recorded_by_user_id,x.recorded_by_impersonator_id \
                             FROM jsonb_populate_record(NULL::finance_receivables_contra_settlements,$3) x \
                             RETURNING id, to_jsonb(finance_receivables_contra_settlements)",
                            &[&tenant, &company_id, &data],
                        )
                        .await?;
                    let id: i64 = row.get(0);
                    let new: Value = row.get(1);
                    Ok((
                        (),
                        vec![Change {
                            kind: CONTRA_SETTLEMENTS_KIND.into(),
                            id,
                            old: Value::Null,
                            new,
                        }],
                    ))
                })
            })
            .await
            .map_err(LedgerError::Failed)
        })
    }

    fn record_reversal<'a, 'c>(
        &'a self,
        tx: &'a mut MutationTransaction<'c>,
        scope: &'a Scope,
        company_id: i64,
        reversal: RecordContraReversal,
    ) -> ContraFuture<'a, ()> {
        Box::pin(async move {
            let tenant = scope.tenant();
            let row = tx
                .sql()
                .query_opt(
                    "SELECT id FROM finance_receivables_contra_settlements \
                     WHERE tenant_id=$1 AND company_id=$2 AND contra_id=$3",
                    &[&tenant, &company_id, &reversal.contra_id],
                )
                .await
                .map_err(Error::from)?
                .ok_or(Error::NotFound)?;
            let contra_settlement_id: i64 = row.get(0);
            let user_id = scope.user();
            let imp_id = scope.impersonator().map(|i| i.user());
            let data = json!({
                "contra_settlement_id": contra_settlement_id,
                "contra_id": reversal.contra_id,
                "reversal_date": reversal.reversal_date.to_string(),
                "reason": reversal.reason,
                "ledger_entry_id": reversal.ledger_entry_id,
                "ledger_entry_number": reversal.ledger_entry_number,
                "reversed_by_user_id": user_id,
                "reversed_by_impersonator_id": imp_id,
            });
            tx.mutate(move |sql| {
                Box::pin(async move {
                    let row = sql
                        .query_one(
                            "INSERT INTO finance_receivables_contra_reversals(tenant_id,company_id,contra_settlement_id,contra_id,reversal_date,reason,ledger_entry_id,ledger_entry_number,reversed_by_user_id,reversed_by_impersonator_id) \
                             SELECT $1,$2,x.contra_settlement_id,x.contra_id,x.reversal_date,x.reason,x.ledger_entry_id,x.ledger_entry_number,x.reversed_by_user_id,x.reversed_by_impersonator_id \
                             FROM jsonb_populate_record(NULL::finance_receivables_contra_reversals,$3) x \
                             RETURNING id, to_jsonb(finance_receivables_contra_reversals)",
                            &[&tenant, &company_id, &data],
                        )
                        .await?;
                    let id: i64 = row.get(0);
                    let new: Value = row.get(1);
                    Ok((
                        (),
                        vec![Change {
                            kind: CONTRA_REVERSALS_KIND.into(),
                            id,
                            old: Value::Null,
                            new,
                        }],
                    ))
                })
            })
            .await
            .map_err(LedgerError::Failed)
        })
    }
}

inventory::submit! {
    Contribution::new(
        CONTRA_RECEIVABLES,
        "finance/receivables/contra",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &ContraReceivablesDefinition { side: &Side }
    )
}
